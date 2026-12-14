# UI/UX Redesign & Precision Clipping Specification: TorrNReel

**Date:** 2026-12-14  
**Scope:** Complete UX/UI overhaul across all three navigation levels (`LibraryView`, `FilesView`, `PlayerView`), global NLE Graphite theme, font & localization system (`EN`/`RU`), zoomable NLE timeline, precision clip preview/hotkeys, multi-cue subtitle cutting, and OS clipboard `.mp4` copy workflow.  
**Execution Phasing:** Captured in one unified specification and implemented sequentially across 3 phases (Phase 1: Theme + i18n + Library/Files/Settings; Phase 2: PlayerView Center, Timelines, Zoom, Preview & Hotkeys; Phase 3: Subtitles Actions, Clips/Export & Clipboard Copy).

---

## 1. Design System, Fonts, and Localization (`ui::theme`, `ui::i18n`, `ui::components`)

### 1.1. Visual Direction — NLE Graphite (`src/ui/theme.rs`)
The application adopts a dark non-linear video editor (NLE) studio aesthetic applied globally in `TorrNReelApp::new` via `ui::theme::apply(&cc.egui_ctx, settings.font_source)`:
- **Surfaces:**
  - Window / canvas background: `#111317`
  - Elevated panels & modals: `#181B21`
  - Cards & list rows: `#1D2129` (hover: `#232833`, active/selected subtle tint)
  - Input backgrounds: `#0F1115`
  - Crisp `1px` borders: `#2A303B`
- **Semantic Accents:**
  - Primary action / active highlight / downloaded segment: `#0284C7` (fill) / `#38BDF8` (bright sky)
  - Downloaded inactive segment: `#0E7490` (teal)
  - Clips & In/Out trim markers: `#F59E0B` / `#FBBF24` (amber)
  - Success / Exported / Full 100%: `#4ADE80` (green)
  - Warning / Outdated MP4: `#FACC15` (yellow)
  - Danger / Destructive / Error: `#F87171` (red)
  - Muted secondary text: `#8B95A5`
- **Geometry & Typography:**
  - Consistent corner radii (`6px` cards/buttons, `4px` inputs/badges/timeline tracks).
  - Comfortable padding (`button_padding`, `item_spacing`, `window_margin`) so controls never feel cramped.
  - Monospace font style strictly used for all timestamps, durations, file sizes, and clip readouts.

