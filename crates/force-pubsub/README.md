# force-pubsub

[![Crates.io](https://img.shields.io/crates/v/force-pubsub.svg)](https://crates.io/crates/force-pubsub)
[![Documentation](https://docs.rs/force-pubsub/badge.svg)](https://docs.rs/force-pubsub)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](../../LICENSE-MIT)

**Salesforce Pub/Sub API (gRPC) client for Rust** — part of the [force-rs](https://github.com/madmax983/force-rs) workspace.

Subscribe to and publish Change Data Capture (CDC) events, Platform Events and custom channels over gRPC, with Avro encoding handled for you.

## Features

- **Subscribe** to CDC events, Platform Events, and custom channels with automatic Avro decoding
- **Publish** events with schema-aware Avro encoding and delivery confirmation
- **Change events**: `cdc::ChangeEvent::decode` parses `ChangeEventHeader` and decodes the
  `changedFields` / `nulledFields` / `diffFields` bitmaps into field names
- **Typed changes**: `changes::<Account>(replay)` returns each changed record as a struct that
  derives `force::SObject`, with `changed("Name")` and a position to restart from
- **Schema caching** in a concurrent `DashMap`
- **Reconnection** with configurable backoff, replay support, and managed resubscription
- **Authentication** via the `force` crate's `Session` (Client Credentials, JWT, etc.)

## Quick Start

```rust
use futures::StreamExt;
use force_pubsub::{PubSubConfig, PubSubHandler, ReplayPreset};

// `client` is an authenticated `force::client::ForceClient` (see the force crate docs)
let config = PubSubConfig::default();
let handler = PubSubHandler::connect(client.session(), config).await?;

// Subscribe to Change Data Capture events
let mut stream = handler
    .subscribe("/data/AccountChangeEvent", ReplayPreset::Latest)
    .await?;

while let Some(event) = stream.next().await {
    println!("Received: {:?}", event?);
}
```

Decode a change event's header and field bitmaps:

```rust
use force_pubsub::PubSubEvent;
use force_pubsub::cdc::ChangeEvent;

if let PubSubEvent::Event(message) = event {
    let schema = handler.event_schema(&message.schema_id).await?;
    let change = ChangeEvent::decode(&schema, message.payload)?;
    // e.g. UPDATE ["Name", "BillingAddress.City"] ["Phone"]
    println!(
        "{:?} {:?} {:?}",
        change.header.change_type, change.changed_fields, change.nulled_fields
    );
}
```

Or follow one object with typed records (feature `macros` of `force`):

```rust
use force_pubsub::ReplayPreset;

#[derive(Debug, serde::Deserialize, force::SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    name: String,
}

let mut changes = handler.changes::<Account>(ReplayPreset::Latest).await?;
while let Some(change) = changes.next().await {
    let change = change?;
    if change.changed("Name") {
        println!("{:?}: {:?}", change.record_id, change.record);
    }
    // Store `changes.position()` to restart from here with `ReplayPreset::Custom`.
}
```

- `record` is read from the org, so it can be newer than the change. It is `None` for a deleted
  record.
- `changed` is `true` when the event cannot say, for example for a formula.
- If `next` fails to read a record, call it again: nothing is lost.
- `record_id` is `None` for a gap that names no record. Load the object again.

## Dependencies

Auth and sessions come from the [`force`](https://crates.io/crates/force) crate.

## Live Contract Test

An ignored smoke test calls `GetTopic` and `GetSchema` on the live Pub/Sub endpoint:

```bash
SF_PUBSUB_TOPIC=/data/AccountChangeEvent \
cargo test -p force-pubsub --test live_salesforce_pubsub -- --ignored --test-threads=1
```

`SF_PUBSUB_ENDPOINT` defaults to `https://api.pubsub.salesforce.com:7443`. Auth uses the same variables as the `force` live tests.

## License

Licensed under either of [Apache License, Version 2.0](../../LICENSE-APACHE) or [MIT License](../../LICENSE-MIT) at your option.
