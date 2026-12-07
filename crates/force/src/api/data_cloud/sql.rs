//! Data Cloud Query Connect API calls (`ssot/query-sql`).

use super::query_connect::{
    PageError, PageStep, QuerySqlOptions, QuerySqlRequest, QuerySqlResponse, SqlQueryPolicy,
    SqlQueryResult, SqlQueryRows, SqlQueryStatus, next_page, validate_query_id,
};
use crate::error::{ForceError, HttpError, Result};
use std::time::{Duration, Instant};

/// Path of the Query Connect resource under `ssot/`.
const QUERY_SQL: &str = "query-sql";

impl<A: crate::auth::Authenticator> super::DataCloudHandler<A> {
    /// Submits a SQL query (`POST ssot/query-sql`).
    ///
    /// Returns the first rows and the query status. Read the rest with
    /// [`sql_query_status`](Self::sql_query_status) and
    /// [`sql_query_rows`](Self::sql_query_rows), or use
    /// [`execute_sql`](Self::execute_sql) to do all of it.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or the response cannot be parsed.
    pub async fn submit_sql_query(
        &self,
        request: &QuerySqlRequest,
        options: &QuerySqlOptions,
    ) -> Result<QuerySqlResponse> {
        let url = self.resolve_dc_url(QUERY_SQL).await?;
        let req = self
            .inner
            .post(&url)
            .query(&options.query_pairs())
            .json(request)
            .build()
            .map_err(HttpError::from)?;
        self.inner
            .send_request_and_decode(req, "Data Cloud SQL query submit failed")
            .await
    }

    /// Reads a query's status (`GET ssot/query-sql/{queryId}`).
    ///
    /// With `wait_time`, Salesforce holds the request until the status changes
    /// or the wait ends (long polling, capped at 10 seconds).
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid query ID, a failed request, or an
    /// unparseable response.
    pub async fn sql_query_status(
        &self,
        query_id: &str,
        wait_time: Option<Duration>,
        options: &QuerySqlOptions,
    ) -> Result<SqlQueryStatus> {
        validate_query_id(query_id)?;
        let url = self
            .resolve_dc_url(&format!("{QUERY_SQL}/{query_id}"))
            .await?;
        let mut params = options.query_pairs();
        if let Some(wait) = wait_time {
            let ms = wait.min(SqlQueryPolicy::MAX_WAIT_TIME).as_millis();
            params.push(("waitTimeMs", ms.to_string()));
        }
        let req = self
            .inner
            .get(&url)
            .query(&params)
            .build()
            .map_err(HttpError::from)?;
        self.inner
            .send_request_and_decode(req, "Data Cloud SQL query status failed")
            .await
    }

    /// Reads a page of rows (`GET ssot/query-sql/{queryId}/rows`).
    ///
    /// `offset` is the first row to return. `omit_schema` drops the column
    /// metadata, which callers already have from the submit response.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid query ID, a failed request, or an
    /// unparseable response.
    pub async fn sql_query_rows(
        &self,
        query_id: &str,
        offset: u64,
        row_limit: u32,
        omit_schema: bool,
        options: &QuerySqlOptions,
    ) -> Result<SqlQueryRows> {
        validate_query_id(query_id)?;
        let url = self
            .resolve_dc_url(&format!("{QUERY_SQL}/{query_id}/rows"))
            .await?;
        let mut params = options.query_pairs();
        params.push(("offset", offset.to_string()));
        params.push(("rowLimit", row_limit.to_string()));
        if omit_schema {
            params.push(("omitSchema", "true".to_string()));
        }
        let req = self
            .inner
            .get(&url)
            .query(&params)
            .build()
            .map_err(HttpError::from)?;
        self.inner
            .send_request_and_decode(req, "Data Cloud SQL query rows failed")
            .await
    }

    /// Cancels a running query (`DELETE ssot/query-sql/{queryId}`).
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid query ID or a failed request.
    pub async fn cancel_sql_query(&self, query_id: &str, options: &QuerySqlOptions) -> Result<()> {
        validate_query_id(query_id)?;
        let url = self
            .resolve_dc_url(&format!("{QUERY_SQL}/{query_id}"))
            .await?;
        let req = self
            .inner
            .delete(&url)
            .query(&options.query_pairs())
            .build()
            .map_err(HttpError::from)?;
        self.inner
            .execute_and_check_success(req, "Data Cloud SQL query cancel failed")
            .await?;
        Ok(())
    }

