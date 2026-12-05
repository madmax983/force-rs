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

See [`crates/force-pubsub/README.md`](../../../crates/force-pubsub/README.md) and
[`examples/subscribe_events.rs`](../../../crates/force-pubsub/examples/subscribe_events.rs).
Design: [ADR-018](../../adr/018-force-pubsub-crate.md).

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

## force-lake — Salesforce → Iceberg snapshot sink

**One-way** sink that snapshots Salesforce objects into Apache Iceberg tables on Amazon S3
Tables. Data flows Salesforce → lake only; the lake never writes back. The pipeline is
`describe → Iceberg schema → Arrow schema → Bulk query → RecordBatch → Parquet bytes →
LakeCatalog::commit_snapshot`. Types map through `force::schema::generate_iceberg_schema`
(feature `schema`). It takes **snapshots, not CDC**, and only **appends or overwrites whole
partitions**: no row-level deletes (upsert/`MERGE` via Athena is deferred). MSRV 1.92.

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

See [`crates/force-lake/README.md`](../../../crates/force-lake/README.md).
Design: [ADR-030](../../adr/030-force-lake-crate.md).

## force-marketingcloud — Marketing Cloud Engagement

REST client for **Marketing Cloud Engagement** (formerly ExactTarget). It does **not** depend
on `force`, because Marketing Cloud auth is different: per-tenant auth subdomain,
Installed-Package JSON client credentials, ~20-minute tokens with **no refresh token**, and
business-unit (MID) tenancy. Covers Transactional Messaging (email/SMS + status), Content
Builder Assets, Contacts, Data Extensions and Journeys (Interaction), plus raw calls
(`raw_get` / `raw_post` / `raw_request`). No SOAP.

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
```

See [`crates/force-marketingcloud/README.md`](../../../crates/force-marketingcloud/README.md).
Design: [ADR-034](../../adr/034-marketing-cloud-engagement-crate.md).