### 1.2. Font System (`FontSource`)
`AppSettings` gains `#[serde(default)] pub font_source: FontSource`:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontSource {
    #[default]
    Bundled,
    System,
    OpenDyslexic,
}
```
- **`Bundled` (default):** Embeds OFL fonts via `include_bytes!` (`Inter` with full Latin + Cyrillic coverage for `Proportional`, and `JetBrains Mono` for `Monospace`), with `egui` built-in symbol fallback. Guarantees identical cross-platform rendering on Windows and macOS.
- **`System`:** Probes OS font directories for standard system UI & monospace fonts (Windows: `segoeui.ttf`, `consola.ttf`; macOS: `SFNS.ttf` / `Arial.ttf`, `Menlo.ttc`). If reading fails or glyphs are missing, falls back safely to `Bundled` with `tracing::warn!`.
- **`OpenDyslexic`:** Embeds OFL `OpenDyslexic` for `Proportional` UI text (with `Bundled` Cyrillic-capable sans-serif appended immediately after in the `Proportional` fallback chain so Russian UI and Cyrillic subtitles always render cleanly) and `JetBrains Mono` for `Monospace` timecodes.
- Changing `font_source` in Settings applies immediately via `ctx.set_fonts(...)` without requiring an app restart.

### 1.3. Localization (`ui::i18n` & `Language`)
`AppSettings` gains `#[serde(default)] pub language: Language`:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    En,
    Ru,
}
```
- Implemented as a strongly typed Rust module (`src/ui/i18n.rs`) exposing static/borrowed UI strings and typed formatting helpers for `Language::En` and `Language::Ru`. Missing translations fail at compile time.
- The language selector lives exclusively inside **Settings** (not in the top header bar). Switching language updates all views, modals, tooltips, and labels immediately on save.

### 1.4. Shared UI Components (`src/ui/components.rs`)
Reusable widgets shared across all three screens:
- `app_header`: unified top navigation strip (`TorrNReel` brand or `← Back` breadcrumbs on the left; peer/speed pill, view-specific actions, and `⚙ Settings` on the right).
- Styled button helpers (`primary_button`, `ghost_button`, `danger_button`), status `badge(ui, text, tone)`, `search_input` with inline clear button, `empty_state` centered card, and `confirm_modal` overlay.

---

## 2. Phase 1: `LibraryView`, `FilesView`, and `Settings`

### 2.1. Level 1 — Torrent Library (`src/ui/library_view.rs`)
- **Top Header:** `TorrNReel` logo left; `⚙ Settings` button right.
- **Add Torrent Bar & Drag-and-Drop:**
  - Single unified card with Magnet URI input (`Enter` submits), `Open / Add` primary button, and `Browse .torrent` button.
  - Global drag-and-drop support on `Screen::Library` (when no modal is open and not busy opening a torrent): hovering files highlights the dropzone; dropping a `.torrent` file opens it immediately (if non-`.torrent` files are dropped, shows a localized error banner; if multiple files are dropped, opens the first `.torrent`).
  - Inline spinner + localized status text while resolving magnet metadata.
- **Search & Sort Toolbar (shown when library is non-empty):**
  - Search input filtering entries case-insensitively by `name`.
  - Sort dropdown (`LibrarySort`): `Recent` (default, by `last_opened_at` desc), `Name` (A–Z), `CacheSize` (bytes desc), `Clips` (`clip_count` desc).
- **Wide List Rows (Option A):**
  - Replaces the raw 5-column `egui::Grid`. Each entry is a full-width card row so long release names do not wrap awkwardly or clip.
  - Left block: bold torrent title (hover tooltip displays full `info_hash` and source type), second row with semantic pills (`N videos`, `X MB cache`, `M clips`, relative/formatted `last_opened_at`).
  - Right block (fixed action alignment): `Open` primary button and `Remove` danger button.
- **Empty & No-Match States:**
  - Empty library: centered onboarding card explaining how to paste a magnet URI or drop a `.torrent` file.
  - Empty filter result: concise message with `Reset filter` button.
- **Safe Removal Confirmation Modal:**
  - Removes the hazardous inline `Delete disk cache` checkbox from each row.
  - Clicking `Remove` opens a modal showing the torrent name and disk cache size with three actions:
    1. `Cancel`
    2. `Remove from library` (keeps cached pieces/segments/clips on disk)
    3. `Remove & Delete Cache (<size>)` (destructive red button)
  - If the target `info_hash` disappears from `library` while the modal is open, the modal closes automatically.

### 2.2. Level 2 — Video Files List (`src/ui/files_view.rs`)
- **Top Header:** Breadcrumbs `← Library / <Torrent Name>`, right side shows live network pill (`Peers: N • X.XX MB/s`) and `⚙ Settings`.
- **Filter Toolbar:**
  - Filename/path search input with clear button.
  - Quick filter pills (`FilesFilter`): `All (N)`, `Cached (K)` (has >= 1 segment or `is_fully_downloaded`), and **`Clipped (M)`** (has >= 1 saved clip).
- **Rich File Row Cards (Option A):**
  - Replaces the 7-column `egui::Grid`.
  - Left block: if `relative_path` has parent directories, renders the folder path (e.g., `Season 02/`) in muted small text directly above the bold filename; below it renders monospace file size, probed duration (or `Not probed`), `N segments` badge, `M clips` badge, and full-download badge (`Full 100%` or inline progress bar).
  - Right block: `Download Full` / `Stop` button (hidden when 100% complete) and `Open` primary button. Clicking the filename/card header also opens the video in `PlayerView`.

### 2.3. Settings Modal (`src/ui/mod.rs`)
Reorganized into four clean visual cards inside the Settings window:
1. **Interface & Fonts:** `Language` (`English` / `Русский`) and `Font` (`Bundled (Inter + JetBrains Mono)` / `System OS` / `OpenDyslexic`).
2. **Storage Folders:** `Cache directory override` and `Export directory override` with `Browse...` / `Clear`, current resolved folder paths, and a clear info note regarding restart for cache directory changes.
3. **Chunk & Cue Windows:** `Initial chunk before target`, `Initial chunk after target`, `Expand segment delta`, and `Cue clip padding (ms)` (`default: 300 ms`, range `0..=2000 ms`).
4. **Player Subtitles:** `Show subtitles overlay in player` checkbox.

---

## 3. Phase 2: `PlayerView` Center, NLE Timeline, Zoom, Preview & Hotkeys

### 3.1. Compact Top Bar (`src/ui/player_view.rs`)
Single-row `40px`-class header:
- Left: `← Back`, truncated video filename (full relative path in tooltip), non-blocking probe spinner/retry pill if probing or probe failed.
- Right:
  - **Active Chunk Downloads Popover (`⬇ N chunks ▾`):** replaces the wrapping chip strip underneath the top bar. Shown when chunk downloads are active for the current video; clicking opens a clean popup listing each active chunk range, its progress bar/percentage, and individual `×` Stop button.
  - `Download Full Video` button (or compact progress bar + `Stop`, or `Full 100%` badge).
  - `Peers • MB/s` pill + `⚙ Settings` button.

### 3.2. Video Viewport & Transport Bar
- **Viewport:** Dark cinema frame (`#0A0C0F`) preserving aspect ratio with rounded border, subtle empty-state prompt when no segment is loaded, and optional bottom subtitle overlay.
- **Transport Controls:**
  - Playhead frame-step buttons `◀|` (`StepFrame` `-1` at playhead) and `|▶` (`StepFrame` `+1` at playhead) flanking `▶ Play / ⏸ Pause`.
  - Large monospace readout: `HH:MM:SS.mmm / HH:MM:SS`.
  - **Clip Preview Controls:**
    - `▶ Clip` button (`Shift+Space`): seeks to `clip_start_ms` and plays strictly until `clip_end_ms`, then pauses (or wraps back to `clip_start_ms` when Loop is enabled).
    - `🔁 Loop` toggle: when enabled during clip preview, seamlessly seeks back to `clip_start_ms` upon reaching/passing `clip_end_ms`. (Manual `Play`, `Seek`, or changing segments exits clip-preview mode cleanly without surprise jumps.)
  - **Marker Jump & Mark Buttons:** `Go In` (`[`), `Set In` (`I`), `Set Out` (`O`), `Go Out` (`]`).
  - Right side: volume slider + percentage and audio track selector `ComboBox`.

