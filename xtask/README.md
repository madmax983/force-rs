# xtask

CI and maintenance tasks for the force-rs workspace, run as `cargo xtask <task>`
(alias in `.cargo/config.toml`). Every GitHub Actions step that does work calls one of
these, so a laptop runs exactly what CI runs. Shell work uses
[smop](https://docs.rs/smop). Design: [ADR-051](../docs/adr/051-ci-on-xtask-smop.md).

```text
cargo xtask ci                          # Fast Gates: fmt check, clippy, unit tests, rustdoc fences, doc tests
cargo xtask fmt [--check]
cargo xtask clippy
cargo xtask test <suite> [--exclude C]  # unit, doc, no-default, default, all-features, smoke,
                                        # sync-postgres, sync-durable
cargo xtask build [--exclude C]
cargo xtask rustdoc-fences
cargo xtask onramp <check|all>          # version-pins, readme-snippets, examples-table, ...
cargo xtask folio <scan|all>            # surfaces, vantage, links
cargo xtask cleanroom
cargo xtask create-shard-db             # CI Postgres service only
cargo xtask install <tool>              # tarpaulin, mutants, audit, deny
cargo xtask coverage <unit|postgres|report>
cargo xtask mutants <run|summary>
cargo xtask audit <json|check|summary|gate>
cargo xtask deny
cargo xtask live <test TIER|write-jwt-key|remove-jwt-key>
cargo xtask release <publish [--dry-run]|notes [--tag T]>
```

`cargo xtask <task> --help` describes each one. Outside Actions, step outputs and job
summaries print to stdout instead of the runner's files.

## Adding a task

1. Add a function in `src/tasks.rs` that returns the `Step` (or steps).
2. Add a test that pins its command line.
3. Wire it into the `Task` enum in `src/main.rs`, then call it from the workflow.
