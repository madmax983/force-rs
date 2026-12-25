# force-rs

> Canonical Salesforce Platform API client for Rust

## Vision

`force-rs` is a production-grade, feature-gated Rust client for the Salesforce Platform API ecosystem. It provides zero-cost abstractions, compile-time safety guarantees, and TDD-driven reliability for integrating with all 15+ Salesforce API surfaces.

## Project Status

**v0.6.0** (December 2026) - REST, Files, Bulk 2.0, Composite, Tooling, UI, GraphQL, Data Cloud, Apex REST,
CPQ, Consent, Agentforce (Models + Agent API), Account Engagement, Analytics, SOAP Partner and API Catalog
surfaces are implemented and live-contract tested, plus the `force-pubsub`, `force-sync` (with durable mode),
`force-lake` and `force-marketingcloud` sibling crates. See [docs/ROADMAP.md](docs/ROADMAP.md) for what's next and
[CHANGELOG.md](CHANGELOG.md) for release history.

## Architecture Overview

```mermaid
graph TB
    subgraph "Client Layer"
        FC[ForceClient<Auth>]
        FCB[ForceClientBuilder]
    end

    subgraph "Authentication Layer"
        AT[Authenticator Trait]
        CC[ClientCredentials]
        JWT[JWT Bearer]
        AC[Auth Code + PKCE]
        SAML[SAML Bearer]
        DEV[Device Flow]
        TM[TokenManager]
    end

    subgraph "HTTP Layer"
        HTTP[HTTP Client]
        MW[Middleware Stack]
        RT[Retry Logic]
        RL[Rate Limiter]
        RF[Token Refresh]
    end

    subgraph "Core Types"
        SFID[SalesforceId]
        VER[ApiVersion]
        ERR[Error Hierarchy]
    end

    subgraph "API Surfaces (Feature-Gated)"
        REST[REST API]
        BULK[Bulk API 2.0]
        COMP[Composite]
        TOOL[Tooling API]
        UI[UI API]
        GQL[GraphQL]
        APEX[Apex REST + CPQ]
        DC[Data Cloud]
        AF[Agentforce]
        ANAL[Analytics]
        AE[Account Engagement]
        SOAP[SOAP Partner]
    end

    FC --> AT
    FCB --> FC
    AT --> CC
    AT --> JWT
    AT --> AC
    AT --> SAML
    AT --> DEV
    AT --> TM
    TM --> HTTP
    HTTP --> MW
    MW --> RT
    MW --> RL
    MW --> RF
    FC --> REST
    FC --> BULK
    FC --> COMP
    REST --> HTTP
    BULK --> HTTP
    COMP --> HTTP

    style FC fill:#4a9eff
    style AT fill:#ff6b6b
    style HTTP fill:#51cf66
    style REST fill:#ffd43b
```

## Core Design Principles

