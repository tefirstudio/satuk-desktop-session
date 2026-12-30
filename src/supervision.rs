use std::collections::{HashSet, VecDeque};
use std::io;
use std::os::unix::net::UnixListener;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Child;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::autostart::{self, ResolvedAutostart, SkippedEntry};
use crate::control::{self, ControlAction};
use crate::environment;
use crate::ipc;
use crate::launch::{self, ParsedCommand};
use crate::locale::Locale;
use crate::lock::{self, LogindBus};
use crate::plan::SessionType;
use crate::ready;
use crate::suspend::{self, Coordinator, SleepEvent, SuspendHost};
use crate::timeline::Timeline;

pub const DEFAULT_READY_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_STOP_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_SHELL_RESTARTS: u64 = 3;
pub const DEFAULT_SHELL_RESTART_WINDOW_MS: u64 = 60_000;

const PROBE_WINDOW: Duration = Duration::from_secs(1);
const PING_WINDOW: Duration = Duration::from_millis(500);
const PING_REQUEST_ID: u64 = 1;
const LOOP_TICK: Duration = Duration::from_secs(30);
const MAX_KILL_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flags {
    pub ready_timeout_ms: u64,
    pub stop_timeout_ms: u64,
    pub shell_restarts: u64,
    pub shell_restart_window_ms: u64,
}

impl Default for Flags {
    fn default() -> Self {
        Flags {
            ready_timeout_ms: DEFAULT_READY_TIMEOUT_MS,
            stop_timeout_ms: DEFAULT_STOP_TIMEOUT_MS,
            shell_restarts: DEFAULT_SHELL_RESTARTS,
            shell_restart_window_ms: DEFAULT_SHELL_RESTART_WINDOW_MS,
        }
    }
}

#[derive(Debug)]
enum SessionEvent {
    Exit {
        pid: u32,
        code: Option<i32>,
        signal: i32,
    },
    Signal(i32),
    Control(std::os::unix::net::UnixStream),
    Suspend(SleepEvent),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Role {
    Wm,
    Shell,
    Autostart(String),
}

impl Role {
    fn kind(&self) -> &'static str {
        match self {
            Role::Wm => "wm",
            Role::Shell => "shell",
            Role::Autostart(_) => "autostart",
        }
    }

    fn label(&self) -> String {
        match self {
            Role::Autostart(label) => label.clone(),
            other => other.kind().to_string(),
        }
    }
}

struct ProcessRecord {
    pid: u32,
    role: Role,
    stop_deadline: Option<Instant>,
    kill_sent: bool,
    kill_attempts: u32,
}

struct PendingLaunch {
    at: Instant,
    entry: ResolvedAutostart,
}

enum StopReason {
    Signal,
    LogoutRequest,
}

enum WmWaitOutcome {
    Ready,
    Timeout,
    WmGone,
    Stop(StopReason),
}

