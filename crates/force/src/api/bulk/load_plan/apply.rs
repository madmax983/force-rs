//! Sends rows as Bulk jobs and finds out what happened to each one.

use std::collections::HashMap;

use super::cell::NULL_CELL;
use super::undo::UndoLog;
use super::{LoadPlan, RowPlan};
use crate::api::bulk::poll::wait_until_complete;
use crate::api::bulk::rows::CsvRows;
use crate::api::bulk::{
    BulkHandler, BulkPollPolicy, CreateJobRequest, DEFAULT_MAX_UPLOAD_BYTES, JobOperation,
    JobState, UpdateJobRequest,
};
use crate::auth::Authenticator;
use crate::error::{ForceError, HttpError, Result, SerializationError};
use crate::types::SalesforceId;

/// Results repeat each uploaded row and add an ID or a message, so they can be
/// several times the size of the upload.
const MAX_RESULT_BYTES: usize = 1024 * 1024 * 1024;

/// What happened to one input row.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RowOutcome {
    /// A record was created.
    Created(SalesforceId),
    /// The record was updated.
    Updated(SalesforceId),
    /// The record already had these values, so nothing was sent.
    Unchanged(SalesforceId),
    /// The plan found the row invalid, so nothing was sent.
    Invalid,
    /// Salesforce refused the row. The text is its message.
    Failed(String),
    /// The row was not saved, because its job or an earlier one stopped.
    NotProcessed(String),
    /// Salesforce did not say what happened, for example because the connection
    /// failed. The row may be saved. Plan the same rows again to see.
    Unknown(String),
}

/// What a [`LoadPlan`] did, row by row.
#[derive(Debug, Clone)]
#[must_use = "a load can fail for some rows; check `failed`"]
pub struct LoadReport {
    object: String,
    rows: Vec<RowPlan>,
    outcomes: Vec<RowOutcome>,
}

impl LoadReport {
    /// The outcome of each input row, in input order.
    #[must_use]
    pub fn outcomes(&self) -> &[RowOutcome] {
        &self.outcomes
    }

    /// How many records were created.
    #[must_use]
    pub fn created(&self) -> usize {
        let created = |outcome: &&RowOutcome| matches!(outcome, RowOutcome::Created(_));
        self.outcomes.iter().filter(created).count()
    }

    /// How many records were updated.
    #[must_use]
    pub fn updated(&self) -> usize {
        let updated = |outcome: &&RowOutcome| matches!(outcome, RowOutcome::Updated(_));
        self.outcomes.iter().filter(updated).count()
    }

    /// The rows that were sent, or were due to be, and are not known to be saved:
    /// their index in the input, and why.
    pub fn failed(&self) -> impl Iterator<Item = (usize, &str)> {
        self.outcomes
            .iter()
            .enumerate()
            .filter_map(|(index, outcome)| match outcome {
                RowOutcome::Failed(why)
                | RowOutcome::NotProcessed(why)
                | RowOutcome::Unknown(why) => Some((index, why.as_str())),
                _ => None,
            })
    }

    /// What [`BulkHandler::undo_load`] needs to undo this load. It implements
    /// `Serialize`, so you can save it and undo later.
    ///
    /// A record whose creation is [`RowOutcome::Unknown`] is not in it, because its
    /// ID is not known.
    pub fn undo_log(&self) -> UndoLog {
        let mut log = UndoLog::new(self.object.clone());
        for (row, outcome) in self.rows.iter().zip(&self.outcomes) {
            match (row, outcome) {
                (RowPlan::Create { values, .. }, RowOutcome::Created(id)) => {
                    log.created(id.clone(), values.clone());
                }
                // Undo compares with the org first, so an unknown update is safe.
                (
                    RowPlan::Update { id, changes },
                    RowOutcome::Updated(_) | RowOutcome::Unknown(_),
                ) => log.updated(id.clone(), changes.clone()),
                _ => {}
            }
        }
        log
    }
}