### 1. Feature-Gated Zero-Cost Abstractions
Only compile what you use. Each API surface is behind a feature flag:
- `rest` (default) - REST API
- `files` - Files/ContentVersion helpers (depends on `rest`)
- `tooling` - Tooling API (independent of `rest`)
- `bulk` - Bulk API 2.0 (ingest, query, load plans: preview, apply and undo, and `client.save` for derived structs)
- `composite` - Composite API (batch, sObject Tree nested inserts, query batch, SOQL mass ops, `client.insert_nested` for derived structs)
- `composite_graph` - Composite Graph API (depends on `composite`)
- `data_utility` - Data utility helpers (depends on `composite`)
- `schema` - Iceberg schema generation (`generate_iceberg_schema`, depends on `rest`)
- `macros` - `#[derive(SObject)]` (SOQL field list, child subqueries, external ID lookups and create/update bodies from a struct) and `soql!` (safe value binding), from the `force-macros` crate
- `ui` - UI API (layout-aware records, metadata, list views, favorites)
- `graphql` - GraphQL API (queries, mutations, variables)
- `data_cloud` - Data Cloud REST Connect API (Query Connect SQL with status and row paging, two-step token exchange)
- `apex_rest` - Generic Apex REST API (custom `/services/apexrest/` endpoints)
- `cpq` - Salesforce CPQ API (quote lifecycle, product config, documents, amendments)
- `consent` - Consent & Portability API (GDPR/CCPA consent checks, data export)
- `models` - Agentforce Models API (Einstein LLM gateway: text/chat/embeddings on `api.salesforce.com`)
- `agent_api` - Agentforce Agent API (headless agent sessions on `api.salesforce.com`)
- `prompt_templates` - Prompt Builder template generations (`einstein/prompt-templates/{name}/generations`, Connect REST on the org)
- `agent_testing` - Agentforce Testing API (`AiEvaluationDefinition` runs with polling, conversational tests)
- `agentforce` - Umbrella feature (models + agent_api + prompt_templates + agent_testing)
- `invocable_actions` - Invocable Actions REST API (list/describe/invoke standard and custom actions: flows, Apex, quick actions)
- `streaming` - Streaming API (CometD/Bayeux long polling: PushTopics `/topic/`, generic `/u/`, platform `/event/`, change `/data/` events with replay)
- `account_engagement` - Account Engagement (Pardot) API v5 (separate `pi.pardot.com` host, business-unit-scoped prospects/lists/campaigns/etc.)
- `analytics` - Reports & Dashboards REST API (report runs/instances/describe, dashboard results/refresh/status)
- `soap` - Classic SOAP Partner API (untyped generic CRUD/query/search/describe, relationships, merge/convertLead/passwords, `LimitInfoHeader` over `/services/Soap/u/`, OAuth token in `SessionHeader`)
- `api_catalog` - API Catalog: MCP server registry (`/api-catalog/mcp-servers`, v68.0+) and REST APIs (`/api-catalog/rest-apis`, v69.0+)
- `metadata` - Metadata API (deploy/retrieve zips over `/services/Soap/m/`, status polling, zip helpers; depends on `soap`)
- `jwt` - JWT Bearer authentication flow
- `auth_code` - OAuth 2.0 Authorization Code + PKCE flow (interactive/browser-based clients)
- `saml_bearer` - OAuth 2.0 SAML Bearer Assertion flow (exchange an IdP-signed SAML assertion, RFC 7522)
- `device_flow` - OAuth 2.0 Device Flow (headless CLIs/devices: user code + verification URL, polling, refresh token)
- `dpop` - DPoP (RFC 9449) ES256 proofs on token requests and REST-family calls, with nonce retry (`with_dpop` on client credentials, JWT bearer, auth code, SAML bearer, device flow)
- `username_password` - Username-password flow (deprecated by Salesforce, feature-gated as speed bump)
- `mock` - Testing utilities (wiremock-backed test doubles)
- `full` - All common features (rest + files + tooling + bulk + composite + jwt + auth_code + saml_bearer + device_flow + dpop + ui + graphql + data_cloud + apex_rest + consent + models + agent_api + account_engagement + analytics + soap + api_catalog + prompt_templates + agent_testing + invocable_actions + streaming + macros)
- `all` - Everything: `full` plus specialized APIs (schema + data_utility + composite_graph + cpq + metadata)

> **Note:** Pub/Sub is **not** a `force` feature. The gRPC Pub/Sub API lives in the separate `force-pubsub` sibling crate (see [ADR-018](docs/adr/018-force-pubsub-crate.md)).

### 2. Compile-Time Auth Safety (Phantom Type State Pattern)
The builder uses phantom types to enforce authentication at compile time:
```rust
// Won't compile - client requires authentication
let client = ForceClient::builder()
    .instance_url("https://na1.salesforce.com")
    .build(); // ERROR: No method `build` on ForceClientBuilder<Unauthenticated>

// Compiles - type state transitions to Authenticated<ClientCredentials>
let client = ForceClient::builder()
    .instance_url("https://na1.salesforce.com")
    .with_client_credentials("client_id", "client_secret")  // Transitions state
    .build()?; // OK: ForceClient<ClientCredentials>
```
See [ADR-005](docs/adr/005-compile-time-auth-safety.md) for phantom type design details.

### 3. Handler Pattern for API Organization
API operations are accessed through lightweight handler objects for clear namespacing:
```rust
use force::api::rest_operation::RestOperation; // Required for CRUD/Query/Describe

// REST API operations
let accounts = client.rest().query("SELECT Id FROM Account").await?;
let contact_id = client.rest().create("Contact", &data).await?;

// Tooling API operations (feature: tooling) - same trait, different URL prefix
let classes = client.tooling().query("SELECT Id FROM ApexClass").await?;
let result = client.tooling().execute_anonymous("System.debug('hi');").await?;

// Bulk API operations (feature: bulk)
let job = client.bulk().query("SELECT Id FROM Contact").await?;

// Composite API operations (feature: composite)
let result = client.composite().request(composite_req).await?;
let ids = client.composite().tree("Account").record(account_tree).execute().await?.into_ids()?;

// Apex REST operations (feature: apex_rest) - custom Apex REST endpoints
let data: Value = client.apex_rest().post("MyNamespace/MyEndpoint", &body).await?;

// CPQ operations (feature: cpq) - typed Salesforce CPQ API
let quote = client.cpq().read_quote("a0x000000000001AAA").await?;
let calculated = client.cpq().calculate_quote(&quote).await?;

// Consent operations (feature: consent) - GDPR/CCPA compliance
let consent = client.consent().read_consent("email", &["001xx..."]).await?;
```
See [ADR-006](docs/adr/006-handler-pattern.md) for handler pattern rationale.
See [ADR-019](docs/adr/019-tooling-api-design.md) for the `RestOperation` trait extraction.
See [ADR-023](docs/adr/023-apex-rest-cpq-design.md) for the Apex REST + CPQ layered design.

