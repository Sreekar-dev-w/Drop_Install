//! Safe external process execution.
//!
//! Every external command is executed through [`CommandSpec`], which only
//! accepts an explicit program plus an argument vector. There is deliberately
//! no API that accepts a shell command string: untrusted data (file paths,
//! package metadata) can never end up interpolated into a shell.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProcessError {
    #[error("program not found in PATH: {0}")]
    NotFound(String),
    #[error("failed to spawn {program}: {source}")]
    Spawn {
        program: String,
        #[source]
        source: io::Error,
    },
    #[error("polkit authentication agent (pkexec) is not available")]
    NoPolkit,
}

/// A single, fully explicit external command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Whether the command must run with elevated privileges via polkit.
    pub privileged: bool,
    input: Option<std::sync::Arc<StagedInput>>,
}

#[derive(Debug)]
struct StagedInput(tempfile::TempDir);

impl PartialEq for StagedInput {
    fn eq(&self, other: &Self) -> bool {
        self.0.path() == other.0.path()
    }
}

impl Eq for StagedInput {}

impl CommandSpec {
    /// Create an unprivileged command.
    pub fn new(
        program: impl Into<PathBuf>,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            privileged: false,
            input: None,
        }
    }

    /// Keep a private directory containing an inspected input alive for as
    /// long as this command (including any clones) can be executed.
    pub(crate) fn keep_input(mut self, input: tempfile::TempDir) -> Self {
        self.input = Some(std::sync::Arc::new(StagedInput(input)));
        self
    }

    /// Mark this command as requiring privilege escalation through pkexec.
    pub fn privileged(mut self) -> Self {
        self.privileged = true;
        self
    }

    /// The effective program that will be executed (pkexec for privileged
    /// commands).
    pub fn effective_program(&self) -> &Path {
        if self.privileged {
            Path::new("pkexec")
        } else {
            &self.program
        }
    }

    /// The full effective argument vector.
    pub fn effective_args(&self) -> Vec<OsString> {
        if self.privileged {
            let mut args = vec![self.program.as_os_str().to_os_string()];
            args.extend(self.args.iter().cloned());
            args
        } else {
            self.args.clone()
        }
    }

    /// Render the command for display in the UI/logs (lossy, display only —
    /// never used for execution).
    pub fn display(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 2);
        parts.push(self.effective_program().display().to_string());
        for arg in self.effective_args() {
            let s = arg.to_string_lossy();
            if s.contains(' ') || s.contains('"') {
                parts.push(format!("\"{}\"", s.replace('"', "\\\"")));
            } else {
                parts.push(s.into_owned());
            }
        }
        parts.join(" ")
    }
}

/// Look up an executable in `$PATH` (and a few well-known absolute paths).
/// Returns the absolute path when found.
pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let p = PathBuf::from(program);
        return p.is_file().then_some(p);
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(program);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    // Well-known locations that may be missing from PATH for flat/sandboxed
    // sessions.
    for dir in ["/usr/bin", "/usr/sbin", "/bin", "/sbin"] {
        let candidate = Path::new(dir).join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Run a command to completion and capture its output.
pub fn run_capture(spec: &CommandSpec) -> Result<Output, ProcessError> {
    let mut command = Command::new(spec.effective_program());
    command.args(spec.effective_args());
    command.stdin(Stdio::null());
    command.output().map_err(|source| ProcessError::Spawn {
        program: spec.effective_program().display().to_string(),
        source,
    })
}

/// Run a command and return only its exit status (output inherited).
pub fn run_status(spec: &CommandSpec) -> Result<ExitStatus, ProcessError> {
    let mut command = Command::new(spec.effective_program());
    command.args(spec.effective_args());
    command.status().map_err(|source| ProcessError::Spawn {
        program: spec.effective_program().display().to_string(),
        source,
    })
}

/// Check whether privilege escalation is possible (pkexec present).
pub fn polkit_available() -> bool {
    which("pkexec").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unprivileged_spec_keeps_program_and_args() {
        let spec = CommandSpec::new("/usr/bin/apt", ["install", "-y", "/tmp/a b.deb"]);
        assert_eq!(spec.effective_program(), Path::new("/usr/bin/apt"));
        assert_eq!(
            spec.effective_args(),
            vec![
                OsString::from("install"),
                OsString::from("-y"),
                OsString::from("/tmp/a b.deb")
            ]
        );
        assert!(!spec.privileged);
    }

    #[test]
    fn privileged_spec_wraps_with_pkexec_argv_only() {
        let spec =
            CommandSpec::new("pacman", ["-U", "--noconfirm", "/tmp/x.pkg.tar.zst"]).privileged();
        assert_eq!(spec.effective_program(), Path::new("pkexec"));
        assert_eq!(
            spec.effective_args(),
            vec![
                OsString::from("pacman"),
                OsString::from("-U"),
                OsString::from("--noconfirm"),
                OsString::from("/tmp/x.pkg.tar.zst")
            ]
        );
        // Display rendering never affects execution.
        assert!(spec.display().starts_with("pkexec pacman -U"));
    }

    #[test]
    fn display_quotes_arguments_with_spaces() {
        let spec = CommandSpec::new("apt", ["install", "/tmp/my file.deb"]);
        assert!(spec.display().contains("\"/tmp/my file.deb\""));
    }

    #[test]
    fn which_finds_coreutils_and_misses_bogus() {
        assert!(which("sh").is_some());
        assert!(which("definitely-not-a-real-program-xyz").is_none());
    }

    #[test]
    fn run_capture_executes_real_command() {
        let spec = CommandSpec::new("/bin/sh", ["-c", "exit 3"]);
        // Note: `-c` here is a fixed literal, not user data.
        let out = run_capture(&spec).unwrap();
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn missing_program_reports_not_found_at_spawn() {
        let spec = CommandSpec::new("/nonexistent/program-xyz", Vec::<String>::new());
        assert!(matches!(
            run_capture(&spec),
            Err(ProcessError::Spawn { .. })
        ));
    }
}
