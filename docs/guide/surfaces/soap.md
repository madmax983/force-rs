# SOAP Partner API

The classic untyped SOAP **Partner** API: generic records (no per-org WSDL codegen), CRUD,
query, search, describe and utility calls. There is no SOAP `login()`; the client's OAuth token
goes in `SessionHeader`. Design: [ADR-032](../../adr/032-soap-api-design.md).

## Feature gate

```toml
[dependencies]
force = { version = "*", features = ["soap"] }   # soap = ["dep:quick-xml"]
```

`soap` is in `full` and `all`. XML is parsed with `quick-xml` 0.41 (event-based, no
serde-derive).

Endpoint: `{instance_url}/services/Soap/u/{version}` (the leading `v` is stripped, e.g. `v68.0`
→ `68.0`).

## Accessor & config

```rust
let soap = client.soap();                         // owned SoapHandler<A>, cheap to Clone

// Override the CallOptions client id (default "force-rs"), or omit the header entirely:
let soap = client.soap().with_client(Some("my-app"));
let soap = client.soap().with_client(None::<String>);
```

## Methods

All return `force::error::Result<...>`. CRUD calls take up to 200 records and return one result
per input, in order.

### CRUD

| Method | Returns |
| --- | --- |
| `create(&[SObject])` | `Vec<SaveResult>` |
| `update(&[SObject])` | `Vec<SaveResult>` |
| `upsert(external_id_field, &[SObject])` | `Vec<UpsertResult>` |
| `delete(&[S: AsRef<str>])` | `Vec<DeleteResult>` |
| `retrieve(sobject_type, &[fields], &[ids])` | `Vec<SObject>` (not-found Ids omitted) |

### Query & search

| Method | Returns |
| --- | --- |
| `query(soql)` | `QueryResult` |
| `query_more(query_locator)` | `QueryResult` |
| `query_all(soql)` | `QueryResult` (includes soft-deleted / archived) |
| `search(sosl)` | `SearchResult` |

When `QueryResult::done == false`, pass `QueryResult::query_locator` to `query_more`.

### Describe / metadata

| Method | Returns |
| --- | --- |
| `describe_sobject(sobject_type)` | `DescribeSObjectResult` |
| `describe_sobjects(&[sobject_types])` | `Vec<DescribeSObjectResult>` (≤ 100 per call) |
| `describe_global()` | `DescribeGlobalResult` |

### Record and user operations

| Method | Returns |
| --- | --- |
| `merge(&[MergeRequest])` | `Vec<MergeResult>` (1–2 records into a master, per request) |
| `convert_lead(&[LeadConvert])` | `Vec<LeadConvertResult>` |
| `set_password(user_id, &SecretString)` | `()` (needs "Manage Users") |
| `reset_password(user_id)` | `SecretString` (generated; no email sent) |

Bad input (an empty or oversized batch, a merge without 1–2 Ids or a master `Id`, a convert
without `lead_id` or `converted_status`) is `ForceError::InvalidInput`, before anything is sent.

### Misc utilities

| Method | Returns |
| --- | --- |
| `get_user_info()` | `UserInfo` |
| `get_server_timestamp()` | `jiff::Timestamp` |
| `last_limit_info()` | `Vec<LimitInfo>` from the latest `LimitInfoHeader` (shared by the client's SOAP handlers) |

### Typed convenience layer

Converts between serde structs and `SObject`, then calls the untyped methods. The Partner API
returns every field as a **string**, so make `T`'s fields `String` / `Option<String>` (or use
`#[serde(deserialize_with = "…")]`).

| Method | Returns |
| --- | --- |
| `query_typed::<T>(soql)` | `Vec<T>` (auto-follows `queryMore`, all pages) |
| `query_typed_page::<T>(soql)` | `(Vec<T>, done, next_locator)` |
| `query_more_typed_page::<T>(query_locator)` | `(Vec<T>, done, next_locator)` |
| `retrieve_typed::<T>(sobject_type, &[fields], &[ids])` | `Vec<Option<T>>` (positional; `None` for not-found) |
| `create_typed::<T>(sobject_type, &[records])` | `Vec<SaveResult>` |
| `update_typed::<T>(sobject_type, &[records])` | `Vec<SaveResult>` |
| `upsert_typed::<T>(sobject_type, external_id_field, &[records])` | `Vec<UpsertResult>` |

> `retrieve_typed` differs from untyped `retrieve`: it is positional (one entry per requested Id,
> `None` for not-found) rather than dropping missing records.

## The `SObject` builder

```rust
use force::api::soap::SObject;

let record = SObject::new("Contact")
    .with_field("LastName", "Doe")
    .with_field("Email", "jane@example.com");

// Null out a field on update:
let update = SObject::new("Account")
    .with_field("Id", "001...")
    .with_null_field("Description");
```