impl<A: Authenticator> LoadPlan<'_, A> {
    /// Sends the updates, then the creates, and reports on every row.
    ///
    /// If a job fails, later ones are not sent. The report still covers every row,
    /// so what was saved before a failure is not lost.
    ///
    /// # Errors
    ///
    /// Returns an error, and sends nothing, if there is a
    /// [`refusal`](Self::refusal).
    pub async fn apply(self) -> Result<LoadReport> {
        if let Some(reason) = self.refusal() {
            return Err(ForceError::InvalidInput(format!(
                "the {} load was not applied: {reason}",
                self.object
            )));
        }
        let mut updates = Batch::new("Id");
        let mut creates = Batch::new(&self.key);
        for (index, row) in self.rows.iter().enumerate() {
            match row {
                RowPlan::Update { id, changes } => updates.push(
                    index,
                    id.as_str(),
                    changes
                        .iter()
                        .map(|change| (change.field.as_str(), change.new.as_deref())),
                ),
                RowPlan::Create { key, values } => creates.push(
                    index,
                    key,
                    values
                        .iter()
                        .map(|(field, value)| (field.as_str(), value.as_deref())),
                ),
                RowPlan::Unchanged { .. } | RowPlan::Invalid(_) => {}
            }
        }

        let mut outcomes: Vec<RowOutcome> = self
            .rows
            .iter()
            .map(|row| match row {
                RowPlan::Unchanged { id } => RowOutcome::Unchanged(id.clone()),
                RowPlan::Invalid(_) => RowOutcome::Invalid,
                RowPlan::Create { .. } | RowPlan::Update { .. } => {
                    RowOutcome::NotProcessed("not sent".to_string())
                }
            })
            .collect();
        let mut sender = Sender::new(self.handler, &self.object, self.options.poll_policy);
        for (index, sent) in sender.send(JobOperation::Update, updates).await {
            outcomes[index] = sent.into_outcome(RowOutcome::Updated);
        }
        for (index, sent) in sender.send(JobOperation::Insert, creates).await {
            outcomes[index] = sent.into_outcome(RowOutcome::Created);
        }
        Ok(LoadReport {
            object: self.object,
            rows: self.rows,
            outcomes,
        })
    }
}

/// Rows for one operation. A cell that a row does not have is sent empty, which
/// Salesforce reads as "leave it alone".
pub(super) struct Batch<'a> {
    key: &'a str,
    columns: Vec<&'a str>,
    positions: HashMap<&'a str, usize>,
    rows: Vec<BatchRow<'a>>,
}

struct BatchRow<'a> {
    index: usize,
    key: &'a str,
    /// Column positions and values.
    cells: Vec<(usize, &'a str)>,
}

impl<'a> Batch<'a> {
    pub(super) fn new(key: &'a str) -> Self {
        Self {
            key,
            columns: vec![key],
            positions: HashMap::from([(key, 0)]),
            rows: Vec::new(),
        }
    }

    /// Adds a row. `index` comes back with its result; `None` clears a field.
    pub(super) fn push(
        &mut self,
        index: usize,
        key: &'a str,
        cells: impl Iterator<Item = (&'a str, Option<&'a str>)>,
    ) {
        let cells = cells
            .map(|(field, value)| {
                let position = *self.positions.entry(field).or_insert_with(|| {
                    self.columns.push(field);
                    self.columns.len() - 1
                });
                (position, value.unwrap_or(NULL_CELL))
            })
            .collect();
        self.rows.push(BatchRow { index, key, cells });
    }

    /// The CSV files to upload, each with its rows.
    fn files(&self, max_bytes: usize) -> Result<Vec<(Vec<u8>, &[BatchRow<'a>])>> {
        let mut files = Vec::new();
        let mut start = 0;
        while start < self.rows.len() {
            let mut file = csv_line(&self.columns)?;
            let mut end = start;
            while let Some(row) = self.rows.get(end) {
                let mut cells = vec![""; self.columns.len()];
                cells[0] = row.key;
                for (position, value) in &row.cells {
                    cells[*position] = value;
                }
                let line = csv_line(&cells)?;
                // A row that is too long on its own still gets a file.
                if end > start && file.len() + line.len() > max_bytes {
                    break;
                }
                file.extend_from_slice(&line);
                end += 1;
            }
            files.push((file, &self.rows[start..end]));
            start = end;
        }
        Ok(files)
    }
}

fn csv_line(cells: &[&str]) -> Result<Vec<u8>> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record(cells)
        .map_err(SerializationError::from)?;
    writer
        .into_inner()
        .map_err(|error| ForceError::Io(error.into_error()))
}