### 4. TDD RED-GREEN-REFACTOR
Every feature follows strict test-driven development:
1. **RED** - Write failing test first
2. **GREEN** - Minimal implementation to pass
3. **REFACTOR** - Clean up while tests stay green

No production code without a test driving it.

### 5. Strong Typing & Semantic Safety
```rust
// Bad - primitives hide intent
fn query(id: String, version: String) -> Result<()>

// Good - newtypes enforce correctness
fn query(id: SalesforceId, version: ApiVersion) -> Result<()>
```

### 6. Error Handling Philosophy
- `thiserror` for library errors (this crate)
- Clear error hierarchy with context
- No `unwrap()` or `expect()` in production code
- Errors map to HTTP status codes and Salesforce error responses

## Module Structure

```
crates/force/src/
├── lib.rs                  # Public API surface
├── config.rs              # ClientConfig, Environment
├── session.rs             # Session (resolved auth + config + base URL resolution)
├── error.rs               # Error hierarchy (single file, thiserror)
├── types.rs               # types module root (re-exports)
├── types/
│   ├── salesforce_id.rs   # SalesforceId newtype (15/18 char validation)
│   ├── api_version.rs     # ApiVersion newtype (v68.0 format, release_name), ApiVersionSetting (pinned or latest)
│   ├── query.rs           # QueryResult, DynamicSObject
│   ├── sobject.rs
│   ├── describe.rs
│   ├── explain.rs
│   ├── common.rs
│   └── validator.rs
├── auth/
│   ├── mod.rs
│   ├── authenticator.rs   # Authenticator trait
│   ├── token.rs           # AccessToken, TokenResponse
│   ├── token_manager.rs   # TokenManager
│   ├── client_credentials.rs
│   ├── jwt_bearer.rs      # Feature-gated: jwt
│   ├── auth_code.rs       # Feature-gated: auth_code (Authorization Code + PKCE)
│   ├── saml_bearer.rs     # Feature-gated: saml_bearer (SAML 2.0 bearer assertion, RFC 7522)
│   ├── device_flow.rs     # Feature-gated: device_flow (OAuth 2.0 Device Flow: codes, polling, refresh)
│   ├── dpop.rs            # Feature-gated: dpop (DpopKey ES256 proofs, Dpop nonce cache)
│   ├── username_password.rs # Feature-gated: username_password
│   └── data_cloud.rs      # Feature-gated: data_cloud (decorator authenticator)
├── http/
│   ├── mod.rs
│   ├── executor.rs        # HttpExecutor: HTTP layer with middleware (retry + 401 refresh)
│   ├── retry.rs           # Exponential backoff + 429/Retry-After handling
│   ├── telemetry.rs       # Request telemetry hooks
│   ├── error.rs           # HTTP error mapping
│   └── tests.rs
├── client/
│   ├── mod.rs             # ForceClient<Auth>
│   └── builder.rs         # ForceClientBuilder
├── schema/                # Feature: schema (Iceberg/Avro/dbt/DBML/... generators + analyzers)
├── data/                  # Data tooling (faker, masker, seeder, validator, profiler, archiver)
└── api/
    ├── rest/              # Feature: rest (default)
    ├── check.rs           # client.check::<T>(): derived struct vs describe
    ├── save/              # client.save (Collections or Bulk) and insert_nested, SaveReport, RowOutcome
    ├── bulk/              # Feature: bulk (load_plan/: preview, apply, undo a load)
    ├── composite/         # Feature: composite
    ├── tooling/           # Feature: tooling
    ├── ui/                # Feature: ui
    │   ├── mod.rs         # UiHandler + HTTP helpers
    │   ├── types.rs       # FieldValueRepresentation, LayoutType, Mode
    │   ├── records.rs     # record_ui, get/create/update/delete_record, defaults
    │   ├── object_info.rs # object_info, object_infos_batch
    │   ├── layouts.rs     # layout
    │   ├── list_views.rs  # list_ui, list_views, list_records, list_info
    │   ├── actions.rs     # record_actions
    │   ├── lookups.rs     # lookup, filtered_lookup
    │   └── favorites.rs   # get/create/update/delete favorites
    ├── graphql/           # Feature: graphql
    │   ├── mod.rs         # GraphqlHandler + query methods + URL resolver
    │   ├── types.rs       # GraphqlRequest, GraphqlResponse, GraphqlError
    │   └── error.rs       # GraphqlErrorResponse wrapper
    ├── data_cloud/        # Feature: data_cloud
    │   ├── mod.rs         # DataCloudHandler + URL resolution (ssot/) + HTTP helpers
    │   ├── types.rs       # SqlQueryRequest, DataCloudRecord, ColumnMetadata
    │   ├── query_connect.rs # Query Connect types, CompletionStatus, SqlQueryPolicy, paging plan
    │   ├── sql.rs         # execute_sql(_with), submit/status/rows/cancel (ssot/query-sql)
    │   └── query.rs       # Legacy ssot/query endpoint (query_sql, deprecated)
    ├── apex_rest/         # Feature: apex_rest
    │   └── mod.rs         # ApexRestHandler + resolve_apex_rest_url + HTTP methods
    ├── cpq/               # Feature: cpq (depends on apex_rest)
    │   ├── mod.rs         # CpqHandler + ServiceRouter dispatch helpers
    │   ├── types.rs       # QuoteModel, QuoteLineModel, ProductModel, ConfigurationModel
    │   ├── error.rs       # CpqErrorResponse
    │   ├── quote.rs       # read_quote, save_quote, calculate_quote, add_products
    │   ├── product.rs     # load_product
    │   ├── config.rs      # load_config, validate_config
    │   ├── document.rs    # generate_document
    │   └── contract.rs    # amend_contract
    ├── consent/           # Feature: consent
    │   ├── mod.rs         # ConsentHandler + URL resolvers
    │   ├── types.rs       # ConsentValue, ConsentRecord, PortabilityRequest/Response
    │   ├── action.rs      # read_consent, read_consent_multi
    │   └── portability.rs # request_portability, check_portability_status
    ├── models/            # Feature: models (Agentforce Models API, api.salesforce.com host)
    │   ├── mod.rs         # ModelsHandler + AI_PLATFORM_HOST + with_host + Models headers + submit_feedback
    │   └── types.rs       # ModelName, GenerateText/ChatGeneration/Embedding req+resp
    ├── agent_api/         # Feature: agent_api (Agentforce Agent API, api.salesforce.com host)
    │   ├── mod.rs         # AgentHandler + start/send/end session + send_message_stream (SSE)
    │   ├── stream.rs      # Crate-private WHATWG SSE decoder (1 MiB/event) + AgentStreamEvent
    │   └── types.rs       # StartSessionRequest, SendMessageRequest, AgentMessage, SessionEndReason
    ├── account_engagement/ # Feature: account_engagement (Pardot API v5)
    │   ├── mod.rs         # AccountEngagementHandler + host selection + BU header + escape hatch
    │   ├── types.rs       # AccountEngagementId, QueryResponse<T> ({values, nextPageToken, nextPageUrl})
    │   ├── prospects.rs   # Prospect (full CRUD)
    │   ├── lists.rs       # List + ListMembership (full CRUD)
    │   ├── campaigns.rs   # Campaign (query/get/create)
    │   ├── custom_fields.rs # CustomField (full CRUD)
    │   ├── forms.rs       # Form (query/get/create/delete)
    │   └── emails.rs      # Email (query/get/send)
    ├── analytics/         # Feature: analytics (Reports & Dashboards REST API)
    │   ├── mod.rs         # AnalyticsHandler + analytics/ URL resolver + HTTP helpers
    │   ├── types.rs       # ReportResults, FactMapEntry, ReportMetadata, ReportInstance, Dashboard* types
    │   ├── reports.rs     # run_report(_async/_with_metadata), instances, describe, list, query, report types
    │   └── dashboards.rs  # list/describe/get_results/refresh/status
    ├── api_catalog/       # Feature: api_catalog (MCP server registry v68.0+, REST APIs v69.0+)
    │   ├── mod.rs         # ApiCatalogHandler: list/create/get/update/delete/fetch + assets
    │   ├── rest_apis.rs   # REST APIs, versions, operations, connections (v69.0+)
    │   ├── rest_types.rs  # RestApi, RestApiVersion, RestApiConnection, typed ids
    │   └── types.rs       # McpServer, McpFetchedAsset, inputs (secret-safe OAuth input)
    ├── prompt_templates/  # Feature: prompt_templates (Prompt Builder generations, Connect REST)
    │   ├── mod.rs         # PromptTemplatesHandler: generate, generate_version
    │   └── types.rs       # PromptTemplateRequest (valueMap inputs), PromptTemplateResponse
    ├── agent_testing/     # Feature: agent_testing (Agentforce Testing API)
    │   ├── mod.rs         # AgentTestingHandler: runs + wait_for_run/run_and_wait, conversational tests
    │   └── types.rs       # TestRunStatus, TestRunResults, TestMetricResult, Conversational* types
    ├── actions/           # Feature: invocable_actions (Invocable Actions REST API)
    │   ├── mod.rs         # ActionsHandler: list/describe/invoke standard and custom actions
    │   └── types.rs       # ActionList, ActionDescription, ActionResult (one per input)
    ├── streaming/         # Feature: streaming (CometD/Bayeux long polling)
    │   ├── mod.rs         # StreamingHandler, StreamingSubscription (next_event, reconnect, replay), StreamingConfig
    │   └── bayeux.rs      # Bayeux messages, StreamingChannel, ReplayFrom, StreamingEvent, cookie jar
    ├── soap/              # Feature: soap (classic SOAP Partner API)
    │   ├── mod.rs         # SoapHandler + send/dispatch + fault-retry + endpoint URL
    │   ├── envelope.rs    # SOAP envelope + SessionHeader/CallOptions + sObject serialization + escaping
    │   ├── types.rs       # SObject, SaveResult/UpsertResult/DeleteResult, QueryResult, UserInfo, describe types
    │   ├── fault.rs       # SoapFault (ForceError::Soap) + fault parsing
    │   ├── parse.rs       # Namespace-prefix-agnostic DOM + per-call response parsers
    │   ├── crud.rs        # create/update/upsert/delete/retrieve
    │   ├── query.rs       # query/query_more/query_all/search
    │   ├── describe.rs    # describe_sobject/describe_sobjects/describe_global
    │   ├── typed.rs       # serde bridge: *_typed::<T> (query/retrieve/create/update/upsert), nested relationships
    │   ├── ops.rs         # merge/convert_lead/set_password/reset_password
    │   └── misc.rs        # get_user_info/get_server_timestamp
    ├── metadata/          # Feature: metadata (Metadata API, /services/Soap/m/)
    │   ├── mod.rs         # MetadataHandler: deploy/retrieve/status/cancel + poll + *_and_wait
    │   ├── types.rs       # AsyncProcessId, DeployOptions, RetrieveRequest, DeployResult, RetrieveResult
    │   ├── wire.rs        # Metadata SOAP envelopes + response parsers
    │   ├── error.rs       # MetadataError (DeployFailed/RetrieveFailed/Timeout)
    │   └── zip.rs         # zip_dir/zip_entries/read_entries/unzip_to_dir with limits
    └── ...                # Other API surfaces
```

