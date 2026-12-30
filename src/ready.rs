use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

pub const CONNECT_INTERVAL: Duration = Duration::from_millis(50);
pub const FALLBACK_WAIT: Duration = Duration::from_millis(500);

pub fn try_connect(path: &Path) -> bool {
    UnixStream::connect(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_to_missing_socket_fails() {
        let missing =
            std::env::temp_dir().join(format!("satuk-ready-missing-{}", std::process::id()));
        assert!(!try_connect(&missing));
    }
}
