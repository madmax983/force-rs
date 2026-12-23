//! Metadata API request and result types.

use crate::types::ApiVersion;
use std::fmt;

/// ID of an asynchronous Metadata API job (deploy or retrieve).
///
/// Salesforce IDs for these jobs start with `0Af`. The value is checked to be
/// a 15 or 18 character alphanumeric ID so it can go into a SOAP body safely.
///
/// # Examples
///
/// ```
/// use force::api::metadata::AsyncProcessId;
///
/// let id = AsyncProcessId::new("0Af5g00000ABCDEFGH").unwrap();
/// assert_eq!(id.as_str(), "0Af5g00000ABCDEFGH");
/// assert!(AsyncProcessId::new("not an id").is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AsyncProcessId(String);

impl AsyncProcessId {
    /// Validates and wraps an async process ID.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`](crate::error::ForceError::InvalidInput)
    /// unless the value is 15 or 18 ASCII alphanumeric characters.
    pub fn new(id: impl Into<String>) -> crate::error::Result<Self> {
        let id = id.into();
        let ok = matches!(id.len(), 15 | 18) && id.bytes().all(|b| b.is_ascii_alphanumeric());
        if ok {
            Ok(Self(id))
        } else {
            Err(crate::error::ForceError::InvalidInput(format!(
                "invalid Metadata API async process ID: {id:?}"
            )))
        }
    }

    /// The ID string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AsyncProcessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which Apex tests a deployment runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestLevel {
    /// No tests (allowed in sandboxes and for non-Apex changes in production).
    NoTestRun,
    /// Only the tests named in [`DeployOptions::run_tests`].
    RunSpecifiedTests,
    /// Only the tests that Salesforce finds relevant to the deployed Apex,
    /// plus classes marked `@IsTest(critical=true)`.
    RunRelevantTests,
    /// All local tests (the production default when Apex is deployed).
    RunLocalTests,
    /// All tests, including managed-package tests.
    RunAllTestsInOrg,
}

impl TestLevel {
    /// The wire value.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::NoTestRun => "NoTestRun",
            Self::RunSpecifiedTests => "RunSpecifiedTests",
            Self::RunRelevantTests => "RunRelevantTests",
            Self::RunLocalTests => "RunLocalTests",
            Self::RunAllTestsInOrg => "RunAllTestsInOrg",
        }
    }
}

/// Options for [`MetadataHandler::deploy`](super::MetadataHandler::deploy).
///
/// Unset (`None`) options are omitted, so Salesforce applies its defaults.
///
/// # Examples
///
/// ```
/// use force::api::metadata::{DeployOptions, TestLevel};
///
/// // Validate only, running the named tests.
/// let opts = DeployOptions {
///     check_only: Some(true),
///     test_level: Some(TestLevel::RunSpecifiedTests),
///     run_tests: vec!["MyClassTest".into()],
///     ..DeployOptions::default()
/// };
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeployOptions {
    /// Deploy even if files in the zip are missing from `package.xml`.
    pub allow_missing_files: Option<bool>,
    /// Add new components to the package named in `package.xml`.
    pub auto_update_package: Option<bool>,
    /// Validate without saving (a "check-only" or validation deploy).
    pub check_only: Option<bool>,
    /// Treat warnings as success.
    pub ignore_warnings: Option<bool>,
    /// Run a retrieve of the deployed components afterwards.
    pub perform_retrieve: Option<bool>,
    /// Hard-delete components from `destructiveChanges.xml` (no Recycle Bin).
    pub purge_on_delete: Option<bool>,
    /// Roll back everything if any component fails. Required in production.
    pub rollback_on_error: Option<bool>,
    /// Apex test classes to run with [`TestLevel::RunSpecifiedTests`].
    pub run_tests: Vec<String>,
    /// The zip holds a single package (`package.xml` at the root).
    pub single_package: Option<bool>,
    /// Which tests to run.
    pub test_level: Option<TestLevel>,
}

/// One metadata type and its members in a retrieve manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageTypeMembers {
    /// Metadata type, for example `ApexClass` or `CustomObject`.
    pub name: String,
    /// Member full names, or `*` for all.
    pub members: Vec<String>,
}

impl PackageTypeMembers {
    /// Creates a type entry.
    #[must_use]
    pub fn new<I, S>(name: impl Into<String>, members: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            name: name.into(),
            members: members.into_iter().map(Into::into).collect(),
        }
    }
}

/// What [`MetadataHandler::retrieve`](super::MetadataHandler::retrieve) fetches.
///
/// # Examples
///
/// ```
/// use force::api::metadata::{PackageTypeMembers, RetrieveRequest};
///
/// let req = RetrieveRequest::unpackaged(vec![
///     PackageTypeMembers::new("ApexClass", ["*"]),
///     PackageTypeMembers::new("CustomObject", ["Account", "Invoice__c"]),
/// ]);
/// assert!(req.single_package);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetrieveRequest {
    /// API version of the retrieved files. Defaults to the
    /// client's API version.
    pub api_version: Option<ApiVersion>,
    /// Names of packages to retrieve.
    pub package_names: Vec<String>,
    /// Put `package.xml` at the zip root (one package) instead of per-package folders.
    pub single_package: bool,
    /// Specific file paths to retrieve.
    pub specific_files: Vec<String>,
    /// Components to retrieve outside any package (the `package.xml` manifest).
    pub unpackaged: Vec<PackageTypeMembers>,
}

