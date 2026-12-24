//! Smart Ingest - High-level streaming bulk ingest.
//!
//! This module provides the `SmartIngest` utility for uploading datasets to
//! Salesforce Bulk API 2.0 from async streams.

use super::BulkHandler;
use crate::api::SObject;
use crate::api::bulk::BulkPollPolicy;
use crate::api::bulk::csv;
use crate::api::bulk::poll::wait_until_complete;
use crate::api::bulk::record_rows::Columns;
use crate::api::bulk::types::{
    CreateJobRequest, JobInfo, JobOperation, JobState, UpdateJobRequest,
};
use crate::error::{ForceError, Result};
use crate::types::SalesforceId;
use futures::{Stream, StreamExt};
use serde::Serialize;

/// Default maximum CSV upload payload size per Bulk API 2.0 ingest job.
///
/// Salesforce accepts up to 150 MB after base64 conversion; keeping the raw CSV
/// payload at 100 MB leaves room for that expansion.
pub const DEFAULT_MAX_UPLOAD_BYTES: usize = 100_000_000;

/// Result of a `SmartIngest` operation.
#[derive(Debug, Clone)]
pub struct SmartIngestResult {
    /// Completed Bulk API 2.0 ingest jobs created for the stream.
    pub jobs: Vec<JobInfo>,
}

impl SmartIngestResult {
    /// Returns the number of Bulk API 2.0 jobs used.
    #[must_use]
    pub fn job_count(&self) -> usize {
        self.jobs.len()
    }

    /// Returns the total records processed across all jobs.
    #[must_use]
    pub fn total_records_processed(&self) -> i64 {
        self.jobs
            .iter()
            .map(|job| job.number_records_processed.unwrap_or(0))
            .sum()
    }

    /// Returns the total records failed across all jobs.
    #[must_use]
    pub fn total_records_failed(&self) -> i64 {
        self.jobs
            .iter()
            .map(|job| job.number_records_failed.unwrap_or(0))
            .sum()
    }

    /// Returns the total Salesforce-reported processing time across all jobs.
    #[must_use]
    pub fn total_processing_time(&self) -> i64 {
        self.jobs
            .iter()
            .map(|job| job.total_processing_time.unwrap_or(0))
            .sum()
    }
}

/// A load that stopped after Salesforce had accepted at least one job.
///
/// The records in those jobs are saved, or may be. Check them before you run the
/// stream again.
#[derive(Debug, thiserror::Error)]
#[error("{source}{context}", context = self.context())]
#[non_exhaustive]
pub struct SmartIngestError {
    /// The jobs that finished before the load stopped.
    pub finished: Vec<JobInfo>,
    /// The job that was handed to Salesforce but did not finish, if there is one. Some of
    /// its records may be saved, and it may still be running.
    pub unfinished: Option<SalesforceId>,
    /// Why the load stopped.
    pub source: Box<ForceError>,
}

impl SmartIngestError {
    fn context(&self) -> String {
        let count = self.finished.len();
        let jobs = if count == 1 { "job" } else { "jobs" };
        let unfinished = self
            .unfinished
            .as_ref()
            .map(|id| format!("; job {id} did not finish"));
        format!(
            " ({count} {jobs} finished{})",
            unfinished.unwrap_or_default()
        )
    }
}

/// How far a load has come.
#[derive(Debug, Default)]
struct Progress {
    finished: Vec<JobInfo>,
    /// The job that takes records. Nothing of it is saved yet.
    open: Option<SalesforceId>,
    /// The upload for `open`.
    csv: Vec<u8>,
    /// The job that Salesforce is working on.
    submitted: Option<SalesforceId>,
}