### 3.3. Global Movie Timeline (`0 .. duration_ms`)
- Top time ruler with evenly spaced tick marks (`00:00`, `00:15`, ...).
- Clear layered track (`30px` height):
  1. Base track (`#0F1115`).
  2. Downloaded segments (`#0E7490` teal; active segment `#0EA5E9` sky; full width at 100%).
  3. Active chunk downloads (pulsing translucent sky fill + diagonal stripes + bottom progress bar + `×` badge / right-click cancel).
  4. Saved clips (`#F59E0B` amber bars along upper band; highlighted for currently edited clip).
  5. Drag-selection overlay (when dragging > 4px) and crisp vertical playhead line.
- Existing click-to-jump/fetch, drag-to-select parallel range, and click-clip-to-open interactions are preserved.

### 3.4. Local NLE Trim Timeline with Zoom & Draggable `In` / `Out` Handles
Replaces the three stacked sliders (`Seek`, `Start`, `End`) with a single unified NLE timeline track for the active segment `[seg_start .. seg_end]`:
- **Zoom & Pan Window (`[local_view_start_ms .. local_view_end_ms]`):**
  - Stored in `PlayerUiState`, initialized to `[seg_start, seg_end]` (or a sensible default window around the playhead/markers when a 100% movie is very long, with one-click `Fit` to view the full range).
  - **Controls:** Mouse wheel over the local timeline zooms in/out anchored around the cursor timestamp (down to a minimum visible span of `2_000 ms`, so frame-level handle dragging stays smooth even on a 2-hour 100% file). Toolbar buttons `-`, `+`, `Fit` (full segment), and `Zoom to Clip` (`[In .. Out]` padded by 15% on each side).
  - Horizontal scrollbar / `Shift+Drag` (or middle-mouse drag) pans the visible window within `[seg_start .. seg_end]`.
- **Direct Track Manipulation:**
  - Clicking/dragging the track body outside the handles scrubs `playhead` (`SeekGlobal`).
  - Dragging the left **`[`** (`In`) handle or right **`]`** (`Out`) handle adjusts `clip_start_ms` / `clip_end_ms` (clamped inside `[seg_start .. seg_end]` with `In < Out`) and sends throttled `SeekGlobal` updates so the video frame previews the cut boundary live.
  - Shaded amber trim highlight spans `[clip_start_ms .. clip_end_ms]` inside the track.
  - Flanking `← -30s` and `+30s →` segment-expansion buttons sit cleanly in the local timeline header (hidden when 100% downloaded).
