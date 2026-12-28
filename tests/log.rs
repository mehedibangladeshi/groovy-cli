//! The diagnostics log, checked through the executable.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const CAP: u64 = 128 * 1024;

fn cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_groovy-cli"));
    command
        .env("PATH", root.join("bin"))
        .env("GROOVY_CLI_DEBUG", "");
    for name in ["HOME", "USERPROFILE"] {
        command.env(name, root.join("home"));
    }
    for name in ["XDG_CONFIG_HOME", "APPDATA"] {
        command.env(name, root.join("config"));
    }
    for name in ["XDG_DATA_HOME", "LOCALAPPDATA"] {
        command.env(name, root.join("data"));
    }
    command
}

// Without a terminal the player stops right after startup, with an error.
fn play(root: &Path, args: &[&str]) -> Output {
    let output = cli(root).args(args).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    output
}

fn log(root: &Path) -> PathBuf {
    root.join("config/groovy-cli/log")
}

#[test]
fn startup_and_its_failure_are_recorded_privately() {
    let root = tempfile::tempdir().unwrap();
    play(root.path(), &["--minimal"]);
    let text = fs::read_to_string(log(root.path())).unwrap();
    for part in [
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        "--minimal",
        "output must be a terminal",
    ] {
        assert!(text.contains(part), "{part} not in {text}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(log(root.path())), 0o600);
        fs::set_permissions(log(root.path()), fs::Permissions::from_mode(0o644)).unwrap();
        play(root.path(), &[]);
        assert_eq!(mode(log(root.path())), 0o600);
    }
}

#[test]
fn secrets_are_never_recorded() {
    let link = "https://alice:hunter2@media.example.test:8443/watch/item?token=SECRET#FRAGMENT";
    for debug in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let song = root.path().join("home/song.mp3");
        let flag = if debug { "--debug" } else { "--minimal" };
        play(root.path(), &[flag, link]);
        play(root.path(), &[flag, song.to_str().unwrap()]);
        play(root.path(), &[flag, "https://example.test/?t=a SPACED"]);
        play(root.path(), &[flag, "example.test/x?t=SCHEMELESS"]);
        play(root.path(), &[flag, "//u:SLASHES@example.test/p#SLASHES"]);
        play(root.path(), &[flag, "Authorization: Bearer HEADER"]);
        play(root.path(), &[flag, "https://example.test/sig/SEGMENT/x"]);
        let text = fs::read_to_string(log(root.path())).unwrap();
        for secret in [
            "alice",
            "hunter2",
            "SECRET",
            "FRAGMENT",
            "SPACED",
            "SCHEMELESS",
            "SLASHES",
            "HEADER",
            "SEGMENT",
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert!(text.contains("https://media.example.test:8443"));
        assert!(text.contains("song.mp3"));
        // Only debug keeps full paths.
        assert_eq!(text.contains("/watch/item"), debug);
        assert_eq!(text.contains(root.path().to_str().unwrap()), debug);
    }
}

#[test]
fn debug_can_come_from_the_environment() {
    let root = tempfile::tempdir().unwrap();
    let mut command = cli(root.path());
    command.arg("https://example.test/path?x");
    command.env("GROOVY_CLI_DEBUG", "1").output().unwrap();
    let text = fs::read_to_string(log(root.path())).unwrap();
    assert!(text.contains("https://example.test/path"));
}

#[test]
fn a_full_log_is_rotated_once() {
    let root = tempfile::tempdir().unwrap();
    let log = log(root.path());
    let old = log.with_file_name("log.1");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, vec![b'a'; CAP as usize - 5]).unwrap();
    fs::write(&old, "oldest").unwrap();
    play(root.path(), &[]);
    assert_eq!(fs::metadata(&old).unwrap().len(), CAP - 5);
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("output must be a terminal") && !text.contains("aaaa"));
}

#[test]
fn instances_share_the_log() {
    let root = tempfile::tempdir().unwrap();
    let log = log(root.path());
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    // Close enough to the cap that they rotate it while running.
    fs::write(&log, "0 0 x\n".repeat(CAP as usize / 6 - 50)).unwrap();
    let running: Vec<_> = (0..8)
        .map(|_| cli(root.path()).arg("doctor").spawn().unwrap())
        .collect();
    for mut child in running {
        child.wait().unwrap();
    }
    play(root.path(), &[]);
    for path in [log.with_file_name("log.1"), log] {
        assert!(fs::metadata(&path).unwrap().len() <= CAP);
        for line in fs::read_to_string(path).unwrap().lines() {
            let mut fields = line.split(' ');
            assert!(fields.next().unwrap().parse::<u64>().is_ok(), "{line}");
            assert!(fields.next().unwrap().parse::<u32>().is_ok(), "{line}");
        }
    }
}

