//! Release tasks: publishing to crates.io and GitHub release notes.

use std::path::Path;
use std::time::Duration;

use smop::prelude::*;

use crate::step::Step;

/// Crates published by the release workflow, in dependency order.
pub const PUBLISH_ORDER: [&str; 4] = ["force-macros", "force", "force-pubsub", "force-sync"];

/// How long to wait for the crates.io index after an upload.
const INDEX_WAIT: Duration = Duration::from_secs(30);

/// The workspace version: the first `version = "…"` line of the root
/// Cargo.toml (the `[workspace.package]` one).
pub fn workspace_version(cargo_toml: &str) -> Option<String> {
    cargo_toml.lines().find_map(|line| {
        line.strip_prefix("version = \"")?
            .strip_suffix('"')
            .map(str::to_owned)
    })
}

/// The `cargo publish` command for `krate`.
pub fn publish_step(krate: &str) -> Step {
    Step::cargo(["publish", "-p", krate])
}

/// Packages and verifies every crate without uploading. It is one command
/// because cargo then resolves the crates against each other: alone, a crate
/// whose sibling is not on crates.io at this version yet does not resolve.
pub fn dry_run_step() -> Step {
    Step::cargo(["publish", "--dry-run"]).args(PUBLISH_ORDER.iter().flat_map(|krate| ["-p", krate]))
}

/// Whether `krate` `version` is already on crates.io.
fn is_published(root: &Path, krate: &str, version: &str) -> Result<bool> {
    let url = format!("https://crates.io/api/v1/crates/{krate}/{version}");
    Step::tool("curl", ["-fsSL", "-A", "force-rs-release-check", "-o"])
        .args([null_device(), url.as_str()])
        .passes(root)
}

const fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

/// One step of a publish run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Upload (or, in a dry run, package and verify) a crate.
    Publish(Step),
    /// The version is already on crates.io.
    Skip(&'static str),
    /// Wait for the crates.io index before the next crate.
    WaitForIndex,
}

/// What a publish run does, in order. A dry run packages and verifies every
/// crate. A real run skips versions already on crates.io and waits for the
/// index after each upload that a later crate depends on.
///
/// # Errors
///
/// `is_published` fails.
pub fn publish_plan(
    dry_run: bool,
    mut is_published: impl FnMut(&str) -> Result<bool>,
) -> Result<Vec<Action>> {
    if dry_run {
        return Ok(vec![Action::Publish(dry_run_step())]);
    }
    let mut plan = Vec::new();
    for (index, krate) in PUBLISH_ORDER.iter().enumerate() {
        if is_published(krate)? {
            plan.push(Action::Skip(krate));
            continue;
        }
        plan.push(Action::Publish(publish_step(krate)));
        if index + 1 < PUBLISH_ORDER.len() {
            plan.push(Action::WaitForIndex);
        }
    }
    Ok(plan)
}

/// Publishes [`PUBLISH_ORDER`] as [`publish_plan`] lays out.
///
/// # Errors
///
/// The version cannot be read, or a publish fails.
pub fn publish(root: &Path, dry_run: bool) -> Result<()> {
    let version = workspace_version(&fs::read_string(root.join("Cargo.toml"))?)
        .context("no `version = \"…\"` line in the root Cargo.toml")?;
    println!(
        "Running in {} mode for {version}",
        if dry_run { "DRY RUN" } else { "PUBLISH" }
    );
    let plan = publish_plan(dry_run, |krate| is_published(root, krate, &version))?;
    for action in plan {
        match action {
            Action::Publish(step) => step.run(root)?,
            Action::Skip(krate) => {
                println!("{krate} {version} is already published; skipping upload.");
            }
            Action::WaitForIndex => {
                println!("Waiting {}s for the crates.io index", INDEX_WAIT.as_secs());
                std::thread::sleep(INDEX_WAIT);
            }
        }
    }
    Ok(())
}

/// The CHANGELOG section for `semver` (without its `## [x.y.z]` heading),
/// or `None` when there is none or it is empty.
pub fn changelog_section(changelog: &str, semver: &str) -> Option<String> {
    let heading = format!("## [{semver}]");
    let mut lines = changelog.lines();
    lines.by_ref().find(|line| line.starts_with(&heading))?;
    let body: Vec<&str> = lines.take_while(|line| !line.starts_with("## [")).collect();
    let body = body.join("\n");
    let body = body.trim_end_matches('\n');
    (!body.is_empty()).then(|| body.to_owned())
}

