//! Data Cloud Query Connect API types (`ssot/query-sql`).
//!
//! The Query Connect API replaces the legacy `ssot/query` endpoint. A query is
//! submitted once, returns its first rows plus a status, and the rest of the
//! result is read in pages by row offset:
//!
//! | Call | Endpoint |
//! |------|----------|
//! | Submit | `POST ssot/query-sql` |
//! | Status (long poll) | `GET ssot/query-sql/{queryId}?waitTimeMs=` |
//! | Rows | `GET ssot/query-sql/{queryId}/rows?offset=&rowLimit=&omitSchema=` |
//! | Cancel | `DELETE ssot/query-sql/{queryId}` |
//!
//! Results stay available for 24 hours (`expirationTime`).

use super::types::{ColumnMetadata, DataCloudRecord};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::time::Duration;

/// A named, typed bind parameter for a Query Connect SQL statement.
///
/// Referenced in SQL as `:name`.
///
/// # Examples
///
/// ```
/// use force::api::data_cloud::SqlParameter;
///
/// let p = SqlParameter::new("startDate", "date", "2025-01-01");
/// assert_eq!(p.name, "startDate");
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SqlParameter {
    /// Parameter name, without the leading `:`.
    pub name: String,
    /// Data Cloud SQL type, for example `"date"`, `"varchar"` or `"bigint"`.
    #[serde(rename = "type")]
    pub param_type: String,
    /// Parameter value.
    pub value: serde_json::Value,
}

impl SqlParameter {
    /// Creates a bind parameter.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        param_type: impl Into<String>,
        value: impl Into<serde_json::Value>,
    ) -> Self {
        Self {
            name: name.into(),
            param_type: param_type.into(),
            value: value.into(),
        }
    }
}

/// Request body for `POST ssot/query-sql`.
///
/// # Examples
///
/// ```
/// use force::api::data_cloud::{QuerySqlRequest, SqlParameter};
///
/// let req = QuerySqlRequest::new("SELECT Id__c FROM Engagement__dll WHERE Day__c >= :d")
///     .with_parameter(SqlParameter::new("d", "date", "2025-01-01"));
/// assert_eq!(req.sql_parameters.len(), 1);
/// ```
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuerySqlRequest {
    /// The SQL statement.
    pub sql: String,
    /// Bind parameters referenced as `:name` in `sql`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sql_parameters: Vec<SqlParameter>,
}

impl QuerySqlRequest {
    /// Creates a request with no bind parameters.
    #[must_use]
    pub fn new(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            sql_parameters: Vec::new(),
        }
    }

    /// Adds a bind parameter.
    #[must_use]
    pub fn with_parameter(mut self, parameter: SqlParameter) -> Self {
        self.sql_parameters.push(parameter);
        self
    }
}

/// Query parameters sent with every Query Connect call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuerySqlOptions {
    /// Data space to query. Salesforce uses `default` when unset.
    pub dataspace: Option<String>,
    /// Free-form workload label that helps Salesforce Support trace calls.
    pub workload_name: Option<String>,
}

impl QuerySqlOptions {
    /// Query-string pairs for the set options.
    pub(crate) fn query_pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = Vec::with_capacity(2);
        if let Some(ds) = &self.dataspace {
            pairs.push(("dataspace", ds.clone()));
        }
        if let Some(w) = &self.workload_name {
            pairs.push(("workloadName", w.clone()));
        }
        pairs
    }
}

/// Execution state of a Query Connect query.
///
/// Salesforce has spelled these as `Running`/`ResultsProduced`/`Finished`
/// and as `RUNNING`/`RESULTS_PRODUCED`/`FINISHED`; both parse. Unknown
/// values are kept in [`Other`](Self::Other).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionStatus {
    /// Still executing.
    Running,
    /// Results exist but are not yet durably stored. Complete once `progress` is 1.0.
    ResultsProduced,
    /// Results are stored and readable until `expirationTime`.
    Finished,
    /// A value this crate does not know, kept verbatim.
    Other(String),
}

