use std::path::{Path, PathBuf};

use satuksession::autostart::{
    self, AutostartDirectories, ResolvedAutostart, SkipReason, SkippedEntry,
};
use satuksession::desktopfile;
use satuksession::locale::Locale;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/autostart")
}

fn lookup(name: &str) -> Option<PathBuf> {
    if name == "present-tool" {
        Some(PathBuf::from("/usr/bin/present-tool"))
    } else {
        None
    }
}

fn plan_for(dirs: AutostartDirectories) -> (Vec<ResolvedAutostart>, Vec<SkippedEntry>) {
    let locale = Locale::parse("en_US.UTF-8");
    autostart::plan_launches(&dirs, &["Satuk".to_string()], &locale, &lookup)
}

fn user_dir(name: &str) -> AutostartDirectories {
    AutostartDirectories {
        user: Some(fixtures().join(name)),
        system: Vec::new(),
    }
}

#[test]
fn hidden_entries_are_skipped() {
    let (resolved, skipped) = plan_for(user_dir("."));
    assert!(resolved.iter().all(|entry| entry.label != "hidden.desktop"));
    assert!(skipped.contains(&SkippedEntry {
        label: "hidden.desktop".to_string(),
        reason: SkipReason::Hidden,
    }));
}

#[test]
fn disabled_entries_are_skipped() {
    let (_, skipped) = plan_for(user_dir("."));
    assert!(skipped.contains(&SkippedEntry {
        label: "disabled.desktop".to_string(),
        reason: SkipReason::AutostartDisabled,
    }));
}

#[test]
fn only_show_in_with_satuk_is_accepted() {
    let (resolved, _) = plan_for(user_dir("."));
    assert!(
        resolved
            .iter()
            .any(|entry| entry.label == "onlyshowin.desktop")
    );
}

#[test]
fn not_show_in_with_satuk_is_rejected() {
    let (_, skipped) = plan_for(user_dir("."));
    assert!(skipped.contains(&SkippedEntry {
        label: "notshowin.desktop".to_string(),
        reason: SkipReason::NotShowIn,
    }));
}

#[test]
fn missing_try_exec_target_is_rejected() {
    let (_, skipped) = plan_for(user_dir("."));
    assert!(skipped.contains(&SkippedEntry {
        label: "tryexec-missing.desktop".to_string(),
        reason: SkipReason::TryExecMissing,
    }));
}

#[test]
fn present_try_exec_target_is_accepted() {
    let (resolved, _) = plan_for(user_dir("."));
    let entry = resolved
        .iter()
        .find(|entry| entry.label == "tryexec-present.desktop")
        .expect("present-tool entry");
    assert_eq!(entry.command.program, "present-tool");
    assert_eq!(entry.command.arguments, ["--serve"]);
}

#[test]
fn entry_without_try_exec_is_accepted() {
    let (resolved, skipped) = plan_for(user_dir("."));
    assert!(resolved.iter().any(|entry| entry.label == "plain.desktop"));
    assert!(skipped.iter().all(|entry| entry.label != "plain.desktop"));
    let plain = resolved
        .iter()
        .find(|entry| entry.label == "plain.desktop")
        .expect("plain entry");
    assert_eq!(plain.command.program, "plain-app");
    assert_eq!(plain.command.arguments, ["--start"]);
}

#[test]
fn suspend_sensitive_flag_follows_the_desktop_key() {
    let (resolved, _) = plan_for(user_dir("."));
    let sensitive = resolved
        .iter()
        .find(|entry| entry.label == "suspend-sensitive.desktop")
        .expect("suspend sensitive entry");
    assert!(sensitive.suspend_sensitive);
    let insensitive = resolved
        .iter()
        .find(|entry| entry.label == "suspend-insensitive.desktop")
        .expect("suspend insensitive entry");
    assert!(!insensitive.suspend_sensitive);
    let plain = resolved
        .iter()
        .find(|entry| entry.label == "plain.desktop")
        .expect("plain entry");
    assert!(!plain.suspend_sensitive);
}

