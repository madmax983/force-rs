//! Release tasks: publishing to crates.io and GitHub release notes.

use std::path::Path;
use std::time::Duration;

use smop::prelude::*;

use crate::step::Step;

/// Crates published by the release workflow, in dependency order.
pub const PUBLISH_ORDER: [&str; 3] = ["force", "force-pubsub", "force-sync"];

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
pub fn publish_step(krate: &str, dry_run: bool) -> Step {
    let step = Step::cargo(["publish", "-p", krate]);
    if dry_run {
        step.args(["--dry-run"])
    } else {
        step
    }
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

/// Publishes [`PUBLISH_ORDER`]. A dry run packages and verifies every crate.
/// A real run skips versions already on crates.io and waits for the index
/// after each upload that a later crate depends on.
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
    for (index, krate) in PUBLISH_ORDER.iter().enumerate() {
        if !dry_run && is_published(root, krate, &version)? {
            println!("{krate} {version} is already published; skipping upload.");
            continue;
        }
        publish_step(krate, dry_run).run(root)?;
        if !dry_run && index + 1 < PUBLISH_ORDER.len() {
            println!("Waiting {}s for the crates.io index", INDEX_WAIT.as_secs());
            std::thread::sleep(INDEX_WAIT);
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
            publish_step("force", true).to_string(),
            "cargo publish -p force --dry-run"
        );
        assert_eq!(
            publish_step("force-sync", false).to_string(),
            "cargo publish -p force-sync"
        );
        assert_eq!(PUBLISH_ORDER, ["force", "force-pubsub", "force-sync"]);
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
