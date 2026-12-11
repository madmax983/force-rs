//! `cargo xtask`: the force-rs workspace's CI and maintenance tasks.
//!
//! Every GitHub Actions step that does work calls `cargo xtask <task>`, so CI
//! and a laptop run the same commands. Run `cargo xtask --help` for the list.
//! Shell work goes through [smop](https://docs.rs/smop). See ADR-051.

mod gha;
mod live;
mod release;
mod report;
mod step;
mod tasks;

use std::path::{Path, PathBuf};

use smop::prelude::*;

use crate::step::run_all;
use crate::tasks::{Folio, Onramp, Suite, Tier, Tool};

/// force-rs CI and maintenance tasks.
#[derive(Debug, Parser)]
#[command(name = "cargo xtask", about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

/// A task.
#[derive(Debug, Subcommand)]
enum Task {
    /// The Fast Gates job locally: fmt check, clippy, unit tests, rustdoc
    /// fences, doc tests.
    Ci,
    /// `cargo fmt --all`.
    Fmt {
        /// Only check, do not rewrite files.
        #[arg(long)]
        check: bool,
    },
    /// Clippy over every crate, feature and target, warnings denied.
    Clippy,
    /// A named `cargo test` run.
    Test {
        /// Which tests.
        #[arg(value_enum)]
        suite: Suite,
        /// Leave a crate out (workspace suites only). Repeatable.
        #[arg(long, value_name = "CRATE")]
        exclude: Vec<String>,
    },
    /// Build the workspace with all features.
    Build {
        /// Leave a crate out. Repeatable.
        #[arg(long, value_name = "CRATE")]
        exclude: Vec<String>,
    },
    /// Refuse `ignore`d rustdoc examples.
    RustdocFences,
    /// An onramp docs check (README/guide snippets, skill, doc fences).
    Onramp {
        /// Which check.
        #[arg(value_enum)]
        check: Onramp,
    },
    /// A folio docs-drift scan.
    Folio {
        /// Which scan.
        #[arg(value_enum)]
        check: Folio,
    },
    /// The clean-room quickstart against the published crate.
    Cleanroom,
    /// Create the second harvest shard database on the CI Postgres.
    CreateShardDb,
    /// `cargo install <tool> --locked`.
    Install {
        /// Which tool.
        #[arg(value_enum)]
        tool: Tool,
    },
    /// Coverage with cargo-tarpaulin.
    #[command(subcommand)]
    Coverage(Coverage),
    /// Mutation testing with cargo-mutants.
    #[command(subcommand)]
    Mutants(Mutants),
    /// `RustSec` advisories with cargo-audit.
    #[command(subcommand)]
    Audit(Audit),
    /// Licenses, bans and sources with cargo-deny.
    Deny,
    /// The nightly live-contract tests.
    #[command(subcommand)]
    Live(Live),
    /// Publishing and release notes.
    #[command(subcommand)]
    Release(Release),
}

/// Coverage tasks.
#[derive(Debug, Clone, Copy, Subcommand)]
enum Coverage {
    /// Workspace coverage into ./coverage (XML + HTML).
    Unit,
    /// force-sync Postgres coverage into ./coverage-postgres (LLVM engine).
    Postgres,
    /// Set the `percentage` output and write the job summary.
    Report,
}

/// Mutation-testing tasks.
#[derive(Debug, Clone, Copy, Subcommand)]
enum Mutants {
    /// Run cargo-mutants over the workspace.
    Run,
    /// Write the job summary.
    Summary,
}

/// Security-audit tasks.
#[derive(Debug, Subcommand)]
enum Audit {
    /// Write `cargo audit --json` to audit-results.json.
    Json,
    /// Run `cargo audit --deny warnings` and set the `status` output
    /// (`passed` or `failed`) without failing.
    Check,
    /// Write the job summary for a `check` status.
    Summary {
        /// The `status` output of `check`.
        #[arg(long)]
        status: String,
    },
    /// Fail unless the `check` status is `passed`.
    Gate {
        /// The `status` output of `check`.
        #[arg(long)]
        status: String,
    },
}

