mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const SESSION_BIN: &str = env!("CARGO_BIN_EXE_satuk-session");
const STUB_BIN: &str = env!("CARGO_BIN_EXE_stubs");
const WAIT_LIMIT: Duration = Duration::from_secs(15);

struct SessionGuard {
    child: std::process::Child,
    pid_files: Vec<PathBuf>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for pid_file in &self.pid_files {
            if let Some(pid) = common::read_pid_file(pid_file)
                && common::pid_alive(pid)
                && let Ok(raw) = i32::try_from(pid)
                && let Some(target) = rustix::process::Pid::from_raw(raw)
            {
                let _ = rustix::process::kill_process(target, rustix::process::Signal::KILL);
            }
        }
    }
}

fn stub_loginctl_directory(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("stub bin directory");
    symlink(STUB_BIN, bin.join("loginctl")).expect("link the loginctl stub");
    bin
}

fn absent_bus(root: &Path) -> String {
    format!("unix:path={}", root.join("absent-bus.socket").display())
}

fn read_calls(record: &Path) -> Vec<String> {
    fs::read_to_string(record)
        .expect("loginctl calls")
        .lines()
        .map(|line| line.to_string())
        .collect()
}

fn read_timeline(log: &Path) -> String {
    fs::read_to_string(log).expect("timeline log")
}

#[test]
fn lock_falls_back_to_the_fixed_loginctl_arguments() {
    let root = common::make_temp_dir("lock-fallback");
    let bin = stub_loginctl_directory(&root);
    let record = root.join("loginctl.calls");
    let log = root.join("timeline.jsonl");
    let output = Command::new(SESSION_BIN)
        .arg("lock")
        .env("PATH", &bin)
        .env("SATUK_LOGINCTL_RECORD", &record)
        .env("SATUK_LOGINCTL_SESSION_ID", "")
        .env("SATUK_SESSION_LOG", &log)
        .env("SATUK_TEST_SENTINEL", "private-sentinel-value")
        .env_remove("XDG_SESSION_ID")
        .env("DBUS_SYSTEM_BUS_ADDRESS", absent_bus(&root))
        .output()
        .expect("run satuk-session lock");
    assert_eq!(output.status.code(), Some(0), "lock should succeed");
    assert_eq!(
        read_calls(&record),
        ["show-session self --property=Id", "lock-session"]
    );
    let timeline = read_timeline(&log);
    assert!(timeline.contains("\"event\":\"lock-requested\""));
    assert!(timeline.contains("\"method\":\"loginctl\""));
    assert!(timeline.contains("\"outcome\":\"ok\""));
    assert!(!timeline.contains("lock-bus-unavailable"));
    assert!(!timeline.contains("private-sentinel-value"));
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(!stderr.contains("private-sentinel-value"));
    common::remove_dir(&root);
}

#[test]
fn lock_tries_the_bus_before_the_loginctl_fallback() {
    let root = common::make_temp_dir("lock-bus-order");
    let bin = stub_loginctl_directory(&root);
    let record = root.join("loginctl.calls");
    let log = root.join("timeline.jsonl");
    let output = Command::new(SESSION_BIN)
        .arg("lock")
        .env("PATH", &bin)
        .env("SATUK_LOGINCTL_RECORD", &record)
        .env("SATUK_LOGINCTL_SESSION_ID", "57")
        .env("SATUK_SESSION_LOG", &log)
        .env_remove("XDG_SESSION_ID")
        .env("DBUS_SYSTEM_BUS_ADDRESS", absent_bus(&root))
        .output()
        .expect("run satuk-session lock");
    assert_eq!(output.status.code(), Some(0), "lock should succeed");
    assert_eq!(
        read_calls(&record),
        ["show-session self --property=Id", "lock-session"]
    );
    let timeline = read_timeline(&log);
    let bus_event = timeline
        .find("\"event\":\"lock-bus-unavailable\"")
        .expect("the bus attempt must be recorded");
    let fallback_event = timeline
        .find("\"method\":\"loginctl\"")
        .expect("the fallback must be recorded");
    assert!(
        bus_event < fallback_event,
        "the bus must be attempted before the loginctl fallback"
    );
    common::remove_dir(&root);
}

