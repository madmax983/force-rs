# force-lake

> One-way Salesforce → S3 Tables / Apache Iceberg analytics sink: snapshots, then CDC

`force-lake` snapshots Salesforce objects into Apache Iceberg tables on Amazon S3
Tables for analytics, and (feature `cdc`) keeps them current from Change Data
Capture events. Data flows one way, Salesforce → lake; the lake never writes back.

## Scope

- **Snapshot.** `SnapshotSink` takes a full snapshot of an object with the Bulk API.
  It appends data files; iceberg-rust has no row-level deletes.
- **CDC (feature `cdc`).** `CdcSink` reads the object's change events through
  `force-pubsub`, lands each batch in a change table, and applies it to the snapshot
  table with a `MERGE` on Athena (or any engine behind `MergeRunner`).

Design: [ADR-030](../../docs/adr/030-force-lake-crate.md) (snapshots) and
[ADR-043](../../docs/adr/043-force-lake-cdc.md) (CDC).

## Pipeline

```text
describe → Iceberg schema → Arrow schema → Bulk query → RecordBatch
         → Parquet bytes → LakeCatalog::commit_snapshot
```

The Salesforce → Iceberg type mapping is `force::schema::generate_iceberg_schema`
(feature `schema`); `force-lake` adds Arrow, Parquet and the catalog. Each Bulk CSV cell
is converted by its field's described type, never by how it looks (`02139` stays text), and
an empty cell is null. Rows are encoded as they arrive.

Bulk API 2.0 cannot read compound (`BillingAddress`) or `base64` fields. Their columns are
null in a snapshot; the parts (`BillingCity`) have columns of their own.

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

## CDC (feature `cdc`)

```toml
force-lake = { version = "0.6", features = ["cdc"] }
```

```rust,no_run
use force_lake::cdc::{AthenaMergeRunner, CdcConfig, CdcSink, change_event_topic};
use force_lake::{LakeConfig, S3TablesCatalog};
use force_pubsub::{PubSubConfig, PubSubHandler};

# async fn run(
#     client: force::client::ForceClient<force::auth::ClientCredentials>,
#     config: LakeConfig,
# ) -> Result<(), Box<dyn std::error::Error>> {
let catalog = S3TablesCatalog::from_config(&config).await?;
let merger = AthenaMergeRunner::from_config(&config).await?.workgroup("lake");
let target = merger.target().clone();
let pubsub = PubSubHandler::connect(client.session(), PubSubConfig::default()).await?;
let sink = CdcSink::new(client, config, CdcConfig::new(), catalog, merger, target);

// Creates Account and Account_changes if missing, reads the checkpoint, and
// merges the last batch again in case its MERGE was lost.
let mut table = sink.open("Account").await?;
let events = pubsub
    .subscribe(&change_event_topic("Account"), table.resume().clone())
    .await?;
// Runs until the stream ends; each batch is committed, then merged.
let report = sink.follow(&mut table, events, &pubsub, None).await?;
println!("{} batch(es)", report.batches.len());
# Ok(())
# }
```

Each batch:

1. Decodes the event bitmaps (`changedFields`, `nulledFields`) against the event's
   Avro schema, so an update sets only the fields it changed, explicit nulls included.
2. Folds events into one change per record. Gap events, compound fields (addresses,
   names) and diffed long text are re-read from Salesforce by ID.
3. Appends one row per record to `{Object}_changes` (`_sf_batch`, `_sf_op`,
   `_sf_fields`, `_sf_commit_ts` plus the object's columns). The batch number and
   replay ID go in the same Iceberg commit, as snapshot summary and table properties:
   that is the checkpoint. Table properties survive S3 Tables compaction.
4. Runs a `MERGE` of that batch into the snapshot table. A batch `MERGE` is
   idempotent, so `open` re-runs the last one after a crash.

Start CDC no later than the snapshot, or from `CdcStart::Earliest` within the
72-hour window. Formula fields are not in change events; a new snapshot refreshes
them. A `GAP_OVERFLOW` event (`overflow_events` in the batch report) means: take a new
snapshot.

## Catalog implementations

- `MockCatalog` — in-memory test double that records every call.
- `S3TablesCatalog` — S3 Tables over SigV4-signed REST, via
  `iceberg-catalog-s3tables`. `ensure_table` creates the namespace and table.
  `commit_snapshot` writes the Parquet file to the table's data location with
  `FileIO`, then commits a `DataFile` entry with `fast_append` (see ADR-030).
  `snapshot_properties` reads the `force-lake.` table properties (the CDC checkpoint),
  or the current snapshot's summary when there are none.

## License

MIT OR Apache-2.0
