# Architecture Specification: TorrNReel

**Date:** 2026-12-13  
**Project Name:** `TorrNReel` (crate: `torrnreel`)  
**Target Platforms:** Windows, macOS  
**Tech Stack:** Rust, `eframe` / `egui`, `librqbit`, `ffmpeg-the-third` (static linking into a single standalone executable), `rodio`, `tokio`, `serde`, `directories`

---

## 1. Purpose and Scope of v1

**TorrNReel** is a desktop application for finding moments in torrent-hosted movies (via subtitles included in the torrent or by scrubbing/selecting across the timeline), selectively downloading small video chunks to disk, marking clip boundaries with frame-level precision, and exporting `.mp4` clips.

### Included in v1
- Adding torrents via `magnet:` URI or `.torrent` file.
- Deduplication on add by `info_hash`: if a torrent is already in the library, opens the existing entry along with all cached data and clips.
- Multi-file torrent support (selecting a video file, automatic matching and manual switching of `.srt`/`.ass`/`.ssa` subtitles from the same torrent).
- 3-level navigation: Torrent Library → Video Files List (auto-skipped when there is exactly 1 video file) → Player and Clipping Workspace.
- Subtitle text search (from `.srt`/`.ass`/`.ssa` inside the torrent) with jumping to and downloading a chunk around the matched timestamp, plus multi-select checkboxes for parallel downloading.
- Arbitrary selection of any point on the full movie timeline (click for a default chunk) or drag-selecting a range to download multiple arbitrary fragments in parallel, even when the torrent has no external subtitles.
- Display of active parallel segment downloads with individual Stop/Cancel controls, plus a **Download Full Video** button (with pause/stop and automatic cleanup of small `.mkv` segments only after reaching 100% completion).
- Expanding the active downloaded segment left and right with automatic merging of overlapping/adjacent segments on disk.
- Audio-synchronized playback, scrubbing across the downloaded segment, and audio track selection.
- Clip marking via `Start` / `End` sliders and fine-tuning **`◀ Frame` / `Frame ▶`** step buttons (updating the preview frame immediately).
- Persistence of all downloaded torrent `pieces`, local segments, and clip markers on disk, with saved clips rendered on the full movie timeline.
- Exporting clips to standard `.mp4` (LGPL H.264 + AAC, auto-bitrate derived from resolution and FPS) with the selected audio track and automatic saving of the clip record in the project.

### Out of Scope for v1 (Intentional Limitations)
- Loading external subtitles from local disk outside the torrent or via online APIs (OpenSubtitles, etc.).
- Extracting embedded text subtitles from un-downloaded interleaved clusters of `.mkv`/`.mp4` files ahead of downloading those video ranges (embedded text subtitles are preserved in downloaded segments/full videos and extracted for already-downloaded blocks).
- Hardsubbing (burning subtitles into video frames), GIF/WebM export, or messenger-size compression presets.

---

## 2. Architecture and Modules

The system is split into five isolated core modules plus a reactive UI layer (`ui`). Network, disk, decoding, and encoding operations run on background threads/tasks (`tokio` and dedicated decoder/exporter worker threads) and communicate with the UI via message channels + `egui::Context::request_repaint()`.

```text
+-------------------------------------------------------------------+
|                             ui (eframe/egui)                      |
|  Level 1: LibraryView | Level 2: FilesView | Level 3: PlayerView  |
+----+--------------------+--------------------+--------------------+
     | commands / state snapshots (mpsc / Arc<RwLock>)
     v
+--------------------+    +--------------------+    +---------------+
|   project_store    |    |   subtitle_index   |    | clip_exporter |
| library.json       |    | .srt / .ass parser |    | ffmpeg H.264  |
| state.json (atomic)|    | substring search   |    | + AAC -> .mp4 |
+--------------------+    +---------+----------+    +-------+-------+
                                    |                       ^
     +------------------------------+                       |
     v                                                      |
+--------------------+    HTTP Range     +------------------+--+
|   torrent_engine   | <---------------- |     chunk_cache     |
| librqbit + tokio   |                   | probe, fetch, merge |
| sparse pieces disk | ----------------> | local .mkv segments |
+--------------------+   piece progress  +----------+----------+
                                                    |
                                                    v
                                         +---------------------+
                                         |    media_player     |
                                         | ffmpeg-the-third +  |
                                         | rodio (A/V sync)    |
                                         +---------------------+
```

