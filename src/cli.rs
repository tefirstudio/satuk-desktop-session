use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use crate::control::{self, Executor, PowerAction, SystemExecutor};
use crate::environment;
use crate::ipc;
use crate::locale::{Catalog, Locale};
use crate::lock::{self, LockOutcome, LogindBus};
use crate::plan::{self, SessionType};
use crate::ready;
use crate::supervision::{self, Flags};
use crate::suspend::{self, PrepareSource};

const PLAN_PING_TIMEOUT: Duration = Duration::from_millis(250);
const PLAN_SUSPEND_TIMEOUT: Duration = Duration::from_secs(3);
const PLAN_PING_ID: u64 = 1;

const PROBE_OUTCOME_PING: &str = "ping";
const PROBE_OUTCOME_SOCKET: &str = "socket";
const PROBE_OUTCOME_UNAVAILABLE: &str = "unavailable";
const SUSPEND_OUTCOME_READY: &str = "ready";
const SUSPEND_OUTCOME_DEGRADED: &str = "degraded";

pub fn run(arguments: &[OsString]) -> i32 {
    let locale = crate::locale::detect_from_environment();
    let catalog = Catalog::global();
    let Some(command) = arguments.get(1) else {
        print_usage(&locale);
        return 0;
    };
    let command_text = command.to_string_lossy().to_string();
    match command_text.as_str() {
        "help" | "-h" | "--help" => {
            print_usage(&locale);
            0
        }
        "wayland" | "x11" => {
            let session_type = if command_text == "wayland" {
                SessionType::Wayland
            } else {
                SessionType::X11
            };
            match parse_flags(&arguments[2..], &locale) {
                Ok(flags) => supervision::run_session(session_type, flags),
                Err(code) => code,
            }
        }
        "plan" => {
            let Some(value) = arguments.get(2) else {
                let message = catalog.message(&locale, "error.missing_session_type", &[]);
                eprintln!("{message}");
                return 1;
            };
            let text = value.to_string_lossy().to_string();
            match SessionType::parse(&text) {
                Some(session_type) => {
                    let plan = plan::build(session_type, supervision::DEFAULT_READY_TIMEOUT_MS);
                    let plan =
                        plan::with_dry_run_outcomes(plan, dry_run_probe(), dry_run_suspend());
                    let json = serde_json::to_string_pretty(&plan).unwrap_or_default();
                    println!("{json}");
                    0
                }
                None => {
                    let message = catalog.message(
                        &locale,
                        "error.invalid_session_type",
                        &[("session", &text)],
                    );
                    eprintln!("{message}");
                    1
                }
            }
        }
        "logout" => command_logout(&locale),
        "lock" => run_lock_command(&locale),
        action if PowerAction::parse(action).is_some() => {
            let action = PowerAction::parse(action).expect("checked above");
            run_power_action(action, &locale)
        }
        _ => {
            let message = catalog.message(
                &locale,
                "error.unknown_command",
                &[("command", &command_text)],
            );
            eprintln!("{message}");
            1
        }
    }
}

fn dry_run_probe() -> &'static str {
    let Some(raw) = std::env::var_os("SATUK_SOCKET").filter(|value| !value.is_empty()) else {
        return PROBE_OUTCOME_UNAVAILABLE;
    };
    let path = PathBuf::from(raw);
    if ipc::ping(&path, PLAN_PING_ID, PLAN_PING_TIMEOUT).is_ok() {
        return PROBE_OUTCOME_PING;
    }
    if ready::try_connect(&path) {
        PROBE_OUTCOME_SOCKET
    } else {
        PROBE_OUTCOME_UNAVAILABLE
    }
}

fn dry_run_suspend() -> &'static str {
    let address = std::env::var("DBUS_SYSTEM_BUS_ADDRESS")
        .ok()
        .filter(|value| !value.is_empty());
    let (sender, receiver) = channel();
    thread::spawn(move || {
        let mut source = suspend::LogindSignals::default();
        let outcome = if source.subscribe(address.as_deref()).is_ok() {
            SUSPEND_OUTCOME_READY
        } else {
            SUSPEND_OUTCOME_DEGRADED
        };
        let _ = sender.send(outcome);
    });
    match receiver.recv_timeout(PLAN_SUSPEND_TIMEOUT) {
        Ok(outcome) => outcome,
        Err(RecvTimeoutError::Timeout) => SUSPEND_OUTCOME_DEGRADED,
        Err(RecvTimeoutError::Disconnected) => SUSPEND_OUTCOME_DEGRADED,
    }
}