- **Precision Trim Strip Below Track:**
  - `In`: clickable monospace `HH:MM:SS.mmm` (click switches to inline text edit; `Enter` parses `HH:MM:SS.mmm` / `MM:SS.mmm` / seconds, validates inside segment bounds, and jumps playhead there) + `◀` / `▶` frame-step buttons (`step_marker_frame(MarkerTarget::Start, ...)`).
  - Center: `Clip: X.XX s` badge.
  - `Out`: clickable editable monospace `HH:MM:SS.mmm` + `◀` / `▶` frame-step buttons (`step_marker_frame(MarkerTarget::End, ...)`).

### 3.5. Editing Keyboard Shortcuts (`PlayerView`)
Active whenever `!ui.ctx().egui_wants_keyboard_input()` and `active_segment_id.is_some()`:
- `Space` — Toggle Play / Pause (exits clip-preview mode if paused).
- `Shift+Space` — Start/toggle Clip Preview (`Play In→Out`, honoring Loop toggle).
- `I` — Set `In` at current `player_position_ms` (clamped `< Out`, pushing `Out` forward if needed).
- `O` — Set `Out` at current `player_position_ms` (clamped `> In`, pulling `In` back if needed).
- `[` / `]` — Jump playhead to `clip_start_ms` (`In`) / `clip_end_ms` (`Out`).
- `ArrowLeft` / `ArrowRight` — Step `-1` / `+1` frame at current `player_position_ms` (issues `StepFrame` with `pending_step_target = None`, so `FrameReady` / `StepFrameResult` updates `player_position_ms` and the preview frame without altering `In`/`Out` markers).
- `Shift+ArrowLeft` / `Shift+ArrowRight` — Seek `-1000 ms` / `+1000 ms` within active segment.

*(Note: `StepFrame` in `TorrNReelApp` distinguishes marker steps `MarkerTarget::Start | MarkerTarget::End` vs playhead steps `None`, updating `player_position_ms` and preview frame in both cases.)*

---

## 4. Phase 3: Subtitles Actions, Clips Panel, Invalidation & Clipboard MP4

### 4.1. Left Panel — Subtitles (`src/ui/player_view.rs`)
- **Controls:** Unified subtitle source `ComboBox` (external + embedded), search input with clear button + match counter (`12 / 480`), and **`Follow`** toggle (when enabled, auto-scrolls the subtitle list to keep the active cue centered during playback; scrolling manually pauses auto-follow or respects user scroll cleanly).
- **Readable Cue Cards:**
  - Replaces single-line truncated buttons with compact multi-line cards (`ScrollArea` with dynamic layout or wrapped rows) displaying monospace `[HH:MM:SS]`, coverage indicator (`●` sky dot if covered by a downloaded segment/100% file, `○` muted dot if un-downloaded), and wrapped text with search query substring highlight.
- **Multi-Cue Precision Actions (`Set In`, `Set Out`, `Use as Clip`):**
  - Each cue card exposes three compact action buttons (visible on hover or right-aligned):
    - **`[` (`Set In`)**: sets `clip_start_ms` to `cue.start_ms.saturating_sub(cue_padding_ms)` (clamped within segment/duration).
    - **`]` (`Set Out`)**: sets `clip_end_ms` to `cue.end_ms.saturating_add(cue_padding_ms)` (clamped within segment/duration).
    - **`✂` (`Clip`)**: sets **both** `In` and `Out` to `[cue.start_ms - padding .. cue.end_ms + padding]` in one click.
  - **Uncovered Cue Handling:** If the target cue timestamp is not yet covered by a downloaded segment, clicking `[`, `]`, or `✂` triggers `jump_or_fetch_at` / chunk download and stores a pending cue-marker intent (`PendingCueAction { target_start, target_end, mode }`) so once that segment opens, the `In` / `Out` marker(s) are applied automatically. (Selecting cue 1 as `Set In` and cue 3 as `Set Out` on a downloaded or expanded segment lets users cut multi-sentence dialogue clips effortlessly.)
- **External Subtitle Multi-Select:** Checkboxes remain enabled for external subtitles when not 100% downloaded, with contextual `Download Selected (N)` and `Clear` bar appearing when `N > 0`.

