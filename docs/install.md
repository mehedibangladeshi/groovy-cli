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
- `mpv` and `yt-dlp` are separate projects and are required for playback. If either is missing, the script shows the package manager command (Homebrew, apt, dnf, pacman, scoop or winget) and runs it only if you answer yes. On Windows without scoop, `mpv` is never installed for you: see <https://mpv.io/installation/>. Without a terminal it only prints the command. That command may ask for your `sudo` password or for elevation.
- The player makes the same offer when `mpv` (or, for a link, `yt-dlp`) is missing: it shows the command and runs it only after you press **I**, then **Y**.
- For some sites `yt-dlp` also needs a JavaScript runtime such as `deno`. The script mentions it but does not install it itself (a package manager may pull it in as a dependency).

Windows package notes: scoop's `mpv` is in the `extras` bucket (adding it needs `git`). The winget id `shinchiro.mpv` downloads from a third party and has not been verified to put `mpv` on `PATH`, so the script only prints it. The Windows commands are little tested.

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
4. Install `mpv` and `yt-dlp` and keep them on `PATH`.

The binaries are not code-signed or notarized, so macOS or Windows may warn about or block a file downloaded with a browser.

## Build with Cargo

With a current stable Rust toolchain (edition 2024, Rust 1.85 or newer):

```sh
cargo install --git https://github.com/mehedibangladeshi/groovy-cli --locked
```

This puts the binary in Cargo's bin directory (`~/.cargo/bin` by default). It does not install `mpv` or `yt-dlp`. If you installed `groovy-play` with Cargo, run `cargo uninstall groovy-play` after upgrading to remove the old binary.

## Using Groovy CLI

Run `groovy-cli` in a terminal (stdout must be a TTY). Press **L**, paste a link or file path and press **Enter**; **Esc** cancels. Paths are literal: no shell quoting or `~` expansion.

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
| Q / Ctrl-C | Stop playback and exit |

**R** lists the last 10 files, links and playlists that started playing, newest first; a playlist is one entry. Up/down selects, **Enter** plays it from the beginning, **D** removes it, **X** then **Y** clears the list, and **Esc** or **R** closes it. Music keeps playing while the list is open. It is kept in the file `groovy-cli/history` in the config folder described below, readable only by you on macOS and Linux; it holds the links and file paths you opened.

The player takes the whole screen (the terminal's alternate screen) and draws from the top left; quitting brings back your previous screen and scrollback untouched. The cursor is hidden except while you type a file or link. An install you confirm runs on the normal screen, then the player returns and reports the result; the installer's full output is there after you quit. Narrow terminals shorten titles and drop the less important key hints.

Color follows your terminal's 16-color theme. Turn it off with `--no-color` or the `NO_COLOR` environment variable; `--color` overrides `NO_COLOR`. Icons and words carry the same meaning without color.

```sh
groovy-cli --no-color
```

`groovy-cli -h` (or `--help`) prints the usage, options and keys.

The Groovy CLI logo sits above the player, with small animations: one of five startup animations is chosen at random (any key skips it), a wave while checking or loading, bouncing bars while playing (decorative; they do not follow the audio) and a short skip on errors. The logo is hidden when the terminal is too narrow or short for it. Minimal mode turns all of this off and keeps a plain spinner. **M** remembers it by creating or deleting the empty file `groovy-cli/minimal` in `$XDG_CONFIG_HOME` (absolute paths only), else `~/.config`, or in `%APPDATA%` on Windows. `--minimal` or `GROOVY_CLI_MINIMAL=1` turns it on for one run without saving the override.

On startup, Groovy CLI tries to move `minimal` and `history` from the `groovy-play` config folder into `groovy-cli`. An existing `groovy-cli` file is never replaced, even if it predates 0.2.0. The config base can be a link, but the app folders and files cannot.

## Sources and limitations

- Links are passed to mpv with its bundled extractor enabled. It invokes `yt-dlp` with audio selection `bestaudio/best`; no video is displayed.
- A link may resolve to a single item or a playlist. A video link that also names a playlist (`...watch?v=ID&list=ID`) queues the whole list and starts at the linked video. Playlist items advance automatically; N/P move through them.
- While a queue plays, the player shows the position (for example `3 of 12`) above the item's title. The title comes from the item's metadata, falling back to mpv's media title, then to the submitted link or file name. A previous item's title is never shown for the next one.
- The player shows a wave while loading and flat bars while buffering (a spinner for both in minimal mode), with the seconds waited. The glyphs are `▶` playing, `⏸` paused and `■` finished or stopped.
- A large playlist can take longer to extract before its first item starts. The initial link load, including playlist expansion, has a 120-second timeout; each later playlist item has 30 seconds. A timeout shows an error, and S cancels a load at any time.
- Network access, format support, authentication, and site availability depend on `yt-dlp` and the source. The CLI does not bypass paywalls, DRM, or access controls. Use media you are authorized to access.
- Unsupported schemes and malformed links are rejected. Extraction and buffering may take a few seconds; failed loads show an error in the terminal.
- Local audio files are checked and passed to mpv by descriptor, with extraction disabled.
- Local `.m3u` files must be UTF-8, at most 64 KiB and 64 audio entries. Entries are local paths relative to the playlist; every entry is checked before playback.
- Replacing playback stops the old player. Quitting, interrupting, terminal closure, or IPC failure stops the player and its owned link-extractor process group.

## Build from a checkout

Install `mpv` and `yt-dlp`, then run `cargo run --release --locked`. The built binary is `target/release/groovy-cli`. Checks:

```sh
cargo fmt --check
cargo test --offline --locked
cargo clippy --offline --locked --all-targets -- -D warnings
cargo build --release --offline --locked
```

The tests use a pseudo-terminal, a fake mpv and inert fixtures; they do not access remote media or verify audible output.

## Uninstall

```sh
rm ~/.local/bin/groovy-cli
```

```powershell
Remove-Item -Recurse "$env:LOCALAPPDATA\Programs\groovy-cli"
```

To remove your settings and recent history, also delete the `groovy-cli` config folder: `~/.config/groovy-cli` (or under `$XDG_CONFIG_HOME`), or `%APPDATA%\groovy-cli` on Windows.

If you added that directory to your user `PATH`, remove it again. If you used Cargo, run `cargo uninstall groovy-cli`. Remove `mpv`, `yt-dlp` and `deno` with your package manager only if nothing else needs them.
