# force-lake

> One-way Salesforce → S3 Tables / Apache Iceberg analytics snapshot sink

`force-lake` snapshots Salesforce objects into Apache Iceberg tables on Amazon S3
Tables for analytics. Data flows one way, Salesforce → lake; the lake never writes
back.

## Scope

- **Snapshot, not CDC.** Each run takes a full snapshot of an object with the Bulk
  API. CDC ingestion via `force-pubsub` is a planned follow-up with its own path.
- **Append or full-partition overwrite only.** iceberg-rust has no row-level deletes
  yet, so the sink appends data files, and overwrites whole partitions for
  period-scoped refreshes. Row-level upsert (Athena `MERGE`) is deferred.

See [ADR-030](../../docs/adr/030-force-lake-crate.md) for the full design.

## Pipeline

```text
describe → Iceberg schema → Arrow schema → Bulk query → RecordBatch
         → Parquet bytes → LakeCatalog::commit_snapshot
```

The Salesforce → Iceberg type mapping is `force::schema::generate_iceberg_schema`
(feature `schema`); `force-lake` adds Arrow, Parquet and the catalog.

## Quick example

```rust,no_run
use force_lake::{LakeConfig, MockCatalog, SnapshotSink};

# async fn run<A: force::auth::Authenticator>(client: force::client::ForceClient<A>)
# -> force_lake::Result<()> {
let config = LakeConfig::builder()
    .namespace("analytics") // S3 Tables namespaces are single-level
    .table_bucket_arn("arn:aws:s3tables:us-east-1:123456789012:bucket/lake")
    .warehouse("s3://lake/warehouse")
    .region("us-east-1")
    .target_objects(["Account", "Opportunity"])
    .build()?;

let sink = SnapshotSink::new(client, config, MockCatalog::new());
let report = sink.snapshot_object("Account").await?;
println!("wrote {} records in {} batch(es)", report.record_count, report.batch_count);
# Ok(())
# }
```

## Catalog implementations

- `MockCatalog` — in-memory test double that records every call.
- `S3TablesCatalog` — S3 Tables over SigV4-signed REST, via
  `iceberg-catalog-s3tables`. `ensure_table` creates the namespace and table.
  `commit_snapshot` writes the Parquet file to the table's data location with
  `FileIO`, then commits a `DataFile` entry with `fast_append` (see ADR-030).

## License

MIT OR Apache-2.0
