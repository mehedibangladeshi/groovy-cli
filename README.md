# Groovy CLI

Your CLI, Your audio.

A CLI-first audio player for local files and online streams.

```
▄▀▀ █▀▄ ▄▀▄ ▄▀▄ █ █ ▀▄▀   ▄▀▀ █   ▀█▀
▀▄█ █▀▄ ▀▄▀ ▀▄▀ ▀▄▀  █    ▀▄▄ █▄▄ ▄█▄
```

Each launch plays one of five short animations at random (Spectrum, Tuner, Playhead, Stereo, Scope); any key skips it and still does its job.

## Install
**macOS and Linux**
```sh
curl --proto '=https' --tlsv1.2 -fsSL https://raw.githubusercontent.com/mehedibangladeshi/groovy-cli/HEAD/install.sh | sh
```
**Windows (PowerShell)**
```powershell
irm https://raw.githubusercontent.com/mehedibangladeshi/groovy-cli/HEAD/install.ps1 | iex
```

Windows is new and little tested. macOS Intel and Linux x64 are lightly tested.

If `groovy-cli` isn't found, follow the installer's `PATH` instructions and open a new terminal.

On macOS 15+ and Windows, `groovy-cli setup` installs pinned private `mpv`, `yt-dlp` and, if missing from `PATH`, `deno`. The installer runs setup for you. All three take about 335 MB on Apple silicon; see [tool locations and sizes](docs/install.md#playback-tools). Linux uses system tools, so keep `yt-dlp` current (old distribution packages often fail on links); older macOS uses system `mpv` but can use private `yt-dlp` and `deno`. For playback with only `PATH` tools, use `--system-tools`.

## First run
Run `groovy-cli`, press **L**, then paste a link or file path and press **Enter**. In the player, enter paths literally (no shell quoting or `~` expansion). Or pass a file, link or playlist on the command line: `groovy-cli "my track.wav"`.

`groovy-cli -v` prints the app version. `groovy-cli doctor` checks playback tools and system readiness. For troubleshooting, see [diagnostics](docs/install.md#troubleshooting).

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
| + (or =) / - | Volume up / down 5 percentage points (remembered) |
| 0 | Mute / unmute |
| Z | Shuffle a playlist on / off |
| O | Repeat: off, all, one |
| B | Start the current item over, if seekable |
| H | Help |
| Q / Ctrl-C | Quit |

**Minimal mode** hides the logo and animations. **M** toggles it and it is remembered. For one run only: `groovy-cli --minimal`.

**Resume:** seekable files and links at least 10 minutes long can resume from recent history. No position is kept before 10 seconds, within the last 30 seconds, or for playlists. **B** starts over.

## Update and uninstall
The first upgrade from 0.2.0 (`groovy-play`) is a manual reinstall using the commands above. Update any scripts that call the old name.

For a standalone install, run `groovy-cli update --check` to check for a new version, or `groovy-cli update` to install it. The app archive is verified against `SHA256SUMS` from the same release origin. `groovy-cli uninstall` removes the standalone app and private tools after confirmation, with a separate prompt for history and settings.

More: [installing and using Groovy CLI](docs/install.md) · [performance](docs/performance.md).

## License
[MIT](LICENSE)
