# Data Cloud API

SQL queries against Data Cloud via the Query Connect API (`ssot/query-sql`). Call
`.with_data_cloud(...)` on the builder: Data Cloud needs a **two-step token
exchange**, where `DataCloudAuthenticator` swaps the org token for a Data Cloud token.

- **Feature flag:** `data_cloud`
- **Accessor:** `client.data_cloud()` → `Result<DataCloudHandler>`
  (errors if `.with_data_cloud()` was not called)

```toml
force = { version = "...", features = ["data_cloud"] }
```

## Setup + query

```rust
use force::auth::DataCloudConfig;
use force::client::ForceClientBuilder;

let client = ForceClientBuilder::new()
    .authenticate(auth)
    .with_data_cloud(DataCloudConfig::default())
    .build()
    .await?;

let dc = client.data_cloud()?;
let result = dc.execute_sql(
    "SELECT Id__c, Name__c FROM UnifiedProfile__dlm LIMIT 10"
).await?;

for record in result.records() {
    println!("{record:?}");
}

// Bind parameters, data space and limits.
use force::api::data_cloud::{QuerySqlOptions, QuerySqlRequest, SqlParameter, SqlQueryPolicy};
use std::time::Duration;

let request = QuerySqlRequest::new(
    "SELECT Id__c FROM Engagement__dll WHERE Day__c >= :start",
)
.with_parameter(SqlParameter::new("start", "date", "2025-01-01"));
let options = QuerySqlOptions {
    dataspace: Some("default".into()),
    workload_name: Some("nightly-export".into()),
};
let policy = SqlQueryPolicy {
    timeout: Duration::from_secs(120),
    max_rows: 50_000,
    ..SqlQueryPolicy::default()
};
let result = dc.execute_sql_with(&request, &options, policy).await?;
```

`execute_sql` submits the query, long-polls its status until it is complete,
then reads the remaining rows page by page. `result.data` holds rows as value
arrays in `result.metadata` column order; `records()` turns them into
`DataCloudRecord` (`HashMap<String, Value>`) maps.

## Parameters, data space and limits

The second half of the example above passes bind parameters, a data space and limits.

`SqlQueryPolicy` bounds the wait (default 10 minutes, then the query is
cancelled and `HttpError::Timeout` returned) and the result size (default
1,000,000 rows). For larger results, page yourself.

## Step by step

| Call | Endpoint |
|------|----------|
| `submit_sql_query(&request, &options)` | `POST ssot/query-sql` (first rows + status) |
| `sql_query_status(id, Some(wait), &options)` | `GET ssot/query-sql/{id}` (long poll, max 10 s) |
| `sql_query_rows(id, offset, row_limit, omit_schema, &options)` | `GET ssot/query-sql/{id}/rows` |
| `cancel_sql_query(id, &options)` | `DELETE ssot/query-sql/{id}` |

Results stay readable for 24 hours (`status.expiration_time`).

`query_sql` still calls the legacy `ssot/query` endpoint and is deprecated.

## See also

- [ADR-022 — Data Cloud API design](../../adr/022-data-cloud-api-design.md)
- [ADR-039 — Data Cloud Query Connect](../../adr/039-data-cloud-query-connect.md)
- Token exchange details: [Choosing an auth flow](../02-choosing-an-auth-flow.md)
- Rustdoc: `cargo doc --no-deps --features data_cloud --open` → `force::api::data_cloud`
