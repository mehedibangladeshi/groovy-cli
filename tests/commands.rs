use std::process::Command;

#[cfg(unix)]
fn doctor(mpv: &[u8], ytdlp: &[u8]) -> std::process::Output {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    for (name, content) in [("mpv", mpv), ("yt-dlp", ytdlp)] {
        let path = root.path().join(name);
        fs::write(&path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    Command::new(env!("CARGO_BIN_EXE_groovy-cli"))
        .args(["--system-tools", "doctor"])
        .env("PATH", root.path())
        .env("HOME", root.path())
        .env("XDG_CONFIG_HOME", root.path())
        .env("XDG_DATA_HOME", root.path())
        .output()
        .unwrap()
}

#[cfg(unix)]
#[test]
fn doctor_rejects_broken_required_tools() {
    let ok = b"#!/bin/sh\necho fixture\n";
    assert_eq!(doctor(b"#!/bin/sh\nexit 5\n", ok).status.code(), Some(1));
    assert_eq!(
        doctor(ok, b"#!/missing-interpreter\n").status.code(),
        Some(1)
    );
}

#[cfg(unix)]
#[test]
fn doctor_rejects_mpv_timeout() {
    let result = doctor(
        b"#!/bin/sh\nexec /bin/sleep 10\n",
        b"#!/bin/sh\necho fixture\n",
    );
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stdout).contains("timed out"));
}

#[cfg(unix)]
#[test]
fn doctor_waits_for_cold_ytdlp() {
    let result = doctor(
        b"#!/bin/sh\necho fixture\n",
        b"#!/bin/sh\n/bin/sleep 3\necho ready\n",
    );
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains(" — ready"));
}

#[test]
fn version_without_a_terminal() {
    for flag in ["-v", "--version"] {
        let result = Command::new(env!("CARGO_BIN_EXE_groovy-cli"))
            .arg(flag)
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, b"groovy-cli 0.3.0\n");
    }
}
