use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const REQUEST: &str = "logout";
pub const LOCK_REQUEST: &str = "lock";
const REQUEST_BUFFER: usize = 128;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

pub fn prepare_runtime_directory(runtime_dir: &Path) -> io::Result<PathBuf> {
    let directory = runtime_dir.join(crate::environment::RUNTIME_SUBDIRECTORY);
    if !directory.exists() {
        std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
    }
    let _ = fs::set_permissions(&directory, Permissions::from_mode(0o700));
    Ok(directory)
}

pub struct ControlSocket {
    pub listener: UnixListener,
    pub path: PathBuf,
}

pub fn bind(path: &Path) -> io::Result<ControlSocket> {
    remove_stale_socket(path);
    let listener = UnixListener::bind(path)?;
    let _ = fs::set_permissions(path, Permissions::from_mode(0o600));
    Ok(ControlSocket {
        listener,
        path: path.to_path_buf(),
    })
}

fn remove_stale_socket(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_socket()
    {
        let _ = fs::remove_file(path);
    }
}

pub fn read_request(stream: &mut UnixStream) -> io::Result<String> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    let mut buffer = [0u8; REQUEST_BUFFER];
    let mut text = String::new();
    loop {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        text.push_str(&String::from_utf8_lossy(&buffer[..read]));
        if text.contains('\n') || text.len() >= REQUEST_BUFFER {
            break;
        }
    }
    Ok(text.trim().to_string())
}

pub fn respond(stream: &mut UnixStream, response: &str) {
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut payload = response.to_string();
    payload.push('\n');
    let _ = stream.write_all(payload.as_bytes());
    let _ = stream.flush();
}

pub fn send_request(path: &Path, request: &str) -> io::Result<String> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    let mut payload = request.to_string();
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    let mut buffer = [0u8; 64];
    let read = stream.read(&mut buffer)?;
    let response = String::from_utf8_lossy(&buffer[..read]).trim().to_string();
    Ok(response)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Lock,
    Suspend,
    Reboot,
    Poweroff,
}

impl PowerAction {
    pub fn parse(value: &str) -> Option<PowerAction> {
        match value {
            "lock" => Some(PowerAction::Lock),
            "suspend" => Some(PowerAction::Suspend),
            "reboot" => Some(PowerAction::Reboot),
            "poweroff" => Some(PowerAction::Poweroff),
            _ => None,
        }
    }