/// What happened to a row that was handed to [`Sender::send`].
#[derive(Debug, Clone)]
pub(super) enum Sent {
    Done(SalesforceId),
    Failed(String),
    NotProcessed(String),
    Unknown(String),
}

impl Sent {
    fn into_outcome(self, done: impl Fn(SalesforceId) -> RowOutcome) -> RowOutcome {
        match self {
            Self::Done(id) => done(id),
            Self::Failed(why) => RowOutcome::Failed(why),
            Self::NotProcessed(why) => RowOutcome::NotProcessed(why),
            Self::Unknown(why) => RowOutcome::Unknown(why),
        }
    }
}

/// Runs one job after another, and stops at the first that does not complete.
pub(super) struct Sender<'a, A: Authenticator> {
    handler: &'a BulkHandler<A>,
    object: &'a str,
    policy: BulkPollPolicy,
    pub(super) max_upload_bytes: usize,
    stopped: Option<String>,
}

/// Why a job did not complete.
enum Stop {
    /// Nothing in the job ran.
    NotStarted(String),
    /// The job ended early. Some of its rows may have results.
    Ended(SalesforceId, String),
    /// The job may still run.
    Lost(String),
}

impl<'a, A: Authenticator> Sender<'a, A> {
    pub(super) const fn new(
        handler: &'a BulkHandler<A>,
        object: &'a str,
        policy: BulkPollPolicy,
    ) -> Self {
        Self {
            handler,
            object,
            policy,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            stopped: None,
        }
    }

    /// Sends `batch` and returns what happened to each row, by its index.
    pub(super) async fn send(
        &mut self,
        operation: JobOperation,
        batch: Batch<'_>,
    ) -> Vec<(usize, Sent)> {
        let mut sent = Vec::with_capacity(batch.rows.len());
        let files = match batch.files(self.max_upload_bytes) {
            Ok(files) => files,
            Err(error) => {
                let why = error.to_string();
                self.stopped = Some(why.clone());
                return batch
                    .rows
                    .iter()
                    .map(|row| (row.index, Sent::NotProcessed(why.clone())))
                    .collect();
            }
        };
        for (file, rows) in files {
            if let Some(why) = &self.stopped {
                let why = format!("an earlier job did not complete: {why}");
                sent.extend(
                    rows.iter()
                        .map(|row| (row.index, Sent::NotProcessed(why.clone()))),
                );
                continue;
            }
            self.send_file(operation, batch.key, file, rows, &mut sent)
                .await;
        }
        sent
    }

