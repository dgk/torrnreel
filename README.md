# TorrNReel

**Find the moment, trim it to the frame, and share an MP4 — without downloading the whole torrent.**

![Platform](https://img.shields.io/badge/platform-Windows%20x86__64-0284C7?style=flat-square)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-DEA584?style=flat-square)
![FFmpeg](https://img.shields.io/badge/FFmpeg-static%20LGPL%20stack-4ADE80?style=flat-square)
![License](https://img.shields.io/badge/license-MIT-8B95A5?style=flat-square)

[Features](#features) · [Quick Start](#quick-start) · [Shortcuts](#keyboard-shortcuts) · [FAQ](#faq--current-scope) · [Architecture](#architecture--tech-stack) · [Build](#building-from-source-windows)

![TorrNReel clipping workspace](assets/screenshot.png)

---

Stop downloading 20 GB just to grab a 12-second clip.

**TorrNReel** combines a torrent engine, subtitle search, and a frame-accurate video clipper inside a single standalone desktop app. Paste a `magnet:` link or drop a `.torrent` file, search for a quote (or click anywhere on the timeline), pull down only the seconds you need, trim with frame precision, and copy a ready-to-share `.mp4` straight to your clipboard.

## Traditional Workflow vs. TorrNReel

| | Traditional workflow | TorrNReel |
| :--- | :--- | :--- |
| **Waiting** | Download the entire movie before cutting anything | Fetch only the small fragment around your moment |
| **Finding quotes** | Scrub blindly through hours of video | Search torrent subtitles in full (`.srt`, `.ass`, `.ssa`) and jump straight to the timestamp |
| **Cutting** | Export to a separate editor or wrestle with `ffmpeg` flags | Built-in zoomable NLE timeline with draggable `In`/`Out` handles and frame stepping |
| **Sharing** | Re-encode, hunt for the output file, drag into chat | Hardware-accelerated H.264 + AAC export and one-click **`Copy MP4`** to the OS clipboard |
| **Setup** | Torrent client + player + editor + FFmpeg binaries | One portable `.exe` with zero external DLLs |

## Features

### Find Moments in Seconds
- **Full subtitle search:** automatically prioritizes and downloads `.srt`, `.ass`, and `.ssa` files inside the torrent while keeping video strictly on demand. Supports UTF-8, UTF-16, and Windows-1251 auto-detection, ASS tag stripping, and embedded text subtitle tracks from already-downloaded segments.
- **Smart file matching:** automatically pairs multi-file episodes with matching subtitle tracks, with manual switching whenever you need it.
- **Subtitle-free navigation:** click any spot on the full movie timeline to grab a default window, or drag a range to fetch it directly.
- **Follow mode & multi-select:** keep the active cue centered during playback, or check multiple search matches to fetch them all in parallel.

### Smart Selective Chunk Downloading
- **Parallel segment downloads:** grab multiple non-adjacent scenes at once without a queue. Active downloads appear in a compact popover with progress bars and individual **Stop** controls.
- **Expand & auto-merge:** extend any downloaded segment left (`-30s`) or right (`+30s`) with one click. Adjacent or overlapping chunks automatically merge into a single seamless local `.mkv` segment.
- **Optional full download:** switch any file to **Download Full Video** whenever you want the whole movie. Temporary segments are cleaned up automatically once it hits 100%.
- **Persistent workspace:** downloaded torrent pieces, local segments, and clip markers survive restarts. Re-adding a torrent deduplicates automatically by `info_hash`.

### Frame-Accurate NLE Clipping
- **Dark studio workspace:** built on a crisp NLE graphite theme (`Library` → `Files` → `Player`, auto-skipping the file list for single-video torrents).
- **Zoomable local timeline:** scroll to zoom down to a 2-second window, pan, click **Fit** or **Zoom to Clip**, and drag `In`/`Out` handles with live frame preview.
- **Frame-level precision:** step backward or forward one frame at a time on either the playhead or the `In`/`Out` markers, or click any timecode to type an exact value (`HH:MM:SS.mmm`).
- **One-click dialogue cuts:** mark clips directly from subtitle cards with **`Set In`**, **`Set Out`**, or **`Clip`** (with configurable padding before/after the line) — combine cue 1 and cue 3 effortlessly.
- **Clip preview & audio tracks:** loop playback strictly between `In` and `Out` (`Shift+Space`) and switch between audio tracks right from the player.

### Ready-to-Share MP4 Export & Clipboard Copy
- **Fast, compatible MP4s:** exports H.264 + AAC (192 kbps) with `movflags=+faststart` for instant playback in browsers and messengers. Uses hardware encoding (`h264_mf` on Windows, `h264_videotoolbox` on macOS) with automatic fallback to `libopenh264`.
- **One-click `Copy MP4`:** places the actual `.mp4` file onto your OS clipboard (`CF_HDROP` on Windows; `POSIX file` on macOS) so you can paste straight into Telegram, Discord, Slack, or Explorer. If a clip has not been exported to disk yet, it renders seamlessly into a local clipboard cache.
- **Non-destructive tracking:** tweak markers or audio tracks without deleting earlier exports. Saved clips display clear status badges (`Exported`, `Outdated MP4`, `Copied`, `File missing`, `Markers`).

### Thoughtful Desktop UX
- **Zero-dependency Windows binary:** compiled into a single standalone `.exe` with statically linked FFmpeg.
- **Bilingual UI:** switch instantly between **English** and **Русский** in Settings.
- **Font options:** bundled `Inter` + `JetBrains Mono` (full Latin + Cyrillic), OS system fonts, or `OpenDyslexic`.
- **Drag & drop:** drop a `.torrent` file straight onto the library window to open it.

## Quick Start

1. Download the latest `torrnreel-<version>-windows-x86_64.exe` from the [Releases](../../releases) page and run it — no installer required.
2. Paste a `magnet:` URI or drag and drop a `.torrent` file into the library.
3. Search for a line in the **Subtitles** panel, or click/drag a range on the full movie timeline.
4. Set `In` and `Out` markers (via the timeline handles, subtitle buttons, or hotkeys), then preview with `Shift+Space`.
5. Click **`Copy MP4`** to paste the clip right into a chat, or **`Export MP4`** to save it to your clips folder.

## Keyboard Shortcuts

Active in the player whenever a segment is loaded and a text field is not focused:

| Shortcut | Action |
| :--- | :--- |
| `Space` | Play / Pause |
| `Shift + Space` | Preview clip (`In` → `Out`, respects Loop toggle) |
| `I` | Set `In` marker at playhead |
| `O` | Set `Out` marker at playhead |
| `[` / `]` | Jump playhead to `In` / `Out` |
| `←` / `→` | Step `-1` / `+1` frame |
| `Shift + ←` / `Shift + →` | Seek `-1s` / `+1s` |
| Mouse wheel *(on local timeline)* | Zoom timeline around cursor |

## FAQ & Current Scope

**Does it work when a torrent has no subtitle files?**  
Yes. You can click or drag anywhere on the full movie timeline to download fragments directly. Embedded text subtitles are also detected automatically once the covering segments have been downloaded.

**Can I load my own `.srt` file from disk or OpenSubtitles?**  
Not yet — v1 intentionally reads subtitles only from the torrent itself (external `.srt`/`.ass`/`.ssa` files and embedded text tracks inside downloaded ranges).

**Can it burn in subtitles or export GIF / WebM?**  
Not in v1. TorrNReel focuses on clean, fast H.264 + AAC `.mp4` clips.

**Which platforms have prebuilt releases?**  
Prebuilt release binaries are currently published for **Windows `x86_64`** via GitHub Actions. The codebase includes macOS-compatible encoder and clipboard paths, though macOS CI artifacts are not packaged yet.

## Architecture & Tech Stack

**Stack:** Rust (edition 2024) · `eframe` / `egui` · `librqbit` · `axum` · `ffmpeg-the-third` (static) · `rodio` · `tokio` · `serde` · `chardetng`

```mermaid
flowchart TD
    subgraph UI["ui (eframe / egui)"]
        direction LR
        LV["LibraryView"] --> FV["FilesView"] --> PV["PlayerView"]
        I18N["i18n (EN / RU)"]
    end

    UI -->|"commands / state snapshots"| PS["project_store<br/>atomic JSON & clipboard_cache"]
    UI --> SI["subtitle_index<br/>.srt / .ass / .ssa parser & search"]
    UI --> CE["clip_exporter<br/>H.264 + AAC MP4 (+faststart)"]
    UI --> CB["clipboard<br/>CF_HDROP / POSIX file"]

    PS --> TE["torrent_engine<br/>librqbit + axum HTTP Range"]
    SI --> CC["chunk_cache<br/>probe, extract & merge .mkv"]
    TE <-->|"HTTP Range"| CC
    CC --> CE
    CC --> MP["media_player<br/>FFmpeg + rodio A/V sync"]
```

| Module | Responsibility |
| :--- | :--- |
| `src/torrent_engine.rs` | `librqbit` session, piece prioritization (subtitles first, video on demand), embedded `axum` HTTP Range server, full-download control |
| `src/subtitle_index.rs` | `.srt`/`.ass`/`.ssa` parsing, automatic charset detection, video/subtitle matching, substring search |
| `src/chunk_cache.rs` | Container probing, parallel packet-copy extraction into local `.mkv` segments, overlap reconciliation and merging |
| `src/media_player.rs` | Local-only decoding with `swscale`/`swresample`, audio-clocked A/V sync via `rodio`, frame-accurate stepping |
| `src/clip_exporter.rs` | LGPL H.264 (`h264_mf` / `h264_videotoolbox` / `libopenh264`) + AAC `.mp4` encoding with `+faststart` |
| `src/clipboard.rs` | OS clipboard file reference copy (`CF_HDROP` on Windows, `osascript` `POSIX file` on macOS) |
| `src/project_store.rs` | Atomic persistence for `library.json`, `settings.json`, per-torrent `state.json`, and `clipboard_cache/` |
| `src/ui/` | NLE theme, bundled/system/OpenDyslexic fonts, strongly typed `EN`/`RU` localization, and the 3-level workspace |

## Building from Source (Windows)

### Prerequisites

- [Rust](https://rustup.rs/) (stable, `x86_64-pc-windows-msvc`)
- [vcpkg](https://github.com/microsoft/vcpkg) with static FFmpeg (`x64-windows-static-md`)

```powershell
# Install FFmpeg via vcpkg
vcpkg install ffmpeg:x64-windows-static-md

# Set environment variables
$env:VCPKG_ROOT = "C:\vcpkg"
$env:VCPKGRS_DYNAMIC = "0"

# Build release binary
cargo build --release
```

The compiled executable will be at `target\release\torrnreel.exe`.

## Releases & CI

Windows `x86_64` builds are produced via the manual GitHub Actions workflow [`Build Windows EXE (CalVer)`](.github/workflows/build-windows.yml):

- **Versioning:** CalVer (`YYYY.MM.N.N`), where the 4th segment is used for hotfix/patch releases.
- **Artifacts:** uploads `torrnreel-<version>-windows-x86_64.exe` and publishes a GitHub Release tagged `v<version>`.
- **Build caching:** caches both Cargo dependencies and vcpkg's release-only static FFmpeg build (`x64-windows-static-md`).

## License

Licensed under the [MIT License](LICENSE).

> **Note:** TorrNReel does not host, index, or distribute any media content. Users are responsible for ensuring they have the rights to access and share content handled with the application.