/// A high-level, streaming ingestion utility for Salesforce Bulk API 2.0.
///
/// `SmartIngest` orchestrates the lifecycle of one or more bulk ingest jobs:
/// 1. Creates a job as records arrive.
/// 2. Streams records from an async iterator.
/// 3. Buffers records while streaming them into byte-limited CSV payloads.
/// 4. Uploads the CSV once, as required by Bulk API 2.0 ingest jobs.
/// 5. Closes and polls each job.
/// 6. Starts another job when the next record would exceed the upload limit.
#[derive(Debug)]
pub struct SmartIngest<'a, A: crate::auth::Authenticator> {
    handler: &'a BulkHandler<A>,
    object: String,
    operation: JobOperation,
    external_id_field: Option<String>,
    batch_size: usize,
    max_upload_bytes: usize,
    poll_policy: BulkPollPolicy,
}

impl<'a, A: crate::auth::Authenticator> SmartIngest<'a, A> {
    /// Creates a new SmartIngest builder.
    ///
    /// # Arguments
    ///
    /// * `handler` - The BulkHandler instance.
    /// * `object` - The SObject type (e.g., "Account").
    /// * `operation` - The operation to perform (Insert, Update, etc.).
    #[must_use]
    pub fn new(
        handler: &'a BulkHandler<A>,
        object: impl Into<String>,
        operation: JobOperation,
    ) -> Self {
        Self {
            handler,
            object: object.into(),
            operation,
            external_id_field: None,
            batch_size: 10_000,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            poll_policy: BulkPollPolicy::default(),
        }
    }

    /// Sets the external ID field for upsert operations.
    #[must_use]
    pub fn external_id_field(mut self, field: impl Into<String>) -> Self {
        self.external_id_field = Some(field.into());
        self
    }

    /// Sets the batch size (number of records per chunk).
    ///
    /// Defaults to 10,000.
    #[must_use]
    pub fn batch_size(mut self, size: usize) -> Self {
        self.batch_size = size;
        self
    }

    /// Sets the maximum raw CSV payload size uploaded to one Bulk API 2.0 job.
    ///
    /// Defaults to 100 MB, which leaves room for Salesforce's base64 conversion
    /// before the documented 150 MB post-conversion limit.
    #[must_use]
    pub fn max_upload_bytes(mut self, size: usize) -> Self {
        self.max_upload_bytes = size;
        self
    }

    /// How long to wait for each job.
    #[must_use]
    pub fn poll_policy(mut self, policy: BulkPollPolicy) -> Self {
        self.poll_policy = policy;
        self
    }

    /// Loads a stream of [`SObject`] structs.
    ///
    /// Unlike [`execute_stream`](Self::execute_stream), it knows which fields can be
    /// written: `read_only` fields and parents stay out of the CSV, lookups become
    /// `Account.Erp_Id__c` columns, and updates leave out `create_only` fields. Every row
    /// has the same columns. A `None` leaves the org's value alone.
    ///
    /// For a slice of records, [`ForceClient::save`](crate::client::ForceClient::save)
    /// also reports which records failed.
    ///
    /// ```no_run
    /// # use force::api::SObject;
    /// # use force::api::bulk::JobOperation;
    /// # async fn example<A: force::auth::Authenticator, Account>(
    /// #     client: &force::client::ForceClient<A>,
    /// #     accounts: Vec<Account>,
    /// # ) -> force::error::Result<()>
    /// # where Account: SObject + serde::Serialize + Send + Sync {
    /// let bulk = client.bulk();
    /// let result = bulk
    ///     .smart_ingest("Account", JobOperation::Upsert)
    ///     .external_id_field("Erp_Id__c")
    ///     .execute_records(futures::stream::iter(accounts))
    ///     .await?;
    /// println!("{} failed", result.total_records_failed());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// The same as [`execute_stream`](Self::execute_stream). It also returns
    /// [`ForceError::InvalidInput`] if the struct is for another object, cannot write the
    /// external ID field, or holds a value that a CSV file cannot carry.
    pub async fn execute_records<S, T>(self, stream: S) -> Result<SmartIngestResult>
    where
        S: Stream<Item = T> + Unpin + Send,
        T: SObject + Serialize + Send + Sync,
    {
        self.validate()?;
        if !self.object.eq_ignore_ascii_case(T::NAME) {
            return Err(ForceError::InvalidInput(format!(
                "the records are {} records, but the load is for {}",
                T::NAME,
                self.object
            )));
        }
        let columns = Columns::new::<T>(self.operation, self.external_id_field.as_deref())?;
        self.process_stream(stream.map(|record| columns.row(&record)))
            .await
    }

