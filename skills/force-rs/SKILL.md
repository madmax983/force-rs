---
name: force-rs
description: Write Rust code that calls Salesforce with the force-rs crates (force, force-pubsub, force-sync, force-lake, force-marketingcloud). Covers features, auth, client setup, API surfaces, errors and tests.
---

# force-rs

Rust client for the Salesforce Platform APIs. One authenticated `ForceClient`, one
feature-gated handler per API surface. Every snippet in this skill compiles in CI
against the current crate (`scripts/onramp/check_skill.py`).

## 1. Add the crate

```toml
[dependencies]
force = { version = "0.6", features = ["rest", "bulk", "jwt"] }
tokio = { version = "1", features = ["full"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```

- Default feature: `rest`. Enable only the surfaces you call. Feature list: §4.
- `full` = common surfaces + `jwt` + `auth_code` + `saml_bearer` + `device_flow` + `dpop` + `macros`. `all` = `full` + `schema`,
  `data_utility`, `composite_graph`, `cpq`, `metadata`.
- `username_password` and `mock` are in neither umbrella. Enable them by name.
- MSRV 1.92, edition 2024. TLS is rustls (no OpenSSL).
- Pub/Sub is not a `force` feature. Use the `force-pubsub` crate.

## 2. Build a client

```rust
use force::api::RestOperation; // required for query/create/get/update/delete/describe
use force::auth::ClientCredentials;
use force::client::ForceClientBuilder;

let auth = ClientCredentials::new_my_domain(
    "client-id",
    "client-secret",
    "https://my-org.my.salesforce.com",
);
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

- `build()` does not authenticate. Bad credentials fail on the first request.
- `ForceClient` is `Arc`-backed. Clone it to share across tasks. Do not build one
  per request.
- Pick the flow: client credentials (server-to-server, no feature), `jwt` (cert,
  act as a user), `auth_code` (interactive, PKCE), `saml_bearer` (IdP-signed SAML assertion), `device_flow` (headless CLI: user code + URL). Add `dpop` when the app has
  "Require DPoP". Details: [references/auth.md](references/auth.md).
- Config is a plain struct, not a builder:

```rust
use force::client::ForceClientBuilder;
use force::config::ClientConfig;
use force::types::ApiVersion;

let config = ClientConfig { api_version: ApiVersion::V68.into(), max_retries: 3, ..Default::default() };
let client = ForceClientBuilder::new().config(config).authenticate(auth).build().await?;
```

## 3. Core REST patterns

```rust
use force::api::{RestOperation, SoqlQueryBuilder};
use force::types::SalesforceId;
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Deserialize)]
struct Account {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Name")]
    name: String,
}

// Typed query. Use serde_json::Value or force::types::DynamicSObject for dynamic rows.
let page = client.rest().query::<Account>("SELECT Id, Name FROM Account LIMIT 10").await?;

// Every page, fetched lazily.
let mut rows = client.rest().query_stream::<Account>("SELECT Id, Name FROM Account");
while let Some(account) = rows.next().await? {
    println!("{} {}", account.id, account.name);
}

// Untrusted input: build the query, never format! it in.
let soql = SoqlQueryBuilder::new()
    .select(&["Id", "Name"])
    .from("Account")
    .where_eq("Name", user_input) // escapes the value
    .build();
let found = client.rest().query::<Account>(&soql).await?;