impl CompletionStatus {
    /// Parses a status string, ignoring case and underscores.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let norm: String = raw
            .chars()
            .filter(|c| *c != '_')
            .map(|c| c.to_ascii_lowercase())
            .collect();
        match norm.as_str() {
            "running" => Self::Running,
            "resultsproduced" => Self::ResultsProduced,
            "finished" => Self::Finished,
            _ => Self::Other(raw.to_string()),
        }
    }
}

impl<'de> Deserialize<'de> for CompletionStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::parse(&raw))
    }
}

/// Status of a Query Connect query (`GET ssot/query-sql/{queryId}`, and the
/// `status` object of the submit response).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlQueryStatus {
    /// Query identifier used by the status, rows and cancel calls.
    pub query_id: String,
    /// Execution state.
    pub completion_status: CompletionStatus,
    /// Number of result chunks.
    #[serde(default)]
    pub chunk_count: Option<u64>,
    /// Total rows in the result, once known.
    #[serde(default)]
    pub row_count: Option<u64>,
    /// Completion fraction, 0.0 to 1.0.
    #[serde(default)]
    pub progress: Option<f64>,
    /// When the stored results expire (ISO 8601).
    #[serde(default)]
    pub expiration_time: Option<String>,
    /// Any other fields Salesforce returns.
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

impl SqlQueryStatus {
    /// True when every row is available: `Finished`, or `ResultsProduced`
    /// with `progress` 1.0.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        match self.completion_status {
            CompletionStatus::Finished => true,
            CompletionStatus::ResultsProduced => self.progress.is_some_and(|p| p >= 1.0),
            CompletionStatus::Running | CompletionStatus::Other(_) => false,
        }
    }
}

/// Accepts column metadata as an array (Query Connect) or as
/// `{"columns": [...]}` (Query API v3).
fn deserialize_columns<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ColumnMetadata>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Shape {
        List(Vec<ColumnMetadata>),
        Object { columns: Vec<ColumnMetadata> },
        Null(()),
    }
    Ok(match Shape::deserialize(deserializer)? {
        Shape::List(c) | Shape::Object { columns: c } => c,
        Shape::Null(()) => Vec::new(),
    })
}

/// Response of `POST ssot/query-sql`: the first rows and the query status.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuerySqlResponse {
    /// Rows in this response.
    #[serde(default)]
    pub returned_rows: Option<u64>,
    /// Query status.
    pub status: SqlQueryStatus,
    /// Result columns, in row order.
    #[serde(default, deserialize_with = "deserialize_columns")]
    pub metadata: Vec<ColumnMetadata>,
    /// Rows, each an array of values ordered like `metadata`.
    #[serde(default)]
    pub data: Vec<Vec<serde_json::Value>>,
    /// Any other fields Salesforce returns.
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

/// Response of `GET ssot/query-sql/{queryId}/rows`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlQueryRows {
    /// Rows in this response.
    #[serde(default)]
    pub returned_rows: Option<u64>,
    /// Result columns (empty when `omitSchema=true`).
    #[serde(default, deserialize_with = "deserialize_columns")]
    pub metadata: Vec<ColumnMetadata>,
    /// Rows, each an array of values ordered like the query's columns.
    #[serde(default)]
    pub data: Vec<Vec<serde_json::Value>>,
    /// Any other fields Salesforce returns.
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

/// A fully read Query Connect result.
#[derive(Debug, Clone)]
pub struct SqlQueryResult {
    /// The final query status.
    pub status: SqlQueryStatus,
    /// Result columns, in row order.
    pub metadata: Vec<ColumnMetadata>,
    /// Every row, each an array of values ordered like `metadata`.
    pub data: Vec<Vec<serde_json::Value>>,
}

