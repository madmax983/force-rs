# Bulk API 2.0

Ingest and query thousands to millions of records over `/services/data/vXX.0/jobs/`
without spending REST call limits. The handler creates the job, uploads CSV, closes
and polls it, and streams query results.

- **Feature flag:** `bulk` (pulls in `dep:csv` for CSV encode/decode)
- **Accessor:** `client.bulk()` → `BulkHandler`

```toml
force = { version = "...", features = ["bulk"] }
```

## Ingest (insert / update / delete)

`insert` and `update` take any `&[T] where T: Serialize`; each drives a job to
terminal state and returns the final `JobInfo`.

```rust
#[derive(serde::Serialize)]
struct Account { #[serde(rename = "Name")] name: String }

let accounts = vec![Account { name: "Acme".into() }];

let job = client.bulk().insert("Account", &accounts).await?;
println!("{:?}: {} processed, {} failed",
    job.state, job.number_records_processed.unwrap_or(0), job.number_records_failed.unwrap_or(0));

client.bulk().update("Account", &records).await?;
client.bulk().delete("Account", &["001...".to_string()]).await?; // delete by IDs
```

A failed job is a `StatusError` with Salesforce's own message, such as
`Job failed: InvalidBatch : ...`. Rows that fail inside a job that completes are not an
error: check `number_records_failed`.

For structs that derive `SObject`, `client.save(&accounts)` sends only writable fields, picks
sObject Collections or Bulk by size, and says which records failed. See
[Macros](macros.md#save-any-number-of-records).

### Stream a load of any size

`SmartIngest` uploads an async stream and starts another job when one is full. If a job fails,
`ForceError::SmartIngest` holds the jobs that finished before it.

```rust
use force::SObject;
use force::api::bulk::JobOperation;
use force::error::ForceError;

#[derive(serde::Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Contact {
    last_name: String,
    #[force(lookup = "Account.Erp_Id__c")]
    account_erp_id: Option<String>,
}

let contacts = futures::stream::iter((0..500_000).map(|n| Contact {
    last_name: format!("Doe {n}"),
    account_erp_id: Some("A-1".into()),
}));
let bulk = client.bulk();
let load = bulk.smart_ingest("Contact", JobOperation::Insert);
match load.execute_records(contacts).await {
    Ok(result) => println!("{} failed", result.total_records_failed()),
    Err(ForceError::SmartIngest(error)) => {
        println!("stopped after {} jobs: {}", error.finished.len(), error.source);
    }
    Err(error) => return Err(error.into()),
}
```

`execute_records` needs `#[derive(SObject)]`. `execute_stream` takes anything that serializes,
and writes every field of it into the CSV.

### Preview, apply and undo a load

A load plan checks your rows against the object's describe, compares them with the org, and
sends only what differs. Nothing is written until `apply`.

```rust
use force::api::bulk::LoadKey;
use serde_json::json;

let rows = [
    json!({ "Erp_Id__c": "A-1", "Name": "Acme", "Rating": null }),
    json!({ "Erp_Id__c": "A-2", "Name": "Globex", "Rating": "Hot" }),
];

let bulk = client.bulk();
let plan = bulk
    .load_plan("Account", LoadKey::external_id("Erp_Id__c")) // or LoadKey::id()
    .clear_when_null(["Rating"]) // elsewhere, null means "leave it alone"
    .max_updates(500)            // `apply` refuses a bigger plan
    .compare(&rows)
    .await?;
println!("{plan}");

let report = plan.apply().await?;
for (row, why) in report.failed() {
    eprintln!("row {row}: {why}");
}

let undo = report.undo_log(); // serde data: save it to undo later
bulk.undo_load(&undo).await?;
```

The plan prints like this:

```text
Account: 1 to create, 1 to update, 0 unchanged, 0 invalid
  ~ row 0: 001000000000001AAA
      Rating: "Cold" -> (blank)
  + row 1: Erp_Id__c=A-2
```

- Rows are anything that serializes to a flat object. For structs that derive `SObject`,
  `compare_records` leaves out parents, children and read-only fields.
- One invalid row stops the whole load, unless you call `skip_invalid`. `plan.invalid()`
  says what is wrong with each.
- `report.outcomes()` has one entry for each input row. `Unknown` means that Salesforce did not
  say what happened, for example after a lost connection. Plan the same rows again to see.
- Undo leaves a record alone if a loaded field changed after the load.

Limits:

- A plan cannot predict validation rules, triggers, flows or duplicate rules, and the org can
  change before `apply`.
- Undo does not reverse what automation did. It deletes a created record even if someone has
  edited its other fields.
- All rows are held in memory, and every few thousand keys cost one Bulk query job. For bigger
  loads, use `SmartIngest`.

Design: [ADR-055](../../adr/055-bulk-load-plans.md).

### Winter '27 (v68.0) operations

`JobOperation::Refresh` replaces all data in a marketing object data set.
`JobOperation::ConsentImport` ingests consent data and has no `object`.
`CreateJobRequest::validate` checks these rules before the request is sent.
Use one `IngestJob` for `Refresh`: `SmartIngest` rejects it, because it can split
the input into many jobs and each refresh job replaces the data set.

```rust
use force::api::bulk::{CreateJobRequest, JobOperation};

let consent = client.bulk().create_job(CreateJobRequest::consent_import()).await?;
let refresh = client
    .bulk()
    .create_job(CreateJobRequest::new("MyMarketingObject", JobOperation::Refresh))
    .await?;
```

## Query (streaming)

`query::<T>` polls the job, then returns a stream of typed records:

```rust
use futures::StreamExt;

let stream = client.bulk().query::<Account>("SELECT Id, Name FROM Account").await?;
let stream = stream.into_stream();
let mut stream = std::pin::pin!(stream);

while let Some(row) = stream.next().await {
    let account = row?;
    // ...
}
```

Lower-level control: `update_job`, `delete_job`, `query_results`, `delete_query_job`,
and `BulkPollPolicy` for polling.

### Large extracts and PK chunking

Bulk API 2.0 splits a large query into record-ID chunks on its own (PK chunking), which
keeps a very large extract under the query time limits. `ORDER BY`, `LIMIT`, subqueries
and `WHERE` filters on `Id` turn that off. `create_query_job` logs a `tracing` warning
when a query has one, and you can check first:

```rust
use force::api::bulk::chunking_blockers;

let blockers = chunking_blockers("SELECT Id, Name FROM Account ORDER BY Name");
assert!(!blockers.is_empty()); // ORDER BY: drop it for a big extract
```

The `Sforce-Enable-PKChunking` header is Bulk API 1.0 and is not needed
([ADR-046](../../adr/046-bulk-pk-chunking.md)).

## See also

- Auth setup: [Choosing an auth flow](../02-choosing-an-auth-flow.md)
- Retries, errors, polling: [Operations](../03-operations.md)
- Examples:
  [`bulk_insert.rs`](../../../crates/force/examples/bulk_insert.rs),
  [`bulk_query.rs`](../../../crates/force/examples/bulk_query.rs),
  [`bulk_update.rs`](../../../crates/force/examples/bulk_update.rs),
  [`bulk_delete.rs`](../../../crates/force/examples/bulk_delete.rs),
  [`bulk_error_handling.rs`](../../../crates/force/examples/bulk_error_handling.rs),
  [`soql_mass_op.rs`](../../../crates/force/examples/soql_mass_op.rs)
- Rustdoc: `cargo doc --no-deps --features bulk --open` → `force::api::bulk`