/// Live-contract tasks.
#[derive(Debug, Subcommand)]
enum Live {
    /// Run one live tier.
    Test {
        /// Which tier.
        #[arg(value_enum)]
        tier: Tier,
    },
    /// Write `$SF_JWT_PRIVATE_KEY` to the key file and export its path.
    WriteJwtKey,
    /// Remove the key file.
    RemoveJwtKey,
}

/// Release tasks.
#[derive(Debug, Subcommand)]
enum Release {
    /// Publish force, force-pubsub and force-sync in dependency order.
    Publish {
        /// Package and verify only; upload nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Write the GitHub release notes for a tag from CHANGELOG.md and set the
    /// `version` output.
    Notes {
        /// The tag, such as `v0.6.0` (default: from `$GITHUB_REF`).
        #[arg(long)]
        tag: Option<String>,
        /// Where to write the notes.
        #[arg(long, default_value = "/tmp/release_notes.md")]
        out: PathBuf,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    run(cli.task, &workspace_root())
}

/// The workspace root: xtask lives one level below it. Taken from the build
/// rather than `cargo locate-project`, which would repeat every manifest
/// warning on each task.
fn workspace_root() -> PathBuf {
    let xtask = Path::new(env!("CARGO_MANIFEST_DIR"));
    xtask.parent().unwrap_or(xtask).to_path_buf()
}

fn run(task: Task, root: &Path) -> Result<()> {
    match task {
        Task::Ci => run_all(
            &[
                tasks::fmt(true),
                tasks::clippy(),
                tasks::test(Suite::Unit, &[]).map_err(|e| anyhow!(e))?,
                tasks::rustdoc_fences(),
                tasks::test(Suite::Doc, &[]).map_err(|e| anyhow!(e))?,
            ],
            root,
        ),
        Task::Fmt { check } => tasks::fmt(check).run(root),
        Task::Clippy => tasks::clippy().run(root),
        Task::Test { suite, exclude } => tasks::test(suite, &exclude)
            .map_err(|e| anyhow!(e))?
            .run(root),
        Task::Build { exclude } => tasks::build(&exclude).run(root),
        Task::RustdocFences => tasks::rustdoc_fences().run(root),
        Task::Onramp { check } => run_all(&tasks::onramp(check), root),
        Task::Folio { check } => run_all(&tasks::folio(check), root),
        Task::Cleanroom => tasks::cleanroom().run(root),
        Task::CreateShardDb => tasks::create_shard_db().run(root),
        Task::Install { tool } => tasks::install(tool).run(root),
        Task::Coverage(cmd) => coverage(cmd, root),
        Task::Mutants(cmd) => mutants(cmd, root),
        Task::Audit(cmd) => audit(cmd, root),
        Task::Deny => {
            let result = tasks::deny().run(root);
            gha::summary(report::DENY_SUMMARY)?;
            result
        }
        Task::Live(cmd) => match cmd {
            Live::Test { tier } => tasks::live(tier).run(root),
            Live::WriteJwtKey => live::write_key(Path::new(live::KEY_PATH)),
            Live::RemoveJwtKey => live::remove_key(Path::new(live::KEY_PATH)),
        },
        Task::Release(cmd) => match cmd {
            Release::Publish { dry_run } => release::publish(root, dry_run),
            Release::Notes { tag, out } => release_notes(root, tag, &out),
        },
    }
}

fn coverage(cmd: Coverage, root: &Path) -> Result<()> {
    match cmd {
        Coverage::Unit => tasks::coverage_unit().run(root),
        Coverage::Postgres => tasks::coverage_postgres().run(root),
        Coverage::Report => {
            let report = root.join("coverage/cobertura.xml");
            let rate = if report.exists() {
                report::line_rate(&fs::read_string(&report)?)
            } else {
                None
            };
            let pct = report::percentage(rate);
            println!("Coverage: {pct}%");
            gha::set_output("percentage", &pct)?;
            gha::summary(&report::coverage_summary(rate))
        }
    }
}

fn mutants(cmd: Mutants, root: &Path) -> Result<()> {
    match cmd {
        Mutants::Run => tasks::mutants().run(root),
        Mutants::Summary => {
            let report = ["mutants.out/outcomes.json", "mutants.out.json"]
                .into_iter()
                .map(|name| root.join(name))
                .find(|path| path.exists())
                .map(fs::read_string)
                .transpose()?;
            gha::summary(&report::mutants_summary(report.as_deref()))
        }
    }
}

fn audit(cmd: Audit, root: &Path) -> Result<()> {
    match cmd {
        Audit::Json => tasks::audit_json().run(root),
        Audit::Check => {
            let passed = tasks::audit_deny().passes(root)?;
            gha::set_output("status", if passed { "passed" } else { "failed" })
        }
        Audit::Summary { status } => {
            let passed = status == "passed";
            let details = if passed {
                String::new()
            } else {
                let captured = sh::cargo()
                    .arg("audit")
                    .dir(root)
                    .stderr_to_stdout()
                    .output_raw()?;
                String::from_utf8_lossy(&captured.stdout).into_owned()
            };
            gha::summary(&report::audit_summary(passed, &details))
        }
        Audit::Gate { status } => {
            ensure!(
                status == "passed",
                "cargo audit found unignored advisories (see job summary)"
            );
            Ok(())
        }
    }
}

fn release_notes(root: &Path, tag: Option<String>, out: &Path) -> Result<()> {
    let tag = match tag {
        Some(tag) => tag,
        None => release::tag_from_ref(&env::var::<String>("GITHUB_REF")?).to_owned(),
    };
    let changelog = fs::read_string(root.join("CHANGELOG.md"))?;
    fs::write_string(out, release::release_notes(&changelog, &tag))?;
    gha::set_output("version", &tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_root_holds_the_workspace_manifest() -> Result<()> {
        let manifest = fs::read_string(workspace_root().join("Cargo.toml"))?;
        ensure!(manifest.contains("[workspace]"));
        Ok(())
    }

    #[test]
    fn cli_parses_ci_invocations() -> Result<()> {
        for line in [
            "xtask fmt --check",
            "xtask test no-default --exclude force-sync",
            "xtask test all-features",
            "xtask build --exclude force-fuzz",
            "xtask onramp doc-fences-audit",
            "xtask folio links",
            "xtask install tarpaulin",
            "xtask coverage report",
            "xtask mutants summary",
            "xtask audit summary --status failed",
            "xtask live test account-engagement",
            "xtask live write-jwt-key",
            "xtask release publish --dry-run",
            "xtask release notes --tag v0.6.0",
        ] {
            Cli::try_parse_from(line.split(' ')).with_context(|| line.to_owned())?;
        }
        ensure!(Cli::try_parse_from(["xtask", "test", "nope"]).is_err());
        Ok(())
    }

    #[test]
    fn local_only_tasks_run() -> Result<()> {
        let root = workspace_root();
        let dir = fs::temp_dir()?;
        let notes = dir.path().join("notes.md");
        release_notes(&root, Some("v0.0.0-none".to_owned()), &notes)?;
        ensure!(fs::read_string(&notes)? == "Release v0.0.0-none\n");
        run(
            Task::Audit(Audit::Gate {
                status: "passed".into(),
            }),
            &root,
        )?;
        ensure!(
            run(
                Task::Audit(Audit::Gate {
                    status: "failed".into()
                }),
                &root
            )
            .is_err()
        );
        run(
            Task::Audit(Audit::Summary {
                status: "passed".into(),
            }),
            &root,
        )?;
        run(Task::Mutants(Mutants::Summary), &root)?;
        Ok(())
    }
}