### 2.1. `torrent_engine`
- Encapsulates `librqbit::Session` and an embedded local HTTP server supporting `Range` (`206 Partial Content`).
- Extracts `info_hash` before starting download; if `info_hash` is already registered in `project_store`, returns the existing descriptor. When added from a local `.torrent` file, copies it to `<app_data>/torrents/<info_hash>/source.torrent` so restarts do not depend on the original file path.
- Returns classified file lists for the torrent:
  - Video files (`.mkv`, `.mp4`, `.avi`, `.mov`, `.webm`, `.ts`, `.m4v`).
  - Subtitle files (`.srt`, `.ass`, `.ssa`).
- By default upon opening a torrent, downloads **only subtitle files** in full (high priority) and keeps video files strictly **on demand** — downloading only the `pieces` requested by `probe_video` and `chunk_cache` without background downloading of the entire movie.
- Supports an explicit **Download Full Video** mode (`start_full_download(file_id)` / `stop_full_download(file_id)`): enables downloading all `pieces` of the selected video file into `torrent_data/`, reports progress (`0.0..1.0`), and allows stopping at any time (reverting to on-demand mode while preserving already downloaded `pieces`).
- Provides the local stream URL for a given `file_id`, current download speed, peer stats, and piece progress.

### 2.2. `subtitle_index`
- Parses locally downloaded `.srt` and `.ass`/`.ssa` files with automatic encoding detection (UTF-8, UTF-16, Windows-1251) into a sorted list of `SubtitleCue { start_ms: u64, end_ms: u64, text: String }` entries (stripping ASS `{...}` override tags).
- Matches video files and subtitle files by greatest base-filename overlap (e.g., `Movie.S01E01.mkv` ↔ `Movie.S01E01.ru.srt`) with support for manually switching the subtitle file from the torrent.
- Performs case-insensitive substring search returning matching cues and their timestamps.

### 2.3. `chunk_cache`
Responsible for turning time-range requests into local `.mkv` segments on disk (and transitioning to the complete file once full download hits 100%).

1. **Video initialization (`probe_video`):**
   - Opens the `librqbit` HTTP stream URL (or local file path if 100% downloaded) via `ffmpeg-the-third` (`avformat::input`).
   - Reads container metadata (`moov` / `Cues`) to extract `duration_ms`, resolution, `fps`, and audio tracks (`AudioTrack { stream_index, codec, language, title }`).
2. **Parallel chunk fetching (`fetch_segment` / `fetch_range`):**
   - Runs **without a queue**: all user-requested fragments (timeline point click, timeline drag-selected `[start_ms, end_ms]` range, or checkbox-selected subtitle cues) launch **in parallel** as independent background tasks.
   - For a point request at `target_ms`, forms window `[max(0, target_ms - 15_000), min(duration_ms, target_ms + 30_000)]` (default 45s window, configurable in settings); for a drag-selected range, uses `[start_ms, end_ms]` directly. If the requested range is already covered by a ready segment (or completed full file), returns it without re-downloading.
   - Seeks the HTTP stream to the nearest keyframe at or before `target_start_ms`, reads packets up to `target_end_ms`, and writes them without re-encoding (`packet copy`) including all audio streams into a temporary `.tmp.mkv` file under `segments/`, then atomically promotes it to a ready segment.
   - Records exact segment bounds `actual_start_ms..actual_end_ms` (accounting for keyframe alignment and B-frame presentation delay so `DTS >= 0`) and shifts timestamps so local `0ms` corresponds to `actual_start_ms`.
