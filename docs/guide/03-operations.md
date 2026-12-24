# Operations

How the HTTP layer handles timeouts, retries, rate limits, pooling, token refresh,
errors, API versions and observability. The knobs are on `ClientConfig`
(`crates/force/src/config.rs`) and `HttpExecutor` (`crates/force/src/http/executor.rs`).

`ClientConfig` is a plain struct with public fields; build it with a literal and
`..Default::default()`. There is no `ClientConfig::builder()`.

<!-- onramp-fragment: ops_client_config -->
```rust
use std::time::Duration;
use force::client::ForceClientBuilder;
use force::config::{ClientConfig, Environment};
use force::types::ApiVersion;

let config = ClientConfig {
    api_version: ApiVersion::V68.into(),
    environment: Environment::Production,
    timeout: Duration::from_secs(30),
    max_retries: 3,
};

let client = ForceClientBuilder::new()
    .config(config)
    .authenticate(auth)
    .build()
    .await?;
```

Defaults (`ClientConfig::default`): `api_version = v68.0`, `environment =
Production`, `timeout = 30s`, `max_retries = 3`.

## Timeouts

`timeout` is a **per-attempt** limit, not a budget for the whole call: each retry gets
a fresh window. A timeout returns `HttpError::Timeout { timeout_seconds }`, which is
retried (see below). The builder (`crates/force/src/client/builder.rs`) applies
`ClientConfig.timeout` twice:

- `reqwest::Client::builder().timeout(config.timeout)` — the reqwest end-to-end
  request timeout.
- `HttpExecutor::with_client(client, max_retries, config.timeout)` — the
  executor wraps each attempt in `tokio::time::timeout(self.timeout, ...)`.

There is **no connect timeout** in `ClientConfig`; reqwest's default applies. The
base backoff is `500ms` (`BASE_BACKOFF_MS`); only `HttpExecutor::with_base_backoff`
changes it.

## Retries & backoff

`RetryPolicy` (`crates/force/src/http/retry.rs`) sets retry counts per request class:

| Class | `RetryPolicy` field | Source |
| --- | --- | --- |
| `Read` (GET/HEAD/OPTIONS/TRACE) | `read_max_retries` | `classify_request` |
| `IdempotentMutation` | `idempotent_mutation_max_retries` | explicit opt-in |
| `Mutation` (POST/PATCH/PUT/DELETE/CONNECT) | `mutation_max_retries` | `classify_request` |

The builder calls `HttpExecutor::with_client(client, max_retries, timeout)`, which
uses `RetryPolicy::new(max_retries, 0)`. So by default:

- **Reads** retry up to `config.max_retries` (default 3).
- **Mutations** retry **0** times, so a write never runs twice by accident.
  `execute_anonymous` counts as a mutation even where it is a `GET` (below v69.0).
- `idempotent_mutation_max_retries` defaults to `read_max_retries`. To retry a POST,
  mark it idempotent with `RetryPolicy::with_idempotent_mutation_retries` and send
  it through `execute_response_with_retry_class`.

**What is retried** (`retry_loop` / `is_retryable_error`):

- `HttpError::Timeout` (per-attempt timeout).
- Transport `HttpError::RequestFailed(reqwest::Error)` that is not a builder,
  redirect, or status error (i.e. connect/read failures).
- HTTP `503 Service Unavailable`.

**Not counted as retries:** `401` (one refresh and retry, below) and `429` (returned
as an error, see Rate limiting).

**Backoff** is exponential with a 30s ceiling
(`exponential_backoff(attempt, base)` = `base * 2^attempt`, capped at
`MAX_BACKOFF_MS = 30_000`, or `base` if `base` is larger). With the `500ms` default:

```
500, 1000, 2000, 4000, 8000, 16000, 30000  (capped)
```

Each retry sleeps `tokio::time::sleep(backoff)` and emits a `tracing::warn!`
carrying `retry.attempt`, `http.status_code`, `retry.backoff_ms`.

Tune `max_retries` per client via `ClientConfig`. See the
[retry-tuning runbook](../runbooks/retry-tuning.md).

## Rate limiting

A `429` is **not** retried. `handle_rate_limit`:

1. Parses the `Retry-After` response header via `parse_retry_after` (integer
   seconds; missing/invalid → `60`).
2. Returns `HttpError::RateLimitExceeded { retry_after_seconds }`.

