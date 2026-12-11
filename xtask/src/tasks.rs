//! The commands behind each CI step, as [`Step`] data.
//!
//! Every function here is pure: it returns the command line, and `main` runs
//! it. The tests pin each command line to what the workflows ran before they
//! moved onto `cargo xtask`, so CI behaviour stays the same.

use smop::cli::{ValueEnum, clap};

use crate::step::Step;

/// `cargo fmt --all`, or only check with `--check`.
pub fn fmt(check: bool) -> Step {
    let step = Step::cargo(["fmt", "--all"]);
    if check {
        step.args(["--", "--check"])
    } else {
        step
    }
}

/// Clippy over every crate, feature and target, warnings denied.
pub fn clippy() -> Step {
    Step::cargo([
        "clippy",
        "--workspace",
        "--all-features",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ])
}

/// A named `cargo test` run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Suite {
    /// Lib and integration tests, all features, one thread (Fast Gates).
    Unit,
    /// Doc tests, all features.
    Doc,
    /// Every test with no default features.
    NoDefault,
    /// Every test with default features.
    Default,
    /// Every test with all features, one thread.
    AllFeatures,
    /// Lib tests only, all features (cross-platform smoke).
    Smoke,
    /// force-sync's `#[ignore]` Postgres tests.
    SyncPostgres,
    /// force-sync's `durable` (autumn-harvest) Postgres tests.
    SyncDurable,
}

impl Suite {
    /// Whether the suite runs the whole workspace, so `--exclude` applies.
    const fn is_workspace(self) -> bool {
        !matches!(self, Self::SyncPostgres | Self::SyncDurable)
    }
}

/// The `cargo test` command for `suite`, leaving out `exclude` crates.
///
/// # Errors
///
/// `exclude` is set for a suite that runs one package.
pub fn test(suite: Suite, exclude: &[String]) -> Result<Step, String> {
    if !exclude.is_empty() && !suite.is_workspace() {
        return Err(format!(
            "`--exclude` only applies to workspace suites, not {suite:?}"
        ));
    }
    let workspace = || Step::cargo(["test", "--workspace"]).args(excludes(exclude));
    Ok(match suite {
        Suite::Unit => workspace().args([
            "--all-features",
            "--lib",
            "--tests",
            "--",
            "--test-threads=1",
        ]),
        Suite::Doc => workspace().args(["--all-features", "--doc"]),
        Suite::NoDefault => workspace().args(["--no-default-features"]),
        Suite::Default => workspace(),
        Suite::AllFeatures => workspace().args(["--all-features", "--", "--test-threads=1"]),
        Suite::Smoke => workspace().args(["--all-features", "--lib"]),
        Suite::SyncPostgres => Step::cargo([
            "test",
            "-p",
            "force-sync",
            "--",
            "--ignored",
            "--test-threads=1",
        ]),
        // `--lib --tests` skips doctests: autumn-harvest macros emit an
        // `ignore` doc fence on every `*_info()` fn that `--ignored` would run.
        Suite::SyncDurable => Step::cargo([
            "test",
            "-p",
            "force-sync",
            "--features",
            "durable",
            "--lib",
            "--tests",
            "--",
            "--ignored",
            "--test-threads=1",
        ]),
    })
}

/// `cargo build` of the whole workspace with all features.
pub fn build(exclude: &[String]) -> Step {
    Step::cargo(["build", "--workspace"])
        .args(excludes(exclude))
        .args(["--all-features"])
}

fn excludes(crates: &[String]) -> Vec<String> {
    crates
        .iter()
        .flat_map(|name| ["--exclude".to_owned(), name.clone()])
        .collect()
}

/// Refuses ```` ```ignore ```` rustdoc examples.
pub fn rustdoc_fences() -> Step {
    python("scripts/onramp/check_rustdoc_fences.py")
}