3. **Merging and expanding segments (`expand_segment` / reconcile):**
   - When any parallel download completes or when expanding left/right by `delta_ms` (default 30s), the `chunk_cache` coordinator serializes segment-list reconciliation for that video file.
   - Checks overlaps or adjacency with existing ready segments. Overlapping or touching intervals are merged into `[min_start, max_end]` and rebuilt into a single continuous `.mkv` segment (already downloaded `pieces` are read by `librqbit` from disk without re-downloading over the network).
   - Obsolete absorbed `.mkv` files are removed after atomic replacement (or queued for post-reload deletion on Windows if open in the player). If the **currently open segment in `media_player`** itself expanded/merged, the player reloads it seamlessly preserving position and clip markers.
   - **No auto-switch rule for parallel downloads:** When a second or subsequent parallel segment finishes while the player already has a segment open, **do not automatically switch the player** to the new segment — simply add it to the global timeline so the user's current viewing/editing is never interrupted. (Auto-open on completion happens only when the player has no active segment yet, or when the user clicked a single cue/point to open and has not switched elsewhere while waiting.)
4. **Stopping active downloads:**
   - Every active segment download has a unique `task_id`, progress, and its own `CancellationToken`. Stopping any individual task (or all) deletes only its incomplete `.tmp.mkv` while keeping all downloaded `librqbit` `pieces` on disk.
5. **Interaction with Download Full Video:**
   - While full video download is `< 100%`, extracted chunks continue to live as `.mkv` segments in `segments/`.
   - Once full download reaches **100%**, the complete file in `torrent_data/` acts as a single full-duration segment `[0 .. duration_ms]` read directly from disk without duplicating into `segments/`, and all earlier `.mkv` segments of that video file in `segments/` are deleted.

### 2.4. `media_player`
Operates exclusively on a **local media source on disk** (an `.mkv` segment in `segments/` with `segment_start_ms`, or a 100%-downloaded file in `torrent_data/` with `segment_start_ms = 0`), ensuring instant seeking and frame-accurate alignment with zero network latency.

- **Control commands:** `LoadSegment { path, segment_start_ms, fps, initial_global_ms, auto_play }`, `Play`, `Pause`, `SeekGlobal(ms)`, `StepFrame { target_ms, delta_frames: i32 }`, `SetAudioTrack(track_ordinal)`, `SetVolume(f32)`.
- **Decoding thread & A/V synchronization:**
  - Decodes video frames to `RGBA` via `swscale` and emits the frame (plus `global_ms`) for upload into `egui::TextureHandle`.
  - Decodes the selected audio track via `swresample` into `f32` PCM for `rodio`.
  - Drives the master clock from played audio samples (falling back to wall-clock time when paused, muted, or when the stream has no audio / no audio device).
- **Frame-accurate stepping (`StepFrame`):**
  - Clicking `◀ Frame` or `Frame ▶` near `Start` or `End` pauses playback, steps `±1` frame from the marker timestamp (forward = next decoded frame; backward = seek left and decode up to the frame with maximum `PTS < target_pts`), updates the preview frame, and returns the exact `landed_ms` to snap the clip boundary.

### 2.5. `clip_exporter`
- Accepts a local media source path (`.mkv` segment or 100%-downloaded file in `torrent_data/`, verifying `[clip_start_ms, clip_end_ms]` is fully covered), `segment_start_ms`, `clip_start_ms`, `clip_end_ms`, 0-based audio track index, and destination `.mp4` path.
- Converts global bounds to local source offsets.
- Decodes video via `ffmpeg-the-third` (from the nearest keyframe at/before `local_start`, discarding frames strictly before `local_start`) and encodes **H.264 on an LGPL stack**: platform hardware encoder (`h264_mf` on Windows, `h264_videotoolbox` on macOS) with automatic fallback to `libopenh264`. Automatically picks the first supported pixel format (`NV12` / `YUV420P`), enforces even frame dimensions, sets **auto-bitrate** proportional to resolution and FPS, encodes the selected audio track to **AAC**, and writes `.mp4` with `movflags=+faststart`.
- Reports progress (`0.0..1.0`) and final output path, and automatically saves/updates the `ClipRecord` in `project_store`.

