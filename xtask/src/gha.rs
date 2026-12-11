//! GitHub Actions file commands: step outputs, job env and the job summary.
//!
//! Each writes to the file the runner names in `$GITHUB_OUTPUT`, `$GITHUB_ENV`
//! or `$GITHUB_STEP_SUMMARY`. Outside Actions (no such variable) the text goes
//! to stdout, so every task also works on a laptop.

use std::path::{Path, PathBuf};

use smop::prelude::*;

/// Sets a step output (`steps.<id>.outputs.<key>`).
///
/// # Errors
///
/// The output file cannot be written.
pub fn set_output(key: &str, value: &str) -> Result<()> {
    append(
        target("GITHUB_OUTPUT").as_deref(),
        &format!("{key}={value}\n"),
    )
}

/// Sets an environment variable for the job's later steps.
///
/// # Errors
///
/// The env file cannot be written.
pub fn set_env(key: &str, value: &str) -> Result<()> {
    append(target("GITHUB_ENV").as_deref(), &format!("{key}={value}\n"))
}

/// Appends Markdown to the job summary.
///
/// # Errors
///
/// The summary file cannot be written.
pub fn summary(markdown: &str) -> Result<()> {
    append(target("GITHUB_STEP_SUMMARY").as_deref(), markdown)
}

/// The file a file command writes to, if the runner set one.
fn target(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Appends `text` to `file`, or prints it when there is no file.
fn append(file: Option<&Path>, text: &str) -> Result<()> {
    file.map_or_else(
        || {
            print!("{text}");
            Ok(())
        },
        |path| fs::append(path, text),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_adds_to_the_file() -> Result<()> {
        let dir = fs::temp_dir()?;
        let file = dir.path().join("out");
        append(Some(&file), "a=1\n")?;
        append(Some(&file), "b=2\n")?;
        assert_eq!(fs::read_string(&file)?, "a=1\nb=2\n");
        Ok(())
    }

    #[test]
    fn append_without_a_file_prints() -> Result<()> {
        append(None, "")
    }

    #[test]
    fn file_commands_work_outside_actions() -> Result<()> {
        // Under `cargo test` these variables are unset unless the tests
        // themselves run in Actions; both paths must succeed.
        set_output("xtask_test", "1")?;
        set_env("XTASK_TEST", "1")?;
        summary("")
    }
}
