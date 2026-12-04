# force-rs Roadmap

This page tracks what is still to build across the `force-rs` workspace. What
already shipped is summarised below and recorded in detail in
[CHANGELOG.md](../CHANGELOG.md). Each `force` API surface has a usage page in
[guide/surfaces/](guide/surfaces/README.md). Design specs for unbuilt work live
in [vantage/](vantage/README.md), and the reasoning behind each decision lives
in [adr/](adr/README.md).

Last reviewed: 2026-12-04, against `trunk-dev` at the v0.6.0 release.

## Shipped

### `force` (core client)

| Area | What shipped | Design |
|------|--------------|--------|
| Foundation | Workspace, `SalesforceId`/`ApiVersion` newtypes, `thiserror` hierarchy, `ForceClient<Auth>` phantom-type builder, HTTP layer with retry, 429/`Retry-After` and 401 refresh | [001](adr/001-workspace-structure.md)–[007](adr/007-rest-api-design.md), [012](adr/012-http-layer-refactoring.md) |
| Auth | Client credentials, JWT bearer (`jwt`), Authorization Code + PKCE (`auth_code`), username-password (`username_password`), refresh-token rotation, DPoP fail-fast guard | [002](adr/002-authentication-strategy.md), [025](adr/025-username-password-auth.md), [027](adr/027-authorization-code-pkce-auth.md) |
| REST | SOQL + `queryMore`, CRUD, upsert, SOSL, Describe, org limits, Versions resource, `FORMULA()` builder (Beta) | [007](adr/007-rest-api-design.md), [017](adr/017-decomposed-rest-api.md) |
| Files | `ContentVersion` upload/download, `ContentDocumentLink` (`files`) | — |
| Bulk API 2.0 | Ingest and streaming query, `refresh` and `consentImport` operations | [008](adr/008-bulk-api-design.md) |
| Composite | Batch, query batch, SOQL mass operations, Composite Graph (`composite_graph`) | — |
| Tooling | Shared `RestOperation` CRUD, execute anonymous, run tests, completions, `apexCompileResults`, `symbols`, Test Discovery | [019](adr/019-tooling-api-design.md) |
| UI API | Records, object info, layouts, list views, actions, lookups, favorites | [020](adr/020-ui-api-design.md) |
| GraphQL | Typed and partial-success queries, `lookupValues` | [021](adr/021-graphql-api-design.md) |
| Data Cloud | Two-step token exchange, legacy `ssot/query` SQL | [022](adr/022-data-cloud-api-design.md) |
| Apex REST, CPQ | Generic `/services/apexrest/` access, typed CPQ quote lifecycle | [023](adr/023-apex-rest-cpq-design.md) |
| Consent | Consent reads, portability requests | [024](adr/024-consent-portability-api-design.md) |
| Agentforce | Models API (text, chat, embeddings), Agent API sessions and SSE streaming | [028](adr/028-agentforce-api-design.md) |
| Account Engagement | Pardot API v5 prospects, lists, campaigns, custom fields, forms, emails, raw escape hatch | [029](adr/029-account-engagement-api-design.md) |
| Analytics | Reports (sync, async, ad hoc, describe) and dashboards | [031](adr/031-reports-dashboards-api-design.md) |
| SOAP Partner | Untyped CRUD, query, search, describe, serde-typed layer, `INVALID_SESSION_ID` retry | [032](adr/032-soap-api-design.md) |
| Winter '27 | v68.0 default, `latest` alias, API Catalog MCP registry (`api_catalog`) | [035](adr/035-winter-27-v68-adoption.md) |
| Tooling around the client | `force::schema` generators and analyzers, `force::data` faker/seeder/masker/validator, live-contract test harness | [014](adr/014-query-plan-support.md), [033](adr/033-live-contract-test-harness.md) |
| Dates and times | `jiff` in public APIs, replacing `chrono` | [038](adr/038-jiff-date-time.md) |

### Sibling crates

| Crate | What shipped | Design |
|-------|--------------|--------|
| `force-pubsub` | gRPC Pub/Sub subscribe and publish, Avro codec, schema cache, keepalive replay IDs | [018](adr/018-force-pubsub-crate.md) |
| `force-sync` | Postgres-first bidirectional sync: capture, plan, apply, reconcile, recovery; durable mode on autumn-harvest with CDC streams and multi-shard placement | [026](adr/026-force-sync-crate.md), [036](adr/036-durable-sync-on-autumn-harvest.md), [037](adr/037-cdc-sparse-change-events.md) |
| `force-lake` | Salesforce to S3 Tables / Iceberg snapshot sink (append and full-partition overwrite) | [030](adr/030-force-lake-crate.md) |
| `force-marketingcloud` | Marketing Cloud Engagement REST: transactional messaging, assets, contacts, data extensions, journeys | [034](adr/034-marketing-cloud-engagement-crate.md) |

