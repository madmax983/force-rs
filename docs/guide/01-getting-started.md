# Getting Started

## Install

The default feature is `rest`. Enable other API surfaces and auth flows by name.

```toml
[dependencies]
force = { version = "0.6", features = ["rest", "bulk", "jwt"] }
```

To drop REST, disable default features:

```toml
[dependencies]
force = { version = "0.6", default-features = false, features = ["tooling"] }
```

## Feature-flag matrix

Every gate in `crates/force/Cargo.toml`. "Pulls in" lists the dependency edges from its
`[features]` table.

| Feature | Pulls in | Surface / capability |
| --- | --- | --- |
| `default` | `rest` | Default feature set (REST only). |
| `rest` | — | REST API: SOQL/SOSL, CRUD, describe, query plan. |
| `files` | `rest`, `reqwest/multipart` | Salesforce Files (ContentVersion/Document) helpers. |
| `tooling` | — | Tooling API: Apex classes, execute anonymous, run tests, completions. |
| `bulk` | `dep:csv` | Bulk API 2.0 (CSV ingest/query jobs). |
| `composite` | `rest` | Composite API (batch, tree, sub-requests). |
| `composite_graph` | `composite` | Composite Graph API (dependency-ordered graphs). |
| `schema` | `rest` | Schema tooling: Iceberg schema generation, struct/data-dictionary generators. |
| `macros` | `dep:force-macros` | `#[derive(SObject)]` and `soql!` (see [Macros](surfaces/macros.md)). |
| `data_utility` | `composite` | Data utilities layered on Composite (mass SOQL ops). |
| `jwt` | `dep:jsonwebtoken` | JWT Bearer auth flow (server-to-server). |
| `username_password` | — | Username-password auth flow (deprecated by Salesforce; gated as a speed bump). |
| `auth_code` | `dep:sha2`, `dep:getrandom` | OAuth 2.0 Authorization Code + PKCE flow. |
| `saml_bearer` | — | OAuth 2.0 SAML Bearer Assertion flow (RFC 7522). |
| `device_flow` | — | OAuth 2.0 Device Flow for headless CLIs and devices (see [ADR-049](../adr/049-device-flow.md)). |
| `dpop` | `dep:p256`, `dep:sha2`, `dep:getrandom`, `dep:zeroize` | DPoP (RFC 9449) ES256 proofs for apps with "Require DPoP" (see [ADR-042](../adr/042-dpop-support.md)). |
| `mock` | `dep:wiremock` | Testing utilities (wiremock-backed doubles). |
| `ui` | — | UI API: layout-aware records, object info, list views, lookups, favorites. |
| `graphql` | — | GraphQL API: typed queries, variables, partial-success envelopes. |
| `data_cloud` | — | Data Cloud REST Connect API (SQL query, two-step token exchange). |
| `apex_rest` | — | Generic Apex REST access (`/services/apexrest/`). |
| `cpq` | `apex_rest` | Salesforce CPQ API (quote lifecycle, config, documents, amendments). |
| `consent` | — | Consent & Portability API (GDPR/CCPA consent checks, data export). |
| `models` | — | Agentforce Models API (Einstein LLM gateway on `api.salesforce.com`). |
| `agent_api` | `dep:uuid` | Agentforce Agent API (headless agent sessions on `api.salesforce.com`). |
| `prompt_templates` | — | Prompt Builder template generations (Connect REST, see [ADR-045](../adr/045-agentforce-follow-ups.md)). |
| `agent_testing` | — | Agentforce Testing API: test suite runs and conversational tests. |
| `agentforce` | `models`, `agent_api`, `prompt_templates`, `agent_testing` | Umbrella for the full Agentforce surface. |
| `invocable_actions` | — | Invocable Actions REST API: standard and custom actions (flows, Apex, quick actions). |
| `streaming` | — | Streaming API: CometD/Bayeux long polling for PushTopics, generic, platform and change events. |
| `account_engagement` | — | Account Engagement (Pardot) API v5 on `pi.pardot.com`. |
| `analytics` | — | Reports & Dashboards REST API. |
| `soap` | `dep:quick-xml` | Classic SOAP Partner API: CRUD, query/search, describe (see [ADR-032](../adr/032-soap-api-design.md)). |
| `api_catalog` | — | API Catalog: MCP server registry (v68.0+, see [ADR-035](../adr/035-winter-27-v68-adoption.md)) and REST APIs (v69.0+). |
| `metadata` | `soap`, `dep:zip` | Metadata API: deploy and retrieve zips with status polling (see [ADR-041](../adr/041-metadata-api-design.md)). |
| `full` | see below | Common set of surfaces + auth flows. |
| `all` | `full` + extras | Everything, including specialized/heavier surfaces. |

