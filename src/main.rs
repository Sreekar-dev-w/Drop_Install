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

    // Logging is initialised only for the GUI: `--print-system` and
    // `--inspect` keep stdout pure JSON and stderr for real errors.
    let log = LogSinks::open(&AppPaths::from_env());
    init_logging(log);

    let code = dropinstall::ui::run(args.files);
    ExitCode::from(code.clamp(0, 255) as u8)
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
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)
                .ok()
        })()
        .map(|file| Arc::new(Mutex::new(file)));

        Self { file }
    }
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
