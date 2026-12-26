# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [0.3.0] - Unreleased

### Changed

- **Breaking:** the command and release archives are named `groovy-cli` again
  (were `groovy-play`). Reinstall and update your scripts.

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

[0.3.0]: https://github.com/mehedibangladeshi/groovy-cli/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/mehedibangladeshi/groovy-cli/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/mehedibangladeshi/groovy-cli/releases/tag/v0.1.0
