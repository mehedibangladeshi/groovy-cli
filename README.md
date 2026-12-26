# Groovy CLI

Your CLI, Your audio.

A CLI-first audio player for local files and online streams.

```
▄▀▀ █▀▄ ▄▀▄ ▄▀▄ █ █ ▀▄▀   ▄▀▀ █   ▀█▀
▀▄█ █▀▄ ▀▄▀ ▀▄▀ ▀▄▀  █    ▀▄▄ █▄▄ ▄█▄
```

Each launch plays one of five short animations at random (Spectrum, Tuner, Playhead, Stereo, Scope); any key skips it and still does its job.

## Install
**macOS**
```sh
curl --proto '=https' --tlsv1.2 -fsSL https://raw.githubusercontent.com/mehedibangladeshi/groovy-cli/HEAD/install.sh | sh
```
**Linux**
```sh
curl --proto '=https' --tlsv1.2 -fsSL https://raw.githubusercontent.com/mehedibangladeshi/groovy-cli/HEAD/install.sh | sh
```
**Windows (PowerShell)**
```powershell
irm https://raw.githubusercontent.com/mehedibangladeshi/groovy-cli/HEAD/install.ps1 | iex
```

Windows is new and little tested. macOS Intel and Linux x64 are lightly tested.

## `groovy-cli` not found?
Add the install folder to your `PATH`, then open a new terminal.

```sh
# macOS (zsh)
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc
# Linux (bash)
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc
```
```powershell
# Windows
[Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path','User') + ";$env:LOCALAPPDATA\Programs\groovy-cli", 'User')
```

## First run
1. Run `groovy-cli`.
2. Press **L**, paste a link or file path, press **Enter**. Use the plain path: no quotes, backslash escapes or `~`.

You need `mpv` and `yt-dlp`. The installer offers to install them when it can; otherwise it tells you what to do.

## Keys
| Key | Action |
| --- | --- |
| L | Open a link, file or playlist |
| Space | Pause / replay |
| Left / Right | Seek 5 seconds |
| N / P | Next / previous track |
| Tab | Show the queue (Up / Down, Enter to play) |
| S | Stop |
| R | Recent: the last 10 things played |
| M | Minimal mode |
| H | Help |
| Q / Ctrl-C | Quit |

**Minimal mode** hides the logo and animations. **M** toggles it and it is remembered. For one run only: `groovy-cli --minimal`.

## Update
Quit the player, then run the install command again. If you installed `groovy-play` with Cargo, run `cargo uninstall groovy-play` after installing `groovy-cli`.

## Uninstall
```sh
rm ~/.local/bin/groovy-cli    # macOS and Linux
```
```powershell
Remove-Item -Recurse "$env:LOCALAPPDATA\Programs\groovy-cli"    # Windows
```

More: [installing and using Groovy CLI](docs/install.md).

## License
[MIT](LICENSE)
