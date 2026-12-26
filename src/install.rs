//! Offers to install a missing mpv or yt-dlp. Nothing runs until the user confirms.
use crate::{platform, tools};
use std::{ffi::OsString, process::Command};

pub struct Offer {
    pub missing: &'static str,
    // Each is a program's absolute path followed by its arguments.
    pub commands: Vec<Vec<OsString>>,
    // What no command covers, for the user to install by hand.
    pub manual: Vec<&'static str>,
    // `i` was pressed; only `y` runs the commands.
    pub confirm: bool,
    // All missing tools can be supplied by setup, without changing PATH.
    pub private_only: bool,
    // Whether the last run succeeded.
    pub done: Option<bool>,
}

impl Offer {
    pub fn new(mpv: bool, ytdlp: bool, system_tools: bool) -> Self {
        let (missing, packages): (_, &[&str]) = match (mpv, ytdlp) {
            (true, true) => ("mpv and yt-dlp", &["mpv", "yt-dlp"]),
            (false, _) => ("yt-dlp", &["yt-dlp"]),
            (true, false) => ("mpv", &["mpv"]),
        };
        let (mut private, mut system): (Vec<_>, Vec<_>) = packages
            .iter()
            .copied()
            .partition(|package| !system_tools && tools::has_pin(package));
        let setup = (!private.is_empty())
            .then(std::env::current_exe)
            .and_then(Result::ok);
        if setup.is_none() {
            system.append(&mut private);
        }
        let (mut commands, covered) = if system.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            platform::install_commands(&system).unwrap_or_default()
        };
        if let Some(ref exe) = setup {
            commands.push(vec![exe.into(), "setup".into()]);
        }
        let manual = system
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
            private_only: setup.is_some() && system.is_empty(),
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