## Authentication Flows

```mermaid
sequenceDiagram
    participant App
    participant Client as ForceClient
    participant TM as TokenManager
    participant Auth as Authenticator
    participant SF as Salesforce

    App->>Client: query(soql)
    Client->>TM: get_token()

    alt Token valid
        TM-->>Client: access_token
    else Token expired/missing
        TM->>Auth: authenticate()
        Auth->>SF: POST /services/oauth2/token
        SF-->>Auth: access_token + metadata
        Auth-->>TM: AccessToken
        TM-->>Client: access_token
    end

    Client->>SF: GET /query?q=SELECT...
    alt Success
        SF-->>Client: 200 OK + records
        Client-->>App: QueryResult
    else 401 Unauthorized
        SF-->>Client: 401
        Client->>TM: invalidate_token()
        TM->>Auth: authenticate()
        Auth->>SF: POST /services/oauth2/token
        SF-->>Auth: new access_token
        Client->>SF: GET /query (retry with new token)
        SF-->>Client: 200 OK + records
        Client-->>App: QueryResult
    end
```

## Development Workflow

### Prerequisites
```bash
rustc 1.92+ (edition 2024)
cargo-watch
cargo-nextest (recommended)
```

### Running Tests
```bash
# Run all tests with nextest
cargo nextest run

# Run with coverage
cargo tarpaulin --workspace --out Lcov

# Run specific feature tests
cargo test --features jwt
cargo test --features bulk
```

