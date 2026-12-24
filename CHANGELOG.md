# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Breaking

#### `force`
- IDs that go into a URL are typed, see [ADR-052](docs/adr/052-typed-ids-and-api-version.md) and the [upgrade guide](docs/guide/06-upgrading.md). Bulk job, report, report instance, dashboard, favorite and file methods take `&SalesforceId`; Account Engagement methods take the new `AccountEngagementId` (an integer); `check_portability_status` takes the new `PortabilityRequestId`. Matching response fields (`JobInfo::id`, `BulkQueryJobInfo::id`, `ReportInstance::id`, `ReportListItem::id`, `DashboardListItem::id`, `FavoriteRepresentation::id`, `PortabilityResponse::request_id`, the Account Engagement ID fields), `IngestJob::job_id()`, and the return values of `files().upload` and `link_to_record` have the same types.
- `ClientConfig::api_version` and `DataCloudConfig::api_version` are `ApiVersionSetting` (`Pinned(ApiVersion)` or `Latest`), not strings. `RetrieveRequest::api_version` is `Option<ApiVersion>`. `Attributes::new` and `TestDiscoveryRequest::validate` take the typed version.
- Removed `QueryLocator`, which nothing used.
- Tooling: `SymbolCategory` has a new `SObject` variant, and `TypeStub`, field, property and method symbols have new fields (version ranges, and `type_parameters` on `TypeStub`). Exhaustive matches and struct literals must add them.
- With the `bulk` feature on, `ForceError` has a new `SmartIngest` variant. `SmartIngest` returns it, with the finished jobs, if it stops after Salesforce accepted a job. The cause is in its `source`.
- With the `metadata` feature on, `ForceError` has a new `Metadata` variant. Exhaustive matches on `ForceError` without a wildcard must handle it.
- SOAP: `SObject` has a new public field, `relationships`. Struct literals must add it (or use `..Default::default()`). Query results now include parent records and child subqueries there instead of dropping them, so typed structs with `#[serde(deny_unknown_fields)]` see the new keys.
- DPoP: with the `dpop` feature, `AuthenticationError` has a new `Dpop` variant. A DPoP-bound token is now accepted when the authenticator has a `Dpop` signer; SOAP, Metadata, the Data Cloud token exchange and `force-pubsub` refuse such a token with `UnsupportedTokenType` (new `AccessToken::bearer_secret`) instead of the token manager refusing it for everyone. `full` now pulls in `p256` and `zeroize`.
- `BulkQueryJobInfo` has a new public field, `error_message`. Struct literals must add it.
- `HttpError` has a new variant. Code that matches every `HttpError` variant without a wildcard must handle `ApiVersionRetired`, and code that checked `StatusError { status_code: 410, .. }` should match `ApiVersionRetired { .. }` or call `ForceError::is_api_version_retired()`.

#### `force-lake`
- `LakeCatalog` has a new required method, `snapshot_properties`. `SnapshotData` has a new public field, `properties`, and `MockCatalogLog` a new field, `snapshots`; struct literals must add them (`SnapshotData::new` is unchanged). A JSON number in a date column is now read as a day count or epoch milliseconds instead of being rejected.

#### `force-pubsub`
- `PubSubError` has new `ChangeEvent` and `Record` variants. Exhaustive matches without a wildcard must handle them.

#### `force-sync`
- Task and journal IDs are `TaskId` and `JournalId`, not `i64`, in `PgStore` methods, `enqueue_repair`, `LeasedTask`, `DeadLetter`, `DriftItem` and `AppendResult`. The database schema and stored durable workflow data do not change.
- `SourceCursor` has a new `SalesforceReplayRecord` variant. Exhaustive matches without a wildcard must handle it. `CdcWindowReport` counts and the `capture_stream` return value now count records, so a multi-record event counts once per record. A multi-record event is captured instead of quarantined.

### Added

#### `force`, `force-macros`
- Macros (`macros` feature, in `full`), from the new `force-macros` crate, see [ADR-053](docs/adr/053-force-macros-crate.md). `#[derive(force::SObject)]` builds a query's field list from a struct's serde names, with nested parent records, so a field cannot be left out of the `SELECT` and read back as `None`: `Account::select().limit(10).build()`. `force::soql!` binds escaped values into a SOQL template, checks placeholder positions, quotes and parentheses at compile time, and returns a `Soql`. New traits `SObject`, `ToSoql` and `SoqlList`, and `SoqlQueryBuilder::where_soql` for `OR`, numbers, dates and comparisons.
- `#[derive(SObject)]` writes and reads child records, see [ADR-054](docs/adr/054-sobject-writes-and-children.md). `to_insert()`, `to_update()` and `to_upsert("Key__c")` build a request body without `None`, `Id`, parents, children, system fields and `#[force(read_only)]` / `#[force(create_only)]` fields, so writing a struct back does not blank what it did not read. `to_update_clearing(&["Rating"])` blanks a field on purpose. `#[force(children)]` on a `QueryResult<T>` field selects `(SELECT .. FROM Contacts)`.
- `#[force(lookup = "Account.Erp_Id__c")]` links a parent record by its external ID when a derived struct is written. Name the object if there can be several: `"Contact:Who.Erp_Id__c"`.
- `SObject::id_key` gives the name that serde writes for `Id`.
- `force::schema::generate_sobject_struct` writes a struct that derives `SObject` from describe data, with read-only and create-only fields marked.

#### `force`
- Four ways to use a struct that derives `SObject`, see [ADR-056](docs/adr/056-derived-structs-end-to-end.md):
  - `client.save(&records)` (`bulk`) updates records with an `Id` and creates the others, or upserts with `upsert_by("Erp_Id__c")`. It uses sObject Collections, or Bulk API 2.0 above 2,000 records, sends locked rows again, and `report.failed()` gives each failed record with its reason.
  - `client.insert_nested(&records)` (`composite`) creates records with their `#[force(children)]`. One bad record does not stop the others.
  - `client.check::<T>()` (`rest`) lists missing fields, wrong types, fields you cannot write and required fields that the struct lacks.
  - `SmartIngest::execute_records` loads a stream of derived structs. It leaves out read-only fields and parents, which `execute_stream` writes into the CSV.
