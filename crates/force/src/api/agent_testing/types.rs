//! Types for the Agentforce Testing API (Connect REST).
//!
//! Times are ISO 8601 strings as Salesforce sends them. Unknown fields are
//! kept in `extra`, because these resources still change between releases.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// State of a test run, a test case or a test result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TestRunStatus {
    /// Queued.
    New,
    /// Running.
    InProgress,
    /// Finished. Check each result's metric score.
    Completed,
    /// Failed to run. See `error_message`.
    Error,
    /// A status this version does not know.
    #[serde(other)]
    Unknown,
}

impl TestRunStatus {
    /// Whether the run has stopped (`Completed` or `Error`).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Error)
    }
}

/// A started test run (`POST einstein/ai-evaluations/runs`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestRun {
    /// The run ID, for status and results.
    pub run_id: String,
    /// The first status.
    #[serde(default)]
    pub status: Option<TestRunStatus>,
}

/// The status of a test run.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestRunState {
    /// The run status.
    pub status: TestRunStatus,
    /// When the run started.
    #[serde(default)]
    pub start_time: Option<String>,
    /// When the run ended, or `None` while it runs.
    #[serde(default)]
    pub end_time: Option<String>,
    /// Why the run failed. Salesforce sends an empty string when it did not.
    #[serde(default)]
    pub error_message: Option<String>,
}

/// What the agent did for one test case.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedData {
    /// The actions the agent ran, in order.
    #[serde(default, deserialize_with = "null_as_default")]
    pub actions_sequence: Vec<String>,
    /// The agent's response.
    #[serde(default)]
    pub outcome: Option<String>,
    /// The topic the agent chose.
    #[serde(default)]
    pub topic: Option<String>,
}

/// One metric of one test case.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestMetricResult {
    /// The metric, such as `topic_assertion` or `output_validation`.
    #[serde(default)]
    pub name: String,
    /// What the agent produced.
    #[serde(default)]
    pub actual_value: Option<String>,
    /// What the test expected.
    #[serde(default)]
    pub expected_value: Option<String>,
    /// `PASS` or `FAILED`; `HIGH`, `LOW` or `UNCERTAIN` for
    /// `instruction_adherence`.
    #[serde(default)]
    pub metric_score: Option<String>,
    /// The metric label.
    #[serde(default)]
    pub metric_label: Option<String>,
    /// Why the metric scored as it did.
    #[serde(default)]
    pub metric_explainability: Option<String>,
    /// The metric type.
    #[serde(default)]
    pub metric_type: Option<String>,
    /// The metric status.
    #[serde(default)]
    pub status: Option<TestRunStatus>,
    /// The error code of a metric that could not run.
    #[serde(default)]
    pub error_code: Option<String>,
    /// The error message of a metric that could not run.
    #[serde(default)]
    pub error_message: Option<String>,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl TestMetricResult {
    /// Whether the metric scored `PASS`.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.metric_score.as_deref() == Some("PASS")
    }
}

/// One test case of a run.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestCaseResult {
    /// The test case number.
    #[serde(default)]
    pub test_number: Option<u32>,
    /// The test case status.
    #[serde(default)]
    pub status: Option<TestRunStatus>,
    /// The inputs, such as `{"utterance": "..."}`.
    #[serde(default)]
    pub inputs: Option<Value>,
    /// What the agent did.
    #[serde(default)]
    pub generated_data: Option<GeneratedData>,
    /// One result per metric.
    #[serde(default, deserialize_with = "null_as_default")]
    pub test_results: Vec<TestMetricResult>,
    /// Why the test case could not run.
    #[serde(default)]
    pub error_message: Option<String>,
    /// Other fields, such as `startTime` and `endTime`.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The results of a test run.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestRunResults {
    /// The run status.
    pub status: TestRunStatus,
    /// The agent under test.
    #[serde(default)]
    pub subject_name: Option<String>,
    /// When the run started.
    #[serde(default)]
    pub start_time: Option<String>,
    /// When the run ended.
    #[serde(default)]
    pub end_time: Option<String>,
    /// Why the run failed.
    #[serde(default)]
    pub error_message: Option<String>,
    /// The test cases.
    #[serde(default, deserialize_with = "null_as_default")]
    pub test_cases: Vec<TestCaseResult>,
}

