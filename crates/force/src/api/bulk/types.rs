//! Types for Salesforce Bulk API 2.0.
//!
//! This module provides type definitions for Bulk API operations including job
//! states, operations, and request/response types.

use crate::types::SalesforceId;
use serde::{Deserialize, Serialize};

pub(super) fn deserialize_optional_string_or_number<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrNumber {
        String(String),
        Number(serde_json::Number),
        // To handle explicit null correctly since we are untagged, we fallback
        Null,
    }

    let value = Option::<StringOrNumber>::deserialize(deserializer)?;
    Ok(match value {
        Some(StringOrNumber::String(value)) => Some(value),
        Some(StringOrNumber::Number(value)) => Some(value.to_string()),
        Some(StringOrNumber::Null) | None => None,
    })
}

/// Job operation types for Bulk API 2.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobOperation {
    /// Insert operation.
    Insert,
    /// Update operation.
    Update,
    /// Upsert operation.
    Upsert,
    /// Delete operation.
    Delete,
    /// Hard delete operation (bypasses recycle bin).
    HardDelete,
    /// Replace all data in a marketing object data set (v68.0+).
    ///
    /// On `Failed`, the server commits no records.
    Refresh,
    /// Consent ingest (v68.0+). The job has no `object`.
    ConsentImport,
}

/// Job state enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum JobState {
    /// Job is open and accepting data.
    Open,
    /// Job upload is complete, waiting to be queued.
    UploadComplete,
    /// Job is queued for processing.
    InProgress,
    /// Job processing is complete.
    JobComplete,
    /// Job was aborted.
    Aborted,
    /// Job failed.
    Failed,
}

/// Content type for bulk jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ContentType {
    /// CSV format.
    Csv,
}

/// Line ending format for CSV data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LineEnding {
    /// Line feed (Unix style).
    Lf,
    /// Carriage return + line feed (Windows style).
    Crlf,
}

/// Request to create a new bulk ingest job.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateJobRequest {
    /// The SObject type for the job. Empty for `ConsentImport`; an empty
    /// value is not sent.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub object: String,
    /// The operation to perform.
    pub operation: JobOperation,
    /// Content type (currently only CSV is supported).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<ContentType>,
    /// External ID field name for upsert operations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_id_field_name: Option<String>,
    /// Line ending format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_ending: Option<LineEnding>,
    /// Column delimiter (default is comma).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column_delimiter: Option<String>,
}

impl CreateJobRequest {
    /// Creates a request with only `object` and `operation` set.
    #[must_use]
    pub fn new(object: impl Into<String>, operation: JobOperation) -> Self {
        Self {
            object: object.into(),
            operation,
            content_type: None,
            external_id_field_name: None,
            line_ending: None,
            column_delimiter: None,
        }
    }

    /// Creates a `consentImport` request (v68.0+). It has no `object`.
    #[must_use]
    pub fn consent_import() -> Self {
        Self::new("", JobOperation::ConsentImport)
    }

    /// Checks `object` and `external_id_field_name` for the operation.
    ///
    /// `ConsentImport` needs an empty `object` and no external ID. Other
    /// operations need a valid sObject name.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`](crate::error::ForceError::InvalidInput)
    /// if a rule fails.
    pub fn validate(&self) -> crate::error::Result<()> {
        use crate::error::ForceError;
        use crate::types::validator::{validate_external_id_field, validate_sobject_name};

        if self.operation == JobOperation::ConsentImport {
            if !self.object.is_empty() {
                return Err(ForceError::InvalidInput(
                    "consentImport jobs must not set object".to_string(),
                ));
            }
            if self.external_id_field_name.is_some() {
                return Err(ForceError::InvalidInput(
                    "consentImport jobs must not set externalIdFieldName".to_string(),
                ));
            }
            return Ok(());
        }
        validate_sobject_name(&self.object)?;
        if let Some(field) = &self.external_id_field_name {
            validate_external_id_field(field)?;
        }
        Ok(())
    }
}

