#![cfg(unix)]

use std::process::Command;

#[test]
fn terminal() {
    assert!(
        Command::new("python3")
            .args(["tests/terminal.py", env!("CARGO_BIN_EXE_groovy-play")])
            .status()
            .unwrap()
            .success()
    );
}
