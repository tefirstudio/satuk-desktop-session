mod common;

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::channel;
use std::thread;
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

struct BusGuard {
    child: Child,
    address: String,
    config: PathBuf,
}

impl Drop for BusGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.config);
        if let Some(socket) = self.address.split(',').next()
            && let Some(path) = socket.strip_prefix("unix:path=")
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn write_bus_config(root: &Path, listen: &Path) -> PathBuf {
    let config = root.join("bus.conf");
    fs::write(
        &config,
        format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-BUS Bus Configuration 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig>\n  <type>session</type>\n  <listen>unix:path={}</listen>\n  <auth>EXTERNAL</auth>\n  <policy context=\"default\">\n    <allow send_destination=\"*\" eavesdrop=\"true\"/>\n    <allow eavesdrop=\"true\"/>\n    <allow own=\"*\"/>\n  </policy>\n</busconfig>\n",
            listen.display()
        ),
    )
    .expect("write bus config");
    config
}

fn dbus_daemon_available() -> bool {
    Command::new("dbus-daemon")
        .arg("--version")
        .output()
        .is_ok()
}

fn spawn_bus(root: &Path) -> BusGuard {
    let listen = root.join("run").join("bus");
    fs::create_dir_all(listen.parent().expect("listen parent")).expect("bus run directory");
    let config = write_bus_config(root, &listen);
    let mut child = Command::new("dbus-daemon")
        .arg(format!("--config-file={}", config.display()))
        .arg("--print-address=1")
        .arg("--nofork")
        .arg("--nopidfile")
        .arg("--nosyslog")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the private dbus-daemon");
    let stdout = child.stdout.take().expect("daemon stdout");
    let (sender, receiver) = channel::<String>();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() {
            let _ = sender.send(line.trim().to_string());
        }
    });
    match receiver.recv_timeout(Duration::from_secs(5)) {
        Ok(address) if !address.is_empty() => BusGuard {
            child,
            address,
            config,
        },
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the private dbus-daemon never printed its address");
        }
    }
}

fn connect_to_bus(address: &str) -> zbus::blocking::Connection {
    zbus::blocking::connection::Builder::address(address)
        .expect("bus address builder")
        .build()
        .expect("connect to the private bus")
}

fn emit_prepare(connection: &zbus::blocking::Connection, starting: bool) {
    connection
        .emit_signal(
            Option::<&str>::None,
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "PrepareForSleep",
            &(starting,),
        )
        .expect("emit PrepareForSleep");
}

fn login1_emitter(address: &str) -> zbus::blocking::Connection {
    let connection = connect_to_bus(address);
    connection
        .request_name("org.freedesktop.login1")
        .expect("own the login1 name");
    connection
}

fn stub_loginctl_directory(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("stub bin directory");
    symlink(STUB_BIN, bin.join("loginctl")).expect("link the loginctl stub");
    bin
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

fn make_layout(root: &Path) -> Layout {
    let runtime = root.join("runtime");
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

fn write_entry(
    layout: &Layout,
    name: &str,
    suspend_sensitive: bool,
    pid_file: &Path,
    marker: &Path,
) {
    let mut text = format!(
        "[Desktop Entry]\nType=Application\nName={name}\nExec=\"{STUB_BIN}\" autoshell \"{}\" \"{}\"\n",
        pid_file.display(),
        marker.display()
    );
    if suspend_sensitive {
        text.push_str("X-Satuk-SuspendSensitive=true\n");
    }
    let autostart = layout.config.join("autostart");
    fs::create_dir_all(&autostart).expect("autostart directory");
    fs::write(autostart.join(name), text).expect("write desktop entry");
}

fn spawn_session(layout: &Layout, extra: &[(&str, String)]) -> SessionGuard {
    let root = layout.runtime.parent().expect("root").to_path_buf();
    let bin = stub_loginctl_directory(&root);
    let mut command = Command::new(SESSION_BIN);
    command
        .arg("wayland")
        .arg("--ready-timeout-ms")
        .arg("8000")
        .arg("--stop-timeout-ms")
        .arg("800")
        .env("XDG_RUNTIME_DIR", &layout.runtime)
        .env("XDG_CONFIG_HOME", &layout.config)
        .env("XDG_CONFIG_DIRS", &layout.config_dirs)
        .env("SATUK_SESSION_LOG", &layout.log)
        .env(
            "SATUK_SESSION_WM",
            format!("{STUB_BIN} wm {}", layout.wm_pid.display()),
        )
        .env(
            "SATUK_SESSION_SHELL",
            format!(
                "{STUB_BIN} shell {} {}",
                layout.shell_pid.display(),
                layout.marker.display()
            ),
        )
        .env("PATH", &bin)
        .env("SATUK_LOGINCTL_SESSION_ID", "")
        .env_remove("SATUK_NAMESPACE")
        .env_remove("XDG_SESSION_ID");
    for (name, value) in extra {
        command.env(name, value);
    }
    let child = command.spawn().expect("spawn satuk-session");
    SessionGuard {
        child,
        pid_files: vec![layout.wm_pid.clone(), layout.shell_pid.clone()],
    }
}

fn send_logout(layout: &Layout, guard: &mut SessionGuard) -> i32 {
    let logout = Command::new(SESSION_BIN)
        .arg("logout")
        .env("XDG_RUNTIME_DIR", &layout.runtime)
        .env("SATUK_NAMESPACE", format!("session-{}", guard.pid()))
        .env_remove("SATUK_SESSION_LOG")
        .output()
        .expect("run logout client");
    assert!(logout.status.success(), "logout client failed");
    let exit = guard.wait_exit(WAIT_LIMIT).expect("session exit");
    exit.code().expect("exit code")
}

fn read_timeline(layout: &Layout) -> String {
    fs::read_to_string(&layout.log).unwrap_or_default()
}

fn wait_timeline_contains(layout: &Layout, needle: &str, timeout: Duration) -> bool {
    common::wait_until(|| read_timeline(layout).contains(needle), timeout)
}

fn event_labels(text: &str, event: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains(&format!("\"event\":\"{event}\"")))
        .filter_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).ok()?;
            value["detail"]["label"].as_str().map(String::from)
        })
        .collect()
}