/// Response from creating or getting a bulk job.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    /// Unique job ID.
    pub id: SalesforceId,
    /// Job operation.
    pub operation: JobOperation,
    /// SObject type. Empty for `ConsentImport` jobs (missing or `null`).
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub object: String,
    /// Job creation timestamp.
    pub created_date: String,
    /// User who created the job.
    pub created_by_id: String,
    /// Job state.
    pub state: JobState,
    /// Content type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<ContentType>,
    /// External ID field name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_id_field_name: Option<String>,
    /// Line ending format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_ending: Option<LineEnding>,
    /// Column delimiter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column_delimiter: Option<String>,
    /// Number of records processed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number_records_processed: Option<i64>,
    /// Number of records failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number_records_failed: Option<i64>,
    /// Total processing time in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_processing_time: Option<i64>,
    /// API version.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_string_or_number"
    )]
    pub api_version: Option<String>,
    /// System modstamp timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_modstamp: Option<String>,
    /// Error message if the job failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// Request to update a job state.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateJobRequest {
    /// New job state.
    pub state: JobState,
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::must::Must;

    #[test]
    fn test_job_operation_serialization() {
        assert_eq!(
            serde_json::to_string(&JobOperation::Insert).must(),
            r#""insert""#
        );
        assert_eq!(
            serde_json::to_string(&JobOperation::Update).must(),
            r#""update""#
        );
        assert_eq!(
            serde_json::to_string(&JobOperation::Upsert).must(),
            r#""upsert""#
        );
        assert_eq!(
            serde_json::to_string(&JobOperation::Delete).must(),
            r#""delete""#
        );
        assert_eq!(
            serde_json::to_string(&JobOperation::HardDelete).must(),
            r#""hardDelete""#
        );
    }

    #[test]
    fn test_v68_job_operations_round_trip() {
        for (op, wire) in [
            (JobOperation::Refresh, r#""refresh""#),
            (JobOperation::ConsentImport, r#""consentImport""#),
        ] {
            assert_eq!(serde_json::to_string(&op).must(), wire);
            assert_eq!(serde_json::from_str::<JobOperation>(wire).must(), op);
        }
    }

    #[test]
    fn test_consent_import_request_omits_object() {
        let request = CreateJobRequest::consent_import();
        assert_eq!(request.operation, JobOperation::ConsentImport);
        let json = serde_json::to_value(&request).must();
        assert!(
            json.get("object").is_none(),
            "object must be omitted: {json}"
        );
        assert_eq!(json["operation"], "consentImport");
        assert!(request.validate().is_ok());
    }

    #[test]
    fn test_consent_import_rejects_object_and_external_id() {
        let mut request = CreateJobRequest::consent_import();
        request.object = "Account".into();
        assert!(request.validate().is_err());

        let mut request = CreateJobRequest::consent_import();
        request.external_id_field_name = Some("Ext__c".into());
        assert!(request.validate().is_err());
    }

    #[test]
    fn test_new_request_validates_object_for_other_operations() {
        assert!(
            CreateJobRequest::new("Account", JobOperation::Insert)
                .validate()
                .is_ok()
        );
        assert!(
            CreateJobRequest::new("MarketingObject__mo", JobOperation::Refresh)
                .validate()
                .is_ok()
        );
        // Empty object is only valid for consentImport.
        assert!(
            CreateJobRequest::new("", JobOperation::Refresh)
                .validate()
                .is_err()
        );
        assert!(
            CreateJobRequest::new("Bad/Name", JobOperation::Insert)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn test_job_info_decodes_consent_import_without_object() {
        let json = r#"{
            "id": "750xx0000000009AAA",
            "operation": "consentImport",
            "createdDate": "2026-10-01T00:00:00.000Z",
            "createdById": "005xx0000000001AAA",
            "state": "Open"
        }"#;
        let info: JobInfo = serde_json::from_str(json).must();
        assert_eq!(info.operation, JobOperation::ConsentImport);
        assert_eq!(info.object.len(), 0);
    }

    #[test]
    fn test_job_info_decodes_null_object() {
        let json = r#"{
            "id": "750xx0000000009AAA",
            "operation": "consentImport",
            "object": null,
            "createdDate": "2026-10-01T00:00:00.000Z",
            "createdById": "005xx0000000001AAA",
            "state": "Open"
        }"#;
        let info: JobInfo = serde_json::from_str(json).must();
        assert_eq!(info.object.len(), 0);
    }

    #[test]
    fn test_job_state_serialization() {
        assert_eq!(serde_json::to_string(&JobState::Open).must(), r#""Open""#);
        assert_eq!(
            serde_json::to_string(&JobState::UploadComplete).must(),
            r#""UploadComplete""#
        );
        assert_eq!(
            serde_json::to_string(&JobState::InProgress).must(),
            r#""InProgress""#
        );
        assert_eq!(
            serde_json::to_string(&JobState::JobComplete).must(),
            r#""JobComplete""#
        );
    }

    #[test]
    fn test_content_type_serialization() {
        assert_eq!(serde_json::to_string(&ContentType::Csv).must(), r#""CSV""#);
    }

    #[test]
    fn test_line_ending_serialization() {
        assert_eq!(serde_json::to_string(&LineEnding::Lf).must(), r#""LF""#);
        assert_eq!(serde_json::to_string(&LineEnding::Crlf).must(), r#""CRLF""#);
    }

    #[test]
    fn test_create_job_request_minimal() {
        let request = CreateJobRequest {
            object: "Account".to_string(),
            operation: JobOperation::Insert,
            content_type: None,
            external_id_field_name: None,
            line_ending: None,
            column_delimiter: None,
        };

        let json = serde_json::to_string(&request).must();
        assert!(json.contains(r#""object":"Account""#));
        assert!(json.contains(r#""operation":"insert""#));
        assert!(!json.contains("contentType"));
    }

    #[test]
    fn test_create_job_request_full() {
        let request = CreateJobRequest {
            object: "Contact".to_string(),
            operation: JobOperation::Upsert,
            content_type: Some(ContentType::Csv),
            external_id_field_name: Some("External_Id__c".to_string()),
            line_ending: Some(LineEnding::Lf),
            column_delimiter: Some(",".to_string()),
        };

        let json = serde_json::to_string(&request).must();
        assert!(json.contains(r#""object":"Contact""#));
        assert!(json.contains(r#""operation":"upsert""#));
        assert!(json.contains(r#""contentType":"CSV""#));
        assert!(json.contains(r#""externalIdFieldName":"External_Id__c""#));
    }

    #[test]
    fn test_job_info_deserialization() {
        let json = r#"{
            "id": "750xx0000000001AAA",
            "operation": "insert",
            "object": "Account",
            "createdDate": "2024-01-01T00:00:00.000Z",
            "createdById": "005xx0000000001AAA",
            "state": "Open",
            "contentType": "CSV"
        }"#;

        let info: JobInfo = serde_json::from_str(json).must();
        assert_eq!(info.id.as_str(), "750xx0000000001AAA");
        assert_eq!(info.operation, JobOperation::Insert);
        assert_eq!(info.object, "Account");
        assert_eq!(info.state, JobState::Open);
        assert_eq!(info.content_type, Some(ContentType::Csv));
    }

    #[test]
    fn test_job_info_with_stats() {
        let json = r#"{
            "id": "750xx0000000002AAA",
            "operation": "update",
            "object": "Contact",
            "createdDate": "2024-01-01T00:00:00.000Z",
            "createdById": "005xx0000000001AAA",
            "state": "JobComplete",
            "numberRecordsProcessed": 1000,
            "numberRecordsFailed": 5,
            "totalProcessingTime": 45000
        }"#;

        let info: JobInfo = serde_json::from_str(json).must();
        assert_eq!(info.state, JobState::JobComplete);
        assert_eq!(info.number_records_processed, Some(1000));
        assert_eq!(info.number_records_failed, Some(5));
        assert_eq!(info.total_processing_time, Some(45000));
    }

    #[test]
    fn test_job_info_with_numeric_api_version() {
        let json = r#"{
            "id": "750xx0000000002AAA",
            "operation": "update",
            "object": "Contact",
            "createdDate": "2024-01-01T00:00:00.000Z",
            "createdById": "005xx0000000001AAA",
            "state": "JobComplete",
            "apiVersion": 67.0
        }"#;

        let info: JobInfo = serde_json::from_str(json).must();
        assert_eq!(info.api_version, Some("67.0".to_string()));
    }

    #[test]
    fn test_update_job_request() {
        let request = UpdateJobRequest {
            state: JobState::UploadComplete,
        };

        let json = serde_json::to_string(&request).must();
        assert!(json.contains(r#""state":"UploadComplete""#));
    }

    #[test]
    fn test_deserialize_optional_string_or_number() {
        #[derive(Deserialize, PartialEq, Debug)]
        struct Wrapper {
            #[serde(default, deserialize_with = "deserialize_optional_string_or_number")]
            value: Option<String>,
        }

        // Test String
        let json = r#"{"value": "67.0"}"#;
        let w: Wrapper = serde_json::from_str(json).must();
        assert_eq!(w.value, Some("67.0".to_string()));

        // Test Number
        let json = r#"{"value": 67.0}"#;
        let w: Wrapper = serde_json::from_str(json).must();
        assert_eq!(w.value, Some("67.0".to_string()));

        // Test null
        let json = r#"{"value": null}"#;
        let w: Wrapper = serde_json::from_str(json).must();
        assert_eq!(w.value, None);

        // Test an arbitrary string that mutants might generate
        let json = r#"{"value": "xyzzy"}"#;
        let w: Wrapper = serde_json::from_str(json).must();
        assert_eq!(w.value, Some("xyzzy".to_string()));

        // Test an empty string
        let json = r#"{"value": ""}"#;
        let w: Wrapper = serde_json::from_str(json).must();
        assert_eq!(w.value, Some(String::new()));

        // Call it directly with an object which should error
        let json = r#"{"value": {}}"#;
        let w_res: Result<Wrapper, _> = serde_json::from_str(json);
        assert!(w_res.is_err());

        // Test completely missing field
        let json = r"{}";
        let w: Wrapper = serde_json::from_str(json).must();
        assert_eq!(w.value, None);

        // Ensure manual calling works
        let mut d = serde_json::Deserializer::from_str("null");
        let res = deserialize_optional_string_or_number(&mut d);
        let Ok(res_null) = res else {
            panic!("expected Ok")
        };
        assert_eq!(res_null, None);

        let mut d2 = serde_json::Deserializer::from_str("\"\"");
        let res2 = deserialize_optional_string_or_number(&mut d2);
        let Ok(res_empty) = res2 else {
            panic!("expected Ok")
        };
        assert_eq!(res_empty, Some(String::new()));

        let mut d3 = serde_json::Deserializer::from_str("\"xyzzy\"");
        let res3 = deserialize_optional_string_or_number(&mut d3);
        let Ok(res_xyzzy) = res3 else {
            panic!("expected Ok")
        };
        assert_eq!(res_xyzzy, Some("xyzzy".to_string()));
    }

    #[test]
    fn test_job_info_deserialization_missing_optional_fields() {
        let json = r#"{
            "id": "750xx0000000001AAA",
            "operation": "insert",
            "object": "Account",
            "createdDate": "2024-01-01T00:00:00.000Z",
            "createdById": "005xx0000000001AAA",
            "state": "Open"
        }"#;

        let info: JobInfo = serde_json::from_str(json).must();
        assert_eq!(info.id.as_str(), "750xx0000000001AAA");
        assert_eq!(info.operation, JobOperation::Insert);
        assert_eq!(info.object, "Account");
        assert_eq!(info.state, JobState::Open);
        assert_eq!(info.content_type, None);
        assert_eq!(info.external_id_field_name, None);
        assert_eq!(info.line_ending, None);
        assert_eq!(info.column_delimiter, None);
        assert_eq!(info.number_records_processed, None);
        assert_eq!(info.number_records_failed, None);
        assert_eq!(info.total_processing_time, None);
        assert_eq!(info.api_version, None);
        assert_eq!(info.system_modstamp, None);
        assert_eq!(info.error_message, None);
    }

    #[test]
    fn test_job_info_with_explicit_null_api_version() {
        let json = r#"{
            "id": "750xx0000000001AAA",
            "operation": "insert",
            "object": "Account",
            "createdDate": "2024-01-01T00:00:00.000Z",
            "createdById": "005xx0000000001AAA",
            "state": "Open",
            "apiVersion": null
        }"#;

        let info: JobInfo = serde_json::from_str(json).must();
        assert_eq!(info.api_version, None);
    }

    #[test]
    fn test_job_info_with_string_api_version() {
        let json = r#"{
            "id": "750xx0000000002AAA",
            "operation": "update",
            "object": "Contact",
            "createdDate": "2024-01-01T00:00:00.000Z",
            "createdById": "005xx0000000001AAA",
            "state": "JobComplete",
            "apiVersion": "61.0"
        }"#;

        let info: JobInfo = serde_json::from_str(json).must();
        assert_eq!(info.api_version, Some("61.0".to_string()));
    }
}
