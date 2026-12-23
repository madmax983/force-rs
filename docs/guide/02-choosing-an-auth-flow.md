# Choosing an Auth Flow

Pick a flow from the table below. Each authenticator implements the
[`Authenticator`](../adr/002-authentication-strategy.md) trait and goes into the
builder with `.authenticate(auth)`. Every flow except client credentials needs a
feature:

```toml
force = { version = "...", features = ["jwt"] }   # or auth_code, saml_bearer, device_flow, username_password, data_cloud
```

## Decision guide

| Caller / scenario | Flow | Feature flag | Refresh token? |
| --- | --- | --- | --- |
| Server-to-server integration, no user context | Client Credentials | built-in (none) | No — re-auth |
| Backend/daemon with a Connected App X.509 cert | JWT Bearer | `jwt` | No — re-auth |
| Enterprise IdP that signs SAML assertions (no secret in the app) | SAML Bearer Assertion | `saml_bearer` | No — new assertion |
| Interactive / browser / CLI / native app | Authorization Code + PKCE | `auth_code` | Yes (request `refresh_token` scope) |
| Headless CLI, SSH session or device with no browser | Device Flow | `device_flow` | Yes (request `refresh_token` scope) |
| Legacy password integration (org still requires it) | Username-Password | `username_password` | Yes (if org returns one) |
| Data Cloud (CDP) SQL / query | Data Cloud token exchange | `data_cloud` | No — re-exchange |
| Marketing Cloud Engagement REST | Installed Package (client credentials) | `force-marketingcloud` crate | No — re-auth |
| Agentforce Models / Agent API | Client Credentials via an **External Client App** | built-in (`models` / `agent_api` handlers) | No — re-auth |

Default to **Client Credentials** for machine-to-machine. Use **JWT Bearer** when you
hold a certificate and must act as a specific user. Do not use Username-Password for
new work; Salesforce deprecated it.

---

## Client credentials (built-in, no feature)

**When to use:** headless server-to-server integrations that run as the Connected
App's user. No user interaction, no certificate.

**Feature gate:** none — always compiled.

**Credentials:** `client_id`, `client_secret`, and the org token URL (or a My
Domain base URL).

<!-- onramp-fragment: client_credentials -->
```rust
use force::auth::ClientCredentials;
use force::client::ForceClientBuilder;

let auth = ClientCredentials::new_my_domain(
    client_id,
    client_secret,
    "https://my-org.my.salesforce.com",
);
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

Constructors: `ClientCredentials::new(client_id, client_secret, token_url)`,
`new_my_domain(client_id, client_secret, my_domain_url)`,
`new_production(client_id, client_secret)`,
`new_sandbox(client_id, client_secret)`. Override the internal HTTP client with
`.with_client(reqwest_client)`.

**Gotchas:**
- No refresh token is issued. On expiry the `TokenManager` re-runs
  `authenticate()` — same credentials, new token.
- Requires the Connected App to have the *Client Credentials* flow enabled and a
  run-as user assigned.

---

## JWT Bearer (feature: `jwt`)

**When to use:** backends that hold an RSA private key whose certificate is uploaded
to a Connected App. Acts as a specific `username` with no login and no secret in the
request.

**Feature gate:** `jwt`.

**Credentials:** `client_id` (consumer key), Salesforce `username`, and the RSA
private key in PEM form. The audience is the login host.

<!-- onramp-fragment: jwt_bearer -->
```rust
use force::auth::JwtBearerFlow;
use force::client::ForceClientBuilder;

let private_key = std::fs::read_to_string("server.key")?;
let auth = JwtBearerFlow::new_production(client_id, "user@example.com", private_key)?;
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

Constructors: `JwtBearerFlow::new(client_id, username, private_key_pem, audience,
token_url)` returns `Result` (the PEM is parsed eagerly), plus
`new_production(...)` and `new_sandbox(...)`. `.with_client(...)` overrides the
HTTP client.

**Gotchas:**
- `new*` returns `Result` — an invalid PEM fails at construction with
  `AuthenticationError::InvalidJwtConfig`, not at first request.
- The user must have pre-authorized the Connected App (or admin-approved it) or
  the assertion is rejected.
- No refresh token; expiry triggers a fresh JWT assertion.

---

## SAML Bearer Assertion (feature: `saml_bearer`)

