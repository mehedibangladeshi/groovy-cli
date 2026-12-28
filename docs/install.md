# Installing Groovy CLI

## Platform status

| Platform | Release target | Status |
| --- | --- | --- |
| macOS, Apple silicon | `aarch64-apple-darwin` | Tried by ear |
| macOS, Intel | `x86_64-apple-darwin` | Lightly tested |
| Linux x86_64 (glibc) | `x86_64-unknown-linux-gnu` | Lightly tested |
| Linux arm64 (glibc) | `aarch64-unknown-linux-gnu` | Not tried by ear |
| Windows x64 | `x86_64-pc-windows-msvc` | New and little tested; the terminal (PTY) tests do not run there |

Linux binaries are built on Ubuntu 22.04, so they need glibc 2.35 or newer. There is no musl (for example Alpine) build. Windows on ARM gets the x64 build under emulation.

## One-line install

macOS and Linux (needs `curl` and `tar`):

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://raw.githubusercontent.com/mehedibangladeshi/groovy-cli/HEAD/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/mehedibangladeshi/groovy-cli/HEAD/install.ps1 | iex
```

You can download either script and read it before running it.

## What gets installed

- One binary: `~/.local/bin/groovy-cli`, or `%LOCALAPPDATA%\Programs\groovy-cli\groovy-cli.exe` on Windows. No `sudo` or administrator rights are used for it.
- After a successful install, the script tries to remove the old `groovy-play` binary only from its previous default install folder (or from `INSTALL_BIN_DIR` if set). On Windows, remove the old folder from your user `PATH` yourself if it is still listed.
- The script downloads the archive and `SHA256SUMS` and installs nothing if the checksum is missing or does not match. Both come from the same release, so this detects corrupted or mismatched downloads; it is not a signature.
- Your shell profile and `PATH` are not edited. The script tells you if the directory is not on `PATH`.
- The macOS and Windows scripts run `groovy-cli setup` after installing the app. If setup fails, the app stays installed; rerun `groovy-cli setup` to retry. On Linux and older macOS the shell installer offers to install missing system dependencies when it finds a supported package manager. It runs the package manager only if you confirm, and the command may require `sudo`.

## Playback tools

`mpv` handles playback, `yt-dlp` is needed for links, and some links also require a JavaScript runtime such as `deno`. `groovy-cli setup` downloads and verifies version-pinned tools without adding them to `PATH`:

| Platform | Private tools | Location |
| --- | --- | --- |
| macOS 15+ | `mpv`, `yt-dlp`, `deno` | `$XDG_DATA_HOME/groovy-cli/tools` or `~/.local/share/groovy-cli/tools` |
| Older macOS | `yt-dlp`, `deno`; install `mpv` on `PATH` | Same as macOS 15+ |
| Windows x64 | `mpv`, `yt-dlp`, `deno` | `%LOCALAPPDATA%\groovy-cli\tools` |
| Linux | None; install `mpv` and `yt-dlp` on `PATH` | System package locations |

`setup` skips the private `deno` download if it finds `deno` on `PATH`. On Apple silicon, all three together downloaded 144 MB and occupied 335 MB of installed file content (115 MB `mpv`, 136 MB `yt-dlp`, 84 MB `deno`); the app itself was 1.37 MB. These are [measured sizes](performance.md#install-size-and-setup-time), not estimates for Intel or Windows.

The player prefers private tools when available and otherwise uses system tools. Use `groovy-cli --system-tools` (or set `GROOVY_CLI_SYSTEM_TOOLS=1`) to use only tools on `PATH`. Run `groovy-cli doctor` to see which tools it finds, their locations and versions; use `groovy-cli --system-tools doctor` to inspect the system tools only. When a required tool is missing, the player offers setup or system installation when available; press **I**, then **Y** to run the offered commands.

### Options

Set these environment variables for the script:

| Variable | Meaning |
| --- | --- |
| `INSTALL_BIN_DIR` | Install directory |
| `INSTALL_BASE_URL` | Where to fetch the archive and `SHA256SUMS`: `https://`, `file://`, or `http://` on localhost |

For example, to install a particular version (with `vX.Y.Z` replaced by a released tag):

```sh
curl -fsSL https://raw.githubusercontent.com/mehedibangladeshi/groovy-cli/HEAD/install.sh |
  INSTALL_BASE_URL=https://github.com/mehedibangladeshi/groovy-cli/releases/download/vX.Y.Z sh
```