### 2.6. `project_store` and On-Disk Storage Layout

Root data directory is resolved via `directories::ProjectDirs` (with settings overrides for cache and export directories):

```text
<app_data>/
├── library.json
├── settings.json
├── clips/
│   └── <video_stem>_<start>-<end>_<title>.mp4
└── torrents/
    └── <info_hash>/
        ├── source.torrent      # local copy of .torrent (when added from file)
        ├── state.json
        ├── torrent_data/       # librqbit sparse pieces/files + .srt/.ass
        └── segments/           # local .mkv segments (cleaned up at 100% full download)
            └── file_<id>_<start_ms>_<end_ms>.mkv
```

- `library.json`, `state.json`, and `settings.json` are always written **atomically**: unique `*.tmp` + `sync_all()` + `rename`.
- Core data structures:
  - `TorrentEntry`: `info_hash`, `name`, `source` (magnet / torrent file), `added_at`, `last_opened_at`, `video_count`, `clip_count`.
  - `VideoFileState`: `file_id`, `relative_path`, `size_bytes`, `probe: Option<VideoProbe>`, `selected_subtitle_file_id: Option<usize>`, `is_fully_downloaded: bool`, `segments: Vec<SegmentRecord>`, `clips: Vec<ClipRecord>`.
  - `SegmentRecord`: `id`, `start_ms`, `end_ms`, `file_name`.
  - `ClipRecord`: `id`, `title`, `start_ms`, `end_ms`, `audio_stream_index` (0-based audio track ordinal), `exported_mp4_path: Option<PathBuf>`, `updated_at`.

---

## 3. Navigation and UI Behavior (`eframe` / `egui`) — English UI

### Level 1: Torrent Library (`LibraryView`)
- Top bar: Magnet URI input field, **Browse `.torrent`** button, **Open / Add** button, **Settings** button (cache/export folders and chunk defaults).
- Library table/cards: torrent name, video file count, disk cache size, clip count, and **Open** / **Remove** actions (with a **Delete disk cache** option).
- Adding a magnet/`.torrent` whose `info_hash` already exists in `library.json` jumps straight to the existing entry without duplicating it.

### Level 2: Video Files List (`FilesView`)
- Shown only when the torrent contains **2 or more video files**; automatically skipped straight to Level 3 when there is **exactly 1 video file**.
- Displays per video file: name, size, duration (if already probed), downloaded segment & clip counts, full-download status/progress, and a **Download Full** / **Stop** button. Clicking a row opens Level 3.

### Level 3: Player & Clipping Workspace (`PlayerView`)
- **Top bar:** `← Back` (returns to Level 2 if `video_count >= 2`, else Level 1), video filename, **Download Full Video** button (shows `%` progress and switches to **Stop** while running), and a compact active parallel chunk downloads strip with progress and individual **Stop (`×`)** buttons.
- **Left panel (Subtitles):**
  - Unified subtitle source selector covering external torrent subtitle files (`.srt`, `.ass`, `.ssa`) and embedded text subtitle tracks probed from the video container (auto-selecting the first embedded track when no external subtitles exist in the torrent), extracting and merging cues from already-downloaded segments or the 100%-downloaded file.
  - Search input, **Download Selected** button (active when cues are checked), and scrollable match list with checkboxes `[ ] [HH:MM:SS] Text`.
  - Checking multiple cues and clicking **Download Selected** launches **parallel** downloads for all checked chunks (no queue); if the player is empty, the first completed segment opens automatically, while subsequent chunks appear on the timeline without switching the player.
  - Clicking a cue's text checks if `T` is already covered by a downloaded segment (or completed full file): if yes, jumps immediately to `T`; if no, starts `fetch_segment(T)` in parallel and opens it on completion only if the user hasn't switched to another segment while waiting.
