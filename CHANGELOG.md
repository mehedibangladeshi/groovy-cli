# Groovy CLI performance

Measured 2026-12-26 on `groovy-cli` 0.3.0, using release binaries from the current build.

| Environment | Hardware and OS | Tools |
| --- | --- | --- |
| Native macOS arm64 | MacBookPro17,1, Apple M1, 8 logical CPUs, 16 GiB RAM; macOS 27.0.1 (26A434) | Rust 1.100.0; private mpv 0.42.0, yt-dlp 2026.12.12, Deno 2.9.10; Python 3.15.3 |
| Linux arm64 in Docker on the same Mac | Docker Engine 29.9.2, 8 visible CPUs, 7.75 GiB guest RAM; Debian 12, kernel 7.0.14-linuxkit | `rust:1-bookworm` (image `ee8a3230f035`), Rust 1.100.1; apt mpv 0.35.1 and yt-dlp 2023.03.04; Python 3.11.2 |

## Results

All timings, peak RSS and CPU are **median / worst** (maximum). Startup pools the 20 launches from the idle, local, queue and extractor trials on each platform, including launches where extraction later failed. The separate direct-link trials do not contribute to startup. Playback results use five completed runs per measured workload.

| Platform | First frame (ms) | Ready after intro (ms) | Local to Playing (ms) | Direct HTTPS to Playing (ms) | Extractor link to Playing (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| macOS | 48.2 / 55.4 | 1,339.6 / 1,490.4 | 371.5 / 517.8 | 2,473.8 / 4,666.2 | 5,622.1 / 7,569.6 |
| Linux Docker | 35.9 / 44.9 | 1,368.4 / 1,480.5 | 190.9 / 201.8 | 7,723.6 / 12,137.0 | — |

| Platform | Workload | App peak RSS (MB) | Combined peak RSS (MB) | App CPU (%) | Combined CPU (%) |
| --- | --- | ---: | ---: | ---: | ---: |
| macOS | Idle | 2.88 / 2.93 | 2.88 / 2.93 | 0.172 / 0.191 | 0.172 / 0.191 |
| macOS | Local WAV | 3.23 / 3.26 | 166.92 / 174.57 | 0.271 / 0.282 | 1.997 / 2.107 |
| macOS | Queue open | 3.31 / 3.36 | 167.99 / 178.03 | 0.311 / 0.335 | 2.080 / 2.219 |
| macOS | Direct HTTPS | 3.36 / 3.36 | 182.01 / 186.66 | 0.286 / 0.300 | 2.317 / 2.410 |
| macOS | Extractor link | 3.36 / 3.44 | 207.34 / 208.09 | 0.301 / 0.312 | 2.410 / 2.573 |
| Linux Docker | Idle | 2.52 / 2.72 | 2.52 / 2.72 | 0.399 / 0.400 | 0.399 / 0.400 |
| Linux Docker | Local WAV | 2.93 / 2.94 | 64.96 / 65.06 | 0.798 / 1.398 | 2.595 / 3.596 |
| Linux Docker | Queue open | 2.92 / 2.94 | 65.01 / 65.04 | 0.799 / 0.998 | 2.197 / 2.597 |
| Linux Docker | Direct HTTPS | 2.96 / 2.96 | 68.85 / 68.98 | 0.599 / 0.798 | 2.198 / 3.191 |
| Linux Docker | Extractor link | — | — | — | — |

The macOS local playback runs exceeded the 100 MB combined peak memory target, reaching 174.57 MB; extractor-backed playback reached 208.09 MB. Linux peaked at 68.98 MB in successful runs. The same extractor link was attempted on Linux with the system yt-dlp, but all five attempts failed before Playing, so there is no extractor timing or steady-state measurement there. A follow-up check found the old distribution yt-dlp (2023.03.04) to be the cause: the latest official release reached Playing with the same mpv and app. The network timings are for this source and connection, not a like-for-like comparison with the previous release's web sample.

## Install size and setup time

| Platform | Release binary (bytes) | Local install archive (bytes) |
| --- | ---: | ---: |
| macOS arm64 | 1,373,136 | 562,680 |
| Linux arm64 | 1,477,720 | 583,522 |

| Private tool on macOS arm64 | Download (bytes) | Installed file content (bytes) |
| --- | ---: | ---: |
| mpv 0.42.0 | 48,835,385 | 115,316,764 |
| yt-dlp 2026.12.12 | 55,660,414 | 136,113,369 |
| Deno 2.9.10 | 39,611,127 | 83,946,992 |
| Total | 144,106,926 | 335,377,125 |

Fresh macOS `groovy-cli setup` took **97.1 s** on the first run and **66.1 s** on the second, through download, verification, extraction and yt-dlp warm-up. In the second run, the three download processes together took about **50.3 s** (sampled at roughly 100 ms intervals). Setup figures depend on the connection. Installed sizes are logical file bytes, not filesystem allocation or temporary space needed during setup. Linux `setup` took about 1 ms and downloaded nothing; Linux uses system tools. Intel Mac and Windows sizes and timings were not measured.

## Method

- Used native `target/release/groovy-cli`; built Linux with `cargo build --release --locked` in an arm64 container with the checkout mounted read-only. The Unix install archives were assembled locally from each release binary, `LICENSE` and `README.md`; they are not downloaded release artifacts.
- Started each trial in a fresh 100×40 pseudo-terminal with temporary HOME/XDG directories, normal mode and no color. Startup is measured from process spawn to the first complete synchronized frame and to the first complete idle frame after the intro. These are PTY output times, not terminal-emulator rendering times.
- Installed the private macOS tools with `setup` under a temporary data directory. A wrapper at the resolved mpv path added `--ao=null` and ran the installed executable; a thin wrapper logged yt-dlp invocations. The Linux run used the same instrumentation with system tools on `PATH`. The local workload was a generated 40-second, 48 kHz, mono 16-bit PCM WAV of zeros. The queue used a two-entry M3U with two filenames for that WAV; Tab opened it during playback. Web trials used public-domain spoken audio, once as a direct HTTPS MP3 and once via an extractor-backed page. No extractor ran for the direct link; each successful extractor trial invoked private yt-dlp.
- Playback latency is from pressing Enter to the first complete `▶ Playing` frame, not first audible output. CPU measures five seconds of steady idle, playback or visible queue: CPU-time delta divided by wall time, where 100% is one logical CPU. The harness used macOS `proc_pid_rusage` with Mach timebase conversion or Linux `/proc/<pid>/stat`; Linux ticks are coarse at low utilization.
- Peak RSS is the largest single sampled `ps` snapshot for the app alone and for the app plus descendants. Local and web peaks include loading and playback; queue and idle peaks cover the steady window only. Samples were scheduled 50 ms apart plus collection overhead. Summed RSS can double-count shared pages or miss short spikes. Some workloads overlapped, and host load and caches were not controlled. Controlled cold starts, audible output and five-minute memory usage were not measured.
