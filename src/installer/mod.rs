//! Installation orchestration.
//!
//! Each package manager module exposes a *pure* command builder so argument
//! construction can be tested without executing anything. Execution happens
//! in [`execute`], which spawns the command in its own process group with
//! piped output, streams lines back as [`InstallEvent`]s, and supports
//! best-effort cancellation.

pub mod apt;
pub mod dnf;
pub mod pacman;
pub mod verify;
pub mod zypper;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use thiserror::Error;

use crate::package::{InspectError, Inspection, PackageFormat};
use crate::system::SystemInfo;
use crate::system::distro::DistroFamily;
use crate::utils::process::{CommandSpec, which};

#[derive(Debug, Error)]
pub enum InstallError {
    #[error("installation refused: {0}")]
    NotCompatible(String),
    #[error("no safe installation path: {0}")]
    Unsupported(String),
    #[error("{0} is required but was not found on this system")]
    ManagerMissing(String),
    #[error(transparent)]
    Inspect(#[from] InspectError),
}

/// Progress/status events emitted while an operation runs.
#[derive(Debug, Clone)]
pub enum InstallEvent {
    /// Human-readable current step.
    Step(String),
    /// A line of output from the underlying tool.
    Output { stderr: bool, line: String },
    /// Non-fatal notice.
    Warning(String),
    /// Terminal event: operation finished (success, failure or cancel).
    Finished(InstallOutcome),
}

/// Final result of an operation.
#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub success: bool,
    pub cancelled: bool,
    pub exit_code: Option<i32>,
    pub summary: String,
}

/// Shared cancellation flag with a handle to the running process group.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<CancelInner>);

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: AtomicBool,
    pid: Mutex<Option<u32>>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation. Safe to call from any thread.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.0.pid.lock().unwrap() {
            // Signal the whole process group (the child called
            // setpgid(0) so pgid == pid). Failure is non-fatal: the
            // operation may already have finished.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGTERM);
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    fn attach(&self, pid: u32) {
        *self.0.pid.lock().unwrap() = Some(pid);
    }

    fn detach(&self) {
        *self.0.pid.lock().unwrap() = None;
    }
}

/// Resolve the concrete command for installing `inspection` on `system`.
///
/// This re-checks compatibility (defence in depth: an incompatible package
/// must never reach a package manager, even if a caller skipped the UI
/// checks).
pub fn resolve_spec(
    inspection: &Inspection,
    system: &SystemInfo,
) -> Result<CommandSpec, InstallError> {
    resolve_spec_with(inspection, system, &|name| which(name))
}

/// [`resolve_spec`] with an injectable executable lookup (for tests).
pub fn resolve_spec_with(
    inspection: &Inspection,
    system: &SystemInfo,
    lookup: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<CommandSpec, InstallError> {
    if !inspection.compatibility.compatible {
        return Err(InstallError::NotCompatible(
            inspection.compatibility.reason.clone(),
        ));
    }
    if !inspection.path.is_absolute() {
        return Err(InstallError::Unsupported(
            "package path must be absolute".into(),
        ));
    }
    let path = &inspection.path;

    match inspection.format {
        PackageFormat::Deb => {
            if system.distro.family != DistroFamily::Debian {
                return Err(InstallError::NotCompatible(
                    inspection.compatibility.reason.clone(),
                ));
            }
            let program =
                lookup("apt").ok_or_else(|| InstallError::ManagerMissing("APT".into()))?;
            Ok(apt::build_spec(program, path))
        }
        PackageFormat::Rpm => match system.distro.family {
            DistroFamily::Fedora => {
                let program = lookup("dnf")
                    .or_else(|| lookup("dnf5"))
                    .ok_or_else(|| InstallError::ManagerMissing("DNF".into()))?;
                Ok(dnf::build_spec(program, path))
            }
            DistroFamily::Suse => {
                let program = lookup("zypper")
                    .ok_or_else(|| InstallError::ManagerMissing("Zypper".into()))?;
                Ok(zypper::build_spec(program, path))
            }
            _ => Err(InstallError::NotCompatible(
                inspection.compatibility.reason.clone(),
            )),
        },
        PackageFormat::Arch => {
            if system.distro.family != DistroFamily::Arch {
                return Err(InstallError::NotCompatible(
                    inspection.compatibility.reason.clone(),
                ));
            }
            let program =
                lookup("pacman").ok_or_else(|| InstallError::ManagerMissing("pacman".into()))?;
            Ok(pacman::build_spec(program, path))
        }
        PackageFormat::AppImage => Err(InstallError::Unsupported(
            "AppImages are integrated for the current user, not installed system-wide".into(),
        )),
    }
}

/// Maximum characters kept from a single output line.
const MAX_LINE_CHARS: usize = 4096;

/// Execute a command spec, streaming events through `tx`.
///
/// * runs the command in its own process group (enabling group-wide cancel);
/// * never uses a shell;
/// * reports the real exit status — success is only claimed when the
///   process exits with code 0.
pub fn execute(
    spec: &CommandSpec,
    cancel: &CancelToken,
    tx: Sender<InstallEvent>,
) -> InstallOutcome {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            let _ = tx.send(InstallEvent::Finished(InstallOutcome {
                success: false,
                cancelled: false,
                exit_code: None,
                summary: format!("failed to start runtime: {e}"),
            }));
            return InstallOutcome {
                success: false,
                cancelled: false,
                exit_code: None,
                summary: format!("failed to start runtime: {e}"),
            };
        }
    };
    rt.block_on(async_execute(spec, cancel, tx))
}