    async fn send_file(
        &mut self,
        operation: JobOperation,
        key: &str,
        file: Vec<u8>,
        rows: &[BatchRow<'_>],
        sent: &mut Vec<(usize, Sent)>,
    ) {
        let (job, missing) = match self.run_job(operation, file).await {
            Ok(job) => (
                Some(job),
                Sent::Unknown("the job completed without a result for this row".to_string()),
            ),
            Err(stop) => {
                let (job, missing, why) = match stop {
                    Stop::NotStarted(why) => (None, Sent::NotProcessed(why.clone()), why),
                    Stop::Ended(job, why) => (Some(job), Sent::NotProcessed(why.clone()), why),
                    Stop::Lost(why) => (None, Sent::Unknown(why.clone()), why),
                };
                self.stopped = Some(why);
                (job, missing)
            }
        };
        let (mut results, missing) = match job {
            None => (HashMap::new(), missing),
            Some(job) => {
                let (results, unreadable) = self.results(&job, key).await;
                (results, unreadable.map_or(missing, Sent::Unknown))
            }
        };
        sent.extend(rows.iter().map(|row| {
            let result = results.remove(row.key.trim());
            (row.index, result.unwrap_or_else(|| missing.clone()))
        }));
    }

    async fn run_job(
        &self,
        operation: JobOperation,
        file: Vec<u8>,
    ) -> std::result::Result<SalesforceId, Stop> {
        let request = CreateJobRequest::new(self.object, operation);
        let job = match self.handler.create_job(request).await {
            Ok(job) => job.id,
            Err(error) => return Err(Stop::NotStarted(error.to_string())),
        };
        if let Err(error) = self.upload(&job, file).await {
            self.abort(&job).await;
            return Err(Stop::NotStarted(error.to_string()));
        }
        let close = UpdateJobRequest {
            state: JobState::UploadComplete,
        };
        if let Err(error) = self.handler.update_job(&job, close).await {
            // The request may have arrived although its answer did not.
            match self.handler.get_job(&job).await.map(|info| info.state) {
                Ok(JobState::Open) => {
                    self.abort(&job).await;
                    return Err(Stop::NotStarted(error.to_string()));
                }
                Ok(_) => {}
                Err(_) => return Err(Stop::Lost(error.to_string())),
            }
        }
        let Err(error) = wait_until_complete(self.policy, || self.handler.get_job(&job)).await
        else {
            return Ok(job);
        };
        match self.handler.get_job(&job).await.map(|info| info.state) {
            // It completed after all.
            Ok(JobState::JobComplete) => Ok(job),
            Ok(JobState::Failed | JobState::Aborted) => Err(Stop::Ended(job, error.to_string())),
            _ => Err(Stop::Lost(error.to_string())),
        }
    }

    async fn upload(&self, job: &SalesforceId, file: Vec<u8>) -> Result<()> {
        let session = &self.handler.inner;
        let url = session
            .resolve_url(&format!("jobs/ingest/{job}/batches"))
            .await?;
        let request = session
            .put(&url)
            .header("Content-Type", "text/csv")
            .body(file)
            .build()
            .map_err(HttpError::from)?;
        session
            .execute_and_check_success(request, "CSV upload failed")
            .await?;
        Ok(())
    }

    async fn abort(&self, job: &SalesforceId) {
        let abort = UpdateJobRequest {
            state: JobState::Aborted,
        };
        let _ = self.handler.update_job(job, abort).await;
    }

    /// The result of each row that Salesforce processed, by its key, and why some
    /// results could not be read. One unreadable file does not hide the other.
    async fn results(
        &self,
        job: &SalesforceId,
        key: &str,
    ) -> (HashMap<String, Sent>, Option<String>) {
        // Results repeat the uploaded cells, so the key comes back as it was sent.
        let mut results = HashMap::new();
        let mut unreadable = None;
        for kind in ["successfulResults", "failedResults"] {
            let rows = match self.result_rows(job, kind).await {
                Ok(rows) => rows,
                Err(error) => {
                    unreadable = Some(error.to_string());
                    continue;
                }
            };
            for mut row in rows {
                let Some(key) = row.remove(key) else { continue };
                let result = if kind == "failedResults" {
                    Sent::Failed(row.remove("sf__Error").unwrap_or_default())
                } else {
                    match SalesforceId::new(row.remove("sf__Id").unwrap_or_default()) {
                        Ok(id) => Sent::Done(id.to_18()),
                        Err(error) => Sent::Unknown(error.to_string()),
                    }
                };
                results.insert(key.trim().to_string(), result);
            }
        }
        (results, unreadable)
    }

    async fn result_rows(
        &self,
        job: &SalesforceId,
        kind: &str,
    ) -> Result<Vec<HashMap<String, String>>> {
        let session = &self.handler.inner;
        let url = session
            .resolve_url(&format!("jobs/ingest/{job}/{kind}"))
            .await?;
        let request = session.get(&url).build().map_err(HttpError::from)?;
        let response = session
            .execute_and_check_success(request, "Reading job results failed")
            .await?;
        let bytes = crate::http::error::read_capped_body_bytes(response, MAX_RESULT_BYTES).await?;
        CsvRows::new(bytes.as_slice())
            .map(|row| Ok(row.map_err(SerializationError::from)?))
            .collect()
    }
}
