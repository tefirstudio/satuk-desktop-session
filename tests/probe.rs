mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::Duration;

const SESSION_BIN: &str = env!("CARGO_BIN_EXE_satuk-session");
const STUB_BIN: &str = env!("CARGO_BIN_EXE_stubs");
const WAIT_LIMIT: Duration = Duration::from_secs(20);

struct SessionGuard {
    child: Child,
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

impl SessionGuard {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<ExitStatus> {
        common::wait_for_exit(&mut self.child, timeout)
    }
}

struct XvfbGuard {
    child: Child,
    display: u32,
}

impl Drop for XvfbGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let socket = PathBuf::from(format!("/tmp/.X11-unix/X{}", self.display));
        let _ = fs::remove_file(&socket);
        let lock = PathBuf::from(format!("/tmp/.X{}-lock", self.display));
        let _ = fs::remove_file(&lock);
    }
}

fn evidence_wm() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("SATUK_EVIDENCE_X11") {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Some(path);
        }
    }
    let candidate = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(std::env::var("SATUK_SESSION_BIN").unwrap_or_else(|_| String::from("satuk-x11")));
    candidate.canonicalize().ok()
}

fn xvfb_available() -> bool {
    Command::new("Xvfb").arg("-help").output().is_ok()
}

fn spawn_xvfb() -> Option<XvfbGuard> {
    for display in 220..260 {
        let socket = PathBuf::from(format!("/tmp/.X11-unix/X{display}"));
        if socket.exists() {
            continue;
        }
        let Ok(mut child) = Command::new("Xvfb")
            .arg(format!(":{display}"))
            .args(["-screen", "0", "640x480x24"])
            .args(["-nolisten", "tcp"])
            .spawn()
        else {
            return None;
        };
        std::thread::sleep(Duration::from_millis(200));
        if matches!(child.try_wait(), Ok(Some(_))) {
            let _ = child.kill();
            let _ = child.wait();
            continue;
        }
        if !common::wait_for(&socket, Duration::from_secs(3)) {
            let _ = child.kill();
            let _ = child.wait();
            continue;
        }
        return Some(XvfbGuard { child, display });
    }
    None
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

fn spawn_session(
    layout: &Layout,
    session_type: &str,
    wm_override: String,
    display: Option<u32>,
) -> SessionGuard {
    let mut command = Command::new(SESSION_BIN);
    command
        .arg(session_type)
        .arg("--ready-timeout-ms")
        .arg("8000")
        .arg("--stop-timeout-ms")
        .arg("800")
        .env("XDG_RUNTIME_DIR", &layout.runtime)
        .env("XDG_CONFIG_HOME", &layout.config)
        .env("XDG_CONFIG_DIRS", &layout.config_dirs)
        .env("SATUK_SESSION_LOG", &layout.log)
        .env("SATUK_SESSION_WM", wm_override)
        .env(
            "SATUK_SESSION_SHELL",
            format!(
                "{STUB_BIN} shell {} {}",
                layout.shell_pid.display(),
                layout.marker.display()
            ),
        )
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            format!(
                "unix:path={}",
                layout.runtime.join("absent-bus.socket").display()
            ),
        )
        .env_remove("SATUK_NAMESPACE")
        .env_remove("XDG_SESSION_ID");
    if let Some(display) = display {
        command.env("DISPLAY", format!(":{display}"));
    }
    let child = command.spawn().expect("spawn satuk-session");
    SessionGuard {
        child,
        pid_files: vec![layout.wm_pid.clone(), layout.shell_pid.clone()],
    }
}