    /// Executes ingest using the provided stream of records.
    ///
    /// This method consumes the stream, buffers records into CSV, and creates
    /// additional Bulk API 2.0 jobs whenever adding the next record would exceed
    /// `max_upload_bytes`.
    ///
    /// # Arguments
    ///
    /// * `stream` - An async stream of serializable records.
    ///
    /// # Returns
    ///
    /// A `SmartIngestResult` containing every completed job.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`]
    /// for `JobOperation::Refresh`, because a split refresh loses data.
    /// Returns [`ForceError::SmartIngest`] if it stops after Salesforce accepted a job:
    /// the error holds the finished jobs.
    pub async fn execute_stream<S, T>(self, stream: S) -> Result<SmartIngestResult>
    where
        S: Stream<Item = T> + Unpin + Send,
        T: Serialize + Send + Sync,
    {
        self.validate()?;
        self.process_stream(stream.map(Ok)).await
    }

    fn validate(&self) -> Result<()> {
        // SmartIngest can split the input into many jobs. Each refresh job
        // replaces the whole data set, so only the last chunk would stay.
        if self.operation == JobOperation::Refresh {
            return Err(ForceError::InvalidInput(
                "SmartIngest does not support refresh: each job replaces the data set. \
                 Use one IngestJob instead"
                    .to_string(),
            ));
        }

        if self.batch_size == 0 {
            return Err(ForceError::InvalidInput(
                "Batch size must be greater than 0".to_string(),
            ));
        }

        if self.max_upload_bytes == 0 {
            return Err(ForceError::InvalidInput(
                "Max upload bytes must be greater than 0".to_string(),
            ));
        }
        Ok(())
    }

    async fn create_job_internal(&self) -> Result<SalesforceId> {
        let create_request = CreateJobRequest {
            object: self.object.clone(),
            operation: self.operation,
            content_type: None, // Defaults to CSV
            external_id_field_name: self.external_id_field.clone(),
            line_ending: None,
            column_delimiter: None,
        };

        let job_info = self.handler.create_job(create_request).await?;
        Ok(job_info.id)
    }

    async fn process_stream<S, T>(&self, stream: S) -> Result<SmartIngestResult>
    where
        S: Stream<Item = Result<T>> + Unpin + Send,
        T: Serialize + Send + Sync,
    {
        let mut progress = Progress::default();
        let Err(source) = self.run(stream, &mut progress).await else {
            return Ok(SmartIngestResult {
                jobs: progress.finished,
            });
        };
        if let Some(job_id) = &progress.open {
            self.abort_job_best_effort(job_id).await;
        }
        if progress.finished.is_empty() && progress.submitted.is_none() {
            return Err(source);
        }
        Err(ForceError::SmartIngest(SmartIngestError {
            finished: progress.finished,
            unfinished: progress.submitted,
            source: Box::new(source),
        }))
    }

    async fn run<S, T>(&self, mut stream: S, progress: &mut Progress) -> Result<()>
    where
        S: Stream<Item = Result<T>> + Unpin + Send,
        T: Serialize + Send + Sync,
    {
        // Cap initial allocation to avoid panic/OOM on huge batch_size
        let capacity = std::cmp::min(self.batch_size, 10_000);
        let mut buffer = Vec::with_capacity(capacity);
        while let Some(record) = stream.next().await {
            buffer.push(record?);
            if buffer.len() >= self.batch_size {
                self.append_records(&buffer, progress).await?;
                buffer.clear();
            }
        }
        self.append_records(&buffer, progress).await?;
        if progress.open.is_none() {
            progress.open = Some(self.create_job_internal().await?);
        }
        self.finish_job(progress).await
    }

