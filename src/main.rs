//! DropInstall binary entry point.
//!
//! Three modes:
//! * `--print-system` — print detected system information as JSON;
//! * `--inspect` — inspect the given files and print metadata as JSON
//!   (no GUI, used by scripts and the test suite);
//! * otherwise — run the GTK application, opening any files passed on the
//!   command line (this is how double-clicking a package reaches us).

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use tracing_subscriber::EnvFilter;

use dropinstall::arguments::Arguments;
use dropinstall::config::{APP_NAME, AppPaths};

fn main() -> ExitCode {
    let args = Arguments::parse_args();

    if args.print_system {
        let info = dropinstall::system::SystemInfo::detect();
        return match serde_json::to_string_pretty(&info) {
            Ok(json) => {
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{APP_NAME}: could not serialise system info: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if args.inspect {
        return inspect_mode(&args.files);
    }
    // Inventory may recover registry state; it belongs to the regular user's
    // session, just like GUI and management operations.
    if !can_manage_as(unsafe { libc::geteuid() }) {
        eprintln!("{APP_NAME}: run the GUI and application management as a regular user");
        return ExitCode::FAILURE;
    }
    if args.list_installed {
        return list_installed();
    }
    if let Some(id) = args.rollback.as_deref() {
        return management_result(
            dropinstall::registry::rollback(&AppPaths::from_env(), id)
                .map(|record| format!("Rolled back {}", record.id))
                .map_err(|error| error.to_string()),
        );
    }
    if let Some(id) = args.uninstall.as_deref() {
        return uninstall(id);
    }

    // Logging is initialised only for the GUI: `--print-system` and
    // `--inspect` keep stdout pure JSON and stderr for real errors.
    let log = LogSinks::open(&AppPaths::from_env());
    init_logging(log);

    let code = dropinstall::ui::run(args.files);
    ExitCode::from(code.clamp(0, 255) as u8)
}

fn can_manage_as(effective_uid: u32) -> bool {
    effective_uid != 0
}

fn list_installed() -> ExitCode {
    use serde_json::json;
    let state = dropinstall::system::SystemInfo::detect();
    let appimages = dropinstall::registry::list(&AppPaths::from_env())
        .map(|apps| json!(apps.iter().map(|app| json!({"id": app.id, "name": app.name, "version": app.current.version, "rollback_available": app.previous.is_some()})).collect::<Vec<_>>() ))
        .unwrap_or_else(|error| json!({"error": error.to_string()}));
    let flatpaks = dropinstall::installer::inventory::user_flatpaks()
        .map(|apps| json!(apps))
        .unwrap_or_else(|error| json!({"error": error}));
    let native = match state.native_manager_status() {
        Some((manager, true)) => dropinstall::package::version::list_explicit_native(manager)
            .map(|apps| json!(apps.map(|apps| apps.into_iter().map(|app| json!({"name": app.name, "version": app.version, "arch": app.architecture})).collect::<Vec<_>>())))
            .unwrap_or_else(|error| json!({"error": error.to_string()})),
        _ => serde_json::Value::Null,
    };
    println!(
        "{}",
        json!({"appimages": appimages, "flatpaks": flatpaks, "native": native})
    );
    if [&appimages, &flatpaks, &native]
        .into_iter()
        .any(|value| value.is_object())
    {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn management_result(result: Result<String, String>) -> ExitCode {
    match result {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{APP_NAME}: {error}");
            ExitCode::FAILURE
        }
    }
}

fn uninstall(id: &str) -> ExitCode {
    if let Some(flatpak) = id.strip_prefix("flatpak:") {
        use dropinstall::{installer::flatpak_uninstall_spec, utils::process::run_capture};
        management_result(
            flatpak_uninstall_spec(flatpak)
                .map_err(|error| error.to_string())
                .and_then(|spec| {
                    let result = run_capture(&spec).map_err(|error| error.to_string())?;
                    if result.status.success() {
                        Ok(format!("Removed user Flatpak {flatpak}"))
                    } else {
                        let detail: String = String::from_utf8_lossy(&result.stderr)
                            .trim()
                            .chars()
                            .filter(|ch| !ch.is_control())
                            .take(500)
                            .collect();
                        let status = format!("Flatpak uninstall exited with {}", result.status);
                        Err(if detail.is_empty() {
                            status
                        } else {
                            format!("{status}: {detail}")
                        })
                    }
                }),
        )
    } else {
        management_result(
            dropinstall::registry::uninstall(&AppPaths::from_env(), id)
                .map(|record| format!("Removed {}", record.id))
                .map_err(|error| error.to_string()),
        )
    }
}

/// Structured logging: always stderr, plus a per-run log file so a GUI
/// launched from a file manager leaves *some* trace when it misbehaves.
fn init_logging(log: LogSinks) {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("dropinstall=info,warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(log)
        .try_init();
}

/// The destinations a log line is written to: always stderr, plus a
/// per-run log file when one could be opened.
#[derive(Clone)]
struct LogSinks {
    file: Option<Arc<Mutex<File>>>,
}

impl LogSinks {
    /// Open `~/.local/state/dropinstall/dropinstall.log`, truncated, so a
    /// run never grows the file without bound. Failure is not fatal —
    /// stderr still works.
    fn open(paths: &AppPaths) -> Self {
        let path = paths.log_file();
        let file = (|| {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).ok()?;
            }
            open_private_log(&path).ok()
        })()
        .map(|file| Arc::new(Mutex::new(file)));

        Self { file }
    }
}

fn open_private_log(path: &std::path::Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not a private regular log file",
        ));
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.set_len(0)?;
    Ok(file)
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSinks {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogWriter {
            file: self.file.clone(),
        }
    }
}

/// Writes one line to stderr and, when available, to the log file.
struct LogWriter {
    file: Option<Arc<Mutex<File>>>,
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // stderr first: if the file is locked or broken we still lose
        // nothing important.
        let _ = io::stderr().write(buf);
        if let Some(file) = &self.file
            && let Ok(mut file) = file.lock()
        {
            let _ = file.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        if let Some(file) = &self.file
            && let Ok(mut file) = file.lock()
        {
            let _ = file.flush();
        }
        Ok(())
    }
}

/// `--inspect`: print one JSON document per file, exit non-zero on failure.
fn inspect_mode(files: &[std::path::PathBuf]) -> ExitCode {
    if files.is_empty() {
        eprintln!("{APP_NAME}: --inspect requires at least one file");
        return ExitCode::FAILURE;
    }

    let system = dropinstall::system::SystemInfo::detect();
    let mut failed = false;

    for file in files {
        let document = match dropinstall::package::inspect(file, &system) {
            Ok(inspection) => serde_json::json!({
                "ok": true,
                "file": file,
                "inspection": inspection,
            }),
            Err(e) => {
                failed = true;
                serde_json::json!({
                    "ok": false,
                    "file": file,
                    "error": e.to_string(),
                })
            }
        };
        match serde_json::to_string_pretty(&document) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("{APP_NAME}: {e}");
                failed = true;
            }
        }
    }

    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;
    use std::fs;

    #[test]
    fn app_management_refuses_effective_root() {
        assert!(!can_manage_as(0));
        assert!(can_manage_as(1000));
    }

    #[test]
    fn logging_does_not_truncate_linked_files() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original");
        let log = dir.path().join("dropinstall.log");
        fs::write(&original, b"keep").unwrap();
        std::os::unix::fs::symlink(&original, &log).unwrap();
        assert!(open_private_log(&log).is_err());
        fs::remove_file(&log).unwrap();
        fs::hard_link(&original, &log).unwrap();
        assert!(open_private_log(&log).is_err());
        assert_eq!(fs::read(&original).unwrap(), b"keep");
        fs::remove_file(&log).unwrap();
        let file = open_private_log(&log).unwrap();
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
    }
}
