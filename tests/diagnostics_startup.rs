//! Process-isolated logging checks. These never start Bluetooth or mutate pairing.
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "joypair-diagnostics-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn command(&self, executable: impl AsRef<std::ffi::OsStr>, filter: Option<&str>) -> Command {
        let mut command = Command::new(executable);
        command.env("LOCALAPPDATA", &self.0).env_remove("RUST_LOG");
        if let Some(filter) = filter {
            command.env("RUST_LOG", filter);
        }
        command
    }

    fn log(&self) -> String {
        let entries = fs::read_dir(self.0.join("JoyPair/logs"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(entries.len(), 1);
        fs::read_to_string(entries[0].path()).unwrap()
    }

    fn probe(&self, mode: &str, filter: Option<&str>) -> Output {
        let output = self
            .command(std::env::current_exe().unwrap(), filter)
            .args(["--exact", "process_probe", "--nocapture"])
            .env("JOYPAIR_DIAGNOSTICS_PROBE", mode)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn cli_startup_writes_log_with_unset_empty_and_explicit_filter() {
    for filter in [None, Some(""), Some("joypair=debug")] {
        let sandbox = Sandbox::new();
        let output = sandbox
            .command(env!("CARGO_BIN_EXE_joypair-cli"), filter)
            .arg("--help")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(sandbox.log().contains("Session logging initialized"));
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
#[test]
fn cli_platform_error_is_logged_with_unset_empty_and_explicit_filter() {
    for filter in [None, Some(""), Some("joypair=debug")] {
        let sandbox = Sandbox::new();
        let output = sandbox
            .command(env!("CARGO_BIN_EXE_joypair-cli"), filter)
            .args(["scan", "--seconds", "1"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let log = sandbox.log();
        assert!(log.contains("Session logging initialized"), "{log}");
        assert!(log.contains("CLI command failed"), "{log}");
        assert!(log.contains("require Windows 11"), "{log}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn cli_error_is_logged_with_unset_empty_and_explicit_filter_on_linux() {
    for filter in [None, Some(""), Some("joypair=debug")] {
        let sandbox = Sandbox::new();
        let output = sandbox
            .command(env!("CARGO_BIN_EXE_joypair-cli"), filter)
            .args(["direct", "bind", "--adapter", "hci999"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let log = sandbox.log();
        assert!(log.contains("Session logging initialized"), "{log}");
        assert!(log.contains("CLI command failed"), "{log}");
        assert!(log.contains("hci999"), "{log}");
    }
}

#[test]
fn process_events_respect_defaults_and_explicit_filters() {
    for filter in [None, Some(""), Some("  "), Some("["), Some("joypair=debug")] {
        let sandbox = Sandbox::new();
        sandbox.probe("events", filter);
        let log = sandbox.log();
        assert!(log.contains("Session logging initialized"), "{log}");
        assert!(log.contains("Controlled diagnostic error"), "{log}");
        assert_eq!(
            log.contains("Controlled diagnostic debug"),
            filter == Some("joypair=debug")
        );
    }
    let sandbox = Sandbox::new();
    sandbox.probe("events", Some("off"));
    let log = sandbox.log();
    assert!(log.contains("filter=off (RUST_LOG)"), "{log}");
    assert!(!log.contains("Controlled diagnostic error"), "{log}");
    assert!(!log.contains("Controlled diagnostic debug"), "{log}");
}

#[test]
fn subscriber_install_failure_is_visible_without_tracing() {
    let sandbox = Sandbox::new();
    let output = sandbox.probe("duplicate", Some("off"));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Could not install session logging subscriber"));
    assert!(
        sandbox
            .log()
            .contains("Could not install session logging subscriber")
    );
}

#[test]
fn stderr_fallback_reports_both_install_and_file_errors() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.0.join("JoyPair"), "not a directory").unwrap();
    let output = sandbox.probe("duplicate", Some("off"));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Could not install stderr logging subscriber"));
    assert!(stderr.contains("Could not create session log"));
}

#[test]
fn process_probe() {
    let Ok(mode) = std::env::var("JOYPAIR_DIAGNOSTICS_PROBE") else {
        return;
    };
    if mode == "duplicate" {
        tracing_subscriber::fmt()
            .with_writer(std::io::sink)
            .try_init()
            .unwrap();
    }
    let logging = joypair::diagnostics::init();
    if mode == "duplicate" {
        assert!(logging.path.is_none());
    } else {
        assert!(logging.path.is_some());
        tracing::debug!(target: "joypair::diagnostics_probe", "Controlled diagnostic debug");
        tracing::error!(target: "joypair::diagnostics_probe", "Controlled diagnostic error");
    }
}
