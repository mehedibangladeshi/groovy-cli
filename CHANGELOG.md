# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [0.4.0] - 2026-12-28

### Added

- Always-on, bounded diagnostic logging; `--debug` adds detail, and `doctor` now performs real readiness checks. Use `doctor --report` to write a local report; review it before sharing because redaction is best-effort.
- Playback failures now show the reason reported by `mpv` or `yt-dlp` and where the log is; crashes are logged too.

## [0.3.0] - 2026-12-26

### Changed

- **Breaking:** the command and release archives are named `groovy-cli` again.
  Reinstall to upgrade from `groovy-play` 0.2.0 and update your scripts.
  Use `GROOVY_CLI_MINIMAL` instead of `GROOVY_PLAY_MINIMAL`.

### Added

- `setup` installs verified private playback tools on macOS and Windows;
  Linux and older macOS use system `mpv`. Use `--system-tools` to opt out
  of private tools for playback, or `doctor` to see what's available.
- Standalone `update` verifies the app archive against release checksums;
  `update --check` checks without installing, and `uninstall` can also
  remove private tools and optionally remove settings and history.
- Open a file, link or playlist directly from the command line; use `-v`
  to print the version.
- Remembered volume, mute, playlist shuffle and repeat. Long seekable
  files and links can resume where you left off; **B** starts over.

### Known limitations

- On Linux, distribution `yt-dlp` packages can be too old to play links;
  install the latest yt-dlp release.

## [0.2.0] - 2026-12-26

### Added

- Recent history of the last ten items.
- Five random startup animations and the Groovy Player logo.
- Performance measurements (startup, memory, CPU, size) in the documentation.

### Changed

- **Breaking:** renamed to Groovy Player. The command is now `groovy-play` and
  `GROOVY_MINIMAL` is `GROOVY_PLAY_MINIMAL`; reinstall and update your scripts.
- Saved history and minimal mode moved to the new folder.
- The interface runs full screen and shows the cursor only for input.

### Fixed

- Queue view flickering.
- Titles are measured by display width, so long lines no longer wrap.

## [0.1.0] - 2026-12-25

### Added

- Terminal audio player (`groovy-cli`) for web links, local audio files and
  `.m3u` playlists.

[0.4.0]: https://github.com/mehedibangladeshi/groovy-cli/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/mehedibangladeshi/groovy-cli/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/mehedibangladeshi/groovy-cli/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/mehedibangladeshi/groovy-cli/releases/tag/v0.1.0
