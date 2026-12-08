# ADR-047: Streaming API over CometD long polling

**Status:** Accepted
**Date:** 2026-12-07
**Deciders:** Mark

## Context

The roadmap carried the classic Streaming API from a vantage spec. Some orgs still rely
on PushTopics and generic streaming channels, which gRPC Pub/Sub
([ADR-018](018-force-pubsub-crate.md)) does not serve. The protocol is Bayeux 1.0 over
`POST /cometd/{version}`: handshake, subscribe, then repeated `/meta/connect` long polls
that the server holds for up to 110 seconds. Replay uses a `replay` extension that maps
each channel to a replay ID (`-1` new events, `-2` all retained events, or an event's
`replayId`).

## Decision

- A `streaming` feature in `force` (in `full`) with `client.streaming()`, not a sibling
  crate. It needs only `reqwest` and `serde_json`, which `force` already has, and it
  reuses the session's token, executor and 401 refresh.
- Long polling only. No WebSocket transport, so no new dependency.
- A pull API, `StreamingSubscription::next_event() -> Result<Option<StreamingEvent>>`,
  not a `Stream` or a callback. The caller owns the loop and back-pressure.
- The subscription owns replay state. Every delivered event moves its channel to
  `After(replay_id)`. On a lost client (`403::Unknown client` or
  `advice.reconnect = "handshake"`) it handshakes again and resubscribes from those
  positions, so a reconnect does not skip or replay events.
- Network failures retry with doubling backoff up to 30 s and
  `StreamingConfig::max_reconnects` attempts. `advice.reconnect = "none"` ends the
  stream with `Ok(None)`.
- Each connect request times out at the server's `advice.timeout` plus
  `StreamingConfig::poll_margin` (30 s), overriding the client's shorter default.
- The handler keeps cookies from `Set-Cookie` (Salesforce pins the session with
  `BAYEUX_BROWSER`) in a per-subscription jar.
- Bayeux failures are `ForceError::Api` with `error_code` `BAYEUX_{code}`, so the error
  enum does not change.
- `StreamingChannel::new` checks the prefix (`/topic/`, `/u/`, `/event/`, `/data/`) and
  characters before any request.

## Consequences

- Legacy CometD consumers can move to Rust without a hybrid stack.
- One subscription is one long-poll loop. Callers who want parallel consumers open more
  subscriptions, each with its own client ID.
- Salesforce limits concurrent CometD clients per org. The crate does not track that.
- The vantage spec `streaming-api.md` is closed by this ADR.