The caller backs off and retries after `retry_after_seconds`. A `429` means the org's
rolling **24-hour** request allocation (`REQUEST_LIMIT_EXCEEDED`) is spent, not that
one request was throttled, so local retries will not help. In an incident, stop
non-critical callers and honor `Retry-After`. See the
[rate-limit incident runbook](../runbooks/rate-limit-incident.md).

## Connection pooling

`AuthenticatedBuilder::build` creates one `reqwest::Client` with a keep-alive pool.
The `Session` and every handler share clones of it (`Arc`-backed), so all calls reuse
TCP and TLS connections.

Pool size and idle limits are reqwest's defaults; `ClientConfig` does not expose them.
To change them, build the executor with
`HttpExecutor::with_client(custom_reqwest_client, ...)`.

## Token refresh in the request path

`retry_loop` refreshes the token inline, outside the retry counter:

1. Every attempt injects `Authorization: Bearer <token>`
   (`inject_auth_header`).
2. On `401 Unauthorized`, if a refresh has **not** already been attempted for
   this call, the executor invokes the `refresh_token` callback (backed by the
   `TokenManager`), re-injects the new bearer header, and retries **once**.
3. If the retried request also returns `401`, `execute` maps it to
   `HttpError::StatusError { status_code: 401, message: "Unauthorized after
   token refresh" }` rather than looping.

Callers never see an expired token. Which flows have refresh tokens:
[Choosing an auth flow](02-choosing-an-auth-flow.md).

## Error taxonomy & handling

Every fallible call returns `force::error::Result<T>` (`Result<T, ForceError>`).
`ForceError` (`crates/force/src/error.rs`):

| Variant | Payload | Meaning |
| --- | --- | --- |
| `Authentication` | `AuthenticationError` | Token/credential failures. |
| `Http` | `HttpError` | Transport, status, timeout, rate-limit. |
| `Api` | `ApiError` | Salesforce error body (`errorCode`/`message`/`fields`). |
| `Config` | `ConfigError` | Missing/invalid configuration, env vars. |
| `Serialization` | `SerializationError` | JSON/CSV/format failures. |
| `InvalidId` | `SalesforceIdError` | 15/18-char ID validation. |
| `InvalidInput` | `String` | Bad argument to an API method. |
| `Io` | `std::io::Error` | I/O. |
| `NotImplemented` | `String` | Unimplemented surface. |
| `GraphQL` *(feature `graphql`)* | `GraphqlErrorResponse` | GraphQL envelope errors. |
| `Cpq` *(feature `cpq`)* | `CpqErrorResponse` | CPQ service errors. |

Sub-taxonomies:

- **`AuthenticationError`**: `TokenRequestFailed`, `InvalidCredentials`,
  `TokenExpired`, `TokenRefreshFailed`, `InvalidToken`, and (feature `jwt`)
  `JwtCreationFailed`, `InvalidJwtConfig`.
- **`HttpError`**: `RequestFailed(reqwest::Error)`, `StatusError { status_code,
  message }`, `RateLimitExceeded { retry_after_seconds }`, `Timeout {
  timeout_seconds }`, `InvalidUrl`, `RequestBuildError`, `PayloadTooLarge {
  limit_bytes }`.
- **`ApiError`**: struct `{ message, error_code, fields }`. Salesforce error
  arrays are parsed by `parse_api_error`; the first element's `errorCode`,
  `message`, and `fields` are formatted into the error.
- **`ConfigError`**: `MissingValue`, `InvalidValue { field, reason }`, `EnvVar`.
- **`SerializationError`**: `Json`, `InvalidFormat`, and (feature `bulk`) `Csv`.

Match the top-level variant, then the `HttpError` for retry decisions:

<!-- onramp-fragment: ops_error_handling -->
```rust
use force::api::RestOperation; // brings `query` into scope
use force::error::{ForceError, HttpError, AuthenticationError};

match client.rest().query::<serde_json::Value>(soql).await {
    Ok(result) => { /* ... */ }

    // Org-wide 24h limit hit: back off for the advertised window.
    Err(ForceError::Http(HttpError::RateLimitExceeded { retry_after_seconds })) => {
        tokio::time::sleep(std::time::Duration::from_secs(retry_after_seconds)).await;
    }

    // Per-attempt timeout after retries were exhausted.
    Err(ForceError::Http(HttpError::Timeout { timeout_seconds })) => {
        tracing::warn!(timeout_seconds, "request timed out");
    }

    // Non-2xx Salesforce response (401 after refresh, 4xx/5xx).
    Err(ForceError::Http(HttpError::StatusError { status_code, message })) => {
        tracing::error!(status_code, %message, "salesforce returned an error status");
    }

    // Refresh exhausted / credentials rejected.
    Err(ForceError::Authentication(AuthenticationError::TokenRefreshFailed(msg))) => {
        tracing::error!(%msg, "token refresh failed; rotate or re-auth");
    }

    // Parsed Salesforce API error body.
    Err(ForceError::Api(api)) => {
        tracing::error!(code = %api.error_code, msg = %api.message, "api error");
    }

    Err(other) => return Err(other.into()),
}
```

