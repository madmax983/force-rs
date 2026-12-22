# Auth flows

Each flow is an `Authenticator`. Pass it to `.authenticate(auth)`. A `TokenManager`
caches the token, refreshes it 60 s before expiry, and refreshes once on a 401.

| Caller | Flow | Feature |
|---|---|---|
| Server-to-server | `ClientCredentials` | none |
| Backend with an X.509 cert, acts as a user | `JwtBearerFlow` | `jwt` |
| Enterprise IdP signs SAML assertions | `SamlBearerFlow` | `saml_bearer` |
| Headless CLI or device, user signs in elsewhere | `DeviceFlow` | `device_flow` |
| Human in a browser, CLI or desktop app | `AuthorizationCode` + PKCE | `auth_code` |
| Legacy org only (retired 2027-02-20) | `UsernamePassword` | `username_password` |
| Data Cloud SQL | `.with_data_cloud(..)` on top of any flow | `data_cloud` |
| Agentforce | `ClientCredentials` from an External Client App | none |

## Client credentials

```rust
use force::auth::ClientCredentials;
use force::client::ForceClientBuilder;

let auth = ClientCredentials::new_my_domain(client_id, client_secret, "https://my-org.my.salesforce.com");
// Also: new(id, secret, token_url), new_production(id, secret), new_sandbox(id, secret).
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

The app needs the Client Credentials flow on and a Run As user. No refresh token:
expiry re-authenticates.

## JWT bearer (`jwt`)

```rust
use force::auth::JwtBearerFlow;
use force::client::ForceClientBuilder;

let private_key = std::fs::read_to_string("server.key")?;
let auth = JwtBearerFlow::new_production(client_id, "user@example.com", private_key)?;
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

`new*` parses the PEM at once and returns `Result`. The user must be
pre-authorized on the app.

## Device flow (`device_flow`)

```rust
use force::auth::DeviceFlow;
use force::client::ForceClientBuilder;

// Local External Client App only: device flow on, no other OAuth flow, callback
// https://localhost. Connected Apps are rejected since 2026-11-30.
// Add refresh_token scope to stay signed in.
let auth = DeviceFlow::new_production("consumer-key")
    .scope("api refresh_token")
    .on_prompt(|a| println!("Open {} and enter {}", a.verification_uri(), a.user_code()));
let client = ForceClientBuilder::new().authenticate(auth).build().await?; // blocks until approved
```

Polls at the server interval, backs off on `slow_down`, fails with
`TokenRequestFailed("device flow: ...")` on denial or expiry (10 min). The stored
refresh token is tried first on every request: persist it with `refresh_token()` /
`set_refresh_token()`. Manual control: `start()`, `poll(&mut a)` ->
`DevicePoll::{Token, Pending, SlowDown}`, `wait_for_token(&mut a)`.

## SAML bearer (`saml_bearer`)

```rust
use force::auth::{SamlAssertion, SamlBearerFlow};
use force::client::ForceClientBuilder;

// Called for every token request, including refreshes. Return a freshly signed assertion.
let auth = SamlBearerFlow::from_fn_production(|| async {
    let xml = std::fs::read_to_string("assertion.xml")?; // from your IdP / signer
    Ok(SamlAssertion::xml(xml))
});
// Also: from_fn(f, token_url), from_fn_sandbox(f), with_assertion(assertion, token_url),
// new(provider, token_url) with a SamlAssertionProvider impl.
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

The crate does not build or sign assertions. Salesforce issues no refresh token:
expiry asks the provider for a new assertion. `SamlAssertion::encoded(..)` takes an
already base64url-encoded value.

## Authorization code + PKCE (`auth_code`)

```rust
use force::auth::{AuthorizationCode, AuthorizeUrlBuilder, PkceChallenge};
use force::client::ForceClientBuilder;

// 1. Send the user to this URL.
let pkce = PkceChallenge::generate();
let authorize_url = AuthorizeUrlBuilder::new(&login_url, &client_id, &redirect_uri, &pkce)
    .scope("api")
    .scope("refresh_token") // without it, every expiry needs a new login
    .state("opaque-state")
    .build();

// 2. Salesforce redirects to redirect_uri?code=...
// 3. Exchange the code. Use the same verifier as step 1.
let auth = AuthorizationCode::new(
    client_id,
    Some(client_secret), // None for public clients
    redirect_uri,
    received_code,
    pkce.verifier(),
    token_url,
);
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

The code is single use. If the callback runs in another process, store the
verifier and rebuild it with `PkceChallenge::from_verifier(v)`.

## DPoP (`dpop`)

For an app with "Require DPoP". Works with client credentials, JWT bearer and
auth code (add `.dpop_jkt(key.thumbprint())` to the authorize URL).

```rust
use force::auth::{ClientCredentials, Dpop, DpopKey};
use force::client::ForceClientBuilder;

let dpop = Dpop::new(DpopKey::generate()?); // or DpopKey::from_pkcs8_pem(pem)?
let auth = ClientCredentials::new_production(client_id, client_secret).with_dpop(dpop);
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

Nonce challenges are retried once. SOAP, Metadata, the Data Cloud exchange and
Pub/Sub return `UnsupportedTokenType` for a DPoP-bound token.

## Username-password (`username_password`)

```rust
use force::auth::UsernamePassword;
use force::client::ForceClientBuilder;

let auth = UsernamePassword::new_production(
    client_id,
    client_secret,
    "user@example.com",
    password,
    security_token, // "" only if the IP is allow-listed
);
let client = ForceClientBuilder::new().authenticate(auth).build().await?;
```

Deprecated. Do not use it for new work.

## Data Cloud (`data_cloud`)

```rust
use force::auth::{ClientCredentials, DataCloudConfig};
use force::client::ForceClientBuilder;

let client = ForceClientBuilder::new()
    .authenticate(ClientCredentials::new_production(client_id, client_secret))
    .with_data_cloud(DataCloudConfig::default()) // after .authenticate
    .build()
    .await?;
let dc = client.data_cloud()?;
```

## Marketing Cloud (`force-marketingcloud` crate)

```rust
use force_marketingcloud::MarketingCloudClient;

let mc = MarketingCloudClient::builder()
    .tenant_subdomain("mc-tenant-subdomain")
    .client_credentials(client_id, client_secret)
    .account_id("510000000") // optional default MID
    .build()?;
```

Installed Package credentials. Tokens last about 20 minutes, have no refresh token,
and are cached for each MID.

## Rules

- Secrets become `SecretString` inside the authenticator. Pass `&str` or `String`.
  Never log them.
- "Require DPoP" on the app: enable feature `dpop` and call
  `.with_dpop(Dpop::new(DpopKey::generate()?))` on the authenticator. SOAP,
  Metadata, Data Cloud and Pub/Sub cannot send a DPoP-bound token.
- New connected apps need a Support request. Create an External Client App
  instead. The credentials are the same.
- Use the My Domain URL as the login host.
