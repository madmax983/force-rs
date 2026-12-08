//! Agentforce Testing API (Connect REST).
//!
//! Runs agent tests on the org and reads their results:
//!
//! - **Test runs** (`einstein/ai-evaluations/runs`) run an
//!   `AiEvaluationDefinition` test suite deployed with the Metadata API, the
//!   suite that `sf agent test run` runs. [`AgentTestingHandler::run_and_wait`]
//!   starts a run, polls it and returns the results.
//! - **Conversational tests** (`einstein/ai-testing/...`, v67.0+) simulate a
//!   multi-turn user with a goal and score the conversation.
//!
//! # Feature Flag
//!
//! ```toml
//! [dependencies]
//! force = { version = "...", features = ["agent_testing"] }
//! ```
//!
//! # Usage
//!
//! ```no_run
//! # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> Result<(), Box<dyn std::error::Error>> {
//! use force::api::agent_testing::TestPollPolicy;
//!
//! let results = client
//!     .agent_tests()
//!     .run_and_wait("Order_Agent_Tests", TestPollPolicy::default())
//!     .await?;
//! println!("all passed: {}", results.all_passed());
//! # Ok(())
//! # }
//! ```

pub(crate) mod types;

pub use types::{
    ConversationalTestCase, ConversationalTestColumn, ConversationalTestRequest,
    ConversationalTestRow, ConversationalTestRun, GeneratedData, TestCaseResult, TestMetricResult,
    TestRun, TestRunResults, TestRunState, TestRunStatus,
};

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;

use crate::error::{ForceError, HttpError, Result};
use types::StartRunRequest;

/// Polling schedule for [`AgentTestingHandler::run_and_wait`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestPollPolicy {
    /// Wait between status checks.
    pub interval: Duration,
    /// Stop waiting after this long with [`HttpError::Timeout`]. The run
    /// keeps going on Salesforce.
    pub timeout: Duration,
}

impl Default for TestPollPolicy {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(5),
            timeout: Duration::from_mins(30),
        }
    }
}

/// Handler for the Agentforce Testing API.
///
/// Obtain one from
/// [`ForceClient::agent_tests`](crate::client::ForceClient::agent_tests).
#[derive(Debug)]
pub struct AgentTestingHandler<A: crate::auth::Authenticator> {
    inner: Arc<crate::session::Session<A>>,
}

impl<A: crate::auth::Authenticator> Clone for AgentTestingHandler<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Checks an ID used as a path segment.
fn validate_id(kind: &str, id: &str) -> Result<()> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(ForceError::InvalidInput(format!(
            "{kind} must be alphanumeric: {id:?}"
        )));
    }
    Ok(())
}

impl<A: crate::auth::Authenticator> AgentTestingHandler<A> {
    #[must_use]
    pub(crate) const fn new(inner: Arc<crate::session::Session<A>>) -> Self {
        Self { inner }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, error_msg: &str) -> Result<T> {
        let url = self.inner.resolve_url(path).await?;
        let request = self.inner.get(&url).build().map_err(HttpError::from)?;
        self.inner.send_request_and_decode(request, error_msg).await
    }