#[test]
fn suspend_stops_and_restarts_sensitive_entries_in_order_and_locks() {
    if !dbus_daemon_available() {
        return;
    }
    let root = common::make_temp_dir("suspend-order");
    let bus = spawn_bus(&root);
    let layout = make_layout(&root);
    let mut pid_files: Vec<PathBuf> = Vec::new();
    let mut markers: Vec<PathBuf> = Vec::new();
    for name in ["alpha", "beta", "gamma"] {
        let pid_file = root.join(format!("{name}.pid"));
        let marker = root.join(format!("{name}.marker"));
        write_entry(
            &layout,
            &format!("{name}.desktop"),
            true,
            &pid_file,
            &marker,
        );
        pid_files.push(pid_file);
        markers.push(marker);
    }
    let plain_pid = root.join("plain.pid");
    let plain_marker = root.join("plain.marker");
    write_entry(&layout, "plain.desktop", false, &plain_pid, &plain_marker);
    let record = root.join("loginctl.calls");
    let mut guard = spawn_session(
        &layout,
        &[
            ("DBUS_SYSTEM_BUS_ADDRESS", bus.address.clone()),
            ("SATUK_LOGINCTL_RECORD", record.display().to_string()),
        ],
    );
    for path in &pid_files {
        guard.pid_files.push(path.clone());
    }
    guard.pid_files.push(plain_pid.clone());
    for marker in &markers {
        assert!(
            common::wait_until(|| marker.exists(), WAIT_LIMIT),
            "{} never started",
            marker.display()
        );
    }
    assert!(
        common::wait_until(|| plain_marker.exists(), WAIT_LIMIT),
        "the insensitive entry never started"
    );
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"ready\"", WAIT_LIMIT),
        "the session never became ready"
    );
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"suspend-subscribed\"", WAIT_LIMIT),
        "the suspend feed never subscribed: {}",
        read_timeline(&layout)
    );
    let original_pids: Vec<Option<u32>> = pid_files
        .iter()
        .map(|path| common::read_pid_file(path))
        .collect();
    let original_plain = common::read_pid_file(&plain_pid).expect("plain pid");

    let emitter = login1_emitter(&bus.address);
    emit_prepare(&emitter, true);
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"suspend-requested\"", WAIT_LIMIT),
        "suspend-requested was never recorded: {}",
        read_timeline(&layout)
    );
    let timeline = read_timeline(&layout);
    assert!(
        timeline.contains("\"policy\":\"lock\""),
        "the lock policy must be recorded: {timeline}"
    );
    assert_eq!(
        event_labels(&timeline, "suspend-stopped"),
        [
            "alpha.desktop".to_string(),
            "beta.desktop".to_string(),
            "gamma.desktop".to_string(),
        ],
        "stops must cover the sensitive entries in the original order: {timeline}"
    );
    assert!(
        !event_labels(&timeline, "suspend-stopped")
            .iter()
            .any(|label| label == "plain.desktop"),
        "the insensitive entry must not be stopped: {timeline}"
    );
    assert!(
        timeline.contains("\"event\":\"lock-requested\""),
        "the suspend must lock the session: {timeline}"
    );
    assert!(
        fs::read_to_string(&record)
            .expect("loginctl record")
            .contains("lock-session"),
        "loginctl lock-session must run during suspend"
    );
    for pid_file in &pid_files {
        let pid = common::read_pid_file(pid_file).expect("pid file");
        assert!(
            !common::pid_alive(pid),
            "sensitive stub {pid} survived suspend"
        );
    }
    let plain_now = common::read_pid_file(&plain_pid).expect("plain pid file");
    assert_eq!(
        plain_now, original_plain,
        "the plain entry must keep its pid"
    );
    assert!(
        common::pid_alive(plain_now),
        "the plain entry must stay alive"
    );

    emit_prepare(&emitter, false);
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"resumed\"", WAIT_LIMIT),
        "resumed was never recorded: {}",
        read_timeline(&layout)
    );
    for (name, (path, original)) in ["alpha", "beta", "gamma"]
        .iter()
        .zip(pid_files.iter().zip(original_pids.iter()))
    {
        assert!(
            common::wait_until(
                || common::read_pid_file(path)
                    .map(|pid| Some(&pid) != original.as_ref())
                    .unwrap_or(false),
                WAIT_LIMIT
            ),
            "{name} never restarted after the resume"
        );
    }
    let timeline = read_timeline(&layout);
    let resumed_at = timeline
        .find("\"event\":\"resumed\"")
        .expect("resumed position");
    let restarted: Vec<String> = event_labels(&timeline[resumed_at..], "suspend-restarted");
    assert_eq!(
        restarted,
        [
            "alpha.desktop".to_string(),
            "beta.desktop".to_string(),
            "gamma.desktop".to_string(),
        ],
        "restarts must follow the original order: {timeline}"
    );
    assert_eq!(
        send_logout(&layout, &mut guard),
        0,
        "clean exit after resume"
    );
    common::remove_dir(&root);
}