impl RetrieveRequest {
    /// A single-package retrieve of the given types.
    #[must_use]
    pub fn unpackaged(types: Vec<PackageTypeMembers>) -> Self {
        Self {
            single_package: true,
            unpackaged: types,
            ..Self::default()
        }
    }

    /// A retrieve of whole packages by name.
    #[must_use]
    pub fn packages<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            package_names: names.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }
}

/// State of a deployment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeployStatus {
    /// Queued.
    Pending,
    /// Running.
    InProgress,
    /// Every component deployed.
    Succeeded,
    /// Some components deployed (only when `rollbackOnError` is false).
    SucceededPartial,
    /// The deployment failed.
    Failed,
    /// A cancel was requested.
    Canceling,
    /// The deployment was cancelled.
    Canceled,
    /// A value this crate does not know, kept verbatim.
    Other(String),
}

impl DeployStatus {
    pub(crate) fn parse(raw: &str) -> Self {
        match raw {
            "Pending" => Self::Pending,
            "InProgress" => Self::InProgress,
            "Succeeded" => Self::Succeeded,
            "SucceededPartial" => Self::SucceededPartial,
            "Failed" => Self::Failed,
            "Canceling" => Self::Canceling,
            "Canceled" => Self::Canceled,
            other => Self::Other(other.to_string()),
        }
    }
}

/// State of a retrieve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetrieveStatus {
    /// Queued.
    Pending,
    /// Running.
    InProgress,
    /// Finished; the zip is available.
    Succeeded,
    /// The retrieve failed.
    Failed,
    /// A value this crate does not know, kept verbatim.
    Other(String),
}

impl RetrieveStatus {
    pub(crate) fn parse(raw: &str) -> Self {
        match raw {
            "Pending" => Self::Pending,
            "InProgress" => Self::InProgress,
            "Succeeded" => Self::Succeeded,
            "Failed" => Self::Failed,
            other => Self::Other(other.to_string()),
        }
    }
}

/// Per-component outcome of a deployment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeployMessage {
    /// Whether the component changed.
    pub changed: bool,
    /// Whether the component was created.
    pub created: bool,
    /// Whether the component was deleted.
    pub deleted: bool,
    /// Whether this component deployed.
    pub success: bool,
    /// Metadata type, like `ApexClass`.
    pub component_type: Option<String>,
    /// Path in the zip, like `classes/Foo.cls`.
    pub file_name: Option<String>,
    /// Component full name.
    pub full_name: Option<String>,
    /// Component record ID.
    pub id: Option<String>,
    /// Error or warning text.
    pub problem: Option<String>,
    /// `Error` or `Warning`.
    pub problem_type: Option<String>,
    /// Line of the problem.
    pub line_number: Option<i64>,
    /// Column of the problem.
    pub column_number: Option<i64>,
}

/// A failed Apex test in a deployment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunTestFailure {
    /// Test class name.
    pub name: Option<String>,
    /// Test method name.
    pub method_name: Option<String>,
    /// Failure message.
    pub message: Option<String>,
    /// Apex stack trace.
    pub stack_trace: Option<String>,
}

/// Apex test results of a deployment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunTestsResult {
    /// Tests run.
    pub num_tests_run: i64,
    /// Tests failed.
    pub num_failures: i64,
    /// Each failure.
    pub failures: Vec<RunTestFailure>,
    /// Code coverage warnings, as messages.
    pub code_coverage_warnings: Vec<String>,
}

/// Component and test details of a deployment (`includeDetails=true`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeployDetails {
    /// Components that failed.
    pub component_failures: Vec<DeployMessage>,
    /// Components that deployed.
    pub component_successes: Vec<DeployMessage>,
    /// Apex test results, when tests ran.
    pub run_test_result: Option<RunTestsResult>,
}

/// Status of a deployment (`checkDeployStatus`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployResult {
    /// Deployment ID.
    pub id: String,
    /// Deployment state.
    pub status: DeployStatus,
    /// Whether the deployment has finished.
    pub done: bool,
    /// Whether it succeeded.
    pub success: bool,
    /// Whether it was a validation only.
    pub check_only: bool,
    /// Components in the deployment.
    pub number_components_total: i64,
    /// Components deployed so far.
    pub number_components_deployed: i64,
    /// Components that failed.
    pub number_component_errors: i64,
    /// Tests to run.
    pub number_tests_total: i64,
    /// Tests completed.
    pub number_tests_completed: i64,
    /// Tests failed.
    pub number_test_errors: i64,
    /// Whole-deployment error message.
    pub error_message: Option<String>,
    /// Whole-deployment error code.
    pub error_status_code: Option<String>,
    /// Current step, like `Running Test: FooTest.testBar`.
    pub state_detail: Option<String>,
    /// Component and test details (empty unless requested).
    pub details: DeployDetails,
}

