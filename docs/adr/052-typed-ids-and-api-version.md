# ADR-052: Typed IDs in URLs, a typed API version, and typed force-sync row IDs

**Status:** Accepted
**Date:** 2026-12-22
**Deciders:** Mark

## Context

`SalesforceId` and `ApiVersion` existed, but much of the public API still took strings:

- About 39 methods (Bulk, analytics, Account Engagement, UI favorites, `files().download`,
  consent portability) put a `&str` ID into the URL unchecked. HTTP clients resolve `..`,
  so `bulk().delete_job("../../sobjects/Account/001...")` sent `DELETE` for the Account.
- `ClientConfig.api_version` was a `String`. `"68.0"` was accepted and every call went to
  `/services/data/68.0/`. Each surface parsed the string again, with its own `latest` check.
- In force-sync, task IDs and journal IDs were both `i64`. `ack_task(journal_id)` compiled
  and could mark another task done.

## Decision

**IDs in URLs are typed.** The type is checked when it is built, so no method can forget.

| Where | Type |
|---|---|
| Bulk jobs, reports, report instances, dashboards, favorites, files | `SalesforceId` (existing) |
| Account Engagement objects | `AccountEngagementId`, an integer |
| Portability requests | `PortabilityRequestId`: letters, digits, `-`, `_` |

- Response fields that feed those methods (`JobInfo::id`, `ReportInstance::id`, ...) have the
  same type. The common flow needs no parsing, and an ID from a server is checked as well.
- `PortabilityRequestId` is its own type because we have not confirmed that the ID is a
  Salesforce record ID.
- Methods that already validate a `&str` (agent sessions, UI records, Composite) keep it.

**The API version is `ApiVersionSetting`**: `Pinned(ApiVersion)` or `Latest`. An enum, not a
bare `ApiVersion`, because `latest` is a valid setting with no number. SOAP and Metadata call
`pinned()` and reject `Latest`. `RetrieveRequest::api_version` is `Option<ApiVersion>`, since
the Metadata API has no alias.

**force-sync has `TaskId` and `JournalId`.** Both are transparent in JSON and Postgres
(`bigint`), so the schema and recorded durable workflow histories do not change.

**`QueryLocator` is removed.** Nothing used it. `QueryResult::next_records_url` stays a
`String`, checked against the instance origin by `query_more`.

### Not done

Object and field names stay `&str`. They are validated at runtime where they enter a URL or
query, and a newtype would touch almost every call for little gain.

## Consequences

- Breaking for callers of these methods. The fix is `SalesforceId::new(s)?`,
  `ApiVersion::V68.into()` or `42.into()`. See
  [the upgrade guide](../guide/06-upgrading.md#06--next-release-typed-ids-and-api-version).
- A response with a malformed ID now fails to deserialize instead of building a bad URL later.
- Mock servers in downstream tests must return well-formed IDs (15 or 18 characters, with a
  valid checksum at 18).

## References

- `crates/force/tests/security_url_ids.rs`: regression tests for the URL bug
- [ADR-036](036-durable-sync-on-autumn-harvest.md): durable workflow inputs
