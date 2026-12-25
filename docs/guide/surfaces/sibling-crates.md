# Sibling crates

These are **separate crates**, **not** features of `force`; add the one you need to
`Cargo.toml`. `force-pubsub`, `force-sync` and `force-lake` use `force` for auth;
`force-marketingcloud` stands alone.

## force-pubsub — Pub/Sub API (gRPC)

gRPC client for the Salesforce **Pub/Sub API**. Subscribe to Change Data Capture, Platform
Events and custom channels with Avro decoding, and publish with Avro encoding. Caches
schemas, reconnects with configurable backoff, and supports replay. Auth comes from a
`force` `Session` (Client Credentials, JWT, and so on).

**Entry point:** `PubSubHandler::connect(session, config)`, then `subscribe(topic, replay)` /
`publish(topic, events)` / `get_schema(id)` / `get_topic(name)`.

```rust
use futures::StreamExt;
use force_pubsub::{PubSubConfig, PubSubHandler, PubSubEvent, ReplayPreset};

let handler = PubSubHandler::connect(force_client.session(), PubSubConfig::default()).await?;
let mut stream = handler.subscribe("/data/AccountChangeEvent", ReplayPreset::Latest).await?;
while let Some(item) = stream.next().await {
    if let Ok(PubSubEvent::Event(msg)) = item {
        println!("event_id={}", msg.event_id);
    }
}
```

`changes` follows one object and returns each changed record as a struct that derives `SObject`:

```rust
use force::SObject;
use force_pubsub::{PubSubConfig, PubSubHandler, ReplayPreset};

#[derive(Debug, serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    name: String,
}

let pubsub = PubSubHandler::connect(force_client.session(), PubSubConfig::default()).await?;
let mut changes = pubsub.changes::<Account>(ReplayPreset::Latest).await?;
while let Some(change) = changes.next().await {
    let change = change?;
    if change.changed("Name") {
        println!("{:?}: {:?}", change.record_id, change.record);
    }
    // Store changes.position() now, and start from it with ReplayPreset::Custom.
}
```

The record is read again from the org, so parents and formulas work, and it can be newer than
the change. After a restart you may see a change twice, but never miss one.

See [`crates/force-pubsub/README.md`](../../../crates/force-pubsub/README.md) and
[`examples/subscribe_events.rs`](../../../crates/force-pubsub/examples/subscribe_events.rs).
Design: [ADR-018](../../adr/018-force-pubsub-crate.md),
[ADR-056](../../adr/056-derived-structs-end-to-end.md).

## force-sync — Salesforce ↔ Postgres sync

**Bidirectional** Salesforce ↔ Postgres sync that puts correctness first. It runs capture,
planning, task leasing, apply routing, reconciliation and recovery. A record's identity is
`(tenant, object_name, external_id)`; Salesforce IDs and local IDs are links, not identity.
**Postgres is the only backend.** Not planned: SQLite, direct warehouse sinks, storage
plugins, or a hidden background supervisor. Warehouses should read from Postgres.

**Entry point:** `SyncEngine` (via `SyncEngineBuilder`) with explicit runtime steps —
`run_capture_postgres_once()`, `run_apply_once()`, `run_reconcile_once()`. Requires the embedded
migrations (`sync_journal`, `sync_link`, `sync_task`, `sync_checkpoint`, … via `migrate`).

See [`crates/force-sync/README.md`](../../../crates/force-sync/README.md) and the compile-checked
vertical slice in
[`examples/postgres_to_salesforce.rs`](../../../crates/force-sync/examples/postgres_to_salesforce.rs).
Design: [ADR-026](../../adr/026-force-sync-crate.md).

## force-lake — Salesforce → Iceberg snapshots and CDC

**One-way** sink that snapshots Salesforce objects into Apache Iceberg tables on Amazon S3
Tables. Data flows Salesforce → lake only; the lake never writes back. The pipeline is
`describe → Iceberg schema → Arrow schema → Bulk query → RecordBatch → Parquet bytes →
LakeCatalog::commit_snapshot`. Types map through `force::schema::generate_iceberg_schema`
(feature `schema`). Compound and `base64` columns are null in a snapshot, because Bulk API
2.0 cannot read them. Snapshots **append**: iceberg-rust has no row-level deletes. MSRV 1.92.

**Entry point:** `SnapshotSink::new(client, config, catalog)` then `snapshot_object("Account")`.
Config via `LakeConfig::builder()`; catalog is `MockCatalog` (in-memory test double) or
`S3TablesCatalog` (SigV4-signed S3 Tables REST).

