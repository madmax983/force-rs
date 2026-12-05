# Runbook: Salesforce API Version Upgrade

## Purpose

Upgrade supported Salesforce API versions with controlled compatibility and release risk.

## Inputs

- Target Salesforce API version (for example `v61.0`)
- Release notes / known API changes
- Existing version compatibility matrix and tests

## Procedure

1. Add/update version support constants and compatibility matrix.
2. Run full local gates:
   - `cargo clippy --all-targets --all-features -- -D warnings`
   - `cargo test --all-features -- --test-threads=1`
3. Run live contract tests in a dev org:
   - REST smoke + negative payload assertions
   - Bulk stream + optional partial-failure test
   - use either explicit `SF_ACCESS_TOKEN` / `SF_INSTANCE_URL` env vars or a locally authenticated Salesforce CLI org (`SF_TARGET_ORG` optional)
4. Evaluate breaking behavior:
   - removed fields/endpoints
   - status/error-code changes
   - pagination/locator behavior
5. Update docs and changelog:
   - supported versions
   - migration notes
   - deprecation timelines
6. Release according to semver policy.

## Retired versions

Salesforce answers every request against a retired API version with HTTP 410
GONE. `force` returns `HttpError::ApiVersionRetired { api_version, .. }` when the
request URL's version is below `ApiVersion::MIN_SUPPORTED`
(`ForceError::is_api_version_retired()` checks for it). A 410 at a supported
version means a retired or removed resource and stays `HttpError::StatusError`.
When raising `MIN_SUPPORTED`, versions below the new floor start mapping to the
typed error. Salesforce schedule: v31.0–v40.0 unsupported in Summer '27,
retired in Summer '28.

## Rollback

- Revert version support update.
- Re-run full tests and publish patch if needed.

## Release Guidance

- Add support for new API versions in minor releases when non-breaking.
- Use major release when crate public API contracts must change.