**When to use:** your identity provider (or your own signing code) issues signed
SAML 2.0 assertions, and policy forbids long-lived client secrets in the
integration. The assertion is exchanged for an access token
([RFC 7522](https://www.rfc-editor.org/rfc/rfc7522)).

**Feature gate:** `saml_bearer`.

**Credentials:** a signed SAML assertion per token request. The Connected App
holds the IdP certificate. This crate does not build or sign assertions.

<!-- onramp-fragment: saml_bearer -->
```rust
use force::auth::{SamlAssertion, SamlBearerFlow};
use force::client::ForceClientBuilder;

let auth = SamlBearerFlow::from_fn_production(|| async {
    let xml = std::fs::read_to_string("assertion.xml")?;
    Ok(SamlAssertion::xml(xml))
});
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

Constructors: `SamlBearerFlow::from_fn(f, token_url)`, `from_fn_production(f)`,
`from_fn_sandbox(f)`, `new(provider, token_url)` with your own
`SamlAssertionProvider`, and `with_assertion(assertion, token_url)` for a single
assertion. `SamlAssertion::xml(..)` base64url-encodes XML;
`SamlAssertion::encoded(..)` takes an already-encoded value and returns `Result`.

**Gotchas:**
- Salesforce never issues a refresh token here. On expiry the provider is called
  again, so return a newly signed assertion each time: assertions are short-lived
  and usually single-use. `with_assertion` fails on the first refresh once its
  assertion is spent.
- A rejected assertion returns `AuthenticationError::TokenRequestFailed` whose
  message starts with `SAML bearer assertion rejected` (often `invalid_grant`:
  expired, wrong audience or recipient, or a certificate the Connected App does
  not trust).
- Assertions over 1 MiB are refused before any request.

---

## Device Flow (feature: `device_flow`)

**When to use:** a CLI over SSH, a container or a device with no browser. The
app shows a short code; the user enters it at a Salesforce URL on any other
device. No redirect URI, no secret in the app.

**Feature gate:** `device_flow`.

**App:** a local **External Client App**. Since 2026-11-30 Salesforce
[rejects this flow](https://help.salesforce.com/s/articleView?id=005461280&type=1)
from Connected Apps, packaged apps and any app that does not meet all of these:

- *Distribution State* is **Local**.
- **Enable Device Flow** is on, and no other OAuth flow is.
- The callback URL is `https://localhost`, a custom URL scheme, your My Domain, a
  custom domain set up in the org, or a Salesforce domain. The flow never calls it.

Add the `refresh_token` scope to stay signed in. An app that also needs another flow
needs a second External Client App.

<!-- onramp-fragment: device_flow -->
```rust
use force::auth::DeviceFlow;
use force::client::ForceClientBuilder;

let auth = DeviceFlow::new_production(client_id)
    .scope("api refresh_token")
    .on_prompt(|a| println!("Open {} and enter {}", a.verification_uri(), a.user_code()));
// Prompts, then polls until the user approves, denies, or the code expires.
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

Constructors: `new(client_id, token_url)`, `new_production`, `new_sandbox`.
Options: `scope`, `with_client_secret` (only if the app requires one),
`on_prompt` (default: one line on stderr), `with_dpop`.

To drive it yourself: `start()` returns a `DeviceAuthorization` (`user_code`,
`verification_uri`, `interval`, `expires_at`); `poll(&mut a)` returns
`DevicePoll::Token`, `Pending` or `SlowDown`; `wait_for_token(&mut a)` loops.
After `wait_for_token`, pass the flow to the builder: it reuses that token
instead of prompting again.

**Gotchas:**
- `The device flow is supported only for local external client apps` means the app
  breaks one of the rules above.
- `authenticate` blocks until the user acts, up to the 10-minute code lifetime.
- Polls wait `interval` (default 5 s, max 60 s); `slow_down` adds 5 s.
- Denial and expiry are `AuthenticationError::TokenRequestFailed` starting with
  `device flow:`. Call `start()` again for a new code.
- Every token request tries the stored refresh token first. Persist it with
  `refresh_token()` and restore it with `set_refresh_token()` to skip the prompt
  on the next run. A rejected refresh token is dropped and the user is asked again.

---

## Authorization Code + PKCE (feature: `auth_code`)

**When to use:** web apps, CLIs and desktop apps where a person logs in through a
browser. PKCE protects public clients that can't keep a secret.

**Feature gate:** `auth_code`.

**Credentials:** `client_id`, `redirect_uri`, an optional `client_secret`
(`Some` for confidential clients, `None` for public/PKCE-only), and — after the
browser round-trip — the single-use `code` plus the matching PKCE
`code_verifier`.

Three stages. Full program:
[`examples/auth_code_pkce.rs`](../../crates/force/examples/auth_code_pkce.rs).

<!-- onramp-fragment: auth_code_stages -->
```rust
use force::auth::{AuthorizationCode, AuthorizeUrlBuilder, PkceChallenge};
use force::client::ForceClientBuilder;

// Stage 1: generate PKCE material and the authorize URL to open in a browser.
let pkce = PkceChallenge::generate();
let authorize_url = AuthorizeUrlBuilder::new(&login_url, &client_id, &redirect_uri, &pkce)
    .scope("api")
    .scope("refresh_token")   // ask for a refresh token
    .state("opaque-state")
    .build();

// Stage 2: user logs in; Salesforce redirects to redirect_uri?code=...

// Stage 3: exchange the code (+ verifier) for tokens.
let auth = AuthorizationCode::new(
    client_id,
    client_secret,           // Option<String>: None for public clients
    redirect_uri,
    received_code,
    pkce.verifier(),
    token_url,
);
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

`AuthorizeUrlBuilder` also has `new_production(...)` / `new_sandbox(...)` and a
bulk `.scopes(iter)`. `PkceChallenge::generate()` mints a fresh verifier;
`PkceChallenge::from_verifier(v)` reconstructs one when the verifier was
persisted across the HTTP redirect. `AuthorizationCode` mirrors the constructors
(`new`, `new_production`, `new_sandbox`).

Or let the builder construct `AuthorizationCode`:

<!-- onramp-fragment: auth_code_builder_shortcut -->
```rust
let client = ForceClientBuilder::new()
    .with_authorization_code(client_id, None, redirect_uri, code, pkce.verifier(), token_url)
    .build()
    .await?;
```

**Token revocation:** `AuthorizationCode::revoke(&self, token)` and
`revoke_stored_refresh_token(&self)` hit `/services/oauth2/revoke`.

**Gotchas:**
- Request the `refresh_token` scope explicitly or you get no refresh token and
  every expiry forces a new interactive login.
- The `code` is single-use and short-lived; exchange it immediately.
- The `code_verifier` passed to the exchange must match the challenge sent to
  `/authorize` — persist it if the callback lands in a different process.

---

## Username-Password (feature: `username_password`)

**When to use:** only for legacy orgs that require it. **Deprecated by Salesforce.**
The feature gate is a deliberate speed bump.

> **Retirement:** Salesforce retires this flow for connected apps on
> **2027-02-20**. Orgs created in Summer '26 or later already block it.
> External Client Apps never support it. Move to Client Credentials, JWT
> Bearer, or Authorization Code + PKCE before that date.

**Feature gate:** `username_password`.

**Credentials:** `client_id`, `client_secret`, `username`, `password`, and a
`security_token`. The token is **appended to the password for you**; pass an empty
string only when the Connected App allowlists the caller's IP.

<!-- onramp-fragment: username_password -->
```rust
use force::auth::UsernamePassword;
use force::client::ForceClientBuilder;

let auth = UsernamePassword::new_production(
    client_id,
    client_secret,
    "user@example.com",
    password,
    security_token,   // "" if IP-whitelisted
);
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

Constructors: `new(client_id, client_secret, username, password, security_token,
token_url)`, `new_production(...)`, `new_sandbox(...)`.

**Gotchas:**
- The password is exposed to the client application — a core reason Salesforce
  deprecated this flow.
- If the org returns a refresh token it is stored and rotated; on a revoked
  refresh token the authenticator falls back to a full password re-auth. See
  [ADR-025](../adr/025-username-password-auth.md).

---

## Data Cloud token exchange (feature: `data_cloud`)

**When to use:** Data Cloud (CDP) SQL and queries. Data Cloud needs a **second**
token, exchanged for a platform token at `/services/a360/token`.

**Feature gate:** `data_cloud`.

**Credentials:** none. `DataCloudAuthenticator` wraps your platform authenticator's
`TokenManager`, runs the exchange, and keeps the Data Cloud session in its own
`TokenManager`.

<!-- onramp-fragment: data_cloud -->
```rust
use force::auth::{ClientCredentials, DataCloudConfig};
use force::client::ForceClientBuilder;

let client = ForceClientBuilder::new()
    .authenticate(ClientCredentials::new_production(client_id, client_secret))
    .with_data_cloud(DataCloudConfig::default())
    .build()
    .await?;
```

`DataCloudConfig` lets you override the exchange URL (`token_exchange_url`) and
the DC API version (`api_version`); both default from the platform token /
config. See [surfaces/data-cloud.md](surfaces/data-cloud.md) and
[ADR-022](../adr/022-data-cloud-api-design.md).

**Gotchas:**
- `.with_data_cloud(...)` is chained **after** `.authenticate(...)` — it augments
  an already-authenticated builder.
- The DC token targets a distinct tenant host (`*.c360a.salesforce.com`) and
  carries no refresh token; expiry re-runs the exchange against the platform
  token.

---

## Marketing Cloud v2 token (`force-marketingcloud` crate)

**When to use:** Marketing Cloud Engagement REST. It is a **separate crate** because
Marketing Cloud OAuth differs from core Salesforce: JSON request body, per-tenant auth
subdomain, MID-scoped tenancy.

**Crate:** `force-marketingcloud` (not a feature of `force`).

**Credentials:** an **Installed Package** Server-to-Server API Integration
(`client_id` + `client_secret`), the tenant subdomain, and optionally a default
business unit (MID / `account_id`).

<!-- onramp-fragment: marketing_cloud -->
```rust
use force_marketingcloud::MarketingCloudClient;

let client = MarketingCloudClient::builder()
    .tenant_subdomain("mc-tenant-subdomain")
    .client_credentials(client_id, client_secret)
    .account_id("510000000")   // optional default MID
    .build()?;
```

The token endpoint is derived as
`https://{subdomain}.auth.marketingcloudapis.com/v2/token`; `.auth_url(...)`
overrides it for tests. See [surfaces/sibling-crates.md](surfaces/sibling-crates.md).

**Gotchas:**
- Tokens are **short-lived (~20 min, MC reports `expires_in: 1080`) with no
  refresh token** — "refresh" is just re-authentication.
- Tokens are cached **per business unit (MID)**: each `account_id` keeps its own
  token, with single-flight re-auth per key and a 60-second proactive buffer.
- The request body is JSON, not form-encoded.

---

## Agentforce (External Client App required)

**When to use:** Agentforce Models API (LLM gateway) and Agent API (headless
agent sessions), reached via `client.models()` / `client.agents()`.

**Auth:** the standard `ClientCredentials` authenticator. The OAuth client must be an
**External Client App** (not a classic Connected App) with the Einstein/Models
platform scopes enabled, and the agent must be linked to it.

**Host:** these handlers target the fixed host `https://api.salesforce.com` with
version-less paths (override via `with_host(...)` for Government Cloud
`api.gov.salesforce.com` or testing), not the org `instance_url`.

<!-- onramp-fragment: agentforce -->
```rust
use force::api::models::{GenerateTextRequest, ModelName};
use force::auth::ClientCredentials;
use force::client::ForceClientBuilder;

let client = ForceClientBuilder::new()
    .authenticate(ClientCredentials::new_production(client_id, client_secret))
    .build()
    .await?;
let reply = client
    .models()
    .generate_text(
        ModelName::DEFAULT_GPT4_OMNI,
        &GenerateTextRequest::new("Invent 3 fun names for donuts"),
    )
    .await?;
```

See [surfaces/agentforce.md](surfaces/agentforce.md) and
[ADR-028](../adr/028-agentforce-api-design.md).

**Gotchas:**
- The type system cannot check the External Client App requirement; a
  misconfigured app fails at runtime with an auth error.
- No refresh token; expiry re-authenticates via client credentials.

---

## DPoP (feature: `dpop`)

**When to use:** the External Client App has **Require DPoP** on. Salesforce
then binds each token to a key the client holds, and every token request and
API call must carry a fresh proof signed with it (RFC 9449). A call without a
proof revokes the token.

**How:** create a `Dpop` from an ES256 (P-256) `DpopKey` and pass it to the
authenticator's `with_dpop`. Supported on client credentials, JWT bearer, SAML bearer, Device Flow and
Authorization Code + PKCE (send `dpop_jkt` in the authorize URL too).

<!-- onramp-fragment: dpop -->
```rust
use force::auth::{ClientCredentials, Dpop, DpopKey};
use force::client::ForceClientBuilder;

// Generate a key per process, or load a persisted one with
// DpopKey::from_pkcs8_pem (refresh tokens are bound to the key).
let dpop = Dpop::new(DpopKey::generate()?);
let auth = ClientCredentials::new_production(client_id, client_secret).with_dpop(dpop);
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

`force-rs` then:

- signs the token request, and retries it once when Salesforce answers HTTP 400
  `use_dpop_nonce` with a `DPoP-Nonce` header;
- sends `Authorization: DPoP <token>` and a new proof (method, URL without
  query, token hash, cached nonce) on every REST-family call, including retries;
- retries an API call once on a 401 `use_dpop_nonce` challenge, without a
  token refresh.

If the app does not require DPoP, the token comes back as `Bearer` and no
proofs are sent. Design: [ADR-042](../adr/042-dpop-support.md).

**Gotchas:**
- ES256 only. RSA DPoP keys are not supported.
- SOAP (`soap`, `metadata`), the Data Cloud token exchange and `force-pubsub`
  put the raw token in a body or gRPC header, where no proof can go. With a
  DPoP-bound token they return `AuthenticationError::UnsupportedTokenType`
  and send nothing. Use a separate app without DPoP for those.
- Username-password cannot use DPoP (Salesforce does not support it there).

---

## Token lifecycle & refresh

A `TokenManager` wraps every authenticator, caches the `AccessToken`, and refreshes
it two ways:

- **Proactive (soft) refresh** — `AccessToken::is_soft_expired()` returns true
  within a **60-second buffer** before hard expiry. The `TokenManager` refreshes
  in the background using a non-blocking `try_lock` (`handle_soft_refresh`) so
  readers keep serving the still-valid token.
- **Reactive (401-triggered) refresh** — on a `401` the HTTP middleware calls
  `TokenManager::force_refresh()`, which invalidates the cached token and re-auths
  before retrying the request once. See
  [03-operations.md](03-operations.md) for the middleware retry loop.

Concurrent refreshes are serialized by a `refresh_lock` with double-checked
reads, so a burst of expired-token requests triggers exactly one token fetch.

`Authenticator` has two methods, `authenticate()` and `refresh()`. Flows without a
refresh token implement `refresh()` by re-running `authenticate()`:

| Flow | Native refresh token | On expiry |
| --- | --- | --- |
| Client Credentials | No | re-authenticate |
| JWT Bearer | No | new signed assertion |
| Authorization Code + PKCE | Yes (with `refresh_token` scope) | refresh-token grant, rotated + stored |
| Username-Password | Sometimes (org-dependent) | refresh grant, else password re-auth |
| Data Cloud | No | re-run token exchange |
| Marketing Cloud | No (never issued) | re-authenticate (per-MID) |

Where a refresh token exists, `force-rs` stores it, rotates to any new one, and
**falls back to full re-authentication** if it was revoked. Marketing Cloud only
re-authenticates.

### Winter '27 OAuth changes

- **Refresh-token idle limit.** A refresh token that is not used for 30 days
  expires (sandbox 2026-10-21, production 2026-11-04). At enforcement, Salesforce
  also revokes access tokens. `force-rs` refreshes on 401. For Authorization
  Code, an expired refresh token needs a new browser login.
- **Refresh-token rotation.** New External Client Apps always rotate refresh
  tokens. `force-rs` stores each new refresh token and serializes refreshes, so
  it does not replay an old token.
- **External Client Apps.** New connected apps need a Support request. Support
  for connected apps ends in Summer '27. Create an External Client App. The
  credentials for Client Credentials, JWT Bearer, and Authorization Code + PKCE
  stay the same.
- **DPoP.** An app can require DPoP (RFC 9449). Then the token response has
  `token_type: "DPoP"`. With the `dpop` feature and a `Dpop` signer on the
  authenticator, `force-rs` sends proofs ([DPoP](#dpop-feature-dpop)). Without
  one it stops with an error before it sends a request, because a request
  without a proof revokes the token.
- **Instanced URLs.** Salesforce will reject API calls to an old instanced host
  (for example `na139.salesforce.com`) from Spring '27. `force-rs` sends API
  calls to the `instance_url` from the token response. Use your My Domain URL
  as the login host.

---

## Secrecy handling

Credentials are [`secrecy`] `SecretString`s, so they are never logged or `Display`ed:

- `ClientCredentials.client_secret`, `UsernamePassword.{client_secret, password,
  security_token}`, and `PkceChallenge.verifier` are all `SecretString`.
- `UsernamePassword` and `PkceChallenge` hand-implement `Debug` to print
  `[REDACTED]` in place of secrets.
- The refresh token stored by `UsernamePassword` is an
  `Arc<RwLock<Option<SecretString>>>`.
- Secrets are only unwrapped via `ExposeSecret::expose_secret()` at the moment a
  token request body is built — never held in plain `String` fields.

Constructors take `&str` / `String` and wrap them. Exception: Marketing Cloud's
`InstalledPackageCredentials` takes a `SecretString`.

---

## See also

- [ADR-002 — Authentication strategy](../adr/002-authentication-strategy.md)
- [surfaces/data-cloud.md](surfaces/data-cloud.md)
- [surfaces/agentforce.md](surfaces/agentforce.md)
- [surfaces/sibling-crates.md](surfaces/sibling-crates.md)
- [`examples/auth_code_pkce.rs`](../../crates/force/examples/auth_code_pkce.rs)

[`secrecy`]: https://docs.rs/secrecy
