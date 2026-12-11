# ADR-051: CI tasks run through `cargo xtask`, scripted with smop

**Status:** Accepted
**Date:** 2026-12-11
**Deciders:** Mark

## Context

The GitHub Actions workflows held their logic inline: long `cargo` command lines,
multi-line bash with `bc`, `jq`, `awk` and `curl`, `$GITHUB_OUTPUT` plumbing, and calls
to the Python and bash harnesses under `scripts/`. Reproducing a CI step locally meant
copying YAML by hand, the same command line was repeated across workflows (Fast Gates
and the release gate both spelled out clippy and the unit tests), and none of the inline
logic had tests.

## Decision

- Add an `xtask` workspace member (`publish = false`), run as `cargo xtask <task>` via
  the alias in `.cargo/config.toml`. Every workflow step that does work calls it. Steps
  that are only GitHub Actions (checkout, toolchain, cache, artifact upload, Codecov,
  `github-script` PR comments, `action-gh-release`) stay actions.
- Script with [smop](https://crates.io/crates/smop) 0.4, with only the `sh`, `fs`,
  `env`, `cli` and `json` features. Commands run without a shell (`sh::cmd`/`sh::cargo`),
  are echoed before they start, and fail with the full command line.
- Each task's command is plain data (`Step`: program, args, env, stdout file). Unit
  tests pin every command line to what the workflows ran before this change, so CI
  behaviour stays the same and a drift shows up as a failing test.
- Inline shell logic moves into tested Rust: the coverage percentage and summary, the
  audit and mutants summaries, the crates.io publish loop (dry run, skip already
  published, index wait), CHANGELOG release notes, and the live-contract JWT key file
  (`printf '%b'` escapes, mode 600).
- The existing Python and bash harnesses under `scripts/` stay as they are; xtask calls
  them by name (`cargo xtask onramp <check>`, `cargo xtask folio <scan>`).
- The alias builds xtask into `target/xtask`, apart from the builds it starts, so a
  running xtask binary is never overwritten (Windows refuses that).
- Each workflow step keeps its own `cargo xtask` call and name, so job names, step
  names, required checks and `if:` gating are unchanged.

## Consequences

- `cargo xtask ci` runs the Fast Gates job locally; `cargo xtask --help` lists all tasks.
- Every job that used no Rust toolchain before (folio drift, GitHub Release) now
  installs one and builds xtask, about half a minute on a cold cache.
- xtask is part of `--workspace`, so clippy, tests and coverage include it; mutation
  testing leaves it out (`--exclude xtask/**`).
- The cargo-deny step no longer writes a fallback `deny.toml`: the file is committed.
- Porting the `scripts/` harnesses to Rust is possible later, one task at a time, without
  touching the workflows again.
