# force-rs Roadmap

What is left to build in the `force-rs` workspace, after a summary of what shipped.
Details: [CHANGELOG.md](../CHANGELOG.md). Usage: [guide/surfaces/](guide/surfaces/README.md).
Specs for unbuilt work: [vantage/](vantage/README.md). Decisions: [adr/](adr/README.md).

Last reviewed: 2026-12-22, against `trunk-dev` and the Spring '27 release notes (preview).

## Shipped

### `force` (core client)

| Area | What shipped | Design |
|------|--------------|--------|
| Foundation | Workspace, `SalesforceId`/`ApiVersion` newtypes, typed IDs in every URL, `thiserror` hierarchy, `ForceClient<Auth>` phantom-type builder, HTTP layer with retry, 429/`Retry-After` and 401 refresh | [001](adr/001-workspace-structure.md)–[007](adr/007-rest-api-design.md), [012](adr/012-http-layer-refactoring.md), [052](adr/052-typed-ids-and-api-version.md) |
| Auth | Client credentials, JWT bearer (`jwt`), Authorization Code + PKCE (`auth_code`), SAML bearer assertion (`saml_bearer`), Device Flow (`device_flow`), username-password (`username_password`), refresh-token rotation, DPoP proofs with nonce retry (`dpop`) | [002](adr/002-authentication-strategy.md), [025](adr/025-username-password-auth.md), [027](adr/027-authorization-code-pkce-auth.md), [040](adr/040-saml-bearer-flow.md), [042](adr/042-dpop-support.md), [049](adr/049-device-flow.md) |
| REST | SOQL + `queryMore`, CRUD, upsert, SOSL, Describe, org limits, Versions resource, `FORMULA()` builder (Beta) | [007](adr/007-rest-api-design.md), [017](adr/017-decomposed-rest-api.md) |
| Files | `ContentVersion` upload/download, `ContentDocumentLink` (`files`) | — |
| Bulk API 2.0 | Ingest and streaming query, `refresh` and `consentImport` operations, PK chunking blocker check (`chunking_blockers`) | [008](adr/008-bulk-api-design.md), [046](adr/046-bulk-pk-chunking.md) |
| Composite | Batch, sObject Tree nested inserts, query batch, SOQL mass operations, Composite Graph with upsert-by-external-ID nodes (`composite_graph`) | [050](adr/050-sobject-tree-api.md) |
| Tooling | Shared `RestOperation` CRUD, execute anonymous, run tests, completions, `apexCompileResults`, `symbols`, Test Discovery | [019](adr/019-tooling-api-design.md) |
| UI API | Records, object info, layouts, list views, actions, lookups, favorites | [020](adr/020-ui-api-design.md) |
| GraphQL | Typed and partial-success queries, `lookupValues` | [021](adr/021-graphql-api-design.md) |
| Data Cloud | Two-step token exchange, Query Connect SQL (`ssot/query-sql`: submit, long-poll status, row paging, cancel, bind parameters) | [022](adr/022-data-cloud-api-design.md), [039](adr/039-data-cloud-query-connect.md) |
| Apex REST, CPQ | Generic `/services/apexrest/` access, typed CPQ quote lifecycle | [023](adr/023-apex-rest-cpq-design.md) |
| Consent | Consent reads, portability requests | [024](adr/024-consent-portability-api-design.md) |
| Agentforce | Models API (text, chat, embeddings, feedback), Agent API sessions and SSE streaming, Prompt Template generations (`prompt_templates`), Testing API runs and conversational tests (`agent_testing`) | [028](adr/028-agentforce-api-design.md), [045](adr/045-agentforce-follow-ups.md) |
| Streaming API | CometD/Bayeux long polling for PushTopics, generic, platform and change events, with replay and re-handshake (`streaming`) | [047](adr/047-streaming-api-cometd.md) |
| Invocable Actions | List, describe and invoke standard and custom actions (`invocable_actions`) | [045](adr/045-agentforce-follow-ups.md) |
| Account Engagement | Pardot API v5 prospects, lists, campaigns, custom fields, forms, emails, raw escape hatch | [029](adr/029-account-engagement-api-design.md) |
| Analytics | Reports (sync, async, ad hoc, describe) and dashboards | [031](adr/031-reports-dashboards-api-design.md) |
| SOAP Partner | Untyped CRUD, query, search, describe, serde-typed layer, `INVALID_SESSION_ID` retry, relationships, `merge`, `convertLead`, set/reset password, `LimitInfoHeader` | [032](adr/032-soap-api-design.md) |
| Metadata API | Deploy, validate, quick-deploy, cancel and retrieve zips with status polling and structured deploy failures (`metadata`) | [041](adr/041-metadata-api-design.md) |
| Winter '27 | v68.0 default, `latest` alias, API Catalog MCP registry (`api_catalog`), typed `HttpError::ApiVersionRetired` for HTTP 410 (retired API version) | [035](adr/035-winter-27-v68-adoption.md) |
| Tooling around the client | `force::schema` generators and analyzers, `force::data` faker/seeder/masker/validator/profiler, live-contract test harness | [014](adr/014-query-plan-support.md), [033](adr/033-live-contract-test-harness.md) |
| Macros | `#[derive(SObject)]` field lists and `soql!` value binding (`macros`, crate `force-macros`) | [053](adr/053-force-macros-crate.md) |
| Dates and times | `jiff` in public APIs, replacing `chrono` | [038](adr/038-jiff-date-time.md) |