enum ProbeOutcome {
    Stable(&'static str),
    ShellGaveUp,
    Logout(&'static str),
}

struct Session {
    session_type: SessionType,
    flags: Flags,
    locale: Locale,
    timeline: Timeline,
    executor: control::SystemExecutor,
    variables: Vec<(String, String)>,
    wm_socket: Option<PathBuf>,
    control_path: Option<PathBuf>,
    processes: Vec<ProcessRecord>,
    events: Receiver<SessionEvent>,
    sender: Sender<SessionEvent>,
    pending: Vec<PendingLaunch>,
    shell_restarts: VecDeque<Instant>,
    shell_command: ParsedCommand,
    shell_custom: bool,
    shell_gave_up: bool,
    stage: &'static str,
    logging_out: bool,
    kill_used: bool,
    coordinator: Coordinator,
}

pub fn run_session(session_type: SessionType, flags: Flags) -> i32 {
    let locale = crate::locale::detect_from_environment();
    let timeline = Timeline::from_environment(std::process::id());
    timeline.emit(
        "session",
        "session-start",
        Some(serde_json::json!({
            "session": session_type.as_str(),
            "pid": std::process::id(),
        })),
    );
    let namespace = environment::namespace(std::process::id());
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);

    let mut wm_socket = None;
    let mut control_path = None;
    let mut control_listener = None;
    if let Some(runtime) = &runtime_dir {
        if control::prepare_runtime_directory(runtime).is_err() {
            return abort_start(timeline, "runtime-directory-failed", None);
        }
        let ipc = environment::socket_path(runtime, &namespace);
        let ctl = environment::control_path(runtime, &namespace);
        match control::bind(&ctl) {
            Ok(socket) => {
                wm_socket = Some(ipc);
                control_path = Some(socket.path.clone());
                control_listener = Some(socket.listener);
            }
            Err(_) => {
                return abort_start(
                    timeline,
                    "control-bind-failed",
                    control_path.take().as_deref(),
                );
            }
        }
    }

    let variables = environment::session_variables(session_type, &namespace, wm_socket.as_deref());
    let (sender, events) = channel::<SessionEvent>();

    if let Some(listener) = &control_listener {
        match listener.try_clone() {
            Ok(cloned) => start_control_thread(cloned, sender.clone()),
            Err(_) => {
                return abort_start(timeline, "control-thread-failed", control_path.as_deref());
            }
        }
    }

    match Signals::new([SIGTERM, SIGINT, SIGHUP]) {
        Ok(signals) => start_signal_thread(signals, sender.clone()),
        Err(_) => {
            return abort_start(timeline, "signal-thread-failed", control_path.as_deref());
        }
    }

    let (shell_command, shell_custom) = match override_command("SATUK_SESSION_SHELL") {
        Ok(Some(command)) => (command, true),
        Ok(None) => (
            ParsedCommand {
                program: "satuk-shell".to_string(),
                arguments: Vec::new(),
            },
            false,
        ),
        Err(_) => {
            timeline.emit(
                "shell",
                "override-invalid",
                Some(serde_json::json!({ "name": "SATUK_SESSION_SHELL" })),
            );
            return abort_start(timeline, "override-invalid", control_path.as_deref());
        }
    };

    let suspend_lock =
        suspend::lock_policy(std::env::var(suspend::LOCK_POLICY_ENV).ok().as_deref());
    let mut session = Session {
        session_type,
        flags,
        locale,
        timeline,
        executor: control::SystemExecutor,
        variables,
        wm_socket,
        control_path,
        processes: Vec::new(),
        events,
        sender,
        pending: Vec::new(),
        shell_restarts: VecDeque::new(),
        shell_command,
        shell_custom,
        shell_gave_up: false,
        stage: "wm",
        logging_out: false,
        kill_used: false,
        coordinator: suspend::Coordinator::new(suspend_lock),
    };
    let code = session.execute();
    session.finish(code)
}

fn abort_start(timeline: Timeline, event: &'static str, control: Option<&std::path::Path>) -> i32 {
    timeline.emit("session", event, None);
    if let Some(path) = control {
        let _ = std::fs::remove_file(path);
    }
    timeline.emit(
        "session",
        "session-exit",
        Some(serde_json::json!({ "code": 1 })),
    );
    1
}

fn override_command(name: &str) -> Result<Option<ParsedCommand>, launch::CommandError> {
    match std::env::var_os(name) {
        None => Ok(None),
        Some(value) if value.is_empty() => Ok(None),
        Some(value) => launch::parse_override(&value).map(Some),
    }
}

fn autostart_directories() -> autostart::AutostartDirectories {
    let config_home = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(value) if !value.is_empty() => Some(PathBuf::from(value)),
        _ => std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")),
    };
    let config_dirs = match std::env::var_os("XDG_CONFIG_DIRS") {
        Some(value) if !value.is_empty() => std::env::split_paths(&value)
            .filter(|path| !path.as_os_str().is_empty())
            .collect::<Vec<PathBuf>>(),
        _ => vec![PathBuf::from("/etc/xdg")],
    };
    autostart::default_directories(config_home.as_deref(), &config_dirs)
}

fn is_direct_child(parent: u32, child: u32) -> bool {
    let Ok(raw) = i32::try_from(child) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(PathBuf::from(format!("/proc/{raw}/stat"))) else {
        return false;
    };
    let Some(close) = text.rfind(')') else {
        return false;
    };
    let mut fields = text[close + 1..].split_whitespace();
    let _state = fields.next();
    let Some(ppid) = fields.next().and_then(|value| value.parse::<u32>().ok()) else {
        return false;
    };
    ppid == parent
}