/// The GitHub release notes for `tag` (`v1.2.3`), ending in a newline.
pub fn release_notes(changelog: &str, tag: &str) -> String {
    let semver = tag.strip_prefix('v').unwrap_or(tag);
    let notes = changelog_section(changelog, semver).unwrap_or_else(|| format!("Release {tag}"));
    format!("{notes}\n")
}

/// The tag name from `refs/tags/<tag>`, or the ref as given.
pub fn tag_from_ref(git_ref: &str) -> &str {
    git_ref.strip_prefix("refs/tags/").unwrap_or(git_ref)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANGELOG: &str = "# Changelog\n\n## [Unreleased]\n\n## [0.6.0] - 2026-12-01\n\n### Added\n- Thing\n\n## [0.5.0] - 2026-11-01\n- Old\n\n[0.6.0]: https://example\n";

    #[test]
    fn workspace_version_reads_the_first_version_line() {
        let toml = "[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"0.6.0\"\n[dependencies]\nversion = \"9\"\n";
        assert_eq!(workspace_version(toml).as_deref(), Some("0.6.0"));
        assert_eq!(workspace_version("[workspace]\n"), None);
    }

    #[test]
    fn root_manifest_has_a_version() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let toml = fs::read_string(root.join("Cargo.toml"))?;
        assert!(workspace_version(&toml).is_some());
        Ok(())
    }

    #[test]
    fn publish_steps() {
        assert_eq!(
            dry_run_step().to_string(),
            "cargo publish --dry-run -p force-macros -p force -p force-pubsub -p force-sync"
        );
        assert_eq!(
            publish_step("force-sync").to_string(),
            "cargo publish -p force-sync"
        );
        assert_eq!(
            PUBLISH_ORDER,
            ["force-macros", "force", "force-pubsub", "force-sync"]
        );
    }

    fn publishes(plan: &[Action]) -> Vec<String> {
        plan.iter()
            .map(|action| match action {
                Action::Publish(step) => step.to_string(),
                Action::Skip(krate) => format!("skip {krate}"),
                Action::WaitForIndex => "wait".to_owned(),
            })
            .collect()
    }

    #[test]
    fn dry_run_packages_every_crate_without_checking_or_waiting() -> Result<()> {
        let plan = publish_plan(true, |_| bail!("a dry run must not query crates.io"))?;
        assert_eq!(
            publishes(&plan),
            ["cargo publish --dry-run -p force-macros -p force -p force-pubsub -p force-sync"]
        );
        Ok(())
    }

    #[test]
    fn real_run_waits_between_uploads() -> Result<()> {
        let plan = publish_plan(false, |_| Ok(false))?;
        assert_eq!(
            publishes(&plan),
            [
                "cargo publish -p force-macros",
                "wait",
                "cargo publish -p force",
                "wait",
                "cargo publish -p force-pubsub",
                "wait",
                "cargo publish -p force-sync",
            ]
        );
        Ok(())
    }

    #[test]
    fn real_run_skips_published_crates() -> Result<()> {
        let plan = publish_plan(false, |krate| Ok(krate != "force-sync"))?;
        assert_eq!(
            publishes(&plan),
            [
                "skip force-macros",
                "skip force",
                "skip force-pubsub",
                "cargo publish -p force-sync"
            ]
        );
        assert!(publish_plan(false, |_| bail!("offline")).is_err());
        Ok(())
    }

    #[test]
    fn is_published_fails_closed_for_an_unknown_version() -> Result<()> {
        // curl -f exits non-zero for a 404 or no network; both read as
        // "not published", which makes a real run try the upload.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(!is_published(root, "force", "0.0.0-no-such-version")?);
        Ok(())
    }

    #[test]
    fn changelog_section_stops_at_the_next_release() {
        assert_eq!(
            changelog_section(CHANGELOG, "0.6.0").as_deref(),
            Some("\n### Added\n- Thing")
        );
        assert_eq!(
            changelog_section(CHANGELOG, "0.5.0").as_deref(),
            Some("- Old\n\n[0.6.0]: https://example")
        );
        assert_eq!(changelog_section(CHANGELOG, "Unreleased"), None);
        assert_eq!(changelog_section(CHANGELOG, "9.9.9"), None);
    }

    #[test]
    fn release_notes_fall_back_to_the_tag() {
        assert_eq!(release_notes(CHANGELOG, "v0.6.0"), "\n### Added\n- Thing\n");
        assert_eq!(release_notes(CHANGELOG, "v9.9.9"), "Release v9.9.9\n");
    }

    #[test]
    fn tag_from_ref_strips_the_prefix() {
        assert_eq!(tag_from_ref("refs/tags/v0.6.0"), "v0.6.0");
        assert_eq!(tag_from_ref("v0.6.0"), "v0.6.0");
    }
}
