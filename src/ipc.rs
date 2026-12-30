use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

pub const MAX_MESSAGE: usize = 64 * 1024;
pub const PING_COMMAND: &str = "Ping";
pub const PONG_BODY: &str = "Pong";

pub fn ping_request_line(id: u64) -> String {
    format!("{{\"Request\":{{\"id\":{id},\"command\":\"{PING_COMMAND}\"}}}}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Pong { id: u64 },
    Unexpected { id: u64 },
    Error { id: u64, code: String },
    Malformed,
}

pub fn parse_reply(line: &str) -> Reply {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return Reply::Malformed;
    };
    let Some(reply) = value.get("Reply") else {
        return Reply::Malformed;
    };
    if let Some(ok) = reply.get("Ok") {
        let Some(id) = ok.get("id").and_then(|id| id.as_u64()) else {
            return Reply::Malformed;
        };
        if ok.get("body").and_then(|body| body.as_str()) == Some(PONG_BODY) {
            Reply::Pong { id }
        } else {
            Reply::Unexpected { id }
        }
    } else if let Some(error) = reply.get("Error") {
        let Some(id) = error.get("id").and_then(|id| id.as_u64()) else {
            return Reply::Malformed;
        };
        let Some(code) = error.get("code").and_then(|code| code.as_str()) else {
            return Reply::Malformed;
        };
        Reply::Error {
            id,
            code: code.to_string(),
        }
    } else {
        Reply::Malformed
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PingFailure {
    Connect,
    Io,
    Timeout,
    Closed,
    Malformed,
    Rejected(String),
    Unexpected,
}

impl PingFailure {
    pub fn reason(&self) -> &str {
        match self {
            PingFailure::Connect => "connect",
            PingFailure::Io => "io",
            PingFailure::Timeout => "timeout",
            PingFailure::Closed => "closed",
            PingFailure::Malformed => "malformed",
            PingFailure::Rejected(_) => "rejected",
            PingFailure::Unexpected => "unexpected",
        }
    }

    pub fn code(&self) -> Option<&str> {
        match self {
            PingFailure::Rejected(code) => Some(code),
            _ => None,
        }
    }
}

pub fn ping(path: &Path, id: u64, timeout: Duration) -> Result<(), PingFailure> {
    let mut stream = UnixStream::connect(path).map_err(|_| PingFailure::Connect)?;
    let deadline = Instant::now() + timeout;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|_| PingFailure::Io)?;
    let mut request = ping_request_line(id);
    request.push('\n');
    stream
        .write_all(request.as_bytes())
        .map_err(|_| PingFailure::Io)?;
    stream.flush().map_err(|_| PingFailure::Io)?;
    let mut incoming: Vec<u8> = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(PingFailure::Timeout);
        }
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|_| PingFailure::Io)?;
        let mut buffer = [0u8; 4096];
        let read = match stream.read(&mut buffer) {
            Ok(0) => return Err(PingFailure::Closed),
            Ok(count) => count,
            Err(ref error)
                if error.kind() == ErrorKind::WouldBlock || error.kind() == ErrorKind::TimedOut =>
            {
                return Err(PingFailure::Timeout);
            }
            Err(ref error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(PingFailure::Io),
        };
        incoming.extend_from_slice(&buffer[..read]);
        if let Some(position) = incoming.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = incoming.drain(..=position).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > MAX_MESSAGE {
                return Err(PingFailure::Malformed);
            }
            let reply = parse_reply(&String::from_utf8_lossy(&line));
            return classify(reply, id);
        }
        if incoming.len() > MAX_MESSAGE {
            return Err(PingFailure::Malformed);
        }
    }
}

