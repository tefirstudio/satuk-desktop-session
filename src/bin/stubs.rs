use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::thread;
use std::time::Duration;

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some("wm") => run_wm(arguments.get(1)),
        Some("wm-exit") => {}
        Some("wm-quit") => run_wm_quit(arguments.get(1), arguments.get(2)),
        Some("shell") => run_shell(arguments.get(1), arguments.get(2)),
        Some("shell-ignore-term") => run_shell_ignore_term(arguments.get(1), arguments.get(2)),
        Some("autoshell") => run_shell(arguments.get(1), arguments.get(2)),
        _ => {}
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
