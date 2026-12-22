# Release and Versioning

How to version and publish the `force-rs` workspace.

## Workspace versioning

- **Current version**: `0.6.0`, shared across all workspace crates via
  `[workspace.package] version` in the root `Cargo.toml`.
- **Edition**: 2024.
- Every crate uses `version.workspace = true`, so all crates release together.
- Sibling `path` dependencies also pin `version = "0.6.0"`; bump those with the
  workspace version.

Crates in the workspace:

| Crate | Depends on (siblings) | Standalone |
| --- | --- | --- |
| `force-macros` | — | no (proc macros, used through `force`) |
| `force` | `force-macros` (feature `macros`) | base crate |
| `force-pubsub` | `force` | no |
| `force-sync` | `force`, `force-pubsub` | no |
| `force-lake` | `force` (`rest`, `bulk`, `schema`) | no |
| `force-marketingcloud` | — | yes (decoupled) |

## Publish order

Publish in dependency order, so each crate's siblings are already on crates.io:

```
force-macros → force → force-pubsub → force-sync → force-lake
force-marketingcloud   (independent)
```

Why, from the `Cargo.toml` edges:

- **`force`** depends only on
  `force-macros = { path = "../force-macros", version = "0.6.0" }`. `force-pubsub`, `force-sync` and
  `force-lake` all declare `force = { path = "../force", version = "0.6.0" }`.
- **`force-pubsub`** depends only on `force`.
- **`force-sync`** depends on `force` **and**
  `force-pubsub = { path = "../force-pubsub", version = "0.6.0" }`.
- **`force-lake`** depends only on `force` (features `rest`, `bulk`, `schema`), so
  any slot after `force` works.
- **`force-marketingcloud`** does **not** depend on `force`; publish it any time.

Each `Cargo.toml` already has the crates.io metadata (`description`, `keywords`,
`categories`, `documentation`, `homepage`, `readme`).

## MSRV policy

- **Workspace MSRV**: Rust **1.92** (`[workspace.package] rust-version = "1.92"`).
- `force-lake` **raised** the floor to 1.92: its `iceberg` /
  `iceberg-catalog-s3tables` 0.9 and Arrow/Parquet 57 dependencies need it.
- `force-marketingcloud` and `force-sync` pin `rust-version = "1.85"` in their own
  `Cargo.toml`, but building the **workspace** still needs 1.92.

MSRV rules:

- Raise it only when a dependency or language feature needs it.
- Keep it in `rust-version`, so `cargo` refuses old toolchains with a clear error.
- An MSRV increase is at least a MINOR release and goes in the changelog.

## API stability and SemVer

Summary of [docs/governance/api-stability-policy.md](../governance/api-stability-policy.md):

- **SemVer contract**:
  - `MAJOR` — breaking public API changes.
  - `MINOR` — backward-compatible features and new APIs.
  - `PATCH` — backward-compatible fixes, docs and tests.
- **Public API**: exported types, functions, traits and modules, behavior promised
  in their docs, **and feature-flag names and meanings**.
- **Guarantee**: no breaking change in `PATCH` or `MINOR`. The changelog notes any
  bug fix that changes behavior.
- **Feature-flag contract**:
  - Existing stable feature flags are public contract.
  - Renaming or removing a stable flag is a **breaking** change.
  - Experimental flags may change but must be documented as experimental.
  - Cross-feature interactions are tested in CI where practical.
- **Salesforce API versions**: one crate line supports several versions. An upgrade
  needs matrix tests and a live-contract run.
- **Deprecations**: carry migration steps, last at least one minor release, and are
  removed only in the next major unless security requires sooner.
- **CI enforcement**:
  - Lint: `cargo clippy --all-targets --all-features -- -D warnings`
  - Test: `cargo test --all-features -- --test-threads=1`
  - Nightly: [live-contract workflow](04-live-contract-testing.md).

## See also

- [Live Contract Testing](04-live-contract-testing.md)
- [Upgrading](06-upgrading.md) — breaking changes per release, with a before/after fix for each.
- [ADR-033: Tiered, Env-Gated Live-Contract Test Harness](../adr/033-live-contract-test-harness.md)
- [API Stability and SemVer Policy](../governance/api-stability-policy.md)