## Manual download

1. From the repository's **Releases** page, download `groovy-cli-<target>.tar.gz` (`.zip` for Windows) and `SHA256SUMS`.
2. Verify, in the download directory:

   ```sh
   # Linux
   sha256sum --ignore-missing -c SHA256SUMS
   # macOS
   shasum -a 256 --ignore-missing -c SHA256SUMS
   ```

   On Windows, compare `Get-FileHash .\groovy-cli-x86_64-pc-windows-msvc.zip` with the matching line in `SHA256SUMS`.
3. Extract and move `groovy-cli` (or `groovy-cli.exe`) to a directory on `PATH`.
4. Run `groovy-cli setup` on macOS or Windows, or install the [system tools](#playback-tools) your platform needs.

The binaries are not code-signed or notarized, so macOS or Windows may warn about or block a file downloaded with a browser.

## Build with Cargo

With a current stable Rust toolchain (edition 2024, Rust 1.85 or newer):

```sh
cargo install --git https://github.com/mehedibangladeshi/groovy-cli --locked
```

This puts the binary in Cargo's bin directory (`~/.cargo/bin` by default). Set up playback tools separately, as described above.

## Using Groovy CLI

Run `groovy-cli` in a terminal (stdout must be a TTY). Press **L**, paste a link or file path and press **Enter**; **Esc** cancels. Paths typed into the player are literal: no shell quoting or `~` expansion. To play a file, link or playlist directly, pass it as an argument, e.g. `groovy-cli "my track.wav"`. Use `--` before an argument that looks like an option or subcommand.

| Key | Action |
| --- | --- |
| Space | Pause/resume; replay after the queue has finished |
| Left/right | Seek five seconds where supported |
| N / P | Next/previous queue item where available |
| S | Stop playback or cancel a load |
| Tab | Open/close the queue (when it has more than one item) |
| Up/down, Enter | With the queue open: select a track and play it |
| L | Enter a new link, file, or playlist |
| R | Recent history (see below) |
| H | Show/hide help (Esc also closes it); while it is open only H, Esc, R, M, Q and Ctrl-C act |
| M | Toggle minimal mode (remembered) |
| + (or =) / - | Raise/lower volume by 5 percentage points (remembered) |
| 0 | Mute/unmute |
| Z | Toggle shuffle for a playlist |
| O | Cycle repeat: off, all, one |
| B | Start the current item over, if seekable |
| Q / Ctrl-C | Stop playback and exit |

**R** lists the last 10 files, links and playlists that started playing, newest first; a playlist is one entry. Up/down selects, **Enter** plays the selection, **D** removes it, **X** then **Y** clears the list, and **Esc** or **R** closes it. Music keeps playing while the list is open. It is kept in the file `groovy-cli/history` in the config folder described below, readable only by you on macOS and Linux; it holds the links and file paths you opened.

The player takes the whole screen (the terminal's alternate screen) and draws from the top left; quitting brings back your previous screen and scrollback untouched. The cursor is hidden except while you type a file or link. An install you confirm runs on the normal screen, then the player returns and reports the result; the installer's full output is there after you quit. Narrow terminals shorten titles and drop the less important key hints.

Color follows your terminal's 16-color theme. Turn it off with `--no-color` or the `NO_COLOR` environment variable; `--color` overrides `NO_COLOR`. Icons and words carry the same meaning without color.

```sh
groovy-cli --no-color
```

A seekable file or link at least 10 minutes long can resume when reopened, including from Recent. Positions before 10 seconds and in the last 30 seconds aren't kept. Playlists don't resume. Press **B** to start over and clear the saved position.

`groovy-cli -h` (or `--help`) prints the usage, options and keys. `groovy-cli -v` (or `--version`) prints the app version.

The Groovy CLI logo sits above the player, with small animations: one of five startup animations is chosen at random (any key skips it), a wave while checking or loading, bouncing bars while playing (decorative; they do not follow the audio) and a short skip on errors. The logo is hidden when the terminal is too narrow or short for it. Minimal mode turns all of this off and keeps a plain spinner. **M** remembers it by creating or deleting the empty file `groovy-cli/minimal` in `$XDG_CONFIG_HOME` (absolute paths only), else `~/.config`, or in `%APPDATA%` on Windows. `--minimal` or `GROOVY_CLI_MINIMAL=1` turns it on for one run without saving the override.

On startup, Groovy CLI tries to move `minimal` and `history` from the `groovy-play` config folder into `groovy-cli`. An existing `groovy-cli` file is never replaced, even if it predates 0.2.0. The config base can be a link, but the app folders and files cannot.

## Sources and limitations

- Links are passed to mpv with its bundled extractor enabled. It invokes `yt-dlp` with audio selection `bestaudio/best`; no video is displayed.
- A link may resolve to a single item or a playlist. Playlist items advance automatically; N/P move through them.
- While a queue plays, the player shows the position (for example `3 of 12`) above the item's title. The title comes from the item's metadata, falling back to mpv's media title, then to the submitted link or file name. A previous item's title is never shown for the next one.
- The player shows a wave while loading and flat bars while buffering (a spinner for both in minimal mode), with the seconds waited. The glyphs are `▶` playing, `⏸` paused and `■` finished or stopped.
- A large playlist can take longer to extract before its first item starts. The initial link load, including playlist expansion, has a 120-second timeout; each later playlist item has 30 seconds. A timeout shows an error, and S cancels a load at any time.
- Network access, format support, authentication, and site availability depend on `yt-dlp` and the source. The CLI does not bypass paywalls, DRM, or access controls. Use media you are authorized to access.
- Unsupported schemes and malformed links are rejected. Extraction and buffering may take a few seconds; failed loads show an error in the terminal.
- Local audio files are checked before they are passed to mpv, with extraction disabled.
- Local `.m3u` files must be UTF-8, at most 64 KiB and 64 audio entries. Entries are local paths relative to the playlist; every entry is checked before playback.
- Replacing playback stops the old player. Quitting, interrupting, terminal closure, or IPC failure stops the player and its owned link-extractor process group.

## Build from a checkout

Run `cargo build --release --locked`, then set up the [playback tools](#playback-tools) for your platform using `target/release/groovy-cli` as the app. Checks:

```sh
cargo fmt --check
cargo test --offline --locked
cargo clippy --offline --locked --all-targets -- -D warnings
cargo build --release --offline --locked
```

The tests use a pseudo-terminal, a fake mpv and inert fixtures; they do not access remote media or verify audible output.

## Update

The first upgrade from 0.2.0 is a manual reinstall: run the install command above and change scripts from `groovy-play` to `groovy-cli` (and from `GROOVY_PLAY_MINIMAL` to `GROOVY_CLI_MINIMAL`). If you installed the old app with Cargo, run `cargo uninstall groovy-play` after upgrading.

For a standalone install, quit the player and run `groovy-cli update --check` to report whether a newer app release is available without installing anything. Run `groovy-cli update` to install it. The update verifies the archive against `SHA256SUMS` from the same release origin; this is not a signature. An app upgrade runs the new version's setup to pick up any changed pins. `update` also attempts to refresh private `yt-dlp` when applicable, even when the app is current. Update system tools with their own package manager or installer. To upgrade a Cargo install, rerun the Cargo install command instead.

## Troubleshooting

Run `groovy-cli doctor` for real checks of the config folder and playback tools, including locations, versions, and any failed checks. Failures explain what to check next and show the diagnostics log path. The app always keeps a small log in its config folder (`log` and `log.1`, 256 KiB total); default-mode redaction hides link details and replaces your home path with `~`. `--debug` or `GROOVY_CLI_DEBUG=1` records more detail, including full paths and link paths (query parts and passwords are still removed). Crashes are logged too.

To create a report in the current folder, run `groovy-cli doctor --report`. Nothing is uploaded; review `groovy-cli-report.txt` carefully before sending it, since redaction is best-effort. Uninstall removes the logs with the other app data.

## Uninstall

Run `groovy-cli uninstall` for a standalone install. It asks before removing the binary and its private tools and asks separately whether to remove history, minimal mode and volume settings. It leaves `PATH` and system tools alone. Remove a dedicated install directory from `PATH` yourself if you no longer need it.

For a Cargo install, use `cargo uninstall groovy-cli`. If you also want to remove private tools or settings manually, use the [tool directory](#playback-tools) and the `groovy-cli` config folder (`$XDG_CONFIG_HOME` or `~/.config` on Unix, `%APPDATA%` on Windows).