/// One onramp docs check (the "Onramp (README snippet CI)" job).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Onramp {
    /// README/docs `force` version pins match the workspace version.
    VersionPins,
    /// Every runnable README code sample compiles.
    ReadmeSnippets,
    /// Every README "More Examples" row compiles with its feature flag.
    ExamplesTable,
    /// The getting-started feature-flag matrix matches Cargo.toml.
    FeatureMatrix,
    /// Every auth-flow-guide fragment compiles.
    AuthFragments,
    /// Every upgrade-guide "after" fragment compiles.
    UpgradeFragments,
    /// Every operations-guide fragment compiles.
    OperationsFragments,
    /// Every `use force::` import in the guides resolves.
    GuideImports,
    /// Every surface-guide rust fence compiles.
    SurfaceFragments,
    /// The agent skill compiles and covers every surface.
    Skill,
    /// Every Markdown rust fence has a harness or an exemption.
    DocFencesAudit,
    /// Every crate-README / examples-README / guide rust fence compiles.
    DocFencesCompile,
    /// All of the above, in CI order.
    All,
}

impl Onramp {
    /// Every single check, in the order CI runs them.
    const ORDER: [Self; 12] = [
        Self::VersionPins,
        Self::ReadmeSnippets,
        Self::ExamplesTable,
        Self::FeatureMatrix,
        Self::AuthFragments,
        Self::UpgradeFragments,
        Self::OperationsFragments,
        Self::GuideImports,
        Self::SurfaceFragments,
        Self::Skill,
        Self::DocFencesAudit,
        Self::DocFencesCompile,
    ];
}

/// The commands for an onramp check (`All` expands to every check).
pub fn onramp(check: Onramp) -> Vec<Step> {
    let step = match check {
        Onramp::All => return Onramp::ORDER.into_iter().flat_map(onramp).collect(),
        Onramp::VersionPins => bash("scripts/onramp/check_version_pins.sh"),
        Onramp::ReadmeSnippets => bash("scripts/onramp/compile_readme_snippets.sh"),
        Onramp::ExamplesTable => python("scripts/onramp/check_examples_table.py"),
        Onramp::FeatureMatrix => python("scripts/onramp/check_feature_matrix.py"),
        Onramp::AuthFragments => bash("scripts/onramp/compile_auth_flow_fragments.sh"),
        Onramp::UpgradeFragments => bash("scripts/onramp/compile_upgrade_fragments.sh"),
        Onramp::OperationsFragments => bash("scripts/onramp/compile_operations_fragments.sh"),
        Onramp::GuideImports => python("scripts/onramp/check_guide_imports.py"),
        Onramp::SurfaceFragments => python("scripts/onramp/compile_surface_fragments.py"),
        Onramp::Skill => python("scripts/onramp/check_skill.py"),
        Onramp::DocFencesAudit => python("scripts/onramp/compile_doc_fences.py").args(["audit"]),
        Onramp::DocFencesCompile => {
            python("scripts/onramp/compile_doc_fences.py").args(["compile"])
        }
    };
    vec![step]
}

/// One folio docs-drift scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Folio {
    /// docs/guide/surfaces/README.md against shipped client accessors.
    Surfaces,
    /// docs/vantage/ backlog specs against shipped surfaces.
    Vantage,
    /// Corpus internal links and root-reachability of every docs page.
    Links,
    /// All three scans.
    All,
}

/// The commands for a folio scan (`All` expands to every scan).
pub fn folio(check: Folio) -> Vec<Step> {
    match check {
        Folio::Surfaces => vec![python("scripts/folio/surfaces_drift_scan.py")],
        Folio::Vantage => vec![python("scripts/folio/vantage_backlog_drift_scan.py")],
        Folio::Links => vec![python("scripts/folio/link_orphan_scan.py")],
        Folio::All => [Folio::Surfaces, Folio::Vantage, Folio::Links]
            .into_iter()
            .flat_map(folio)
            .collect(),
    }
}

/// The clean-room quickstart against the published crate.
pub fn cleanroom() -> Step {
    bash("scripts/onramp/cleanroom_quickstart.sh")
}

/// Creates the second harvest shard database on the CI Postgres service.
pub fn create_shard_db() -> Step {
    Step::tool(
        "psql",
        [
            "-h",
            "127.0.0.1",
            "-U",
            "postgres",
            "-c",
            "create database force_sync_test_shard1",
        ],
    )
    .env("PGPASSWORD", "postgres")
}