    /// Runs a SQL query to completion and reads every row, with default
    /// options and [`SqlQueryPolicy::default`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> Result<(), Box<dyn std::error::Error>> {
    /// let dc = client.data_cloud()?;
    /// let result = dc.execute_sql("SELECT Id__c FROM UnifiedIndividual__dlm LIMIT 10").await?;
    /// for record in result.records() {
    ///     println!("{record:?}");
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// See [`execute_sql_with`](Self::execute_sql_with).
    pub async fn execute_sql(&self, sql: &str) -> Result<SqlQueryResult> {
        self.execute_sql_with(
            &QuerySqlRequest::new(sql),
            &QuerySqlOptions::default(),
            SqlQueryPolicy::default(),
        )
        .await
    }

    /// Runs a SQL query to completion and reads every row.
    ///
    /// Submits the query, long-polls its status until it is complete, then
    /// reads the remaining rows page by page from the offset the first
    /// response ended at.
    ///
    /// # Errors
    ///
    /// - [`HttpError::Timeout`] when the query is not complete within
    ///   `policy.timeout`. The query is cancelled first (best effort).
    /// - [`ForceError::InvalidInput`] when the result has more than
    ///   `policy.max_rows` rows, or a page comes back empty before the
    ///   reported row count is reached.
    /// - Any error of the underlying calls.
    pub async fn execute_sql_with(
        &self,
        request: &QuerySqlRequest,
        options: &QuerySqlOptions,
        policy: SqlQueryPolicy,
    ) -> Result<SqlQueryResult> {
        let first = self.submit_sql_query(request, options).await?;
        let query_id = first.status.query_id.clone();
        let mut metadata = first.metadata;
        let mut data = first.data;
        let status = self
            .wait_for_sql_query(first.status, options, policy)
            .await?;

        let row_limit = policy.row_limit.max(1);
        let mut offset = data.len() as u64;
        // `None` until a page with rows has been seen: a submission that
        // returned no rows must not stop paging before the first read.
        let mut returned = (offset > 0).then_some(offset);
        loop {
            match next_page(
                offset,
                returned,
                status.row_count,
                policy.max_rows,
                row_limit,
            ) {
                Ok(PageStep::Done) => break,
                Ok(PageStep::Fetch { offset: at, limit }) => {
                    let omit_schema = !metadata.is_empty();
                    let page = self
                        .sql_query_rows(&query_id, at, limit, omit_schema, options)
                        .await?;
                    if metadata.is_empty() {
                        metadata = page.metadata;
                    }
                    let n = page.data.len() as u64;
                    returned = Some(n);
                    offset = offset.saturating_add(n);
                    data.extend(page.data);
                }
                Err(e) => return Err(page_error(&query_id, e)),
            }
        }

        Ok(SqlQueryResult {
            status,
            metadata,
            data,
        })
    }

    /// Long-polls until `status` is complete or `policy.timeout` passes.
    async fn wait_for_sql_query(
        &self,
        mut status: SqlQueryStatus,
        options: &QuerySqlOptions,
        policy: SqlQueryPolicy,
    ) -> Result<SqlQueryStatus> {
        let started = Instant::now();
        while !status.is_complete() {
            let remaining = policy.timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(self.give_up(&status.query_id, options, policy).await);
            }
            let wait = policy.wait_time.min(remaining);
            let call_started = Instant::now();
            // `waitTimeMs` bounds the server's long poll, not the request:
            // bound the call itself by the deadline too.
            let call = self.sql_query_status(&status.query_id, Some(wait), options);
            status = match tokio::time::timeout(remaining, call).await {
                Ok(result) => result?,
                Err(_) => return Err(self.give_up(&status.query_id, options, policy).await),
            };
            let took = call_started.elapsed();
            if !status.is_complete() && took < policy.poll_interval {
                // Never sleep past the deadline.
                let remaining = policy.timeout.saturating_sub(started.elapsed());
                tokio::time::sleep(policy.poll_interval.saturating_sub(took).min(remaining)).await;
            }
        }
        Ok(status)
    }

    /// Cancels the query (best effort, to free server resources) and returns
    /// the timeout error.
    async fn give_up(
        &self,
        query_id: &str,
        options: &QuerySqlOptions,
        policy: SqlQueryPolicy,
    ) -> ForceError {
        let _ = self.cancel_sql_query(query_id, options).await;
        HttpError::Timeout {
            timeout_seconds: policy.timeout.as_secs(),
        }
        .into()
    }
}

