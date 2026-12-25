# Groovy Player performance

Measured 2026-12-25 UTC (2026-12-26 local time, UTC+06) on `groovy-play` 0.2.0 at `166acc2`.

| Environment | Hardware and OS | Tools |
| --- | --- | --- |
| Native macOS arm64 | MacBookPro17,1, Apple M1, 8 logical CPUs, 16 GiB RAM; macOS 27.0.1 (26A434) | Rust/Cargo 1.100.0, mpv 0.42.0, yt-dlp 2026.12.12, Python 3.15.3 |
| Linux arm64 in Docker on the same Mac | Docker Desktop 4.96.3 (Engine 29.9.2), 8 visible CPUs, 7.75 GiB guest RAM; Debian 12, kernel 7.0.14-linuxkit | `rust:1-bookworm` (image ID `ee8a3230f035`), Rust/Cargo 1.100.1, apt mpv 0.35.1 and yt-dlp 2023.03.04, Python 3.11.2 |

## Results

Each timing, RSS and CPU cell is **median / worst** (maximum). All five runs per workload completed on each platform. Startup pools the 20 fresh launches per platform; each playback latency uses five runs.

| Platform | First frame (ms) | Ready after intro (ms) | Local to Playing (ms) | Web link to Playing (ms) |
| --- | ---: | ---: | ---: | ---: |
| macOS | 54.6 / 59.6 | 1,385.2 / 1,496.3 | 291.8 / 882.7 | 594.8 / 598.1 |
| Linux Docker | 37.3 / 44.9 | 1,310.3 / 1,488.5 | 204.4 / 221.9 | 515.6 / 534.4 |

A separate native preflight run took 659.0 ms to first frame, 1,904.8 ms to ready and 959.7 ms from local submission to Playing. It is not included in the repeated series. Cold starts were not tested under controlled conditions.

| Platform | Workload | App peak RSS (MB) | Combined peak RSS (MB) | App CPU (%) | Combined CPU (%) |
| --- | --- | ---: | ---: | ---: | ---: |
| macOS | Idle | 2.90 / 2.95 | 2.90 / 2.95 | 0.177 / 0.186 | 0.177 / 0.186 |
| macOS | Local WAV | 3.11 / 3.18 | 158.53 / 160.01 | 0.291 / 0.304 | 2.154 / 2.281 |
| macOS | Queue open | 3.19 / 3.24 | 161.69 / 169.97 | 0.331 / 0.337 | 2.138 / 2.183 |
| macOS | Public web link | 3.24 / 3.29 | 155.78 / 158.73 | 0.325 / 0.349 | 2.137 / 2.254 |
| Linux Docker | Idle | 2.38 / 2.55 | 2.38 / 2.55 | 0.200 / 0.399 | 0.200 / 0.399 |
| Linux Docker | Local WAV | 2.80 / 2.81 | 64.91 / 67.00 | 0.599 / 0.799 | 2.396 / 2.597 |
| Linux Docker | Queue open | 2.81 / 2.81 | 64.88 / 64.90 | 0.798 / 0.999 | 2.394 / 2.597 |
| Linux Docker | Public web link | 2.82 / 2.83 | 65.21 / 67.33 | 0.599 / 0.799 | 1.598 / 1.798 |

**The 100 MB combined peak memory target was exceeded on macOS** in all three playback workloads, reaching 169.97 MB with the queue open (1 MB = 1,000,000 bytes). The highest Linux sample was 67.33 MB. These short, silent runs are not a five-minute memory test with normal audio output.

| Platform | Release binary (bytes) | Install archive (bytes) |
| --- | ---: | ---: |
| macOS arm64 | 1,189,664 | 486,084 |
| Linux arm64 | 1,309,536 | 519,597 |

## Method

- Ran the existing native `target/release/groovy-play`; on Linux used `docker run --rm --init` and built with `cargo build --release --locked` after installing mpv, Python 3, procps and yt-dlp. The host checkout was mounted read-only. Both suites ran on the same host with some overlap; neither host load nor caches were controlled.
- Launched a fresh app on a 100×40 pseudo-terminal (PTY) for each run, with temporary HOME/XDG directories, normal mode and no color. Startup is wall time from just before spawning to the first complete synchronized frame, and to the first complete frame with the idle tagline (intro finished, no key pressed to skip it). This measures PTY output, not terminal-emulator rendering.
- Used a PATH-first mpv wrapper that executed real mpv with `--ao=null`. The local file was a generated 40-second, 48 kHz, mono 16-bit PCM WAV of zeros. Queue open used a two-item M3U of the same WAV under two filenames, with Tab opening the queue while the first item played. The web workload used a public web link to a 10-second synthesized tone served directly over HTTPS. yt-dlp was available on both systems, but the instrumented PATH recorded no extractor launch for this link. Extractor-backed playback was not measured.
- Playback latency is from submitting the path or link with Enter to the first complete `▶ Playing` frame, not to first audible output. CPU was measured over five seconds of steady idle (after the intro), playback (after the Playing frame), or visible open queue. It is CPU-time delta divided by wall time, with 100% representing one logical CPU, using macOS `proc_pid_rusage` (Mach ticks converted with `mach_timebase_info` and checked against `getrusage`) or Linux `/proc/<pid>/stat`. Linux ticks are coarse at these low utilizations; a displayed zero means no tick was observed, not that the workload was free.
- RSS is the maximum observed in each run for the app alone and for the app plus all mpv/other descendants in a **single** `ps` snapshot. Local and web RSS include submission and loading as well as five seconds of playback; idle and queue RSS cover the five-second steady windows only. Snapshots were scheduled 50 ms apart plus collection overhead. Summed RSS may count shared pages more than once and miss brief spikes or descendants between samples; it excludes the PTY harness, the user's other player and the OS.
- Install archive sizes are for locally built `.tar.gz` packages containing `groovy-play`, `LICENSE` and `README.md`, as in the Unix release workflow. These are not downloaded release artifacts. Sizes are exact bytes for the tested builds.