#[test]
fn quoted_exec_with_field_codes_parses() {
    let (resolved, _) = plan_for(user_dir("."));
    let quoted = resolved
        .iter()
        .find(|entry| entry.label == "quoted.desktop")
        .expect("quoted entry");
    assert_eq!(quoted.command.program, "/opt/app dir/quoted");
    assert_eq!(quoted.command.arguments, ["--flag", "rest"]);
}

#[test]
fn percent_escape_survives() {
    let (resolved, _) = plan_for(user_dir("."));
    let percent = resolved
        .iter()
        .find(|entry| entry.label == "percent.desktop")
        .expect("percent entry");
    assert_eq!(percent.command.program, "echo");
    assert_eq!(percent.command.arguments, ["100%"]);
}

#[test]
fn at_file_prefix_is_dropped() {
    let (resolved, _) = plan_for(user_dir("."));
    let atfile = resolved
        .iter()
        .find(|entry| entry.label == "atfile.desktop")
        .expect("atfile entry");
    assert_eq!(atfile.command.program, "real-app");
    assert_eq!(atfile.command.arguments, ["--go"]);
}

#[test]
fn delay_is_read_and_bounded() {
    let (resolved, _) = plan_for(user_dir("."));
    let delayed = resolved
        .iter()
        .find(|entry| entry.label == "delay.desktop")
        .expect("delay entry");
    assert_eq!(delayed.delay, Some(std::time::Duration::from_secs(2)));
    let huge = resolved
        .iter()
        .find(|entry| entry.label == "delay-huge.desktop")
        .expect("huge delay entry");
    assert_eq!(
        huge.delay,
        Some(std::time::Duration::from_secs(autostart::MAX_DELAY_SECS))
    );
}

#[test]
fn non_application_entries_are_rejected() {
    let (_, skipped) = plan_for(user_dir("."));
    assert!(skipped.contains(&SkippedEntry {
        label: "link.desktop".to_string(),
        reason: SkipReason::NotApplication,
    }));
}

#[test]
fn unreadable_entries_are_reported() {
    let (resolved, skipped) = plan_for(user_dir("."));
    assert!(resolved.iter().all(|entry| entry.label != "broken.desktop"));
    assert!(skipped.contains(&SkippedEntry {
        label: "broken.desktop".to_string(),
        reason: SkipReason::Unreadable,
    }));
}

#[test]
fn user_entry_overrides_system_entry_by_basename() {
    let dirs = AutostartDirectories {
        user: Some(fixtures().join("user")),
        system: vec![fixtures().join("system")],
    };
    let (resolved, _) = plan_for(dirs);
    let winner = resolved
        .iter()
        .find(|entry| entry.label == "desktop-override.desktop")
        .expect("override entry");
    assert_eq!(winner.command.program, "user-cmd");
    assert_eq!(
        resolved
            .iter()
            .filter(|entry| entry.label == "desktop-override.desktop")
            .count(),
        1
    );
}

#[test]
fn turkish_name_is_chosen_for_tr_locale_and_english_for_c_locale() {
    let content = std::fs::read_to_string(fixtures().join("trname.desktop")).expect("fixture");
    let entry = desktopfile::parse(&content);
    let turkish = Locale::parse("tr_TR.UTF-8");
    assert_eq!(
        entry.display_name(&turkish).as_deref(),
        Some("Şık Uygulama")
    );
    assert_eq!(
        entry.display_comment(&turkish).as_deref(),
        Some("Şık uygulama")
    );
    let c_locale = Locale::parse("C");
    assert_eq!(entry.display_name(&c_locale).as_deref(), Some("Fancy App"));
    assert_eq!(
        entry.display_comment(&c_locale).as_deref(),
        Some("Fancy application")
    );
}

#[test]
fn basename_ordering_is_deterministic() {
    let paths = autostart::entry_paths(&user_dir("."));
    let labels: Vec<&str> = paths.iter().map(|(label, _)| label.as_str()).collect();
    let mut sorted = labels.clone();
    sorted.sort();
    assert_eq!(labels, sorted);
}
