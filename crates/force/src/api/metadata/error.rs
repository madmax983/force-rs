//! Metadata API job errors.

use super::types::{AsyncProcessId, DeployResult, RetrieveResult};
use std::fmt::{self, Write as _};
use std::time::Duration;

/// How many component or test failures the `Display` text lists.
const SHOWN: usize = 5;

/// A Metadata API job that ended badly. Carried by
/// [`ForceError::Metadata`](crate::error::ForceError::Metadata).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataError {
    /// The deployment finished without success. The result holds every
    /// component failure and Apex test failure.
    DeployFailed(Box<DeployResult>),
    /// The retrieve failed.
    RetrieveFailed(Box<RetrieveResult>),
    /// Polling stopped at the policy timeout. The job is still running on
    /// Salesforce; poll it again with its `id`.
    Timeout {
        /// The job ID.
        id: AsyncProcessId,
        /// How long polling ran.
        waited: Duration,
    },
}

impl MetadataError {
    /// The deployment result, for [`DeployFailed`](Self::DeployFailed).
    #[must_use]
    pub fn deploy_result(&self) -> Option<&DeployResult> {
        match self {
            Self::DeployFailed(r) => Some(r),
            _ => None,
        }
    }
}

fn deploy_summary(r: &DeployResult) -> String {
    let mut s = format!("deployment {} ended {:?}", r.id, r.status);
    if let Some(msg) = &r.error_message {
        let _ = write!(s, ": {msg}");
    }
    let failures = &r.details.component_failures;
    if !failures.is_empty() {
        let _ = write!(s, "; {} component failure(s):", failures.len());
        for f in failures.iter().take(SHOWN) {
            let name = f.full_name.as_deref().unwrap_or("?");
            let file = f.file_name.as_deref().unwrap_or("?");
            let _ = write!(s, " [{name} ({file}");
            if let Some(line) = f.line_number {
                let _ = write!(s, ":{line}");
            }
            let _ = write!(s, "): {}]", f.problem.as_deref().unwrap_or("no message"));
        }
        if failures.len() > SHOWN {
            let _ = write!(s, " and {} more", failures.len() - SHOWN);
        }
    }
    if let Some(tests) = &r.details.run_test_result {
        if !tests.failures.is_empty() {
            let _ = write!(s, "; {} test failure(s):", tests.failures.len());
            for t in tests.failures.iter().take(SHOWN) {
                let _ = write!(
                    s,
                    " [{}.{}: {}]",
                    t.name.as_deref().unwrap_or("?"),
                    t.method_name.as_deref().unwrap_or("?"),
                    t.message.as_deref().unwrap_or("no message")
                );
            }
            if tests.failures.len() > SHOWN {
                let _ = write!(s, " and {} more", tests.failures.len() - SHOWN);
            }
        }
    }
    s
}

impl fmt::Display for MetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeployFailed(r) => f.write_str(&deploy_summary(r)),
            Self::RetrieveFailed(r) => write!(
                f,
                "retrieve {} failed: {}{}",
                r.id,
                r.error_status_code
                    .as_deref()
                    .map_or_else(String::new, |c| format!("[{c}] ")),
                r.error_message.as_deref().unwrap_or("no message")
            ),
            Self::Timeout { id, waited } => write!(
                f,
                "job {id} still running after {}s; poll it again with its ID",
                waited.as_secs()
            ),
        }
    }
}

impl std::error::Error for MetadataError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::metadata::types::{
        DeployDetails, DeployMessage, DeployStatus, RetrieveStatus, RunTestFailure, RunTestsResult,
    };
    use crate::test_utils::must::Must;

    fn failed(n: usize) -> DeployResult {
        DeployResult {
            id: "0Af000000000001".into(),
            status: DeployStatus::Failed,
            done: true,
            success: false,
            check_only: false,
            number_components_total: 0,
            number_components_deployed: 0,
            number_component_errors: 0,
            number_tests_total: 0,
            number_tests_completed: 0,
            number_test_errors: 0,
            error_message: Some("boom".into()),
            error_status_code: None,
            state_detail: None,
            details: DeployDetails {
                component_failures: (0..n)
                    .map(|i| DeployMessage {
                        full_name: Some(format!("C{i}")),
                        file_name: Some(format!("classes/C{i}.cls")),
                        line_number: Some(3),
                        problem: Some("bad".into()),
                        ..DeployMessage::default()
                    })
                    .collect(),
                component_successes: vec![],
                run_test_result: Some(RunTestsResult {
                    failures: vec![RunTestFailure {
                        name: Some("T".into()),
                        method_name: Some("m".into()),
                        message: Some("assert".into()),
                        stack_trace: None,
                    }],
                    ..RunTestsResult::default()
                }),
            },
        }
    }

    #[test]
    fn deploy_failed_display_lists_failures_and_caps() {
        let e = MetadataError::DeployFailed(Box::new(failed(7)));
        let s = e.to_string();
        assert!(s.contains("ended Failed: boom"), "{s}");
        assert!(s.contains("7 component failure(s)"), "{s}");
        assert!(s.contains("[C0 (classes/C0.cls:3): bad]"), "{s}");
        assert!(!s.contains("C5 ("), "{s}");
        assert!(s.contains("and 2 more"), "{s}");
        assert!(s.contains("1 test failure(s): [T.m: assert]"), "{s}");
        assert!(e.deploy_result().is_some());
    }

    #[test]
    fn other_variants_display() {
        let r = RetrieveResult {
            id: "09S".into(),
            status: RetrieveStatus::Failed,
            done: true,
            success: false,
            error_message: Some("nope".into()),
            error_status_code: Some("INVALID_CROSS_REFERENCE_KEY".into()),
            file_properties: vec![],
            messages: vec![],
            zip_file: None,
        };
        let e = MetadataError::RetrieveFailed(Box::new(r));
        assert_eq!(
            e.to_string(),
            "retrieve 09S failed: [INVALID_CROSS_REFERENCE_KEY] nope"
        );
        assert!(e.deploy_result().is_none());
        let t = MetadataError::Timeout {
            id: AsyncProcessId::new("0Af000000000001").must(),
            waited: Duration::from_secs(90),
        };
        assert!(
            t.to_string()
                .contains("0Af000000000001 still running after 90s")
        );
    }
}