    async fn append_records<T>(&self, records: &[T], progress: &mut Progress) -> Result<()>
    where
        T: Serialize + Sync,
    {
        for record in records {
            // The header is written once for each job, not cached across jobs: T's
            // Serialize impl can emit other columns for another value (for example with
            // #[serde(skip_serializing_if = "Option::is_none")]).
            if progress.open.is_some() {
                let row = csv::serialize_row_only(record)?;
                if progress.csv.len() + row.len() <= self.max_upload_bytes {
                    progress.csv.extend_from_slice(&row);
                    continue;
                }
            }
            // This record starts a job. Check that it fits before the previous job runs.
            let first = self.serialize_first_record(record)?;
            if progress.open.is_some() {
                self.finish_job(progress).await?;
            }
            progress.open = Some(self.create_job_internal().await?);
            progress.csv = first;
        }
        Ok(())
    }

    async fn close_job_internal(&self, job_id: &SalesforceId) -> Result<()> {
        let update_request = UpdateJobRequest {
            state: JobState::UploadComplete,
        };
        self.handler.update_job(job_id, update_request).await?;
        Ok(())
    }

    /// The header and the row of a job's first record.
    fn serialize_first_record<T>(&self, record: &T) -> Result<Vec<u8>>
    where
        T: Serialize + Sync,
    {
        let mut bytes = Vec::new();
        csv::serialize_to_csv_with_options(std::slice::from_ref(record), &mut bytes, true)?;
        if bytes.len() > self.max_upload_bytes {
            return Err(ForceError::InvalidInput(format!(
                "Serialized record is {} bytes with CSV headers, exceeding max_upload_bytes ({})",
                bytes.len(),
                self.max_upload_bytes
            )));
        }
        Ok(bytes)
    }

    /// Uploads and closes the open job, and waits for its result.
    async fn finish_job(&self, progress: &mut Progress) -> Result<()> {
        let Some(job_id) = progress.open.clone() else {
            return Ok(());
        };
        let csv_data = std::mem::take(&mut progress.csv);
        if !csv_data.is_empty() {
            self.upload_csv(&job_id, csv_data).await?;
        }
        // From here on Salesforce may process the job, so it is not aborted.
        progress.submitted = progress.open.take();
        self.close_job_internal(&job_id).await?;
        let job = wait_until_complete(self.poll_policy, || self.handler.get_job(&job_id)).await?;
        progress.submitted = None;
        progress.finished.push(job);
        Ok(())
    }

    async fn abort_job_best_effort(&self, job_id: &SalesforceId) {
        let abort_req = UpdateJobRequest {
            state: JobState::Aborted,
        };
        let _ = self.handler.update_job(job_id, abort_req).await;
    }

    async fn upload_csv(&self, job_id: &SalesforceId, csv_data: Vec<u8>) -> Result<()> {
        let url = self
            .handler
            .inner
            .resolve_url(&format!("jobs/ingest/{}/batches", job_id))
            .await?;

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "Content-Type",
            reqwest::header::HeaderValue::from_static("text/csv"),
        );

        let request = self
            .handler
            .inner
            .put(&url)
            .headers(headers)
            .body(csv_data)
            .build()
            .map_err(crate::error::HttpError::from)?;

