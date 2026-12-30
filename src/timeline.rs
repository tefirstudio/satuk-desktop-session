use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub struct Timeline {
    sink: Mutex<Sink>,
    start: Instant,
    pid: u32,
}

struct Sink {
    file: Option<File>,
}

#[derive(Serialize)]
struct Record<'a> {
    monotonic_ns: u64,
    utc: &'a str,
    stage: &'a str,
    event: &'a str,
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<serde_json::Value>,
}

impl Timeline {
    pub fn from_environment(pid: u32) -> Timeline {
        let path = match std::env::var_os("SATUK_SESSION_LOG") {
            Some(value) if !value.is_empty() => Some(PathBuf::from(value)),
            _ => None,
        };
        match path {
            Some(path) => Timeline::at_path(&path, pid).unwrap_or_else(|_| Timeline::stderr(pid)),
            None => Timeline::stderr(pid),
        }
    }

    pub fn stderr(pid: u32) -> Timeline {
        Timeline {
            sink: Mutex::new(Sink { file: None }),
            start: Instant::now(),
            pid,
        }
    }

    pub fn at_path(path: &Path, pid: u32) -> std::io::Result<Timeline> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Timeline {
            sink: Mutex::new(Sink { file: Some(file) }),
            start: Instant::now(),
            pid,
        })
    }

    pub fn emit(&self, stage: &str, event: &str, detail: Option<serde_json::Value>) {
        let record = Record {
            monotonic_ns: self.start.elapsed().as_nanos() as u64,
            utc: &now_utc_iso8601(),
            stage,
            event,
            pid: self.pid,
            detail,
        };
        let mut line = serde_json::to_string(&record).unwrap_or_default();
        line.push('\n');
        let mut sink = self
            .sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match sink.file.as_mut() {
            Some(file) => {
                if file.write_all(line.as_bytes()).is_err() {
                    let _ = std::io::stderr().write_all(line.as_bytes());
                }
            }
            None => {
                let _ = std::io::stderr().write_all(line.as_bytes());
            }
        }
    }
}

pub fn now_utc_iso8601() -> String {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = since_epoch.as_secs() as i64;
    let nanos = since_epoch.subsec_nanos();
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{nanos:09}Z",
        seconds_of_day / 3_600,
        seconds_of_day % 3_600 / 60,
        seconds_of_day % 60,
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = (shifted - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month: u32 = if mp < 10 {
        (mp + 3) as u32
    } else {
        (mp - 9) as u32
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_path(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "satuk-timeline-{label}-{}-{unique}",
            std::process::id()
        ))
    }

    #[test]
    fn utc_format_is_iso_8601() {
        let stamp = now_utc_iso8601();
        assert_eq!(stamp.len(), 30);
        assert_eq!(&stamp[4..5], "-");
        assert_eq!(&stamp[7..8], "-");
        assert_eq!(&stamp[10..11], "T");
        assert_eq!(&stamp[13..14], ":");
        assert_eq!(&stamp[19..20], ".");
        assert!(stamp.ends_with('Z'));
    }

    #[test]
    fn events_are_written_as_json_lines() {
        let path = unique_path("lines");
        let timeline = Timeline::at_path(&path, 77).expect("timeline");
        timeline.emit("wm", "stage-start", None);
        timeline.emit(
            "logout",
            "logout-start",
            Some(serde_json::json!({ "reason": "signal" })),
        );
        let text = std::fs::read_to_string(&path).expect("read log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: serde_json::Value = serde_json::from_str(lines[0]).expect("json");
        assert_eq!(first["stage"], "wm");
        assert_eq!(first["event"], "stage-start");
        assert_eq!(first["pid"], 77);
        assert!(first["monotonic_ns"].as_u64().is_some());
        assert!(first["detail"].is_null());
        let second: serde_json::Value = serde_json::from_str(lines[1]).expect("json");
        assert_eq!(second["detail"]["reason"], "signal");
        assert!(
            second["monotonic_ns"].as_u64().unwrap() >= first["monotonic_ns"].as_u64().unwrap(),
            "monotonic times increase"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unknown_year_range_round_trips() {
        let (year, month, day) = civil_from_days(0);
        assert_eq!((year, month, day), (1970, 1, 1));
        let (year, month, day) = civil_from_days(19_000);
        assert_eq!((year, month, day), (2022, 1, 8));
    }
}