Read fields back with `record.get("LastName")` (first non-null match) or `record.id()`
(shortcut for `get("Id")`). `SObject` also has `set_field(...)` for mutation.

### Relationships

Query results keep parent records and child subqueries in `SObject::relationships`. Read them
with `related("Account")` (parent `SObject`) and `children("Contacts")` (child `QueryResult`).
A null parent stays a `None` field. Typed queries see a parent as a nested struct and a child
subquery in the REST shape (`{ totalSize, done, records }`).

On write, `with_relationship("Account", SObject::new("Account").with_field("Ext_Id__c", "A-1"))`
sets the lookup by the parent's external ID. Child results are never sent.

## Usage

```rust
use force::api::soap::SObject;

// Utility + describe (zero side effects)
let _ts   = client.soap().get_server_timestamp().await?;   // jiff::Timestamp
let info  = client.soap().get_user_info().await?;          // info.user_id, info.organization_id
let acct  = client.soap().describe_sobject("Account").await?;

// CRUD round-trip
let record = SObject::new("Contact").with_field("LastName", "Doe");
let saves  = client.soap().create(&[record]).await?;
let id     = saves[0].id.clone().expect("create returned an Id");

let retrieved = client.soap().retrieve("Contact", &["Id", "LastName"], &[&id]).await?;

// Typed query — auto-follows queryMore, returns Vec<T>
#[derive(serde::Deserialize)]
struct Contact {
    #[serde(rename = "Id")]       id: String,
    #[serde(rename = "LastName")] last_name: String,
}
let soql = format!("SELECT Id, LastName FROM Contact WHERE Id = '{id}'");
let typed: Vec<Contact> = client.soap().query_typed(&soql).await?;

let _ = client.soap().delete(&[id]).await;                 // Vec<DeleteResult>
```

Merge, convert and read limits:

```rust
use force::api::soap::{LeadConvert, MergeRequest};

let merged = client.soap().merge(&[MergeRequest::new("Account", "001A", ["001B"])]).await?;
let converted = client.soap()
    .convert_lead(&[LeadConvert { do_not_create_opportunity: Some(true), ..LeadConvert::new("00QA", "Closed - Converted") }])
    .await?;
for limit in client.soap().last_limit_info() {
    println!("{}: {}/{}", limit.limit_type, limit.current, limit.limit);
}

let result = client.soap().query("SELECT Name, Account.Name, (SELECT LastName FROM Contacts) FROM Opportunity").await?;
for opp in &result.records {
    let account = opp.related("Account").and_then(|a| a.get("Name"));
    let contacts = opp.children("Contacts").map_or(0, |c| c.records.len());
    println!("{account:?} {contacts}");
}
```

Manual pagination:

```rust
let mut page = client.soap().query("SELECT Id, Name FROM Account").await?;
for r in &page.records { println!("{:?}", r.get("Name")); }
while !page.done {
    let Some(loc) = page.query_locator.as_deref() else { break; };
    page = client.soap().query_more(loc).await?;
}
```

## Error handling

- **Whole-call faults → `Err(ForceError::Soap(SoapFault))`**: malformed query, invalid
  session, XML parse failure. `SoapFault` has `fault_code`, `fault_string` and optional
  `exception_code`; `fault.is_invalid_session()` detects `INVALID_SESSION_ID`.
- **Per-record failures are NOT errors.** A partly failed `create`/`update`/`upsert`/`delete`
  returns `Ok(Vec<...Result>)` on HTTP 200. A failed row has `success == false` and
  `errors: Vec<SoapError>` (`status_code`, `message`, `fields`). Check every result, not just
  the outer `Result`.

```rust
match client.soap().create(&records).await {
    Ok(results) => {
        for r in results {
            if r.success {
                println!("created {:?}", r.id);
            } else {
                for e in &r.errors {
                    eprintln!("{}: {} {:?}", e.status_code, e.message, e.fields);
                }
            }
        }
    }
    Err(force::error::ForceError::Soap(fault)) if fault.is_invalid_session() => {
        // handled automatically: the handler force-refreshes and retries once
    }
    Err(e) => return Err(e),
}
```

An expired session comes back as an HTTP 500 fault, not a 401, so the 401-refresh middleware
does not fire. The handler detects `INVALID_SESSION_ID`, refreshes the token, and retries
**exactly once**; a second session fault returns `ForceError::Soap`.

## Out of scope

Streaming `queryMore`, the `additionalInformationMap` on merge (person accounts), and
`convertLead` with new `accountRecord`/`contactRecord`/`opportunityRecord` values. See
[ADR-032](../../adr/032-soap-api-design.md).