### `full` vs `all`

From the actual definitions:

```toml
full = ["rest", "files", "bulk", "composite", "tooling", "jwt", "auth_code",
        "saml_bearer", "device_flow", "ui", "graphql", "data_cloud", "apex_rest", "consent", "models",
        "agent_api", "account_engagement", "analytics", "soap",
        "api_catalog", "dpop", "prompt_templates", "agent_testing",
        "invocable_actions", "streaming", "macros"]
all  = ["full", "schema", "data_utility", "composite_graph", "cpq", "metadata"]
```

- `full`: the standard surfaces plus the `jwt`, `auth_code`, `saml_bearer` and `device_flow` flows, `dpop` and `macros`. It omits
  `schema`, `data_utility`, `composite_graph`, `cpq` and `metadata`.
- `all`: `full` plus those five.

`username_password` and `mock` are in neither; enable them by name.

### Pub/Sub is not a `force` feature

Use the separate `force-pubsub` crate for the gRPC Pub/Sub API. See
[sibling crates](surfaces/sibling-crates.md).

## MSRV

Rust **1.92** (edition **2024**), from `rust-version` in the workspace `Cargo.toml`.
`force-lake` set it (it depends on `iceberg` 0.9 / S3 Tables), and the workspace pins one
`rust-version`, so building only `force` still needs 1.92.

## TLS / rustls

`force` uses **rustls**, not OpenSSL. The workspace sets `reqwest` to
`default-features = false, features = ["rustls-tls", "json"]`, so there is no
OpenSSL or native-tls dependency.

### Crypto-provider interaction with `force-lake`

If one binary links both `force` and `force-lake`, rustls **panics at runtime** on the
first TLS handshake ("no process-level CryptoProvider available" / "multiple crypto
providers"). rustls picks one process-wide `CryptoProvider` (`aws-lc-rs` or `ring`),
and this combination can link **two**:

- `force` links rustls via `reqwest`'s `rustls-tls` feature.
- `force-lake` pulls the AWS S3 Tables / Iceberg tree
  (`iceberg-catalog-s3tables` → `reqsign`), which brings `ring` transitively
  (documented in the workspace `deny.toml`).

Fix: install a default provider once at startup, before any request:

```rust
// Choose the provider your dependency tree actually compiles.
rustls::crypto::ring::default_provider()
    .install_default()
    .expect("install rustls crypto provider");
```

With `force` alone (one provider) you do not need this. Check `Cargo.lock` for which
providers you compile before choosing one.

## Quick start

Client-credentials auth and a typed SOQL query (same as
`crates/force/examples/readme_quick_start.rs`):

```rust
use force::api::RestOperation;
use force::auth::ClientCredentials;
use force::client::ForceClientBuilder;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Account {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Industry")]
    industry: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Authenticate with OAuth 2.0 client credentials.
    let auth = ClientCredentials::new_my_domain(
        "your-client-id",
        "your-client-secret",
        "https://your-org.my.salesforce.com",
    );

    let client = ForceClientBuilder::new().authenticate(auth).build().await?;

    // Execute a typed SOQL query.
    let soql = "SELECT Id, Name, Industry FROM Account WHERE Industry = 'Technology' LIMIT 10";
    let result = client.rest().query::<Account>(soql).await?;

    for account in result.records {
        println!(
            "{}: {} ({})",
            account.id,
            account.name,
            account.industry.unwrap_or_default()
        );
    }

    Ok(())
}
```

Next:

- [Choosing an auth flow](02-choosing-an-auth-flow.md)
- [REST surface](surfaces/rest.md)