### 4.2. Right Panel — Active Clip Editor & Saved Clips
- **Active Clip Editor Card:**
  - Clip title input + `New Clip` reset button (when editing an existing clip).
  - Monospace range & duration (`HH:MM:SS.mmm – HH:MM:SS.mmm • X.XX s`) + active audio track label (`Audio: Track 1 (en, aac)`).
  - Primary actions:
    - `Save Markers` — creates/updates `ClipRecord` in `state.json` without encoding.
    - `Export MP4` — creates/updates `ClipRecord` and encodes `.mp4` to `<clips_dir>/<filename>.mp4`.
    - **`Copy MP4`** — copies the `.mp4` file itself to the OS clipboard (see §4.3).
  - Utility button: `Open Folder` (opens `clips_dir`).
  - Inline progress bar when export or clipboard preparation is running for the active clip.

### 4.3. `ClipRecord` Lifecycle, Non-Destructive Invalidation, and OS Clipboard Copy

#### Data Model Updates (`src/model.rs`)
`ClipRecord` gains two backwards-compatible `#[serde(default)]` fields:
```rust
pub struct ClipRecord {
    pub id: String,
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub audio_stream_index: usize,
    pub exported_mp4_path: Option<PathBuf>,
    #[serde(default)]
    pub export_outdated: bool,
    #[serde(default)]
    pub copied_to_clipboard: bool,
    pub updated_at: DateTime<Utc>,
}
```
And `ProjectStore` exposes `<app_data>/clipboard_cache/<clip_id>.mp4` (plus startup/delete cleanup helpers; startup does NOT aggressively delete valid `clipboard_cache/` files referenced by `copied_to_clipboard == true` clips unless the clip was deleted, or orphaned `.tmp` files).

#### Non-Destructive Invalidation Rule
- Previously, editing `start_ms`, `end_ms`, or `audio_stream_index` cleared `exported_mp4_path = None`.
- **New behavior:** When saving changes to an existing `ClipRecord` whose `start_ms`, `end_ms`, or `audio_stream_index` changed:
  - **Do NOT delete** the existing `.mp4` file on disk and **keep** `exported_mp4_path` intact (so the user retains the older export and can still reveal it).
  - If `exported_mp4_path.is_some()`, set **`export_outdated = true`**.
  - Set **`copied_to_clipboard = false`** (any previously cached clipboard render for the old bounds is stale and removed if present).
- When `Export MP4` completes successfully:
  - Updates `exported_mp4_path = Some(out_path)`, sets `export_outdated = false`, and sets `copied_to_clipboard = false` (per requirement: clips saved on disk do not show a separate copied badge).

#### `Copy MP4` Workflow (`src/clipboard.rs` + `src/app.rs`)
Clicking **`Copy MP4`** (from either the Active Clip Editor or a Saved Clip card):
1. Ensures the clip entity is saved/updated in `state.json` & `library.json` (if invoked from the Active Clip Editor, behaves like `Save Markers` first so the clip entity always exists in the project).
2. **Fast Path (already exported & up-to-date):** If `exported_mp4_path` is `Some(path)`, `export_outdated == false`, and `path.is_file()`:
   - Immediately writes `path` as a file object to the OS clipboard (`CF_HDROP` via Win32 `OpenClipboard`/`EmptyClipboard`/`SetClipboardData` on Windows; `NSPasteboard` file URL on macOS).
   - Does **not** set `copied_to_clipboard = true` — status stays `Exported`.
3. **Render-to-Clipboard-Cache Path (unsaved to disk, missing file, or `export_outdated == true`):**
   - Verifies a downloaded segment (or 100% file) covers `[clip.start_ms, clip.end_ms]` (otherwise shows localized error banner prompting to expand/download).
   - Runs `clip_exporter::export_clip` in the background outputting to `<app_data>/clipboard_cache/<clip_id>.mp4` (via atomic temp `.tmp.mp4` -> rename so partial files never pollute cache).
   - On completion (on the UI thread / main thread or dedicated clipboard helper): places the cached `.mp4` file into the OS clipboard (`CF_HDROP` / `NSPasteboard`).
   - Marks `copied_to_clipboard = true` on `ClipRecord` and persists `state.json` (while preserving `exported_mp4_path` / `export_outdated` untouched if an older disk export existed).
   - Displays a brief toast/badge confirmation (`Copied to clipboard`).

