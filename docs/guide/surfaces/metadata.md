# Metadata API

Deploy and retrieve metadata as zip files, with status polling. SOAP at
`{instance_url}/services/Soap/m/{version}`; the client's OAuth token goes in `SessionHeader`
and an `INVALID_SESSION_ID` fault refreshes it and retries once. Design:
[ADR-041](../../adr/041-metadata-api-design.md).

## Feature gate

```toml
[dependencies]
force = { version = "*", features = ["metadata"] }   # metadata = ["soap", "dep:zip"]
```

`metadata` is in `all`, not `full` (it pulls in the `zip` crate).

## Deploy and retrieve

```rust
use force::api::metadata::{
    DeployOptions, MetadataPollPolicy, PackageTypeMembers, RetrieveRequest, TestLevel, zip,
};

let md = client.metadata();

// Back up every Apex class and custom object.
let request = RetrieveRequest::unpackaged(vec![
    PackageTypeMembers::new("ApexClass", ["*"]),
    PackageTypeMembers::new("CustomObject", ["Account", "Invoice__c"]),
]);
let retrieved = md.retrieve_and_wait(&request, MetadataPollPolicy::default()).await?;
for message in &retrieved.messages {
    eprintln!("{}: {}", message.file_name, message.problem);
}
if let Some(bytes) = &retrieved.zip_file {
    zip::unzip_to_dir(bytes, "backup/", zip::UnzipLimits::default())?;
}

// Validate a source directory (package.xml at its root), then quick-deploy it.
let package = zip::zip_dir("src/")?;
let options = DeployOptions {
    check_only: Some(true),
    single_package: Some(true),
    test_level: Some(TestLevel::RunLocalTests),
    ..DeployOptions::default()
};
let validation = md.deploy_and_wait(&package, &options, MetadataPollPolicy::default()).await?;
let validation_id = force::api::metadata::AsyncProcessId::new(validation.id)?;
let deploy_id = md.deploy_recent_validation(&validation_id).await?;
let deployed = md.poll_deploy(&deploy_id, MetadataPollPolicy::default()).await?;
println!("deployed {} components", deployed.number_components_deployed);
```

`TestLevel::RunRelevantTests` runs only the tests that Salesforce finds relevant to
the deployed Apex. Mark a class `@IsTest(critical=true)` to always run it.

## Methods

| Method | Call | Returns |
| --- | --- | --- |
| `deploy(&zip, &DeployOptions)` | `deploy` | `AsyncProcessId` |
| `check_deploy_status(&id, include_details)` | `checkDeployStatus` | `DeployResult` |
| `cancel_deploy(&id)` | `cancelDeploy` | `CancelDeployResult` |
| `deploy_recent_validation(&id)` | `deployRecentValidation` | `AsyncProcessId` |
| `poll_deploy(&id, policy)` | polls `checkDeployStatus` | `DeployResult` |
| `deploy_and_wait(&zip, &options, policy)` | `deploy` + poll | `DeployResult` |
| `retrieve(&RetrieveRequest)` | `retrieve` | `AsyncProcessId` |
| `check_retrieve_status(&id, include_zip)` | `checkRetrieveStatus` | `RetrieveResult` |
| `poll_retrieve(&id, policy)` | polls `checkRetrieveStatus` | `RetrieveResult` |
| `retrieve_and_wait(&request, policy)` | `retrieve` + poll | `RetrieveResult` |

`RetrieveRequest::unpackaged(types)` retrieves named components (a `package.xml` in code);
`RetrieveRequest::packages(names)` retrieves whole packages. Its `api_version`
(`Option<ApiVersion>`) defaults to the client's version.

## Polling

`MetadataPollPolicy` waits 1 s, doubling up to 15 s, and gives up after 1 hour. Polls skip the
heavy payload: a deploy fetches component and test details once, when it is done; a retrieve
fetches the zip once, when it is done.

## Errors

Failures come back as `ForceError::Metadata(MetadataError)`:

| Variant | When |
| --- | --- |
| `DeployFailed(Box<DeployResult>)` | Deploy finished without success. `Display` lists the first component and test failures; the full `DeployResult` has all of them with file, line and column. |
| `RetrieveFailed(Box<RetrieveResult>)` | Retrieve finished with status `Failed`. |
| `Timeout { id, waited }` | The poll policy timed out. The job keeps running on Salesforce; poll it again with `id`. |

SOAP faults are `ForceError::Soap`, as for the [SOAP API](soap.md).

## Zip helpers

`force::api::metadata::zip`:

- `zip_dir(dir)` packs a directory (sorted entries, symlinks skipped).
- `zip_entries([(path, bytes)])` packs in-memory files.
- `read_entries(&bytes, limits)` and `unzip_to_dir(&bytes, dir, limits)` unpack. They reject
  paths that escape the target (zip slip). `unzip_to_dir` also refuses to write through a
  symlink already in the target directory. Both stop at `UnzipLimits` (default 20,000 entries,
  1 GiB decompressed).