/// A cargo subcommand CI installs before use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Tool {
    /// `cargo-tarpaulin` (coverage).
    Tarpaulin,
    /// `cargo-mutants` (mutation testing).
    Mutants,
    /// `cargo-audit` (`RustSec` advisories).
    Audit,
    /// `cargo-deny` (licenses, bans, sources).
    Deny,
}

/// `cargo install <tool> --locked`.
pub fn install(tool: Tool) -> Step {
    let name = match tool {
        Tool::Tarpaulin => "cargo-tarpaulin",
        Tool::Mutants => "cargo-mutants",
        Tool::Audit => "cargo-audit",
        Tool::Deny => "cargo-deny",
    };
    Step::cargo(["install", name, "--locked"])
}

/// Workspace coverage with tarpaulin's default (ptrace) engine.
pub fn coverage_unit() -> Step {
    Step::cargo([
        "tarpaulin",
        "--workspace",
        "--all-features",
        "--timeout",
        "600",
        "--exclude-files",
        "vendor/*",
        "--out",
        "Xml",
        "--out",
        "Html",
        "--output-dir",
        "./coverage",
        "--",
        "--test-threads",
        "1",
    ])
}

/// force-sync Postgres coverage. The ptrace engine segfaults on the harvest
/// worker threads, so this run uses the LLVM engine.
pub fn coverage_postgres() -> Step {
    Step::cargo([
        "tarpaulin",
        "--engine",
        "llvm",
        "-p",
        "force-sync",
        "--features",
        "durable",
        "--timeout",
        "600",
        "--exclude-files",
        "vendor/*",
        "--out",
        "Xml",
        "--output-dir",
        "./coverage-postgres",
        "--",
        "--ignored",
        "--test-threads",
        "1",
    ])
}

/// Mutation testing over the workspace, leaving out xtask itself.
pub fn mutants() -> Step {
    Step::cargo([
        "mutants",
        "--no-shuffle",
        "-j",
        "2",
        "--workspace",
        "--all-features",
        "--exclude",
        "xtask/**",
        "--",
        "--all-targets",
    ])
}

/// `cargo audit --json`, written to `audit-results.json`.
pub fn audit_json() -> Step {
    Step::cargo(["audit", "--json"]).stdout_file("audit-results.json")
}

/// `cargo audit` (plain report, for the job summary).
pub fn audit_report() -> Step {
    Step::cargo(["audit"])
}

/// `cargo audit --deny warnings`.
pub fn audit_deny() -> Step {
    Step::cargo(["audit", "--deny", "warnings"])
}

/// `cargo deny check`.
pub fn deny() -> Step {
    Step::cargo(["deny", "check"])
}

/// One nightly live-contract tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Tier {
    /// force `live_salesforce`.
    Salesforce,
    /// force `live_core`.
    Core,
    /// force `live_special`.
    Special,
    /// force `live_soap`.
    Soap,
    /// force `live_account_engagement`.
    AccountEngagement,
    /// force-marketingcloud `live_marketingcloud`.
    Marketingcloud,
    /// force-pubsub `live_salesforce_pubsub`.
    Pubsub,
    /// force-sync `live_cdc` (durable).
    SyncCdc,
    /// The read-only examples in crates/force/examples.
    Examples,
}

/// The command for a live-contract tier.
pub fn live(tier: Tier) -> Step {
    let force = |test: &str| {
        Step::cargo(["test", "-p", "force", "--all-features", "--test", test]).args([
            "--",
            "--ignored",
            "--test-threads=1",
        ])
    };
    let package = |package: &str, test: &str| {
        Step::cargo(["test", "-p", package, "--test", test]).args([
            "--",
            "--ignored",
            "--test-threads=1",
        ])
    };
    match tier {
        Tier::Salesforce => force("live_salesforce"),
        Tier::Core => force("live_core"),
        Tier::Special => force("live_special"),
        Tier::Soap => force("live_soap"),
        Tier::AccountEngagement => force("live_account_engagement"),
        Tier::Marketingcloud => package("force-marketingcloud", "live_marketingcloud"),
        Tier::Pubsub => package("force-pubsub", "live_salesforce_pubsub"),
        Tier::SyncCdc => Step::cargo([
            "test",
            "-p",
            "force-sync",
            "--features",
            "durable",
            "--test",
            "live_cdc",
            "--",
            "--ignored",
            "--test-threads=1",
        ]),
        Tier::Examples => bash("scripts/onramp/run_live_examples.sh"),
    }
}

