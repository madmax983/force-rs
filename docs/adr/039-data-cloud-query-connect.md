# ADR-039: Data Cloud Query Connect (`ssot/query-sql`)

## Status

Accepted (2026-12-06)

## Context

`DataCloudHandler::query_sql` calls `POST ssot/query`, the legacy Query API v2
endpoint. Salesforce replaced it with the Query Connect API
([blog](https://developer.salesforce.com/blogs/2025/08/boost-data-cloud-integrations-with-the-new-query-connect-api),
[use case](https://developer.salesforce.com/docs/data/connectapi/guide/query-use-case.html)):

| Call | Endpoint |
|------|----------|
| Submit | `POST ssot/query-sql` → first rows, `status`, `metadata` |
| Status | `GET ssot/query-sql/{queryId}?waitTimeMs=` (long poll, max 10 s) |
| Rows | `GET ssot/query-sql/{queryId}/rows?offset=&rowLimit=&omitSchema=` |
| Cancel | `DELETE ssot/query-sql/{queryId}` |

All calls take `dataspace` and `workloadName`. Rows are arrays ordered like
`metadata`, not objects. Results stay readable for 24 hours. A query is
complete when `completionStatus` is `Finished`, or `ResultsProduced` with
`progress` 1.0. Salesforce documents both `Finished` and `FINISHED` spellings.
Leftover ADR-035 follow-up.

## Decision

1. **Four step methods plus one driver.** `submit_sql_query`,
   `sql_query_status`, `sql_query_rows` and `cancel_sql_query` map one-to-one
   to the endpoints. `execute_sql` / `execute_sql_with` submit, wait, then page.
2. **Wait first, then page.** The driver long-polls until complete, then pages
   from the offset the first response ended at, with `omitSchema=true`. This
   keeps the row count fixed while paging.
3. **Pure paging plan.** `next_page(offset, returned, total, max_rows, row_limit)`
   decides each step and its page size, and is proptested: every row is read
   exactly once, the loop terminates, and an empty page before `total` is an
   error, not a silent truncation or an endless loop. A page asks for at most
   `row_limit` rows and never more than are left. Without a reported row count
   it asks for at most `max_rows - offset + 1`, so no more than `max_rows + 1`
   rows are ever held and the extra row detects overflow.
4. **Bounded by `SqlQueryPolicy`.** `wait_time` (≤ 10 s), `poll_interval` (a
   floor between status calls if the server answers early), `timeout` (then a
   best-effort cancel and `HttpError::Timeout`), `row_limit`, and `max_rows`
   (default 1,000,000) so a stray `SELECT *` cannot exhaust memory.
5. **Lenient parsing.** `CompletionStatus` ignores case and underscores and
   keeps unknown values in `Other`. Column metadata parses as an array or as
   `{"columns": [...]}` (Query API v3 shape).
6. **Query IDs are validated** (`[A-Za-z0-9._-]`, not `.`/`..`, ≤ 256 bytes)
   before they go into a URL path.
7. **`query_sql` is deprecated, not removed.** It still works against
   `ssot/query`. `SqlQueryResult::records()` gives the same map shape.

## Consequences

- Positive: large results page instead of failing; bind parameters avoid SQL
  string building; long-running queries can be cancelled.
- Negative: `execute_sql` holds the whole result in memory (bounded by
  `max_rows`). Callers with bigger results use the step methods.
- The Salesforce reference spec for these endpoints is JavaScript-rendered and
  partly undocumented (no stated `rowLimit` maximum). Default `row_limit` is the
  documented example, 2000.
