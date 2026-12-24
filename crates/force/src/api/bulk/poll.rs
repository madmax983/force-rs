//! Waits for Bulk API 2.0 jobs. Ingest and query jobs share this code.

use crate::api::bulk::BulkPollPolicy;
use crate::api::bulk::query::BulkQueryJobInfo;
use crate::api::bulk::types::{JobInfo, JobState};
use crate::error::{HttpError, Result};
use std::future::Future;

/// The status of a job that Salesforce runs in the background.
pub trait JobStatus {
    /// What error messages call the job.
    const NAME: &'static str;

    fn state(&self) -> JobState;

    /// Why Salesforce failed the job.
    fn error_message(&self) -> Option<&str>;

    /// Returns whether the job is complete.
    ///
    /// # Errors
    ///
    /// Returns an error if the job failed or was aborted.
    fn check_complete(&self) -> Result<bool> {
        let (status_code, message) = match self.state() {
            JobState::JobComplete => return Ok(true),
            JobState::Open | JobState::UploadComplete | JobState::InProgress => return Ok(false),
            JobState::Failed => {
                let reason = self.error_message().map(str::trim);
                let message = match reason.filter(|reason| !reason.is_empty()) {
                    Some(reason) => format!("{} failed: {reason}", Self::NAME),
                    None => format!("{} failed during processing", Self::NAME),
                };
                (500, message)
            }
            JobState::Aborted => (400, format!("{} was aborted", Self::NAME)),
        };
        Err(HttpError::StatusError {
            status_code,
            message,
        }
        .into())
    }
}

impl JobStatus for JobInfo {
    const NAME: &'static str = "Job";

    fn state(&self) -> JobState {
        self.state
    }

    fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }
}

impl JobStatus for BulkQueryJobInfo {
    const NAME: &'static str = "Query job";

    fn state(&self) -> JobState {
        self.state
    }

    fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }
}

/// Calls `fetch` with backoff until the job is complete, and returns its last status.
///
/// # Errors
///
/// Returns an error if `fetch` fails, if the job failed or was aborted, or if it is
/// still running after the policy's last attempt.
pub async fn wait_until_complete<J, F, Fut>(policy: BulkPollPolicy, fetch: F) -> Result<J>
where
    J: JobStatus,
    F: Fn() -> Fut,
    Fut: Future<Output = Result<J>>,
{
    let mut attempt = 0;
    loop {
        let job = fetch().await?;
        if job.check_complete()? {
            return Ok(job);
        }
        if attempt >= policy.max_attempts {
            return Err(HttpError::Timeout {
                timeout_seconds: policy.timeout_seconds(),
            }
            .into());
        }
        tokio::time::sleep(policy.backoff_for_attempt(attempt)).await;
        attempt += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ForceError;
    use crate::test_utils::must::Must;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[derive(Debug)]
    struct FakeJob(JobState, Option<&'static str>);

    impl JobStatus for FakeJob {
        const NAME: &'static str = "Fake job";

        fn state(&self) -> JobState {
            self.0
        }

        fn error_message(&self) -> Option<&str> {
            self.1
        }
    }

    const POLICY: BulkPollPolicy =
        BulkPollPolicy::new(3, Duration::from_millis(1), Duration::from_millis(1));

    /// Waits on a job that reports `states` in order, then repeats the last one.
    async fn wait(states: &[JobState]) -> (Result<FakeJob>, usize) {
        let calls = AtomicUsize::new(0);
        let result = wait_until_complete(POLICY, || {
            let call = calls.fetch_add(1, Ordering::Relaxed);
            let state = states[call.min(states.len() - 1)];
            async move { Ok(FakeJob(state, None)) }
        })
        .await;
        (result, calls.into_inner())
    }

    #[test]
    fn only_a_complete_job_is_complete() {
        assert!(FakeJob(JobState::JobComplete, None).check_complete().must());
        for state in [
            JobState::Open,
            JobState::UploadComplete,
            JobState::InProgress,
        ] {
            assert!(!FakeJob(state, None).check_complete().must());
        }
    }

    #[test]
    fn a_failed_or_aborted_job_is_an_error_with_the_reason() {
        for (job, code, expected) in [
            (
                FakeJob(JobState::Failed, Some("InvalidBatch")),
                500,
                "Fake job failed: InvalidBatch",
            ),
            (
                FakeJob(JobState::Failed, Some(" ")),
                500,
                "Fake job failed during processing",
            ),
            (
                FakeJob(JobState::Failed, None),
                500,
                "Fake job failed during processing",
            ),
            (
                FakeJob(JobState::Aborted, None),
                400,
                "Fake job was aborted",
            ),
        ] {
            let Err(ForceError::Http(HttpError::StatusError {
                status_code,
                message,
            })) = job.check_complete()
            else {
                panic!("expected a status error for {job:?}");
            };
            assert_eq!((status_code, message.as_str()), (code, expected));
        }
    }

    #[tokio::test]
    async fn waits_through_every_running_state() {
        let (job, calls) = wait(&[
            JobState::UploadComplete,
            JobState::InProgress,
            JobState::JobComplete,
        ])
        .await;
        assert_eq!(job.must().state(), JobState::JobComplete);
        assert_eq!(calls, 3);
    }

    #[tokio::test]
    async fn stops_at_the_first_failure() {
        let (job, calls) = wait(&[JobState::InProgress, JobState::Failed]).await;
        assert!(job.is_err());
        assert_eq!(calls, 2);
    }

    #[tokio::test]
    async fn times_out_after_the_last_attempt() {
        let (job, calls) = wait(&[JobState::InProgress]).await;
        assert!(matches!(
            job,
            Err(ForceError::Http(HttpError::Timeout { .. }))
        ));
        assert_eq!(calls, 4, "the first check and three retries");
    }

    #[tokio::test]
    async fn a_failed_request_stops_the_wait() {
        let result: Result<FakeJob> = wait_until_complete(POLICY, || async {
            Err(ForceError::InvalidInput("no such job".to_string()))
        })
        .await;
        assert!(matches!(result, Err(ForceError::InvalidInput(_))));
    }
}