fn control_socket_path(runtime: &Path, session_pid: u32) -> PathBuf {
    runtime
        .join("satuk-desktop")
        .join(format!("session-{session_pid}.control"))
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

fn read_timeline(layout: &Layout) -> String {
    fs::read_to_string(&layout.log).unwrap_or_default()
}

fn wait_timeline_contains(layout: &Layout, needle: &str, timeout: Duration) -> bool {
    common::wait_until(|| read_timeline(layout).contains(needle), timeout)
}

fn logout_cleanly(layout: &Layout, guard: &mut SessionGuard) {
    let control = control_socket_path(&layout.runtime, guard.pid());
    assert!(
        common::wait_for(&control, WAIT_LIMIT),
        "control socket never appeared"
    );
    let status = send_logout(&layout.runtime, guard.pid());
    assert!(status.success(), "logout client failed");
    let exit = guard.wait_exit(WAIT_LIMIT).expect("session exit");
    assert_eq!(exit.code(), Some(0), "session should exit cleanly");
    assert!(
        !common::has_descendant(guard.pid()),
        "session left descendants behind"
    );
}

#[test]
fn ping_probe_passes_against_the_real_manager() {
    let Some(wm) = evidence_wm() else {
        return;
    };
    if !xvfb_available() {
        return;
    }
    let Some(xvfb) = spawn_xvfb() else {
        return;
    };
    let layout = make_layout("probe-ping");
    let mut guard = spawn_session(
        &layout,
        "x11",
        wm.to_string_lossy().to_string(),
        Some(xvfb.display),
    );
    assert!(
        wait_timeline_contains(&layout, "\"level\":\"ping\"", WAIT_LIMIT),
        "the ping probe level was never recorded: {}",
        read_timeline(&layout)
    );
    let timeline = read_timeline(&layout);
    assert!(
        timeline.contains("\"event\":\"probe-passed\""),
        "the probe must pass: {timeline}"
    );
    assert!(
        !timeline.contains("probe-ping-failed"),
        "a real manager answers pings: {timeline}"
    );
    assert!(
        timeline.contains("\"event\":\"ready\""),
        "the session must declare ready: {timeline}"
    );
    assert!(layout.marker.exists(), "the shell must be running");
    logout_cleanly(&layout, &mut guard);
    assert!(
        common::wait_until(
            || !layout.marker.exists()
                || common::read_pid_file(&layout.shell_pid)
                    .map(|pid| !common::pid_alive(pid))
                    .unwrap_or(true),
            Duration::from_secs(5)
        ),
        "stub processes survived the logout"
    );
    common::remove_dir(&layout.runtime);
}

#[test]
fn silent_wm_records_the_ping_failure_and_the_socket_fallback() {
    let layout = make_layout("probe-silent");
    let mut guard = spawn_session(
        &layout,
        "wayland",
        format!("{STUB_BIN} wm-silent {}", layout.wm_pid.display()),
        None,
    );
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"probe-ping-failed\"", WAIT_LIMIT),
        "the ping failure was never recorded: {}",
        read_timeline(&layout)
    );
    let timeline = read_timeline(&layout);
    assert!(
        timeline.contains("\"reason\":\"timeout\""),
        "a silent manager must time the ping out: {timeline}"
    );
    assert!(
        timeline.contains("\"level\":\"socket\""),
        "the fallback level must be recorded: {timeline}"
    );
    assert!(
        timeline.contains("\"event\":\"ready\""),
        "the session stays ready on the fallback: {timeline}"
    );
    logout_cleanly(&layout, &mut guard);
    common::remove_dir(&layout.runtime);
}

#[test]
fn garbage_reply_records_a_malformed_ping_failure() {
    let layout = make_layout("probe-garbage");
    let mut guard = spawn_session(
        &layout,
        "wayland",
        format!("{STUB_BIN} wm-garbage {}", layout.wm_pid.display()),
        None,
    );
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"probe-ping-failed\"", WAIT_LIMIT),
        "the ping failure was never recorded: {}",
        read_timeline(&layout)
    );
    let timeline = read_timeline(&layout);
    assert!(
        timeline.contains("\"reason\":\"malformed\""),
        "a garbage reply must be malformed: {timeline}"
    );
    assert!(
        timeline.contains("\"level\":\"socket\""),
        "the fallback level must be recorded: {timeline}"
    );
    assert!(
        timeline.contains("\"event\":\"ready\""),
        "the session stays ready on the fallback: {timeline}"
    );
    logout_cleanly(&layout, &mut guard);
    common::remove_dir(&layout.runtime);
}