    async fn post<B: serde::Serialize + Sync, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
        error_msg: &str,
    ) -> Result<T> {
        let url = self.inner.resolve_url(path).await?;
        let request = self
            .inner
            .post(&url)
            .json(body)
            .build()
            .map_err(HttpError::from)?;
        self.inner.send_request_and_decode(request, error_msg).await
    }

    /// Starts a run of a test definition by its API name
    /// (`POST einstein/ai-evaluations/runs`).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an empty name (no request is
    /// sent), or an error if the request fails.
    pub async fn start_run(&self, definition_name: &str) -> Result<TestRun> {
        if definition_name.is_empty() {
            return Err(ForceError::InvalidInput(
                "test definition name cannot be empty".to_owned(),
            ));
        }
        self.post(
            "einstein/ai-evaluations/runs",
            &StartRunRequest {
                ai_evaluation_definition_name: definition_name,
            },
            "Start agent test run failed",
        )
        .await
    }

    /// Reads a run's status (`GET einstein/ai-evaluations/runs/{id}`).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for a run ID that is not
    /// alphanumeric (no request is sent), or an error if the request fails.
    pub async fn run_status(&self, run_id: &str) -> Result<TestRunState> {
        validate_id("test run ID", run_id)?;
        self.get(
            &format!("einstein/ai-evaluations/runs/{run_id}"),
            "Get agent test run status failed",
        )
        .await
    }

    /// Reads a run's results (`GET einstein/ai-evaluations/runs/{id}/results`).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for a run ID that is not
    /// alphanumeric (no request is sent), or an error if the request fails.
    pub async fn run_results(&self, run_id: &str) -> Result<TestRunResults> {
        validate_id("test run ID", run_id)?;
        self.get(
            &format!("einstein/ai-evaluations/runs/{run_id}/results"),
            "Get agent test run results failed",
        )
        .await
    }

    /// Polls a run until it stops, then returns its results.
    ///
    /// A run that stops with `ERROR` still returns results: check
    /// `status` and `error_message`.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::Timeout`] when `policy.timeout` passes first,
    /// and any error of [`run_status`](Self::run_status) or
    /// [`run_results`](Self::run_results).
    pub async fn wait_for_run(
        &self,
        run_id: &str,
        policy: TestPollPolicy,
    ) -> Result<TestRunResults> {
        let started = Instant::now();
        loop {
            if self.run_status(run_id).await?.status.is_terminal() {
                return self.run_results(run_id).await;
            }
            let remaining = policy.timeout.saturating_sub(started.elapsed());
            if policy.interval >= remaining {
                return Err(HttpError::Timeout {
                    timeout_seconds: policy.timeout.as_secs(),
                }
                .into());
            }
            tokio::time::sleep(policy.interval).await;
        }
    }

    /// Starts a run and waits for its results. See
    /// [`wait_for_run`](Self::wait_for_run).
    ///
    /// # Errors
    ///
    /// See [`start_run`](Self::start_run) and
    /// [`wait_for_run`](Self::wait_for_run).
    pub async fn run_and_wait(
        &self,
        definition_name: &str,
        policy: TestPollPolicy,
    ) -> Result<TestRunResults> {
        let run = self.start_run(definition_name).await?;
        self.wait_for_run(&run.run_id, policy).await
    }

    /// Starts a conversational test
    /// (`POST einstein/ai-testing/conversational-test/run`, v67.0+).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for a test case with no inputs
    /// (no request is sent), or an error if the request fails.
    pub async fn start_conversational_test(
        &self,
        request: &ConversationalTestRequest,
    ) -> Result<ConversationalTestRun> {
        if request.test_case.inputs.is_empty() {
            return Err(ForceError::InvalidInput(
                "a conversational test case needs at least one input".to_owned(),
            ));
        }
        self.post(
            "einstein/ai-testing/conversational-test/run",
            request,
            "Start conversational test failed",
        )
        .await
    }

    /// Reads a conversational test's status
    /// (`GET einstein/ai-testing/test-status/{worksheet}/rows/{row}`).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an ID that is not
    /// alphanumeric (no request is sent), or an error if the request fails.
    pub async fn conversational_test_status(
        &self,
        worksheet_id: &str,
        row_id: &str,
    ) -> Result<ConversationalTestRow> {
        self.conversational_row("test-status", worksheet_id, row_id)
            .await
    }

    /// Reads a conversational test's results
    /// (`GET einstein/ai-testing/test-results/{worksheet}/rows/{row}`).
    /// Call it after the status is no longer `IN_PROGRESS`.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an ID that is not
    /// alphanumeric (no request is sent), or an error if the request fails.
    pub async fn conversational_test_results(
        &self,
        worksheet_id: &str,
        row_id: &str,
    ) -> Result<ConversationalTestRow> {
        self.conversational_row("test-results", worksheet_id, row_id)
            .await
    }

    async fn conversational_row(
        &self,
        resource: &str,
        worksheet_id: &str,
        row_id: &str,
    ) -> Result<ConversationalTestRow> {
        validate_id("worksheet ID", worksheet_id)?;
        validate_id("row ID", row_id)?;
        self.get(
            &format!("einstein/ai-testing/{resource}/{worksheet_id}/rows/{row_id}"),
            "Get conversational test failed",
        )
        .await
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use super::*;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const RUNS: &str = "/services/data/v68.0/einstein/ai-evaluations/runs";

    async fn setup() -> (MockServer, crate::client::ForceClient<MockAuthenticator>) {
        let server = MockServer::start().await;
        let auth = MockAuthenticator::new("test_token", &server.uri());
        let client = crate::client::builder()
            .authenticate(auth)
            .build()
            .await
            .must();
        (server, client)
    }

    fn fast() -> TestPollPolicy {
        TestPollPolicy {
            interval: Duration::from_millis(1),
            timeout: Duration::from_secs(5),
        }
    }

    #[tokio::test]
    async fn run_and_wait_starts_polls_and_reads_results() {
        let (server, client) = setup().await;
        Mock::given(method("POST"))
            .and(path(RUNS))
            .and(body_json(
                json!({"aiEvaluationDefinitionName": "Order_Agent_Tests"}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"runId": "4KBxx0000000001", "status": "NEW"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{RUNS}/4KBxx0000000001")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"status": "IN_PROGRESS"})),
            )
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{RUNS}/4KBxx0000000001")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "COMPLETED", "startTime": "2026-12-07T01:00:00.000Z",
                "endTime": "2026-12-07T01:02:00.000Z", "errorMessage": ""
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{RUNS}/4KBxx0000000001/results")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "COMPLETED",
                "subjectName": "Order_Agent",
                "testCases": [{
                    "testNumber": 1, "status": "COMPLETED",
                    "inputs": {"utterance": "Where is my order?"},
                    "generatedData": {"actionsSequence": ["GetOrder"], "outcome": "Shipped", "topic": "Orders"},
                    "testResults": [
                        {"name": "topic_assertion", "metricScore": "PASS", "status": "COMPLETED"},
                        {"name": "actions_assertion", "metricScore": "PASS", "status": "COMPLETED"}
                    ]
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let results = client
            .agent_tests()
            .run_and_wait("Order_Agent_Tests", fast())
            .await
            .must();
        assert!(results.all_passed());
        assert_eq!(results.subject_name.as_deref(), Some("Order_Agent"));
        let generated = results.test_cases[0]
            .generated_data
            .clone()
            .unwrap_or_default();
        assert_eq!(generated.actions_sequence, ["GetOrder"]);
    }

    #[tokio::test]
    async fn wait_for_run_times_out_while_the_run_keeps_going() {
        let (server, client) = setup().await;
        Mock::given(method("GET"))
            .and(path(format!("{RUNS}/4KBxx0000000002")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"status": "IN_PROGRESS"})),
            )
            .mount(&server)
            .await;
        let policy = TestPollPolicy {
            interval: Duration::from_millis(20),
            timeout: Duration::from_millis(50),
        };
        let result = client
            .agent_tests()
            .wait_for_run("4KBxx0000000002", policy)
            .await;
        assert!(matches!(
            result,
            Err(ForceError::Http(HttpError::Timeout { .. }))
        ));
    }

    #[tokio::test]
    async fn conversational_tests_start_and_read_rows() {
        let (server, client) = setup().await;
        let base = "/services/data/v68.0/einstein/ai-testing";
        Mock::given(method("POST"))
            .and(path(format!("{base}/conversational-test/run")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "workbookId": "wb1", "workbookName": "Suite", "worksheetId": "ws1",
                "rowId": "row1", "status": "IN_PROGRESS"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{base}/test-status/ws1/rows/row1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "overallStatus": "COMPLETE", "worksheetId": "ws1", "rowId": "row1",
                "cellStatuses": [{"columnName": "Goal Completion", "status": "COMPLETE"}]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{base}/test-results/ws1/rows/row1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "overallStatus": "COMPLETE",
                "columns": [{"columnName": "Goal Completion", "columnType": "EVALUATION",
                             "displayContent": "PASS", "status": "COMPLETE"}]
            })))
            .mount(&server)
            .await;

        let tests = client.agent_tests();
        let request = ConversationalTestRequest {
            workbook_name: "Suite".to_owned(),
            agent_id: "0Xx000000000001AAA".to_owned(),
            evaluation_mode: Some("TEXT".to_owned()),
            description: None,
            test_case: ConversationalTestCase {
                number: 1,
                goal: "Track an order".to_owned(),
                inputs: vec![json!({"utterance": "Where is my order?"})],
                max_turns: Some(5),
                scorers: Vec::new(),
            },
            extra: serde_json::Map::new(),
        };
        let run = tests.start_conversational_test(&request).await.must();
        let status = tests
            .conversational_test_status(&run.worksheet_id, &run.row_id)
            .await
            .must();
        assert!(!status.is_in_progress());
        let results = tests
            .conversational_test_results(&run.worksheet_id, &run.row_id)
            .await
            .must();
        assert_eq!(results.columns[0].display_content, Some(json!("PASS")));

        let mut empty = request;
        empty.test_case.inputs.clear();
        assert!(matches!(
            tests.start_conversational_test(&empty).await,
            Err(ForceError::InvalidInput(_))
        ));
    }

    #[tokio::test]
    async fn invalid_ids_send_no_request() {
        let (server, client) = setup().await;
        let tests = client.agent_tests();
        assert!(matches!(
            tests.start_run("").await,
            Err(ForceError::InvalidInput(_))
        ));
        for bad in ["", "a/b", "../x", "a?b"] {
            assert!(matches!(
                tests.run_status(bad).await,
                Err(ForceError::InvalidInput(_))
            ));
            assert!(matches!(
                tests.run_results(bad).await,
                Err(ForceError::InvalidInput(_))
            ));
            assert!(matches!(
                tests.conversational_test_status(bad, "row1").await,
                Err(ForceError::InvalidInput(_))
            ));
            assert!(matches!(
                tests.conversational_test_results("ws1", bad).await,
                Err(ForceError::InvalidInput(_))
            ));
        }
        assert!(
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .is_empty()
        );
        assert!(format!("{:?}", tests.clone()).contains("AgentTestingHandler"));
        assert_eq!(TestPollPolicy::default().interval, Duration::from_secs(5));
    }
}