async fn async_execute(
    spec: &CommandSpec,
    cancel: &CancelToken,
    tx: Sender<InstallEvent>,
) -> InstallOutcome {
    let display = spec.display();
    let _ = tx.send(InstallEvent::Step(format!("Running {display}")));

    let mut command = tokio::process::Command::new(spec.effective_program());
    command
        .args(spec.effective_args())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(false);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            let outcome = InstallOutcome {
                success: false,
                cancelled: false,
                exit_code: None,
                summary: format!(
                    "could not start {}: {e}",
                    spec.effective_program().display()
                ),
            };
            let _ = tx.send(InstallEvent::Finished(outcome.clone()));
            return outcome;
        }
    };

    let pid = child.id();
    if let Some(pid) = pid {
        cancel.attach(pid);
    }

    // Take the pipes out first so the tasks own only the readers.
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    // Stream both pipes concurrently.
    let out_tx = tx.clone();
    let stdout_task = tokio::spawn(async move {
        if let Some(stdout) = stdout {
            pump(stdout, false, out_tx).await;
        }
    });
    let err_tx = tx.clone();
    let stderr_task = tokio::spawn(async move {
        if let Some(stderr) = stderr {
            pump(stderr, true, err_tx).await;
        }
    });

    // Wait for exit, polling for cancellation.
    let status = loop {
        if cancel.is_cancelled() {
            if let Some(pid) = pid {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            break child.wait().await;
        }
        // Timed out: keep polling for cancellation.
        if let Ok(status) =
            tokio::time::timeout(std::time::Duration::from_millis(200), child.wait()).await
        {
            break status;
        }
    };

    cancel.detach();
    let _ = stdout_task.await;
    let _ = stderr_task.await;

    let cancelled = cancel.is_cancelled();
    let exit_code = status.as_ref().ok().and_then(|s| s.code());
    let success = !cancelled && status.is_ok_and(|s| s.success());

    let summary = if cancelled {
        "Operation cancelled".to_string()
    } else if success {
        "Completed successfully".to_string()
    } else {
        match exit_code {
            Some(code) => format!("Failed with exit code {code}"),
            None => "Failed (process terminated by signal)".to_string(),
        }
    };

    let outcome = InstallOutcome {
        success,
        cancelled,
        exit_code,
        summary,
    };
    let _ = tx.send(InstallEvent::Finished(outcome.clone()));
    outcome
}