### CI tasks (`cargo xtask`)
Every CI step runs `cargo xtask <task>` (the `xtask/` crate, scripted with `smop`; see
[ADR-051](docs/adr/051-ci-on-xtask-smop.md) and [xtask/README.md](xtask/README.md)).
`cargo xtask ci` runs the Fast Gates job locally; `cargo xtask --help` lists the rest.
When a workflow needs a new command, add it as a task with a test pinning its command
line, then call it from the YAML.

### Code Quality
```bash
# Format (required before commit)
cargo fmt --all

# Lint with pedantic + nursery
cargo clippy --workspace --all-features -- -D warnings

# Check docs
cargo doc --no-deps --all-features
```

### Pre-Commit Checklist
- [ ] `cargo fmt` passes
- [ ] `cargo clippy` passes with no warnings
- [ ] `cargo test` passes (all features)
- [ ] Test coverage >= 85%
- [ ] New public APIs have doc comments
- [ ] ADR created for architectural decisions

## Testing Strategy

### Unit Tests
- Co-located with implementation in each module
- Use TDD RED-GREEN-REFACTOR cycle
- Mock external dependencies

### Integration Tests
```
tests/
├── auth_flows.rs          # End-to-end auth flows
├── rest_api.rs            # REST API integration
└── common/
    └── fixtures.rs        # Shared test fixtures
```