impl SqlQueryResult {
    /// Rows as column-name maps, like the legacy `query_sql` result.
    ///
    /// A row shorter than `metadata` yields only the columns it has.
    #[must_use]
    pub fn records(&self) -> Vec<DataCloudRecord> {
        self.data
            .iter()
            .map(|row| {
                self.metadata
                    .iter()
                    .zip(row)
                    .map(|(col, v)| (col.name.clone(), v.clone()))
                    .collect()
            })
            .collect()
    }
}

/// Polling and paging limits for
/// [`DataCloudHandler::execute_sql_with`](super::DataCloudHandler::execute_sql_with).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlQueryPolicy {
    /// Long-poll wait per status call. Salesforce caps it at 10 seconds.
    pub wait_time: Duration,
    /// Minimum time between status calls, in case the server answers early.
    pub poll_interval: Duration,
    /// Give up (and cancel the query) after this long waiting for completion.
    pub timeout: Duration,
    /// Most rows requested per page. Pages ask for fewer when fewer are left,
    /// or near `max_rows` when the row count is unknown.
    pub row_limit: u32,
    /// Refuse results larger than this many rows, to bound memory use.
    pub max_rows: u64,
}

impl SqlQueryPolicy {
    /// Server maximum for `waitTimeMs`.
    pub const MAX_WAIT_TIME: Duration = Duration::from_secs(10);
}

impl Default for SqlQueryPolicy {
    fn default() -> Self {
        Self {
            wait_time: Self::MAX_WAIT_TIME,
            poll_interval: Duration::from_millis(500),
            timeout: Duration::from_mins(10),
            row_limit: 2000,
            max_rows: 1_000_000,
        }
    }
}

/// Next step of the row-paging loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageStep {
    /// Every row has been read.
    Done,
    /// Read the next page.
    Fetch {
        /// First row to read.
        offset: u64,
        /// Rows to ask for: at most the policy's `row_limit`, the rows left
        /// when `total` is known, and one past `max_rows` otherwise.
        limit: u32,
    },
}

/// Errors in the paging plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageError {
    /// A page returned no rows before `total` was reached.
    Stalled { offset: u64, total: u64 },
    /// The result has more rows than the policy allows.
    TooManyRows { total: u64, max_rows: u64 },
}

/// Decides the next page after reading `offset` rows of which the last page
/// returned `returned` rows.
///
/// `returned` is `None` before any page with rows has been read (the
/// submission returned none), so the first page is always fetched unless
/// `total` says the result is empty. `total` is the result's row count when
/// Salesforce reported one. Without it, paging stops at the first empty page.
///
/// Invariants (checked by proptests): a fetch always starts at `offset` and
/// asks for between 1 and `row_limit` rows. With `total` known it never asks
/// past `total`; without it, never past `max_rows + 1`, so the extra row
/// detects overflow and at most `max_rows + 1` rows are ever held. `Done` is
/// only returned once `offset >= total` (or after an empty page when `total`
/// is unknown). With a server that returns at least one row per page, the
/// loop reads every row exactly once and terminates.
pub fn next_page(
    offset: u64,
    returned: Option<u64>,
    total: Option<u64>,
    max_rows: u64,
    row_limit: u32,
) -> Result<PageStep, PageError> {
    let cap = |rows_left: u64| {
        let limit = u32::try_from(rows_left).unwrap_or(u32::MAX).min(row_limit);
        Ok(PageStep::Fetch {
            offset,
            limit: limit.max(1),
        })
    };
    match total {
        Some(t) if t > max_rows => Err(PageError::TooManyRows { total: t, max_rows }),
        Some(t) if offset >= t => Ok(PageStep::Done),
        Some(t) if returned == Some(0) => Err(PageError::Stalled { offset, total: t }),
        Some(t) => cap(t - offset),
        None if returned == Some(0) => Ok(PageStep::Done),
        None if offset > max_rows => Err(PageError::TooManyRows {
            total: offset,
            max_rows,
        }),
        None => cap((max_rows - offset).saturating_add(1)),
    }
}

