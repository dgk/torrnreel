# TorrNReel v1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `TorrNReel` (`torrnreel`), a cross-platform (Windows, macOS) Rust desktop app for searching torrent movie moments via subtitles or timeline, downloading sparse video chunks in parallel (or full video on demand), frame-accurate clip marking, and exporting `.mp4` clips using a single statically-linked executable.

**Architecture:** Five isolated core modules (`project_store`, `subtitle_index`, `torrent_engine`, `chunk_cache`, `media_player`, `clip_exporter` — organized cleanly around domain responsibilities) run all network, disk, decoding, and encoding work on `tokio` tasks and dedicated worker threads, communicating with a reactive 3-level `eframe`/`egui` UI (`LibraryView` → `FilesView` → `PlayerView`) via message channels and `egui::Context::request_repaint()`.

**Tech Stack:** Rust (`edition = "2024"` / `1.99+`), `eframe = "0.38.0"`, `librqbit = { version = "9.1.0", features = ["http-api"] }`, `ffmpeg-the-third = { version = "6.0.0+ffmpeg-9.0", features = ["static"] }`, `rodio = "0.23.0"`, `rfd = "0.18.0"`, `tokio`, `tokio-util`, `serde`, `serde_json`, `directories`, `encoding_rs`, `chardetng`, `axum`, `anyhow`, `thiserror`, `tracing`.

