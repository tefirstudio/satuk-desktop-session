use std::path::{Path, PathBuf};
use std::process::Command;

use crate::plan::SessionType;

pub const DESKTOP_NAME: &str = "Satuk";
pub const RUNTIME_SUBDIRECTORY: &str = "satuk-desktop";

pub fn namespace(pid: u32) -> String {
    format!("session-{pid}")
}

pub fn socket_path(runtime_dir: &Path, namespace: &str) -> PathBuf {
    runtime_dir
        .join(RUNTIME_SUBDIRECTORY)
        .join(format!("{namespace}.sock"))
}

pub fn control_path(runtime_dir: &Path, namespace: &str) -> PathBuf {
    runtime_dir
        .join(RUNTIME_SUBDIRECTORY)
        .join(format!("{namespace}.control"))
}

pub fn session_variables(
    session_type: SessionType,
    namespace: &str,
    socket: Option<&Path>,
) -> Vec<(String, String)> {
    let mut pairs = vec![
        ("XDG_CURRENT_DESKTOP".to_string(), DESKTOP_NAME.to_string()),
        ("XDG_SESSION_DESKTOP".to_string(), "satuk".to_string()),
        (
            "XDG_SESSION_TYPE".to_string(),
            session_type.as_str().to_string(),
        ),
        ("DESKTOP_SESSION".to_string(), "satuk".to_string()),
        (
            "SATUK_SESSION".to_string(),
            session_type.as_str().to_string(),
        ),
        ("SATUK_NAMESPACE".to_string(), namespace.to_string()),
    ];
    if let Some(path) = socket {
        pairs.push((
            "SATUK_SOCKET".to_string(),
            path.to_string_lossy().to_string(),
        ));
    }
    pairs
}

pub fn apply(command: &mut Command, pairs: &[(String, String)]) {
    for (key, value) in pairs {
        command.env(key, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_carries_the_pid() {
        assert_eq!(namespace(4242), "session-4242");
    }

    #[test]
    fn socket_and_control_paths_live_under_the_runtime_directory() {
        let runtime = Path::new("/run/user/1000");
        assert_eq!(
            socket_path(runtime, "session-7"),
            PathBuf::from("/run/user/1000/satuk-desktop/session-7.sock")
        );
        assert_eq!(
            control_path(runtime, "session-7"),
            PathBuf::from("/run/user/1000/satuk-desktop/session-7.control")
        );
    }

    #[test]
    fn session_variables_set_only_the_allowlisted_names() {
        let pairs = session_variables(SessionType::Wayland, "session-9", None);
        let names: Vec<&str> = pairs.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            names,
            [
                "XDG_CURRENT_DESKTOP",
                "XDG_SESSION_DESKTOP",
                "XDG_SESSION_TYPE",
                "DESKTOP_SESSION",
                "SATUK_SESSION",
                "SATUK_NAMESPACE",
            ]
        );
        let values: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert!(values.contains(&("XDG_CURRENT_DESKTOP", "Satuk")));
        assert!(values.contains(&("XDG_SESSION_TYPE", "wayland")));
        assert!(values.contains(&("SATUK_SESSION", "wayland")));
        assert!(values.contains(&("SATUK_NAMESPACE", "session-9")));
        assert!(!names.contains(&"PATH"));
        assert!(!names.contains(&"HOME"));
        assert!(!names.contains(&"LANG"));
    }

    #[test]
    fn socket_variable_is_added_when_available() {
        let pairs = session_variables(
            SessionType::X11,
            "session-3",
            Some(Path::new("/run/user/1/satuk-desktop/session-3.sock")),
        );
        assert!(pairs.iter().any(|(key, value)| key == "SATUK_SOCKET"
            && value == "/run/user/1/satuk-desktop/session-3.sock"));
        let pairs_without = session_variables(SessionType::X11, "session-3", None);
        assert!(pairs_without.iter().all(|(key, _)| key != "SATUK_SOCKET"));
    }

    #[test]
    fn apply_keeps_unrelated_variables() {
        let mut command = Command::new("env-keeper");
        command.env("UNRELATED_KEEPER", "stay");
        let pairs = session_variables(SessionType::Wayland, "session-5", None);
        apply(&mut command, &pairs);
        let seen: std::collections::HashMap<String, String> = command
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().to_string(),
                        v.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();
        assert_eq!(
            seen.get("UNRELATED_KEEPER").map(String::as_str),
            Some("stay")
        );
        assert_eq!(
            seen.get("XDG_CURRENT_DESKTOP").map(String::as_str),
            Some("Satuk")
        );
        assert_eq!(
            seen.get("DESKTOP_SESSION").map(String::as_str),
            Some("satuk")
        );
    }
}
