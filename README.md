# force-rs

[![Build Status](https://img.shields.io/github/actions/workflow/status/madmax983/force-rs/ci.yml?branch=trunk-dev)](https://github.com/madmax983/force-rs/actions)
[![Crates.io](https://img.shields.io/crates/v/force.svg)](https://crates.io/crates/force)
[![Documentation](https://docs.rs/force/badge.svg)](https://docs.rs/force)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)

Rust client for the Salesforce Platform APIs: 17 feature-gated API surfaces, async on Tokio, auth enforced at compile time.

The workspace also ships four sibling crates: [`force-pubsub`](crates/force-pubsub) (gRPC Pub/Sub), [`force-sync`](crates/force-sync) (bidirectional Salesforce ↔ Postgres sync), [`force-lake`](crates/force-lake) (Salesforce → Iceberg snapshots) and [`force-marketingcloud`](crates/force-marketingcloud) (Marketing Cloud Engagement REST).

## Features

- **API surfaces:** REST, Files, Bulk 2.0, Composite and Composite Graph, Tooling, UI, GraphQL, Data Cloud, Apex REST, CPQ, Consent, Agentforce Models and Agent API, Account Engagement (Pardot), Reports & Dashboards, SOAP Partner and API Catalog. Each is a Cargo feature; see the [surfaces table](docs/guide/surfaces/README.md).
- **Auth flows:** client credentials, JWT bearer, authorization code + PKCE, and username-password. See [choosing an auth flow](docs/guide/02-choosing-an-auth-flow.md).
- **Reliability:** retries with exponential backoff, `Retry-After` handling for 429s, and token refresh on 401.
- **Bulk API 2.0:** the job lifecycle is a type state, so calling a step out of order does not compile. Query results stream as CSV without loading the whole set into memory.
- **Errors:** one `thiserror` hierarchy that maps HTTP status codes and Salesforce error bodies.

## Installation


```toml
[dependencies]
force = "0.6"
tokio = { version = "1", features = ["full"] }
serde = { version = "1", features = ["derive"] }
anyhow = "1.0"

# Or enable specific features:
force = { version = "0.6", features = ["rest", "bulk", "jwt"] }
```

## Quick Start

Query Accounts with OAuth 2.0 client credentials:

```rust
use force::api::RestOperation; // Required for CRUD/Query/Describe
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
    // Authenticate with OAuth 2.0 client credentials
    let auth = ClientCredentials::new_my_domain(
        "your-client-id",
        "your-client-secret",
        "https://your-org.my.salesforce.com",
    );

    let client = ForceClientBuilder::new()
        .authenticate(auth)
        .build()
        .await?;

    // Execute typed SOQL query
    let soql = "SELECT Id, Name, Industry FROM Account WHERE Industry = 'Technology' LIMIT 10";
    let result = client.rest().query::<Account>(soql).await?;

    // Process results
    for account in result.records {
        println!("{}: {} ({})",
            account.id,
            account.name,
            account.industry.unwrap_or_default()
        );
    }

    Ok(())
}
```

> **Note:** If client-credentials auth returns a domain-support error, use your org's My Domain host, for example `https://your-org.my.salesforce.com`.

## Advanced Examples

### GraphQL Query

Fetch specific fields and nested relationships in one request:

```rust
// Requires the "graphql" feature: force = { version = "0.6", features = ["graphql"] }
use force::api::graphql::GraphqlRequest;
use force::auth::ClientCredentials;
use force::client::ForceClientBuilder;
use serde_json::json;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let auth = ClientCredentials::new_my_domain(
        "client-id",
        "client-secret",
        "https://your-org.my.salesforce.com",
    );
    let client = ForceClientBuilder::new().authenticate(auth).build().await?;
    let gql = client.graphql();

    // Simple raw query
    let data = gql.query_raw(
        r#"{ uiapi { query { Account(first: 5) {
            edges { node { Id Name { value } } }
            totalCount
        } } } }"#,
        None,
    ).await?;

    println!("Total: {}", data["uiapi"]["query"]["Account"]["totalCount"]);

    // Query with variables
    let req = GraphqlRequest::new("query($limit: Int) { uiapi { query { Account(first: $limit) { edges { node { Id } } } } } }")
        .with_variables(json!({"limit": 10}))
        .with_operation_name("GetAccounts");
    let data: serde_json::Value = gql.query(&req).await?;

    Ok(())
}
```

### Bulk Insert with Compile-Time Safety

The job lifecycle is checked at compile time:

```rust
// Requires the "bulk" feature: force = { version = "0.6", features = ["bulk"] }
use force::client::ForceClientBuilder;
use force::auth::ClientCredentials;
use serde::Serialize;

#[derive(Serialize)]
struct Account {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Industry")]
    industry: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let auth = ClientCredentials::new_my_domain(
        "client-id",
        "client-secret",
        "https://your-org.my.salesforce.com",
    );
    let client = ForceClientBuilder::new().authenticate(auth).build().await?;

    let accounts = vec![
        Account { name: "Acme Corp".into(), industry: "Technology".into() },
        Account { name: "Global Ltd".into(), industry: "Manufacturing".into() },
    ];

    // Convenience method handles: create job -> upload CSV -> close -> poll
    let job_info = client.bulk().insert("Account", &accounts).await?;

    println!("Processed: {}, Failed: {}",
        job_info.number_records_processed.unwrap_or(0),
        job_info.number_records_failed.unwrap_or(0)
    );

    Ok(())
}
```

### Memory-Efficient Bulk Query

Stream results without loading the whole dataset into memory:

```rust
// Requires the "bulk" feature: force = { version = "0.6", features = ["bulk"] }
use force::client::ForceClientBuilder;
use force::auth::ClientCredentials;
use serde::Deserialize;
// Requires `futures` crate
use futures::StreamExt;

#[derive(Debug, Deserialize)]
struct Contact {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Email")]
    email: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let auth = ClientCredentials::new_my_domain(
        "client-id",
        "client-secret",
        "https://your-org.my.salesforce.com",
    );
    let client = ForceClientBuilder::new().authenticate(auth).build().await?;

    // Create bulk query job and stream results
    let stream = client.bulk()
        .query::<Contact>(
            "SELECT Id, Email FROM Contact WHERE Email != null"
        )
        .await?;
    let stream = stream.into_stream();
    let mut stream = std::pin::pin!(stream);

    let mut count = 0;
    while let Some(contact_result) = stream.next().await {
        let contact = contact_result?;
        println!("Processing: {} ({})", contact.id, contact.email.unwrap_or_default());
        count += 1;
    }

    println!("Streamed {} contacts", count);
    Ok(())
}
```

## More Examples

Runnable programs in [`examples/`](crates/force/examples):

| Example | Feature | Description |
|---------|---------|-------------|
| [`basic_crud.rs`](crates/force/examples/basic_crud.rs) | `rest` | Complete CRUD lifecycle (create, read, update, delete) |
| [`soql_query.rs`](crates/force/examples/soql_query.rs) | `rest` | Typed queries with pagination and relationships |
| [`typed_query.rs`](crates/force/examples/typed_query.rs) | `macros` | Field list from a struct (`#[derive(SObject)]`) and safe value binding (`soql!`) |
| [`dynamic_query.rs`](crates/force/examples/dynamic_query.rs) | `rest` | Dynamic queries without predefined types |
| [`search.rs`](crates/force/examples/search.rs) | `rest` | SOSL full-text search with builder pattern |
| [`describe.rs`](crates/force/examples/describe.rs) | `rest` | Object and field metadata introspection |
| [`org_limits.rs`](crates/force/examples/org_limits.rs) | `rest` | API limits and usage monitoring |
| [`bulk_insert.rs`](crates/force/examples/bulk_insert.rs) | `bulk` | Bulk insert with job monitoring |
| [`bulk_query.rs`](crates/force/examples/bulk_query.rs) | `bulk` | Bulk query with streaming results |
| [`bulk_update.rs`](crates/force/examples/bulk_update.rs) | `bulk` | Bulk update operations |
| [`bulk_delete.rs`](crates/force/examples/bulk_delete.rs) | `bulk` | Bulk delete with error handling |
| [`tooling.rs`](crates/force/examples/tooling.rs) | `tooling` | Apex classes, anonymous execution, completions, tests |
| [`ui_api.rs`](crates/force/examples/ui_api.rs) | `ui` | Layout-aware records, object info, list views, favorites |
| [`graphql.rs`](crates/force/examples/graphql.rs) | `graphql` | GraphQL queries, typed results, variables, error handling |
| [`soql_mass_op.rs`](crates/force/examples/soql_mass_op.rs) | `composite` | Composite batch operations |
| [`query_plan.rs`](crates/force/examples/query_plan.rs) | `rest` | SOQL query plan inspection |

Run one:

```bash
cargo run --example soql_query
cargo run --example bulk_insert --features bulk
cargo run --example graphql --features graphql
```

## Features Reference

`rest` is the only default feature. Add the features for the surfaces you call; `full` enables all common ones and `all` adds the preview features (`schema`, `data_utility`, `composite_graph`, `cpq`). The [feature-flag matrix](docs/guide/01-getting-started.md) lists every feature and what it pulls in.

## Preview Features

Preview APIs live in their final modules but may change before they are stabilized.

### Query Plan API

> Available with the default `rest` feature.

`explain()` returns the cost of a SOQL query without running it, so CI can flag table scans and other slow plans.

```toml
[dependencies]
force = "0.6"
```

```rust
// Available with the default "rest" feature: force = "0.6"
use force::client::ForceClientBuilder;
use force::auth::ClientCredentials;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let auth = ClientCredentials::new_my_domain(
        "client-id",
        "client-secret",
        "https://your-org.my.salesforce.com",
    );
    let client = ForceClientBuilder::new().authenticate(auth).build().await?;

    let soql = "SELECT Id FROM Account WHERE Name LIKE 'A%'";
    let explanation = client.rest().explain(soql).await?;

    for plan in explanation.plans {
        println!("Plan: {}, Cost: {}", plan.leading_operation_type, plan.relative_cost);
        for note in plan.notes {
            println!("  Note: {}", note.description);
        }
    }
    Ok(())
}
```

### Preview Utility Modules

Other preview utilities:

- **`force::api::composite::{QueryBatch, SoqlMassOp}`**: batch-aware helpers built on the Composite API.
- **`force::api::rest::analyze_query_plan`**: turns `explain()` responses into actionable warnings.
- **`force::schema`**: schema scanning, diffing, visualization, DDL export, and code generation helpers.
- **`force::data`**: mock-record generation, org seeding, PII masking, client-side validation, and local JSONL export — see [docs/guide/surfaces/data-utility.md](docs/guide/surfaces/data-utility.md).

## Architecture

Each API surface has a feature-gated handler on `ForceClient`. The six below are examples; the [surfaces table](docs/guide/surfaces/README.md) lists all of them.

```
ForceClient<A>
  |-- .rest()       -> RestHandler<A>       (feature: rest)
  |-- .bulk()       -> BulkHandler<A>       (feature: bulk)
  |-- .composite()  -> CompositeHandler<A>  (feature: composite)
  |-- .tooling()    -> ToolingHandler<A>    (feature: tooling)
  |-- .ui()         -> UiHandler<A>         (feature: ui)
  |-- .graphql()    -> GraphqlHandler<A>    (feature: graphql)
```

Handlers share one `Session<A>` through an `Arc`, which holds the HTTP client, token manager and config. Creating a handler costs nothing, and all handlers share one token.

Sync engine: [`crates/force-sync`](crates/force-sync), design in [`docs/adr/026-force-sync-crate.md`](docs/adr/026-force-sync-crate.md).

Design decisions: [`docs/adr/`](docs/adr/) ([index](docs/adr/README.md)). Planned work: [roadmap](docs/ROADMAP.md).

## Agent Skill

[`skills/force-rs/`](skills/force-rs/SKILL.md) is an [Agent Skill](https://agentskills.io) that
teaches coding agents to use force-rs: features, auth, client setup, each surface, errors and
tests. CI compiles every snippet in it. To use it with Claude Code, copy the folder to
`~/.claude/skills/` or to `.claude/skills/` in your project.

## Testing

Unit and integration tests mock HTTP with wiremock:

```bash
# Run all tests
cargo test --all-features

# Run with logging
RUST_LOG=debug cargo test --all-features

# Run specific API surface tests
cargo test --features graphql -- graphql
cargo test --features bulk -- bulk
```

Live-contract tests run nightly in CI against a real org and are ignored in local runs unless you supply org credentials ([guide](docs/guide/04-live-contract-testing.md)):

- OAuth URL env vars accept a bare host (treated as HTTPS), an org base URL, or the full token endpoint.
- Client-credentials tests require `SF_TOKEN_URL` for the target org.
- Pub/Sub tests require `SF_PUBSUB_TOPIC`, an event topic the user can read, for example `/data/AccountChangeEvent`. `SF_PUBSUB_ENDPOINT` defaults to `https://api.pubsub.salesforce.com:7443`.

## Enterprise DX and Governance

### Runbooks

- [Auth Credential Rotation](docs/runbooks/auth-credential-rotation.md)
- [Rate-Limit Incident Response](docs/runbooks/rate-limit-incident.md)
- [Retry and Polling Tuning](docs/runbooks/retry-tuning.md)
- [Salesforce API Version Upgrade](docs/runbooks/salesforce-api-version-upgrade.md)
- [Documentation Index](docs/README.md)

### API Guarantees

- [API Stability and SemVer Policy](docs/governance/api-stability-policy.md)

### Incubation Specs

- [Vantage Specs Index](docs/vantage/README.md)

### CI Lanes

- Every PR: format, lint and unit tests.
- Pushes: the full feature matrix and cross-platform tests.
- Nightly: live-contract tests against a real org.

## Contributing

- Write the failing test first (RED, GREEN, REFACTOR).
- `cargo fmt` and `cargo clippy -- -D warnings` must pass.
- Public APIs need doc comments with examples.
- Significant design changes need an ADR.

Details: [`CONTRIBUTING.md`](CONTRIBUTING.md).

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

---

[Documentation](https://docs.rs/force) | [Examples](crates/force/examples) | [Issues](https://github.com/madmax983/force-rs/issues)