```rust
use force_lake::{LakeConfig, MockCatalog, SnapshotSink};

let config = LakeConfig::builder()
    .namespace("analytics")
    .table_bucket_arn("arn:aws:s3tables:us-east-1:123456789012:bucket/lake")
    .warehouse("s3://lake/warehouse")
    .region("us-east-1")
    .target_objects(["Account", "Opportunity"])
    .build()?;
let sink = SnapshotSink::new(client, config, MockCatalog::new());
let report = sink.snapshot_object("Account").await?;
```

**CDC (feature `cdc`):** `CdcSink` follows `/data/{Object}ChangeEvent` through
`force-pubsub`, decodes the field bitmaps, folds each batch into one change per record
(re-reading gap events and compound fields by ID), appends it to `{Object}_changes` with
the replay ID as the commit's checkpoint, and applies it with an idempotent `MERGE` on
Athena (`AthenaMergeRunner`, or any `MergeRunner`).

```rust
use force_lake::cdc::{AthenaMergeRunner, CdcConfig, CdcSink, change_event_topic};
use force_lake::{LakeConfig, S3TablesCatalog};
use force_pubsub::{PubSubConfig, PubSubHandler};

let config = LakeConfig::builder()
    .namespace("analytics")
    .table_bucket_arn("arn:aws:s3tables:us-east-1:123456789012:bucket/lake")
    .warehouse("s3://lake/warehouse")
    .region("us-east-1")
    .build()?;
let catalog = S3TablesCatalog::from_config(&config).await?;
let merger = AthenaMergeRunner::from_config(&config).await?;
let target = merger.target().clone();
let pubsub = PubSubHandler::connect(client.session(), PubSubConfig::default()).await?;
let sink = CdcSink::new(client.clone(), config, CdcConfig::new(), catalog, merger, target);
let mut table = sink.open("Account").await?;
let events = pubsub
    .subscribe(&change_event_topic("Account"), table.resume().clone())
    .await?;
sink.follow(&mut table, events, &pubsub, Some(1)).await?;
```

See [`crates/force-lake/README.md`](../../../crates/force-lake/README.md).
Design: [ADR-030](../../adr/030-force-lake-crate.md) (snapshots),
[ADR-043](../../adr/043-force-lake-cdc.md) (CDC).

## force-marketingcloud — Marketing Cloud Engagement

REST client for **Marketing Cloud Engagement** (formerly ExactTarget). It does **not** depend
on `force`, because Marketing Cloud auth is different: per-tenant auth subdomain,
Installed-Package JSON client credentials, ~20-minute tokens with **no refresh token**, and
business-unit (MID) tenancy. Covers Transactional Messaging (email/SMS + status), Content
Builder Assets, Contacts, Data Extensions, Journeys (Interaction), Automations by
CustomerKey or id, and Package Manager jobs, plus raw calls (`raw_get` / `raw_post` /
`raw_request`). Feature `soap` adds `client.soap()`: untyped
SOAP retrieve with filters and paging, create, update, upsert, delete, perform and
describe ([ADR-048](../../adr/048-marketing-cloud-soap.md)).

**Entry point:** `MarketingCloudClient::builder()` (`.tenant_subdomain(...)`,
`.client_credentials(...)`, optional `.account_id(mid)`), then handler accessors like
`.transactional()` and `.journeys()`. Target a specific business unit per call with
`.for_business_unit("MID")`.

```rust
use force_marketingcloud::{MarketingCloudClient, Recipient, SendEmailRequest};

let client = MarketingCloudClient::builder()
    .tenant_subdomain("mc9xxxxxxxxxxxxxxxx")
    .client_credentials("client-id", "client-secret")
    .account_id("1234567") // optional default business unit (MID)
    .build()?;

let request = SendEmailRequest::new(
    "transactional_welcome",
    Recipient::new("contact-001", "jane@example.com"),
);
let response = client.transactional().send_email("MSG-KEY-123", &request).await?;

// start an automation by CustomerKey
client
    .automations()
    .run_once(&force_marketingcloud::AutomationRef::key("nightly-import"))
    .await?;

// feature "soap": SOAP-only objects such as subscribers
let subscribers = client
    .soap()
    .retrieve(&force_marketingcloud::RetrieveRequest::new("Subscriber", ["SubscriberKey", "Status"]))
    .await?;
```

See [`crates/force-marketingcloud/README.md`](../../../crates/force-marketingcloud/README.md).
Design: [ADR-034](../../adr/034-marketing-cloud-engagement-crate.md).
