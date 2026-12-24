//! Sends rows as Bulk jobs and finds out what happened to each one.

use std::collections::{HashMap, VecDeque};

use super::poll::wait_until_complete;
use super::rows::CsvRows;
use super::{
    BulkHandler, BulkPollPolicy, CreateJobRequest, DEFAULT_MAX_UPLOAD_BYTES, JobOperation,
    JobState, UpdateJobRequest,
};
use crate::api::save::RowOutcome;
use crate::auth::Authenticator;
use crate::error::{ApiError, ForceError, HttpError, Result, SerializationError};
use crate::types::SalesforceId;

/// What Bulk API CSV reads as "set this field to null".
pub const NULL_CELL: &str = "#N/A";

/// Results repeat each uploaded row and add an ID or a message, so they can be
/// several times the size of the upload.
const MAX_RESULT_BYTES: usize = 1024 * 1024 * 1024;

/// Rows for one operation. A cell that a row does not have is sent empty, which
/// Salesforce reads as "leave it alone".
///
/// `key` is the column that tells the rows apart. Its values must be unique. Without
/// one, a result belongs to a row with the same cells.
pub struct Batch<'a> {
    key: Option<&'a str>,
    columns: Vec<&'a str>,
    positions: HashMap<&'a str, usize>,
    rows: Vec<BatchRow<'a>>,
}

struct BatchRow<'a> {
    index: usize,
    /// Column positions and values.
    cells: Vec<(usize, &'a str)>,
}

impl<'a> Batch<'a> {
    pub fn new(key: Option<&'a str>) -> Self {
        Self {
            key,
            columns: key.into_iter().collect(),
            positions: key.map(|key| (key, 0)).into_iter().collect(),
            rows: Vec::new(),
        }
    }

    /// Adds a row. `index` comes back with its result; `None` clears a field. `key` is
    /// the value of the key column, if the batch has one.
    pub fn push(
        &mut self,
        index: usize,
        key: Option<&'a str>,
        cells: impl Iterator<Item = (&'a str, Option<&'a str>)>,
    ) {
        let key = key.filter(|_| self.key.is_some()).map(|key| (0, key));
        let cells = key
            .into_iter()
            .chain(cells.map(|(field, value)| {
                let position = *self.positions.entry(field).or_insert_with(|| {
                    self.columns.push(field);
                    self.columns.len() - 1
                });
                (position, value.unwrap_or(NULL_CELL))
            }))
            .collect();
        self.rows.push(BatchRow { index, cells });
    }

