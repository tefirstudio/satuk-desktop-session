use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::thread;
use std::time::Duration;

fn main() {
    let invoked: Vec<String> = std::env::args().collect();
    let program = invoked
        .first()
        .map(|path| {
            Path::new(path)
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let arguments: Vec<String> = invoked.into_iter().skip(1).collect();
    if program == "loginctl" {
        run_loginctl(&arguments);
        return;
    }
    match arguments.first().map(String::as_str) {
        Some("wm") => run_wm(arguments.get(1)),
        Some("wm-exit") => {}
        Some("wm-quit") => run_wm_quit(arguments.get(1), arguments.get(2)),
        Some("wm-silent") => run_wm_silent(arguments.get(1), false),
        Some("wm-garbage") => run_wm_silent(arguments.get(1), true),
        Some("shell") => run_shell(arguments.get(1), arguments.get(2)),
        Some("shell-ignore-term") => run_shell_ignore_term(arguments.get(1), arguments.get(2)),
        Some("autoshell") => run_shell(arguments.get(1), arguments.get(2)),
        _ => {}
    }
}

fn run_loginctl(arguments: &[String]) {
    if let Some(record) = std::env::var_os("SATUK_LOGINCTL_RECORD") {
        let line = arguments.join(" ");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(record)
            .expect("open loginctl record file");
        let _ = writeln!(file, "{line}");
    }
    match arguments.first().map(String::as_str) {
        Some("lock-session") => {
            if std::env::var_os("SATUK_LOGINCTL_LOCK_FAIL").is_some() {
                std::process::exit(1);
            }
            std::process::exit(0);
        }
        Some("show-session") => match std::env::var_os("SATUK_LOGINCTL_SESSION_ID") {
            Some(id) if !id.is_empty() => {
                println!("Id={}", id.to_string_lossy());
                std::process::exit(0);
            }
            _ => std::process::exit(1),
        },
        _ => std::process::exit(1),
    }
}

fn write_pid(path: Option<&String>) {
    if let Some(path) = path {
        let _ = fs::write(path, std::process::id().to_string());
    }
}

fn bind_wm_socket() -> UnixListener {
    let Some(socket_path) = std::env::var_os("SATUK_SOCKET") else {
        eprintln!("stub wm requires SATUK_SOCKET");
        std::process::exit(1);
    };
    match UnixListener::bind(&socket_path) {
        Ok(listener) => {
            let _ = fs::set_permissions(Path::new(&socket_path), fs::Permissions::from_mode(0o600));
            listener
        }
        Err(err) => {
            eprintln!("stub wm bind failed: {err}");
            std::process::exit(1);
        }
    }
}

fn run_wm(pid_file: Option<&String>) {
    write_pid(pid_file);
    let listener = bind_wm_socket();
    for stream in listener.incoming() {
        drop(stream);
    }
}

fn run_wm_quit(pid_file: Option<&String>, delay_ms: Option<&String>) {
    write_pid(pid_file);
    let listener = bind_wm_socket();
    let delay: u64 = delay_ms.and_then(|value| value.parse().ok()).unwrap_or(300);
    thread::sleep(Duration::from_millis(delay));
    drop(listener);
}

fn run_wm_silent(pid_file: Option<&String>, garbage: bool) {
    write_pid(pid_file);
    let listener = bind_wm_socket();
    let mut held: Vec<UnixStream> = Vec::new();
    for stream in listener.incoming().flatten() {
        let mut stream = stream;
        if garbage {
            let _ = stream.write_all(b"definitely not a frame\n");
            let _ = stream.flush();
        }
        held.push(stream);
    }
}

fn run_shell(pid_file: Option<&String>, marker: Option<&String>) {
    write_pid(pid_file);
    if let Some(marker) = marker {
        let _ = fs::write(marker, "started");
    }
    thread::sleep(Duration::from_secs(300));
}

fn run_shell_ignore_term(pid_file: Option<&String>, marker: Option<&String>) {
    write_pid(pid_file);
    if let Some(marker) = marker {
        let _ = fs::write(marker, "started");
    }
    let signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGTERM])
        .expect("register SIGTERM");
    thread::spawn(move || {
        let mut signals = signals;
        for _ in &mut signals {}
    });
    thread::sleep(Duration::from_secs(300));
}