/// Converts a paging-plan error into a `ForceError`.
fn page_error(query_id: &str, e: PageError) -> ForceError {
    match e {
        PageError::Stalled { offset, total } => ForceError::InvalidInput(format!(
            "Data Cloud query {query_id} returned an empty page at row {offset} of {total}"
        )),
        PageError::TooManyRows { total, max_rows } => ForceError::InvalidInput(format!(
            "Data Cloud query {query_id} has at least {total} rows, more than the policy limit of {max_rows}; raise SqlQueryPolicy::max_rows or page with sql_query_rows"
        )),
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use crate::api::data_cloud::{QuerySqlOptions, QuerySqlRequest, SqlParameter, SqlQueryPolicy};
    use crate::auth::DataCloudConfig;
    use crate::client::builder;
    use crate::error::{ForceError, HttpError};
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;
    use serde_json::json;
    use std::time::Duration;
    use wiremock::matchers::{body_json, method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const BASE: &str = "/services/data/v68.0/ssot/query-sql";

    async fn dc_client(server: &MockServer) -> crate::client::ForceClient<MockAuthenticator> {
        Mock::given(method("POST"))
            .and(path("/services/a360/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "dc_token",
                "instance_url": server.uri(),
                "token_type": "Bearer",
                "expires_in": 7200
            })))
            .mount(server)
            .await;
        let auth = MockAuthenticator::new("platform_token", &server.uri());
        builder()
            .authenticate(auth)
            .with_data_cloud(DataCloudConfig {
                token_exchange_url: Some(format!("{}/services/a360/token", server.uri())),
                ..Default::default()
            })
            .build()
            .await
            .must()
    }

    fn status(state: &str, rows: u64, progress: f64) -> serde_json::Value {
        json!({
            "queryId": "q1",
            "completionStatus": state,
            "rowCount": rows,
            "progress": progress,
            "chunkCount": 1,
            "expirationTime": "2026-12-07T00:00:00Z"
        })
    }

    fn fast_policy() -> SqlQueryPolicy {
        SqlQueryPolicy {
            wait_time: Duration::from_millis(10),
            poll_interval: Duration::from_millis(1),
            timeout: Duration::from_secs(5),
            row_limit: 2,
            max_rows: 1000,
        }
    }

    #[tokio::test]
    async fn submit_sends_body_and_options() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .and(query_param("dataspace", "default"))
            .and(query_param("workloadName", "force-rs"))
            .and(body_json(json!({
                "sql": "SELECT a FROM T WHERE d >= :d",
                "sqlParameters": [{"name": "d", "type": "date", "value": "2025-01-01"}]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "returnedRows": 1,
                "status": status("Finished", 1, 1.0),
                "metadata": [{"name": "a", "type": "bigint", "nullable": false}],
                "data": [[7]]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let req = QuerySqlRequest::new("SELECT a FROM T WHERE d >= :d")
            .with_parameter(SqlParameter::new("d", "date", "2025-01-01"));
        let opts = QuerySqlOptions {
            dataspace: Some("default".into()),
            workload_name: Some("force-rs".into()),
        };
        let r = dc.submit_sql_query(&req, &opts).await.must();
        assert_eq!(r.status.query_id, "q1");
        assert!(r.status.is_complete());
        assert_eq!(r.data, vec![vec![json!(7)]]);
    }

    #[tokio::test]
    async fn execute_sql_polls_then_pages_all_rows() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "returnedRows": 2,
                "status": status("Running", 5, 0.2),
                "metadata": [{"name": "n", "type": "bigint"}],
                "data": [[0], [1]]
            })))
            .expect(1)
            .mount(&server)
            .await;
        // First status poll: still running; second: done.
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(status(
                "ResultsProduced",
                5,
                0.5,
            )))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1")))
            .and(query_param("waitTimeMs", "10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(status("Finished", 5, 1.0)))
            .expect(1)
            .mount(&server)
            .await;
        // The last page asks only for the one row left of the five.
        for (offset, limit, rows) in [("2", "2", json!([[2], [3]])), ("4", "1", json!([[4]]))] {
            Mock::given(method("GET"))
                .and(path(format!("{BASE}/q1/rows")))
                .and(query_param("offset", offset))
                .and(query_param("rowLimit", limit))
                .and(query_param("omitSchema", "true"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": rows})))
                .expect(1)
                .mount(&server)
                .await;
        }

        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let result = dc
            .execute_sql_with(
                &QuerySqlRequest::new("SELECT n FROM T"),
                &QuerySqlOptions::default(),
                fast_policy(),
            )
            .await
            .must();
        let ns: Vec<i64> = result.data.iter().map(|r| r[0].as_i64().must()).collect();
        assert_eq!(ns, vec![0, 1, 2, 3, 4]);
        assert_eq!(result.records()[4].get("n"), Some(&json!(4)));
        assert!(result.status.is_complete());
    }

    /// Regression: a submission that returns no rows (still running) must
    /// still read the rows once the query completes, and fetch the schema.
    #[tokio::test]
    async fn execute_sql_reads_first_page_when_submission_has_no_rows() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "returnedRows": 0,
                "status": status("Running", 0, 0.0)
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(status("Finished", 3, 1.0)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1/rows")))
            .and(query_param("offset", "0"))
            .and(query_param_is_missing("omitSchema"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "metadata": [{"name": "n", "type": "bigint"}],
                "data": [[0], [1]]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1/rows")))
            .and(query_param("offset", "2"))
            .and(query_param("omitSchema", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [[2]]})))
            .expect(1)
            .mount(&server)
            .await;

        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let result = dc
            .execute_sql_with(
                &QuerySqlRequest::new("SELECT n FROM T"),
                &QuerySqlOptions::default(),
                fast_policy(),
            )
            .await
            .must();
        assert_eq!(result.data.len(), 3);
        assert_eq!(result.metadata[0].name, "n");
    }

    /// Regression: a completed status without `rowCount` and an empty
    /// submission still triggers one read instead of silently returning empty.
    #[tokio::test]
    async fn execute_sql_reads_once_when_row_count_unknown() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": {"queryId": "q1", "completionStatus": "Running"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"queryId": "q1", "completionStatus": "Finished"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1/rows")))
            .and(query_param("offset", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "metadata": [{"name": "n"}],
                "data": [[7]]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1/rows")))
            .and(query_param("offset", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
            .expect(1)
            .mount(&server)
            .await;

        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let result = dc.execute_sql("SELECT n FROM T").await.must();
        assert_eq!(result.data, vec![vec![json!(7)]]);
    }

    #[tokio::test]
    async fn execute_sql_finished_in_first_response_makes_no_more_calls() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "returnedRows": 1,
                "status": status("FINISHED", 1, 1.0),
                "metadata": {"columns": [{"name": "x"}]},
                "data": [[1]]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;

        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let result = dc.execute_sql("SELECT 1").await.must();
        assert_eq!(result.data.len(), 1);
        assert_eq!(result.metadata[0].name, "x");
    }

    #[tokio::test]
    async fn execute_sql_times_out_and_cancels() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": status("Running", 0, 0.0),
                "data": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(status("Running", 0, 0.0)))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(format!("{BASE}/q1")))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        // Regression: a poll interval longer than the timeout must not delay
        // the timeout.
        let policy = SqlQueryPolicy {
            timeout: Duration::from_millis(50),
            poll_interval: Duration::from_secs(60),
            ..fast_policy()
        };
        let started = std::time::Instant::now();
        let err = dc
            .execute_sql_with(
                &QuerySqlRequest::new("SELECT 1"),
                &QuerySqlOptions::default(),
                policy,
            )
            .await
            .err()
            .must();
        assert!(
            matches!(err, ForceError::Http(HttpError::Timeout { .. })),
            "got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    /// Regression: a slow status response cannot outlast the policy timeout.
    #[tokio::test]
    async fn execute_sql_bounds_a_slow_status_call_by_the_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": status("Running", 0, 0.0)
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(status("Finished", 0, 1.0))
                    .set_delay(Duration::from_secs(3)),
            )
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(format!("{BASE}/q1")))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let policy = SqlQueryPolicy {
            timeout: Duration::from_millis(100),
            ..fast_policy()
        };
        let started = std::time::Instant::now();
        let err = dc
            .execute_sql_with(
                &QuerySqlRequest::new("SELECT 1"),
                &QuerySqlOptions::default(),
                policy,
            )
            .await
            .err()
            .must();
        assert!(
            matches!(err, ForceError::Http(HttpError::Timeout { .. })),
            "got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn execute_sql_rejects_results_over_max_rows() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": status("Finished", 5000, 1.0),
                "data": [[1]]
            })))
            .mount(&server)
            .await;
        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let err = dc
            .execute_sql_with(
                &QuerySqlRequest::new("SELECT 1"),
                &QuerySqlOptions::default(),
                SqlQueryPolicy {
                    max_rows: 100,
                    ..fast_policy()
                },
            )
            .await
            .err()
            .must();
        assert!(err.to_string().contains("max_rows"), "{err}");
    }

    /// Regression (issue 1495): without a row count, a page must not ask for
    /// more than `max_rows - offset + 1` rows, so one page cannot blow past
    /// the memory bound.
    #[tokio::test]
    async fn execute_sql_caps_page_size_at_max_rows_when_count_unknown() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": {"queryId": "q1", "completionStatus": "Finished"},
                "metadata": [{"name": "n"}],
                "data": [[1], [2], [3]]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1/rows")))
            .and(query_param("offset", "3"))
            .and(query_param("rowLimit", "3"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [[4], [5], [6]]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let err = dc
            .execute_sql_with(
                &QuerySqlRequest::new("SELECT n FROM T"),
                &QuerySqlOptions::default(),
                SqlQueryPolicy {
                    row_limit: 1_000_000,
                    max_rows: 5,
                    ..fast_policy()
                },
            )
            .await
            .err()
            .must();
        assert!(err.to_string().contains("max_rows"), "{err}");
    }

    /// Exactly `max_rows` rows with no row count is not an error: a one-row
    /// probe finds the end.
    #[tokio::test]
    async fn execute_sql_accepts_exactly_max_rows_when_count_unknown() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": {"queryId": "q1", "completionStatus": "Finished"},
                "metadata": [{"name": "n"}],
                "data": [[1], [2]]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1/rows")))
            .and(query_param("offset", "2"))
            .and(query_param("rowLimit", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
            .expect(1)
            .mount(&server)
            .await;
        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let result = dc
            .execute_sql_with(
                &QuerySqlRequest::new("SELECT n FROM T"),
                &QuerySqlOptions::default(),
                SqlQueryPolicy {
                    row_limit: 1_000_000,
                    max_rows: 2,
                    ..fast_policy()
                },
            )
            .await
            .must();
        assert_eq!(result.data.len(), 2);
    }

    #[tokio::test]
    async fn execute_sql_errors_on_stalled_paging() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": status("Finished", 3, 1.0),
                "data": [[1]]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1/rows")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
            .expect(1)
            .mount(&server)
            .await;
        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let err = dc
            .execute_sql_with(
                &QuerySqlRequest::new("SELECT 1"),
                &QuerySqlOptions::default(),
                fast_policy(),
            )
            .await
            .err()
            .must();
        assert!(
            err.to_string().contains("empty page at row 1 of 3"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn status_caps_wait_time_and_omits_it_when_none() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1")))
            .and(query_param("waitTimeMs", "10000"))
            .respond_with(ResponseTemplate::new(200).set_body_json(status("Finished", 0, 1.0)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q2")))
            .and(query_param_is_missing("waitTimeMs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(status("Running", 0, 0.0)))
            .expect(1)
            .mount(&server)
            .await;
        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let opts = QuerySqlOptions::default();
        dc.sql_query_status("q1", Some(Duration::from_mins(1)), &opts)
            .await
            .must();
        dc.sql_query_status("q2", None, &opts).await.must();
    }

    #[tokio::test]
    async fn rows_without_omit_schema_and_cancel() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/q1/rows")))
            .and(query_param_is_missing("omitSchema"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "returnedRows": 1,
                "metadata": [{"name": "a"}],
                "data": [[1]]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(format!("{BASE}/q1")))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let opts = QuerySqlOptions::default();
        let rows = dc.sql_query_rows("q1", 0, 10, false, &opts).await.must();
        assert_eq!(rows.metadata.len(), 1);
        dc.cancel_sql_query("q1", &opts).await.must();
    }

    #[tokio::test]
    async fn invalid_query_id_is_rejected_before_any_request() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .and(wiremock::matchers::path_regex("^/services/data/.*"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let opts = QuerySqlOptions::default();
        for bad in ["../limits", "a/b"] {
            assert!(matches!(
                dc.sql_query_status(bad, None, &opts).await,
                Err(ForceError::InvalidInput(_))
            ));
            assert!(matches!(
                dc.sql_query_rows(bad, 0, 1, true, &opts).await,
                Err(ForceError::InvalidInput(_))
            ));
            assert!(matches!(
                dc.cancel_sql_query(bad, &opts).await,
                Err(ForceError::InvalidInput(_))
            ));
        }
    }

    #[tokio::test]
    async fn submit_error_is_surfaced() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(BASE))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "Invalid SQL query syntax",
                "errorCode": "INVALID_SQL"
            })))
            .mount(&server)
            .await;
        let client = dc_client(&server).await;
        let dc = client.data_cloud().must();
        let err = dc.execute_sql("SELEC 1").await.err().must();
        assert!(
            matches!(
                err,
                ForceError::Http(HttpError::StatusError {
                    status_code: 400,
                    ..
                })
            ),
            "got {err:?}"
        );
    }
}