`429` gives `RateLimitExceeded`, a per-attempt timeout gives `Timeout`, and any other
non-2xx gives `StatusError` with the Salesforce `errorCode` and `message` in `message`.

## API version pinning

`ClientConfig.api_version` is an `ApiVersionSetting`: `Pinned(ApiVersion)` or `Latest`. The
default is `ApiVersion::DEFAULT` = **`v68.0`** (Winter '27), from
`crates/force/src/types/api_version.rs`.

To read it from a string or environment variable, use `"v66.0".parse::<ApiVersionSetting>()?`.
It accepts `vX.0` and `latest`, and rejects `66.0`.

`ApiVersionSetting::Latest` sends requests to `/services/data/latest/`,
where the server picks the newest version. Use it only in scripts; pin a number in
production. `client.rest().versions()` lists the org's versions.

Pin per client:

<!-- onramp-fragment: ops_pin_api_version -->
```rust
use force::config::ClientConfig;
use force::types::ApiVersion;

let config = ClientConfig { api_version: ApiVersion::V66.into(), ..Default::default() };
```

`ApiVersion` provides validation and a support contract:

- Parse/format: `"v60.0".parse::<ApiVersion>()`, `Display` → `v60.0`,
  `major()` → `60`. Parsing rejects a missing `v` prefix, a missing `.0`
  suffix, or a zero/non-numeric major.
- Constants: `V55`..`V69`, `MIN_SUPPORTED = V55`, `MAX_TESTED = V68`,
  `DEFAULT = V68`. `V69` (Spring '27) becomes the default once production orgs
  have it. `release_name()` → for example `"Winter '27"`.
- Tiers via `support_tier()` → `ApiVersionSupportTier`:
  - `Tested` — within `[V55, V68]` (`is_tested()`).
  - `SupportedUntested` — `>= V55` but above `MAX_TESTED` (`is_supported()`
    true, `is_tested()` false).
  - `Unsupported` — below `V55`.

Check a version's tier before you pin it. Upgrades:
[API version upgrade runbook](../runbooks/salesforce-api-version-upgrade.md). If the
upgrade also rotates credentials:
[auth credential rotation runbook](../runbooks/auth-credential-rotation.md).

## Observability

Structured `tracing` for diagnostics, plus optional hooks for metrics
([ADR-012](../adr/012-http-layer-refactoring.md)).

### Tracing

`execute_response_with_retry_class` opens a `force_http_request` info span with:

- `http.method`
- `http.path` (path only; query string excluded)
- `request.class` (`read` / `idempotent_mutation` / `mutation`)

Within that span the executor emits:

- On each retry — `tracing::warn!("retrying request after transient failure")`
  with `retry.attempt`, `http.status_code`, `retry.backoff_ms`.
- On completion — `tracing::info!("request completed")` with
  `http.status_code`, `retries`, `elapsed_ms`, `error.kind`.

Subscribe with `tracing-subscriber`:

<!-- onramp-fragment: ops_tracing_subscriber -->
```rust
tracing_subscriber::fmt()
    .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
    .init();
```

`RUST_LOG=force=info` (or `debug`) captures request spans and completion events.

### Telemetry hooks

For metrics without log parsing, register `TelemetryHooks`
(`crates/force/src/http/telemetry.rs`) with `HttpExecutor::with_telemetry_hooks`:

- `on_retry(&RetryEvent)` — `method`, `path`, `request_class`, `attempt`,
  `status_code`, `backoff_ms`.
- `on_complete(&RequestCompletion)` — `method`, `path`, `request_class`,
  `status_code: Option<u16>`, `error_kind: Option<RequestErrorKind>`,
  `retries`, `elapsed_ms`.

`RequestErrorKind` is `Timeout`, `Transport` or `RateLimited`. Both events carry only
the URL **path**, never the query string, so tokens and record IDs in query
parameters do not reach metrics.
