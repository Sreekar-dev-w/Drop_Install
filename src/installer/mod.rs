//! Installation orchestration.
//!
//! Each package manager module exposes a *pure* command builder so argument
//! construction can be tested without executing anything. Execution happens
//! in [`execute`], which spawns the command in its own process group with
//! piped output, streams lines back as [`InstallEvent`]s, and supports
//! best-effort cancellation.

pub mod apt;
pub mod dnf;
pub mod inventory;
pub mod pacman;
pub mod verify;
pub mod zypper;

use std::fs::{OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use thiserror::Error;

use crate::package::{InspectError, Inspection, PackageFormat, compat, flatpak};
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
    #[error("Flatpak: {0}")]
    Flatpak(String),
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
        PackageFormat::FlatpakRef | PackageFormat::FlatpakBundle => {
            let program =
                lookup("flatpak").ok_or_else(|| InstallError::ManagerMissing("Flatpak".into()))?;
            flatpak_install_spec(program, inspection, system)
        }
    }
}

/// Build the native transaction corresponding to the already confirmed review.
/// This does not change ownership: all system installs still use the native manager.
pub fn resolve_reviewed_spec(
    inspection: &Inspection,
    system: &SystemInfo,
    relation: crate::package::version::VersionRelation,
) -> Result<CommandSpec, InstallError> {
    use crate::package::version::VersionRelation::*;
    if relation == Unknown {
        return Err(InstallError::Unsupported(
            "the installed version was not confirmed".into(),
        ));
    }
    let mut spec = resolve_spec(inspection, system)?;
    match (inspection.format, &system.distro.family, relation) {
        (PackageFormat::Deb, _, Same) => spec.args.insert(1, "--reinstall".into()),
        (PackageFormat::Deb, _, Downgrade) => spec.args.insert(1, "--allow-downgrades".into()),
        (PackageFormat::Rpm, DistroFamily::Suse, Same) => spec.args.insert(2, "--force".into()),
        (PackageFormat::Rpm, DistroFamily::Suse, Downgrade) => {
            spec.args.insert(2, "--oldpackage".into())
        }
        (PackageFormat::Rpm, DistroFamily::Fedora, Same) => spec.args[0] = "reinstall".into(),
        (PackageFormat::Rpm, DistroFamily::Fedora, Downgrade) => spec.args[0] = "downgrade".into(),
        (
            PackageFormat::FlatpakBundle | PackageFormat::FlatpakRef,
            _,
            Same | Upgrade | Downgrade,
        ) => {
            return Err(InstallError::Unsupported(
                "use Installed Apps to update an installed Flatpak".into(),
            ));
        }
        _ => {}
    }
    Ok(spec)
}

