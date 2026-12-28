use std::process::Command;

#[cfg(unix)]
fn doctor(mpv: &[u8], ytdlp: &[u8]) -> std::process::Output {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("python3"))
        .find(|path| path.is_absolute() && path.is_file())
        .unwrap();
    for (name, content) in [("mpv", mpv), ("yt-dlp", ytdlp)] {
        let path = root.path().join(name);
        fs::write(&path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    Command::new(env!("CARGO_BIN_EXE_groovy-cli"))
        .args(["--system-tools", "doctor"])
        .env("PATH", root.path())
        .env("FIXTURE_PYTHON", python)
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
    let failed = doctor(b"#!/bin/sh\necho 'missing library' >&2\nexit 5\n", ok);
    assert_eq!(failed.status.code(), Some(1));
    let text = String::from_utf8_lossy(&failed.stdout);
    assert!(
        text.contains("missing library") && text.contains("Fix:"),
        "{text}"
    );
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
const FAKE_MPV: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'mpv fixture'; exit; fi
exec "$FIXTURE_PYTHON" -c '
import json, socket, sys
args = sys.argv[1:]
assert all(v in args for v in ["--no-config", "--load-scripts=no", "--ytdl=no", "--mute=yes"])
assert args[-1].endswith(".wav") and not any("://" in v for v in args)
path = next(v.split("=", 1)[1] for v in args if v.startswith("--input-ipc-server="))
server = socket.socket(socket.AF_UNIX)
server.bind(path)
server.listen(1)
conn, _ = server.accept()
for line in conn.makefile("rb"):
    request = json.loads(line)
    data = {"mpv-version": "mpv fixture", "current-ao": "fixture-audio"}.get(request["command"][-1])
    error = "success" if data else "property unavailable"
    conn.sendall(json.dumps(dict(request_id=request["request_id"], error=error, data=data)).encode() + b"\n")
' "$@"
"#;

#[cfg(unix)]
#[test]
fn doctor_checks_ipc_and_audio_and_waits_for_cold_ytdlp() {
    let result = doctor(
        FAKE_MPV.as_bytes(),
        b"#!/bin/sh\n[ \"$1 $2\" = '--version --ignore-config' ] || exit 9\n/bin/sleep 3\necho ready\n",
    );
    let text = String::from_utf8_lossy(&result.stdout);
    assert!(result.status.success(), "{text}");
    for expected in ["IPC: OK", "Audio output: OK", "fixture-audio", " — ready"] {
        assert!(text.contains(expected), "{expected} not in {text}");
    }
}

#[cfg(unix)]
#[test]
fn doctor_only_warns_without_an_audio_device() {
    let mpv = FAKE_MPV.replace("fixture-audio", "null");
    let result = doctor(mpv.as_bytes(), b"#!/bin/sh\necho fixture\n");
    let text = String::from_utf8_lossy(&result.stdout);
    assert!(result.status.success(), "{text}");
    let audio = text
        .lines()
        .find(|l| l.starts_with("Audio output: Warning"));
    assert!(audio.is_some_and(|line| line.contains("Fix:")), "{text}");
    assert!(text.contains("IPC: OK"));
}

#[cfg(unix)]
#[test]
fn doctor_rejects_mpv_that_cannot_start_ipc() {
    let output = doctor(
        b"#!/bin/sh\nif [ \"$1\" = --version ]; then echo fixture; exit; fi\necho 'cannot start player' >&2\nexit 6\n",
        b"#!/bin/sh\necho fixture\n",
    );
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("mpv IPC: FAIL") && text.contains("cannot start player"),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn doctor_drains_noisy_tools_and_hides_their_secrets() {
    let noisy = "#!/bin/sh\nset -e\necho 'fixture ready'\n\
        i=0; while [ $i -lt 3000 ]; do echo 'padding padding padding padding'; i=$((i+1)); done\n";
    let broken = b"#!/bin/sh\nprintf 'Cookie: SECRET1\\n\\033[2J //u:SECRET2@example.test/x?t=SECRET3\\n' >&2\nexit 5\n";
    let result = doctor(broken, noisy.as_bytes());
    let text = String::from_utf8_lossy(&result.stdout);
    assert!(text.contains(" — fixture ready"), "{text}");
    assert!(text.contains("//example.test"), "{text}");
    assert!(!text.contains("SECRET") && !text.contains('\x1b'), "{text}");
}

#[cfg(unix)]
#[test]
fn doctor_takes_mpv_with_it_when_interrupted() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };
    let mpv = "#!/bin/sh\n[ \"$1\" = --version ] && { echo fixture; exit; }\n\
        echo $$ > \"$HOME/pid.new\"; /bin/mv \"$HOME/pid.new\" \"$HOME/pid\"\nexec /bin/sleep 20\n";
    for signal in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mpv");
        fs::write(&path, mpv).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_groovy-cli"));
        for name in ["PATH", "HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
            command.env(name, root.path());
        }
        let mut child = command
            .args(["--system-tools", "doctor"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid = loop {
            if let Ok(pid) = fs::read_to_string(root.path().join("pid")) {
                break pid.trim().parse::<libc::pid_t>().unwrap();
            }
            assert!(Instant::now() < deadline, "mpv did not start");
            thread::sleep(Duration::from_millis(5));
        };
        // SAFETY: signals only the child started above, which is not reaped yet.
        assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, signal) }, 0);
        assert_eq!(child.wait().unwrap().code(), Some(1));
        // SAFETY: signal 0 only checks whether the process exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "mpv survived {signal}");
    }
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