## Next

Ranked by proposed priority. The order is a proposal for review; reorder it
as priorities change.

| # | Item | Crate | Why now | Source |
|---|------|-------|---------|--------|
| 1 | Typed error for HTTP 410 (retired API version) | `force` | v31.0–v40.0 stop working in Summer '27; callers need a clear error, not a generic HTTP failure | [ADR-035](adr/035-winter-27-v68-adoption.md#follow-ups-out-of-scope) |
| 2 | Data Cloud Query Connect (`ssot/query-sql` with status and row paging) | `force` | `query_sql` still calls the legacy `ssot/query` path | [ADR-035](adr/035-winter-27-v68-adoption.md#follow-ups-out-of-scope) |
| 3 | SAML bearer flow | `force` | Last missing standard OAuth flow | [vantage/saml-bearer-flow.md](vantage/saml-bearer-flow.md) |
| 4 | Metadata API (deploy, retrieve, status polling) | `force` | Largest unbuilt platform surface; needed for CI/CD use | [vantage/metadata-api.md](vantage/metadata-api.md) |
| 5 | Full DPoP support (proof signing, nonce retry) | `force` | Only a fail-fast guard ships today | [ADR-035](adr/035-winter-27-v68-adoption.md#follow-ups-out-of-scope) |
| 6 | SOAP follow-ups: `merge`, `convertLead`, `setPassword`, nested relationship records, `LimitInfoHeader` | `force` | Fill gaps in the v1 Partner client | [ADR-032](adr/032-soap-api-design.md) |
| 7 | CDC ingestion via `force-pubsub` and row-level upsert via Athena `MERGE` | `force-lake` | Snapshot-only today | [ADR-030](adr/030-force-lake-crate.md) |
| 8 | CDC follow-ups: decode `changedFields`/`nulledFields` bitmaps, fan out multi-record events, Composite Graph apply lane | `force-sync` | Explicit nulls and multi-record events are dropped or quarantined today | [ADR-037](adr/037-cdc-sparse-change-events.md), [vantage/force-sync-engine.md](vantage/force-sync-engine.md) |
| 9 | Agentforce follow-ups: Models `feedback`, Prompt Template generations, Invocable Actions, Agentforce Testing API | `force` | New Winter '27 surfaces | [ADR-028](adr/028-agentforce-api-design.md), [ADR-035](adr/035-winter-27-v68-adoption.md#follow-ups-out-of-scope) |
| 10 | Bulk API PK chunking for very large extracts | `force` | Avoids query and cursor timeouts on huge objects | [vantage/bulk-pk-chunking.md](vantage/bulk-pk-chunking.md) |
| 11 | Streaming API (CometD/Bayeux) | `force` | Legacy; Pub/Sub covers most new use | [vantage/streaming-api.md](vantage/streaming-api.md) |
| 12 | Marketing Cloud SOAP | `force-marketingcloud` | REST covers the common path | [ADR-034](adr/034-marketing-cloud-engagement-crate.md) |

### Narrowed specs

These shipped, with one piece left in each. See the spec for details.

- Streaming Files upload and download: [vantage/salesforce-files-api.md](vantage/salesforce-files-api.md)
- `DataSeeder` per-record failure reporting: [vantage/data-seeder.md](vantage/data-seeder.md)
- `SoqlQueryBuilder` subqueries: [vantage/soql-query-builder.md](vantage/soql-query-builder.md)
- `analyze_schema` zombie fields and org report: [vantage/schema-analyzer.md](vantage/schema-analyzer.md)
- `analyze_query_plan` cost threshold: [vantage/query-plan-analyzer.md](vantage/query-plan-analyzer.md)

## Not planned

- **Pub/Sub as a `force` feature.** It lives in the `force-pubsub` crate
  ([ADR-011](adr/011-remove-pub-sub-support.md), [ADR-018](adr/018-force-pubsub-crate.md)).
- **SQLite or embedded `force-sync` deployments, and direct warehouse sinks.**
  Deferred in [ADR-026](adr/026-force-sync-crate.md).