#[cfg(unix)]
#[test]
fn links_and_special_files_are_left_alone() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let log = log(root.path());
    let target = root.path().join("target");
    fs::write(&target, "keep").unwrap();
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    symlink(&target, &log).unwrap();
    play(root.path(), &[]);
    assert_eq!(fs::read(&target).unwrap(), b"keep");
    assert!(log.is_symlink());

    // Rotation replaces a link at log.1 instead of writing through it.
    fs::remove_file(&log).unwrap();
    fs::write(&log, vec![b'a'; CAP as usize]).unwrap();
    symlink(&target, log.with_file_name("log.1")).unwrap();
    play(root.path(), &[]);
    assert_eq!(fs::read(&target).unwrap(), b"keep");
    assert!(!log.with_file_name("log.1").is_symlink());

    // Nor is a file with a second name read or changed.
    fs::remove_file(&log).unwrap();
    fs::hard_link(&target, &log).unwrap();
    cli(root.path())
        .current_dir(root.path())
        .args(["doctor", "--report"])
        .output()
        .unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"keep");
    let report = fs::read_to_string(root.path().join("groovy-cli-report.txt")).unwrap();
    assert!(report.contains("Log tail:") && !report.contains("keep"));

    // A linked app directory is not used, and a FIFO doesn't block.
    let app = log.parent().unwrap();
    fs::remove_dir_all(app).unwrap();
    let other = root.path().join("other");
    fs::create_dir(&other).unwrap();
    symlink(&other, app).unwrap();
    play(root.path(), &[]);
    assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    fs::remove_file(app).unwrap();
    fs::create_dir(app).unwrap();
    assert!(Command::new("mkfifo").arg(&log).status().unwrap().success());
    play(root.path(), &[]);
}

#[test]
fn help_and_version_write_nothing() {
    let root = tempfile::tempdir().unwrap();
    for flag in ["--help", "--version"] {
        assert!(cli(root.path()).arg(flag).status().unwrap().success());
    }
    assert!(!root.path().join("config").exists());
}

#[test]
fn doctor_report_is_private_even_in_debug_mode() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let log = log(root.path());
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(
        &log,
        format!(
            "1 2 {} https://alice:pass@example.test/private-path?token=SECRET\n",
            home.join("private.mp3").display()
        ),
    )
    .unwrap();
    let output = cli(root.path())
        .current_dir(root.path())
        .args(["--debug", "--system-tools", "doctor", "--report"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1)); // Missing tools still yield a report.
    let report = root.path().join("groovy-cli-report.txt");
    let text = fs::read_to_string(&report).unwrap();
    for expected in [
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        "Terminal:",
        "mpv:",
        "yt-dlp:",
        "Log tail",
        "https://example.test",
        "private.mp3",
    ] {
        assert!(text.contains(expected), "{expected} not in {text}");
    }
    for secret in [
        home.to_str().unwrap(),
        "alice",
        "pass@",
        "private-path",
        "SECRET",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("groovy-cli-report.txt") && stdout.contains("before sending"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            report.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn doctor_explains_unusable_folders() {
    let root = tempfile::tempdir().unwrap();
    for name in ["config", "data"] {
        fs::write(root.path().join(name), "not a directory").unwrap();
    }
    let output = cli(root.path())
        .args(["--system-tools", "doctor"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8_lossy(&output.stdout);
    for name in ["Config/log folder: FAIL", "Tool folder: FAIL"] {
        assert!(
            text.lines()
                .any(|line| line.starts_with(name) && line.contains("Fix:")),
            "{text}"
        );
    }
}

#[cfg(unix)]
#[test]
fn doctor_accepts_group_writable_folders() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    for name in ["config/groovy-cli", "data/groovy-cli"] {
        let path = root.path().join(name);
        fs::create_dir_all(&path).unwrap();
        for path in [&path, path.parent().unwrap()] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o775)).unwrap();
        }
    }
    let output = play(root.path(), &["--system-tools", "doctor"]); // No tools.
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("Config/log folder: OK"), "{text}");
    assert!(text.contains("Tool folder: Warning"), "{text}");
    assert!(text.contains("chmod g-w"), "{text}");
}

#[test]
fn doctor_report_never_clobbers() {
    let root = tempfile::tempdir().unwrap();
    let report = root.path().join("groovy-cli-report.txt");
    fs::write(&report, "keep this").unwrap();
    let run = || {
        cli(root.path())
            .current_dir(root.path())
            .args(["--system-tools", "doctor", "--report"])
            .output()
            .unwrap()
    };
    assert!(String::from_utf8_lossy(&run().stderr).contains("already exists"));
    assert_eq!(fs::read_to_string(&report).unwrap(), "keep this");
    #[cfg(unix)]
    {
        fs::remove_file(&report).unwrap();
        let target = root.path().join("target");
        std::os::unix::fs::symlink(&target, &report).unwrap();
        assert!(String::from_utf8_lossy(&run().stderr).contains("already exists"));
        assert!(report.is_symlink() && !target.exists());
    }
}
