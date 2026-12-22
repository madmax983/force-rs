# Contributing to force-rs

Every change starts with a failing test, and CI must be green before merge. Be respectful in issues and reviews.

## Rules

- **TDD:** write a failing test (RED), the smallest code that passes it (GREEN), then clean up with tests green (REFACTOR). No code without a test driving it.
- `cargo fmt` passes.
- `cargo clippy -- -D warnings` passes (pedantic and nursery lints are on).
- `cargo test` passes.
- No `unwrap()` or `expect()` in production code. Tests may use them.
- Every public API has a doc comment with an example.

## Setup

You need Rust 1.92+ (edition 2024). A free Salesforce Developer Edition org is optional, for live tests.

```bash
# Clone the repository
git clone https://github.com/madmax983/force-rs.git
cd force-rs

# Build the workspace
cargo build

# Run tests
cargo test

# Run clippy
cargo clippy -- -D warnings

# Format code
cargo fmt
```

## Workflow

1. Open or find an issue for the change. Read the relevant ADRs in `docs/adr/`, and ADR-004 for feature gates.
2. Fork and branch:
   ```bash
   git checkout -b feature/your-feature-name
   ```
3. **RED:** add a test (integration tests go in `crates/force/tests/` and mock HTTP with `wiremock`). Run `cargo test` and check that it fails for the right reason.
4. **GREEN:** write the smallest code that passes, following existing patterns.
5. **REFACTOR:** remove duplication and improve clarity with tests green.
6. Check:
   ```bash
   cargo fmt
   cargo xtask ci   # what CI's Fast Gates job runs: fmt check, clippy, tests, doc tests
   ```
7. Commit with a clear message that references the issue, and open a PR that says what changed and why.

## Pull requests

- A feature PR includes tests, doc comments with examples, and a new or updated ADR if the design changes.
- A bug-fix PR includes a test that reproduces the bug.
- CI must pass and a maintainer must approve before merge.

CI runs in three lanes: format, clippy and unit tests on every PR; the full feature matrix and cross-platform tests on push; live-contract tests nightly against a real org. Every CI step calls `cargo xtask <task>` (see [xtask/README.md](xtask/README.md)), so you can run any step locally with the same command.

Every PR also compiles every doc example:

- Rustdoc examples are never ```` ```ignore ````. Use ```` ```no_run ```` with hidden `# ` setup lines for calls that need an org (`scripts/onramp/check_rustdoc_fences.py`). Doc tests run on every PR.
- Every ```` ```rust ```` block in Markdown needs a harness in `scripts/onramp/`. Add a new page to `PAGES` in `compile_doc_fences.py`, or its `audit` fails.
- The nightly live run also runs the read-only `crates/force/examples/`.

## Project structure

```
force-rs/
├── crates/
│   ├── force/                 # Main library crate
│   │   ├── src/
│   │   │   ├── auth/          # Authentication flows
│   │   │   ├── api/           # API handlers (REST, Bulk, etc.)
│   │   │   ├── http/          # Executor, retry, telemetry
│   │   │   ├── types/         # Core types (SalesforceId, ApiVersion, ...)
│   │   │   └── error.rs       # Error hierarchy
│   │   ├── tests/             # Integration and live-contract tests
│   │   └── examples/          # Runnable examples
│   ├── force-macros/          # Proc macros behind force's `macros` feature
│   ├── force-pubsub/          # Pub/Sub API (gRPC)
│   ├── force-sync/            # Salesforce <-> Postgres sync
│   ├── force-lake/            # Salesforce -> Iceberg snapshots
│   └── force-marketingcloud/  # Marketing Cloud Engagement
├── docs/                      # Guide, ADRs, runbooks, roadmap
└── README.md
```

## ADRs

Read the [ADR index](docs/adr/README.md) before an architectural change. The core decisions:

- [ADR-001: Workspace Structure](docs/adr/001-workspace-structure.md)
- [ADR-002: Authentication Strategy](docs/adr/002-authentication-strategy.md)
- [ADR-003: Error Handling](docs/adr/003-error-handling.md)
- [ADR-004: Feature Gates](docs/adr/004-feature-gates.md)
- [ADR-005: Compile-Time Auth Safety](docs/adr/005-compile-time-auth-safety.md)
- [ADR-006: Handler Pattern](docs/adr/006-handler-pattern.md)
- [ADR-007: REST API Design](docs/adr/007-rest-api-design.md)
- [ADR-008: Bulk API Design](docs/adr/008-bulk-api-design.md)

A significant change needs a new ADR or an update to an existing one.

## Tests

- Unit tests live in a `#[cfg(test)]` module in the same file. Cover edge cases and error paths.
- Integration tests live in `crates/force/tests/`, mock Salesforce with `wiremock`, and test whole workflows (create → read → update → delete).
- Name tests by behavior (`test_create_returns_valid_id()`, not `test_1()`) and group them in modules.

