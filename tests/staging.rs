mod common;

use std::fs;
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
