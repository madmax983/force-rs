# ADR-046: Bulk PK chunking relies on Bulk API 2.0, with a blocker check

**Status:** Accepted
**Date:** 2026-12-07
**Deciders:** Mark

## Context

The roadmap had "Bulk API PK chunking for very large extracts" from a vantage spec. The
spec asked for the `Sforce-Enable-PKChunking` header, multi-batch handling and one
merged result stream.

That header belongs to Bulk API 1.0 (`/services/async/`), which `force` does not
implement. `force` uses Bulk API 2.0 (`jobs/query`), and Bulk API 2.0 already chunks a
large query job by record ID on its own, for objects that support it, with no header.
It hands back one result set through the `Sforce-Locator` paging that
`BulkQueryStream` already follows.

The documented failure mode is different: some clauses turn automatic chunking off.
Salesforce says `ORDER BY` and `LIMIT` do, and its PK chunking rules also exclude
subqueries and filters on the `Id` field. The job then runs unchunked and can hit the
query time limit, and nothing tells the caller why.

## Decision

- Do not add a Bulk API 1.0 client. Large extracts use Bulk API 2.0's automatic
  chunking.
- Add `force::api::bulk::chunking_blockers(soql) -> Vec<ChunkingBlocker>` (`OrderBy`,
  `Limit`, `Subquery`, `IdFilter`). It is a token scan, not a parser: it skips string
  literals, counts `ORDER BY` and `LIMIT` outside parentheses only, flags any nested
  `SELECT`, and flags the `Id` field inside `WHERE`.
- `BulkHandler::create_query_job` (and so `query` and `bulk_query_with_policy`) logs a
  `tracing` warning naming the blockers, then sends the job unchanged. A warning, not
  an error, because a small query with `LIMIT` is fine.
- Remove the vantage spec. List the Bulk 1.0 header under "Not planned" in the roadmap.

## Consequences

- No new API surface to maintain on a legacy API, and no breaking change.
- Callers learn why a big extract is slow before it times out, in logs, and can check
  a query up front.
- `force` still cannot set a chunk size or `startRow`. If that is needed, it means a
  Bulk API 1.0 client, which is a new decision.

## Verification

`src/api/bulk/chunking.rs` unit tests: clean query, `ORDER BY` / `LIMIT` order and
dedupe, child subquery, semi-join, `Id` in `WHERE` but not in `SELECT` or `GROUP BY`,
string literals; doc test on `chunking_blockers`. The existing bulk query tests cover
the job path with the check in place.
