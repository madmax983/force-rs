# Operations

## Config

```rust
use std::time::Duration;
use force::client::ForceClientBuilder;
use force::config::{ClientConfig, Environment};
use force::types::ApiVersion;

let config = ClientConfig {
    api_version: ApiVersion::V68.into(),
    environment: Environment::Production,
    timeout: Duration::from_secs(30), // for each attempt, not the whole call
    max_retries: 3,
};
let client = ForceClientBuilder::new().config(config).authenticate(auth).build().await?;
```

Defaults: `v68.0`, `Production`, 30 s, 3 retries. No `ClientConfig::builder()`.

## Retries

| Case | Behavior |
|---|---|
| GET timeout, transport error, 503 | Retried up to `max_retries`. Backoff 500 ms, doubles, max 30 s. |
| POST, PATCH, PUT, DELETE | Not retried. |
| `upsert_idempotent` | Retried like a read. |
| 401 | Token refreshed, request sent once more. A second 401 is `StatusError { status_code: 401 }`. |
| 429 | `HttpError::RateLimitExceeded { retry_after_seconds }`. You back off. |

## Error tree

`ForceError`:

- `Authentication(AuthenticationError)`: `TokenRequestFailed`, `InvalidCredentials`,
  `TokenExpired`, `TokenRefreshFailed`, `InvalidToken`, `JwtCreationFailed`,
  `InvalidJwtConfig`.
- `Http(HttpError)`: `RequestFailed`, `StatusError { status_code, message }`,
  `RateLimitExceeded`, `Timeout`, `InvalidUrl`, `RequestBuildError`, `PayloadTooLarge`,
  `ApiVersionRetired { api_version, message }` (410 on a version below v55; set a newer
  `api_version`, check with `err.is_api_version_retired()`).
- `Api(ApiError)`: `{ message, error_code, fields }` from the Salesforce error body.
- `Config`, `Serialization`, `InvalidId`, `InvalidInput`, `Io`, `NotImplemented`.
- Feature-gated: `GraphQL`, `Cpq`, `Soap`.

## First-run errors

| Message has | Fix |
|---|---|
| `invalid_client_id`, `invalid_client` | Copy the key and secret again. New apps take a few minutes. |
| `no client credentials user` | Set Run As on the app's Client Credentials policy. |
| `invalid_grant` | Turn the flow on. Check production vs sandbox vs My Domain URL. |
| `API_DISABLED_FOR_ORG` | Give the user API Enabled. Use an edition with API access. |
| `MALFORMED_QUERY` | Check fields with `describe`. |
| `NOT_FOUND` | Custom objects end in `__c`. Check the API version. |

## API version

```rust
use force::config::ClientConfig;
use force::types::{ApiVersion, ApiVersionSetting};

let pinned = ClientConfig { api_version: ApiVersion::V66.into(), ..Default::default() };
let from_env: ApiVersionSetting = "v66.0".parse()?; // or "latest"; "66.0" is an error
let v: ApiVersion = "v66.0".parse()?;
assert!(v.is_tested()); // tested range: V55..=V68
```

## Observability

`tracing` span `force_http_request` with method, path (no query string) and class.
Set `RUST_LOG=force=info`. For metrics, use `TelemetryHooks` on `HttpExecutor`.
