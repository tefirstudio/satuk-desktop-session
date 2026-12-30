use zbus::blocking::{Connection, Proxy};

use crate::control::{Executor, PowerAction};
use crate::timeline::Timeline;

pub const BUS_METHOD: &str = "bus";
pub const LOGINCTL_METHOD: &str = "loginctl";

const SESSION_DESTINATION: &str = "org.freedesktop.login1";
const SESSION_INTERFACE: &str = "org.freedesktop.login1.Session";
const SESSION_LOCK_METHOD: &str = "Lock";
const MAX_SESSION_ID_LENGTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockBusError {
    Connect,
    Call,
}

pub trait SessionBus {
    fn lock_session(&mut self, session_id: &str) -> Result<(), LockBusError>;
}

pub struct LogindBus;

impl SessionBus for LogindBus {
    fn lock_session(&mut self, session_id: &str) -> Result<(), LockBusError> {
        let connection = Connection::system().map_err(|_| LockBusError::Connect)?;
        let path = format!("/org/freedesktop/login1/session/_{session_id}");
        let proxy = Proxy::new(&connection, SESSION_DESTINATION, path, SESSION_INTERFACE)
            .map_err(|_| LockBusError::Call)?;
        proxy
            .call::<_, _, ()>(SESSION_LOCK_METHOD, &())
            .map_err(|_| LockBusError::Call)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockOutcome {
    Bus,
    Loginctl(i32),
    Unavailable,
}

impl LockOutcome {
    pub fn exit_code(self) -> i32 {
        match self {
            LockOutcome::Bus => 0,
            LockOutcome::Loginctl(0) => 0,
            LockOutcome::Loginctl(code) => code.clamp(1, 255),
            LockOutcome::Unavailable => 1,
        }
    }
}

pub fn lookup_session_id<F>(executor: &mut dyn Executor, lookup: F) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(id) = lookup("XDG_SESSION_ID").filter(|id| valid_session_id(id)) {
        return Some(id);
    }
    let output = executor
        .capture("loginctl", &["show-session", "self", "--property=Id"])
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_session_id(&String::from_utf8_lossy(&output.stdout))
}

pub fn current_session_id(executor: &mut dyn Executor) -> Option<String> {
    lookup_session_id(executor, |name| {
        std::env::var_os(name).map(|value| value.to_string_lossy().to_string())
    })
}

pub fn parse_session_id(text: &str) -> Option<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("Id="))
        .map(|value| value.trim().to_string())
        .find(|value| valid_session_id(value))
}

pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_SESSION_ID_LENGTH
        && id.chars().all(|character| character.is_ascii_digit())
}

pub fn perform(
    executor: &mut dyn Executor,
    bus: &mut dyn SessionBus,
    timeline: &Timeline,
) -> LockOutcome {
    perform_with(executor, bus, timeline, |name| {
        std::env::var_os(name).map(|value| value.to_string_lossy().to_string())
    })
}

pub fn perform_with<F>(
    executor: &mut dyn Executor,
    bus: &mut dyn SessionBus,
    timeline: &Timeline,
    lookup: F,
) -> LockOutcome
where
    F: Fn(&str) -> Option<String>,
{
    let Some(session_id) = lookup_session_id(executor, lookup) else {
        return fallback(executor, timeline);
    };
    match bus.lock_session(&session_id) {
        Ok(()) => {
            timeline.emit(
                "lock",
                "lock-requested",
                Some(serde_json::json!({
                    "method": BUS_METHOD,
                    "outcome": "ok",
                })),
            );
            LockOutcome::Bus
        }
        Err(_) => {
            timeline.emit("lock", "lock-bus-unavailable", None);
            fallback(executor, timeline)
        }
    }
}

