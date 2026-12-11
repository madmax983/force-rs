//! A command to run, kept as plain data so tests can check the exact command
//! line each task runs without running it.

use std::fmt;
use std::path::{Path, PathBuf};

use smop::prelude::*;
use smop::sh;

/// The program a [`Step`] starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    /// The `cargo` that started xtask (`$CARGO`), or `cargo` on `PATH`.
    Cargo,
    /// Any other program on `PATH`, such as `python3`, `bash` or `psql`.
    Tool(&'static str),
}

/// One command: a program, its arguments and any extra environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The program to start.
    pub program: Program,
    /// The arguments, passed as-is (no shell).
    pub args: Vec<String>,
    /// Extra environment variables for this command only.
    pub env: Vec<(String, String)>,
    /// Send stdout to this file (relative to the workspace root), as `> file`.
    pub stdout_file: Option<PathBuf>,
}

impl Step {
    /// A `cargo` command.
    pub fn cargo<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::new(Program::Cargo, args)
    }

    /// A command for another program on `PATH`.
    pub fn tool<I, S>(program: &'static str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::new(Program::Tool(program), args)
    }

    fn new<I, S>(program: Program, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program,
            args: args.into_iter().map(Into::into).collect(),
            env: Vec::new(),
            stdout_file: None,
        }
    }

    /// Adds arguments at the end.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Sets an environment variable for this command.
    #[must_use]
    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.env.push((key.to_owned(), value.to_owned()));
        self
    }

    /// Sends stdout to `path` instead of the terminal.
    #[must_use]
    pub fn stdout_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.stdout_file = Some(path.into());
        self
    }

    /// Builds the smop command, run from `root` and echoed before it starts.
    fn command(&self, root: &Path) -> sh::CommandBuilder {
        let mut command = match self.program {
            Program::Cargo => sh::cargo(),
            Program::Tool(program) => sh::cmd(program),
        }
        .args(&self.args)
        .dir(root)
        .echo();
        for (key, value) in &self.env {
            command = command.env(key, value);
        }
        if let Some(path) = &self.stdout_file {
            command = command.stdout_file(root.join(path));
        }
        command
    }

    /// Runs the command and fails if it exits non-zero.
    ///
    /// # Errors
    ///
    /// The command does not start or exits non-zero.
    pub fn run(&self, root: &Path) -> Result<()> {
        self.command(root).run()
    }

    /// Runs the command and reports whether it exited zero. Its output still
    /// reaches the log.
    ///
    /// # Errors
    ///
    /// The command does not start.
    pub fn passes(&self, root: &Path) -> Result<bool> {
        Ok(self.command(root).status()?.success())
    }
}

impl Step {
    /// Runs the command and returns stdout and stderr together, whatever its
    /// exit code (as `cmd 2>&1`).
    ///
    /// # Errors
    ///
    /// The command does not start.
    pub fn combined_output(&self, root: &Path) -> Result<String> {
        let output = self.command(root).stderr_to_stdout().output_raw()?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let program = match self.program {
            Program::Cargo => "cargo",
            Program::Tool(program) => program,
        };
        f.write_str(program)?;
        for arg in &self.args {
            write!(f, " {arg}")?;
        }
        if let Some(path) = &self.stdout_file {
            write!(f, " > {}", path.display())?;
        }
        Ok(())
    }
}

/// Runs each step in order and stops at the first failure.
///
/// # Errors
///
/// A step fails.
pub fn run_all(steps: &[Step], root: &Path) -> Result<()> {
    steps.iter().try_for_each(|step| step.run(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_shows_the_command_line() {
        let step = Step::cargo(["fmt", "--all"]).args(["--", "--check"]);
        assert_eq!(step.to_string(), "cargo fmt --all -- --check");
    }

    #[test]
    fn display_shows_a_stdout_redirect() {
        let step = Step::cargo(["audit", "--json"]).stdout_file("audit-results.json");
        assert_eq!(step.to_string(), "cargo audit --json > audit-results.json");
    }

    #[test]
    fn env_is_kept_per_step() {
        let step = Step::tool("psql", ["-c", "select 1"]).env("PGPASSWORD", "postgres");
        assert_eq!(step.program, Program::Tool("psql"));
        assert_eq!(
            step.env,
            vec![("PGPASSWORD".to_owned(), "postgres".to_owned())]
        );
    }

    #[test]
    fn run_reports_failure_and_success() -> Result<()> {
        let root = std::env::temp_dir();
        let ok = Step::cargo(["--version"]);
        ok.run(&root)?;
        assert!(ok.passes(&root)?);
        let bad = Step::cargo(["definitely-not-a-cargo-subcommand"]);
        assert!(bad.run(&root).is_err());
        assert!(!bad.passes(&root)?);
        Ok(())
    }

    #[test]
    fn combined_output_keeps_stderr_and_ignores_the_exit_code() -> Result<()> {
        let root = std::env::temp_dir();
        let out = Step::cargo(["definitely-not-a-cargo-subcommand"]).combined_output(&root)?;
        assert!(out.contains("no such command"));
        assert!(
            Step::cargo(["--version"])
                .combined_output(&root)?
                .starts_with("cargo ")
        );
        Ok(())
    }

    #[test]
    fn run_all_stops_at_the_first_failure() {
        let root = std::env::temp_dir();
        let marker = root.join(format!("xtask-run-all-{}", std::process::id()));
        let steps = [
            Step::cargo(["definitely-not-a-cargo-subcommand"]),
            Step::cargo(["--version"]).stdout_file(&marker),
        ];
        assert!(run_all(&steps, &root).is_err());
        assert!(!marker.exists());
    }
}