**Spec:** [docs/superpowers/specs/2026-12-13-torrnreel-design.md](file:///D:/wrk/torrnreel/docs/superpowers/specs/2026-12-13-torrnreel-design.md)

## Global Constraints

- **Crate & platforms:** Crate name `torrnreel`; targets Windows and macOS.
- **Static single binary:** Link FFmpeg statically (`ffmpeg-the-third` with `static` feature; Windows `vcpkg` triplet `x64-windows-static-md` + `ffmpeg[openh264]`; macOS static FFmpeg + system frameworks) so end users install nothing extra.
- **LGPL H.264 export + auto-bitrate:** `clip_exporter` uses `h264_mf` (Windows) / `h264_videotoolbox` (macOS) with `libopenh264` fallback; picks first encoder-supported pixel format from `NV12` / `YUV420P`; enforces even frame dimensions; computes video bitrate automatically from resolution and FPS; encodes audio as `aac` and writes `.mp4` with `movflags=+faststart`.
- **On-demand torrent downloading:** By default download only `.srt`/`.ass`/`.ssa` files automatically; keep video files strictly on-demand via HTTP `Range` (`206 Partial Content`) unless the user activates **Download Full Video**.
- **Local `.torrent` copy:** Copy local `.torrent` files on add to `<app_data>/torrents/<info_hash>/source.torrent`.
- **InfoHash deduplication:** Adding a `magnet:` or `.torrent` whose `info_hash` is already in `library.json` opens the existing entry without duplicating it.
- **Parallel chunk downloads without queue:** Subtitle multi-select (**Download Selected**), global timeline click (`[max(0, t-15s), min(dur, t+30s)]`, configurable default 45s), and global timeline drag-select `[start_ms..end_ms]` launch parallel `fetch` tasks immediately with per-task `CancellationToken`, progress, and individual Stop button.
- **English UI:** All user-facing UI strings, buttons, labels, tooltips, and error banners in `LibraryView`, `FilesView`, `PlayerView`, and `Settings` MUST be in English.
- **No auto-switch on 2nd+ parallel segment:** Completing a second/subsequent parallel chunk does NOT switch the player away from an already open segment; only an empty player opens the first ready segment, or a single-click fetch opens if the user hasn't opened another segment while waiting, or an active segment seamlessly reloads when itself expanded/merged.
- **Full-video download cleanup rule:** Keep `.mkv` segments in `segments/` while full download is `< 100%`; only upon reaching `100%`, treat the completed file in `torrent_data/` as `[0..duration_ms]` (`segment_start_ms = 0`) and delete the older `.mkv` files in `segments/` for that video file.
- **Atomic JSON persistence:** Write `library.json` and `state.json` via `*.tmp` + `sync_all()` + `rename`; clean orphaned `*.tmp.mkv` on startup while preserving `librqbit` `pieces`, ready segments, full-download status, and clips.
- **3-level navigation:** Level 1 (`LibraryView`) → Level 2 (`FilesView`, auto-skipped when exactly 1 video file) → Level 3 (`PlayerView`, `Back` returns to Level 2 if ≥2 videos else Level 1).
- **Encoding & subtitles:** Auto-detect UTF-8 / UTF-16 / Windows-1251 for `.srt`/`.ass`/`.ssa`, strip ASS `{...}` tags, case-insensitive substring search.

---

## File Structure

- `Cargo.toml` — Dependencies, `[package]`, features (`ffmpeg-the-third` static, `librqbit` `http-api`, `eframe`, `rodio`, `rfd`, etc.).
- `.gitignore` — Ignore `target/`, `.worktrees/`, `.superpowers/`, `*.tmp`.
- `src/lib.rs` — Public module exports (`model`, `project_store`, `subtitle_index`, `torrent_engine`, `chunk_cache`, `media_player`, `clip_exporter`, `app`, `ui`).
- `src/main.rs` — Initializes tracing, `ffmpeg_the_third::init()`, `tokio` runtime, `project_store`, and starts `eframe::run_native`.
- `src/model.rs` — Core domain structs (`TorrentEntry`, `TorrentSource`, `VideoFileState`, `VideoProbe`, `AudioTrack`, `SegmentRecord`, `ClipRecord`, `AppSettings`, `TorrentFileInfo`, `FileKind`, `ActiveDownloadTask`, `DownloadStatus`).
- `src/project_store.rs` — `ProjectStore` managing `<app_data>` (`directories::ProjectDirs`), `library.json`, per-torrent `state.json`, `source.torrent`, `segments/` and `clips/` paths, atomic writes, orphaned `.tmp.mkv` cleanup, cache size calculation, and cache deletion.
- `src/subtitle_index.rs` — Subtitle decoding (`encoding_rs` + `chardetng`), `.srt` & `.ass`/`.ssa` parsers, ASS tag stripping, video↔subtitle stem matcher, and case-insensitive substring search.
- `src/chunk_cache.rs` — Pure interval math & segment reconciliation (`merge_intervals`, `is_covered`, `global_to_local_ms`, `local_to_global_ms`), FFmpeg `probe_video`, `fetch_range_to_mkv`, `expand_segment`, `reconcile_completed_segment`, and full-file completion cleanup.
- `src/torrent_engine.rs` — `librqbit::Session` wrapper, `axum` local HTTP `Range` server using `librqbit`'s `Api` / `ManagedTorrent` stream, `info_hash` extraction, file classification, subtitle-only default `only_files`, `start_full_download` / `stop_full_download`, and parallel chunk download task coordinator.
- `src/media_player.rs` — Dedicated thread decoding local `.mkv` or full file via `ffmpeg-the-third`, `swscale` RGBA conversion, `swresample` + `rodio::Sink` audio, A/V master clock, `Play`/`Pause`/`SeekGlobal`/`StepFrame`/`SetAudioTrack`/`SetVolume`, seamless active-segment reload.
- `src/clip_exporter.rs` — LGPL H.264 encoder selector (`h264_mf`/`h264_videotoolbox`/`libopenh264`), pixel format + even dimensions handling, auto-bitrate calculation, AAC + `movflags=+faststart` `.mp4` writer, progress reporting.
- `src/app.rs` — `TorrNReelApp` (`eframe::App` implementation), command/event channels between UI and `tokio` backend, active download registry, player bridge, settings dialog state.
- `src/ui/mod.rs` — Shared UI helpers (`format_ms`, error banner, settings modal).
- `src/ui/library_view.rs` — Level 1 UI (magnet input, `.torrent` picker, add/open, torrent table/cards, delete + cache toggle).
- `src/ui/files_view.rs` — Level 2 UI (video file list, probe duration, segment/clip counts, "Download Full" / "Stop" + progress).
- `src/ui/player_view.rs` — Level 3 UI (top bar with full download + active chunk downloads & individual stop, left subtitle panel with search & checkboxes & "Download Selected", center player + controls + global timeline with click & drag-select + local timeline with `-30s`/`+30s`/scrubber/Start-End/`◀ Frame`/`Frame ▶`/`Set In [`/`Set Out ]`, clips/export panel).
- `tests/media_pipeline.rs` — Synthetic 2-audio-track `.mkv` generator + integration tests for `probe_video`, `fetch_range_to_mkv`, `expand_segment`, `media_player` `StepFrame`, and `clip_exporter`.

---

### Task 1: Build Toolchain, Project Scaffolding, and Static FFmpeg Smoke Test

**Files:**
- Create: `.gitignore`
- Create: `Cargo.toml`
- Create: `src/lib.rs`
- Create: `src/main.rs`

**Interfaces:**
- Consumes: Windows build tools (`LLVM.LLVM` via `winget`, `vcpkg` at `C:\vcpkg` with `ffmpeg[openh264]:x64-windows-static-md`).
- Produces: Compiling `torrnreel` Rust crate with statically linked `ffmpeg-the-third` and passing `cargo test` smoke test.

- [ ] **Step 1: Verify/install Windows build prerequisites (`LLVM` and `vcpkg` with `ffmpeg[openh264]:x64-windows-static-md`)**

Run in PowerShell:
```powershell
if (-not (Test-Path "C:\Program Files\LLVM\bin\libclang.dll")) {
    winget install --id LLVM.LLVM -e --accept-package-agreements --accept-source-agreements
}
if (-not (Test-Path "C:\vcpkg\vcpkg.exe")) {
    git clone https://github.com/microsoft/vcpkg.git C:\vcpkg
    & C:\vcpkg\bootstrap-vcpkg.bat -disableMetrics
}
& C:\vcpkg\vcpkg.exe install "ffmpeg[openh264]:x64-windows-static-md"
```
Expected: `C:\Program Files\LLVM\bin\libclang.dll` exists and `vcpkg install ffmpeg[openh264]:x64-windows-static-md` completes with exit code 0.

- [ ] **Step 2: Create `.gitignore` and `Cargo.toml`**

Create `.gitignore`:
```gitignore
/target/
/.worktrees/
/.superpowers/
*.tmp
*.tmp.mkv
```

Create `Cargo.toml`:
```toml
[package]
name = "torrnreel"
version = "0.1.0"
edition = "2024"

[dependencies]
anyhow = "1"
axum = "0.8"
chardetng = "1.0.0"
chrono = { version = "0.4", features = ["serde"] }
directories = "6"
eframe = "0.38.0"
encoding_rs = "0.8.44"
ffmpeg-the-third = { version = "6.0.0+ffmpeg-9.0", features = ["static"] }
futures = "0.3"
librqbit = { version = "9.1.0", features = ["http-api"] }
rfd = "0.18.0"
rodio = "0.23.0"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "2"
tokio = { version = "1", features = ["full"] }
tokio-util = "0.7"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter"] }
urlencoding = "2"
uuid = { version = "1", features = ["v4", "serde"] }

[dev-dependencies]
tempfile = "3"
```

- [ ] **Step 3: Write failing smoke test and minimal `src/lib.rs` / `src/main.rs`**

Create `src/lib.rs`:
```rust
pub fn init_media() -> Result<(), ffmpeg_the_third::Error> {
    ffmpeg_the_third::init()
}

#[cfg(test)]
mod tests {
    #[test]
    fn ffmpeg_initializes_and_has_lgpl_encoders() {
        super::init_media().expect("ffmpeg init should succeed");
        let has_openh264 = ffmpeg_the_third::codec::encoder::find_by_name("libopenh264").is_some();
        let has_mf = ffmpeg_the_third::codec::encoder::find_by_name("h264_mf").is_some();
        let has_vt = ffmpeg_the_third::codec::encoder::find_by_name("h264_videotoolbox").is_some();
        assert!(
            has_openh264 || has_mf || has_vt,
            "at least one LGPL H.264 encoder must be linked"
        );
    }
}
```

Create `src/main.rs`:
```rust
fn main() -> anyhow::Result<()> {
    torrnreel::init_media()?;
    println!("TorrNReel initialized");
    Ok(())
}
```

- [ ] **Step 4: Run `cargo test` with vcpkg environment variables to verify static linkage**

Run:
```powershell
$env:VCPKG_ROOT = "C:\vcpkg"
$env:VCPKG_DEFAULT_TRIPLET = "x64-windows-static-md"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo test --lib
```
Expected: `test tests::ffmpeg_initializes_and_has_lgpl_encoders ... ok` (1 passed, 0 failed, no warnings).
*(If `ffmpeg-sys-the-third` needs `FFMPEG_DIR` or `PKG_CONFIG_PATH` or `VCPKGRS_DISABLE` adjustment on this vcpkg FFmpeg version, resolve and verify `cargo test --lib` passes cleanly.)*

- [ ] **Step 5: Commit Task 1**

```powershell
git add .gitignore Cargo.toml Cargo.lock src/lib.rs src/main.rs
git commit -m "chore: scaffold torrnreel crate with static ffmpeg-the-third"
```

---

### Task 2: Domain Models (`src/model.rs`) & Persistent Store (`src/project_store.rs`)

**Files:**
- Create: `src/model.rs`
- Create: `src/project_store.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Consumes: `serde`, `serde_json`, `directories`, `chrono`, `uuid`, `thiserror`.
- Produces:
  - `model::{TorrentEntry, TorrentSource, VideoFileState, VideoProbe, AudioTrack, SegmentRecord, ClipRecord, AppSettings, TorrentState, FileKind, TorrentFileInfo, ActiveDownloadTask, DownloadKind, DownloadStatus}`
  - `project_store::ProjectStore::{new, with_root, settings, update_settings, load_library, upsert_torrent_entry, find_torrent_by_hash, remove_torrent, copy_torrent_file, torrent_dir, torrent_data_dir, segments_dir, clips_dir, load_torrent_state, save_torrent_state, cleanup_orphaned_tmp_segments, compute_torrent_cache_bytes}`

- [ ] **Step 1: Write failing tests for `ProjectStore` in `src/project_store.rs`**

Define `src/model.rs` first with all shared serializable types:
```rust
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TorrentSource {
    Magnet { uri: String },
    TorrentFile { original_path: PathBuf, stored_path: PathBuf },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TorrentEntry {
    pub info_hash: String,
    pub name: String,
    pub source: TorrentSource,
    pub added_at: DateTime<Utc>,
    pub last_opened_at: DateTime<Utc>,
    pub video_count: usize,
    pub clip_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioTrack {
    pub stream_index: usize,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VideoProbe {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub audio_tracks: Vec<AudioTrack>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SegmentRecord {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub file_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClipRecord {
    pub id: String,
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub audio_stream_index: usize,
    pub exported_mp4_path: Option<PathBuf>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VideoFileState {
    pub file_id: usize,
    pub relative_path: PathBuf,
    pub size_bytes: u64,
    pub probe: Option<VideoProbe>,
    pub selected_subtitle_file_id: Option<usize>,
    pub is_fully_downloaded: bool,
    pub segments: Vec<SegmentRecord>,
    pub clips: Vec<ClipRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct TorrentState {
    pub info_hash: String,
    pub videos: Vec<VideoFileState>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppSettings {
    pub cache_dir_override: Option<PathBuf>,
    pub export_dir_override: Option<PathBuf>,
    pub initial_chunk_before_ms: u64,
    pub initial_chunk_after_ms: u64,
    pub expand_delta_ms: u64,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            cache_dir_override: None,
            export_dir_override: None,
            initial_chunk_before_ms: 15_000,
            initial_chunk_after_ms: 30_000,
            expand_delta_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Video,
    Subtitle,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFileInfo {
    pub file_id: usize,
    pub relative_path: PathBuf,
    pub size_bytes: u64,
    pub kind: FileKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadKind {
    Chunk { start_ms: u64, end_ms: u64, open_when_ready: bool },
    FullVideo,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadStatus {
    Running { progress: f32 },
    Completed,
    Cancelled,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ActiveDownloadTask {
    pub task_id: String,
    pub info_hash: String,
    pub file_id: usize,
    pub label: String,
    pub kind: DownloadKind,
    pub status: DownloadStatus,
}
```

Add `src/project_store.rs` tests first (RED):
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use tempfile::TempDir;

    #[test]
    fn deduplicates_torrent_by_info_hash_and_persists_atomically() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();
        let now = Utc::now();

        let entry1 = TorrentEntry {
            info_hash: "abc123".into(),
            name: "First Name".into(),
            source: TorrentSource::Magnet { uri: "magnet:?xt=urn:btih:abc123".into() },
            added_at: now,
            last_opened_at: now,
            video_count: 1,
            clip_count: 0,
        };
        store.upsert_torrent_entry(entry1).unwrap();

        let entry2 = TorrentEntry {
            info_hash: "ABC123".into(),
            name: "Updated Name".into(),
            source: TorrentSource::Magnet { uri: "magnet:?xt=urn:btih:abc123".into() },
            added_at: now,
            last_opened_at: now,
            video_count: 2,
            clip_count: 1,
        };
        store.upsert_torrent_entry(entry2).unwrap();

        let lib = store.load_library().unwrap();
        assert_eq!(lib.len(), 1);
        assert_eq!(lib[0].info_hash, "abc123");
        assert_eq!(lib[0].video_count, 2);
        assert!(store.find_torrent_by_hash("ABC123").unwrap().is_some());
    }

    #[test]
    fn copies_source_torrent_and_cleans_orphaned_tmp_segments() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();

        let src_torrent = dir.path().join("movie.torrent");
        std::fs::write(&src_torrent, b"d4:infod4:name5:movieee").unwrap();
        let copied = store.copy_torrent_file("deadbeef", &src_torrent).unwrap();
        assert!(copied.exists());
        assert_eq!(std::fs::read(&copied).unwrap(), b"d4:infod4:name5:movieee");

        let seg_dir = store.segments_dir("deadbeef");
        std::fs::create_dir_all(&seg_dir).unwrap();
        let tmp_seg = seg_dir.join("file_0_100_200.tmp.mkv");
        let ready_seg = seg_dir.join("file_0_0_100.mkv");
        std::fs::write(&tmp_seg, b"partial").unwrap();
        std::fs::write(&ready_seg, b"complete").unwrap();

        let removed = store.cleanup_orphaned_tmp_segments("deadbeef").unwrap();
        assert_eq!(removed, 1);
        assert!(!tmp_seg.exists());
        assert!(ready_seg.exists());
    }

    #[test]
    fn saves_and_loads_torrent_state_and_removes_cache() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();
        let state = TorrentState {
            info_hash: "feedface".into(),
            videos: vec![VideoFileState {
                file_id: 0,
                relative_path: PathBuf::from("movie.mkv"),
                size_bytes: 1024,
                probe: None,
                selected_subtitle_file_id: Some(1),
                is_fully_downloaded: false,
                segments: vec![],
                clips: vec![],
            }],
        };
        store.save_torrent_state(&state).unwrap();
        let loaded = store.load_torrent_state("feedface").unwrap();
        assert_eq!(loaded, state);

        let bytes = store.compute_torrent_cache_bytes("feedface");
        assert!(bytes > 0);
        store.remove_torrent("feedface", true).unwrap();
        assert!(!store.torrent_dir("feedface").exists());
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --lib project_store`
Expected: FAIL (`project_store` module not implemented).

- [ ] **Step 3: Implement `ProjectStore` in `src/project_store.rs` and expose in `src/lib.rs`**

Implement `ProjectStore`:
- `with_root(root: PathBuf)` & `new()` via `directories::ProjectDirs::from("com", "torrnreel", "TorrNReel")`.
- Normalize `info_hash` to lowercase ASCII on lookup/upsert.
- Atomic write helper `write_json_atomic<T: Serialize>(path: &Path, val: &T)`: write to `<name>.json.tmp`, `file.sync_all()`, `std::fs::rename(&tmp, path)`.
- `load_library` / `upsert_torrent_entry` / `remove_torrent(hash, delete_cache)`.
- `load_torrent_state` / `save_torrent_state`.
- `copy_torrent_file` copying `.torrent` to `<root>/torrents/<hash>/source.torrent`.
- `cleanup_orphaned_tmp_segments` deleting `*.tmp.mkv` in `segments_dir`.
- `compute_torrent_cache_bytes` summing recursive file sizes under `torrent_dir(hash)`.
- `settings` / `update_settings` stored in `<root>/settings.json` atomically; `clips_dir()` respects `export_dir_override`, `torrents_root()` respects `cache_dir_override`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test --lib`
Expected: PASS (all tests in `model`/`project_store` + smoke test pass, 0 warnings).

- [ ] **Step 5: Commit Task 2**

```powershell
git add src/lib.rs src/model.rs src/project_store.rs
git commit -m "feat: add domain models and atomic project_store"
```

---

### Task 3: Subtitle Parser, Encoding Detection, Matcher, and Search (`src/subtitle_index.rs`)

**Files:**
- Create: `src/subtitle_index.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Consumes: `encoding_rs`, `chardetng`, `model::TorrentFileInfo`.
- Produces:
  - `subtitle_index::SubtitleCue { pub start_ms: u64, pub end_ms: u64, pub text: String }`
  - `subtitle_index::decode_subtitle_bytes(bytes: &[u8]) -> String`
  - `subtitle_index::parse_subtitles(bytes: &[u8], ext: &str) -> Vec<SubtitleCue>`
  - `subtitle_index::match_best_subtitle(video_path: &Path, subtitles: &[&TorrentFileInfo]) -> Option<usize>`
  - `subtitle_index::search_cues<'a>(cues: &'a [SubtitleCue], query: &str) -> Vec<&'a SubtitleCue>`

- [ ] **Step 1: Write failing tests in `src/subtitle_index.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FileKind, TorrentFileInfo};
    use std::path::PathBuf;

    #[test]
    fn parses_srt_crlf_and_ignores_malformed_blocks() {
        let srt = "1\r\n00:00:01,500 --> 00:00:04,000\r\nHello <i>world</i>!\r\nSecond line\r\n\r\nbad\r\nblock\r\n\r\n2\r\n00:01:02,050 --> 00:01:05,100\r\nNext cue\r\n";
        let cues = parse_subtitles(srt.as_bytes(), "srt");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1500);
        assert_eq!(cues[0].end_ms, 4000);
        assert_eq!(cues[0].text, "Hello world!\nSecond line");
        assert_eq!(cues[1].start_ms, 62_050);
    }

    #[test]
    fn parses_ass_and_strips_formatting_tags_and_commas_in_text() {
        let ass = "[Script Info]\nTitle: Test\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:02:05.50,0:02:08.00,Default,,0,0,0,,{\\an8\\i1}Привет,{\\i0}\\Nмир!\n";
        let cues = parse_subtitles(ass.as_bytes(), "ass");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start_ms, 125_500);
        assert_eq!(cues[0].end_ms, 128_000);
        assert_eq!(cues[0].text, "Привет,\nмир!");
    }

    #[test]
    fn decodes_cp1251_and_utf16_subtitles() {
        let (cp1251_bytes, _, _) = encoding_rs::WINDOWS_1251.encode("1\n00:00:01,000 --> 00:00:02,000\nТестовая строка\n");
        let cues = parse_subtitles(&cp1251_bytes, "srt");
        assert_eq!(cues[0].text, "Тестовая строка");

        let mut utf16le = vec![0xFFu8, 0xFE];
        for u in "1\n00:00:01,000 --> 00:00:02,000\nПривет\n".encode_utf16() {
            utf16le.extend_from_slice(&u.to_le_bytes());
        }
        let cues_u16 = parse_subtitles(&utf16le, "srt");
        assert_eq!(cues_u16[0].text, "Привет");
    }

    #[test]
    fn matches_best_subtitle_by_stem_and_searches_case_insensitively() {
        let s1 = TorrentFileInfo {
            file_id: 1,
            relative_path: PathBuf::from("Subs/Movie.S01E02.en.srt"),
            size_bytes: 100,
            kind: FileKind::Subtitle,
        };
        let s2 = TorrentFileInfo {
            file_id: 2,
            relative_path: PathBuf::from("Subs/Movie.S01E01.ru.srt"),
            size_bytes: 100,
            kind: FileKind::Subtitle,
        };
        let matched = match_best_subtitle(Path::new("Video/Movie.S01E01.mkv"), &[&s1, &s2]);
        assert_eq!(matched, Some(2));

        let cues = vec![
            SubtitleCue { start_ms: 1000, end_ms: 2000, text: "Привет Мир".into() },
            SubtitleCue { start_ms: 3000, end_ms: 4000, text: "Другой текст".into() },
        ];
        let hits = search_cues(&cues, "мир");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].start_ms, 1000);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --lib subtitle_index`
Expected: FAIL.

- [ ] **Step 3: Implement `src/subtitle_index.rs` and expose in `src/lib.rs`**

Implement:
- `decode_subtitle_bytes`: check UTF-8/UTF-16 BOM (`encoding_rs::Encoding::for_bom`), try `std::str::from_utf8`, fallback to `chardetng::EncodingDetector` with Russian/Cyrillic bias or `WINDOWS_1251` fallback.
- `parse_srt`: block-based parsing (`HH:MM:SS,mmm --> HH:MM:SS,mmm` or `.`), HTML/SRT simple tag removal (`<i>`, `<b>`, `<u>`, `<font ...>`, `</...>`), trim empty lines.
- `parse_ass`: respect `[Events]` `Format:` column order (`Start`, `End`, `Text`), split up to `Text` index so commas in dialogue text are preserved, strip `{...}` ASS override blocks, convert `\N` / `\n` to `\n` and `\h` to space.
- Sort parsed cues by `(start_ms, end_ms)`.
- `match_best_subtitle`: normalized longest common prefix / token overlap on file stems (`Movie.S01E01` vs `Movie.S01E01.ru`).
- `search_cues`: `query.trim().to_lowercase()`, case-insensitive substring match via `cue.text.to_lowercase().contains(&q)`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test --lib`
Expected: PASS.

- [ ] **Step 5: Commit Task 3**

```powershell
git add src/lib.rs src/subtitle_index.rs
git commit -m "feat: add subtitle encoding detection, srt/ass parser, matcher, and search"
```

---

### Task 4: Interval Math, Segment Reconciliation, Probe & Chunk Fetch (`src/chunk_cache.rs` + `tests/media_pipeline.rs`)

**Files:**
- Create: `src/chunk_cache.rs`
- Modify: `src/lib.rs`
- Create: `tests/media_pipeline.rs`

**Interfaces:**
- Consumes: `ffmpeg_the_third`, `tokio_util::sync::CancellationToken`, `model::{VideoProbe, AudioTrack, SegmentRecord, VideoFileState}`.
- Produces:
  - `chunk_cache::merge_ranges(ranges: &[(u64, u64)]) -> Vec<(u64, u64)>`
  - `chunk_cache::is_range_covered(segments: &[SegmentRecord], is_fully_downloaded: bool, start_ms: u64, end_ms: u64) -> bool`
  - `chunk_cache::find_covering_segment(segments: &[SegmentRecord], time_ms: u64) -> Option<&SegmentRecord>`
  - `chunk_cache::global_to_local_ms(segment_start_ms: u64, global_ms: u64) -> Option<u64>`
  - `chunk_cache::local_to_global_ms(segment_start_ms: u64, local_ms: u64) -> u64`
  - `chunk_cache::compute_point_window(target_ms: u64, duration_ms: u64, before_ms: u64, after_ms: u64) -> (u64, u64)`
  - `chunk_cache::probe_video(input: &str) -> anyhow::Result<VideoProbe>`
  - `chunk_cache::fetch_range_to_mkv(input: &str, out_path: &Path, start_ms: u64, end_ms: u64, cancel: &CancellationToken, on_progress: impl FnMut(f32)) -> anyhow::Result<(u64, u64)>`
  - `chunk_cache::reconcile_and_rebuild_segments(...) -> anyhow::Result<ReconcileOutcome>`
  - `chunk_cache::finalize_full_download(video: &mut VideoFileState, segments_dir: &Path) -> anyhow::Result<Vec<PathBuf>>`

- [ ] **Step 1: Write failing unit tests for interval math and integration test scaffold in `tests/media_pipeline.rs`**

In `src/chunk_cache.rs` unit tests:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_overlapping_and_adjacent_intervals() {
        let merged = merge_ranges(&[(10_000, 30_000), (29_500, 50_000), (50_000, 70_000), (90_000, 100_000)]);
        assert_eq!(merged, vec![(10_000, 70_000), (90_000, 100_000)]);
    }

    #[test]
    fn converts_global_and_local_ms_safely() {
        assert_eq!(global_to_local_ms(12_000, 15_500), Some(3_500));
        assert_eq!(global_to_local_ms(12_000, 10_000), None);
        assert_eq!(local_to_global_ms(12_000, 3_500), 15_500);
    }

    #[test]
    fn point_window_clamps_to_duration() {
        assert_eq!(compute_point_window(5_000, 120_000, 15_000, 30_000), (0, 35_000));
        assert_eq!(compute_point_window(110_000, 120_000, 15_000, 30_000), (95_000, 120_000));
    }

    #[test]
    fn full_download_finalization_clears_segments_only_when_complete() {
        let tmp = tempfile::TempDir::new().unwrap();
        let seg_file = tmp.path().join("file_0_1000_5000.mkv");
        std::fs::write(&seg_file, b"mkv").unwrap();
        let mut video = VideoFileState {
            file_id: 0,
            relative_path: PathBuf::from("a.mkv"),
            size_bytes: 100,
            probe: None,
            selected_subtitle_file_id: None,
            is_fully_downloaded: false,
            segments: vec![SegmentRecord {
                id: "s1".into(),
                start_ms: 1000,
                end_ms: 5000,
                file_name: "file_0_1000_5000.mkv".into(),
            }],
            clips: vec![],
        };
        let deleted = finalize_full_download(&mut video, tmp.path()).unwrap();
        assert_eq!(deleted.len(), 1);
        assert!(video.is_fully_downloaded);
        assert!(video.segments.is_empty());
        assert!(!seg_file.exists());
    }
}
```

In `tests/media_pipeline.rs`, add a synthetic `.mkv` generator (6 seconds, 320x240 @ 25fps, 2 distinct AAC/PCM audio tracks at 440Hz & 880Hz via `ffmpeg-the-third`) + integration test for `probe_video`, `fetch_range_to_mkv`, and `reconcile_and_rebuild_segments` (expand left/right).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test chunk_cache`
Expected: FAIL.

- [ ] **Step 3: Implement `src/chunk_cache.rs` and synthetic fixture helper in `tests/media_pipeline.rs`**

Implementation notes for `ffmpeg-the-third`:
- `probe_video(input: &str)`: open `avformat::input(&input)`, read `ictx.duration()`, find best video stream (`width`, `height`, `avg_frame_rate` / `r_frame_rate`), enumerate all `media::Type::Audio` streams extracting `stream_index`, codec id name, `metadata().get("language")`, `metadata().get("title")`.
- `fetch_range_to_mkv`:
  - Write to a `.tmp.mkv` file first; on `cancel.is_cancelled()`, drop output and delete `.tmp.mkv` returning an error/cancelled signal.
  - Open `ictx` and `octx` (`format::output_as(&tmp_path, "matroska")`). Copy video + all audio stream codec parameters.
  - Seek `ictx` to `start_ms` (`AVSEEK_FLAG_BACKWARD` via `ictx.seek(ts, ..ts)`).
  - Track the earliest video keyframe PTS actually written (`actual_start_ms`), rebase every packet's `pts` and `dts` relative to `actual_start_ms` in each stream's time_base so local time `0` equals `actual_start_ms`. Stop once all streams pass `end_ms` (and wait until video passes `end_ms` so audio/video stay aligned).
  - Write trailer and atomically rename `.tmp.mkv` to `out_path`.
- `reconcile_and_rebuild_segments`: given newly produced `(start_ms, end_ms, path)`, check overlaps/adjacency (`<= 500ms` gap or overlap) against existing segments, merge into `[min_start, max_end]` by re-fetching from `input_source` (using `librqbit`'s local pieces or local file), swap atomically, delete absorbed segment files, and report whether `currently_open_segment_id` was absorbed so the player can seamlessly reload.

- [ ] **Step 4: Run unit and integration tests to verify pass**

Run:
```powershell
$env:VCPKG_ROOT = "C:\vcpkg"
$env:VCPKG_DEFAULT_TRIPLET = "x64-windows-static-md"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo test --lib chunk_cache
cargo test --test media_pipeline probe_and_chunk
```
Expected: PASS (0 failures, valid `.mkv` probe & segment lengths).

- [ ] **Step 5: Commit Task 4**

```powershell
git add src/lib.rs src/chunk_cache.rs tests/media_pipeline.rs
git commit -m "feat: add chunk_cache interval math, video probing, and mkv segment fetching"
```

---

### Task 5: Torrent Engine (`src/torrent_engine.rs`) & Parallel Download Coordinator

**Files:**
- Create: `src/torrent_engine.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Consumes: `librqbit`, `axum`, `tokio`, `tokio_util`, `model::{TorrentFileInfo, FileKind, ActiveDownloadTask, DownloadKind, DownloadStatus}`, `project_store::ProjectStore`, `chunk_cache`.
- Produces:
  - `torrent_engine::TorrentEngine::new(store: Arc<ProjectStore>) -> anyhow::Result<Self>`
  - `torrent_engine::TorrentEngine::open_magnet(&self, uri: &str) -> anyhow::Result<OpenedTorrent>`
  - `torrent_engine::TorrentEngine::open_torrent_file(&self, path: &Path) -> anyhow::Result<OpenedTorrent>`
  - `torrent_engine::TorrentEngine::stream_url(&self, info_hash: &str, file_id: usize) -> String`
  - `torrent_engine::TorrentEngine::local_file_path(&self, info_hash: &str, file_id: usize) -> Option<PathBuf>`
  - `torrent_engine::TorrentEngine::read_subtitle_bytes(&self, info_hash: &str, file_id: usize) -> anyhow::Result<Vec<u8>>`
  - `torrent_engine::TorrentEngine::start_full_download(&self, info_hash: &str, file_id: usize) -> anyhow::Result<()>`
  - `torrent_engine::TorrentEngine::stop_full_download(&self, info_hash: &str, file_id: usize) -> anyhow::Result<()>`
  - `torrent_engine::TorrentEngine::spawn_chunk_download(&self, ...)` (parallel, no queue, returns `task_id`)
  - `torrent_engine::TorrentEngine::cancel_task(&self, task_id: &str)`
  - `torrent_engine::TorrentEngine::classify_file(path: &Path) -> FileKind`

- [ ] **Step 1: Write failing unit tests in `src/torrent_engine.rs`**

Test:
1. `classify_file` for `.mkv`, `.mp4`, `.avi`, `.mov`, `.webm`, `.ts`, `.m4v` -> `FileKind::Video`; `.srt`, `.ass`, `.ssa` -> `FileKind::Subtitle`; `.nfo`, `.jpg` -> `FileKind::Other`.
2. `compute_only_files_set(files, full_video_ids)` keeps all `Subtitle` files enabled plus only explicitly requested `full_video_ids` (never random video files).
3. Local HTTP `Range` endpoint test (verifying `206 Partial Content` byte range serving for `librqbit::Api` or internal stream adapter).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --lib torrent_engine`
Expected: FAIL.

- [ ] **Step 3: Implement `src/torrent_engine.rs` and expose in `src/lib.rs`**

Implementation details for `librqbit` 9.1.0:
- Maintain a per-torrent `librqbit::Session` (or single shared `Session`? Careful: each torrent stores `torrent_data/` under `<app_data>/torrents/<info_hash>/torrent_data/`, whereas a single `Session::new(output_folder)` puts all torrents into one root `output_folder` unless `AddTorrentOptions::output_folder` overrides it! Check `AddTorrentOptions::output_folder` in `librqbit` 9.1.0 — it exists! So a single shared `Session` with `AddTorrentOptions { output_folder: Some(torrent_data_dir.to_string_lossy().into()), .. }` keeps one DHT/peer port and isolates every torrent in its own `torrent_data/` folder!).
- Bind an embedded `axum` HTTP server on `127.0.0.1:0` exposing `librqbit::Api` routes (or `GET /torrents/{id}/stream/{file_idx}` with `206 Partial Content`), storing the bound `SocketAddr` so `stream_url` returns `http://127.0.0.1:{port}/torrents/{info_hash}/stream/{file_id}`.
- Inspect `librqbit` `ManagedTorrent` metadata (`wait_for_metadata`) to classify files (`Video` / `Subtitle` / `Other`). By default update `only_files` to include ONLY subtitle file IDs (and when `probe_video` / `fetch_range` streams a video file over `/stream/{file_id}`, `librqbit`'s stream reader serves byte ranges on demand! Verify in code whether `librqbit` `stream()` requires the file to be unpaused/enabled or works independently of `only_files` — inspect `~/.cargo/registry/src/.../librqbit-9.1.0/` during Step 3 so this is verified against real crate source, not guessed!).
- Support `start_full_download(info_hash, file_id)` and `stop_full_download(info_hash, file_id)`, emitting progress updates (`0.0..1.0`) and triggering `chunk_cache::finalize_full_download` once progress hits `100%` (`finished == true` for that file).
- Support parallel `spawn_chunk_download` tasks with `CancellationToken` stored in `DashMap`/mutex map, emitting `EngineEvent::{TaskProgress, TaskCompleted, TaskCancelled, TaskFailed, FullDownloadCompleted}` to the UI channel.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test --lib torrent_engine`
Expected: PASS.

- [ ] **Step 5: Commit Task 5**

```powershell
git add src/lib.rs src/torrent_engine.rs
git commit -m "feat: add librqbit torrent_engine with on-demand streaming and parallel chunk tasks"
```

---

### Task 6: Media Player (`src/media_player.rs`)

**Files:**
- Create: `src/media_player.rs`
- Modify: `src/lib.rs`
- Modify: `tests/media_pipeline.rs`

**Interfaces:**
- Consumes: `ffmpeg_the_third`, `rodio`, `std::sync::mpsc`.
- Produces:
  - `media_player::PlayerCommand::{LoadSegment { path: PathBuf, segment_start_ms: u64, fps: f64, initial_global_ms: Option<u64>, auto_play: bool }, Play, Pause, SeekGlobal(u64), StepFrame { target_ms: u64, delta_frames: i32 }, SetAudioTrack(usize), SetVolume(f32), Shutdown}`
  - `media_player::PlayerEvent::{FrameReady { rgba: Vec<u8>, width: u32, height: u32, global_ms: u64 }, PositionUpdated(u64), PlaybackStateChanged { playing: bool }, StepFrameResult { target_ms: u64, landed_ms: u64 }, Error(String)}`
  - `media_player::MediaPlayerHandle::spawn(repaint_cb: Arc<dyn Fn() + Send + Sync>) -> Self`

- [ ] **Step 1: Add failing integration tests for `MediaPlayerHandle` in `tests/media_pipeline.rs`**

Test against the synthetic 2-audio-track `.mkv`:
1. `LoadSegment` at `0ms` -> emits `FrameReady` with expected `320x240` RGBA buffer.
2. `StepFrame { target_ms: 1000, delta_frames: 1 }` and `StepFrame { target_ms: 1000, delta_frames: -1 }` -> `landed_ms` moves forward/backward by ~1 frame (`40ms` +/- `20ms` at 25fps) and updates `FrameReady`.
3. `SetAudioTrack` switching between track 0 and track 1 does not error or hang (even on headless test where audio device may be absent — gracefully degrade to clock-only master sync when `rodio::DeviceSinkBuilder::open_default_sink()` is unavailable!).

- [ ] **Step 2: Run integration test to verify it fails**

Run: `cargo test --test media_pipeline player`
Expected: FAIL.

- [ ] **Step 3: Implement `src/media_player.rs`**

Key implementation rules:
- Dedicated worker thread owns `ffmpeg_the_third::format::context::Input`, video decoder + `swscale` (`RGBA`), audio decoder + `swresample` (`f32` interleaved -> `rodio::Sink`), and `rodio::OutputStream` (optional `Option<OutputStream>` so headless CI/systems without audio device fall back cleanly to `Instant` master clock).
- Master clock: track audio playback offset (`played_samples / sample_rate` anchored at `audio_anchor_ms`) when playing with active audio; fall back to wall-clock `Instant` delta when paused, muted, or video has no audio tracks.
- `StepFrame { target_ms, delta_frames }`:
  - Immediately pause playback and clear `rodio::Sink`.
  - Compute local `target_local_ms = target_ms.saturating_sub(segment_start_ms)`.
  - If `delta_frames > 0`: seek near `target_local_ms`, decode up to frame with `pts_ms >= target_local_ms`, then advance `delta_frames` additional decoded frames.
  - If `delta_frames < 0`: seek slightly earlier (`target_local_ms.saturating_sub(2000)`), decode forward collecting recent `(pts_ms, frame)` up to `pts_ms < target_local_ms`, pick the frame `(-delta_frames)` steps back (max `PTS < current_pts` for `-1`).
  - Convert chosen frame via `swscale` to RGBA, emit `FrameReady` + `StepFrameResult { target_ms, landed_ms: segment_start_ms + chosen_pts_ms }`.
- When `LoadSegment` arrives with `initial_global_ms: Some(pos)` (for seamless segment merge reload), seek immediately to `pos` and preserve playing/paused state as `auto_play`.

- [ ] **Step 4: Run tests to verify pass**

Run:
```powershell
$env:VCPKG_ROOT = "C:\vcpkg"
$env:VCPKG_DEFAULT_TRIPLET = "x64-windows-static-md"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo test --test media_pipeline player
```
Expected: PASS.

- [ ] **Step 5: Commit Task 6**

```powershell
git add src/lib.rs src/media_player.rs tests/media_pipeline.rs
git commit -m "feat: add media_player with A/V sync, frame stepping, and audio track switching"
```

---

### Task 7: LGPL Clip Exporter (`src/clip_exporter.rs`)

**Files:**
- Create: `src/clip_exporter.rs`
- Modify: `src/lib.rs`
- Modify: `tests/media_pipeline.rs`

**Interfaces:**
- Consumes: `ffmpeg_the_third`, `model::{ClipRecord, VideoProbe}`, `chunk_cache::global_to_local_ms`.
- Produces:
  - `clip_exporter::ExportRequest { source_path: PathBuf, segment_start_ms: u64, clip_start_ms: u64, clip_end_ms: u64, audio_stream_index: usize, output_path: PathBuf }`
  - `clip_exporter::compute_auto_video_bitrate(width: u32, height: u32, fps: f64) -> usize`
  - `clip_exporter::select_lgpl_h264_encoder() -> anyhow::Result<EncoderCandidate>`
  - `clip_exporter::export_clip(req: ExportRequest, on_progress: impl FnMut(f32) + Send) -> anyhow::Result<PathBuf>`

- [ ] **Step 1: Write failing unit & integration tests in `src/clip_exporter.rs` and `tests/media_pipeline.rs`**

Unit tests in `src/clip_exporter.rs`:
- `compute_auto_video_bitrate(1920, 1080, 24.0)` returns reasonable ~6–8 Mbps (`>= 5_000_000 && <= 10_000_000`); `1280x720@24` returns ~3–5 Mbps; `320x240@25` clamps at sensible minimum (`>= 500_000`).
- `even_dimensions(321, 241)` returns `(320, 240)`.

Integration tests in `tests/media_pipeline.rs`:
- Export `[1200ms .. 3700ms]` from synthetic 2-audio-track `.mkv` selecting audio track index 1 and track index 2.
- Verify output `.mp4` exists, `probe_video(&mp4_path)` reports H.264 + AAC (1 audio track), and duration is `2500ms ± 150ms`.

- [ ] **Step 2: Run tests to verify fail**

Run: `cargo test clip_exporter`
Expected: FAIL.

- [ ] **Step 3: Implement `src/clip_exporter.rs`**

Implementation rules:
- Check `clip_end_ms > clip_start_ms` and `clip_start_ms >= segment_start_ms`.
- Encoder candidates by OS:
  - `#[cfg(target_os = "windows")]`: `["h264_mf", "libopenh264"]`
  - `#[cfg(target_os = "macos")]`: `["h264_videotoolbox", "libopenh264"]`
  - Other: `["libopenh264"]`
  *(Try opening each candidate with `NV12` or `YUV420P` picked from `codec.formats()`; if hardware `h264_mf`/`h264_videotoolbox` fails `open_as`, transparently fall back to `libopenh264`!)*
- Ensure output width/height are even (`width & !1`, `height & !1`).
- Set `bit_rate = compute_auto_video_bitrate(out_w, out_h, fps)` and `max_rate` / `rc_buffer_size` if appropriate, `gop = (fps.round() as u32).clamp(12, 120)`, `time_base = Rational(1, 1000)` or frame-rate base.
- Open AAC encoder (`aac`), resample input audio to `FLTP` at supported sample rate (48000 / 44100) and stereo/source channel layout, frame-size chunking (`1024` samples per AAC frame via `AudioFifo` or buffered `Vec<f32>`).
- Seek input to `local_start_ms`, decode frames, drop video/audio strictly before `local_start_ms`, stop past `local_end_ms`, rebase PTS to `0` at `local_start_ms`.
- Open `.mp4` muxer writing to `<output>.tmp.mp4` with `-movflags +faststart` (`Dictionary` option `("movflags", "+faststart")`), flush encoders, write trailer, rename atomically to `output_path`. On failure, clean up `<output>.tmp.mp4`.

- [ ] **Step 4: Run tests to verify pass**

Run:
```powershell
$env:VCPKG_ROOT = "C:\vcpkg"
$env:VCPKG_DEFAULT_TRIPLET = "x64-windows-static-md"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo test --lib clip_exporter
cargo test --test media_pipeline export_clip
```
Expected: PASS.

- [ ] **Step 5: Commit Task 7**

```powershell
git add src/lib.rs src/clip_exporter.rs tests/media_pipeline.rs
git commit -m "feat: add LGPL clip_exporter with hardware fallback, auto-bitrate, and AAC faststart"
```

---

### Task 8: Application State & Level 1 / Level 2 UI (`src/app.rs`, `src/ui/mod.rs`, `src/ui/library_view.rs`, `src/ui/files_view.rs`)

**Files:**
- Create: `src/app.rs`
- Create: `src/ui/mod.rs`
- Create: `src/ui/library_view.rs`
- Create: `src/ui/files_view.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Consumes: `eframe`, `rfd`, `project_store::ProjectStore`, `torrent_engine::TorrentEngine`, `media_player::MediaPlayerHandle`, `subtitle_index`, `chunk_cache`, `clip_exporter`.
- Produces:
  - `app::TorrNReelApp::new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Handle, store: Arc<ProjectStore>, engine: Arc<TorrentEngine>) -> Self`
  - Level 1 (`library_view`) and Level 2 (`files_view`) interactive `egui` views + settings modal + shared `ui::format_ms`.

- [ ] **Step 1: Write unit tests for navigation & helper formatting (`src/app.rs` & `src/ui/mod.rs`)**

Test:
- `ui::format_ms(3_723_450)` -> `"01:02:03"` and `ui::format_ms_precise(3_723_450)` -> `"01:02:03.450"`.
- Navigation routing helper: opening a torrent with 1 video file transitions directly to `Screen::Player`, whereas 2+ video files transitions to `Screen::Files`, and `Back` from `Screen::Player` goes to `Screen::Files` if `video_count >= 2` else `Screen::Library`.
- Auto-switch helper: `should_auto_open_segment(active_segment_id: Option<&str>, open_when_ready: bool, user_switched_manually: bool)` returns `true` ONLY when `active_segment_id.is_none()` or (`open_when_ready && !user_switched_manually`), ensuring 2nd+ parallel segments never hijack an open player.

- [ ] **Step 2: Run tests to verify fail**

Run: `cargo test --lib app`
Expected: FAIL.

- [ ] **Step 3: Implement `src/app.rs`, `src/ui/mod.rs`, `src/ui/library_view.rs`, `src/ui/files_view.rs`**

Implement:
- `TorrNReelApp` holding `Screen::{Library, Files, Player}`, `library: Vec<TorrentEntry>`, `opened_torrent`, `active_video_state`, `active_downloads: Vec<ActiveDownloadTask>`, `pending_single_open_task: Option<String>`, `player: MediaPlayerHandle`, `texture: Option<egui::TextureHandle>`, `banner_error: Option<String>`, `settings_open: bool`, and `tokio` event receiver drained every `update()`.
- Level 1 (`library_view.rs`, English UI): magnet URI input, "Browse .torrent" (`rfd::FileDialog`), "Open / Add", settings gear button, torrent table/cards showing name, video count, disk cache size, clip count, "Open" and "Remove" (with checkbox "Delete disk cache").
- Level 2 (`files_view.rs`, English UI): "← Library" button, video list showing relative path, size, duration (if probed), segment & clip counts, full-download status/progress, and "Download Full" / "Stop" toggle button.
- Settings modal (`ui/mod.rs`, English UI): cache dir override, export dir override, initial chunk window before/after, expand delta.

- [ ] **Step 4: Run tests and `cargo check` to verify pass**

Run:
```powershell
$env:VCPKG_ROOT = "C:\vcpkg"
$env:VCPKG_DEFAULT_TRIPLET = "x64-windows-static-md"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo test --lib
```
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit Task 8**

```powershell
git add src/lib.rs src/app.rs src/ui/mod.rs src/ui/library_view.rs src/ui/files_view.rs
git commit -m "feat: add TorrNReelApp state, settings, Level 1 LibraryView and Level 2 FilesView"
```

---

### Task 9: Level 3 Player, Subtitles, Timelines & Export UI (`src/ui/player_view.rs`, `src/main.rs`)

**Files:**
- Create: `src/ui/player_view.rs`
- Modify: `src/ui/mod.rs`
- Modify: `src/app.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `app::TorrNReelApp`, `media_player`, `chunk_cache`, `clip_exporter`, `subtitle_index`.
- Produces: Complete Level 3 interactive `PlayerView` and production `src/main.rs` launching `eframe::run_native`.

- [ ] **Step 1: Write unit tests for timeline coordinate math & clip path naming in `src/ui/player_view.rs`**

Test:
- `sanitize_clip_filename("Movie.S01E01", 10_000, 25_000, "My: Clip?")` produces safe `.mp4` filename without illegal Windows/macOS path chars.
- `timeline_x_to_ms` and `ms_to_timeline_x` roundtrip cleanly and clamp drag-selection `[start_ms, end_ms]` to `0..duration_ms` with minimum range sanity.

- [ ] **Step 2: Run test to verify fail**

Run: `cargo test --lib player_view`
Expected: FAIL.

- [ ] **Step 3: Implement `src/ui/player_view.rs` and wire `src/main.rs`**

Implement Level 3 `PlayerView` (all UI strings in English) matching the spec:
- **Top bar:** `← Back` (Level 2 if `video_count >= 2` else Level 1), video filename, **Download Full Video** / **Stop** button + percentage progress, and compact active parallel chunk downloads strip showing each running task's range/label, progress bar, and individual **Stop (`×`)** button.
- **Left panel (Subtitles):** subtitle selector combo box, search input, **Download Selected (N)** button, scrollable matches with checkboxes `[ ] [HH:MM:SS] Text`. Checking boxes + **Download Selected** launches parallel downloads for all checked cues; clicking text jumps if covered or fetches with `open_when_ready = true`. Compact empty-state message ("No external subtitle files in this torrent") when torrent has no subtitles.
- **Center area:**
  - Aspect-ratio-preserving video canvas (`egui::TextureHandle`) + transport controls (`Play`/`Pause`, current time / duration, volume slider, audio track selector).
  - **Global timeline (`0 .. duration_ms`):** painted custom widget showing base track, completed segments (teal/blue; full bar when `is_fully_downloaded`), active downloading chunks (striped/pulsing with cancel button), saved clips (orange blocks — clicking switches to covering segment and sets `Start`/`End`), and playhead. Click on empty spot triggers `fetch_segment(T)`; **drag-select** draws selection overlay and on mouse release immediately starts parallel `fetch_range(start_ms, end_ms)` (following the no-auto-switch rule when a segment is already open).
  - **Local timeline (`seg_start .. seg_end`):** **← -30s** and **+30s →** expand buttons, current playback scrubber, **Start** and **End** range sliders + `◀ Frame` / `Frame ▶` + `Set In [` / `Set Out ]` buttons. Also shows a hint when markers reach segment edges ("Expand segment with -30s / +30s to widen bounds").
- **Bottom/right panel (Clips & Export):** clip title input, `start – end` + duration display, **Export MP4** (saves/updates `ClipRecord` and starts background `clip_exporter`) with progress bar, **Save Markers**, saved clips list with jump button, export status, and **Open Folder** / **Reveal File** button (`explorer /select,...` on Windows, `open -R ...` on macOS). Non-modal error banner on failures.
- **Production `src/main.rs`:** initialize tracing, FFmpeg, multi-threaded `tokio::Runtime`, `ProjectStore`, `TorrentEngine`, clean orphaned `.tmp.mkv` on startup, and launch `eframe::run_native("TorrNReel", ...)`.

- [ ] **Step 4: Run full test suite and `cargo build`**

Run:
```powershell
$env:VCPKG_ROOT = "C:\vcpkg"
$env:VCPKG_DEFAULT_TRIPLET = "x64-windows-static-md"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo test
cargo build
```
Expected: All unit + integration tests PASS, `cargo build` succeeds with 0 errors.

- [ ] **Step 5: Commit Task 9**

```powershell
git add src/ui/mod.rs src/ui/player_view.rs src/app.rs src/main.rs
git commit -m "feat: add Level 3 player_view with timelines, parallel downloads, frame step, and mp4 export"
```

---

### Task 10: Release Single-Binary Verification & Live End-to-End Check

**Files:**
- Modify (only if fixes needed): any impacted module

**Interfaces:**
- Consumes: complete `torrnreel` crate.
- Produces: Verified `cargo test` green suite, statically linked release binary (`target\release\torrnreel.exe`) with zero non-OS DLL dependencies, and live application smoke/magnet test.

- [ ] **Step 1: Build release binary and inspect DLL dependencies**

Run:
```powershell
$env:VCPKG_ROOT = "C:\vcpkg"
$env:VCPKG_DEFAULT_TRIPLET = "x64-windows-static-md"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo test
cargo build --release
```
Check `target\release\torrnreel.exe` imports via Visual Studio `dumpbin /dependents` (confirm no `avcodec*.dll`, `avformat*.dll`, `openh264*.dll`, etc. — only standard Windows OS DLLs like `KERNEL32.dll`, `USER32.dll`, `MFPlat.DLL`, `VCRUNTIME140.dll`, etc.).

- [ ] **Step 2: Live run verification**

Launch `target\release\torrnreel.exe` (and test with the user's magnet link once provided) verifying all 3 UI levels, subtitle search/multi-select download, global timeline click + drag-select parallel downloads + individual stop, full video download + stop/completion cleanup, frame-step `◀ Frame`/`Frame ▶`, and `.mp4` export.