#[test]
fn an_unreachable_bus_degrades_exactly_once() {
    let root = common::make_temp_dir("suspend-degraded");
    let layout = make_layout(&root);
    let absent = root.join("absent-bus.socket");
    let mut guard = spawn_session(
        &layout,
        &[(
            "DBUS_SYSTEM_BUS_ADDRESS",
            format!("unix:path={}", absent.display()),
        )],
    );
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"suspend-degraded\"", WAIT_LIMIT),
        "the degraded event was never recorded: {}",
        read_timeline(&layout)
    );
    let timeline = read_timeline(&layout);
    assert_eq!(
        timeline.matches("\"event\":\"suspend-degraded\"").count(),
        1,
        "the degraded path must not retry: {timeline}"
    );
    assert!(
        !timeline.contains("\"event\":\"suspend-requested\""),
        "no coordination may run while degraded: {timeline}"
    );
    assert_eq!(send_logout(&layout, &mut guard), 0);
    common::remove_dir(&root);
}

#[test]
fn a_skip_policy_never_locks_on_suspend() {
    if !dbus_daemon_available() {
        return;
    }
    let root = common::make_temp_dir("suspend-skip");
    let bus = spawn_bus(&root);
    let layout = make_layout(&root);
    let sensitive_pid = root.join("solo.pid");
    let sensitive_marker = root.join("solo.marker");
    write_entry(
        &layout,
        "solo.desktop",
        true,
        &sensitive_pid,
        &sensitive_marker,
    );
    let mut guard = spawn_session(
        &layout,
        &[
            ("DBUS_SYSTEM_BUS_ADDRESS", bus.address.clone()),
            ("SATUK_SUSPEND_LOCK", "no".to_string()),
        ],
    );
    guard.pid_files.push(sensitive_pid.clone());
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"ready\"", WAIT_LIMIT),
        "the session never became ready"
    );
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"suspend-subscribed\"", WAIT_LIMIT),
        "the suspend feed never subscribed: {}",
        read_timeline(&layout)
    );
    assert!(
        common::wait_until(|| sensitive_marker.exists(), WAIT_LIMIT),
        "the sensitive entry never started"
    );
    let original = common::read_pid_file(&sensitive_pid).expect("solo pid");
    let emitter = login1_emitter(&bus.address);
    emit_prepare(&emitter, true);
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"suspend-requested\"", WAIT_LIMIT),
        "suspend-requested was never recorded: {}",
        read_timeline(&layout)
    );
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"suspend-stopped\"", WAIT_LIMIT),
        "the sensitive entry was never stopped: {}",
        read_timeline(&layout)
    );
    let timeline = read_timeline(&layout);
    assert!(
        timeline.contains("\"policy\":\"skip\""),
        "the skip policy must be recorded: {timeline}"
    );
    assert!(
        !timeline.contains("\"event\":\"lock-requested\""),
        "a skip policy must not lock: {timeline}"
    );
    assert!(
        common::wait_until(|| !common::pid_alive(original), Duration::from_secs(5)),
        "the sensitive stub must be stopped"
    );
    emit_prepare(&emitter, false);
    assert!(
        wait_timeline_contains(&layout, "\"event\":\"suspend-restarted\"", WAIT_LIMIT),
        "the entry was never restarted: {}",
        read_timeline(&layout)
    );
    assert_eq!(send_logout(&layout, &mut guard), 0);
    common::remove_dir(&root);
}