- **Center area (Video & Timelines):**
  - Video viewport (`TextureHandle` preserving aspect ratio, with an optional bottom subtitle overlay controlled by **Settings → Show subtitles overlay in player**, off by default) + transport controls: `Play` / `Pause`, current time / duration, volume slider, audio track selector.
  - **Full Movie Timeline (`0 .. duration_ms`):**
    - Base movie track;
    - **Downloaded segments** layer (teal/blue bars; full bar at 100% full download);
    - **Active downloading segments** layer (animated bars with `%` and quick stop control);
    - **Saved clips** layer (orange blocks — clicking jumps to the covering segment and sets `Start`/`End` markers to that clip's bounds);
    - Clicking an empty area fetches the default chunk around `T`;
    - **Drag-selecting a range** on the timeline immediately launches parallel download of `[start_ms .. end_ms]` (following the same no-auto-switch rule when a segment is already open).
  - **Active Segment Local Timeline (`seg_start .. seg_end`):**
    - **«← -30s»** and **«+30s →»** buttons to expand the active segment left/right;
    - Player playback scrubber;
    - **`Start`** and **`End`** clip boundary sliders with precision controls:
      - For `Start`: `◀ Frame`, `Frame ▶`, **`Set In [`** button;
      - For `End`: `◀ Frame`, `Frame ▶`, **`Set Out ]`** button.
- **Bottom / Right panel (Clips & Export):**
  - Clip title field, `start – end` range and duration readout.
  - Buttons: **Export MP4** (saves/updates `ClipRecord` in `state.json` and runs `.mp4` export) and **Save Markers** (saves clip metadata without encoding).
  - Saved clips list for the current video with quick jump, export status, and **Show in Folder / Open** button.

---

## 4. Error Handling and Edge Cases

- **`moov` missing / stalls during `probe` or `fetch_segment`:** Non-blocking UI progress + timeout with Retry and Cancel actions.
- **No subtitles in torrent:** Left panel shows a concise empty-state notice while timeline selection, chunk downloads, and clipping work normally.
- **Clip markers beyond downloaded segment:** UI clamps sliders to the active segment bounds and prompts the user to expand left/right via `-30s` / `+30s`.
- **Failed export (e.g., permission error or disk full):** Saved clip markers remain intact and the error displays as a non-modal banner in the export panel.
- **Stopping / cancelling active downloads:** Stopping a downloading chunk deletes only its temporary `.tmp.mkv`, keeping downloaded `librqbit` `pieces` and ready segments; stopping **Download Full Video** before 100% preserves existing segments and `pieces` and reverts the file to on-demand mode.
- **Startup recovery:** Orphaned `.tmp.mkv` files are cleaned up on startup while `librqbit` `pieces`, ready segments, full-download status, and clips are restored automatically.

---

## 5. Verification and Testing Plan

1. **Unit tests:**
   - `.srt` and `.ass`/`.ssa` parsing (tag stripping, malformed/empty blocks, UTF-8/UTF-16/CP1251 detection) and case-insensitive substring search.
   - `chunk_cache` interval math: overlapping/adjacent segment merging, `global_ms ↔ local_ms` conversions, B-frame PTS/DTS alignment.
   - `info_hash` deduplication, path validation, and atomic JSON persistence (`library.json`, `state.json`).
2. **Media pipeline integration tests (synthetic `.mkv` with 2 audio tracks):**
   - `probe_video` extracts duration and 2 audio tracks.
   - `fetch_range_to_mkv` + `reconcile_and_rebuild_segments` (left/right expansion and B-frame alignment) produce valid `.mkv` files with expected bounds.
   - `StepFrame` moves playback `±1` frame within one-frame tolerance and switches audio tracks cleanly.
   - `clip_exporter` outputs valid `.mp4` (H.264 + AAC) with the chosen audio track and accurate `[clip_start, clip_end]` duration.
3. **Cross-platform static build and live verification:** `cargo test` and `cargo build --release` on Windows (`vcpkg` `x64-windows-static-md` with `ffmpeg[openh264,network,zlib]`) and macOS (static FFmpeg + system frameworks), producing a **single standalone executable** with zero external FFmpeg DLL/dylib dependencies, verified live on a real multi-file magnet torrent.
