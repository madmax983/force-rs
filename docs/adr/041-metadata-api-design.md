# ADR-041: Metadata API Design

**Date:** 2026-12-06
**Status:** Accepted
**Feature flag:** `metadata`

## Context

The Metadata API is how CI/CD tools deploy and back up org configuration. It was the largest
unbuilt platform surface ([ROADMAP](../ROADMAP.md), former `docs/vantage/metadata-api.md`).

- It is SOAP only, at `/services/Soap/m/{version}`, namespace
  `http://soap.sforce.com/2006/04/metadata`.
- `deploy` and `retrieve` move a base64 zip in the SOAP body and are asynchronous: each returns
  an `AsyncResult` id, polled with `checkDeployStatus` / `checkRetrieveStatus`.
- Deploy and retrieve zips are up to about 39 MB compressed (about 400 MB uncompressed for
  retrieve), so a response can be much larger than any other SOAP response.
- A finished deploy's result can hold thousands of component and test messages; a finished
  retrieve's result holds the zip.

## Decision

### 1. A separate handler reusing the SOAP plumbing

`client.metadata()` returns `MetadataHandler<A>`. It builds its own envelope (metadata
namespace, `met:SessionHeader`) and reuses `api::soap`'s fault type and namespace-agnostic DOM
parser. `metadata = ["soap", "dep:zip"]`. It is in `all`, not `full`, because of the `zip`
dependency.

As in [ADR-032](032-soap-api-design.md), an `INVALID_SESSION_ID` fault (HTTP 500) refreshes
the token and retries once. Faults are `ForceError::Soap`. The `latest` version alias is
rejected because the SOAP path needs a concrete number.

### 2. Typed ids and options; untyped components

- `AsyncProcessId` validates 15/18 alphanumeric characters.
- `DeployOptions` uses `Option<bool>` so unset options are omitted and Salesforce defaults
  apply. `TestLevel` is an enum.
- `RetrieveRequest` covers `unpackaged` (`PackageTypeMembers`, a `package.xml` in code) and
  `packageNames`. Its `apiVersion` defaults to the client's.
- Statuses are enums with an `Other(String)` fallback so new Salesforce states do not fail
  parsing.
- Metadata XML inside the zip is not modelled (out of scope in the spec).

### 3. Polling that fetches heavy payloads once

`poll_deploy` / `poll_retrieve` and the `*_and_wait` wrappers poll with
`MetadataPollPolicy` (1 s doubling to 15 s, 1 hour timeout). Polls ask for
`includeDetails=false` / `includeZip=false`; once done, one more call fetches the details or
the zip. This keeps each poll small. The timeout is one deadline for the whole wait: each
status call and the final fetch is cut off when it passes, and no poll starts that could not
finish before it.

### 4. Structured failures

`MetadataError` (`ForceError::Metadata`) has `DeployFailed(Box<DeployResult>)`,
`RetrieveFailed(Box<RetrieveResult>)` and `Timeout { id, waited }`. The deploy result keeps
every component failure (type, file, line, column, problem) and test failure, and `Display`
summarises the first five. A timeout does not cancel the job; the caller can poll the id again
or call `cancel_deploy`.

### 5. Zip helpers with hard limits

`api::metadata::zip` packs (`zip_dir`, `zip_entries`) and unpacks (`read_entries`,
`unzip_to_dir`) with the `zip` crate (deflate only). Unpacking rejects absolute paths, `..`
components and symlinks. `unzip_to_dir` also refuses to write through a symlink already in
the target tree, and creates files with `create_new` so it never follows one. It stops at `UnzipLimits` (default 20,000 entries and 1 GiB actually
decompressed, not as declared in headers). Responses over 200 MiB are refused before parsing.
`zip_dir` sorts entries so the same tree gives the same zip.

## Consequences

- CI/CD and backup tools can deploy, validate, quick-deploy, cancel and retrieve without
  writing SOAP or polling loops.
- Responses are read fully into memory (up to 200 MiB plus the decoded zip). Streaming the zip
  to disk is a possible follow-up.
- `ForceError` gains a cfg-gated `Metadata` variant.
- Not built: `listMetadata`, `describeMetadata`, CRUD-based calls (`createMetadata`,
  `readMetadata`, ...) and `deployRecentValidation` options beyond the id.

## Related

- [ADR-032](032-soap-api-design.md): SOAP Partner API, whose fault handling and parser this
  reuses.
- [ADR-004](004-feature-gates.md): feature gates.
