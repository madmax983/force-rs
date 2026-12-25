# Macros

`#[derive(SObject)]` builds a query's field list, and create and update bodies, from your
struct. `soql!` binds values into SOQL text. Neither calls Salesforce; use the result with
any query method, or give the structs to [`client.save`](#save-any-number-of-records),
[`insert_nested`](#insert-records-with-their-children) or [`check`](#check-a-struct-against-your-org). Child records are the exception: Bulk API 2.0 cannot query them.

- **Feature flag:** `macros` (in `full`)
- **Import:** `use force::{SObject, soql};`

## `#[derive(SObject)]`

Without it, you list fields twice: in the struct and in the SOQL string. If the string
misses an `Option` field, that field reads back as `None` with no error.

```rust
use force::SObject;

#[derive(serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct User {
    name: String,
}

#[derive(serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
#[force(object = "Account")]
struct Customer {
    id: String,
    annual_revenue: Option<f64>,
    #[serde(rename = "Tier__c")]
    tier: Option<String>,
    #[force(parent)]
    owner: Option<User>,
}

// SELECT Id, AnnualRevenue, Tier__c, Owner.Name FROM Account WHERE Industry = 'Energy' LIMIT 10
let query = Customer::select().where_eq("Industry", "Energy").limit(10).build();
let customers = client.rest().query::<Customer>(&query).await?;
```

Field names come from serde: `rename`, `rename_all = "PascalCase"`, `skip`,
`skip_deserializing` and `flatten`. A field named `attributes` (record metadata) is left
out. The derive adds:

| Attribute | On | Effect |
|---|---|---|
| `#[force(object = "Order__c")]` | struct | Object name. Default: the struct name. |
| `#[force(crate = "path")]` | struct | Path to `force`, if you renamed it. |
| `#[force(parent)]` | field | Selects the parent record's fields. The type is an `SObject` or an `Option` of one. |
| `#[force(children)]` | field | Selects child records. The type is a `QueryResult<T>` or an `Option` of one. |
| `#[force(read_only)]` | field | Selected, but never written. For formulas, roll-ups and auto-numbers. |
| `#[force(create_only)]` | field | Written on create, not on update. For a master-detail parent that cannot change. |
| `#[force(lookup = "Account.Erp_Id__c")]` | field | Written as a link to the parent with this external ID. Not selected. |
| `#[force(skip)]` | field | Deserialized, but not selected or written. |

It refuses names that Salesforce cannot answer to: `id` without a rename, `tier__c` that
`rename_all` turns into `TierC`, duplicates, and `__c` / `__r` mix-ups.

The derive cannot check that a field exists in your org, or that you may write it.
[`client.check`](#check-a-struct-against-your-org) can.

To write the struct from an org's describe data, use
`force::schema::generate_sobject_struct` (feature `schema`). It marks the read-only and
create-only fields for you.

### Child records

```rust
use force::SObject;
use force::types::QueryResult;

#[derive(serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Contact {
    last_name: String,
}

#[derive(serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    id: String,
    #[force(children)]
    contacts: Option<QueryResult<Contact>>,
}

// SELECT Id, (SELECT LastName FROM Contacts) FROM Account LIMIT 10
let query = Account::select().limit(10).build();

// SELECT Id, (SELECT LastName FROM Contacts LIMIT 5) FROM Account
let query = Account::select()
    .select_children("Contacts", Contact::select().limit(5))
    .build();
```

Use `Option`: Salesforce sends `null` when a record has no children. A long child list
comes in pages. If `contacts.done` is `false`, pass `contacts.next_records_url` to
`query_more`.

A child struct can have its own children, four levels in all. More levels, a loop back to
the same struct, and a parent struct that selects children do not compile.

### Create and update

Do not send a struct you read back with plain serde. Every `None` becomes `null`, and
Salesforce blanks that field. `to_insert` and `to_update` leave it out:

```rust
use force::SObject;
use force::types::SalesforceId;

#[derive(serde::Deserialize, serde::Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    id: String,
    name: String,
    rating: Option<String>,
    #[serde(rename = "Score__c")]
    #[force(read_only)]
    score: Option<f64>,
}

let query = Account::select().limit(1).build();
for mut account in client.rest().query::<Account>(&query).await?.records {
    let id = SalesforceId::new(&account.id)?;
    account.name = "Acme".into();

    // {"Name": "Acme"}, plus Rating if it has a value
    client.rest().update("Account", &id, &account.to_update()?).await?;

    // {"Name": "Acme", "Rating": null}
    client.rest().update("Account", &id, &account.to_update_clearing(&["Rating"])?).await?;
}
```

- **Left out:** `None`, parents, children, `read_only` fields and the fields Salesforce
  sets itself (`Id`, `CreatedDate`, `SystemModstamp` and so on). `to_update` also leaves
  out `create_only` fields.
- **Sent:** every other field, changed or not. To send less, use a smaller struct.
- **Upsert:** `to_upsert("Key__c")` is `to_insert` without the external ID field, which
  goes in the URL.
- `to_update_clearing` takes Salesforce names and fails for a field you cannot update.

### Link a parent by external ID

`#[force(lookup = "Account.Erp_Id__c")]` names a relationship and an external ID field of the
parent, so you do not need its record ID. If the relationship can lead to several objects, put
one in front: `"Contact:Who.Erp_Id__c"`. Queries do not select the field, so make it an `Option`.

### Save any number of records

`client.save` (feature `bulk`) updates records that have an `Id` and creates the others:

```rust
use force::SObject;

#[derive(serde::Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Contact {
    id: Option<String>,
    last_name: String,
    #[serde(rename = "Erp_Id__c")]
    erp_id: String,
    #[force(lookup = "Account.Erp_Id__c")]
    account_erp_id: Option<String>,
}

let contacts = [Contact {
    id: None,
    last_name: "Doe".into(),
    erp_id: "C-1".into(),
    account_erp_id: Some("A-1".into()),
}];

let report = client.save(&contacts).await?;
println!("{} created, {} updated", report.created(), report.updated());
for failure in report.failed() {
    eprintln!("{}: {}", failure.record.last_name, failure.message);
}

// Match by an external ID instead of `Id`:
let report = client.save(&contacts).upsert_by("Erp_Id__c").await?;
```

- Up to 2,000 records go through sObject Collections, 200 for each request. More go through Bulk
  API 2.0. `bulk_above` changes the limit.
- `None` leaves a field alone. `clear_when_null(["Rating"])` blanks it instead.
- A row that another process has locked is sent again, 3 times by default (`lock_retries`).
- A record that Salesforce refuses is in `report.failed()`; it is not an `Err`.
- `RowOutcome::Unknown` means that the connection broke and the record may be saved. Look before
  you send it again.
- If a request or job does not complete, the records after it are `NotProcessed`.

### Insert records with their children

`client.insert_nested` (feature `composite`) creates each record with everything in its
`#[force(children)]` fields:

```rust
use force::SObject;
use force::types::QueryResult;

#[derive(serde::Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Contact {
    last_name: String,
}

#[derive(serde::Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    name: String,
    #[force(children)]
    contacts: QueryResult<Contact>,
}

let contacts = vec![Contact { last_name: "Doe".into() }];
let accounts = [Account { name: "Acme".into(), contacts: contacts.into() }];
let report = client.insert_nested(&accounts).await?;
for (path, id) in report.child_ids(0) {
    println!("{path}: {id}"); // Contacts[0]: 003...
}
```

- A record and its children are created together or not at all. A refused one does not stop the
  others, and its message names the child: `Contacts[1]: ...`.
- Every record is new. IDs in the structs are ignored.
- Parents named with `#[force(lookup)]` are looked up first, because this API takes only record
  IDs. A record whose parent is missing or not unique is `NotProcessed`.
- One record can have at most 200 records, 5 levels and 5 types, itself included.

### Check a struct against your org

`client.check` compares a struct with the org's describe. Run it in a test against a sandbox, or
when your program starts:

```rust
use force::SObject;
use force::api::check::Usage;

#[derive(serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    name: String,
    annual_revenue: Option<i64>,
}

let report = client.check::<Account>().await?;
if report.affecting(Usage::Read).count() > 0 {
    // Account: 1 problem
    // - AnnualRevenue is a currency field, which `i64` cannot read; use `f64` (read)
    eprintln!("{report}");
}
```

It finds missing fields, names in the wrong letter case, wrong types, fields that need an
`Option`, fields you cannot write, required fields that the struct lacks, and bad lookups. It
follows parents and children. `Usage` separates what breaks reads, creates and updates.

A field that the user cannot see looks missing.

## `soql!`

```rust
use force::soql;

let owner = "O'Brien";
let industries = ["Energy", "Media"];
let query = soql!(
    "SELECT Id FROM Account
     WHERE (Owner.Name = {owner} OR AnnualRevenue > {min}) AND Industry IN {industries}",
    min = 1_000_000,
)?;
let rows = client.rest().query::<serde_json::Value>(&query).await?;
```

- `{name}` binds a variable. `name = expr` after the template binds an expression.
- Values are quoted and escaped for you. Do not put quotes around a placeholder.
- Bindable: strings, numbers, `bool`, `SalesforceId`, `jiff` timestamps and dates,
  `Option` (`None` is `null`), and your own types through `ToSoql`.
- After `IN`, `INCLUDES` and `EXCLUDES`, bind a slice, array, `Vec` or set, without
  parentheses.
- Object and field names cannot be bound. Neither can query text.
- `%` and `_` in a `LIKE` value stay wildcards: `pattern = format!("{name}%")`.
- Write `{{` and `}}` for literal braces.

Unclosed quotes, unbalanced parentheses, a misplaced placeholder and a wrong value type
fail to compile. The macro does not parse the rest of the SOQL grammar.

`soql!` returns `Result<Soql>`. It fails for an empty list and for `NaN` or infinite
floats, which SOQL cannot write.

## Together

`where_soql` adds a `soql!` condition to a builder, in parentheses:

```rust
use force::{SObject, soql};

#[derive(serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Opportunity {
    id: String,
    amount: Option<f64>,
}

let min = 50_000;
let query = Opportunity::select()
    .where_eq("StageName", "Prospecting")
    .where_soql(soql!("Amount > {min} OR Probability >= 90")?)
    .build();
```

Runnable: [`examples/typed_query.rs`](../../../crates/force/examples/typed_query.rs).
Design: [ADR-053](../../adr/053-force-macros-crate.md),
[ADR-054](../../adr/054-sobject-writes-and-children.md),
[ADR-056](../../adr/056-derived-structs-end-to-end.md).