### Test Doubles
```rust
// Feature-gated mock support
#[cfg(feature = "mock")]
use force::testing::{MockForceClient, MockAuthenticator};
```

## Feature Roadmap

The roadmap lives in [docs/ROADMAP.md](docs/ROADMAP.md): a summary of what shipped, a ranked
list of what's next, and what is not planned. Usage docs for each shipped surface are in
[docs/guide/surfaces/](docs/guide/surfaces/README.md), and design specs for unbuilt work are in
[docs/vantage/](docs/vantage/README.md). When a feature ships, move it from "Next" to "Shipped"
in the roadmap in the same PR. A new surface or feature also needs a row in the agent skill
([skills/force-rs/SKILL.md](skills/force-rs/SKILL.md)); `scripts/onramp/check_skill.py` fails CI without it.

## Configuration

### Environment-Based Config
```rust
use force::{Environment, ForceClient};

let client = ForceClient::builder()
    .environment(Environment::Production)  // or Sandbox, Custom
    .with_client_credentials("client_id", "client_secret")
    .build()?;
```

### Manual Config
```rust
use force::{ClientConfig, ForceClient};

let config = ClientConfig::builder()
    .instance_url("https://custom.my.salesforce.com")
    .api_version("v68.0")
    .timeout_seconds(30)
    .max_retries(3)
    .build()?;

let client = ForceClient::with_config(config)
    .with_jwt_bearer(jwt_config)
    .build()?;
```

## Performance Considerations

### Connection Pooling
- `reqwest` connection pool (default: 10 connections)
- Configurable via `ClientConfig`

### Rate Limiting
- Automatic 429 retry with exponential backoff
- Respects `Retry-After` headers
- Per-org rate limits (24-hour rolling window)

### Timeout Strategy
```rust
ClientConfig::builder()
    .connect_timeout(5)      // Connection timeout
    .request_timeout(30)     // Request timeout
    .build()
```

## Security

### Credential Management
```rust
use secrecy::{Secret, ExposeSecret};

// Credentials never logged or displayed
let client = ForceClient::builder()
    .with_client_credentials(
        "client_id",
        Secret::new("client_secret")  // Wrapped in secrecy
    )
    .build()?;
```

### Token Storage
- Tokens managed by `TokenManager`
- In-memory storage (default)
- Optional persistent storage (custom implementation)

### TLS/SSL
- `rustls` for TLS (no OpenSSL dependency)
- Certificate verification enforced
- Minimum TLS 1.2

## Usage Examples

The `examples/` directory contains complete, runnable examples demonstrating best practices:

### REST API Examples

1. **`org_limits.rs`** - Retrieve and display org limits with threshold warnings
   ```bash
   SF_CLIENT_ID=xxx SF_CLIENT_SECRET=yyy cargo run --example org_limits
   ```

2. **`basic_crud.rs`** - Full CRUD lifecycle (Create, Read, Update, Delete, Upsert)
   ```bash
   SF_CLIENT_ID=xxx SF_CLIENT_SECRET=yyy cargo run --example basic_crud
   ```

3. **`soql_query.rs`** - Typed SOQL queries with pagination and aggregates
   ```bash
   SF_CLIENT_ID=xxx SF_CLIENT_SECRET=yyy cargo run --example soql_query
   ```

4. **`dynamic_query.rs`** - Dynamic queries using `DynamicSObject` for flexibility
   ```bash
   SF_CLIENT_ID=xxx SF_CLIENT_SECRET=yyy cargo run --example dynamic_query
   ```

5. **`search.rs`** - Multi-object SOSL search with various patterns
   ```bash
   SF_CLIENT_ID=xxx SF_CLIENT_SECRET=yyy cargo run --example search
   ```

6. **`describe.rs`** - Schema introspection and metadata exploration
   ```bash
   SF_CLIENT_ID=xxx SF_CLIENT_SECRET=yyy cargo run --example describe
   ```

### Tooling API Examples

7. **`tooling.rs`** - Apex class queries, anonymous execution, completions, and test running
   ```bash
   SF_CLIENT_ID=xxx SF_CLIENT_SECRET=yyy cargo run --example tooling --features tooling
   ```

### Quick Start

