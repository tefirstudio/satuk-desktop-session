use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::desktopfile;
use crate::launch::{self, ParsedCommand};
use crate::locale::Locale;

pub const MAX_DELAY_SECS: u64 = 60;
pub const SUSPEND_SENSITIVE_KEY: &str = "X-Satuk-SuspendSensitive";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartDirectories {
    pub user: Option<PathBuf>,
    pub system: Vec<PathBuf>,
}

pub fn default_directories(
    config_home: Option<&Path>,
    config_dirs: &[PathBuf],
) -> AutostartDirectories {
    AutostartDirectories {
        user: config_home.map(|home| home.join("autostart")),
        system: config_dirs
            .iter()
            .map(|dir| dir.join("autostart"))
            .collect(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    Unreadable,
    NotApplication,
    Hidden,
    AutostartDisabled,
    OnlyShowIn,
    NotShowIn,
    TryExecMissing,
    MissingExec,
    ParseError,
}

impl SkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::Unreadable => "unreadable",
            SkipReason::NotApplication => "not-application",
            SkipReason::Hidden => "hidden",
            SkipReason::AutostartDisabled => "autostart-disabled",
            SkipReason::OnlyShowIn => "only-show-in",
            SkipReason::NotShowIn => "not-show-in",
            SkipReason::TryExecMissing => "try-exec-missing",
            SkipReason::MissingExec => "missing-exec",
            SkipReason::ParseError => "parse-error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAutostart {
    pub label: String,
    pub display_name: Option<String>,
    pub command: ParsedCommand,
    pub delay: Option<Duration>,
    pub suspend_sensitive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedEntry {
    pub label: String,
    pub reason: SkipReason,
}

pub fn entry_paths(directories: &AutostartDirectories) -> Vec<(String, PathBuf)> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut ordered: Vec<(String, PathBuf)> = Vec::new();
    let mut consider = |path: &Path| {
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            return;
        };
        if !name.to_ascii_lowercase().ends_with(".desktop") {
            return;
        }
        if seen.insert(name.to_string()) {
            ordered.push((name.to_string(), path.to_path_buf()));
        }
    };
    let scan = |directory: &Path, consider: &mut dyn FnMut(&Path)| {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            consider(path.as_path());
        }
    };
    if let Some(user) = &directories.user {
        scan(user, &mut consider);
    }
    for directory in &directories.system {
        scan(directory, &mut consider);
    }
    ordered.sort_by(|left, right| left.0.cmp(&right.0));
    ordered
}

pub fn plan_launches(
    directories: &AutostartDirectories,
    desktop_names: &[String],
    locale: &Locale,
    lookup: &dyn Fn(&str) -> Option<PathBuf>,
) -> (Vec<ResolvedAutostart>, Vec<SkippedEntry>) {
    let mut resolved = Vec::new();
    let mut skipped = Vec::new();
    for (label, path) in entry_paths(directories) {
        match resolve_path(&path, &label, desktop_names, locale, lookup) {
            Ok(entry) => resolved.push(entry),
            Err(reason) => skipped.push(SkippedEntry { label, reason }),
        }
    }
    (resolved, skipped)
}

fn resolve_path(
    path: &Path,
    label: &str,
    desktop_names: &[String],
    locale: &Locale,
    lookup: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<ResolvedAutostart, SkipReason> {
    let Ok(content) = fs::read_to_string(path) else {
        return Err(SkipReason::Unreadable);
    };
    let entry = desktopfile::parse(&content);
    if entry.value("Desktop Entry", "Type") != Some("Application") {
        return Err(SkipReason::NotApplication);
    }
    if boolean_flag(&entry, "Hidden") == Some(true) {
        return Err(SkipReason::Hidden);
    }
    if boolean_flag(&entry, "X-GNOME-Autostart-enabled") == Some(false) {
        return Err(SkipReason::AutostartDisabled);
    }
    if let Some(names) = entry.value("Desktop Entry", "OnlyShowIn")
        && !intersects(names, desktop_names)
    {
        return Err(SkipReason::OnlyShowIn);
    }
    if let Some(names) = entry.value("Desktop Entry", "NotShowIn")
        && intersects(names, desktop_names)
    {
        return Err(SkipReason::NotShowIn);
    }
    if let Some(try_exec) = entry.value("Desktop Entry", "TryExec")
        && lookup(try_exec.trim()).is_none()
    {
        return Err(SkipReason::TryExecMissing);
    }
    let Some(exec) = entry.value("Desktop Entry", "Exec") else {
        return Err(SkipReason::MissingExec);
    };
    let command = launch::parse_exec(exec).map_err(|_| SkipReason::ParseError)?;
    let delay = entry
        .value("Desktop Entry", "X-GNOME-Autostart-Delay")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(|seconds| Duration::from_secs(seconds.min(MAX_DELAY_SECS)));
    let suspend_sensitive = boolean_flag(&entry, SUSPEND_SENSITIVE_KEY) == Some(true);
    Ok(ResolvedAutostart {
        label: label.to_string(),
        display_name: entry.display_name(locale),
        command,
        delay,
        suspend_sensitive,
    })
}

fn boolean_flag(entry: &desktopfile::DesktopEntry, key: &str) -> Option<bool> {
    entry
        .value("Desktop Entry", key)
        .map(|value| value.trim().eq_ignore_ascii_case("true"))
}

fn intersects(names: &str, desktop_names: &[String]) -> bool {
    names
        .split(';')
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .any(|name| desktop_names.iter().any(|kept| kept == name))
}

pub fn desktop_name_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_names_split_on_semicolons() {
        assert_eq!(
            desktop_name_list("Satuk;KDE;"),
            ["Satuk".to_string(), "KDE".to_string()]
        );
        assert!(desktop_name_list("").is_empty());
        assert!(desktop_name_list(";;").is_empty());
    }
}