fn classify(reply: Reply, id: u64) -> Result<(), PingFailure> {
    match reply {
        Reply::Pong { id: found } if found == id => Ok(()),
        Reply::Pong { .. } | Reply::Unexpected { .. } => Err(PingFailure::Unexpected),
        Reply::Error { code, .. } => Err(PingFailure::Rejected(code)),
        Reply::Malformed => Err(PingFailure::Malformed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn serve_once(listener: UnixListener, answer: Option<String>, hold: Duration) {
        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buffer = [0u8; 256];
            let _ = std::io::Read::read(&mut stream, &mut buffer);
            if let Some(answer) = answer {
                use std::io::Write;
                let _ = stream.write_all(answer.as_bytes());
                let _ = stream.flush();
            }
            thread::sleep(hold);
        });
    }

    fn socket_path(label: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("satuk-ipc-{label}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&directory).expect("temp directory");
        let mode = fs::Permissions::from_mode(0o700);
        let _ = fs::set_permissions(&directory, mode);
        directory.join("probe.sock")
    }

    #[test]
    fn ping_request_matches_the_core_protocol_golden() {
        assert_eq!(
            ping_request_line(9),
            "{\"Request\":{\"id\":9,\"command\":\"Ping\"}}"
        );
        #[derive(serde::Serialize)]
        struct MirrorRequest {
            id: u64,
            command: &'static str,
        }
        #[derive(serde::Serialize)]
        struct MirrorFrame {
            #[serde(rename = "Request")]
            request: MirrorRequest,
        }
        let mirrored = serde_json::to_string(&MirrorFrame {
            request: MirrorRequest {
                id: 7,
                command: PING_COMMAND,
            },
        })
        .expect("mirror serialization");
        assert_eq!(ping_request_line(7), mirrored);
    }

    #[test]
    fn pong_reply_matches_the_core_protocol_golden() {
        let golden = "{\"Reply\":{\"Ok\":{\"id\":1,\"body\":\"Pong\"}}}";
        assert_eq!(parse_reply(golden), Reply::Pong { id: 1 });
    }

    #[test]
    fn error_reply_golden_keeps_the_code() {
        let golden =
            "{\"Reply\":{\"Error\":{\"id\":0,\"code\":\"protocol.malformed\",\"message\":\"no\"}}}";
        assert_eq!(
            parse_reply(golden),
            Reply::Error {
                id: 0,
                code: "protocol.malformed".to_string(),
            }
        );
    }

    #[test]
    fn non_pong_and_broken_lines_are_classified() {
        assert_eq!(
            parse_reply("{\"Reply\":{\"Ok\":{\"id\":3,\"body\":\"Accepted\"}}}"),
            Reply::Unexpected { id: 3 }
        );
        assert_eq!(parse_reply("definitely not json"), Reply::Malformed);
        assert_eq!(parse_reply("{}"), Reply::Malformed);
        assert_eq!(
            parse_reply("{\"Request\":{\"id\":9,\"command\":\"Ping\"}}"),
            Reply::Malformed
        );
        assert_eq!(
            parse_reply("{\"Notice\":{\"Closed\":null}}"),
            Reply::Malformed
        );
        assert_eq!(
            parse_reply("{\"Reply\":{\"Ok\":{\"id\":\"late\",\"body\":\"Pong\"}}}"),
            Reply::Malformed
        );
        assert_eq!(parse_reply(""), Reply::Malformed);
    }

    #[test]
    fn ping_succeeds_against_a_real_ponging_socket() {
        let path = socket_path("pong");
        let listener = UnixListener::bind(&path).expect("bind");
        serve_once(
            listener,
            Some("{\"Reply\":{\"Ok\":{\"id\":4,\"body\":\"Pong\"}}}\n".to_string()),
            Duration::from_millis(200),
        );
        ping(&path, 4, Duration::from_secs(2)).expect("pong");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn ping_accepts_crlf_framing() {
        let path = socket_path("crlf");
        let listener = UnixListener::bind(&path).expect("bind");
        serve_once(
            listener,
            Some("{\"Reply\":{\"Ok\":{\"id\":2,\"body\":\"Pong\"}}}\r\n".to_string()),
            Duration::from_millis(200),
        );
        ping(&path, 2, Duration::from_secs(2)).expect("pong");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn ping_times_out_when_nobody_answers() {
        let path = socket_path("silent");
        let listener = UnixListener::bind(&path).expect("bind");
        serve_once(listener, None, Duration::from_secs(2));
        let failure = ping(&path, 1, Duration::from_millis(150)).expect_err("timeout");
        assert_eq!(failure, PingFailure::Timeout);
        assert_eq!(failure.reason(), "timeout");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn ping_reports_a_rejected_request_with_its_code() {
        let path = socket_path("error");
        let listener = UnixListener::bind(&path).expect("bind");
        let answer = "{\"Reply\":{\"Error\":{\"id\":5,\"code\":\"protocol.malformed\",\"message\":\"x\"}}}\n";
        serve_once(
            listener,
            Some(answer.to_string()),
            Duration::from_millis(200),
        );
        let failure = ping(&path, 5, Duration::from_secs(2)).expect_err("rejected");
        assert_eq!(failure.code(), Some("protocol.malformed"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn ping_rejects_garbage_and_mismatched_replies() {
        let path = socket_path("garbage");
        let listener = UnixListener::bind(&path).expect("bind");
        serve_once(
            listener,
            Some("not a frame\n".to_string()),
            Duration::from_millis(200),
        );
        assert_eq!(
            ping(&path, 1, Duration::from_secs(2)),
            Err(PingFailure::Malformed)
        );
        let _ = fs::remove_file(&path);

        let path = socket_path("mismatch");
        let listener = UnixListener::bind(&path).expect("bind");
        serve_once(
            listener,
            Some("{\"Reply\":{\"Ok\":{\"id\":9,\"body\":\"Pong\"}}}\n".to_string()),
            Duration::from_millis(200),
        );
        assert_eq!(
            ping(&path, 1, Duration::from_secs(2)),
            Err(PingFailure::Unexpected)
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn ping_reports_a_closed_connection() {
        let path = socket_path("closed");
        let listener = UnixListener::bind(&path).expect("bind");
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buffer = [0u8; 256];
                let _ = std::io::Read::read(&mut stream, &mut buffer);
                drop(stream);
            }
        });
        assert_eq!(
            ping(&path, 1, Duration::from_secs(2)),
            Err(PingFailure::Closed)
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn ping_fails_to_connect_without_a_socket() {
        let path = socket_path("absent");
        let _ = fs::remove_file(&path);
        assert_eq!(
            ping(&path, 1, Duration::from_secs(2)),
            Err(PingFailure::Connect)
        );
    }
}