```rust
use force::auth::ClientCredentials;
use force::client::builder;
use serde_json::json;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Authenticate
    let auth = ClientCredentials::new(client_id, client_secret);
    let client = builder().authenticate(auth).build().await?;

    // Query with dynamic results
    let result = client.rest()
        .query("SELECT Id, Name FROM Account LIMIT 5")
        .await?;

    for record in result.records {
        let name: String = record.get_field("Name")?;
        println!("{}", name);
    }

    // Query with typed results
    #[derive(serde::Deserialize)]
    struct Account {
        #[serde(rename = "Id")]
        id: String,
        #[serde(rename = "Name")]
        name: String,
    }

    let typed_result = client.rest()
        .query_typed::<Account>("SELECT Id, Name FROM Account")
        .await?;

    // Create a record
    let contact_id = client.rest()
        .create("Contact", &json!({
            "FirstName": "Jane",
            "LastName": "Doe",
            "Email": "jane@example.com"
        }))
        .await?;

    // Update a record
    client.rest()
        .update("Contact", &contact_id, &json!({
            "Phone": "+1-555-0100"
        }))
        .await?;

    // Delete a record
    client.rest()
        .delete("Contact", &contact_id)
        .await?;

    Ok(())
}
```

## Related Projects

Sibling crates in this workspace:
- **force-macros** - Proc macros behind the `macros` feature of `force`; never a direct dependency (see [ADR-053](docs/adr/053-force-macros-crate.md))
- **force-pubsub** - Salesforce Pub/Sub API (gRPC) client (see [ADR-018](docs/adr/018-force-pubsub-crate.md))
- **force-sync** - Correctness-first bidirectional Salesforce ↔ Postgres sync engine (see [ADR-026](docs/adr/026-force-sync-crate.md)). Feature `durable` runs it as autumn-harvest workflows (see [ADR-036](docs/adr/036-durable-sync-on-autumn-harvest.md))
- **force-lake** - One-way Salesforce → S3 Tables / Apache Iceberg analytics sink: snapshots (see [ADR-030](docs/adr/030-force-lake-crate.md)) and, with feature `cdc`, change events merged in with Athena `MERGE` (see [ADR-043](docs/adr/043-force-lake-cdc.md))
- **force-marketingcloud** - Standalone Salesforce Marketing Cloud Engagement REST API client (see [ADR-034](docs/adr/034-marketing-cloud-engagement-crate.md)); feature `soap` adds the SOAP API (see [ADR-048](docs/adr/048-marketing-cloud-soap.md))

This crate integrates with the Mark's Rust ecosystem:
- **aletheiadb** - Bi-temporal graph database for Salesforce data models
- **vangoh** - AI-native CRM built on AletheiaDB
- **thorp** - Quant trading platform using Salesforce data

## ADRs (Architecture Decision Records)

