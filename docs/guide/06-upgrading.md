# Upgrading

Guide for upgrading between `force` releases: what breaks and the minimal
before/after fix, so upgrading is a search-and-replace instead of an
archaeology dig through [CHANGELOG.md](../../CHANGELOG.md).

## 0.5 → 0.6 (jiff, durable sync)

See [ADR-038](../adr/038-jiff-date-time.md) and the CHANGELOG `Breaking` list.

### 1. `chrono` → `jiff`

Public times are `jiff::Timestamp`, not `chrono::DateTime<Utc>`:
`AccessToken::issued_at`/`expires_at`,
`force_marketingcloud::AccessToken::hard_expires_at`,
`SoapHandler::get_server_timestamp`, and in `force-sync`
`ChangeEnvelope::new`/`observed_at`, `LeasedTask::lease_until` and the
`next_attempt_at` argument of `PgStore::retry_task*`. Durations are
`jiff::SignedDuration`. `force`, `force-marketingcloud` and `force-sync`
re-export `jiff`, so `use force::jiff::Timestamp;` needs no new dependency.

Before (0.5):

```rust,ignore
let at: Option<chrono::DateTime<chrono::Utc>> = token.expires_at();
let soon = token.is_expired_with_buffer(chrono::Duration::seconds(60));
```

After (0.6):

<!-- onramp-fragment: upgrade_jiff_timestamps -->
```rust
use force::jiff::{SignedDuration, Timestamp};
let at: Option<Timestamp> = token.expires_at();
let soon = token.is_expired_with_buffer(SignedDuration::from_secs(60));
println!("expires at {at:?}, expiring soon: {soon}");
```

`Utc::now()` becomes `Timestamp::now()`, and RFC 3339 strings parse with
`s.parse::<Timestamp>()`.

### 2. `PubSubEvent::KeepAlive` has a field

`force-pubsub`'s keepalive now carries `latest_replay_id`. Match it as
`PubSubEvent::KeepAlive { .. }`, or store the replay ID to resume a quiet
channel with no gap.

### 3. force-sync `durable` needs Rust 1.88+

The new opt-in `durable` feature follows the autumn-harvest MSRV. Builds
without it are unaffected.

## 0.4 → 0.5 (Winter '27, API v68.0)

See [ADR-035](../adr/035-winter-27-v68-adoption.md) and the CHANGELOG `Breaking` list.

1. **Default API version is v68.0.** Code that pins `api_version` does not
   change. Tests that mock `/services/data/v67.0/...` with the default config
   must use `v68.0`, or pin `api_version: "v67.0"`.
2. **`JobOperation` has two new variants** (`Refresh`, `ConsentImport`). A
   `match` without a `_` arm does not compile. Add the arms or a `_` arm.
3. **`AuthenticationError` has a new variant** (`UnsupportedTokenType`). Same
   fix as item 2.
4. **`CreateJobRequest` with an empty `object`** no longer sends `"object":""`.
   Set `object` for every operation except `ConsentImport`.
5. **`GraphqlRequest` sends `operationName`.** Before, it sent
   `operation_name`, which the server ignored. If you assert on the request
   body in tests, change the key.
6. **DPoP tokens fail early.** If an app has "Require DPoP" on, token fetch
   now returns `AuthenticationError::UnsupportedTokenType`, and no API request
   is sent. Turn the setting off for apps that `force-rs` uses.
7. **SOAP and `latest`.** The SOAP handler rejects `api_version = "latest"`.
   Pin a number for SOAP.
8. **Agent API IDs.** Agent and session IDs must match `[A-Za-z0-9_-]`.

## 0.3 → 0.4

0.4.0 made three semver-breaking API-shape corrections, all found by live-org
contract testing: the old shapes compiled but could not deserialize a real
org's response. If your code accessed any of these three directly, upgrading
breaks the build until you apply the matching fix below. It also raised the
workspace's minimum supported Rust version, which is a separate, more common
way this upgrade breaks a build.

### 0. Minimum supported Rust version: 1.85 → 1.92

0.3.0's workspace built on Rust 1.85; 0.4.0 raised the floor to **1.92**
(`crates/force/Cargo.toml` inherits `rust-version = "1.92"` from the
workspace). If your toolchain is older, `cargo build`/`cargo check` fails
immediately with an MSRV error naming `force`, before any of the API changes
below are reached. Fix:

```
rustup update stable
rustup override set stable   # or pin 1.92+ explicitly
```

See [Release and Versioning: MSRV policy](05-release-and-versioning.md#msrv-policy).

### 1. `OrgLimits` fields are now `Option`-wrapped

Real orgs omit some limits from the response (not every edition returns
`DailyBatchApexExecutions`, for example), so every named field on `OrgLimits`
moved from a bare `LimitInfo` to `Option<LimitInfo>`.

Before (0.3), accessed directly:

```rust,ignore
let limits = client.rest().limits().await?;
println!("{}/{}", limits.daily_api_requests.remaining, limits.daily_api_requests.max);
```

After (0.4), the field must be unwrapped or matched:

<!-- onramp-fragment: upgrade_org_limits -->
```rust
let limits = client.rest().limits().await?;
if let Some(daily) = &limits.daily_api_requests {
    println!("{}/{}", daily.remaining, daily.max);
}
```

### 2. `RecordDefaultsRepresentation.object_info` → `object_infos`

The UI API's record-defaults payload actually returns a map of object infos
(one per referenced object on the layout), not a single value. The field was
renamed to its real, plural shape.

Before (0.3), a single value:

```rust,ignore
let defaults = client.ui().create_defaults("Account").await?;
let account_info = defaults.object_info;
```

After (0.4), look up by API name in the map:

<!-- onramp-fragment: upgrade_object_infos -->
```rust
let defaults = client.ui().create_defaults("Account").await?;
let account_info = defaults.object_infos.get("Account");
```

### 3. GraphQL `query_raw` now returns `Err` on GraphQL errors

Previously, a response carrying `errors` alongside null-filled `data` came
back as `Ok(Value::Null)`-shaped data — the `?` operator never caught
anything, and callers had to inspect the raw JSON themselves to notice a
partial failure. `query_raw` is the one method this affects: it now surfaces
a non-empty `errors` array as `Err(ForceError::GraphQL(_))`, instead of
silently returning it. If you need to inspect partial success (both `data`
and `errors` present) rather than treat any error as fatal, use
`query_with_errors`, which returns the full envelope and never errors on
your behalf.

Before (0.3), a partial failure was silent:

```rust,ignore
let data = client.graphql().query_raw(query, None).await?;
// `data` could be null-filled here even though the request partially
// failed -- nothing above ever returned `Err`.
```

After (0.4), the same `?` now catches it:

<!-- onramp-fragment: upgrade_query_raw -->
```rust
let data = client.graphql().query_raw(query, None).await?;
// If the response carried GraphQL errors, this line never runs: the `?`
// above already returned `Err(ForceError::GraphQL(_))`.
println!("{data}");
```

## See also

- [CHANGELOG.md](../../CHANGELOG.md) — full per-release change list.
- [API Stability and SemVer Policy](../governance/api-stability-policy.md)
- [Release and Versioning](05-release-and-versioning.md)
