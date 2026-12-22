# Upgrading

What breaks in each `force` release, with a before/after fix. The full change list is
in [CHANGELOG.md](../../CHANGELOG.md).

## 0.6 → next release (typed IDs and API version)

See [ADR-052](../adr/052-typed-ids-and-api-version.md) and the CHANGELOG `Breaking` list,
which also covers new enum variants and struct fields.

### 1. IDs in URLs and `ClientConfig::api_version` are typed

Before (0.6):

```rust,ignore
let config = ClientConfig { api_version: "v68.0".to_string(), ..Default::default() };
let job = client.bulk().get_job("750000000000001AAA").await?;
let prospect = client.account_engagement(bu).get_prospect("42", "id,email").await?;
```

After:

<!-- onramp-fragment: upgrade_typed_ids -->
```rust
use force::config::ClientConfig;
use force::types::{ApiVersion, SalesforceId};

let config = ClientConfig { api_version: ApiVersion::V68.into(), ..Default::default() };
let job = client.bulk().get_job(&SalesforceId::new("750000000000001AAA")?).await?;
let prospect = client
    .account_engagement("0Uv000000000001AAA")
    .get_prospect(42.into(), "id,email")
    .await?;
println!("{config:?} {:?} {:?}", job.state, prospect.email);
```

- `"latest"` becomes `ApiVersionSetting::Latest`. Parse other strings with
  `s.parse::<ApiVersionSetting>()?`.
- IDs in responses (`JobInfo::id`, `ReportInstance::id`, `FavoriteRepresentation::id`, ...)
  have the same types, so `get_job(&job.id)` needs no change. Use `id.as_str()` for a `&str`.
- IDs in your mock responses must be well formed: 15 or 18 letters and digits, with a valid
  checksum at 18.

### 2. force-sync task and journal IDs are typed

`PgStore` methods, `LeasedTask::task_id`, `DeadLetter::task_id`, `DriftItem::journal_id` and
`AppendResult::Inserted` use `TaskId` and `JournalId`, not `i64`. Wrap a stored integer with
`TaskId::new(n)` and read it with `id.get()`. The database schema does not change.

### 3. `QueryLocator` is removed

Nothing in the crate used it. Pass `QueryResult::next_records_url` to `query_more`.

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

The opt-in `durable` feature inherits autumn-harvest's MSRV. Builds without it
do not change.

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

0.4.0 raised the MSRV and fixed three API shapes that compiled but could not
deserialize a real org's response (found by live-contract tests). Code that uses
any of the three fails to build until you apply its fix below.

### 0. Minimum supported Rust version: 1.85 → 1.92

0.4.0 needs Rust **1.92** (`crates/force/Cargo.toml` inherits
`rust-version = "1.92"`). On an older toolchain, `cargo build` fails at once with an
MSRV error naming `force`. Fix:

```
rustup update stable
rustup override set stable   # or pin 1.92+ explicitly
```

See [Release and Versioning: MSRV policy](05-release-and-versioning.md#msrv-policy).

### 1. `OrgLimits` fields are now `Option`-wrapped

Every named field on `OrgLimits` changed from `LimitInfo` to `Option<LimitInfo>`,
because orgs omit some limits (not every edition returns
`DailyBatchApexExecutions`).

Before (0.3):

```rust,ignore
let limits = client.rest().limits().await?;
println!("{}/{}", limits.daily_api_requests.remaining, limits.daily_api_requests.max);
```

After (0.4), unwrap or match:

<!-- onramp-fragment: upgrade_org_limits -->
```rust
let limits = client.rest().limits().await?;
if let Some(daily) = &limits.daily_api_requests {
    println!("{}/{}", daily.remaining, daily.max);
}
```

### 2. `RecordDefaultsRepresentation.object_info` → `object_infos`

The record-defaults payload returns a map with one object info per object on the
layout, not a single value.

Before (0.3):

```rust,ignore
let defaults = client.ui().create_defaults("Account").await?;
let account_info = defaults.object_info;
```

After (0.4), look up by API name:

<!-- onramp-fragment: upgrade_object_infos -->
```rust
let defaults = client.ui().create_defaults("Account").await?;
let account_info = defaults.object_infos.get("Account");
```

### 3. GraphQL `query_raw` now returns `Err` on GraphQL errors

`query_raw` now returns a non-empty `errors` array as
`Err(ForceError::GraphQL(_))`. In 0.3 it returned `Ok` with null-filled `data`, so
`?` missed partial failures. To inspect partial success (both `data` and `errors`),
use `query_with_errors`, which returns the full envelope and never errors on
GraphQL errors.

Before (0.3), the failure was silent:

```rust,ignore
let data = client.graphql().query_raw(query, None).await?;
// `data` could be null-filled here even though the request partially
// failed -- nothing above ever returned `Err`.
```

After (0.4), `?` catches it:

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