/// Rejects query IDs that could change the request path.
pub fn validate_query_id(query_id: &str) -> crate::error::Result<()> {
    let ok = !query_id.is_empty()
        && query_id.len() <= 256
        && query_id != "."
        && query_id != ".."
        && query_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if ok {
        Ok(())
    } else {
        Err(crate::error::ForceError::InvalidInput(format!(
            "invalid Data Cloud query ID: {query_id:?}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::must::Must;
    use serde_json::json;

    #[test]
    fn request_serializes_camel_case_and_skips_empty_params() {
        let plain = serde_json::to_value(QuerySqlRequest::new("SELECT 1")).must();
        assert_eq!(plain, json!({"sql": "SELECT 1"}));

        let with = serde_json::to_value(
            QuerySqlRequest::new("SELECT :d").with_parameter(SqlParameter::new(
                "d",
                "date",
                "2025-01-01",
            )),
        )
        .must();
        assert_eq!(
            with,
            json!({"sql": "SELECT :d", "sqlParameters": [{"name": "d", "type": "date", "value": "2025-01-01"}]})
        );
    }

    #[test]
    fn options_query_pairs() {
        assert_eq!(QuerySqlOptions::default().query_pairs().len(), 0);
        let o = QuerySqlOptions {
            dataspace: Some("default".into()),
            workload_name: Some("force-rs".into()),
        };
        assert_eq!(
            o.query_pairs(),
            vec![
                ("dataspace", "default".to_string()),
                ("workloadName", "force-rs".to_string())
            ]
        );
    }

    #[test]
    fn completion_status_parses_both_spellings() {
        for (raw, want) in [
            ("Running", CompletionStatus::Running),
            ("RUNNING", CompletionStatus::Running),
            ("ResultsProduced", CompletionStatus::ResultsProduced),
            ("RESULTS_PRODUCED", CompletionStatus::ResultsProduced),
            ("Finished", CompletionStatus::Finished),
            ("FINISHED", CompletionStatus::Finished),
        ] {
            assert_eq!(CompletionStatus::parse(raw), want, "{raw}");
        }
        assert_eq!(
            CompletionStatus::parse("Failed"),
            CompletionStatus::Other("Failed".into())
        );
    }

    fn status(json: serde_json::Value) -> SqlQueryStatus {
        serde_json::from_value(json).must()
    }

    #[test]
    fn status_is_complete_rules() {
        assert!(status(json!({"queryId":"q","completionStatus":"Finished"})).is_complete());
        assert!(
            status(json!({"queryId":"q","completionStatus":"ResultsProduced","progress":1.0}))
                .is_complete()
        );
        assert!(
            !status(json!({"queryId":"q","completionStatus":"ResultsProduced","progress":0.5}))
                .is_complete()
        );
        assert!(!status(json!({"queryId":"q","completionStatus":"ResultsProduced"})).is_complete());
        assert!(!status(json!({"queryId":"q","completionStatus":"Running"})).is_complete());
        assert!(!status(json!({"queryId":"q","completionStatus":"Weird"})).is_complete());
    }

    #[test]
    #[allow(clippy::unreadable_literal)]
    fn submit_response_matches_documented_example() {
        let body = json!({
            "returnedRows": 2,
            "status": {
                "chunkCount": 1,
                "completionStatus": "Running",
                "expirationTime": "2025-08-02T00:00:00.000Z",
                "progress": 0.1,
                "queryId": "20250801_abc",
                "rowCount": 100000
            },
            "metadata": [
                {"name": "UnifiedIndividualId", "nullable": true, "type": "varchar"},
                {"name": "Channel__c", "nullable": true, "type": "varchar"}
            ],
            "data": [["u1", "email"], ["u2", "sms"]]
        });
        let r: QuerySqlResponse = serde_json::from_value(body).must();
        assert_eq!(r.returned_rows, Some(2));
        assert_eq!(r.status.query_id, "20250801_abc");
        assert_eq!(r.status.row_count, Some(100_000));
        assert_eq!(r.metadata[0].name, "UnifiedIndividualId");
        assert_eq!(r.metadata[0].data_type, "varchar");
        assert!(r.metadata[0].extra.contains_key("nullable"));
        assert_eq!(r.data.len(), 2);
    }

    #[test]
    fn rows_accept_object_metadata_and_missing_metadata() {
        let r: SqlQueryRows = serde_json::from_value(json!({
            "returnedRows": 1,
            "metadata": {"columns": [{"name": "a", "type": "bigint"}]},
            "data": [[1]]
        }))
        .must();
        assert_eq!(r.metadata.len(), 1);

        let r: SqlQueryRows =
            serde_json::from_value(json!({"returnedRows": 1, "data": [[1]]})).must();
        assert!(r.metadata.is_empty());

        let r: SqlQueryRows = serde_json::from_value(json!({"metadata": null, "data": []})).must();
        assert!(r.metadata.is_empty());
        assert_eq!(r.returned_rows, None);
    }

    #[test]
    fn records_zip_columns_and_values() {
        let result = SqlQueryResult {
            status: status(json!({"queryId":"q","completionStatus":"Finished"})),
            metadata: serde_json::from_value(json!([{"name":"a"},{"name":"b"}])).must(),
            data: vec![vec![json!(1), json!("x")], vec![json!(2)]],
        };
        let recs = result.records();
        assert_eq!(recs[0].get("a"), Some(&json!(1)));
        assert_eq!(recs[0].get("b"), Some(&json!("x")));
        assert_eq!(recs[1].len(), 1);
    }

    #[test]
    fn policy_default_within_server_limits() {
        let p = SqlQueryPolicy::default();
        assert!(p.wait_time <= SqlQueryPolicy::MAX_WAIT_TIME);
        assert!(p.row_limit > 0);
    }

    const fn fetch(offset: u64, limit: u32) -> PageStep {
        PageStep::Fetch { offset, limit }
    }

    #[test]
    fn next_page_cases() {
        assert_eq!(
            next_page(10, Some(10), Some(10), 100, 50),
            Ok(PageStep::Done)
        );
        // Known total: ask for the rows left, capped by row_limit.
        assert_eq!(
            next_page(10, Some(10), Some(25), 100, 50),
            Ok(fetch(10, 15))
        );
        assert_eq!(next_page(10, Some(10), Some(25), 100, 4), Ok(fetch(10, 4)));
        // Nothing read yet: fetch the first page unless the result is empty.
        assert_eq!(next_page(0, None, Some(3), 100, 50), Ok(fetch(0, 3)));
        assert_eq!(next_page(0, None, None, 100, 50), Ok(fetch(0, 50)));
        assert_eq!(next_page(0, None, Some(0), 100, 50), Ok(PageStep::Done));
        assert_eq!(
            next_page(10, Some(0), Some(25), 100, 50),
            Err(PageError::Stalled {
                offset: 10,
                total: 25
            })
        );
        assert_eq!(next_page(10, Some(0), None, 100, 50), Ok(PageStep::Done));
        assert_eq!(next_page(10, Some(5), None, 100, 50), Ok(fetch(10, 50)));
        assert_eq!(
            next_page(0, Some(0), Some(500), 100, 50),
            Err(PageError::TooManyRows {
                total: 500,
                max_rows: 100
            })
        );
        // Unknown total: ask for one row past max_rows to detect overflow.
        assert_eq!(next_page(0, None, None, 100, 1_000_000), Ok(fetch(0, 101)));
        assert_eq!(
            next_page(90, Some(5), None, 100, 1_000_000),
            Ok(fetch(90, 11))
        );
        assert_eq!(
            next_page(100, Some(5), None, 100, 1_000_000),
            Ok(fetch(100, 1))
        );
        assert_eq!(
            next_page(101, Some(1), None, 100, 1_000_000),
            Err(PageError::TooManyRows {
                total: 101,
                max_rows: 100
            })
        );
        // Huge budgets saturate instead of overflowing.
        assert_eq!(
            next_page(0, None, None, u64::MAX, u32::MAX),
            Ok(fetch(0, u32::MAX))
        );
        assert_eq!(next_page(0, None, None, 100, 0), Ok(fetch(0, 1)));
    }

    #[test]
    fn query_id_validation() {
        for ok in ["20250801_abc-DEF.1", "q"] {
            assert!(validate_query_id(ok).is_ok(), "{ok}");
        }
        for bad in ["", ".", "..", "a/b", "a?b", "a#b", "a b", "%2e%2e", "é"] {
            assert!(validate_query_id(bad).is_err(), "{bad}");
        }
        assert!(validate_query_id(&"a".repeat(257)).is_err());
    }

    proptest::proptest! {
        /// Simulates the paging loop against a server holding `total` rows,
        /// returning at most `page` rows per call (and at most what was
        /// asked for). With the count known or not, the loop must read every
        /// row exactly once and terminate.
        #[test]
        fn prop_paging_reads_every_row_once(total in 0u64..5000, first in 0u64..3000, page in 1u64..700, row_limit in 1u32..900, known in proptest::bool::ANY) {
            let first = first.min(total);
            let reported = known.then_some(total);
            let mut offset = first;
            let mut returned = (first > 0).then_some(first);
            let mut calls = 0u64;
            loop {
                match next_page(offset, returned, reported, u64::MAX, row_limit) {
                    Ok(PageStep::Done) => break,
                    Ok(PageStep::Fetch { offset: at, limit }) => {
                        proptest::prop_assert_eq!(at, offset);
                        proptest::prop_assert!(limit >= 1 && limit <= row_limit);
                        let n = page.min(u64::from(limit)).min(total - at);
                        returned = Some(n);
                        offset += n;
                        calls += 1;
                        proptest::prop_assert!(calls <= total + 2, "no termination");
                    }
                    Err(e) => proptest::prop_assert!(false, "unexpected {:?}", e),
                }
            }
            proptest::prop_assert_eq!(offset, total);
        }

        /// A fetch never asks past `total`, nor past `max_rows + 1`.
        #[test]
        fn prop_never_fetches_past_max(offset in 0u64..10_000, returned in proptest::option::of(0u64..100), total in proptest::option::of(0u64..10_000), max in 0u64..10_000, row_limit in 0u32..20_000) {
            if let Ok(PageStep::Fetch { offset: at, limit }) = next_page(offset, returned, total, max, row_limit) {
                proptest::prop_assert_eq!(at, offset);
                proptest::prop_assert!(limit >= 1 && limit <= row_limit.max(1));
                let end = at + u64::from(limit);
                proptest::prop_assert!(end <= max + 1);
                if let Some(t) = total { proptest::prop_assert!(end <= t && t <= max); }
            }
        }

        /// Without a row count, the rows held never exceed `max_rows + 1`
        /// before the overflow is reported.
        #[test]
        fn prop_unknown_total_holds_at_most_max_plus_one(total in 0u64..3000, max in 0u64..1000, row_limit in 1u32..5000) {
            let mut offset = 0u64;
            let mut returned = None;
            loop {
                match next_page(offset, returned, None, max, row_limit) {
                    Ok(PageStep::Done) => {
                        proptest::prop_assert!(offset <= max);
                        proptest::prop_assert_eq!(offset, total);
                        break;
                    }
                    Ok(PageStep::Fetch { offset: at, limit }) => {
                        let n = u64::from(limit).min(total - at);
                        returned = Some(n);
                        offset += n;
                        proptest::prop_assert!(offset <= max + 1);
                    }
                    Err(PageError::TooManyRows { .. }) => {
                        proptest::prop_assert!(total > max);
                        break;
                    }
                    Err(e) => proptest::prop_assert!(false, "unexpected {:?}", e),
                }
            }
        }
    }
}