- `SmartIngest::poll_policy` sets how long to wait for each job. `ForceClient::from_session` builds a client on a shared session. `QueryResult` implements `From<Vec<T>>` and `FromIterator`.
- Load plans in the `bulk` feature, see [ADR-055](docs/adr/055-bulk-load-plans.md). `client.bulk().load_plan("Account", LoadKey::external_id("Erp_Id__c")).compare(&rows)` checks rows against describe and compares them with the org. Print the plan to review it, `apply` it to send only what differs and get an outcome for each row, and `undo_load` to put the records back. `max_creates` and `max_updates` refuse a plan that is too big, and `null` leaves a field alone unless it is in `clear_when_null`.
- `SoqlQueryBuilder::select_children` / `try_select_children` add a child subquery with its own `WHERE`, `ORDER BY` and `LIMIT`.
- `ApiVersion::V69` (Spring '27). The default stays v68.0 until production orgs have the release.
- `api_catalog`: REST APIs in API Catalog (`/api-catalog/rest-apis`, v69.0+). List, inspect and delete REST APIs and versions, list operations, and manage MuleSoft connections, with typed `RestApiId`, `RestApiVersionId` and `RestApiConnectionId`. Set `api_version` to v69.0 or `latest`; the default does not have these endpoints.
- `graphql`: `GraphqlHandler::with_language` sends `Accept-Language` to localize labels, and `via_get` sends read-only queries as GET with `queryInput` (documented from v69.0).
- `tooling`: `symbols()` (Beta) accepts `SymbolCategory::SObject`. Type stubs, fields, properties and methods carry `min_version`, `max_version`, `min_api_version` and `max_api_version`, and type stubs carry `type_parameters`.
- `TestLevel::RunRelevantTests` for Metadata API deploys: runs only the tests that Salesforce finds relevant to the deployed Apex.
- `SalesforceId` implements `FromStr` and `TryFrom<&str>`. `SalesforceIdError` and `ApiVersionError` are exported from `force::types`.
- sObject Tree API under the `composite` feature, see [ADR-050](docs/adr/050-sobject-tree-api.md). `client.composite().tree("Account")` inserts up to 200 parent and child records atomically. `SObjectTree` builds records with `attributes.type`/`referenceId` and child relationships; limits (200 records, 5 levels, 5 types, root type, reference-id format and uniqueness) are checked before sending. `TreeResponse` maps reference ids to new `SalesforceId`s, decodes HTTP 400 per-record errors as `has_errors`, and `into_ids()` turns them into `ForceError::Api`.
- OAuth 2.0 Device Flow (`device_flow` feature, in `full`), see [ADR-049](docs/adr/049-device-flow.md). `DeviceFlow` signs a user in from a headless CLI or device: it requests a user code and verification URL (`response_type=device_code`), shows them through `on_prompt` (stderr by default), and polls with `grant_type=device` at the server interval, adding 5 s on `slow_down` and stopping on `access_denied`, `invalid_grant`/`expired_token` or the 10-minute code lifetime. `start`, `poll` (`DevicePoll::{Token, Pending, SlowDown}`) and `wait_for_token` drive it by hand. A returned refresh token is tried before prompting again; `refresh_token` / `set_refresh_token` persist it. Supports `with_dpop` and an optional consumer secret.
- SOAP follow-ups, see [ADR-032](docs/adr/032-soap-api-design.md#follow-ups-shipped-december-2026). Query results keep parent records and child subqueries (`SObject::related`, `SObject::children`, `Relationship`); typed queries read them as nested structs and REST-shaped `{ totalSize, done, records }`. `with_relationship` writes a lookup by external ID. New calls: `merge` (`MergeRequest`/`MergeResult`), `convert_lead` (`LeadConvert`/`LeadConvertResult`), `set_password` and `reset_password` (`SecretString`). `last_limit_info()` returns the latest `LimitInfoHeader` (`LimitInfo`), shared by a client's SOAP handlers.
- OAuth 2.0 SAML Bearer Assertion flow (`saml_bearer` feature, in `full`), see [ADR-040](docs/adr/040-saml-bearer-flow.md). `SamlBearerFlow` exchanges a signed SAML 2.0 assertion for an access token ([RFC 7522](https://www.rfc-editor.org/rfc/rfc7522)). A `SamlAssertionProvider` (or an async closure via `from_fn`) supplies a fresh assertion for every token request, since Salesforce issues no refresh token. `SamlAssertion::xml` base64url-encodes XML and `SamlAssertion::encoded` accepts a pre-encoded value. The assertion is redacted from `Debug`. The crate does not build or sign assertions.
- Metadata API (`metadata` feature, in `all`): `client.metadata()` deploys, validates, quick-deploys, cancels and retrieves metadata zips over `/services/Soap/m/`. `deploy_and_wait` and `retrieve_and_wait` poll with backoff (`MetadataPollPolicy`) and fetch details or the zip once, when done. Failures are `ForceError::Metadata` (`DeployFailed` keeps every component and test failure, `RetrieveFailed`, `Timeout`). `force::api::metadata::zip` packs directories and unpacks retrieves with zip-slip and size limits. See [ADR-041](docs/adr/041-metadata-api-design.md).
- DPoP (RFC 9449) support (`dpop` feature, in `full`) for External Client Apps with "Require DPoP". `DpopKey` (ES256: generate, PKCS#8 PEM import/export, RFC 7638 thumbprint) and `Dpop` (key plus per-origin nonce cache) go on `ClientCredentials`, `JwtBearerFlow`, `SamlBearerFlow` and `AuthorizationCode` through `with_dpop`; `AuthorizeUrlBuilder::dpop_jkt` binds the authorization code. Token requests carry a proof and retry once on `use_dpop_nonce`. Every REST-family call sends `Authorization: DPoP` and a fresh proof (`htm`, query-less `htu`, `ath`, nonce), re-signed on each retry, and retries once on a 401 nonce challenge. See [ADR-042](docs/adr/042-dpop-support.md).
- `HttpError::ApiVersionRetired { api_version, message }`: a request against a retired API version (HTTP 410 GONE) now returns this typed error instead of a generic `StatusError { status_code: 410, .. }`. It applies when the request URL (`/services/data/vNN.0/` or `/services/Soap/u/NN.0`) names a version below `ApiVersion::MIN_SUPPORTED`; a 410 at a supported version means a retired or removed resource and stays a `StatusError`, now with a fix hint. The message names the version, says to set a supported `api_version`, and links the [troubleshooting guide](docs/guide/07-troubleshooting.md). It is never retried. Salesforce makes v31.0–v40.0 unsupported in Summer '27. Also adds `ForceError::is_api_version_retired()` and `HttpError::status_code()`.
- Data Cloud Query Connect API (`ssot/query-sql`), see [ADR-039](docs/adr/039-data-cloud-query-connect.md). `DataCloudHandler::execute_sql` submits a query, long-polls its status until it is complete and reads every row page; `execute_sql_with` takes bind parameters (`SqlParameter`), a data space and workload name (`QuerySqlOptions`) and limits (`SqlQueryPolicy`: wait, timeout with cancel, page size, `max_rows`). Without a reported row count, a page asks for at most `max_rows - offset + 1` rows, so memory stays bounded. `submit_sql_query`, `sql_query_status`, `sql_query_rows` and `cancel_sql_query` expose each step. `SqlQueryResult::records()` returns column-name maps like the legacy result.
- Composite Graph: `Graph::upsert(sobject, external_id_field, external_id, body, reference_id)` adds an upsert-by-external-ID node (`PATCH sobjects/{type}/{field}/{value}`, value percent-encoded), so a later node can reference the record as `@{ref.id}` whether it was created or updated.
- Agentforce follow-ups, see [ADR-045](docs/adr/045-agentforce-follow-ups.md). `ModelsHandler::submit_feedback` rates a generation (`FeedbackRequest`, `FeedbackSentiment`). New feature `prompt_templates`: `client.prompt_templates().generate(name, &req)` and `generate_version` run Prompt Builder templates (`PromptTemplateRequest` with `record_input`, `preview`, citations). New feature `agent_testing`: `client.agent_tests()` starts `AiEvaluationDefinition` runs, reads status and results, and `run_and_wait` polls to completion (`TestPollPolicy`, `TestRunResults::all_passed`); conversational tests (v67.0+) start and read their rows. New feature `invocable_actions`: `client.actions()` lists, describes and invokes standard and custom actions (flows, Apex, quick actions) with one `ActionResult` per input. `agentforce` now also enables `prompt_templates` and `agent_testing`; all three are in `full`.
- Streaming API (`streaming` feature, in `full`), see [ADR-047](docs/adr/047-streaming-api-cometd.md). `client.streaming().subscribe(channels)` handshakes and subscribes over CometD long polling (`/cometd/{version}`) to PushTopics (`/topic/`), generic channels (`/u/`), platform events (`/event/`) and change events (`/data/`). `StreamingSubscription::next_event` returns one `StreamingEvent` at a time and tracks each channel's replay position (`ReplayFrom`); a lost client re-handshakes and resubscribes from the last event, and network errors retry with backoff (`StreamingConfig`).
- Bulk: `chunking_blockers(soql)` finds the clauses that turn off Bulk API 2.0 automatic PK chunking (`ORDER BY`, `LIMIT`, subqueries, `WHERE` on `Id`), and `create_query_job` logs a `tracing` warning for them. See [ADR-046](docs/adr/046-bulk-pk-chunking.md).
- `DataProfiler` (feature `data_utility`): per-field fill rate, null count, distinct count and min/max string length. `profile` works in memory on `DynamicSObject` records; `profile_org` runs chunked aggregate SOQL (`COUNT`, optional `COUNT_DISTINCT`, optional `WHERE`) so the org does the counting. `ObjectProfile::sparse_fields` and `empty_fields` flag unused fields ([#1517](https://github.com/madmax983/force-rs/issues/1517)).
- Schema generators (`schema` feature): `generate_soql_select`/`soql_field_names` build `SELECT` lists of all, createable or updateable fields (`FieldSelection`, `SoqlSelectOptions`; Bulk-safe by default). `generate_csv_template` writes a Bulk API 2.0 ingest header with optional mock rows. `zombie_fields` + `generate_destructive_changes` + `generate_empty_package_xml` turn a `FieldUsageScanner` scan into a Metadata API destructive deploy. `generate_sql_inserts` writes seed `INSERT`s that match `generate_ddl`. New exporters: `generate_go_struct`, `generate_apex_class` (DTO with `fromSObject`) and `generate_plantuml` (ER diagram).

#### `force-lake`
- CDC ingestion (`cdc` feature), see [ADR-043](docs/adr/043-force-lake-cdc.md). `force_lake::cdc::CdcSink` follows an object's change events through `force-pubsub`, folds each batch into one change per record (re-reading gap events, compound fields and diffed long text by ID), appends it to `{Object}_changes` with the batch number and replay ID in the same Iceberg commit's snapshot summary, and applies it with an idempotent `MERGE` (`merge_sql`). `AthenaMergeRunner` runs the `MERGE` on Athena (`s3tablescatalog/<bucket>`); `MergeRunner` takes any other engine. `open` resumes from the checkpoint and re-runs the last batch's `MERGE`. `LakeCatalog::snapshot_properties` and `SnapshotData::with_property` carry the checkpoint. Date, time and datetime columns also accept the epoch numbers change events use, and `Int64` columns are supported.

#### `force-sync`
- CDC follow-ups, see [ADR-037](docs/adr/037-cdc-sparse-change-events.md#follow-ups-shipped-december-2026). `CdcSource::event_schema` (served by `PubSubHandler`) lets capture decode an update's `changedFields`/`nulledFields` bitmaps, so a field set to null is captured as an explicit null and only the named fields are kept. An event that names several records fans out to one journal row per record, with the new `SourceCursor::SalesforceReplayRecord` cursor; a record whose key cannot be resolved is quarantined alone.
- Composite Graph apply lane, see [ADR-044](docs/adr/044-force-sync-composite-graph-lane.md). `ObjectSync::parent(field, parent_object)` declares a lookup whose Postgres value is the parent's external ID. Apply sends the parent's Salesforce ID from its link; when the parent has none yet but has a Postgres change, the child and its parents are upserted in one atomic Composite Graph request and finalize writes every link, so the parent's own task becomes a no-op. A failed graph names the failed node and its error. A parent that cannot be resolved fails the child with the reason. Migration 4 adds the `sync_journal_key_idx` index. `force-sync` now enables the `force` `composite_graph` feature.

#### `force-marketingcloud`
- `client.automations()` gets, updates, deletes and runs automations by CustomerKey or ID (`AutomationRef`) and switches file triggers. `client.packages()` creates, lists and downloads Package Manager jobs (Spring '27). **Not confirmed:** Salesforce has not published the routes for get, update and delete by key, or for update and delete by ID, so test them on a non-production business unit first.
- SOAP API (`soap` feature), see [ADR-048](docs/adr/048-marketing-cloud-soap.md). `client.soap()` calls `Service.asmx` with the `fueloauth` header: `retrieve`, `retrieve_more` and `retrieve_all` (filters as `Filter`/`SimpleOperator`, `ContinueRequest` paging, `ClientIDs`, `QueryAllAccounts`), `create`, `update`, `upsert` (`UpdateAdd`), `delete`, `perform`, `describe` and `raw`. Objects are untyped `SoapObject`s with `SoapObject::data_extension_row` and `properties()` for data extensions. Per-object failures are `Ok` in `SaveResponse`; faults are `MarketingCloudError::Api`. A login-failed fault re-authenticates and retries once.

#### `force-pubsub`
- `PubSubHandler::changes::<T>(replay)` follows one object and returns each changed record as a derived struct, read again from the org, with `change.changed("Name")` and a `position()` to restart from. `changes_on` takes any change event channel. See [ADR-056](docs/adr/056-derived-structs-end-to-end.md).
- `PubSubHandler` is `Clone` for every authenticator.
- `force_pubsub::cdc`: `ChangeEventHeader`, `ChangeType` (with the `GAP_*` types) and `ChangeEvent::decode`, which decodes the `changedFields`/`nulledFields`/`diffFields` bitmaps against the event's Avro schema into `Field` and `Compound.Nested` names (`decode_field_bitmap`). `PubSubHandler::event_schema` returns an event's schema from the cache or `GetSchema`. `apache_avro` is re-exported.

#### Repository
- Agent skill in [`skills/force-rs/`](skills/force-rs/SKILL.md) for coding agents that use force-rs. CI compiles each snippet and checks that it covers every feature and surface (`scripts/onramp/check_skill.py`).

### Changed

#### `force`
- `ToolingHandler::execute_anonymous` sends the Apex code in a `POST` body when `api_version` is v69.0 or later, so it stays out of access logs and has no URL length limit. Salesforce may remove the `GET` form. Earlier versions and the `latest` alias still use `GET`.

#### Docs and CI
- CI runs on `cargo xtask`: every workflow step calls a task in the new `xtask` crate (scripted with `smop`), so `cargo xtask ci` reproduces the Fast Gates job locally. Command lines are unchanged and pinned by tests ([ADR-051](docs/adr/051-ci-on-xtask-smop.md)).
- Every rustdoc example is compiled: the 104 `ignore` fences are now `no_run` doctests (one on a crate-private function became `text`), and doc tests run on every PR. Fixing them corrected examples that called methods that do not exist (`BulkHandler::wait_for_query_job`, `JwtBearerFlow::builder`) or used private module paths.
- Every Rust block in the Markdown docs is compiled or has a written exemption (`scripts/onramp/compile_doc_fences.py`). This fixed stale examples in `crates/force/examples/README.md` and the `force-pubsub` and `force-sync` READMEs.
- The nightly live-contract run also runs the read-only examples in `crates/force/examples/`.

### Deprecated

#### `force`
- `DataCloudHandler::query_sql`, which calls the legacy `ssot/query` endpoint. Use `execute_sql` and `SqlQueryResult::records()`.

### Fixed

#### `force`
- `SmartIngest` keeps the results of finished jobs when a later one fails (`SmartIngestError::finished`), and names the job that did not finish. They were lost.
- `SmartIngest` checks the size of a new job's header and first row before it runs the job before it ([#1474](https://github.com/madmax983/force-rs/issues/1474)).
- A response whose connection breaks partway is an error. What had arrived was used as if it were complete, so a cut-off Bulk query page lost its remaining records and reported success.
- `ToolingHandler::execute_anonymous` never sends the Apex again after a 503, a timeout or a network error. On versions before v69.0 and on `latest` it goes out as a `GET`, which the client retried up to `max_retries` times, so the Apex could run more than once.
- Bulk: a required parent record inside a `#[serde(flatten)]` struct is read when all of its columns are empty, as it is without the `flatten`. The row used to fail with `invalid type: unit value` ([#1535](https://github.com/madmax983/force-rs/issues/1535)).
- Bulk: a failed job reports Salesforce's own message (`Job failed: InvalidBatch : ...`) from `insert`, `update`, `delete`, `IngestJob::poll` and `poll_until_complete`, and from Bulk queries when Salesforce sends one. Only `SmartIngest` did before; the others said "failed during processing", which is now used only when there is no message.
- Bulk query results and `deserialize_from_csv` read a dotted column (`Owner.Name`) into a nested struct field. An `Option` parent used to read back as `None` with no error. Flat fields renamed to `Owner.Name` still work. A flattened `HashMap<String, Value>` now also gets a nested `Owner` entry.
- Reading Bulk CSV with a header row that is not valid UTF-8 is an error. The rows used to be read by position.
- Device Flow docs said to use a Connected App. Since 2026-11-30 Salesforce [accepts the flow](https://help.salesforce.com/s/articleView?id=005461280&type=1) only from a local External Client App with no other OAuth flow. The guide, rustdoc, troubleshooting page and agent skill now give the requirements.
- An ID string with `../` in it could send a request to another endpoint: `bulk().delete_job("../../sobjects/Account/001...")` deleted the Account. About 39 Bulk, analytics, Account Engagement, UI favorites, files and consent methods put IDs in the URL unchecked. Their ID types now reject such input.
- `ClientConfig { api_version: "68.0" }` (no `v`) was accepted and sent every request to a bad URL. The typed version cannot hold it.
- `files().upload` and `link_to_record` return an error when a success response has no ID, not an empty string.

#### `force-lake`
- `SnapshotSink::snapshot_object` works. It kept only the first column of each Bulk row, so every snapshot of an object with records failed with `Column 'Id' is declared as non-nullable but contains null values`. Cells are now read as text and converted by the field's described type: a postal code of `02139` or an account named `NaN` stays text, and an empty cell is null.
- It no longer selects compound (`address`, `location`) and `base64` fields, which Bulk API 2.0 refuses. Their columns stay in the table, are null in a snapshot, and are always optional.
- Rows are encoded to Parquet as they arrive. Every record used to be held in memory first.
- `build_record_batch` reads decimals with an exponent (`1.39E8`) and supports the `LargeBinary` column that `base64` fields map to.

#### `force-marketingcloud`
- `TokenManager`: `invalidate()` now wins over an authentication already in flight, so a 401 no longer gets undone by a token being cached a moment later. In the soft-expiry window one caller re-authenticates while the rest keep using the still-valid token, and a failed re-auth falls back to that token instead of returning the error. The per-MID lock map no longer grows forever ([#1512](https://github.com/madmax983/force-rs/issues/1512)).

## [0.6.0] - 2026-12-04

Durable force-sync on autumn-harvest with Salesforce CDC capture, and `jiff` in place of the
unmaintained `chrono`. See [ADR-036](docs/adr/036-durable-sync-on-autumn-harvest.md),
[ADR-037](docs/adr/037-cdc-sparse-change-events.md), [ADR-038](docs/adr/038-jiff-date-time.md),
and the [upgrade guide](docs/guide/06-upgrading.md) for a fix for each breaking change.

### Breaking

#### `force`, `force-marketingcloud`
- Dates and times use [`jiff`](https://crates.io/crates/jiff) instead of `chrono`, which is unmaintained ([RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543)). See [ADR-038](docs/adr/038-jiff-date-time.md). `force::auth::AccessToken::issued_at`/`expires_at`, `force_marketingcloud::AccessToken::hard_expires_at` and `SoapHandler::get_server_timestamp` return `jiff::Timestamp`, not `DateTime<Utc>`. `AccessToken::is_expired_with_buffer` takes a `jiff::SignedDuration`, and no longer panics on an out-of-range buffer. Both crates re-export `jiff`.

#### `force-sync`
- Times are `jiff::Timestamp` instead of `DateTime<Utc>`: `ChangeEnvelope::new`/`observed_at`, `LeasedTask::lease_until`, and the `next_attempt_at` argument of `PgStore::retry_task`, `retry_task_for_worker` and `retry_task_in_tx`. The crate re-exports `jiff`. Stored `timestamptz` values are unchanged (ADR-038).

#### `force-pubsub`
- `PubSubEvent::KeepAlive` is now `KeepAlive { latest_replay_id: Option<ReplayId> }`. It carries the latest replay ID that Salesforce sends with each keepalive, so a client can resume a quiet channel with no gap. Match it as `PubSubEvent::KeepAlive { .. }`.

### Security

- Dropped `chrono` from `force`, `force-marketingcloud`, `force-pubsub` and `force-sync` (default features). It remains only as a transitive dependency of the Iceberg tree (`force-lake`) and autumn-harvest (`force-sync` `durable`), so RUSTSEC-2026-0543 (chrono) and RUSTSEC-2026-0555 (chrono-tz) are ignored in `.cargo/audit.toml` with that rationale. Removed the stale RUSTSEC-2025-0134 (rustls-pemfile) ignore and the `deny.toml` ignores that cargo-deny never sees (it only reports unmaintained crates that are direct dependencies).
- The `Security Audit` workflow now fails when `cargo audit --deny warnings` finds an advisory. It always passed before, whatever it found.
- Removed the vendored `aws-smithy-json` 0.63.0 `[patch.crates-io]` (`force-lake`). The AWS SDK crates now require 0.65, so the patch was no longer applied.

### Fixed

#### `force`
- First-run error messages now say how to fix the problem. `AuthenticationError::TokenRequestFailed` (`invalid_client`, `invalid_grant`, a missing Client Credentials "Run As" user) and `HttpError::StatusError` (`API_DISABLED_FOR_ORG`, `MALFORMED_QUERY`, `NOT_FOUND`/404) append a fix hint and a link to the new [troubleshooting guide](docs/guide/07-troubleshooting.md) when displayed. The stored message strings are unchanged, and an unrecognised error gets no hint.
- `UsernamePassword::refresh` and `AuthorizationCode::refresh` no longer hide why a `refresh_token` grant failed. Each falls back to a fresh grant: a password login, or the single-use code exchange. When that fallback also fails with an authentication error, the result is `AuthenticationError::TokenRefreshFailed`, and its message names both failures. Before, only the fallback error came back, such as `invalid_grant: authentication failure`. A transport error of the fallback is still returned as it is, and the refresh error is logged at `warn`.
- `AuthorizationCode::revoke_stored_refresh_token` no longer wipes a newer refresh token stored while the revoke call was in flight. It clears the slot only if it still holds the token it revoked (#1513).

#### `force-sync`
- CDC capture now handles change events as Salesforce sends them. An update or delete event carries only the changed fields, so its external ID is usually null. Capture took the key from that field, so it sent almost every update and delete to `sync_dead_letter`. It now resolves the key from the record ID in `ChangeEventHeader.recordIds`, through a new `sync_salesforce_record` map (migration 3) and then `sync_link`. An update or delete drops its unchanged nulls, so a null never overwrites a known value. The journal no longer stores `ChangeEventHeader`, and the record ID joins the body as `Id`, so the applied change links the Salesforce ID. An applied change stores the merged record state in `sync_record_state`, and the planner reads it as the current state, so a field outside a sparse row is still known. A delete is planned before the payload check, so a sparse delete tombstones the link instead of becoming a no-op. Gap events, events that name several records, and sparse events for a record that force-sync never saw are quarantined with the new `ForceSyncError::UncapturableCdcEvent`. See [ADR-037](docs/adr/037-cdc-sparse-change-events.md).
- Reading a Postgres `infinity` (or any other out-of-range) `timestamptz` returns an error instead of panicking on Windows. The `timestamptz` bridge now encodes and decodes the binary wire format (microseconds since 2000-01-01) itself with checked arithmetic, instead of going through `std::time::SystemTime`, whose range differs by platform. The stored values are unchanged.

### Added

#### `force-sync`
- Several harvest shards: `DurableSync::new_sharded(engine, ShardedDbPool, ShardRouter)`. Each apply task starts on the shard that the router picks for its record (`[tenant, object, external_id]`), so every task of one record shares a shard and stays serialized, and each CDC stream on the shard picked for its workflow ID. An idempotent start therefore stays idempotent across shards. `start()` runs the worker and the scheduler across every shard. `durable::harvest_sharded_pool` builds one engine pool per shard DSN, and `durable` re-exports `ShardId`, `ShardRouter` and `ShardedDbPool`. `DurableSync::new` is unchanged: one database, shard 0.
- Durable Salesforce Change Data Capture: `DurableSync::with_cdc(source, streams)` follows each `CdcStream` in one long-running `force_sync_cdc_stream` workflow (`force-sync-cdc-{stream}`), kept running by the `force_sync_cdc_supervisor` schedule. A restart resumes from the checkpoint with no lost or duplicate event. New config: `cdc_window`, `cdc_supervise_interval`, `cdc_windows_per_run`, `cdc_error_backoff`.
- `capture_cdc_window` and `SyncEngine::run_cdc_window`: one bounded CDC capture window from the checkpoint. An event that can never be captured, such as one without the external ID field, goes to `sync_dead_letter` and the checkpoint moves past it.
- CDC capture stores the latest replay ID of each keepalive as the checkpoint (`capture_cdc_window` and `capture_stream`). The first window of a `CdcStart::Latest` stream with no checkpoint stays open up to `FIRST_POSITION_WAIT` until it has a position, so a quiet stream never skips the events between windows.
- Live CDC contract test, `force-sync/tests/live_cdc.rs`: a real create, sparse update and delete through `run_cdc_window` and the durable `with_cdc` runtime. Opt in with `SF_SYNC_CDC=1` and `FORCE_SYNC_TEST_DATABASE_URL`; it runs in the nightly live-contract workflow (ADR-033).
- `CdcSource` trait, implemented for `force_pubsub::PubSubHandler`, with `CdcStream`, `CdcStart`, `CdcWindow`, `CdcWindowReport`, `CdcWindowEnd`, and `CdcEventStream`.
- New opt-in `durable` feature: runs capture, apply and reconcile as [autumn-harvest](https://crates.io/crates/autumn-harvest) 0.7 workflows. Needs Rust 1.88 or later.
  - `durable::DurableSync` with `start()` (a standalone harvest worker and scheduler on the `force-sync` queue) and `register(HarvestBuilder)` (add durable sync to an existing harvest app).
  - `DurableSyncConfig`: pump and reconcile intervals, capture and dispatch batch sizes, dispatch lease, Salesforce retry policy, lease owner.
  - One `force_sync_apply` workflow per `sync_task` row (`force-sync-apply-{task_id}`). Its Salesforce call is a recorded activity, so a restart after the call does not repeat it.
  - At most one apply in flight per record (harvest concurrency key = sync key, limit 1).
  - Transient Salesforce errors retry with the configured backoff. Exhausted retries fail the task with `Salesforce call retries exhausted: ...`.
  - `durable::migrate_harvest` and `durable::harvest_pool` helpers.
- `PgStore::apply_task_keys` returns the sync key of each apply task.
- `PgStore::lease_ready_or_expired_tasks` leases ready tasks and reclaims expired leases of the same owner. The durable dispatch uses it, so a crash mid-dispatch cannot strand a task.
- `ForceSyncError::Durable` variant.
- `examples/durable_sync.rs`.

### Changed

#### workspace
- The nightly CI job tests the workspace without `force-sync`, because autumn-harvest (`durable`, and a `force-sync` dev-dependency) does not compile on current nightly (E0275 trait overflow, in every release through 0.11). Stable still runs everything, including `durable`. The CI matrices no longer cancel sibling jobs when one fails.

#### `force-sync`
- `SyncEngine::run_apply_once` now runs the same prepare / execute / finalize phases as the durable runtime. Task states and error messages are unchanged.
- The bulk lane picks REST up front when the linked Salesforce ID is invalid. It used to call Bulk and then REST.

### Documentation
- ADR-036 (durable sync on autumn-harvest), ADR-037 (sparse CDC change events) and ADR-038 (jiff for date and time).
- New [troubleshooting guide](docs/guide/07-troubleshooting.md) for first-run errors, and a 0.5 → 0.6 section in the [upgrade guide](docs/guide/06-upgrading.md).

## [0.5.0] - 2026-10-28

Winter '27 (API v68.0) adoption. See [ADR-035](docs/adr/035-winter-27-v68-adoption.md) and the
[upgrade guide](docs/guide/06-upgrading.md) for a fix for each breaking change.

### Breaking

#### `force`
- Default API version is now v68.0 (Winter '27). `MAX_TESTED` is v68.0.
- `JobOperation` has new variants `Refresh` and `ConsentImport`. A `match` without a `_` arm must add them.
- `AuthenticationError` has a new variant `UnsupportedTokenType`.
- `CreateJobRequest` no longer sends an empty `object`. `JobInfo.object` decodes a missing or `null` value as `""`.
- `GraphqlRequest` sends `operationName` (was `operation_name`, which the server ignored). Tests that assert the request body must change the key.
- A DPoP-bound token (`token_type: DPoP`) now fails with `AuthenticationError::UnsupportedTokenType` before any request, on every path (REST, SOAP, Data Cloud exchange, Pub/Sub).
- The SOAP handler returns `InvalidInput` when `api_version` is `latest`.
- `SmartIngest` returns `InvalidInput` for `JobOperation::Refresh`. It splits input into many jobs, and each refresh job replaces the data set.
- Agent API methods return `InvalidInput` for an agent or session ID with characters other than `[A-Za-z0-9_-]`.

### Added

#### `force`
- `ApiVersion::V68`, `release_name()`, `LATEST_ALIAS`, and `is_latest_alias()`. `ClientConfig.api_version` accepts `"latest"` for REST resources.
- REST: `versions()` and `highest_version()` for the Versions resource (`GET /services/data/`), with `ApiVersionInfo`.
- Bulk API 2.0: `CreateJobRequest::new`, `consent_import`, and `validate`.
- Tooling: `apex_compile_results()`, `symbols()` (Beta), `discover_tests()`, and `discover_tests_next()`, with a client-side `testLevel`/`showAllMethods` version check.
- GraphQL: `lookup_values()` for `uiapi.lookupValues`.
- SOQL: `SoqlQueryBuilder::try_where_formula()` for `FORMULA()` (Beta), with `FormulaOperator`, `ComparisonOperator`, and `FormulaLiteral` (also re-exported from `force::api::rest`).
- New `api_catalog` feature (in `full`): MCP server registry handler (`client.api_catalog()`).
- Agent API: `send_message_stream()` and `send_text_stream()` (Server-Sent Events, 1 MiB per event), `with_stream_timeout()`, `stream_timeout()`, and `DEFAULT_STREAM_TIMEOUT`.
- `AccessToken::is_dpop_bound()`.

### Changed

#### `force`
- A per-request timeout (for example the stream timeout) now also sets the executor's time limit for that request.
- `AgentMessage.result` and `cited_references` accept `null` or one object, not only an array.
- Composite treats a `latest/...` sub-request URL as already versioned.

### Fixed

#### `force`
- `ApiVersion` constant docs had release names one year late (for example v67.0 is Summer '26, not Summer '25).

### Security

#### workspace
- Patched `zstd-safe` 7.3.0 for [RUSTSEC-2026-0403](https://rustsec.org/advisories/RUSTSEC-2026-0403) (vendored backport of the 8.2.0 fix; see `vendor/zstd-safe-7.3.0/FORCE-RS-PATCH.md`).
- Patched `zstd` 0.13.3 for [RUSTSEC-2026-0391](https://rustsec.org/advisories/RUSTSEC-2026-0391) (vendored backport of the 0.14.3 fix; see `vendor/zstd-0.13.3/FORCE-RS-PATCH.md`).

### Documentation
- ADR-035, the Winter '27 adoption plan, the API Catalog surface page, and Winter '27 OAuth notes (refresh-token idle limit, rotation, External Client Apps, DPoP, instanced URLs, username-password retirement on 2027-02-20).

## [0.4.0] - 2026-07-15

This release adds five new Salesforce API surfaces and two new workspace crates, raises the workspace MSRV to Rust 1.92, and includes API-shape corrections driven by live-org contract testing (see Changed). See [docs/guide/06-upgrading.md](docs/guide/06-upgrading.md) for a before/after fix for each breaking change below.

### Added

#### `force`
- OAuth 2.0 Authorization Code + PKCE authentication flow (feature `auth_code`): PKCE helpers, authorize-URL builder, code-to-token exchange for public and confidential clients, refresh-token rotation, and token revocation.
- Agentforce Models API (feature `models`): text, chat, and embedding generation through the Einstein LLM gateway on `api.salesforce.com`.
- Agentforce Agent API (feature `agent_api`): headless agent sessions (start/send/end) on `api.salesforce.com`.
- Account Engagement (Pardot) API v5 (feature `account_engagement`): business-unit-scoped prospects, lists, campaigns, custom fields, forms, and emails on the `pi.pardot.com` host, with a generic escape hatch for un-modeled objects.
- Reports & Dashboards REST API (feature `analytics`): report runs (sync and async), instances, describe, and dashboard results/refresh/status.
- SOAP Partner API (feature `soap`): untyped generic CRUD, query, search, and describe over `/services/Soap/u/` with the OAuth token carried in `SessionHeader`, plus a serde-typed convenience layer.
- Tiered, env-gated live-contract test harness (ADR-033), verified against a real org.

#### `force-lake`
- New crate: one-way Salesforce to S3 Tables / Apache Iceberg analytics snapshot sink, with Describe-to-Iceberg/Arrow schema mapping, Arrow RecordBatch assembly, in-memory Parquet encoding, and a `LakeCatalog` trait with `MockCatalog` and `S3TablesCatalog` (iceberg-rust 0.9).

#### `force-marketingcloud`
- New crate: standalone Marketing Cloud Engagement REST API client, with installed-package server-to-server auth, a per-business-unit token cache, transactional messaging, Content Builder assets, contacts, data extensions, and journeys.

### Changed

#### workspace
- Raised the minimum supported Rust version (MSRV) to 1.92 (edition 2024).

#### `force`
- API-shape corrections (semver-breaking). These change public types, so downstream code may need to be recompiled or lightly updated, but the previous shapes could not successfully round-trip against a live org:
  - `OrgLimits` numeric fields are now `Option`-wrapped, because real org responses omit some limits and previously failed to deserialize.
  - `RecordDefaultsRepresentation.object_info` (a single value) was replaced by `object_infos` (a map), matching the actual UI API payload.
  - GraphQL `query_raw` now returns an error when the response carries GraphQL errors, instead of returning null-filled data.
- Files API now routes through the shared HTTP executor, so it participates in the 401 token-refresh and retry middleware; previously it bypassed the middleware stack.

### Fixed

#### `force`
- Composite Graph now supports sObject graph nodes with the full `/services/data` sub-request path and GraphQL Id leaf queries, and normalizes graph URLs; live-contract deserialization was made resilient to real-org response variation.

### Performance

#### `force`
- SOAP: borrow-based XML escaping and short-circuit fault parsing (fault-parse latency down ~99.4%), and dropped the intermediate typed `Value` round-trip in typed deserialization (down ~61.5%). See `docs/perf/2026-07-perf-sweep.md`.
- HTTP: borrow the request method and path when emitting telemetry.

#### `force-lake`
- Pre-sized Arrow builders and borrowed decimal text during RecordBatch assembly.

#### `force-pubsub`
- Skip the token and metadata fetch on a schema-cache hit.

### Documentation

- Added a 22-page operator's guide under `docs/guide/`.
- Added the July 2026 performance sweep report (`docs/perf/2026-07-perf-sweep.md`).
- Added ADRs for the new surfaces and crates: ADR-027 (Authorization Code + PKCE), ADR-028 (Agentforce), ADR-029 (Account Engagement), ADR-030 (force-lake), ADR-031 (Reports & Dashboards), ADR-032 (SOAP), ADR-033 (live-contract harness), ADR-034 (force-marketingcloud).

## [0.3.0] - 2026-07-11

### Added

#### `force`
- Added `ApiVersion` constants for Salesforce API versions v61.0 through v67.0.
- Added a `DataValidator` (feature `data_utility`) for schema-aware validation of record payloads.
- Added a `RelationalSeeder` (features `data_utility` + `composite_graph`) for generating relationally consistent seed data across related objects.

### Changed

#### `force`
- Bumped the default Salesforce API version from v60.0 to v67.0.
- Unified error handling into a single central error enum for a more consistent, exhaustive error surface.
- Consolidated upsert handling into the shared `RestOperation` trait so REST and Tooling operations share one implementation.
- Reduced allocations and improved throughput across REST query batching, Composite batch execution, search field handling, schema diffing, DBML/OpenAPI/LLM-context generation, and data masking.

#### `force-sync`
- Tightened public module boundaries so internal sync details stay behind stable facade APIs.

### Security

#### `force`
- Restored SSRF- and token-leak-safe resolution of `nextRecordsUrl`, preventing query pagination from being redirected to an attacker-controlled host or leaking the access token.
- Prevented URL-encoded path traversal in `validate_url_path`.
- Fixed an integer-overflow denial-of-service in API error parsing and added checked arithmetic to schema complexity scoring.
- Fixed an `AccessToken` expiration overflow, a TOCTOU race in `TokenManager`, and a hard-refresh path that could overwrite a newer token.
- Guarded Bulk API batch handling against limit and overflow panics.

### Documentation

- Added a Vantage spec for the Data Cloud API and refreshed ADRs and release-facing documentation.

## [0.2.0] - 2026-04-23

### Added

#### `force`
- Expanded schema and data tooling with generators for Avro, BigQuery, DBML, GraphQL, Postman, Prisma, Protobuf, Pydantic, and Zod, plus data archiving, masking, seeding, and mock-data workflows.
- Added Salesforce Files support, query-plan analysis, and stronger live contract coverage across REST, Bulk API 2.0, Composite, Data Cloud, and multiple OAuth flows.
- Added `SmartIngest` orchestration that can split large ingest streams across multiple Bulk API 2.0 jobs while returning aggregate job results.

#### `force-pubsub`
- Added live Salesforce Pub/Sub contract coverage for topic and schema lookup against a real org endpoint.
- Hardened gRPC connection setup for HTTPS Pub/Sub endpoints by enabling TLS automatically when required.

#### `force-sync`
- Expanded the Postgres-backed sync runtime, planner, apply, and recovery coverage with stronger integration tests and runtime behavior validation.

### Changed

- Normalized live-auth configuration so JWT, client-credentials, and username-password test inputs accept bare hosts, base URLs, or full Salesforce token endpoints and fail with clearer configuration errors.
- Fixed Composite and REST path handling so live contract tests exercise normalized absolute URLs instead of tripping over relative-path builder errors.
- Tightened public module boundaries across workspace crates so implementation details stay behind cleaner facade-style APIs.

### Security

- Hardened request and response handling against path traversal, SSRF, unbounded deserialization, memory exhaustion, integer overflow/underflow, and related Bulk API and HTTP edge cases.

### Documentation

- Added and refreshed Vantage specs, ADRs, and release-facing docs for the expanded API surface and release workflow.

## [0.1.0] - 2026-03-30

### Added

#### Workspace
- Initial crates.io release of the `force-rs` workspace with `force`, `force-pubsub`, and `force-sync`.

#### `force`
- Feature-gated Salesforce client surfaces for REST, Bulk API 2.0, Composite, Tooling, UI API, GraphQL, Data Cloud, Apex REST, Consent and Portability, and CPQ.
- Authentication flows for client credentials, JWT bearer, and username/password, plus automatic token refresh through the shared session stack.
- Strongly typed core primitives including `SalesforceId`, `ApiVersion`, `QueryLocator`, `DynamicSObject`, and compile-time bulk job state handling.
- Release-ready utility modules under stable public paths: `force::schema`, `force::data`, `force::api::rest::analyze_query_plan`, and `force::api::composite::{QueryBatch, SoqlMassOp}`.

#### `force-pubsub`
- gRPC Pub/Sub client for Salesforce CDC, Platform Events, and custom channels.
- Replay-aware subscribe flows, schema-aware publish support, and concurrent Avro schema caching.

#### `force-sync`
- Postgres-first bidirectional sync engine built on top of `force` and `force-pubsub`.
- Explicit capture, planning, apply, reconcile, and recovery entry points with embedded migrations and outbox-backed sync tables.

### Changed

- Removed the pre-release `nova` feature and retired the old `force::experimental` namespace before the `0.1.0` cut.
- Promoted stable utilities into feature-gated public modules so the published API surface matches the release documentation.

### Documentation

- Refreshed workspace docs and examples for the final published crate layout.
- Moved Vantage specs out of the repository root into `docs/vantage/` to keep release-facing docs focused on shipped crates.

[Unreleased]: https://github.com/madmax983/force-rs/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/madmax983/force-rs/releases/tag/v0.6.0
[0.5.0]: https://github.com/madmax983/force-rs/releases/tag/v0.5.0
[0.4.0]: https://github.com/madmax983/force-rs/releases/tag/v0.4.0
[0.3.0]: https://github.com/madmax983/force-rs/releases/tag/v0.3.0
[0.2.0]: https://github.com/madmax983/force-rs/releases/tag/v0.2.0
[0.1.0]: https://github.com/madmax983/force-rs/releases/tag/v0.1.0
