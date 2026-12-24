# API Surfaces

Each API surface is a handler on `ForceClient`, compiled only when its feature is on.
All handlers share one session, HTTP stack, retry policy and error type
([auth](../02-choosing-an-auth-flow.md), [operations](../03-operations.md)).

REST and Tooling CRUD, query and describe need the `RestOperation` trait in scope:

```rust
use force::api::RestOperation;
```

## Surfaces

| Surface | Accessor | Feature flag | Description |
|---------|----------|--------------|-------------|
| [REST](rest.md) | `client.rest()` | `rest` (default) | SOQL, CRUD, upsert, SOSL search, Describe, org limits |
| [Files](files.md) | `client.files()` | `files` | Upload/download `ContentVersion`, link to records via `ContentDocumentLink` |
| [Tooling](tooling.md) | `client.tooling()` | `tooling` | Apex/metadata CRUD + execute-anonymous, run-tests, completions |
| [Bulk](bulk.md) | `client.bulk()` | `bulk` | Bulk API 2.0 high-volume ingest & streaming query; preview, apply and undo a load; `client.save` for derived structs |
| [Composite](composite.md) | `client.composite()` | `composite` | Batch (25), sObject Tree (200 nested inserts) & graph (500) requests in one round-trip |
| [UI](ui.md) | `client.ui()` | `ui` | Layout-aware records, object info, list views, lookups, favorites |
| [GraphQL](graphql.md) | `client.graphql()` | `graphql` | Field-precise queries & relationships in one request; label language, GET queries |
| [Data Cloud](data-cloud.md) | `client.data_cloud()` | `data_cloud` | Data Cloud REST Connect SQL queries (two-step token exchange) |
| [Apex REST](apex-rest.md) | `client.apex_rest()` | `apex_rest` | Generic access to custom `/services/apexrest/` endpoints |
| [CPQ](cpq.md) | `client.cpq()` | `cpq` | Salesforce CPQ quote lifecycle, config, documents, amendments |
| [Consent](consent.md) | `client.consent()` | `consent` | GDPR/CCPA consent checks & data portability |
| [Data Utility](data-utility.md) | `force::data::*` | `data_utility` | Mock-record generation, org seeding, PII masking, client-side validation, field fill-rate profiling, local JSONL export |
| [Analytics](analytics.md) | `client.analytics()` | `analytics` | Reports & Dashboards REST API (runs, instances, results) |
| [Account Engagement](account-engagement.md) | `client.account_engagement()` | `account_engagement` | Pardot API v5 (separate host, business-unit-scoped) |
| [SOAP](soap.md) | `client.soap()` | `soap` | Legacy Partner SOAP API: CRUD, query/search, describe (see [ADR-032](../../adr/032-soap-api-design.md)) |
| [Metadata](metadata.md) | `client.metadata()` | `metadata` | Deploy and retrieve metadata zips with status polling (see [ADR-041](../../adr/041-metadata-api-design.md)) |
| [API Catalog](api-catalog.md) | `client.api_catalog()` | `api_catalog` | MCP server registry: register servers, fetch and manage their assets (v68.0+). REST APIs: list, inspect and delete, with versions and connections (v69.0+) |
| [Agentforce](agentforce.md) | `client.models()` / `client.agents()` / `client.prompt_templates()` / `client.agent_tests()` | `agentforce` (= `models` + `agent_api` + `prompt_templates` + `agent_testing`) | Einstein LLM gateway and feedback, headless agent sessions, Prompt Builder templates, agent tests |
| [Invocable Actions](invocable-actions.md) | `client.actions()` | `invocable_actions` | List, describe and invoke standard and custom actions (flows, Apex, quick actions) |
| [Streaming](streaming.md) | `client.streaming()` | `streaming` | CometD/Bayeux long polling: PushTopics, generic, platform and change events with replay |
| [Macros](macros.md) | `force::SObject`, `force::soql!` | `macros` | Field lists derived from structs, and values bound safely into SOQL |
| [Sibling crates](sibling-crates.md) | separate crates | — | `force-pubsub`, `force-marketingcloud`, `force-sync`, `force-lake` |

`full` enables the common surfaces; `all` adds the specialized ones such as `cpq`.
Exact sets: the crate `Cargo.toml` and
[ADR-004 — feature gates](../../adr/004-feature-gates.md).

## See also

- [Getting started](../01-getting-started.md)
- [Choosing an auth flow](../02-choosing-an-auth-flow.md)
- [Operations — retries, errors, pagination](../03-operations.md)
