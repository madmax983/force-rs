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