impl DeployResult {
    /// True once the deployment reached a final state.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.done
            || matches!(
                self.status,
                DeployStatus::Succeeded
                    | DeployStatus::SucceededPartial
                    | DeployStatus::Failed
                    | DeployStatus::Canceled
            )
    }
}

/// A file in a retrieve result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileProperties {
    /// Path in the zip.
    pub file_name: String,
    /// Component full name.
    pub full_name: String,
    /// Metadata type.
    pub component_type: String,
    /// Component record ID.
    pub id: Option<String>,
    /// Namespace prefix, for managed components.
    pub namespace_prefix: Option<String>,
}

/// A warning or error about one file of a retrieve.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetrieveMessage {
    /// Path the message is about.
    pub file_name: String,
    /// The problem.
    pub problem: String,
}

/// Status and output of a retrieve (`checkRetrieveStatus`).
#[derive(Clone, PartialEq, Eq)]
pub struct RetrieveResult {
    /// Retrieve ID.
    pub id: String,
    /// Retrieve state.
    pub status: RetrieveStatus,
    /// Whether the retrieve has finished.
    pub done: bool,
    /// Whether it succeeded.
    pub success: bool,
    /// Error message when it failed.
    pub error_message: Option<String>,
    /// Error code when it failed.
    pub error_status_code: Option<String>,
    /// Files in the zip.
    pub file_properties: Vec<FileProperties>,
    /// Per-file warnings (for example components not found).
    pub messages: Vec<RetrieveMessage>,
    /// The retrieved zip, decoded, when requested and finished.
    pub zip_file: Option<Vec<u8>>,
}

impl RetrieveResult {
    /// True once the retrieve reached a final state.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.done
            || matches!(
                self.status,
                RetrieveStatus::Succeeded | RetrieveStatus::Failed
            )
    }
}

impl fmt::Debug for RetrieveResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetrieveResult")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("done", &self.done)
            .field("success", &self.success)
            .field("error_message", &self.error_message)
            .field("error_status_code", &self.error_status_code)
            .field("file_properties", &self.file_properties.len())
            .field("messages", &self.messages)
            .field("zip_file_bytes", &self.zip_file.as_ref().map(Vec::len))
            .finish()
    }
}

/// Result of `cancelDeploy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelDeployResult {
    /// Deployment ID.
    pub id: String,
    /// True when the cancel finished; otherwise poll `checkDeployStatus` for `Canceled`.
    pub done: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_process_id_validation() {
        assert!(AsyncProcessId::new("0Af000000000001").is_ok());
        assert!(AsyncProcessId::new("0Af000000000001AAA").is_ok());
        for bad in [
            "",
            "0Af",
            "0Af00000000000<x>",
            "0Af000000000001AAAA",
            "0Af 00000000001",
        ] {
            assert!(AsyncProcessId::new(bad).is_err(), "{bad}");
        }
        let id = AsyncProcessId::new("0Af000000000001").ok();
        assert_eq!(
            id.map(|i| i.to_string()).as_deref(),
            Some("0Af000000000001")
        );
    }

    #[test]
    fn status_parsing() {
        assert_eq!(
            DeployStatus::parse("SucceededPartial"),
            DeployStatus::SucceededPartial
        );
        assert_eq!(
            DeployStatus::parse("Weird"),
            DeployStatus::Other("Weird".into())
        );
        assert_eq!(
            RetrieveStatus::parse("InProgress"),
            RetrieveStatus::InProgress
        );
        assert_eq!(
            RetrieveStatus::parse("X"),
            RetrieveStatus::Other("X".into())
        );
        for (level, s) in [
            (TestLevel::NoTestRun, "NoTestRun"),
            (TestLevel::RunSpecifiedTests, "RunSpecifiedTests"),
            (TestLevel::RunRelevantTests, "RunRelevantTests"),
            (TestLevel::RunLocalTests, "RunLocalTests"),
            (TestLevel::RunAllTestsInOrg, "RunAllTestsInOrg"),
        ] {
            assert_eq!(level.as_str(), s);
        }
    }

    #[test]
    fn retrieve_request_constructors() {
        let r = RetrieveRequest::packages(["MyPkg"]);
        assert_eq!(r.package_names, vec!["MyPkg"]);
        assert!(!r.single_package);
        let u = RetrieveRequest::unpackaged(vec![PackageTypeMembers::new("ApexClass", ["*"])]);
        assert!(u.single_package);
        assert_eq!(u.unpackaged[0].members, vec!["*"]);
    }

    #[test]
    fn retrieve_result_debug_hides_zip_bytes() {
        let r = RetrieveResult {
            id: "x".into(),
            status: RetrieveStatus::Succeeded,
            done: true,
            success: true,
            error_message: None,
            error_status_code: None,
            file_properties: vec![],
            messages: vec![],
            zip_file: Some(vec![1, 2, 3]),
        };
        let s = format!("{r:?}");
        assert!(s.contains("zip_file_bytes: Some(3)"), "{s}");
        assert!(r.is_done());
    }
}
