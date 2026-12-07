//! [`MergeRunner`] on Amazon Athena.

use std::time::Duration;

use async_trait::async_trait;
use aws_sdk_athena::Client;
use aws_sdk_athena::error::DisplayErrorContext;
use aws_sdk_athena::types::{QueryExecutionContext, QueryExecutionState, ResultConfiguration};

use super::merge::{MergeRunner, MergeTarget};
use crate::config::LakeConfig;
use crate::error::{LakeError, Result};

/// Runs `MERGE` statements on Amazon Athena and waits for each to finish.
///
/// Athena reaches S3 Tables through the `s3tablescatalog/<bucket>` catalog,
/// with the namespace as the database. The workgroup must allow DML on S3
/// Tables (no SSE-KMS/CSE-KMS result encryption, no Requester Pays).
#[derive(Debug, Clone)]
pub struct AthenaMergeRunner {
    client: Client,
    target: MergeTarget,
    workgroup: Option<String>,
    output_location: Option<String>,
    poll_interval: Duration,
    timeout: Duration,
}

impl AthenaMergeRunner {
    /// A runner on `client` for the tables in `target`. Polls every second and
    /// gives up after 30 minutes.
    #[must_use]
    pub fn new(client: Client, target: MergeTarget) -> Self {
        Self {
            client,
            target,
            workgroup: None,
            output_location: None,
            poll_interval: Duration::from_secs(1),
            timeout: Duration::from_mins(30),
        }
    }

    /// A runner for the tables of `config`: the catalog is
    /// `s3tablescatalog/<bucket>` from the table-bucket ARN, the database is
    /// the namespace, and AWS credentials come from the environment.
    ///
    /// # Errors
    ///
    /// Returns [`LakeError::Config`] if the table-bucket ARN has no bucket name.
    pub async fn from_config(config: &LakeConfig) -> Result<Self> {
        let target = merge_target(config)?;
        let shared = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new(config.region().to_owned()))
            .load()
            .await;
        Ok(Self::new(Client::new(&shared), target))
    }

    /// Runs queries in this Athena workgroup instead of `primary`.
    #[must_use]
    pub fn workgroup(mut self, workgroup: impl Into<String>) -> Self {
        self.workgroup = Some(workgroup.into());
        self
    }

    /// Writes query results under this S3 location. Needed when the workgroup
    /// sets none.
    #[must_use]
    pub fn output_location(mut self, location: impl Into<String>) -> Self {
        self.output_location = Some(location.into());
        self
    }

    /// How often to check a running query.
    #[must_use]
    pub const fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// How long a query may run before the runner stops it and fails.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The catalog and database the runner's statements use.
    #[must_use]
    pub const fn target(&self) -> &MergeTarget {
        &self.target
    }

    async fn state(&self, id: &str) -> Result<(QueryExecutionState, String)> {
        let out = self
            .client
            .get_query_execution()
            .query_execution_id(id)
            .send()
            .await
            .map_err(|e| LakeError::merge(format!("{}", DisplayErrorContext(e))))?;
        let status = out.query_execution().and_then(|q| q.status());
        let state = status
            .and_then(|s| s.state())
            .cloned()
            .ok_or_else(|| LakeError::merge(format!("Athena query {id} has no state")))?;
        let reason = status
            .and_then(|s| {
                s.athena_error()
                    .and_then(|e| e.error_message())
                    .or_else(|| s.state_change_reason())
            })
            .unwrap_or_default()
            .to_owned();
        Ok((state, reason))
    }
}

/// `s3tablescatalog/<bucket>` and the namespace of `config`.
///
/// # Errors
///
/// Returns [`LakeError::Config`] if the table-bucket ARN has no
/// `bucket/<name>` part.
pub fn merge_target(config: &LakeConfig) -> Result<MergeTarget> {
    let bucket = config
        .table_bucket_arn()
        .rsplit_once(":bucket/")
        .map(|(_, name)| name)
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .ok_or_else(|| {
            LakeError::config(format!(
                "table bucket ARN {} has no bucket name",
                config.table_bucket_arn()
            ))
        })?;
    Ok(MergeTarget {
        catalog: format!("s3tablescatalog/{bucket}"),
        database: config.namespace().to_owned(),
    })
}

#[async_trait]
impl MergeRunner for AthenaMergeRunner {
    async fn run(&self, sql: &str) -> Result<()> {
        let context = QueryExecutionContext::builder()
            .catalog(&self.target.catalog)
            .database(&self.target.database)
            .build();
        let mut request = self
            .client
            .start_query_execution()
            .query_string(sql)
            .query_execution_context(context);
        if let Some(workgroup) = &self.workgroup {
            request = request.work_group(workgroup);
        }
        if let Some(location) = &self.output_location {
            request = request.result_configuration(
                ResultConfiguration::builder()
                    .output_location(location)
                    .build(),
            );
        }
        let started = request
            .send()
            .await
            .map_err(|e| LakeError::merge(format!("{}", DisplayErrorContext(e))))?;
        let id = started
            .query_execution_id()
            .ok_or_else(|| LakeError::merge("Athena returned no query execution ID"))?
            .to_owned();

        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let (state, reason) = self.state(&id).await?;
            match state {
                QueryExecutionState::Succeeded => return Ok(()),
                QueryExecutionState::Failed | QueryExecutionState::Cancelled => {
                    return Err(LakeError::merge(format!(
                        "Athena query {id} {}: {reason}",
                        state.as_str().to_lowercase()
                    )));
                }
                _ => {}
            }
            if tokio::time::Instant::now() + self.poll_interval > deadline {
                // Best effort: the query may finish anyway, which is safe
                // because a batch merge can run again.
                let _ = self
                    .client
                    .stop_query_execution()
                    .query_execution_id(&id)
                    .send()
                    .await;
                return Err(LakeError::merge(format!(
                    "Athena query {id} did not finish within {:?}",
                    self.timeout
                )));
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }
}