        self.handler
            .inner
            .execute_and_check_success(request, "Batch upload failed")
            .await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::SmartIngest;
    use crate::api::bulk::types::{JobOperation, JobState};
    use crate::client::{ForceClient, builder};
    use crate::error::ForceError;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::{Must, MustMsg};
    use crate::types::SalesforceId;
    use serde::Serialize;
    use wiremock::matchers::{body_string, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn create_test_client(mock_server_url: String) -> ForceClient<MockAuthenticator> {
        let auth = MockAuthenticator::new("test_token", &mock_server_url);
        builder()
            .authenticate(auth)
            .build()
            .await
            .must_msg("failed to create test client")
    }

    #[derive(Serialize, Clone)]
    struct TestRecord {
        id: String,
        name: String,
    }

    async fn mount_completed_ingest_job(
        mock_server: &MockServer,
        job_id: &str,
        expected_csv: &str,
        records_processed: i64,
    ) {
        Mock::given(method("PUT"))
            .and(path(format!(
                "/services/data/v68.0/jobs/ingest/{job_id}/batches"
            )))
            .and(body_string(expected_csv.to_string()))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(mock_server)
            .await;

        Mock::given(method("PATCH"))
            .and(path(format!("/services/data/v68.0/jobs/ingest/{job_id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": job_id,
                "state": "UploadComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path(format!("/services/data/v68.0/jobs/ingest/{job_id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": job_id,
                "state": "JobComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA",
                "numberRecordsProcessed": records_processed,
                "numberRecordsFailed": 0
            })))
            .expect(1)
            .mount(mock_server)
            .await;
    }

    #[tokio::test]
    async fn test_smart_ingest_single_batch() {
        let mock_server = MockServer::start().await;

        // Mock: Create Job
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Open",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Upload Batch (Expecting Headers)
        Mock::given(method("PUT"))
            .and(path(
                "/services/data/v68.0/jobs/ingest/750000000000001/batches",
            ))
            .and(header("content-type", "text/csv"))
            .and(body_string("id,name\n001,Test\n"))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Close Job
        Mock::given(method("PATCH"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "UploadComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Poll (Complete)
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "JobComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA",
                "numberRecordsProcessed": 1,
                "numberRecordsFailed": 0
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![TestRecord {
            id: "001".to_string(),
            name: "Test".to_string(),
        }];
        let stream = futures::stream::iter(records);

        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .execute_stream(stream)
            .await;

        assert!(result.is_ok());
        let result = result.must();
        let info = &result.jobs[0];
        assert_eq!(info.id.as_str(), "750000000000001");
        assert_eq!(info.state, JobState::JobComplete);
        assert_eq!(info.number_records_processed, Some(1));
        assert_eq!(result.job_count(), 1);
        assert_eq!(result.total_records_processed(), 1);
    }

    #[tokio::test]
    async fn test_smart_ingest_rejects_refresh_without_request() {
        // Regression: SmartIngest splits uploads into many jobs, and each
        // refresh job replaces the whole data set. Only the last chunk would stay.
        let mock_server = MockServer::start().await;
        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();
        let records = vec![TestRecord {
            id: "001".to_string(),
            name: "Test".to_string(),
        }];

        let result = SmartIngest::new(&handler, "MyMarketingObject", JobOperation::Refresh)
            .execute_stream(futures::stream::iter(records))
            .await;

        assert!(matches!(result, Err(ForceError::InvalidInput(_))));
        assert_eq!(mock_server.received_requests().await.must().len(), 0);
    }

    #[tokio::test]
    async fn test_smart_ingest_multi_batch() {
        let mock_server = MockServer::start().await;

        // Mock: Create Job
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Open",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Bulk API 2.0 accepts exactly one CSV upload per ingest job. A tiny
        // batch size only controls local buffering; it must not create
        // multiple PUTs against the same job.
        Mock::given(method("PUT"))
            .and(path(
                "/services/data/v68.0/jobs/ingest/750000000000001/batches",
            ))
            .and(body_string("id,name\n001,Test1\n002,Test2\n"))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Close Job
        Mock::given(method("PATCH"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "UploadComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Poll (Complete)
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "JobComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![
            TestRecord {
                id: "001".to_string(),
                name: "Test1".to_string(),
            },
            TestRecord {
                id: "002".to_string(),
                name: "Test2".to_string(),
            },
        ];
        let stream = futures::stream::iter(records);

        // Force batch size 1 to trigger multi-batch
        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .batch_size(1)
            .execute_stream(stream)
            .await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_smart_ingest_splits_across_jobs_when_upload_limit_is_reached() {
        let mock_server = MockServer::start().await;

        let create_job_call_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let create_job_call_count_for_mock = std::sync::Arc::clone(&create_job_call_count);

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(move |_: &wiremock::Request| {
                let call_index = create_job_call_count_for_mock
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let id = match call_index {
                    0 => "750000000000001",
                    1 => "750000000000002",
                    _ => "UNEXPECTED_750000000000001",
                };

                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": id,
                    "state": "Open",
                    "operation": "insert",
                    "object": "Account",
                    "createdDate": "2024-01-01T00:00:00.000Z",
                    "createdById": "005xx0000000001AAA"
                }))
            })
            .expect(2)
            .mount(&mock_server)
            .await;

        mount_completed_ingest_job(&mock_server, "750000000000001", "id,name\n001,First\n", 1)
            .await;
        mount_completed_ingest_job(&mock_server, "750000000000002", "id,name\n002,Second\n", 1)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![
            TestRecord {
                id: "001".to_string(),
                name: "First".to_string(),
            },
            TestRecord {
                id: "002".to_string(),
                name: "Second".to_string(),
            },
        ];
        let stream = futures::stream::iter(records);

        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .max_upload_bytes(20)
            .execute_stream(stream)
            .await
            .must();

        assert_eq!(result.jobs.len(), 2);
        assert_eq!(result.jobs[0].id.as_str(), "750000000000001");
        assert_eq!(result.jobs[1].id.as_str(), "750000000000002");
        assert_eq!(result.total_records_processed(), 2);
        assert_eq!(result.total_records_failed(), 0);
    }

    #[tokio::test]
    async fn test_smart_ingest_recomputes_header_when_shape_changes_across_job_rotation() {
        // Regression test: the cached-header optimization must not reuse a
        // stale header across a job rotation when T's Serialize impl emits a
        // different column set per value (skip_serializing_if). The record
        // that starts job 2 (phone: None) has one fewer column than the
        // record that started job 1 (phone: Some(..)); job 2's uploaded body
        // must use ITS OWN header, not job 1's.
        #[derive(Serialize, Clone)]
        struct VariableShapeRecord {
            id: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            phone: Option<String>,
            name: String,
        }

        let mock_server = MockServer::start().await;

        let create_job_call_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let create_job_call_count_for_mock = std::sync::Arc::clone(&create_job_call_count);

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(move |_: &wiremock::Request| {
                let call_index = create_job_call_count_for_mock
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let id = match call_index {
                    0 => "750000000000001",
                    1 => "750000000000002",
                    _ => "UNEXPECTED_750000000000001",
                };

                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": id,
                    "state": "Open",
                    "operation": "insert",
                    "object": "Account",
                    "createdDate": "2024-01-01T00:00:00.000Z",
                    "createdById": "005xx0000000001AAA"
                }))
            })
            .expect(2)
            .mount(&mock_server)
            .await;