/// Read a pipe line-by-line, forwarding events (bounded line length).
async fn pump<R: tokio::io::AsyncRead + Unpin>(reader: R, stderr: bool, tx: Sender<InstallEvent>) {
    use tokio::io::AsyncBufReadExt;
    let mut lines = tokio::io::BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = if line.chars().count() > MAX_LINE_CHARS {
            let mut truncated: String = line.chars().take(MAX_LINE_CHARS).collect();
            truncated.push('…');
            truncated
        } else {
            line
        };
        if tx.send(InstallEvent::Output { stderr, line }).is_err() {
            break; // receiver gone (UI closed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::Compatibility;
    use crate::system::architecture::Arch;
    use crate::system::desktop::DesktopInfo;
    use crate::system::distro::{DistroFamily, DistroInfo};
    use crate::system::package_manager::{ManagerAvailability, PackageManager};
    use std::path::PathBuf;
    use std::sync::mpsc::channel;

    fn system(family: DistroFamily, managers: &[PackageManager]) -> SystemInfo {
        SystemInfo::new(
            DistroInfo {
                id: "test".into(),
                family,
                ..Default::default()
            },
            Arch::X86_64,
            DesktopInfo::default(),
            managers
                .iter()
                .map(|m| ManagerAvailability {
                    manager: *m,
                    path: Some(PathBuf::from("/usr/bin/x")),
                })
                .collect(),
        )
    }

    fn inspection(format: PackageFormat, compatible: bool) -> Inspection {
        Inspection {
            path: PathBuf::from("/tmp/pkg file.deb"),
            file_name: "pkg file.deb".into(),
            size: 10,
            format,
            metadata: crate::package::PackageMetadata::empty(),
            arch: Arch::X86_64,
            compatibility: Compatibility {
                compatible,
                reason: if compatible { "ok".into() } else { "no".into() },
                alternatives: vec![],
            },
            method: crate::package::InstallMethod::Native {
                manager: "X".into(),
            },
            warnings: vec![],
            appimage: None,
        }
    }

    fn fake_lookup<'a>(map: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<PathBuf> + 'a {
        move |name: &str| {
            map.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, p)| PathBuf::from(*p))
        }
    }

    #[test]
    fn resolves_apt_on_debian() {
        let sys = system(DistroFamily::Debian, &[PackageManager::Apt]);
        let insp = inspection(PackageFormat::Deb, true);
        let spec =
            resolve_spec_with(&insp, &sys, &fake_lookup(&[("apt", "/usr/bin/apt")])).unwrap();
        assert_eq!(spec.program, PathBuf::from("/usr/bin/apt"));
        assert_eq!(
            spec.args,
            vec![
                std::ffi::OsString::from("install"),
                std::ffi::OsString::from("-y"),
                std::ffi::OsString::from("/tmp/pkg file.deb")
            ]
        );
        assert!(spec.privileged);
    }

    #[test]
    fn resolves_dnf_zypper_pacman() {
        let fedora = system(DistroFamily::Fedora, &[PackageManager::Dnf]);
        let rpm = inspection(PackageFormat::Rpm, true);
        let spec =
            resolve_spec_with(&rpm, &fedora, &fake_lookup(&[("dnf", "/usr/bin/dnf")])).unwrap();
        assert_eq!(spec.program, PathBuf::from("/usr/bin/dnf"));
        assert_eq!(spec.args[0], "install");

        // dnf5 fallback when `dnf` is absent.
        let spec =
            resolve_spec_with(&rpm, &fedora, &fake_lookup(&[("dnf5", "/usr/bin/dnf5")])).unwrap();
        assert_eq!(spec.program, PathBuf::from("/usr/bin/dnf5"));

        let suse = system(DistroFamily::Suse, &[PackageManager::Zypper]);
        let rpm2 = inspection(PackageFormat::Rpm, true);
        let spec = resolve_spec_with(&rpm2, &suse, &fake_lookup(&[("zypper", "/usr/bin/zypper")]))
            .unwrap();
        assert_eq!(spec.args[0], "--non-interactive");

        let arch = system(DistroFamily::Arch, &[PackageManager::Pacman]);
        let pkg = inspection(PackageFormat::Arch, true);
        let spec =
            resolve_spec_with(&pkg, &arch, &fake_lookup(&[("pacman", "/usr/bin/pacman")])).unwrap();
        assert_eq!(spec.args[0], "-U");
        assert!(spec.args.contains(&std::ffi::OsString::from("--noconfirm")));
    }

    #[test]
    fn refuses_incompatible_package() {
        let sys = system(DistroFamily::Arch, &[PackageManager::Pacman]);
        let insp = inspection(PackageFormat::Deb, false);
        let err =
            resolve_spec_with(&insp, &sys, &fake_lookup(&[("apt", "/usr/bin/apt")])).unwrap_err();
        assert!(matches!(err, InstallError::NotCompatible(_)));
    }

    #[test]
    fn refuses_wrong_family_even_if_compatible_flag_set() {
        // Simulate a caller bug: compatibility claims OK but family is wrong.
        let sys = system(DistroFamily::Arch, &[PackageManager::Pacman]);
        let insp = inspection(PackageFormat::Deb, true);
        let err =
            resolve_spec_with(&insp, &sys, &fake_lookup(&[("apt", "/usr/bin/apt")])).unwrap_err();
        assert!(matches!(err, InstallError::NotCompatible(_)));
    }

    #[test]
    fn missing_manager_is_reported() {
        let sys = system(DistroFamily::Debian, &[]);
        let insp = inspection(PackageFormat::Deb, true);
        let err = resolve_spec_with(&insp, &sys, &fake_lookup(&[])).unwrap_err();
        assert!(matches!(err, InstallError::ManagerMissing(_)));
    }

    #[test]
    fn appimage_never_resolves_to_package_manager() {
        let sys = system(DistroFamily::Arch, &[PackageManager::Pacman]);
        let insp = inspection(PackageFormat::AppImage, true);
        let err = resolve_spec_with(&insp, &sys, &fake_lookup(&[("pacman", "/usr/bin/pacman")]))
            .unwrap_err();
        assert!(matches!(err, InstallError::Unsupported(_)));
    }

    #[test]
    fn relative_path_is_refused() {
        let sys = system(DistroFamily::Debian, &[PackageManager::Apt]);
        let mut insp = inspection(PackageFormat::Deb, true);
        insp.path = PathBuf::from("relative.deb");
        let err =
            resolve_spec_with(&insp, &sys, &fake_lookup(&[("apt", "/usr/bin/apt")])).unwrap_err();
        assert!(matches!(err, InstallError::Unsupported(_)));
    }

    fn run(spec: &CommandSpec) -> (InstallOutcome, Vec<InstallEvent>) {
        let cancel = CancelToken::new();
        let (tx, rx) = channel();
        let outcome = execute(spec, &cancel, tx);
        let events: Vec<InstallEvent> = rx.try_iter().collect();
        (outcome, events)
    }

    #[test]
    fn execute_reports_success_and_output() {
        let echo = which("echo").expect("echo must exist");
        let spec = CommandSpec::new(echo, ["hello-from-test"]);
        let (outcome, events) = run(&spec);
        assert!(outcome.success, "{}", outcome.summary);
        assert_eq!(outcome.exit_code, Some(0));
        let steps = events
            .iter()
            .filter(|e| matches!(e, InstallEvent::Step(_)))
            .count();
        assert!(steps >= 1, "progress steps must be reported");
        let text: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                InstallEvent::Output { line, .. } => Some(line.clone()),
                _ => None,
            })
            .collect();
        assert!(text.iter().any(|l| l.contains("hello-from-test")));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, InstallEvent::Finished(_)))
        );
    }

    #[test]
    fn execute_reports_failure_with_exit_code() {
        let false_bin = which("false").expect("false must exist");
        let spec = CommandSpec::new(false_bin, Vec::<String>::new());
        let (outcome, events) = run(&spec);
        assert!(!outcome.success);
        assert_eq!(outcome.exit_code, Some(1));
        assert!(outcome.summary.contains("exit code 1"));
        // stderr is captured too
        let _ = events;
    }

    #[test]
    fn execute_reports_spawn_failure() {
        let spec = CommandSpec::new("/nonexistent/definitely-missing", Vec::<String>::new());
        let (outcome, _events) = run(&spec);
        assert!(!outcome.success);
        assert!(outcome.summary.contains("could not start"));
    }

    #[test]
    fn cancellation_stops_running_process() {
        let sleep = which("sleep").expect("sleep must exist");
        let spec = CommandSpec::new(sleep, ["30"]);
        let cancel = CancelToken::new();
        let (tx, rx) = channel();
        let token = cancel.clone();
        let handle = std::thread::spawn(move || execute(&spec, &token, tx));
        // Give the process a moment to start, then cancel.
        std::thread::sleep(std::time::Duration::from_millis(300));
        cancel.cancel();
        let outcome = handle.join().unwrap();
        assert!(outcome.cancelled);
        assert!(!outcome.success);
        assert_eq!(outcome.summary, "Operation cancelled");
        let events: Vec<InstallEvent> = rx.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, InstallEvent::Finished(_)))
        );
    }

    #[test]
    fn cancellation_before_start_is_honoured() {
        let sleep = which("sleep").expect("sleep must exist");
        let spec = CommandSpec::new(sleep, ["30"]);
        let cancel = CancelToken::new();
        cancel.cancel();
        let (tx, _rx) = channel();
        let started = std::time::Instant::now();
        let outcome = execute(&spec, &cancel, tx);
        assert!(outcome.cancelled);
        // The process is killed promptly rather than running for 30s.
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn operations_can_be_retried_after_failure() {
        // Failed operation must not leave shared state broken.
        let false_bin = which("false").expect("false must exist");
        let true_bin = which("true").expect("true must exist");
        let (first, _) = run(&CommandSpec::new(false_bin, Vec::<String>::new()));
        assert!(!first.success);
        let (second, _) = run(&CommandSpec::new(true_bin, Vec::<String>::new()));
        assert!(second.success);
    }
}