#[test]
fn lock_reports_a_failing_loginctl_run() {
    let root = common::make_temp_dir("lock-failing");
    let bin = stub_loginctl_directory(&root);
    let record = root.join("loginctl.calls");
    let log = root.join("timeline.jsonl");
    let output = Command::new(SESSION_BIN)
        .arg("lock")
        .env("PATH", &bin)
        .env("SATUK_LOGINCTL_RECORD", &record)
        .env("SATUK_LOGINCTL_SESSION_ID", "")
        .env("SATUK_LOGINCTL_LOCK_FAIL", "1")
        .env("SATUK_SESSION_LOG", &log)
        .env_remove("XDG_SESSION_ID")
        .env("DBUS_SYSTEM_BUS_ADDRESS", absent_bus(&root))
        .output()
        .expect("run satuk-session lock");
    assert_eq!(output.status.code(), Some(1), "a failed lock must exit 1");
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(stderr.contains("loginctl failed with exit code 1"));
    let timeline = read_timeline(&log);
    assert!(timeline.contains("\"outcome\":\"failed\""));
    assert!(timeline.contains("\"code\":1"));
    common::remove_dir(&root);
}

#[test]
fn control_lock_request_locks_without_logging_out() {
    let root = common::make_temp_dir("lock-insession");
    let bin = stub_loginctl_directory(&root);
    let runtime = root.join("runtime");
    let config = root.join("config");
    let config_dirs = root.join("config-dirs");
    fs::create_dir_all(&runtime).expect("runtime dir");
    fs::create_dir_all(&config).expect("config dir");
    fs::create_dir_all(&config_dirs).expect("config dirs dir");
    let log = root.join("timeline.jsonl");
    let marker = root.join("shell.marker");
    let wm_pid_file = root.join("wm.pid");
    let shell_pid_file = root.join("shell.pid");
    let record = root.join("loginctl.calls");
    let child = Command::new(SESSION_BIN)
        .arg("wayland")
        .arg("--ready-timeout-ms")
        .arg("5000")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_CONFIG_DIRS", &config_dirs)
        .env("SATUK_SESSION_LOG", &log)
        .env(
            "SATUK_SESSION_WM",
            format!("{STUB_BIN} wm {}", wm_pid_file.display()),
        )
        .env(
            "SATUK_SESSION_SHELL",
            format!(
                "{STUB_BIN} shell {} {}",
                shell_pid_file.display(),
                marker.display()
            ),
        )
        .env("PATH", &bin)
        .env("SATUK_LOGINCTL_RECORD", &record)
        .env("SATUK_LOGINCTL_SESSION_ID", "")
        .env_remove("XDG_SESSION_ID")
        .env("DBUS_SYSTEM_BUS_ADDRESS", absent_bus(&root))
        .spawn()
        .expect("spawn satuk-session");
    let mut guard = SessionGuard {
        child,
        pid_files: vec![wm_pid_file, shell_pid_file],
    };
    let session_pid = guard.child.id();
    let control = runtime
        .join("satuk-desktop")
        .join(format!("session-{session_pid}.control"));
    assert!(
        common::wait_for(&control, WAIT_LIMIT),
        "control socket never appeared"
    );
    assert!(
        common::wait_until(|| marker.exists(), WAIT_LIMIT),
        "shell stub did not start"
    );
    let rejected = satuksession::control::send_request(&control, "bogus").expect("send bogus");
    assert_eq!(rejected, "error");
    let response =
        satuksession::control::send_request(&control, satuksession::control::LOCK_REQUEST)
            .expect("send lock request");
    assert_eq!(response, "ok");
    assert!(
        common::wait_until(
            || fs::read_to_string(&log)
                .map(|text| text.contains("\"event\":\"lock-requested\""))
                .unwrap_or(false),
            WAIT_LIMIT
        ),
        "lock-requested never appeared in the timeline"
    );
    let timeline = read_timeline(&log);
    assert!(timeline.contains("\"event\":\"control-lock\""));
    assert!(timeline.contains("\"method\":\"loginctl\""));
    assert!(
        read_calls(&record)
            .iter()
            .any(|call| call == "lock-session")
    );
    assert!(
        guard.child.try_wait().expect("probe session").is_none(),
        "a lock request must not log the session out"
    );
    let logout = Command::new(SESSION_BIN)
        .arg("logout")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("SATUK_NAMESPACE", format!("session-{session_pid}"))
        .env_remove("SATUK_SESSION_LOG")
        .output()
        .expect("run logout client");
    assert!(logout.status.success(), "logout client failed");
    let status = common::wait_for_exit(&mut guard.child, WAIT_LIMIT).expect("session exit");
    assert_eq!(status.code(), Some(0), "session should exit cleanly");
    common::remove_dir(&root);
}