impl TestRunResults {
    /// Whether the run completed and every scored metric passed.
    ///
    /// A test case or metric with status `ERROR` fails the run, whatever its
    /// score. `instruction_adherence` metrics (scored `HIGH`/`LOW`/`UNCERTAIN`)
    /// do not count: judge them yourself.
    #[must_use]
    pub fn all_passed(&self) -> bool {
        self.status == TestRunStatus::Completed
            && self.test_cases.iter().all(|case| {
                case.status != Some(TestRunStatus::Error)
                    && case.test_results.iter().all(|metric| {
                        metric.status != Some(TestRunStatus::Error)
                            && matches!(
                                metric.metric_score.as_deref(),
                                None | Some("PASS" | "HIGH" | "LOW" | "UNCERTAIN")
                            )
                    })
            })
    }
}

/// One test case of a conversational test.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationalTestCase {
    /// The test case number.
    pub number: u32,
    /// What the simulated user wants to achieve.
    pub goal: String,
    /// The opening inputs. At least one is required.
    pub inputs: Vec<Value>,
    /// The most turns the conversation may take.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// The scorers that judge the conversation.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scorers: Vec<Value>,
}

/// Request body of `POST einstein/ai-testing/conversational-test/run`
/// (v67.0+).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationalTestRequest {
    /// The test suite (workbook) name.
    pub workbook_name: String,
    /// The agent's `BotDefinition` ID.
    pub agent_id: String,
    /// `TEXT` or `TEXT_VOICE`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evaluation_mode: Option<String>,
    /// A description of the suite.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The test case.
    pub test_case: ConversationalTestCase,
    /// Other settings, such as `voiceMode`, `persona` and `voiceMetrics`.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A started conversational test.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationalTestRun {
    /// The workbook ID.
    #[serde(default)]
    pub workbook_id: Option<String>,
    /// The worksheet ID, for status and results.
    #[serde(default)]
    pub worksheet_id: String,
    /// The row ID, for status and results.
    #[serde(default)]
    pub row_id: String,
    /// The first status, such as `IN_PROGRESS`.
    #[serde(default)]
    pub status: Option<String>,
    /// Why the test could not start.
    #[serde(default)]
    pub error_message: Option<String>,
    /// Other fields, such as `workbookName` and `runningTestSuites`.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One column (cell) of a conversational test row.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationalTestColumn {
    /// The column ID.
    #[serde(default)]
    pub column_id: Option<String>,
    /// The column name.
    #[serde(default)]
    pub column_name: Option<String>,
    /// The column type; scorers are `EVALUATION` columns.
    #[serde(default)]
    pub column_type: Option<String>,
    /// The short content.
    #[serde(default)]
    pub display_content: Option<Value>,
    /// The full content.
    #[serde(default)]
    pub full_content: Option<Value>,
    /// The cell status.
    #[serde(default)]
    pub status: Option<String>,
    /// The cell status message.
    #[serde(default)]
    pub status_message: Option<String>,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Status or results of a conversational test row.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationalTestRow {
    /// `IN_PROGRESS` while the test runs, then `COMPLETE`.
    #[serde(default)]
    pub overall_status: Option<String>,
    /// The worksheet ID.
    #[serde(default)]
    pub worksheet_id: Option<String>,
    /// The row ID.
    #[serde(default)]
    pub row_id: Option<String>,
    /// The cells: `cellStatuses` on the status resource, `columns` on the
    /// results resource.
    #[serde(default, alias = "cellStatuses", deserialize_with = "null_as_default")]
    pub columns: Vec<ConversationalTestColumn>,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ConversationalTestRow {
    /// Whether the row is still running.
    #[must_use]
    pub fn is_in_progress(&self) -> bool {
        self.overall_status.as_deref() == Some("IN_PROGRESS")
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartRunRequest<'a> {
    pub ai_evaluation_definition_name: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn statuses_decode_and_unknown_ones_do_not_fail() {
        let statuses: Vec<TestRunStatus> = serde_json::from_value(json!([
            "NEW",
            "IN_PROGRESS",
            "COMPLETED",
            "ERROR",
            "PAUSED"
        ]))
        .unwrap_or_default();
        assert_eq!(
            statuses,
            [
                TestRunStatus::New,
                TestRunStatus::InProgress,
                TestRunStatus::Completed,
                TestRunStatus::Error,
                TestRunStatus::Unknown
            ]
        );
        assert!(TestRunStatus::Completed.is_terminal());
        assert!(TestRunStatus::Error.is_terminal());
        assert!(!TestRunStatus::InProgress.is_terminal());
        assert!(!TestRunStatus::Unknown.is_terminal());
    }

    fn results(scores: &[&str]) -> TestRunResults {
        let metrics: Vec<Value> = scores
            .iter()
            .map(|score| json!({"name": "m", "metricScore": score}))
            .collect();
        serde_json::from_value(json!({
            "status": "COMPLETED",
            "testCases": [{"testNumber": 1, "testResults": metrics,
                           "generatedData": {"actionsSequence": null, "topic": "Orders"}}]
        }))
        .unwrap_or_else(|error| panic!("results: {error}"))
    }

    #[test]
    fn all_passed_counts_pass_and_failed_scores_only() {
        assert!(results(&["PASS", "HIGH", "LOW"]).all_passed());
        assert!(!results(&["PASS", "FAILED"]).all_passed());
        let case = &results(&["PASS"]).test_cases[0];
        assert!(case.test_results[0].passed());
        let generated = case.generated_data.clone().unwrap_or_default();
        assert_eq!(generated.actions_sequence.len(), 0);
        assert_eq!(generated.topic.as_deref(), Some("Orders"));
    }

    #[test]
    fn all_passed_rejects_errored_cases_and_metrics() {
        let errored_metric: TestRunResults = serde_json::from_value(json!({
            "status": "COMPLETED",
            "testCases": [{"testNumber": 1, "status": "COMPLETED", "testResults": [
                {"name": "topic_assertion", "metricScore": "PASS"},
                {"name": "output_validation", "status": "ERROR",
                 "errorCode": "SCORER_FAILED", "errorMessage": "timeout"}
            ]}]
        }))
        .unwrap_or_else(|error| panic!("results: {error}"));
        assert!(!errored_metric.all_passed());

        let errored_case: TestRunResults = serde_json::from_value(json!({
            "status": "COMPLETED",
            "testCases": [{"testNumber": 1, "status": "ERROR",
                           "errorMessage": "agent unavailable", "testResults": []}]
        }))
        .unwrap_or_else(|error| panic!("results: {error}"));
        assert!(!errored_case.all_passed());

        let adherence: TestRunResults = serde_json::from_value(json!({
            "status": "COMPLETED",
            "testCases": [{"testNumber": 1, "status": "COMPLETED", "testResults": [
                {"name": "instruction_adherence", "status": "COMPLETED", "metricScore": "LOW"}
            ]}]
        }))
        .unwrap_or_else(|error| panic!("results: {error}"));
        assert!(adherence.all_passed());
    }

    #[test]
    fn a_conversational_row_reads_cells_from_either_resource() {
        let status: ConversationalTestRow = serde_json::from_value(json!({
            "overallStatus": "IN_PROGRESS", "worksheetId": "w", "rowId": "r",
            "cellStatuses": [{"columnName": "Goal", "status": "COMPLETE"}]
        }))
        .unwrap_or_default();
        assert!(status.is_in_progress());
        assert_eq!(status.columns[0].column_name.as_deref(), Some("Goal"));

        let results: ConversationalTestRow = serde_json::from_value(json!({
            "overallStatus": "COMPLETE",
            "columns": [{"columnType": "EVALUATION", "displayContent": "PASS"}]
        }))
        .unwrap_or_default();
        assert!(!results.is_in_progress());
        assert_eq!(results.columns[0].display_content, Some(json!("PASS")));
    }

    #[test]
    fn a_conversational_request_serializes_with_extras() {
        let mut extra = Map::new();
        extra.insert("persona".to_owned(), json!("busy customer"));
        let request = ConversationalTestRequest {
            workbook_name: "Suite".to_owned(),
            agent_id: "0Xx000000000001AAA".to_owned(),
            evaluation_mode: Some("TEXT".to_owned()),
            description: None,
            test_case: ConversationalTestCase {
                number: 1,
                goal: "Return an order".to_owned(),
                inputs: vec![json!({"utterance": "I want to return my order"})],
                max_turns: Some(6),
                scorers: Vec::new(),
            },
            extra,
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap_or_default(),
            json!({
                "workbookName": "Suite",
                "agentId": "0Xx000000000001AAA",
                "evaluationMode": "TEXT",
                "testCase": {
                    "number": 1,
                    "goal": "Return an order",
                    "inputs": [{"utterance": "I want to return my order"}],
                    "maxTurns": 6
                },
                "persona": "busy customer"
            })
        );
    }
}