    /// The CSV files to upload, each with its rows.
    fn files(&self, max_bytes: usize) -> Result<Vec<(Vec<u8>, &[BatchRow<'a>])>> {
        let mut files = Vec::new();
        let mut start = 0;
        while start < self.rows.len() {
            let mut file = csv_line(&self.columns)?;
            let mut end = start;
            while let Some(row) = self.rows.get(end) {
                let line = csv_line(&row.line(self.columns.len()))?;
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

impl<'a> BatchRow<'a> {
    fn line(&self, width: usize) -> Vec<&'a str> {
        let mut line = vec![""; width];
        for (position, value) in &self.cells {
            line[*position] = value;
        }
        line
    }
}

/// The form in which a cell is compared with its copy in the results.
fn echoed(cell: &str) -> String {
    cell.trim().replace("\r\n", "\n")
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

/// Runs one job after another, and stops at the first that does not complete.
pub struct Sender<'a, A: Authenticator> {
    handler: &'a BulkHandler<A>,
    object: &'a str,
    policy: BulkPollPolicy,
    pub max_upload_bytes: usize,
    /// Why nothing more is sent.
    pub stopped: Option<String>,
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
    pub const fn new(handler: &'a BulkHandler<A>, object: &'a str, policy: BulkPollPolicy) -> Self {
        Self {
            handler,
            object,
            policy,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            stopped: None,
        }
    }

    /// Sends `batch` and returns what happened to each row, by its index.
    pub async fn send(
        &mut self,
        operation: JobOperation,
        batch: Batch<'_>,
    ) -> Vec<(usize, RowOutcome)> {
        let mut sent = Vec::with_capacity(batch.rows.len());
        let files = match batch.files(self.max_upload_bytes) {
            Ok(files) => files,
            Err(error) => {
                let why = error.to_string();
                self.stopped = Some(why.clone());
                return batch
                    .rows
                    .iter()
                    .map(|row| (row.index, RowOutcome::NotProcessed(why.clone())))
                    .collect();
            }
        };
        for (file, rows) in files {
            if let Some(why) = &self.stopped {
                let why = format!("an earlier job did not complete: {why}");
                sent.extend(
                    rows.iter()
                        .map(|row| (row.index, RowOutcome::NotProcessed(why.clone()))),
                );
                continue;
            }
            self.send_file(operation, &batch, file, rows, &mut sent)
                .await;
        }
        sent
    }

    async fn send_file(
        &mut self,
        operation: JobOperation,
        batch: &Batch<'_>,
        file: Vec<u8>,
        rows: &[BatchRow<'_>],
        sent: &mut Vec<(usize, RowOutcome)>,
    ) {
        let (job, missing) = match self.run_job(operation, batch.key, file).await {
            Ok(job) => (
                Some(job),
                RowOutcome::Unknown("the job completed without a result for this row".to_string()),
            ),
            Err(stop) => {
                let (job, missing, why) = match stop {
                    Stop::NotStarted(why) => (None, RowOutcome::NotProcessed(why.clone()), why),
                    Stop::Ended(job, why) => {
                        (Some(job), RowOutcome::NotProcessed(why.clone()), why)
                    }
                    Stop::Lost(why) => (None, RowOutcome::Unknown(why.clone()), why),
                };
                self.stopped = Some(why);
                (job, missing)
            }
        };
        // Only the key column if there is one: the results repeat it as it was sent.
        let compared = batch
            .key
            .map_or(batch.columns.as_slice(), |_| &batch.columns[..1]);
        let (mut results, missing) = match job {
            None => (HashMap::new(), missing),
            Some(job) => {
                let (results, unreadable) = self.results(&job, operation, compared).await;
                (results, unreadable.map_or(missing, RowOutcome::Unknown))
            }
        };
        sent.extend(rows.iter().map(|row| {
            let mut line = row.line(batch.columns.len());
            line.truncate(compared.len());
            let line: Vec<String> = line.into_iter().map(echoed).collect();
            let result = results.get_mut(&line).and_then(VecDeque::pop_front);
            (row.index, result.unwrap_or_else(|| missing.clone()))
        }));
    }

    async fn run_job(
        &self,
        operation: JobOperation,
        key: Option<&str>,
        file: Vec<u8>,
    ) -> std::result::Result<SalesforceId, Stop> {
        let mut request = CreateJobRequest::new(self.object, operation);
        if operation == JobOperation::Upsert {
            request.external_id_field_name = key.map(str::to_string);
        }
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

    /// The results of the rows that Salesforce processed, by their `compared` cells.
    /// Salesforce does not keep the order of the rows. Rows with the same cells can
    /// swap their results, which changes nothing: they hold the same data.
    ///
    /// Also returns why some results could not be read. One unreadable file does not
    /// hide the other.
    async fn results(
        &self,
        job: &SalesforceId,
        operation: JobOperation,
        compared: &[&str],
    ) -> (HashMap<Vec<String>, VecDeque<RowOutcome>>, Option<String>) {
        let mut results: HashMap<_, VecDeque<_>> = HashMap::new();
        let line = |row: &HashMap<String, String>| -> Vec<String> {
            let cell = |column: &&str| row.get(*column).map_or("", String::as_str);
            compared.iter().map(cell).map(echoed).collect()
        };
        let mut unreadable = None;
        for kind in ["successfulResults", "failedResults"] {
            let rows = match self.result_rows(job, kind).await {
                Ok(rows) => rows,
                Err(error) => {
                    unreadable = Some(error.to_string());
                    continue;
                }
            };
            for row in rows {
                let cell = |column: &str| row.get(column).map_or("", String::as_str);
                let outcome = if kind == "failedResults" {
                    RowOutcome::Failed(parse_error(cell("sf__Error")))
                } else {
                    let created = operation == JobOperation::Insert
                        || cell("sf__Created").eq_ignore_ascii_case("true");
                    match SalesforceId::new(cell("sf__Id")).map(|id| id.to_18()) {
                        Ok(id) if created => RowOutcome::Created(id),
                        Ok(id) => RowOutcome::Updated(id),
                        Err(error) => RowOutcome::Unknown(error.to_string()),
                    }
                };
                results.entry(line(&row)).or_default().push_back(outcome);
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

/// Reads `CODE:message:fields --`, the text of `sf__Error`.
fn parse_error(text: &str) -> ApiError {
    let is_code = |code: &str| {
        !code.is_empty()
            && code
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    };
    let Some((code, rest)) = text.split_once(':').filter(|(code, _)| is_code(code)) else {
        return ApiError::new(text, "UNKNOWN");
    };
    let Some((message, fields)) = rest
        .trim_end()
        .strip_suffix("--")
        .and_then(|rest| rest.rsplit_once(':'))
    else {
        return ApiError::new(rest, code);
    };
    let fields = fields
        .split(',')
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .map(str::to_string)
        .collect();
    ApiError::with_fields(message, code, fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_errors_are_split_into_code_message_and_fields() {
        for (text, code, message, fields) in [
            (
                "REQUIRED_FIELD_MISSING:Required fields are missing: [LastName]:LastName --",
                "REQUIRED_FIELD_MISSING",
                "Required fields are missing: [LastName]",
                vec!["LastName"],
            ),
            (
                "FIELD_CUSTOM_VALIDATION_EXCEPTION:Pick a: or b:A__c, B__c --",
                "FIELD_CUSTOM_VALIDATION_EXCEPTION",
                "Pick a: or b",
                vec!["A__c", "B__c"],
            ),
            (
                "UNABLE_TO_LOCK_ROW:unable to obtain exclusive access:--",
                "UNABLE_TO_LOCK_ROW",
                "unable to obtain exclusive access",
                vec![],
            ),
            ("VALIDATION:no", "VALIDATION", "no", vec![]),
            ("Something: else", "UNKNOWN", "Something: else", vec![]),
            ("", "UNKNOWN", "", vec![]),
        ] {
            let error = parse_error(text);
            assert_eq!(error.error_code, code, "{text}");
            assert_eq!(error.message, message, "{text}");
            assert_eq!(error.fields, fields, "{text}");
        }
    }
}
