mod common;

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::thread;
use std::time::Duration;

const SESSION_BIN: &str = env!("CARGO_BIN_EXE_satuk-session");
const STUB_BIN: &str = env!("CARGO_BIN_EXE_stubs");
const WAIT_LIMIT: Duration = Duration::from_secs(15);

struct SessionGuard {
    child: std::process::Child,
    wm_pid_file: PathBuf,
    shell_pid_file: PathBuf,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for pid_file in [&self.wm_pid_file, &self.shell_pid_file] {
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

impl SessionGuard {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<ExitStatus> {
        common::wait_for_exit(&mut self.child, timeout)
    }
}

struct Layout {
    runtime: PathBuf,
    config: PathBuf,
    config_dirs: PathBuf,
    log: PathBuf,
    marker: PathBuf,
    shell_pid: PathBuf,
    wm_pid: PathBuf,
}

fn make_layout(label: &str) -> Layout {
    let runtime = common::make_temp_dir(label);
    let config = runtime.join("config");
    let config_dirs = runtime.join("config-dirs");
    fs::create_dir_all(&config).expect("config dir");
    fs::create_dir_all(&config_dirs).expect("config dirs dir");
    Layout {
        config,
        config_dirs,
        log: runtime.join("timeline.jsonl"),
        marker: runtime.join("shell.marker"),
        shell_pid: runtime.join("shell.pid"),
        wm_pid: runtime.join("wm.pid"),
        runtime,
    }
}

fn spawn_guarded(
    layout: &Layout,
    session_type: &str,
    wm_override: &str,
    shell_override: &str,
) -> SessionGuard {
    let mut command = Command::new(SESSION_BIN);
    command
        .arg(session_type)
        .arg("--ready-timeout-ms")
        .arg("5000")
        .arg("--stop-timeout-ms")
        .arg("800")
        .env("XDG_RUNTIME_DIR", &layout.runtime)
        .env("XDG_CONFIG_HOME", &layout.config)
        .env("XDG_CONFIG_DIRS", &layout.config_dirs)
        .env("SATUK_SESSION_LOG", &layout.log)
        .env("SATUK_SESSION_WM", wm_override)
        .env("SATUK_SESSION_SHELL", shell_override)
        .env_remove("SATUK_NAMESPACE");
    let child = command.spawn().expect("spawn satuk-session");
    SessionGuard {
        child,
        wm_pid_file: layout.wm_pid.clone(),
        shell_pid_file: layout.shell_pid.clone(),
    }
}

use std::process::Command;

fn control_socket_path(runtime: &Path, session_pid: u32) -> PathBuf {
    runtime
        .join("satuk-desktop")
        .join(format!("session-{session_pid}.control"))
}

fn wm_socket_path(runtime: &Path, session_pid: u32) -> PathBuf {
    runtime
        .join("satuk-desktop")
        .join(format!("session-{session_pid}.sock"))
}

fn send_logout(runtime: &Path, session_pid: u32) -> ExitStatus {
    Command::new(SESSION_BIN)
        .arg("logout")
        .env("XDG_RUNTIME_DIR", runtime)
        .env("SATUK_NAMESPACE", format!("session-{session_pid}"))
        .env_remove("SATUK_SESSION_LOG")
        .output()
        .expect("run logout client")
        .status
}

fn assert_stub_gone(layout: &Layout) {
    for pid_file in [&layout.wm_pid, &layout.shell_pid] {
        if let Some(pid) = common::read_pid_file(pid_file) {
            assert!(
                common::wait_until(|| !common::pid_alive(pid), Duration::from_secs(5)),
                "stub process {pid} from {} still alive",
                pid_file.display()
            );
        }
    }
}

fn read_timeline(layout: &Layout) -> String {
    fs::read_to_string(&layout.log).expect("read timeline log")
}

#[test]
fn control_logout_exits_cleanly_with_no_descendants_left() {
    let layout = make_layout("logout-clean");
    let mut session = spawn_guarded(
        &layout,
        "wayland",
        &format!("{STUB_BIN} wm {}", layout.wm_pid.display()),
        &format!(
            "{STUB_BIN} shell {} {}",
            layout.shell_pid.display(),
            layout.marker.display()
        ),
    );
    let session_pid = session.pid();
    let control = control_socket_path(&layout.runtime, session_pid);
    let wm_socket = wm_socket_path(&layout.runtime, session_pid);
    assert!(
        common::wait_for(&control, WAIT_LIMIT),
        "control socket never appeared"
    );
    assert!(
        common::wait_for(&wm_socket, WAIT_LIMIT),
        "wm stub never created its socket"
    );
    let runtime_mode = fs::metadata(layout.runtime.join("satuk-desktop"))
        .expect("runtime subdir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(runtime_mode, 0o700);
    let control_mode = fs::metadata(&control)
        .expect("control socket")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(control_mode, 0o600);
    assert!(
        common::wait_until(|| layout.marker.exists(), WAIT_LIMIT),
        "shell stub did not start"
    );
    assert!(
        common::wait_until(
            || read_timeline(&layout).contains("\"event\":\"ready\""),
            WAIT_LIMIT
        ),
        "session never declared ready"
    );
    let logout_status = send_logout(&layout.runtime, session_pid);
    assert!(logout_status.success(), "logout client failed");
    let status = session.wait_exit(WAIT_LIMIT).expect("session exit");
    assert_eq!(status.code(), Some(0), "session exit code should be 0");
    assert!(
        !common::has_descendant(session_pid),
        "session left descendants behind"
    );
    assert_stub_gone(&layout);
    assert!(
        !control.exists(),
        "control socket file should be removed at exit"
    );
    let timeline = read_timeline(&layout);
    assert!(timeline.contains("\"event\":\"session-start\""));
    assert!(timeline.contains("\"event\":\"wm-ready\""));
    assert!(timeline.contains("\"event\":\"ready\""));
    assert!(timeline.contains("\"event\":\"logout-start\""));
    assert!(timeline.contains("\"event\":\"logout-done\""));
    assert!(timeline.contains("\"role\":\"shell\""));
    common::remove_dir(&layout.runtime);
}

#[test]
fn wm_that_exits_immediately_aborts_with_code_three() {
    let layout = make_layout("wm-exits");
    let mut session = spawn_guarded(
        &layout,
        "x11",
        &format!("{STUB_BIN} wm-exit"),
        &format!(
            "{STUB_BIN} shell {} {}",
            layout.shell_pid.display(),
            layout.marker.display()
        ),
    );
    let status = session.wait_exit(WAIT_LIMIT).expect("session exit");
    assert_eq!(status.code(), Some(3), "session exit code should be 3");
    assert!(
        !layout.marker.exists(),
        "shell stub must never start when the wm is not ready"
    );
    let timeline = read_timeline(&layout);
    assert!(timeline.contains("\"event\":\"wm-not-ready\""));
    assert!(!timeline.contains("\"event\":\"ready\""));
    common::remove_dir(&layout.runtime);
}

#[test]
fn shell_ignoring_sigterm_is_killed_and_logout_exits_nonzero() {
    let layout = make_layout("shell-stubborn");
    let mut session = spawn_guarded(
        &layout,
        "wayland",
        &format!("{STUB_BIN} wm {}", layout.wm_pid.display()),
        &format!(
            "{STUB_BIN} shell-ignore-term {} {}",
            layout.shell_pid.display(),
            layout.marker.display()
        ),
    );
    let session_pid = session.pid();
    let control = control_socket_path(&layout.runtime, session_pid);
    assert!(
        common::wait_for(&control, WAIT_LIMIT),
        "control socket never appeared"
    );
    assert!(
        common::wait_until(|| layout.marker.exists(), WAIT_LIMIT),
        "shell stub did not start"
    );
    let logout_status = send_logout(&layout.runtime, session_pid);
    assert!(logout_status.success());
    let status = session.wait_exit(WAIT_LIMIT).expect("session exit");
    assert_ne!(status.code(), Some(0), "forced kill must exit non-zero");
    assert!(
        !common::has_descendant(session_pid),
        "session left descendants behind"
    );
    assert_stub_gone(&layout);
    let timeline = read_timeline(&layout);
    assert!(timeline.contains("killed-timeout"));
    common::remove_dir(&layout.runtime);
}

#[test]
fn wm_exit_triggers_orderly_logout() {
    let layout = make_layout("wm-quit");
    let mut session = spawn_guarded(
        &layout,
        "wayland",
        &format!("{STUB_BIN} wm-quit {} 400", layout.wm_pid.display()),
        &format!(
            "{STUB_BIN} shell {} {}",
            layout.shell_pid.display(),
            layout.marker.display()
        ),
    );
    let session_pid = session.pid();
    let status = session.wait_exit(WAIT_LIMIT).expect("session exit");
    assert_eq!(status.code(), Some(0), "clean logout should exit 0");
    assert!(
        !common::has_descendant(session_pid),
        "session left descendants behind"
    );
    assert_stub_gone(&layout);
    let timeline = read_timeline(&layout);
    assert!(timeline.contains("\"event\":\"wm-ready\""));
    assert!(timeline.contains("\"reason\":\"wm-exit\""));
    assert!(timeline.contains("\"event\":\"logout-done\""));
    common::remove_dir(&layout.runtime);
}

#[test]
fn autostart_entry_launches_after_ready() {
    let layout = make_layout("autostart");
    let autostart_dir = layout.config.join("autostart");
    fs::create_dir_all(&autostart_dir).expect("autostart dir");
    let stub_pid = layout.runtime.join("autostart.pid");
    let autostart_marker = layout.runtime.join("autostart.marker");
    fs::write(
        autostart_dir.join("stub.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=Autostart Stub\nExec=\"{}\" autoshell \"{}\" \"{}\"\n",
            STUB_BIN,
            stub_pid.display(),
            autostart_marker.display()
        ),
    )
    .expect("write autostart entry");
    let mut session = spawn_guarded(
        &layout,
        "wayland",
        &format!("{STUB_BIN} wm {}", layout.wm_pid.display()),
        &format!(
            "{STUB_BIN} shell {} {}",
            layout.shell_pid.display(),
            layout.marker.display()
        ),
    );
    let session_pid = session.pid();
    assert!(
        common::wait_until(|| autostart_marker.exists(), WAIT_LIMIT),
        "autostart stub never ran"
    );
    let logout_status = send_logout(&layout.runtime, session_pid);
    assert!(logout_status.success());
    let status = session.wait_exit(WAIT_LIMIT).expect("session exit");
    assert_eq!(status.code(), Some(0));
    assert_stub_gone(&layout);
    let timeline = read_timeline(&layout);
    assert!(timeline.contains("\"event\":\"autostart-spawn\""));
    assert!(timeline.contains("\"label\":\"stub.desktop\""));
    common::remove_dir(&layout.runtime);
}

#[test]
fn plan_prints_the_startup_graph_with_dry_run_outcomes() {
    let absent_bus = common::make_temp_dir("plan-bus").join("absent.socket");
    let output = Command::new(SESSION_BIN)
        .arg("plan")
        .arg("wayland")
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            format!("unix:path={}", absent_bus.display()),
        )
        .env_remove("SATUK_SOCKET")
        .output()
        .expect("run plan");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let value: serde_json::Value = serde_json::from_str(&text).expect("plan json");
    assert_eq!(value["session"], "wayland");
    let stages: Vec<&str> = value["stages"]
        .as_array()
        .expect("stages array")
        .iter()
        .map(|stage| stage["stage"].as_str().expect("stage name"))
        .collect();
    assert_eq!(
        stages,
        [
            "wm",
            "ready-wait",
            "shell",
            "probe",
            "autostart",
            "ready",
            "suspend"
        ]
    );
    assert!(value["stages"][0].get("outcome").is_none());
    assert_eq!(value["stages"][3]["outcome"], "unavailable");
    assert_eq!(value["stages"][6]["outcome"], "degraded");
    common::remove_dir(absent_bus.parent().expect("parent"));
}

#[test]
fn plan_dry_run_detects_a_ponging_socket() {
    let runtime = common::make_temp_dir("plan-ping");
    let socket = runtime.join("satuk-desktop").join("plan.sock");
    fs::create_dir_all(socket.parent().expect("socket parent")).expect("socket directory");
    let listener = UnixListener::bind(&socket).expect("bind plan socket");
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buffer = [0u8; 256];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(b"{\"Reply\":{\"Ok\":{\"id\":1,\"body\":\"Pong\"}}}\n");
            let _ = stream.flush();
        }
    });
    let absent_bus = runtime
        .parent()
        .expect("runtime parent")
        .join("absent.socket");
    let output = Command::new(SESSION_BIN)
        .arg("plan")
        .arg("x11")
        .env("SATUK_SOCKET", &socket)
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            format!("unix:path={}", absent_bus.display()),
        )
        .output()
        .expect("run plan with a ponging socket");
    assert!(output.status.success());
    let value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).expect("plan json");
    assert_eq!(value["session"], "x11");
    assert_eq!(value["stages"][3]["outcome"], "ping");
    assert_eq!(value["stages"][6]["outcome"], "degraded");
    common::remove_dir(&runtime);
}

#[test]
fn logout_without_a_session_reports_failure() {
    let runtime = common::make_temp_dir("logout-missing");
    let status = Command::new(SESSION_BIN)
        .arg("logout")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("SATUK_NAMESPACE", "session-999999")
        .output()
        .expect("run logout client");
    assert_eq!(status.status.code(), Some(1));
    common::remove_dir(&runtime);
}