#### Saved Clips Status Badges & Actions
Each Saved Clip card displays a clear single primary status:
- **Green `Exported`**: `exported_mp4_path` exists and `!export_outdated` -> actions: `Jump`, `▶`, `Copy MP4`, `Reveal`, `Delete`.
- **Yellow `Outdated MP4`**: `exported_mp4_path` exists and `export_outdated` -> actions: `Jump`, `▶`, `Re-export`, `Copy MP4`, `Reveal`, `Delete`.
- **Sky/Indigo `Copied`**: `copied_to_clipboard` (and no up-to-date disk export) -> actions: `Jump`, `▶`, `Copy MP4` (re-copies cached file instantly if present), `Export MP4`, `Delete`.
- **Yellow `File missing`**: `exported_mp4_path` was set but file is gone from disk -> actions: `Jump`, `▶`, `Re-export`, `Copy MP4`, `Delete`.
- **Muted `Markers`**: neither exported nor copied -> actions: `Jump`, `▶`, `Export MP4`, `Copy MP4`, `Delete`.
- Clicking `Delete` on a Saved Clip opens a concise confirmation modal (`Cancel` / `Delete Clip`). Confirming removes the `ClipRecord` from `state.json` & `library.json` and deletes `<clipboard_cache>/<clip_id>.mp4` if present, while leaving any user-exported `.mp4` files in `clips/` intact on disk.

---

## 5. Error Handling & Edge Cases
- **System Fonts Missing/Unreadable:** `FontSource::System` and `FontSource::OpenDyslexic` always chain `Bundled` fallback fonts so Cyrillic and special symbols never render as tofu (`□`).
- **Clip Preview Bounds:** If the user switches segments, seeks manually outside `[In .. Out]`, or deletes the active clip while `preview_playing` is active, clip-preview mode exits gracefully.
- **Clipboard Failures:** If `OpenClipboard` (e.g. another app holds the Windows clipboard briefly) fails, retry briefly once/twice or report a non-modal error banner while still keeping the `ClipRecord` entity saved.
- **Missing Coverage on Cue Cut or Copy MP4:** Shows a non-blocking localized banner telling the user to expand/download the covering range (or automatically initiates segment download for cue cut actions).
- **Export / Clipboard Concurrency:** `exporting_clips` tracks both disk exports and clipboard-cache encodes per `clip_id` (storing operation kind `Export | Clipboard` + progress `0.0..1.0`) so two concurrent exports cannot race on the same `clip_id`.

---

## 6. Testing Strategy
- **Unit Tests:**
  - `AppSettings` / `SettingsDraft` round-trip with `language`, `font_source` (`Bundled`, `System`, `OpenDyslexic`), and `cue_padding_ms`, plus deserialization of legacy `settings.json` without new fields.
  - `ui::i18n`: completeness & non-empty assertions for both `En` and `Ru`.
  - `ui::theme`: `build_fonts` verification for `Bundled`, `System` (with fallback), and `OpenDyslexic`.
  - Pure filtering & sorting functions for `LibraryView` (`Recent`, `Name`, `CacheSize`, `Clips`) and `FilesView` (`All`, `Cached`, `Clipped`).
  - Local NLE timeline coordinate mapping, zoom clamping (`>= 2_000 ms` min span), pan clamping, handle drag constraints (`In < Out`), and timecode parser (`HH:MM:SS.mmm`, `MM:SS.mmm`, seconds).
  - `ClipRecord` state transitions: `save_active_clip` preserving `exported_mp4_path` with `export_outdated = true` on parameter change; `Export MP4` clearing `export_outdated` & `copied_to_clipboard`; `Copy MP4` marking `copied_to_clipboard = true` only when not already exported to disk; backward compatibility deserializing old `state.json`.
  - Cue marker calculations (`Set In`, `Set Out`, `Use as Clip` with `cue_padding_ms` and clamping).
- **Integration / Platform Verification:**
  - `cargo test` full suite pass after each phase.
  - Manual Windows desktop verification of `Bundled`/`System`/`OpenDyslexic` switching, `EN`/`RU` switching, `.torrent` drag-and-drop, zoomable NLE handle dragging, `Play In→Out` loop, hotkeys, multi-cue cutting, and `Ctrl+V` pasting of copied `.mp4` clips into Windows Explorer / messenger.