Significant architectural decisions are documented in `docs/adr/` (index: [docs/adr/README.md](docs/adr/README.md)):
- [ADR-001](docs/adr/001-workspace-structure.md) - Workspace Structure and Module Organization
- [ADR-002](docs/adr/002-authentication-strategy.md) - Authentication Strategy and Trait Design
- [ADR-003](docs/adr/003-error-handling.md) - Error Handling Strategy with thiserror
- [ADR-004](docs/adr/004-feature-gates.md) - Feature Flag Strategy for API Surfaces
- [ADR-005](docs/adr/005-compile-time-auth-safety.md) - Compile-Time Auth Safety with Phantom Types
- [ADR-006](docs/adr/006-handler-pattern.md) - Handler Pattern for API Operations
- [ADR-007](docs/adr/007-rest-api-design.md) - REST API Design Decisions
- [ADR-008](docs/adr/008-bulk-api-design.md) - Bulk API 2.0 Design Decisions
- [ADR-009](docs/adr/009-decouple-storage-from-core.md) - Decouple Storage from Core (Superseded)
- [ADR-010](docs/adr/010-internal-shared-state.md) - Internal Shared State Pattern
- [ADR-011](docs/adr/011-remove-pub-sub-support.md) - Remove Pub/Sub Support
- [ADR-012](docs/adr/012-http-layer-refactoring.md) - HTTP Layer Refactoring & Observability
- [ADR-013](docs/adr/013-rename-inner-to-session.md) - Rename Inner to Session
- [ADR-014](docs/adr/014-query-plan-support.md) - Query Plan Support
- [ADR-015](docs/adr/015-merge-storage-into-auth.md) - Merge Storage Logic into Auth
- [ADR-016](docs/adr/016-isolate-auth-types.md) - Isolate Auth Types
- [ADR-017](docs/adr/017-decomposed-rest-api.md) - Decomposed REST API Module
- [ADR-018](docs/adr/018-force-pubsub-crate.md) - Implement Pub/Sub as a Separate Workspace Crate
- [ADR-019](docs/adr/019-tooling-api-design.md) - RestOperation Trait and Tooling API Design
- [ADR-020](docs/adr/020-ui-api-design.md) - UI API Design
- [ADR-021](docs/adr/021-graphql-api-design.md) - GraphQL API Design
- [ADR-022](docs/adr/022-data-cloud-api-design.md) - Data Cloud API Design
- [ADR-023](docs/adr/023-apex-rest-cpq-design.md) - Apex REST and CPQ API Design
- [ADR-024](docs/adr/024-consent-portability-api-design.md) - Consent & Portability API Design
- [ADR-025](docs/adr/025-username-password-auth.md) - Username-Password Authentication Flow
- [ADR-026](docs/adr/026-force-sync-crate.md) - Create `force-sync` as a Postgres-First Sync Engine
- [ADR-027](docs/adr/027-authorization-code-pkce-auth.md) - OAuth 2.0 Authorization Code Flow with PKCE
- [ADR-028](docs/adr/028-agentforce-api-design.md) - Agentforce API Design (Models + Agent)
- [ADR-029](docs/adr/029-account-engagement-api-design.md) - Account Engagement (Pardot) API v5 Design
- [ADR-030](docs/adr/030-force-lake-crate.md) - Create `force-lake` as a Salesforce → Iceberg Snapshot Sink
- [ADR-031](docs/adr/031-reports-dashboards-api-design.md) - Reports & Dashboards (Analytics) API Design
- [ADR-032](docs/adr/032-soap-api-design.md) - SOAP API Design
- [ADR-033](docs/adr/033-live-contract-test-harness.md) - Tiered, Env-Gated Live-Contract Test Harness
- [ADR-034](docs/adr/034-marketing-cloud-engagement-crate.md) - Create `force-marketingcloud` as a Standalone Engagement Crate
- [ADR-035](docs/adr/035-winter-27-v68-adoption.md) - Winter '27 (API v68.0) Adoption
- [ADR-036](docs/adr/036-durable-sync-on-autumn-harvest.md) - Durable force-sync on autumn-harvest
- [ADR-037](docs/adr/037-cdc-sparse-change-events.md) - Sparse Salesforce change events in force-sync capture
- [ADR-038](docs/adr/038-jiff-date-time.md) - jiff for date and time, replacing chrono
- [ADR-039](docs/adr/039-data-cloud-query-connect.md) - Data Cloud Query Connect (`ssot/query-sql`)
- [ADR-040](docs/adr/040-saml-bearer-flow.md) - SAML Bearer Assertion Flow
- [ADR-041](docs/adr/041-metadata-api-design.md) - Metadata API Design
- [ADR-042](docs/adr/042-dpop-support.md) - DPoP (RFC 9449) proof-of-possession support
- [ADR-043](docs/adr/043-force-lake-cdc.md) - force-lake CDC ingestion with a change table and Athena MERGE
- [ADR-044](docs/adr/044-force-sync-composite-graph-lane.md) - force-sync Composite Graph apply lane for parent references
- [ADR-045](docs/adr/045-agentforce-follow-ups.md) - Agentforce follow-ups: feedback, Prompt Templates, Testing, Invocable Actions
- [ADR-046](docs/adr/046-bulk-pk-chunking.md) - Bulk PK chunking relies on Bulk API 2.0, with a blocker check
- [ADR-047](docs/adr/047-streaming-api-cometd.md) - Streaming API over CometD long polling
- [ADR-048](docs/adr/048-marketing-cloud-soap.md) - Marketing Cloud SOAP API in force-marketingcloud
- [ADR-049](docs/adr/049-device-flow.md) - OAuth 2.0 Device Flow
- [ADR-050](docs/adr/050-sobject-tree-api.md) - sObject Tree API in the `composite` feature
- [ADR-051](docs/adr/051-ci-on-xtask-smop.md) - CI tasks run through `cargo xtask`, scripted with smop
- [ADR-052](docs/adr/052-typed-ids-and-api-version.md) - Typed IDs in URLs, a typed API version, and typed force-sync row IDs
- [ADR-053](docs/adr/053-force-macros-crate.md) - A `force-macros` crate for `#[derive(SObject)]` and `soql!`
- [ADR-054](docs/adr/054-sobject-writes-and-children.md) - Safe writes and child records in `#[derive(SObject)]`
- [ADR-055](docs/adr/055-bulk-load-plans.md) - Load plans: preview, apply and undo a Bulk load
- [ADR-056](docs/adr/056-derived-structs-end-to-end.md) - Save, check and follow structs that derive `SObject`

## Contributing

This is a personal project following Mark's coding standards. Key requirements:
- Strict TDD with RED-GREEN-REFACTOR
- 85-90% test coverage minimum
- `cargo fmt` before every commit
- `cargo clippy` with pedantic/nursery
- ADRs for architectural decisions

## License

MIT OR Apache-2.0
