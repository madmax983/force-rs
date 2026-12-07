# Streaming API

Subscribe to PushTopics, generic streaming channels, platform events and change events
over the classic Streaming API: CometD/Bayeux long polling on `/cometd/{version}`.

For new work prefer gRPC Pub/Sub ([`force-pubsub`](sibling-crates.md)). Use this
surface for orgs and PushTopics that still depend on CometD.

- **Feature flag:** `streaming`
- **Handler accessor:** `client.streaming()` → `StreamingHandler`
- **Endpoint:** `POST {instance}/cometd/68.0` (the client's API version)

## Subscribe

```rust
use force::api::streaming::{ReplayFrom, StreamingChannel};

let channel = StreamingChannel::new("/topic/AccountUpdates")?.replay_from(ReplayFrom::Earliest);
let mut subscription = client.streaming().subscribe(vec![channel]).await?;
while let Some(event) = subscription.next_event().await? {
    println!("{:?} {:?}", event.replay_id, event.sobject());
}
```

`subscribe` handshakes, subscribes every channel and returns a `StreamingSubscription`.
`next_event` long-polls `/meta/connect` and returns one event at a time. It returns
`Ok(None)` once the server says not to reconnect (`advice.reconnect = "none"`) or after
`disconnect()`.

| Channel prefix | Source |
|---|---|
| `/topic/` | PushTopic |
| `/u/` | Generic streaming channel |
| `/event/` | Platform event |
| `/data/` | Change Data Capture |

## Replay and reconnects

- Each channel starts at `ReplayFrom::Latest` (`-1`), `Earliest` (`-2`) or `After(id)`.
- Each delivered event moves its channel to `After(replay_id)`.
- A lost client (`403::Unknown client`, or `advice.reconnect = "handshake"`) gets a new
  handshake and resubscribes from the last delivered event, so no event is lost while
  it stays in the retention window (24 hours for PushTopics and generic events, 72 for
  platform and change events).
- Network errors retry with backoff (`StreamingConfig::reconnect_backoff`, doubling, up
  to 30 s). After `max_reconnects` failures in a row, `next_event` returns the error.

The handler sends the OAuth token on every request and keeps the `BAYEUX_BROWSER` cookie.
Refused handshakes and subscriptions are `ForceError::Api` with `error_code`
`BAYEUX_{code}` (for example `BAYEUX_400` for an unknown channel).

| Method | Purpose |
|---|---|
| `subscribe(channels)` | Handshake and subscribe |
| `next_event()` | Next event, reconnecting as needed |
| `unsubscribe(channel)` | Drop one channel |
| `disconnect()` | End the session |
| `channels()` / `client_id()` | Current replay positions and Bayeux client id |

WebSocket transport and PushTopic management are out of scope. Create PushTopics with
`client.rest().create("PushTopic", ...)` or the Metadata API.

## See also

- [ADR-047 — Streaming API over CometD long polling](../../adr/047-streaming-api-cometd.md)
- Rustdoc: `cargo doc --no-deps --features streaming --open` → `force::api::streaming`