fn flatpak_install_spec(
    program: PathBuf,
    inspection: &Inspection,
    system: &SystemInfo,
) -> Result<CommandSpec, InstallError> {
    let input = flatpak::read(&inspection.path, inspection.format)?;
    if input.metadata != inspection.metadata || input.warnings != inspection.warnings {
        return Err(InstallError::Flatpak(
            "package changed after inspection; inspect it again before installing".into(),
        ));
    }
    let arch = input
        .metadata
        .architecture
        .as_deref()
        .map(flatpak::architecture)
        .unwrap_or_else(|| system.arch.clone());
    let compatibility = compat::check(inspection.format, &arch, system);
    if !compatibility.compatible {
        return Err(InstallError::NotCompatible(compatibility.reason));
    }
    let stage_error = |e| InstallError::Flatpak(format!("cannot stage inspected input: {e}"));
    let stage = tempfile::Builder::new()
        .prefix("dropinstall-flatpak-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .map_err(stage_error)?;
    let path = stage
        .path()
        .join(format!("package{}", inspection.format.extension()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(&input.content))
        .map_err(stage_error)?;
    let kind = if inspection.format == PackageFormat::FlatpakRef {
        "--from"
    } else {
        "--bundle"
    };
    let mut spec = CommandSpec::new(
        program,
        [
            "install",
            "--user",
            "--noninteractive",
            "--assumeyes",
            kind,
            "--",
        ],
    );
    spec.args.push(path.into_os_string());
    Ok(spec.keep_input(stage))
}

fn flatpak_program() -> Result<PathBuf, InstallError> {
    which("flatpak").ok_or_else(|| InstallError::ManagerMissing("Flatpak".into()))
}

/// Query only user-installed applications and match the complete, case-sensitive ID.
/// Run off the GTK thread; even this local query invokes the Flatpak CLI.
pub fn flatpak_is_installed(id: &str) -> Result<bool, InstallError> {
    Ok(!flatpak_installed_refs(&flatpak_program()?, id)?.is_empty())
}

/// Request an unprivileged update for one exact, already installed app ref.
/// Flatpak can still apply the configured origin's end-of-life rebase policy.
pub fn flatpak_update_spec(id: &str) -> Result<CommandSpec, InstallError> {
    flatpak_action_spec(flatpak_program()?, "update", id)
}

/// Request an unprivileged removal without deleting app data or explicitly
/// removing related refs. Flatpak can still clean up newly unused runtimes.
pub fn flatpak_uninstall_spec(id: &str) -> Result<CommandSpec, InstallError> {
    flatpak_action_spec(flatpak_program()?, "uninstall", id)
}

fn flatpak_action_spec(
    program: PathBuf,
    operation: &str,
    id: &str,
) -> Result<CommandSpec, InstallError> {
    let refs = flatpak_installed_refs(&program, id)?;
    build_flatpak_action(program, operation, &refs)
}

fn build_flatpak_action(
    program: PathBuf,
    operation: &str,
    refs: &[String],
) -> Result<CommandSpec, InstallError> {
    let reference = match refs {
        [] => {
            return Err(InstallError::Flatpak(
                "application is not installed for the current user".into(),
            ));
        }
        [reference] => reference,
        _ => {
            return Err(InstallError::Flatpak(
                "multiple branches or architectures are installed; refusing to pick one".into(),
            ));
        }
    };
    let mut args = vec![
        operation,
        "--user",
        "--app",
        "--noninteractive",
        "--assumeyes",
        "--no-related",
    ];
    if operation == "update" {
        args.push("--no-deps");
    }
    args.extend(["--", reference]);
    Ok(CommandSpec::new(program, args))
}

fn flatpak_installed_refs(
    program: &std::path::Path,
    id: &str,
) -> Result<Vec<String>, InstallError> {
    if !flatpak::valid_id(id) {
        return Err(InstallError::Flatpak("invalid application ID".into()));
    }
    let spec = CommandSpec::new(program, ["list", "--user", "--app", "--columns=ref"]);
    let output = crate::utils::process::run_capture(&spec)
        .map_err(|e| InstallError::Flatpak(e.to_string()))?;
    let stdout = inventory::checked_list_output(&output).map_err(InstallError::Flatpak)?;
    parse_installed_flatpak_refs(stdout, id)
}

fn parse_installed_flatpak_refs(output: &[u8], id: &str) -> Result<Vec<String>, InstallError> {
    let text = std::str::from_utf8(output)
        .map_err(|_| InstallError::Flatpak("invalid list output".into()))?;
    let mut refs = Vec::new();
    for line in text.lines().filter(|line| !line.is_empty()) {
        let reference = inventory::normalized_ref(line).map_err(InstallError::Flatpak)?;
        if flatpak::app_ref(&reference).is_some_and(|(app_id, _, _)| app_id == id) {
            refs.push(reference);
        }
    }
    refs.sort_unstable();
    refs.dedup();
    Ok(refs)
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
    if cancel.is_cancelled() {
        let outcome = InstallOutcome {
            success: false,
            cancelled: true,
            exit_code: None,
            summary: "Operation cancelled".into(),
        };
        let _ = tx.send(InstallEvent::Finished(outcome.clone()));
        return outcome;
    }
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
    let success = !cancelled && status.as_ref().is_ok_and(|s| s.success());

    let summary = if cancelled {
        "Operation cancelled".to_string()
    } else if success {
        "Completed successfully".to_string()
    } else if let Err(error) = status {
        format!("Could not wait for the package manager: {error}")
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
    const MAX_LINE_BYTES: usize = MAX_LINE_CHARS * 4;
    let mut reader = tokio::io::BufReader::new(reader);
    let mut bytes = Vec::new();
    let mut truncated = false;
    while let Ok(buf) = reader.fill_buf().await {
        let eof = buf.is_empty();
        let newline = buf.iter().position(|&byte| byte == b'\n');
        let end = newline.unwrap_or(buf.len());
        let keep = end.min(MAX_LINE_BYTES - bytes.len());
        bytes.extend_from_slice(&buf[..keep]);
        truncated |= keep < end;
        reader.consume(end + usize::from(newline.is_some()));

        if newline.is_some() || (eof && !bytes.is_empty()) {
            let bytes = if newline.is_some() && !truncated {
                bytes.strip_suffix(b"\r").unwrap_or(&bytes)
            } else {
                &bytes
            };
            let text = String::from_utf8_lossy(bytes);
            let mut chars = text.chars();
            let mut line: String = chars.by_ref().take(MAX_LINE_CHARS).collect();
            if truncated || chars.next().is_some() {
                line.push('…');
            }
            if tx.send(InstallEvent::Output { stderr, line }).is_err() {
                break; // receiver gone (UI closed)
            }
        }
        if eof {
            break;
        }
        if newline.is_some() {
            bytes.clear();
            truncated = false;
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

    #[test]
    fn flatpak_install_passes_private_checked_copy() {
        let sys = system(DistroFamily::Unknown, &[]);
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("example ; no shell.flatpakref");
        let reference = "[Flatpak Ref]\nName=org.example.App\nUrl=https://example.net/repo/\nGPGKey=YWJjZGVmZ2hpams=\nRuntimeRepo=https://example.net/repo.flatpakrepo\n";
        std::fs::write(&source, reference).unwrap();
        let insp = crate::package::inspect(&source, &sys).unwrap();
        let lookup = fake_lookup(&[("flatpak", "/usr/bin/no-execution-flatpak")]);
        let spec = resolve_spec_with(&insp, &sys, &lookup).unwrap();
        assert!(!spec.privileged);
        assert_eq!(
            spec.args[..6],
            [
                "install",
                "--user",
                "--noninteractive",
                "--assumeyes",
                "--from",
                "--"
            ]
        );
        let copy = PathBuf::from(&spec.args[6]);
        assert_ne!(copy, source);
        assert_eq!(
            std::fs::metadata(copy.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
        assert_eq!(
            std::fs::metadata(&copy).unwrap().permissions().mode() & 0o077,
            0
        );
        let checked = std::fs::read_to_string(&copy).unwrap();
        assert!(!checked.contains("RuntimeRepo="));
        std::fs::write(&source, reference.replace("example.net", "changed.net")).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), checked);
        assert!(matches!(
            resolve_spec_with(&insp, &sys, &lookup),
            Err(InstallError::Flatpak(_))
        ));
        drop(spec);
        assert!(!copy.exists());
    }

    #[test]
    fn flatpak_bundle_args_and_wrong_architecture() {
        let sys = system(DistroFamily::Unknown, &[]);
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("bundle.renamed");
        std::fs::write(
            &source,
            include_bytes!("../../tests/fixtures/example.flatpak"),
        )
        .unwrap();
        let insp = crate::package::inspect(&source, &sys).unwrap();
        let lookup = fake_lookup(&[("flatpak", "/usr/bin/no-execution-flatpak")]);
        let spec = resolve_spec_with(&insp, &sys, &lookup).unwrap();
        assert!(!spec.privileged);
        assert_eq!(spec.args[4], "--bundle");
        let mut arm = sys;
        arm.arch = Arch::Aarch64;
        assert!(matches!(
            resolve_spec_with(&insp, &arm, &lookup),
            Err(InstallError::NotCompatible(_))
        ));
    }

    #[test]
    fn flatpak_list_and_action_match_exact_id_and_ref() {
        let id = "org.example.App";
        let output = b"org.example.App.Helper/x86_64/stable\norg.example.APP/x86_64/stable\norg.example.App/x86_64/stable\n";
        let refs = parse_installed_flatpak_refs(output, id).unwrap();
        assert_eq!(refs, ["app/org.example.App/x86_64/stable"]);
        assert!(
            parse_installed_flatpak_refs(
                b"org.example.App/x86_64/stable\norg.example.App/not an arch/beta\n",
                id,
            )
            .is_err()
        );
        for operation in ["update", "uninstall"] {
            let spec = build_flatpak_action("/usr/bin/flatpak".into(), operation, &refs).unwrap();
            assert!(!spec.privileged);
            let mut expected = vec![
                operation,
                "--user",
                "--app",
                "--noninteractive",
                "--assumeyes",
                "--no-related",
            ];
            if operation == "update" {
                expected.push("--no-deps");
            }
            expected.extend(["--", refs[0].as_str()]);
            assert_eq!(spec.args, expected);
        }
        let multiple = parse_installed_flatpak_refs(
            b"org.example.App/x86_64/stable\norg.example.App/x86_64/beta\n",
            id,
        )
        .unwrap();
        assert!(build_flatpak_action("/usr/bin/flatpak".into(), "uninstall", &multiple).is_err());
        assert!(build_flatpak_action("/usr/bin/flatpak".into(), "update", &[]).is_err());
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
    fn output_pump_truncates_lines_and_keeps_draining_after_invalid_utf8() {
        let mut bytes = vec![b'a'; 20 * MAX_LINE_CHARS];
        bytes.extend_from_slice(b"\n\xff\ncomplete");
        let (tx, rx) = channel();
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(pump(bytes.as_slice(), false, tx));
        let lines: Vec<_> = rx
            .try_iter()
            .filter_map(|event| {
                if let InstallEvent::Output { line, .. } = event {
                    Some(line)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            lines,
            [
                format!("{}…", "a".repeat(MAX_LINE_CHARS)),
                "�".into(),
                "complete".into()
            ]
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
        let spec = CommandSpec::new("/nonexistent/definitely-missing", Vec::<String>::new());
        let cancel = CancelToken::new();
        cancel.cancel();
        let (tx, rx) = channel();
        let outcome = execute(&spec, &cancel, tx);
        assert!(outcome.cancelled, "{}", outcome.summary);
        assert!(!outcome.success);
        assert!(matches!(
            rx.try_iter().collect::<Vec<_>>().as_slice(),
            [InstallEvent::Finished(_)]
        ));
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