### Sibling crates

| Crate | What shipped | Design |
|-------|--------------|--------|
| `force-pubsub` | gRPC Pub/Sub subscribe and publish, Avro codec, schema cache, keepalive replay IDs, change event header and field bitmap decoding | [018](adr/018-force-pubsub-crate.md) |
| `force-sync` | Postgres-first bidirectional sync: capture, plan, apply, reconcile, recovery; durable mode on autumn-harvest with CDC streams and multi-shard placement; CDC explicit nulls (decoded field bitmaps) and multi-record fan-out; Composite Graph apply lane that writes a child with its unsynced parents (`ObjectSync::parent`) | [026](adr/026-force-sync-crate.md), [036](adr/036-durable-sync-on-autumn-harvest.md), [037](adr/037-cdc-sparse-change-events.md), [044](adr/044-force-sync-composite-graph-lane.md) |
| `force-lake` | Salesforce to S3 Tables / Iceberg snapshot sink; CDC ingestion through `force-pubsub` with a change table and idempotent Athena `MERGE` (`cdc`) | [030](adr/030-force-lake-crate.md), [043](adr/043-force-lake-cdc.md) |
| `force-marketingcloud` | Marketing Cloud Engagement REST: transactional messaging, assets, contacts, data extensions, journeys; SOAP API (`soap`: retrieve with filters and paging, create, update, upsert, delete, perform, describe) | [034](adr/034-marketing-cloud-engagement-crate.md), [048](adr/048-marketing-cloud-soap.md) |

## Next

Spring '27 (API v69.0) work, in order. Other open work is in the narrowed specs below
and in [docs/vantage/](vantage/README.md).

1. **v69.0 as the default version.** `ApiVersion::V69` exists; `DEFAULT` and
   `MAX_TESTED` stay at v68.0 until production orgs have Spring '27 (expected February 2027).
2. **[API Catalog REST APIs](https://help.salesforce.com/s/articleView?id=release-notes.rn_api_catalog_connect_rest_api_endpoints.htm&release=266&type=5)**
   (`api_catalog`): list, inspect and delete REST APIs, versions and connections under
   `/api-catalog/rest-apis` (v69.0+).
3. **[Apex symbols for sObjects](https://help.salesforce.com/s/articleView?id=release-notes.rn_apex_symbol_api_updates.htm&release=266&type=5)**
   (`tooling`, Beta): `category=sobject` and the `minVersion`/`maxVersion` fields.
4. **[GraphQL](https://help.salesforce.com/s/articleView?id=release-notes.rn_api_graphql.htm&release=266&type=5)**
   (`graphql`): `Accept-Language` for labels and read-only queries over `GET`.
5. **Marketing Cloud Engagement** (`force-marketingcloud`):
   [automations by `CustomerKey`](https://help.salesforce.com/s/articleView?id=release-notes.rn_mce_automation_api_customerkey.htm&release=266&type=5)
   and the [Package Manager API](https://help.salesforce.com/s/articleView?id=release-notes.rn_mce_package_manager_api.htm&release=266&type=5).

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
- **Bulk API 1.0 and its `Sforce-Enable-PKChunking` header.** Bulk API 2.0 chunks
  large queries on its own ([ADR-046](adr/046-bulk-pk-chunking.md)).
- **SQLite or embedded `force-sync` deployments, and direct warehouse sinks.**
  Deferred in [ADR-026](adr/026-force-sync-crate.md).