    pub fn command(&self) -> (&'static str, &'static [&'static str]) {
        match self {
            PowerAction::Lock => ("loginctl", &["lock-session"]),
            PowerAction::Suspend => ("systemctl", &["suspend"]),
            PowerAction::Reboot => ("systemctl", &["reboot"]),
            PowerAction::Poweroff => ("systemctl", &["poweroff"]),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAction {
    Logout,
    Lock,
    Ignore,
}

pub trait Executor {
    fn execute(&mut self, program: &str, arguments: &[&str]) -> io::Result<i32>;
    fn capture(&mut self, program: &str, arguments: &[&str]) -> io::Result<std::process::Output>;
}

pub struct SystemExecutor;

impl Executor for SystemExecutor {
    fn execute(&mut self, program: &str, arguments: &[&str]) -> io::Result<i32> {
        let status = Command::new(program).args(arguments).status()?;
        Ok(status.code().unwrap_or(1))
    }

    fn capture(&mut self, program: &str, arguments: &[&str]) -> io::Result<std::process::Output> {
        Command::new(program).args(arguments).output()
    }
}

use std::io::{Read, Write};

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn temp_dir(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "satuk-control-{label}-{}-{unique}",
            std::process::id()
        ))
    }

    #[test]
    fn power_actions_build_fixed_argument_lists() {
        assert_eq!(
            PowerAction::Lock.command(),
            ("loginctl", ["lock-session"].as_slice())
        );
        assert_eq!(
            PowerAction::Suspend.command(),
            ("systemctl", ["suspend"].as_slice())
        );
        assert_eq!(
            PowerAction::Reboot.command(),
            ("systemctl", ["reboot"].as_slice())
        );
        assert_eq!(
            PowerAction::Poweroff.command(),
            ("systemctl", ["poweroff"].as_slice())
        );
        assert_eq!(PowerAction::parse("logout"), None);
        assert_eq!(PowerAction::parse("poweroff"), Some(PowerAction::Poweroff));
    }

    struct RecordingExecutor {
        calls: Vec<(String, Vec<String>)>,
        outcome: Result<i32, String>,
        stdout: Option<String>,
    }

    impl RecordingExecutor {
        fn ok() -> RecordingExecutor {
            RecordingExecutor {
                calls: Vec::new(),
                outcome: Ok(0),
                stdout: None,
            }
        }

        fn with_stdout(stdout: &str) -> RecordingExecutor {
            RecordingExecutor {
                calls: Vec::new(),
                outcome: Ok(0),
                stdout: Some(stdout.to_string()),
            }
        }
    }

    impl Executor for RecordingExecutor {
        fn execute(&mut self, program: &str, arguments: &[&str]) -> io::Result<i32> {
            self.calls.push((
                program.to_string(),
                arguments.iter().map(|value| value.to_string()).collect(),
            ));
            self.outcome.clone().map_err(std::io::Error::other)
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
            let status =
                std::os::unix::process::ExitStatusExt::from_raw(self.outcome.clone().unwrap_or(1));
            Ok(std::process::Output {
                status,
                stdout: self.stdout.clone().unwrap_or_default().into_bytes(),
                stderr: Vec::new(),
            })
        }
    }

    #[test]
    fn executor_trait_runs_without_touching_the_system_in_tests() {
        let mut executor = RecordingExecutor::ok();
        let (program, arguments) = PowerAction::Lock.command();
        let code = executor.execute(program, arguments).expect("recorded");
        assert_eq!(code, 0);
        assert_eq!(executor.calls.len(), 1);
        assert_eq!(executor.calls[0].0, "loginctl");
        assert_eq!(executor.calls[0].1, ["lock-session"]);
    }

    #[test]
    fn capture_returns_recorded_stdout_without_execution() {
        let mut executor = RecordingExecutor::with_stdout("Id=42\n");
        let output = executor
            .capture("loginctl", &["show-session", "self"])
            .expect("recorded output");
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "Id=42\n");
        assert_eq!(executor.calls.len(), 1);
        assert_eq!(executor.calls[0].1, ["show-session", "self"]);
    }

    #[test]
    fn control_requests_cover_logout_and_lock() {
        assert_eq!(REQUEST, "logout");
        assert_eq!(LOCK_REQUEST, "lock");
        assert_ne!(REQUEST, LOCK_REQUEST);
    }

    #[test]
    fn runtime_directory_gets_mode_0700() {
        let base = temp_dir("runtimedir");
        let runtime = base.join("runtime");
        std::fs::create_dir_all(&runtime).expect("runtime");
        let prepared = prepare_runtime_directory(&runtime).expect("prepare");
        let mode = std::fs::metadata(&prepared)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn control_socket_roundtrip_and_modes() {
        let base = temp_dir("roundtrip");
        std::fs::create_dir_all(&base).expect("base");
        let path = base.join("session-1.control");
        let socket = bind(&path).expect("bind");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let listener = socket.listener;
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept()
                && let Ok(request) = read_request(&mut stream)
            {
                if request == REQUEST {
                    respond(&mut stream, "ok");
                } else {
                    respond(&mut stream, "error");
                }
            }
        });
        let response = send_request(&path, REQUEST).expect("send");
        assert_eq!(response, "ok");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bind_replaces_a_stale_socket_file() {
        let base = temp_dir("stale");
        std::fs::create_dir_all(&base).expect("base");
        let path = base.join("stale.control");
        let first = bind(&path).expect("first bind");
        drop(first);
        let second = bind(&path).expect("second bind");
        assert!(path.exists());
        drop(second);
        let _ = std::fs::remove_dir_all(&base);
    }
}