fn parse_flags(arguments: &[OsString], locale: &Locale) -> Result<Flags, i32> {
    let catalog = Catalog::global();
    let mut flags = Flags::default();
    let mut index = 0;
    while index < arguments.len() {
        let raw = arguments[index].to_string_lossy().to_string();
        let (name, inline) = match raw.split_once('=') {
            Some((left, right)) => (left.to_string(), Some(right.to_string())),
            None => (raw.clone(), None),
        };
        let option = name.as_str();
        let known = matches!(
            option,
            "--ready-timeout-ms"
                | "--stop-timeout-ms"
                | "--shell-restarts"
                | "--shell-restart-window-ms"
        );
        if !known {
            let message = catalog.message(locale, "error.unknown_option", &[("option", option)]);
            eprintln!("{message}");
            return Err(1);
        }
        let (value, used) = match inline {
            Some(value) => (value, 1usize),
            None => match arguments.get(index + 1) {
                Some(value) => (value.to_string_lossy().to_string(), 2usize),
                None => {
                    let message =
                        catalog.message(locale, "error.missing_argument", &[("option", option)]);
                    eprintln!("{message}");
                    return Err(1);
                }
            },
        };
        let parsed = match value.parse::<u64>() {
            Ok(number) => number,
            Err(_) => {
                let message = catalog.message(
                    locale,
                    "error.invalid_number",
                    &[("option", option), ("value", &value)],
                );
                eprintln!("{message}");
                return Err(1);
            }
        };
        match option {
            "--ready-timeout-ms" => flags.ready_timeout_ms = parsed,
            "--stop-timeout-ms" => flags.stop_timeout_ms = parsed,
            "--shell-restarts" => flags.shell_restarts = parsed,
            "--shell-restart-window-ms" => flags.shell_restart_window_ms = parsed,
            _ => {}
        }
        index += used;
    }
    Ok(flags)
}

fn command_logout(locale: &Locale) -> i32 {
    let catalog = Catalog::global();
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
    else {
        let message = catalog.message(locale, "error.missing_runtime_directory", &[]);
        eprintln!("{message}");
        return 1;
    };
    let Some(namespace) = std::env::var_os("SATUK_NAMESPACE")
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string_lossy().to_string())
    else {
        let message = catalog.message(locale, "error.not_in_session", &[]);
        eprintln!("{message}");
        return 1;
    };
    let path = environment::control_path(&runtime, &namespace);
    match control::send_request(&path, control::REQUEST) {
        Ok(response) if response == "ok" => 0,
        _ => {
            let message = catalog.message(
                locale,
                "error.logout_failed",
                &[("path", &path.to_string_lossy())],
            );
            eprintln!("{message}");
            1
        }
    }
}

fn run_lock_command(locale: &Locale) -> i32 {
    let catalog = Catalog::global();
    let timeline = crate::timeline::Timeline::from_environment(std::process::id());
    let mut executor = SystemExecutor;
    let mut bus = LogindBus;
    match lock::perform(&mut executor, &mut bus, &timeline) {
        LockOutcome::Bus | LockOutcome::Loginctl(0) => 0,
        LockOutcome::Loginctl(code) => {
            let code_text = code.to_string();
            let message = catalog.message(
                locale,
                "error.action_failed",
                &[("program", "loginctl"), ("code", &code_text)],
            );
            eprintln!("{message}");
            code
        }
        LockOutcome::Unavailable => {
            let message = catalog.message(locale, "error.lock_unavailable", &[]);
            eprintln!("{message}");
            1
        }
    }
}

fn run_power_action(action: PowerAction, locale: &Locale) -> i32 {
    let catalog = Catalog::global();
    let (program, arguments) = action.command();
    let mut executor = SystemExecutor;
    match executor.execute(program, arguments) {
        Ok(0) => 0,
        Ok(code) => {
            let code_text = code.to_string();
            let message = catalog.message(
                locale,
                "error.action_failed",
                &[("program", program), ("code", &code_text)],
            );
            eprintln!("{message}");
            code.clamp(1, 255)
        }
        Err(error) => {
            let text = error.to_string();
            let message = catalog.message(
                locale,
                "error.action_unavailable",
                &[("program", program), ("error", &text)],
            );
            eprintln!("{message}");
            1
        }
    }
}

fn print_usage(locale: &Locale) {
    let catalog = Catalog::global();
    println!("{}", catalog.message(locale, "help.usage", &[]));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch;

    #[test]
    fn flags_have_safe_defaults() {
        let flags = Flags::default();
        assert_eq!(
            flags.ready_timeout_ms,
            supervision::DEFAULT_READY_TIMEOUT_MS
        );
        assert_eq!(flags.stop_timeout_ms, supervision::DEFAULT_STOP_TIMEOUT_MS);
        assert_eq!(flags.shell_restarts, supervision::DEFAULT_SHELL_RESTARTS);
        assert_eq!(
            flags.shell_restart_window_ms,
            supervision::DEFAULT_SHELL_RESTART_WINDOW_MS
        );
    }

    #[test]
    fn launch_and_environment_modules_stay_reachable_from_cli() {
        assert!(launch::tokenize("single").is_ok());
        assert!(!environment::namespace(1).is_empty());
    }
}