```rust
#[tokio::test]
async fn test_query_returns_records() {
    // RED: Define expected behavior
    let mock_server = wiremock::MockServer::start().await;
    wiremock::Mock::given(method("GET"))
        .and(path_regex("/query.*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "totalSize": 1,
            "done": true,
            "records": [{"Id": "001xx000003DGb2AAG", "Name": "Test"}]
        })))
        .mount(&mock_server)
        .await;

    // GREEN: Minimal implementation passes
    let client = setup_test_client(&mock_server).await;
    let result = client.rest().query::<Account>("SELECT Id, Name FROM Account").await;

    assert!(result.is_ok());
    assert_eq!(result.unwrap().records.len(), 1);
}
```

## Feature flags

For new functionality (see ADR-004):

- Decide whether it needs a feature gate.
- Add the feature to `Cargo.toml`.
- Add it to the feature-flag matrix in `docs/guide/01-getting-started.md`; CI checks the matrix against `Cargo.toml`.
- Test the build with the feature on and off.

## Documentation

Every public item needs a doc comment:

```rust
/// Creates a new Account record.
///
/// # Arguments
///
/// * `account` - The account data to create
///
/// # Returns
///
/// Returns the Salesforce ID of the created record.
///
/// # Errors
///
/// Returns `ForceError` if the API request fails.
///
/// # Example
///
/// ```no_run
/// # use force::types::Account;
/// # use force::ForceClient;
/// # async fn example(client: &ForceClient<force::auth::ClientCredentials>) {
/// let account = Account { name: "Acme Corp".to_string(), ..Default::default() };
/// let id = client.rest().create("Account", &account).await.unwrap();
/// # }
/// ```
pub async fn create<T>(&self, sobject_type: &str, record: &T) -> Result<SalesforceId>
where
    T: serde::Serialize,
{
    // Implementation
}
```

Examples go in `crates/force/examples/`, listed in its `README.md`. Show expected results in `// Example output:` comments.

Questions: open an issue with the `question` label.

## Live contract testing

Live tests are `#[ignore]`d and live in `crates/force/tests/live_salesforce.rs` (plus the other `live_*` binaries). Tiers, gate variables and provisioning: [Live Contract Testing guide](docs/guide/04-live-contract-testing.md).

Credentials come from either:

- `SF_ACCESS_TOKEN` and `SF_INSTANCE_URL`, or
- a Salesforce CLI org from `sf org display --verbose --json` (`SF_TARGET_ORG` picks a non-default alias or username).

`SF_API_VERSION` defaults to `v62.0`.

Optional tuning: `SF_LIVE_TEST_TIMEOUT_SECS`, `SF_LIVE_BULK_POLL_MAX_ATTEMPTS`, `SF_LIVE_BULK_POLL_INITIAL_BACKOFF_MS`, `SF_LIVE_BULK_POLL_MAX_BACKOFF_MS`, `SF_LIVE_BULK_QUERY_ROW_LIMIT`.

Optional scenarios: `SF_LIVE_RUN_PARTIAL_FAILURE=1`, `SF_LIVE_RUN_THROTTLE=1`.

Run:

```bash
cargo test -p force --all-features --test live_salesforce -- --ignored --test-threads=1
```

Examples:

```bash
# Use explicit env vars
SF_ACCESS_TOKEN=... SF_INSTANCE_URL=https://your-org.my.salesforce.com \
  cargo test -p force --all-features --test live_salesforce -- --ignored --test-threads=1

# Use the default authenticated Salesforce CLI org
cargo test -p force --all-features --test live_salesforce -- --ignored --test-threads=1

# Use a specific authenticated Salesforce CLI org
SF_TARGET_ORG=my-dev-org \
  cargo test -p force --all-features --test live_salesforce -- --ignored --test-threads=1
```