fn start_signal_thread(signals: Signals, sender: Sender<SessionEvent>) {
    let _ = thread::Builder::new()
        .name("signals".to_string())
        .spawn(move || {
            let mut signals = signals;
            for signal in &mut signals {
                let _ = sender.send(SessionEvent::Signal(signal));
            }
        });
}

fn start_control_thread(listener: UnixListener, sender: Sender<SessionEvent>) {
    let _ = thread::Builder::new()
        .name("control".to_string())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        if sender.send(SessionEvent::Control(stream)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
}

impl Session {
    fn execute(&mut self) -> i32 {
        self.stage = "wm";
        self.timeline.emit("wm", "stage-start", None);
        let (wm_command, wm_custom) = match override_command("SATUK_SESSION_WM") {
            Ok(Some(command)) => (command, true),
            Ok(None) => (
                ParsedCommand {
                    program: self.session_type.default_wm().to_string(),
                    arguments: Vec::new(),
                },
                false,
            ),
            Err(_) => {
                self.timeline.emit(
                    "wm",
                    "override-invalid",
                    Some(serde_json::json!({ "name": "SATUK_SESSION_WM" })),
                );
                self.timeline.emit(
                    "wm",
                    "stage-failed",
                    Some(serde_json::json!({ "reason": "override-invalid" })),
                );
                return 1;
            }
        };
        let wm_pid = match self.spawn_child(&wm_command, Role::Wm, wm_custom) {
            Ok(pid) => pid,
            Err(_) => {
                self.timeline.emit(
                    "wm",
                    "stage-failed",
                    Some(serde_json::json!({ "reason": "spawn-failed" })),
                );
                return 1;
            }
        };

        self.stage = "ready-wait";
        self.timeline.emit(
            "ready-wait",
            "stage-start",
            Some(serde_json::json!({ "timeout_ms": self.flags.ready_timeout_ms })),
        );
        let deadline = Instant::now() + Duration::from_millis(self.flags.ready_timeout_ms);
        match self.wait_wm_ready(wm_pid, deadline) {
            WmWaitOutcome::Ready => {
                self.timeline.emit(
                    "ready-wait",
                    "wm-ready",
                    Some(serde_json::json!({ "pid": wm_pid })),
                );
            }
            WmWaitOutcome::Stop(reason) => {
                let label = match reason {
                    StopReason::Signal => "signal",
                    StopReason::LogoutRequest => "logout-request",
                };
                self.timeline.emit("ready-wait", "stage-done", None);
                return self.logout(label);
            }
            _ => {
                self.timeline.emit(
                    "ready-wait",
                    "wm-not-ready",
                    Some(serde_json::json!({ "pid": wm_pid })),
                );
                self.stop_processes(&[wm_pid]);
                self.timeline.emit(
                    "ready-wait",
                    "stage-failed",
                    Some(serde_json::json!({ "reason": "wm-not-ready" })),
                );
                return 3;
            }
        }

        self.stage = "shell";
        self.timeline.emit("shell", "stage-start", None);
        let shell_command = self.shell_command.clone();
        match self.spawn_child(&shell_command, Role::Shell, self.shell_custom) {
            Ok(_) => {}
            Err(_) => {
                self.shell_gave_up = true;
                self.timeline.emit(
                    "shell",
                    "shell-gave-up",
                    Some(serde_json::json!({ "reason": "spawn-failed" })),
                );
            }
        }

        self.stage = "probe";
        if self.shell_gave_up {
            self.timeline.emit("probe", "probe-skipped", None);
        } else {
            self.timeline.emit("probe", "stage-start", None);
            let shell_pid = self
                .processes
                .iter()
                .find(|record| record.role == Role::Shell)
                .map(|record| record.pid);
            match self.run_probe(wm_pid, shell_pid) {
                ProbeOutcome::Stable(level) => {
                    self.timeline.emit(
                        "probe",
                        "probe-passed",
                        Some(serde_json::json!({ "level": level })),
                    );
                }
                ProbeOutcome::ShellGaveUp => {
                    self.timeline.emit("probe", "probe-degraded", None);
                }
                ProbeOutcome::Logout(label) => {
                    self.timeline.emit("probe", "stage-done", None);
                    return self.logout(label);
                }
            }
        }

        self.stage = "autostart";
        self.timeline.emit("autostart", "stage-start", None);
        self.launch_autostart();
        self.timeline.emit(
            "autostart",
            "stage-done",
            Some(serde_json::json!({ "pending": self.pending.len() })),
        );

        self.stage = "ready";
        self.timeline.emit("ready", "ready", None);

        self.stage = "supervise";
        self.start_suspend_feed();
        self.supervise()
    }

    fn start_suspend_feed(&mut self) {
        let address = std::env::var("DBUS_SYSTEM_BUS_ADDRESS")
            .ok()
            .filter(|value| !value.is_empty());
        let sender = self.sender.clone();
        let _ = thread::Builder::new()
            .name("suspend".to_string())
            .spawn(move || {
                let mut source = suspend::LogindSignals::default();
                suspend::feed(&mut source, address.as_deref(), |event| {
                    sender.send(SessionEvent::Suspend(event)).is_ok()
                });
            });
    }

    fn prepare_suspend(&mut self) {
        let mut coordinator = std::mem::take(&mut self.coordinator);
        self.stage = "suspend";
        coordinator.entering_sleep(self);
        self.stage = "supervise";
        self.coordinator = coordinator;
    }

    fn resume_suspend(&mut self) {
        let mut coordinator = std::mem::take(&mut self.coordinator);
        self.stage = "suspend";
        coordinator.woke_up(self);
        self.stage = "supervise";
        self.coordinator = coordinator;
    }

    fn wait_wm_ready(&mut self, wm_pid: u32, deadline: Instant) -> WmWaitOutcome {
        let fallback_until = Instant::now() + ready::FALLBACK_WAIT;
        let socket = self.wm_socket.clone();
        loop {
            match socket.as_deref() {
                Some(path) => {
                    if ready::try_connect(path) {
                        return WmWaitOutcome::Ready;
                    }
                    if Instant::now() >= deadline {
                        return WmWaitOutcome::Timeout;
                    }
                }
                None => {
                    if Instant::now() >= fallback_until {
                        return WmWaitOutcome::Ready;
                    }
                }
            }
            match self.events.recv_timeout(ready::CONNECT_INTERVAL) {
                Ok(SessionEvent::Exit { pid, code, signal }) => {
                    if pid == wm_pid {
                        self.record_exit(pid, code, signal);
                        return WmWaitOutcome::WmGone;
                    }
                    self.record_exit(pid, code, signal);
                }
                Ok(SessionEvent::Signal(number)) => {
                    self.timeline.emit(
                        self.stage,
                        "signal-received",
                        Some(serde_json::json!({ "signal": number })),
                    );
                    return WmWaitOutcome::Stop(StopReason::Signal);
                }
                Ok(SessionEvent::Control(mut stream)) => match self.handle_control(&mut stream) {
                    ControlAction::Logout => return WmWaitOutcome::Stop(StopReason::LogoutRequest),
                    ControlAction::Lock => self.handle_lock_request(),
                    ControlAction::Ignore => {}
                },
                Ok(SessionEvent::Suspend(_)) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return WmWaitOutcome::Timeout,
            }
        }
    }

    fn run_probe(&mut self, wm_pid: u32, shell_pid: Option<u32>) -> ProbeOutcome {
        let mut shell_pid = shell_pid;
        loop {
            match self.events.recv_timeout(PROBE_WINDOW) {
                Ok(SessionEvent::Exit { pid, code, signal }) => {
                    if Some(pid) == shell_pid {
                        self.handle_shell_exit(pid, code, signal);
                        if self.shell_gave_up {
                            return ProbeOutcome::ShellGaveUp;
                        }
                        shell_pid = self
                            .processes
                            .iter()
                            .find(|record| record.role == Role::Shell)
                            .map(|record| record.pid);
                        continue;
                    }
                    if pid == wm_pid {
                        self.record_exit(pid, code, signal);
                        return ProbeOutcome::Logout("wm-exit");
                    }
                    self.record_exit(pid, code, signal);
                }
                Ok(SessionEvent::Signal(number)) => {
                    self.timeline.emit(
                        self.stage,
                        "signal-received",
                        Some(serde_json::json!({ "signal": number })),
                    );
                    return ProbeOutcome::Logout("signal");
                }
                Ok(SessionEvent::Control(mut stream)) => match self.handle_control(&mut stream) {
                    ControlAction::Logout => return ProbeOutcome::Logout("logout-request"),
                    ControlAction::Lock => self.handle_lock_request(),
                    ControlAction::Ignore => {}
                },
                Ok(SessionEvent::Suspend(_)) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let socket = self.wm_socket.clone();
        match socket {
            Some(path) => match ipc::ping(&path, PING_REQUEST_ID, PING_WINDOW) {
                Ok(()) => ProbeOutcome::Stable("ping"),
                Err(failure) => {
                    let mut detail = serde_json::json!({ "reason": failure.reason() });
                    if let Some(code) = failure.code() {
                        detail["code"] = serde_json::json!(code);
                    }
                    self.timeline
                        .emit("probe", "probe-ping-failed", Some(detail));
                    if ready::try_connect(&path) {
                        ProbeOutcome::Stable("socket")
                    } else {
                        ProbeOutcome::Logout("wm-exit")
                    }
                }
            },
            None => {
                self.timeline.emit(
                    "probe",
                    "probe-ping-failed",
                    Some(serde_json::json!({ "reason": "no-socket" })),
                );
                if self.processes.iter().any(|record| record.pid == wm_pid) {
                    ProbeOutcome::Stable("liveness")
                } else {
                    ProbeOutcome::Logout("wm-exit")
                }
            }
        }
    }

    fn handle_shell_exit(&mut self, pid: u32, code: Option<i32>, signal: i32) {
        self.record_exit(pid, code, signal);
        let now = Instant::now();
        let window = Duration::from_millis(self.flags.shell_restart_window_ms);
        self.shell_restarts.push_back(now);
        while let Some(front) = self.shell_restarts.front() {
            if now.duration_since(*front) > window {
                self.shell_restarts.pop_front();
            } else {
                break;
            }
        }
        if self.shell_restarts.len() > self.flags.shell_restarts as usize {
            self.shell_gave_up = true;
            self.timeline.emit(
                "shell",
                "shell-gave-up",
                Some(serde_json::json!({ "reason": "restart-limit" })),
            );
            return;
        }
        let command = self.shell_command.clone();
        match self.spawn_child(&command, Role::Shell, self.shell_custom) {
            Ok(_) => {
                self.timeline.emit(
                    "shell",
                    "shell-restart",
                    Some(serde_json::json!({ "count": self.shell_restarts.len() })),
                );
            }
            Err(_) => {
                self.shell_gave_up = true;
                self.timeline.emit(
                    "shell",
                    "shell-gave-up",
                    Some(serde_json::json!({ "reason": "spawn-failed" })),
                );
            }
        }
    }

    fn launch_autostart(&mut self) {
        let directories = autostart_directories();
        let desktop_names = self.desktop_names();
        let (resolved, skipped): (Vec<ResolvedAutostart>, Vec<SkippedEntry>) =
            autostart::plan_launches(&directories, &desktop_names, &self.locale, &|name: &str| {
                launch::resolve(name)
            });
        for skip in skipped {
            self.timeline.emit(
                "autostart",
                "autostart-skip",
                Some(serde_json::json!({
                    "label": skip.label,
                    "reason": skip.reason.as_str(),
                })),
            );
        }
        for entry in resolved {
            if entry.suspend_sensitive {
                self.coordinator.watch(entry.clone());
            }
            match entry.delay {
                Some(delay) => {
                    self.timeline.emit(
                        "autostart",
                        "autostart-delayed",
                        Some(serde_json::json!({
                            "label": entry.label,
                            "delay_ms": delay.as_millis(),
                        })),
                    );
                    self.pending.push(PendingLaunch {
                        at: Instant::now() + delay,
                        entry,
                    });
                }
                None => self.launch_entry(entry),
            }
        }
    }

    fn launch_entry(&mut self, entry: ResolvedAutostart) {
        let label = entry.label.clone();
        let command = entry.command.clone();
        match self.spawn_child(&command, Role::Autostart(label.clone()), false) {
            Ok(_) => {
                self.timeline.emit(
                    "autostart",
                    "autostart-spawn",
                    Some(serde_json::json!({ "label": label })),
                );
            }
            Err(_) => {
                self.timeline.emit(
                    "autostart",
                    "autostart-failed",
                    Some(serde_json::json!({ "label": label })),
                );
            }
        }
    }

    fn fire_pending_launches(&mut self) {
        let now = Instant::now();
        let mut due = Vec::new();
        let mut still_pending = Vec::new();
        let pending = std::mem::take(&mut self.pending);
        for launch in pending {
            if launch.at <= now {
                due.push(launch.entry);
            } else {
                still_pending.push(launch);
            }
        }
        self.pending = still_pending;
        for entry in due {
            self.launch_entry(entry);
        }
    }

    fn supervise(&mut self) -> i32 {
        loop {
            let now = Instant::now();
            let timeout = self
                .pending
                .iter()
                .map(|launch| launch.at)
                .min()
                .map(|at| at.saturating_duration_since(now))
                .unwrap_or_else(|| LOOP_TICK)
                .min(LOOP_TICK);
            match self.events.recv_timeout(timeout) {
                Ok(SessionEvent::Exit { pid, code, signal }) => {
                    let role = self
                        .processes
                        .iter()
                        .find(|record| record.pid == pid)
                        .map(|record| record.role.clone());
                    match role {
                        Some(Role::Wm) => {
                            self.record_exit(pid, code, signal);
                            return self.logout("wm-exit");
                        }
                        Some(Role::Shell) => {
                            self.handle_shell_exit(pid, code, signal);
                        }
                        _ => {
                            self.record_exit(pid, code, signal);
                        }
                    }
                }
                Ok(SessionEvent::Signal(number)) => {
                    self.timeline.emit(
                        "supervise",
                        "signal-received",
                        Some(serde_json::json!({ "signal": number })),
                    );
                    return self.logout("signal");
                }
                Ok(SessionEvent::Control(mut stream)) => match self.handle_control(&mut stream) {
                    ControlAction::Logout => return self.logout("logout-request"),
                    ControlAction::Lock => self.handle_lock_request(),
                    ControlAction::Ignore => {}
                },
                Ok(SessionEvent::Suspend(SleepEvent::Online)) => {
                    self.timeline.emit("suspend", "suspend-subscribed", None);
                }
                Ok(SessionEvent::Suspend(SleepEvent::Prepare(true))) => self.prepare_suspend(),
                Ok(SessionEvent::Suspend(SleepEvent::Prepare(false))) => self.resume_suspend(),
                Ok(SessionEvent::Suspend(SleepEvent::Offline)) => {
                    self.timeline.emit("suspend", "suspend-degraded", None);
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.fire_pending_launches();
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.timeline.emit("supervise", "internal-error", None);
                    return 1;
                }
            }
        }
    }

    fn logout(&mut self, reason: &'static str) -> i32 {
        if self.logging_out {
            return 0;
        }
        self.logging_out = true;
        self.stage = "logout";
        self.timeline.emit(
            "logout",
            "logout-start",
            Some(serde_json::json!({ "reason": reason })),
        );
        if let Some(path) = &self.control_path {
            let _ = std::fs::remove_file(path);
        }
        for launch in &self.pending {
            self.timeline.emit(
                "autostart",
                "autostart-cancelled",
                Some(serde_json::json!({ "label": launch.entry.label })),
            );
        }
        self.pending.clear();
        let mut foreground: Vec<u32> = Vec::new();
        let mut wm_pid = None;
        for record in &self.processes {
            match record.role {
                Role::Wm => wm_pid = Some(record.pid),
                _ => foreground.push(record.pid),
            }
        }
        self.stop_processes(&foreground);
        if let Some(pid) = wm_pid {
            self.stop_processes(&[pid]);
        }
        let code = if self.kill_used { 4 } else { 0 };
        self.timeline.emit(
            "logout",
            "logout-done",
            Some(serde_json::json!({ "forced": self.kill_used, "exit_code": code })),
        );
        code
    }

    fn stop_processes(&mut self, targets: &[u32]) {
        let stop_timeout = Duration::from_millis(self.flags.stop_timeout_ms);
        let mut remaining: HashSet<u32> = HashSet::new();
        let started = Instant::now();
        for pid in targets {
            let alive = self.processes.iter().any(|record| record.pid == *pid);
            if !alive {
                continue;
            }
            self.send_signal(*pid, Signal::TERM, "stop-term");
            if let Some(record) = self.processes.iter_mut().find(|record| record.pid == *pid) {
                record.stop_deadline = Some(started + stop_timeout);
            }
            remaining.insert(*pid);
        }
        let mut stuck_rounds: u32 = 0;
        while !remaining.is_empty() {
            let next_deadline = self
                .processes
                .iter()
                .filter(|record| remaining.contains(&record.pid))
                .filter_map(|record| record.stop_deadline)
                .min();
            let tick = next_deadline
                .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|| Duration::from_millis(200));
            match self.events.recv_timeout(tick) {
                Ok(SessionEvent::Exit { pid, code, signal }) => {
                    self.record_exit(pid, code, signal);
                    remaining.remove(&pid);
                }
                Ok(SessionEvent::Signal(_)) => {}
                Ok(SessionEvent::Control(mut stream)) => {
                    control::respond(&mut stream, "busy");
                }
                Ok(SessionEvent::Suspend(_)) => {}
                Err(RecvTimeoutError::Timeout) => {
                    let now = Instant::now();
                    let due: Vec<u32> = self
                        .processes
                        .iter()
                        .filter(|record| remaining.contains(&record.pid) && !record.kill_sent)
                        .filter(|record| {
                            record
                                .stop_deadline
                                .map(|deadline| deadline <= now)
                                .unwrap_or(true)
                        })
                        .map(|record| record.pid)
                        .collect();
                    for pid in due {
                        if is_direct_child(std::process::id(), pid) {
                            self.send_signal(pid, Signal::KILL, "stop-kill");
                            if let Some(record) =
                                self.processes.iter_mut().find(|record| record.pid == pid)
                            {
                                record.kill_sent = true;
                                record.stop_deadline = Some(now + stop_timeout);
                            }
                            self.kill_used = true;
                        } else if let Some(record) =
                            self.processes.iter_mut().find(|record| record.pid == pid)
                        {
                            record.kill_attempts += 1;
                            if record.kill_attempts >= MAX_KILL_ATTEMPTS {
                                self.timeline.emit(
                                    "logout",
                                    "child-untraceable",
                                    Some(serde_json::json!({ "pid": pid })),
                                );
                                remaining.remove(&pid);
                            } else {
                                record.stop_deadline = Some(now + stop_timeout);
                            }
                        }
                    }
                    let unresolved = remaining.iter().all(|pid| {
                        self.processes
                            .iter()
                            .find(|record| record.pid == *pid)
                            .map(|record| {
                                record.kill_sent
                                    && record
                                        .stop_deadline
                                        .map(|deadline| deadline <= now)
                                        .unwrap_or(true)
                            })
                            .unwrap_or(true)
                    });
                    if unresolved {
                        stuck_rounds += 1;
                        if stuck_rounds >= 2 {
                            for pid in remaining.drain() {
                                self.timeline.emit(
                                    "logout",
                                    "reap-timeout",
                                    Some(serde_json::json!({ "pid": pid })),
                                );
                            }
                        }
                    } else {
                        stuck_rounds = 0;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn send_signal(&mut self, pid: u32, signal: Signal, event: &'static str) {
        let Ok(raw) = i32::try_from(pid) else {
            return;
        };
        let Some(target) = Pid::from_raw(raw) else {
            return;
        };
        let result = kill_process(target, signal);
        let failure = result.err().map(|error| match error.kind() {
            io::ErrorKind::NotFound => "not-found",
            io::ErrorKind::PermissionDenied => "permission-denied",
            _ => "error",
        });
        self.timeline.emit(
            self.stage,
            event,
            Some(serde_json::json!({
                "pid": pid,
                "signal": signal.as_raw(),
                "delivered": failure.is_none(),
                "failure": failure,
            })),
        );
    }

    fn record_exit(&mut self, pid: u32, code: Option<i32>, signal: i32) -> Option<Role> {
        let position = self.processes.iter().position(|record| record.pid == pid)?;
        let record = self.processes.remove(position);
        let outcome = if record.kill_sent {
            "killed-timeout".to_string()
        } else if let Some(exit_code) = code {
            format!("exited({exit_code})")
        } else {
            format!("signaled({signal})")
        };
        let mut detail = serde_json::json!({
            "role": record.role.kind(),
            "label": record.role.label(),
            "pid": pid,
            "outcome": outcome,
        });
        if let Some(exit_code) = code {
            detail["code"] = serde_json::json!(exit_code);
        }
        if code.is_none() && signal != 0 {
            detail["signal"] = serde_json::json!(signal);
        }
        self.timeline.emit(self.stage, "child-exit", Some(detail));
        Some(record.role)
    }

    fn spawn_child(
        &mut self,
        command: &ParsedCommand,
        role: Role,
        custom: bool,
    ) -> io::Result<u32> {
        let child: Child = launch::spawn(command, &self.variables)?;
        let pid = child.id();
        let sender = self.sender.clone();
        let _ = thread::Builder::new()
            .name(format!("watch-{pid}"))
            .spawn(move || {
                let mut child = child;
                let status = child.wait();
                let (code, signal) = match status {
                    Ok(status) => (status.code(), status.signal().unwrap_or(0)),
                    Err(_) => (None, 0),
                };
                let _ = sender.send(SessionEvent::Exit { pid, code, signal });
            });
        let kind = role.kind();
        let label = role.label();
        self.processes.push(ProcessRecord {
            pid,
            role,
            stop_deadline: None,
            kill_sent: false,
            kill_attempts: 0,
        });
        self.timeline.emit(
            self.stage,
            "spawn",
            Some(serde_json::json!({
                "role": kind,
                "label": label,
                "pid": pid,
                "custom": custom,
            })),
        );
        Ok(pid)
    }

    fn desktop_names(&self) -> Vec<String> {
        self.variables
            .iter()
            .find(|(key, _)| key == "XDG_CURRENT_DESKTOP")
            .map(|(_, value)| autostart::desktop_name_list(value))
            .unwrap_or_else(|| vec![environment::DESKTOP_NAME.to_string()])
    }

    fn handle_lock_request(&mut self) {
        let mut bus = LogindBus;
        lock::perform(&mut self.executor, &mut bus, &self.timeline);
    }

    fn stop_live_label(&mut self, label: &str) -> bool {
        let pids: Vec<u32> = self
            .processes
            .iter()
            .filter(|record| matches!(&record.role, Role::Autostart(name) if name == label))
            .map(|record| record.pid)
            .collect();
        if pids.is_empty() {
            return false;
        }
        self.stop_processes(&pids);
        true
    }

    fn handle_control(&self, stream: &mut std::os::unix::net::UnixStream) -> ControlAction {
        match control::read_request(stream) {
            Ok(request) if request == control::REQUEST => {
                self.timeline.emit("control", "control-logout", None);
                control::respond(stream, "ok");
                ControlAction::Logout
            }
            Ok(request) if request == control::LOCK_REQUEST => {
                self.timeline.emit("control", "control-lock", None);
                control::respond(stream, "ok");
                ControlAction::Lock
            }
            Ok(_) => {
                self.timeline.emit("control", "control-rejected", None);
                control::respond(stream, "error");
                ControlAction::Ignore
            }
            Err(_) => ControlAction::Ignore,
        }
    }

    fn finish(&mut self, code: i32) -> i32 {
        if let Some(path) = &self.control_path {
            let _ = std::fs::remove_file(path);
        }
        self.timeline.emit(
            "session",
            "session-exit",
            Some(serde_json::json!({ "code": code })),
        );
        code
    }
}

impl SuspendHost for Session {
    fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    fn stop_label(&mut self, label: &str) -> bool {
        self.stop_live_label(label)
    }

    fn relaunch(&mut self, entry: &ResolvedAutostart) {
        self.launch_entry(entry.clone());
    }

    fn lock(&mut self) {
        self.handle_lock_request();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_report_kind_and_label() {
        assert_eq!(Role::Wm.kind(), "wm");
        assert_eq!(Role::Wm.label(), "wm");
        assert_eq!(
            Role::Autostart("app.desktop".to_string()).label(),
            "app.desktop"
        );
    }

    #[test]
    fn own_process_is_not_its_own_child() {
        assert!(!is_direct_child(std::process::id(), std::process::id()));
        assert!(!is_direct_child(1, 1));
    }
}
