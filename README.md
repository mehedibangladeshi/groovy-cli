# Groovy Player

Your CLI, Your audio.

A CLI-first audio player for local files and online streams.

```
▄▀▀ █▀▄ ▄▀▄ ▄▀▄ █ █ ▀▄▀   █▀▄ █   ▄▀▄ ▀▄▀ █▀▀ █▀▄
▀▄█ █▀▄ ▀▄▀ ▀▄▀ ▀▄▀  █    █▀  █▄▄ █▀█  █  ██▄ █▀▄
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

## `groovy-play` not found?
Add the install folder to your `PATH`, then open a new terminal.

```sh
# macOS (zsh)
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc
# Linux (bash)
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc
```
```powershell
# Windows
[Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path','User') + ";$env:LOCALAPPDATA\Programs\groovy-play", 'User')
```

## First run
1. Run `groovy-play`.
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

**Minimal mode** hides the logo and animations. **M** toggles it and it is remembered. For one run only: `groovy-play --minimal`.

## Update
Quit Groovy Player, then run the install command again. If you installed the old version with Cargo, run `cargo uninstall groovy-cli` after installing `groovy-play`.

## Uninstall
```sh
rm ~/.local/bin/groovy-play    # macOS and Linux
```
```powershell
Remove-Item -Recurse "$env:LOCALAPPDATA\Programs\groovy-play"    # Windows
```

More: [installing and using Groovy Player](docs/install.md).

## License
[MIT](LICENSE)