        // job 1: header includes `phone` (record 1 has Some(..)).
        mount_completed_ingest_job(
            &mock_server,
            "750000000000001",
            "id,phone,name\n001,5550100,First\n",
            1,
        )
        .await;
        // job 2: header must NOT include `phone` -- record 2 has None, so
        // skip_serializing_if drops the column entirely for this record.
        mount_completed_ingest_job(&mock_server, "750000000000002", "id,name\n002,Second\n", 1)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![
            VariableShapeRecord {
                id: "001".to_string(),
                phone: Some("5550100".to_string()),
                name: "First".to_string(),
            },
            VariableShapeRecord {
                id: "002".to_string(),
                phone: None,
                name: "Second".to_string(),
            },
        ];
        let stream = futures::stream::iter(records);

        // 32 bytes holds job 1's full header+row (id,phone,name\n +
        // 001,5550100,First\n) but not job 1's content plus record 2's row,
        // forcing rotation before record 2 is written.
        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .max_upload_bytes(35)
            .execute_stream(stream)
            .await
            .must();

        assert_eq!(result.jobs.len(), 2);
        assert_eq!(result.jobs[0].id.as_str(), "750000000000001");
        assert_eq!(result.jobs[1].id.as_str(), "750000000000002");
    }

    #[tokio::test]
    async fn test_smart_ingest_aborts_open_job_when_next_record_exceeds_upload_limit() {
        let mock_server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Open",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("PATCH"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .and(body_string(r#"{"state":"Aborted"}"#))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Aborted",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![
            TestRecord {
                id: "001".to_string(),
                name: "Ok".to_string(),
            },
            TestRecord {
                id: "002".to_string(),
                name: "This row is too large for the configured limit".to_string(),
            },
        ];
        let stream = futures::stream::iter(records);

        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .max_upload_bytes(21)
            .execute_stream(stream)
            .await;

        let Err(ForceError::InvalidInput(message)) = result else {
            panic!("Expected InvalidInput, got {:?}", result);
        };
        assert!(message.contains("exceeding max_upload_bytes"));
    }

    #[tokio::test]
    async fn test_smart_ingest_create_job_failure() {
        let mock_server = MockServer::start().await;

        // Mock: Create Job (Failure)
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(serde_json::json!([{
                    "message": "Bad Request",
                    "errorCode": "INVALID_JOB"
                }])),
            )
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![TestRecord {
            id: "001".to_string(),
            name: "Test".to_string(),
        }];
        let stream = futures::stream::iter(records);

        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .execute_stream(stream)
            .await;

        let Err(ForceError::Http(crate::error::HttpError::StatusError {
            status_code,
            message,
        })) = result
        else {
            panic!("Expected StatusError, got {:?}", result);
        };
        assert_eq!(status_code, 400);
        assert!(
            message.contains("Bad Request"),
            "Actual message: {}",
            message
        );
    }

    #[tokio::test]
    async fn test_smart_ingest_upload_batch_failure_triggers_abort() {
        let mock_server = MockServer::start().await;

        // Mock: Create Job (Success)
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Open",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Upload Batch (Failure)
        Mock::given(method("PUT"))
            .and(path(
                "/services/data/v68.0/jobs/ingest/750000000000001/batches",
            ))
            .respond_with(
                ResponseTemplate::new(500).set_body_json(serde_json::json!([{
                    "errorCode": "SERVER_ERROR",
                    "message": "Upload failed"
                }])),
            )
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Abort Job (Critical Check)
        Mock::given(method("PATCH"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .and(body_string(r#"{"state":"Aborted"}"#))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Aborted"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![TestRecord {
            id: "001".to_string(),
            name: "Test".to_string(),
        }];
        let stream = futures::stream::iter(records);

        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .execute_stream(stream)
            .await;

        let Err(ForceError::Http(crate::error::HttpError::StatusError {
            status_code,
            message,
        })) = result
        else {
            panic!("Expected StatusError, got {:?}", result);
        };
        assert_eq!(status_code, 500);
        assert!(
            message.contains("Upload failed"),
            "Actual message: {}",
            message
        );
    }

    #[tokio::test]
    async fn test_smart_ingest_close_job_failure() {
        let mock_server = MockServer::start().await;

        // Mock: Create Job (Success)
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Open",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Upload Batch (Success)
        Mock::given(method("PUT"))
            .and(path(
                "/services/data/v68.0/jobs/ingest/750000000000001/batches",
            ))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Close Job (Failure)
        Mock::given(method("PATCH"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(
                ResponseTemplate::new(500).set_body_json(serde_json::json!([{
                    "errorCode": "SERVER_ERROR",
                    "message": "Close failed"
                }])),
            )
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![TestRecord {
            id: "001".to_string(),
            name: "Test".to_string(),
        }];
        let stream = futures::stream::iter(records);

        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .execute_stream(stream)
            .await;

        // Salesforce may have closed the job, so the error names it.
        let Err(ForceError::SmartIngest(error)) = result else {
            panic!("Expected a SmartIngest error, got {result:?}");
        };
        assert_eq!(
            error.unfinished.as_ref().map(SalesforceId::as_str),
            Some("750000000000001")
        );
        let ForceError::Http(crate::error::HttpError::StatusError {
            status_code,
            message,
        }) = *error.source
        else {
            panic!("Expected StatusError, got {:?}", error.source);
        };
        assert_eq!(status_code, 500);
        assert!(
            message.contains("Close failed"),
            "Actual message: {}",
            message
        );
    }

    #[tokio::test]
    async fn test_smart_ingest_poll_failed_job() {
        let mock_server = MockServer::start().await;

        // Mock: Create Job (Success)
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Open",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Upload Batch (Success)
        Mock::given(method("PUT"))
            .and(path(
                "/services/data/v68.0/jobs/ingest/750000000000001/batches",
            ))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Close Job (Success)
        Mock::given(method("PATCH"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "UploadComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Poll (Failed)
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Failed",
                "errorMessage": "Something went wrong",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![TestRecord {
            id: "001".to_string(),
            name: "Test".to_string(),
        }];
        let stream = futures::stream::iter(records);

        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .execute_stream(stream)
            .await;

        let Err(err) = result else {
            panic!("Expected Err")
        };
        assert!(err.to_string().contains("Job failed: Something went wrong"));
    }

    #[tokio::test]
    async fn test_smart_ingest_poll_aborted_job() {
        let mock_server = MockServer::start().await;

        // Mock: Create Job (Success)
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Open",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Upload Batch (Success)
        Mock::given(method("PUT"))
            .and(path(
                "/services/data/v68.0/jobs/ingest/750000000000001/batches",
            ))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Close Job (Success)
        Mock::given(method("PATCH"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "UploadComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Poll (Aborted)
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Aborted",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records = vec![TestRecord {
            id: "001".to_string(),
            name: "Test".to_string(),
        }];
        let stream = futures::stream::iter(records);

        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .execute_stream(stream)
            .await;

        let Err(err) = result else {
            panic!("Expected Err")
        };
        assert!(err.to_string().contains("Job was aborted"));
    }

    #[tokio::test]
    async fn test_smart_ingest_empty_stream() {
        let mock_server = MockServer::start().await;

        // Mock: Create Job
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/jobs/ingest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "Open",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Upload Batch (Should NOT be called for empty stream)
        Mock::given(method("PUT"))
            .and(path(
                "/services/data/v68.0/jobs/ingest/750000000000001/batches",
            ))
            .respond_with(ResponseTemplate::new(200)) // Needed for type system even if expected 0
            .expect(0) // Should NOT be called
            .mount(&mock_server)
            .await;

        // Mock: Close Job
        Mock::given(method("PATCH"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "UploadComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Mock: Poll (Complete)
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/jobs/ingest/750000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "750000000000001",
                "state": "JobComplete",
                "operation": "insert",
                "object": "Account",
                "createdDate": "2024-01-01T00:00:00.000Z",
                "createdById": "005xx0000000001AAA"
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let client = create_test_client(mock_server.uri()).await;
        let handler = client.bulk();

        let records: Vec<TestRecord> = vec![];
        let stream = futures::stream::iter(records);

        let result = SmartIngest::new(&handler, "Account", JobOperation::Insert)
            .execute_stream(stream)
            .await;

        assert!(result.is_ok());
    }
}
