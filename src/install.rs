//! Offers to install a missing mpv or yt-dlp. Nothing runs until the user confirms.
use crate::platform;
use std::{ffi::OsString, process::Command};

pub struct Offer {
    pub missing: &'static str,
    // Each is a program's absolute path followed by its arguments.
    pub commands: Vec<Vec<OsString>>,
    // What no command covers, for the user to install by hand.
    pub manual: Vec<&'static str>,
    // `i` was pressed; only `y` runs the commands.
    pub confirm: bool,
    // Whether the last run succeeded.
    pub done: Option<bool>,
}

impl Offer {
    pub fn new(mpv: bool, ytdlp: bool) -> Self {
        let (missing, packages): (_, &[&str]) = match (mpv, ytdlp) {
            (true, true) => ("mpv and yt-dlp", &["mpv", "yt-dlp"]),
            (false, _) => ("yt-dlp", &["yt-dlp"]),
            (true, false) => ("mpv", &["mpv"]),
        };
        let (commands, covered) = platform::install_commands(packages).unwrap_or_default();
        let manual = packages
            .iter()
            .filter(|package| !covered.contains(package))
            .map(|&package| match package {
                "mpv" => "Install mpv: https://mpv.io/installation/",
                _ => "Install yt-dlp: https://github.com/yt-dlp/yt-dlp#installation",
            })
            .collect();
        Self {
            missing,
            commands,
            manual,
            confirm: false,
            done: None,
        }
    }

    /// Runs the commands on the inherited terminal, without a shell. As in
    /// install.ps1, a failed first step doesn't stop the next; the last decides.
    pub fn run(&self) -> bool {
        let mut success = false;
        for argv in &self.commands {
            let mut command = Command::new(&argv[0]);
            command.args(&argv[1..]);
            // Windows: keep the user's directory out of the manager's searches.
            if let Some(dir) = std::path::Path::new(&argv[0]).parent() {
                command
                    .current_dir(dir)
                    .env("NoDefaultCurrentDirectoryInExePath", "1");
            }
            println!();
            success = command.status().is_ok_and(|status| status.success());
        }
        println!();
        success
    }
}