// CRUD. Record ids are SalesforceId, not &str.
let created = client.rest().create("Account", &json!({ "Name": "Acme" })).await?;
let id: SalesforceId = created.id.ok_or_else(|| anyhow::anyhow!("create failed"))?;
let record = client.rest().get("Account", &id).await?;
client.rest().update("Account", &id, &json!({ "Industry": "Software" })).await?;
client.rest().delete("Account", &id).await?;
client.rest().upsert("Account", "ExternalId__c", "ACME-1", &json!({ "Name": "Acme" })).await?;
```

## 4. Surfaces

| Surface | Feature | Accessor | Watch out |
|---|---|---|---|
| REST | `rest` | `client.rest()` | Import `RestOperation`. |
| Files | `files` | `client.files()` | Upload returns a ContentVersion id. Link the ContentDocument id. |
| Tooling | `tooling` | `client.tooling()` | Same `RestOperation` methods, under `/tooling/`. Independent of `rest`. |
| Bulk 2.0 | `bulk` | `client.bulk()` | Ingest drives the job to the end. Check `number_records_failed`. Big queries: avoid `ORDER BY`/`LIMIT` (see `chunking_blockers`). To preview, limit or undo a load, use `client.bulk().load_plan(..)`; it treats `null` as "leave alone" unless the field is in `clear_when_null`. |
| Composite | `composite` | `client.composite()` | Batch max 25. Builder calls return `Result`. Check `has_errors`. |
| sObject Tree | `composite` | `client.composite().tree("Account")` | Max 200 records, 5 levels, 5 types. Roots match the URL type. 400 per-record errors come back as `has_errors`; `.into_ids()?` to fail. |
| Composite Graph | `composite_graph` | `client.composite().graph()` | Max 500 nodes. sObject nodes only, no `/query`. |
| UI | `ui` | `client.ui()` | Layout-aware. Qualify field names (`Account.Name`). Create and update take typed `*Input` structs. |
| GraphQL | `graphql` | `client.graphql()` | Errors with no data become `ForceError::GraphQL`. `.with_language("fr")` sets the label language; `.via_get()` sends read-only queries by GET (v69.0+). |
| Data Cloud | `data_cloud` | `client.data_cloud()?` | Needs `.with_data_cloud(..)` on the builder. Returns `Result`. SQL: `execute_sql` (Query Connect); `query_sql` is deprecated. |
| Apex REST | `apex_rest` | `client.apex_rest()` | Paths are relative to `/services/apexrest/`. |
| CPQ | `cpq` | `client.cpq()` | Read, then calculate, then save. Pass the whole model back. |
| Consent | `consent` | `client.consent()` | Results are keyed by record id. |
| Analytics | `analytics` | `client.analytics()` | Grand total is `fact_map["T!T"]`. Big reports: use `run_report_async`. |
| Account Engagement | `account_engagement` | `client.account_engagement(bu_id)` | Pardot host, not the org. `fields` is required. Ids are integers. |
| SOAP | `soap` | `client.soap()` | Per-record failures are `Ok` with `success == false`. Relationships via `related`/`children`; `merge`, `convert_lead`, passwords, `last_limit_info()`. |
| API Catalog | `api_catalog` | `client.api_catalog()` | MCP servers: v68.0+. REST APIs: set `api_version` to v69.0+; pass the typed ids from the list calls. |
| Metadata | `metadata` | `client.metadata()` | Deploy and retrieve are async: use `*_and_wait`. A failed deploy is `ForceError::Metadata(DeployFailed)`. |
| Models | `models` | `client.models()` | Host `api.salesforce.com`. Needs an External Client App. |
| Agent API | `agent_api` | `client.agents()` | Same host and app rule. Increase the sequence id by 1 for each message. |
| Prompt Templates | `prompt_templates` | `client.prompt_templates()` | Org host. Inputs are `Input:{name}`; failed generations are in `generation_errors`. |
| Agent Testing | `agent_testing` | `client.agent_tests()` | Suites are `AiEvaluationDefinition` metadata. `run_and_wait` polls; `all_passed()` ignores `instruction_adherence`. |
| Invocable Actions | `invocable_actions` | `client.actions()` | One result per input; check each `is_success`. Custom: `invoke_custom("flow", name, &inputs)`. |
| Streaming | `streaming` | `client.streaming()` | CometD long polling. Loop on `next_event()` until `Ok(None)`; replay and re-handshake are automatic. Prefer `force-pubsub` for new work. |
| Data utility | `data_utility` | `force::data::*` | Preview. Mock records put fake ids in reference fields. `DataProfiler` reports field fill rates. |
| Macros | `macros` | `#[derive(force::SObject)]`, `force::soql!` | `T::select()` queries exactly the fields of `T`. Write a struct back with `client.save(&records)` (feature `bulk`; check `report.failed()`) or `to_update()`/`to_insert()`, not plain serde, which blanks every `None` field. Records with children: `client.insert_nested(&records)` (`composite`). `client.check::<T>()` compares `T` with the org. Link parents with `#[force(lookup = "Account.Erp_Id__c")]`. No quotes around `{name}` in `soql!`; bind lists as `IN {list}`. It returns `Result`. |
| Schema | `schema` | `force::schema::*` | Generates Rust/Go/Apex/TS types, SQL DDL and seed `INSERT`s, Iceberg, Avro, dbt, PlantUML and more from a describe. `generate_soql_select` builds all/createable/updateable field lists; `generate_csv_template` writes Bulk ingest headers; `generate_destructive_changes` deletes zombie fields. |