fn python(script: &str) -> Step {
    Step::tool("python3", [script])
}

fn bash(script: &str) -> Step {
    Step::tool("bash", [script])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(step: &Step) -> String {
        step.to_string()
    }

    fn lines(steps: &[Step]) -> Vec<String> {
        steps.iter().map(ToString::to_string).collect()
    }

    fn ex(name: &str) -> Vec<String> {
        vec![name.to_owned()]
    }

    #[test]
    fn fast_gates_commands_match_the_old_workflow() -> Result<(), String> {
        assert_eq!(line(&fmt(true)), "cargo fmt --all -- --check");
        assert_eq!(line(&fmt(false)), "cargo fmt --all");
        assert_eq!(
            line(&clippy()),
            "cargo clippy --workspace --all-features --all-targets -- -D warnings"
        );
        assert_eq!(
            line(&test(Suite::Unit, &[])?),
            "cargo test --workspace --all-features --lib --tests -- --test-threads=1"
        );
        assert_eq!(
            line(&test(Suite::Doc, &[])?),
            "cargo test --workspace --all-features --doc"
        );
        assert_eq!(
            line(&rustdoc_fences()),
            "python3 scripts/onramp/check_rustdoc_fences.py"
        );
        Ok(())
    }

    #[test]
    fn matrix_suites_take_excludes() -> Result<(), String> {
        let sync = ex("force-sync");
        assert_eq!(
            line(&test(Suite::NoDefault, &sync)?),
            "cargo test --workspace --exclude force-sync --no-default-features"
        );
        assert_eq!(line(&test(Suite::Default, &[])?), "cargo test --workspace");
        assert_eq!(
            line(&test(Suite::AllFeatures, &sync)?),
            "cargo test --workspace --exclude force-sync --all-features -- --test-threads=1"
        );
        assert_eq!(
            line(&test(Suite::Doc, &sync)?),
            "cargo test --workspace --exclude force-sync --all-features --doc"
        );
        assert_eq!(
            line(&test(Suite::Smoke, &[])?),
            "cargo test --workspace --all-features --lib"
        );
        Ok(())
    }

    #[test]
    fn package_suites_refuse_excludes() -> Result<(), String> {
        assert!(test(Suite::SyncPostgres, &ex("force")).is_err());
        assert!(test(Suite::SyncDurable, &ex("force")).is_err());
        assert_eq!(
            line(&test(Suite::SyncPostgres, &[])?),
            "cargo test -p force-sync -- --ignored --test-threads=1"
        );
        assert_eq!(
            line(&test(Suite::SyncDurable, &[])?),
            "cargo test -p force-sync --features durable --lib --tests -- --ignored --test-threads=1"
        );
        Ok(())
    }

    #[test]
    fn build_places_excludes_before_features() {
        assert_eq!(line(&build(&[])), "cargo build --workspace --all-features");
        assert_eq!(
            line(&build(&ex("force-fuzz"))),
            "cargo build --workspace --exclude force-fuzz --all-features"
        );
    }

    #[test]
    fn onramp_all_runs_every_check_in_ci_order() {
        assert_eq!(
            lines(&onramp(Onramp::All)),
            [
                "bash scripts/onramp/check_version_pins.sh",
                "bash scripts/onramp/compile_readme_snippets.sh",
                "python3 scripts/onramp/check_examples_table.py",
                "python3 scripts/onramp/check_feature_matrix.py",
                "bash scripts/onramp/compile_auth_flow_fragments.sh",
                "bash scripts/onramp/compile_upgrade_fragments.sh",
                "bash scripts/onramp/compile_operations_fragments.sh",
                "python3 scripts/onramp/check_guide_imports.py",
                "python3 scripts/onramp/compile_surface_fragments.py",
                "python3 scripts/onramp/check_skill.py",
                "python3 scripts/onramp/compile_doc_fences.py audit",
                "python3 scripts/onramp/compile_doc_fences.py compile",
            ]
        );
        assert_eq!(onramp(Onramp::Skill).len(), 1);
    }

    #[test]
    fn folio_all_runs_the_three_scans() {
        assert_eq!(
            lines(&folio(Folio::All)),
            [
                "python3 scripts/folio/surfaces_drift_scan.py",
                "python3 scripts/folio/vantage_backlog_drift_scan.py",
                "python3 scripts/folio/link_orphan_scan.py",
            ]
        );
        assert_eq!(
            lines(&folio(Folio::Links)),
            ["python3 scripts/folio/link_orphan_scan.py"]
        );
    }

    #[test]
    fn service_and_tool_commands() {
        assert_eq!(
            line(&create_shard_db()),
            "psql -h 127.0.0.1 -U postgres -c create database force_sync_test_shard1"
        );
        assert_eq!(
            create_shard_db().env,
            vec![("PGPASSWORD".into(), "postgres".into())]
        );
        assert_eq!(
            line(&install(Tool::Tarpaulin)),
            "cargo install cargo-tarpaulin --locked"
        );
        assert_eq!(
            line(&install(Tool::Mutants)),
            "cargo install cargo-mutants --locked"
        );
        assert_eq!(
            line(&install(Tool::Audit)),
            "cargo install cargo-audit --locked"
        );
        assert_eq!(
            line(&install(Tool::Deny)),
            "cargo install cargo-deny --locked"
        );
        assert_eq!(line(&deny()), "cargo deny check");
        assert_eq!(
            line(&audit_json()),
            "cargo audit --json > audit-results.json"
        );
        assert_eq!(line(&audit_deny()), "cargo audit --deny warnings");
        assert_eq!(line(&audit_report()), "cargo audit");
        assert_eq!(
            line(&cleanroom()),
            "bash scripts/onramp/cleanroom_quickstart.sh"
        );
    }

    #[test]
    fn coverage_and_mutants_commands() {
        assert_eq!(
            line(&coverage_unit()),
            "cargo tarpaulin --workspace --all-features --timeout 600 --exclude-files vendor/* \
             --out Xml --out Html --output-dir ./coverage -- --test-threads 1"
        );
        assert_eq!(
            line(&coverage_postgres()),
            "cargo tarpaulin --engine llvm -p force-sync --features durable --timeout 600 \
             --exclude-files vendor/* --out Xml --output-dir ./coverage-postgres -- --ignored \
             --test-threads 1"
        );
        assert_eq!(
            line(&mutants()),
            "cargo mutants --no-shuffle -j 2 --workspace --all-features --exclude xtask/** -- \
             --all-targets"
        );
    }

    #[test]
    fn live_tiers_match_the_nightly_workflow() {
        let tail = "-- --ignored --test-threads=1";
        assert_eq!(
            line(&live(Tier::Salesforce)),
            format!("cargo test -p force --all-features --test live_salesforce {tail}")
        );
        for (tier, test) in [
            (Tier::Core, "live_core"),
            (Tier::Special, "live_special"),
            (Tier::Soap, "live_soap"),
            (Tier::AccountEngagement, "live_account_engagement"),
        ] {
            assert_eq!(
                line(&live(tier)),
                format!("cargo test -p force --all-features --test {test} {tail}")
            );
        }
        assert_eq!(
            line(&live(Tier::Marketingcloud)),
            format!("cargo test -p force-marketingcloud --test live_marketingcloud {tail}")
        );
        assert_eq!(
            line(&live(Tier::Pubsub)),
            format!("cargo test -p force-pubsub --test live_salesforce_pubsub {tail}")
        );
        assert_eq!(
            line(&live(Tier::SyncCdc)),
            format!("cargo test -p force-sync --features durable --test live_cdc {tail}")
        );
        assert_eq!(
            line(&live(Tier::Examples)),
            "bash scripts/onramp/run_live_examples.sh"
        );
    }
}
