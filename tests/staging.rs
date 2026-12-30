mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn manifest() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

#[test]
fn stages_session_entries_into_a_destination_tree() {
    let destdir = common::make_temp_dir("staging");
    let script = manifest().join("scripts/stage.sh");
    let status = Command::new("bash")
        .arg(&script)
        .arg(&destdir)
        .status()
        .expect("run stage.sh");
    assert!(status.success());
    let wayland = destdir.join("usr/share/wayland-sessions/satuk-wayland.desktop");
    let x11 = destdir.join("usr/share/xsessions/satuk-x11.desktop");
    assert!(wayland.is_file());
    assert!(x11.is_file());
    let wayland_text = fs::read_to_string(&wayland).expect("wayland entry");
    for line in [
        "Type=Application",
        "Name=Satuk (Wayland)",
        "Name[tr]=Satuk (Wayland)",
        "Comment=Satuk Desktop session on Wayland",
        "Comment[tr]=Wayland üzerinde Satuk Masaüstü oturumu",
        "Exec=satuk-session wayland",
        "TryExec=satuk-session",
        "DesktopNames=Satuk",
    ] {
        assert!(wayland_text.contains(line), "missing line: {line}");
    }
    let x11_text = fs::read_to_string(&x11).expect("x11 entry");
    for line in [
        "Type=Application",
        "Name=Satuk (X11)",
        "Name[tr]=Satuk (X11)",
        "Comment=Satuk Desktop session on X11",
        "Comment[tr]=X11 üzerinde Satuk Masaüstü oturumu",
        "Exec=satuk-session x11",
        "TryExec=satuk-session",
        "DesktopNames=Satuk",
    ] {
        assert!(x11_text.contains(line), "missing line: {line}");
    }
    common::remove_dir(&destdir);
}

#[test]
fn staging_requires_a_destination_argument() {
    let script = manifest().join("scripts/stage.sh");
    let status = Command::new("bash")
        .arg(&script)
        .status()
        .expect("run stage.sh without arguments");
    assert!(!status.success());
}

fn stage_units(destdir: &Path, prefix: Option<&str>) -> std::process::ExitStatus {
    let script = manifest().join("scripts/stage-units.sh");
    let mut command = Command::new("bash");
    command.arg(&script).arg(destdir);
    if let Some(prefix) = prefix {
        command.arg(prefix);
    }
    command.status().expect("run stage-units.sh")
}

#[test]
fn stages_user_units_without_enabling_anything() {
    let destdir = common::make_temp_dir("units-default");
    assert!(stage_units(&destdir, None).success());
    let unit = destdir.join("usr/lib/systemd/user/satuk-session@.service");
    let text = fs::read_to_string(&unit).expect("staged unit");
    for line in [
        "[Unit]",
        "Description=Satuk Desktop session (%i)",
        "[Service]",
        "Type=simple",
        "ExecStart=%h/.local/bin/satuk-session %i --ready-timeout-ms 20000",
        "Restart=no",
        "TimeoutStopSec=15",
    ] {
        assert!(text.contains(line), "missing line: {line}");
    }
    for absent in ["[Install]", "PAMName", "Slice=", "OOMScoreAdjust"] {
        assert!(!text.contains(absent), "unexpected line: {absent}");
    }
    let mode = fs::metadata(&unit).expect("unit meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o644);
    let staged: Vec<String> = fs::read_dir(destdir.join("usr/lib/systemd/user"))
        .expect("user unit directory")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(staged, ["satuk-session@.service".to_string()]);
    assert!(
        !destdir
            .join("usr/lib/systemd/user/default.target.wants")
            .exists()
    );
    common::remove_dir(&destdir);
}

#[test]
fn unit_staging_rewrites_the_execstart_prefix() {
    let destdir = common::make_temp_dir("units-prefix");
    assert!(stage_units(&destdir, Some("/usr/bin")).success());
    let text = fs::read_to_string(destdir.join("usr/lib/systemd/user/satuk-session@.service"))
        .expect("staged unit");
    assert!(text.contains("ExecStart=/usr/bin/satuk-session %i --ready-timeout-ms 20000"));
    assert!(!text.contains("%h"));
    common::remove_dir(&destdir);
}

#[test]
fn unit_staging_requires_a_destination() {
    let script = manifest().join("scripts/stage-units.sh");
    let status = Command::new("bash")
        .arg(&script)
        .status()
        .expect("run stage-units.sh without arguments");
    assert!(!status.success());
}

#[test]
fn systemd_verifies_the_staged_unit_when_available() {
    let probe = Command::new("systemd-analyze").arg("--version").output();
    if probe.is_err() {
        return;
    }
    let home = common::make_temp_dir("units-verify-home");
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin).expect("fake home bin");
    fs::copy(
        Path::new(env!("CARGO_BIN_EXE_satuk-session")),
        bin.join("satuk-session"),
    )
    .expect("copy launcher into the fake home");
    let destdir = common::make_temp_dir("units-verify");
    assert!(stage_units(&destdir, None).success());
    let staged = destdir.join("usr/lib/systemd/user/satuk-session@.service");
    let output = Command::new("systemd-analyze")
        .arg("verify")
        .arg("--user")
        .arg(&staged)
        .env("HOME", &home)
        .output()
        .expect("run systemd-analyze verify");
    assert!(
        output.status.success(),
        "systemd-analyze verify failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    common::remove_dir(&destdir);
    common::remove_dir(&home);
}