`agentforce` = `models` + `agent_api` + `prompt_templates` + `agent_testing`. One snippet for each surface: [references/surfaces.md](references/surfaces.md).

Sibling crates (separate dependencies, not features): `force-pubsub` (gRPC Pub/Sub; `changes::<T>()` follows an object with typed records),
`force-sync` (Salesforce and Postgres sync), `force-lake` (Iceberg snapshots; feature `cdc`
keeps them current from change events with Athena `MERGE`),
`force-marketingcloud` (Marketing Cloud Engagement; `client.automations()` takes a
CustomerKey or id, `client.packages()` builds Package Manager packages; feature `soap` adds
`client.soap()` for SOAP-only objects).

## 5. Errors

Every call returns `force::error::Result<T>` = `Result<T, ForceError>`.

```rust
use force::api::RestOperation;
use force::error::{ForceError, HttpError};

match client.rest().query::<serde_json::Value>("SELECT Id FROM Account").await {
    Ok(page) => println!("{} rows", page.total_size),
    Err(ForceError::Http(HttpError::RateLimitExceeded { retry_after_seconds })) => {
        // Org-wide 24 h limit. Local retries do not help.
        tokio::time::sleep(std::time::Duration::from_secs(retry_after_seconds)).await;
    }
    Err(ForceError::Api(api)) => eprintln!("{}: {}", api.error_code, api.message),
    Err(other) => return Err(other.into()),
}
```

- Retried for you: reads on timeout, transport errors and 503 (up to `max_retries`).
  401 is refreshed and retried once.
- Not retried: writes (POST/PATCH/PUT/DELETE), so there are no duplicate side
  effects. Use `upsert_idempotent` to opt in. 429 is returned to you.
- More: [references/operations.md](references/operations.md).

## 6. Tests

Use `wiremock` to stub the token endpoint and the API. The client sends API calls
to the `instance_url` in the token response. Point it at the mock server. Full
example: [references/testing.md](references/testing.md).

## 7. Pitfalls

- Missing `use force::api::RestOperation;` gives "no method named `query`".
- Calling a surface with its feature off gives "no method named `bulk`". Add the feature.
- `get`, `update`, `delete` and every method that puts a record, job, report or file ID in
  the URL take `&SalesforceId`. Use `SalesforceId::new(s)?`. Account Engagement IDs are
  integers: `42.into()`.
- An upsert that updates a record returns 204 with no body. Query again for the id.
- An `Option` field missing from the `SELECT` reads as `None` with no error. Derive
  `SObject` (feature `macros`) and use `T::select()`.
- Do not `unwrap()` in library code. Use `?`. Errors are `thiserror` types.
- Do not hard-code instanced hosts (`na139.salesforce.com`). Use the My Domain URL.
- Username-password is deprecated and is retired on 2027-02-20. Use client credentials or JWT.
- "Require DPoP" on the app needs feature `dpop` and `.with_dpop(..)` on the
  authenticator. Without it force-rs stops before it sends a request.
- Pin `api_version` in production. `ApiVersionSetting::Latest` is for scripts only.

Repo docs: `docs/guide/` (auth, operations, troubleshooting) and
`docs/guide/surfaces/` (one page for each surface).