fn fallback(executor: &mut dyn Executor, timeline: &Timeline) -> LockOutcome {
    let (program, arguments) = PowerAction::Lock.command();
    match executor.execute(program, arguments) {
        Ok(0) => {
            timeline.emit(
                "lock",
                "lock-requested",
                Some(serde_json::json!({
                    "method": LOGINCTL_METHOD,
                    "outcome": "ok",
                })),
            );
            LockOutcome::Loginctl(0)
        }
        Ok(code) => {
            let code = code.clamp(1, 255);
            timeline.emit(
                "lock",
                "lock-requested",
                Some(serde_json::json!({
                    "method": LOGINCTL_METHOD,
                    "outcome": "failed",
                    "code": code,
                })),
            );
            LockOutcome::Loginctl(code)
        }
        Err(_) => {
            timeline.emit(
                "lock",
                "lock-requested",
                Some(serde_json::json!({
                    "method": LOGINCTL_METHOD,
                    "outcome": "unavailable",
                })),
            );
            LockOutcome::Unavailable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::path::PathBuf;

    struct StubExecutor {
        calls: Vec<(String, Vec<String>)>,
        stdout: Option<String>,
        fails: bool,
    }

    impl StubExecutor {
        fn capture_ok(stdout: &str) -> StubExecutor {
            StubExecutor {
                calls: Vec::new(),
                stdout: Some(stdout.to_string()),
                fails: false,
            }
        }

        fn failing() -> StubExecutor {
            StubExecutor {
                calls: Vec::new(),
                stdout: None,
                fails: true,
            }
        }
    }

    impl Executor for StubExecutor {
        fn execute(&mut self, program: &str, arguments: &[&str]) -> io::Result<i32> {
            self.calls.push((
                program.to_string(),
                arguments.iter().map(|value| value.to_string()).collect(),
            ));
            Ok(0)
        }

        fn capture(
            &mut self,
            program: &str,
            arguments: &[&str],
        ) -> io::Result<std::process::Output> {
            self.calls.push((
                program.to_string(),
                arguments.iter().map(|value| value.to_string()).collect(),
            ));
            if self.fails {
                return Err(std::io::Error::other("stubbed capture failure"));
            }
            let status = std::os::unix::process::ExitStatusExt::from_raw(0);
            Ok(std::process::Output {
                status,
                stdout: self.stdout.clone().unwrap_or_default().into_bytes(),
                stderr: Vec::new(),
            })
        }
    }

    struct StubBus {
        result: Result<(), LockBusError>,
        calls: Vec<String>,
    }

    impl StubBus {
        fn ok() -> StubBus {
            StubBus {
                result: Ok(()),
                calls: Vec::new(),
            }
        }

        fn failing() -> StubBus {
            StubBus {
                result: Err(LockBusError::Connect),
                calls: Vec::new(),
            }
        }
    }

    impl SessionBus for StubBus {
        fn lock_session(&mut self, session_id: &str) -> Result<(), LockBusError> {
            self.calls.push(session_id.to_string());
            self.result
        }
    }

    fn temp_path(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "satuk-lock-{label}-{}-{unique}",
            std::process::id()
        ))
    }

    fn read_timeline(path: &PathBuf) -> String {
        std::fs::read_to_string(path).expect("read timeline")
    }

    #[test]
    fn valid_session_ids_are_short_digits_only() {
        assert!(valid_session_id("42"));
        assert!(!valid_session_id(""));
        assert!(!valid_session_id("7/../../bin"));
        assert!(!valid_session_id("42abc"));
        assert!(!valid_session_id("12345678901234567"));
    }

    #[test]
    fn parse_session_id_reads_the_property_line() {
        assert_eq!(parse_session_id("Id=84509\n"), Some("84509".to_string()));
        assert_eq!(
            parse_session_id("Id=7\nActive=yes\n"),
            Some("7".to_string())
        );
        assert_eq!(parse_session_id("Active=yes\n"), None);
        assert_eq!(parse_session_id("Id=\n"), None);
    }

    #[test]
    fn lookup_prefers_the_session_variable_without_executing() {
        let mut executor = StubExecutor::capture_ok("Id=99\n");
        let id = lookup_session_id(&mut executor, |name| {
            (name == "XDG_SESSION_ID").then(|| "42".to_string())
        });
        assert_eq!(id, Some("42".to_string()));
        assert!(executor.calls.is_empty());
    }

    #[test]
    fn lookup_rejects_an_invalid_session_variable_and_queries_logind() {
        let mut executor = StubExecutor::capture_ok("Id=57\n");
        let id = lookup_session_id(&mut executor, |name| {
            (name == "XDG_SESSION_ID").then(|| "../bin".to_string())
        });
        assert_eq!(id, Some("57".to_string()));
        assert_eq!(
            executor.calls[0].1,
            ["show-session", "self", "--property=Id"]
        );
    }

    #[test]
    fn lookup_falls_back_to_the_executor_capture() {
        let mut executor = StubExecutor::capture_ok("Id=57\n");
        let id = lookup_session_id(&mut executor, |_| None);
        assert_eq!(id, Some("57".to_string()));
        assert_eq!(executor.calls.len(), 1);
        assert_eq!(executor.calls[0].0, "loginctl");
        assert_eq!(
            executor.calls[0].1,
            ["show-session", "self", "--property=Id"]
        );
    }

    #[test]
    fn lookup_reports_none_when_the_capture_fails() {
        let mut executor = StubExecutor::failing();
        assert_eq!(lookup_session_id(&mut executor, |_| None), None);
    }

    #[test]
    fn bus_success_locks_through_the_bus_and_records_the_method() {
        let path = temp_path("bus-ok");
        let timeline = Timeline::at_path(&path, 5).expect("timeline");
        let mut executor = StubExecutor::capture_ok("Id=57\n");
        let mut bus = StubBus::ok();
        let outcome = perform_with(&mut executor, &mut bus, &timeline, |name| {
            (name == "XDG_SESSION_ID").then(|| "57".to_string())
        });
        assert_eq!(outcome, LockOutcome::Bus);
        assert_eq!(outcome.exit_code(), 0);
        assert_eq!(bus.calls, ["57"]);
        assert!(executor.calls.is_empty());
        let text = read_timeline(&path);
        assert!(text.contains("\"event\":\"lock-requested\""));
        assert!(text.contains("\"method\":\"bus\""));
        assert!(text.contains("\"outcome\":\"ok\""));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn bus_failure_falls_back_to_the_fixed_loginctl_arguments() {
        let path = temp_path("bus-fallback");
        let timeline = Timeline::at_path(&path, 5).expect("timeline");
        let mut executor = StubExecutor::capture_ok("Id=57\n");
        let mut bus = StubBus::failing();
        let outcome = perform_with(&mut executor, &mut bus, &timeline, |_| {
            Some("57".to_string())
        });
        assert_eq!(outcome, LockOutcome::Loginctl(0));
        assert_eq!(bus.calls, ["57"]);
        assert_eq!(
            executor.calls,
            [("loginctl".to_string(), vec!["lock-session".to_string()])]
        );
        let text = read_timeline(&path);
        assert!(text.contains("\"event\":\"lock-bus-unavailable\""));
        assert!(text.contains("\"method\":\"loginctl\""));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn without_a_session_id_the_fallback_runs_without_a_bus_attempt() {
        let path = temp_path("no-session");
        let timeline = Timeline::at_path(&path, 5).expect("timeline");
        let mut executor = StubExecutor::failing();
        let mut bus = StubBus::ok();
        let outcome = perform_with(&mut executor, &mut bus, &timeline, |_| None);
        assert_eq!(outcome, LockOutcome::Loginctl(0));
        assert!(bus.calls.is_empty());
        assert_eq!(
            executor.calls,
            [
                (
                    "loginctl".to_string(),
                    vec![
                        "show-session".to_string(),
                        "self".to_string(),
                        "--property=Id".to_string()
                    ]
                ),
                ("loginctl".to_string(), vec!["lock-session".to_string()]),
            ]
        );
        let text = read_timeline(&path);
        assert!(!text.contains("lock-bus-unavailable"));
        assert!(text.contains("\"method\":\"loginctl\""));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_failing_loginctl_run_is_reported_with_its_code() {
        let path = temp_path("loginctl-fail");
        let timeline = Timeline::at_path(&path, 5).expect("timeline");
        struct FailingRun;
        impl Executor for FailingRun {
            fn execute(&mut self, _program: &str, _arguments: &[&str]) -> io::Result<i32> {
                Ok(7)
            }
            fn capture(
                &mut self,
                _program: &str,
                _arguments: &[&str],
            ) -> io::Result<std::process::Output> {
                Err(std::io::Error::other("no session"))
            }
        }
        let mut failing = FailingRun;
        let outcome = perform_with(&mut failing, &mut StubBus::ok(), &timeline, |_| None);
        assert_eq!(outcome, LockOutcome::Loginctl(7));
        assert_eq!(outcome.exit_code(), 7);
        let text = read_timeline(&path);
        assert!(text.contains("\"outcome\":\"failed\""));
        assert!(text.contains("\"code\":7"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn outcome_exit_codes_map_to_process_codes() {
        assert_eq!(LockOutcome::Bus.exit_code(), 0);
        assert_eq!(LockOutcome::Loginctl(0).exit_code(), 0);
        assert_eq!(LockOutcome::Loginctl(7).exit_code(), 7);
        assert_eq!(LockOutcome::Loginctl(-3).exit_code(), 1);
        assert_eq!(LockOutcome::Unavailable.exit_code(), 1);
    }
}
