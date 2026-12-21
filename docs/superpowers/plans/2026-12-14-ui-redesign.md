# TorrNReel UI/UX Redesign & Precision Clipping Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Overhaul the entire TorrNReel desktop UI (`LibraryView`, `FilesView`, `Settings`, and `PlayerView`) with an NLE Graphite theme, EN/RU localization, selectable fonts (`Bundled`/`System`/`OpenDyslexic`), a zoomable NLE trim timeline with preview playback & hotkeys, multi-cue subtitle cutting, non-destructive MP4 invalidation, and OS clipboard `.mp4` copying.

**Architecture:** Implemented in 3 sequential phases sharing one design system (`src/ui/theme.rs`, `src/ui/i18n.rs`, `src/ui/components.rs`). `AppSettings` and `ClipRecord` gain backwards-compatible `#[serde(default)]` fields (`language`, `font_source`, `cue_padding_ms`, `export_outdated`, `copied_to_clipboard`), `MediaPlayerHandle`/`TorrNReelApp` add playhead stepping, clip preview looping, and pending cue-cut intents, and `src/clipboard.rs` handles native `.mp4` file-drop clipboard writes (`CF_HDROP` on Windows via `clipboard-win`, `NSPasteboard`/`osascript` on macOS).

**Tech Stack:** Rust (edition 2024), `eframe` / `egui` `0.38.0`, `serde` / `serde_json`, `rfd`, `tokio`, `clipboard-win = "5"` (Windows, already in `Cargo.lock`), `osascript` (macOS).

**Spec:** `docs/superpowers/specs/2026-12-14-ui-redesign-design.md`

## Global Constraints

- **Platform & Stack:** Rust edition 2024, `eframe` `0.38.0` (`egui::Panel::left/right/top/bottom`, `egui::CentralPanel`, `egui::Popup` — NOT deprecated `SidePanel`/`TopBottomPanel`).
- **Git Workflow:** Work directly in `d:\wrk\torrnreel` on branch `feat/ui-redesign` (do NOT use `git worktree`).
- **Backwards Compatibility:** All new fields in `AppSettings` and `ClipRecord` MUST use `#[serde(default)]` so existing `settings.json` and `state.json` files deserialize cleanly.
- **Theme Palette (NLE Graphite):** Window `#111317`, elevated panels `#181B21`, cards/rows `#1D2129` (hover `#232833`), inputs `#0F1115`, `1px` borders `#2A303B`, primary accent `#0284C7` / `#38BDF8`, inactive segment `#0E7490`, clips/markers `#F59E0B` / `#FBBF24`, success `#4ADE80`, warning `#FACC15`, danger `#F87171`, muted text `#8B95A5`.
- **Fonts:** `FontSource::Bundled` (OFL `Inter` + `JetBrains Mono`), `FontSource::System` (Windows `segoeui.ttf` + `consola.ttf`, macOS `SFNS.ttf`/`Arial.ttf` + `Menlo.ttc` with `Bundled` fallback), `FontSource::OpenDyslexic` (OFL `OpenDyslexic-Regular.otf` + `Bundled` fallback for Cyrillic + `JetBrains Mono`). Font switching applies dynamically via `ctx.set_fonts(...)` without restart.
- **Localization:** `Language::En` (default) and `Language::Ru`. Language selector lives inside **Settings only** (NOT in the top header).
- **FilesView Filter Label:** Quick filter pills must be `All`, `Cached`, and `Clipped` (localized in RU).
- **Non-Destructive MP4 Invalidation:** Editing `start_ms`, `end_ms`, or `audio_stream_index` of an already-exported `ClipRecord` must NOT delete the `.mp4` file on disk or clear `exported_mp4_path`; set `export_outdated = true` and `copied_to_clipboard = false`.
- **Clipboard MP4 Rules:** Copies the actual `.mp4` file (`CF_HDROP` / `POSIX file`). If an up-to-date `exported_mp4_path` exists on disk, copy it immediately and keep `copied_to_clipboard = false` (no copied badge for disk-saved clips). Otherwise save `ClipRecord` in `state.json`, encode to `<app_data>/clipboard_cache/<clip_id>.mp4`, copy to OS clipboard, and set `copied_to_clipboard = true`.

---

## Phase 1: Design System, Fonts, Localization, Library, Files & Settings

### Task 1: Model Extensions, Clipboard Cache Paths & Bundled OFL Fonts

**Files:**
- Create: `assets/fonts/Inter-Variable.ttf`
- Create: `assets/fonts/JetBrainsMono-Regular.ttf`
- Create: `assets/fonts/OpenDyslexic-Regular.otf`
- Modify: `src/model.rs:60-114`
- Modify: `src/project_store.rs:70-199`

**Interfaces:**
- Produces:
  - `model::Language { En, Ru }` (`Default = En`)
  - `model::FontSource { Bundled, System, OpenDyslexic }` (`Default = Bundled`)
  - `AppSettings::{language, font_source, cue_padding_ms}` (`cue_padding_ms` default `300`)
  - `ClipRecord::{export_outdated, copied_to_clipboard}` (both `bool`, `#[serde(default)]`)
  - `ProjectStore::clipboard_cache_dir(&self) -> PathBuf`
  - `ProjectStore::clipboard_clip_path(&self, clip_id: &str) -> PathBuf`
  - `ProjectStore::remove_clipboard_clip(&self, clip_id: &str)`
  - `ProjectStore::cleanup_orphaned_tmp_clipboard_clips(&self) -> Result<usize, StoreError>`

- [ ] **Step 1: Download verified OFL fonts into `assets/fonts/`**

Run:
```powershell
New-Item -ItemType Directory -Force -Path "assets/fonts" | Out-Null
curl.exe -fsSL "https://raw.githubusercontent.com/google/fonts/main/ofl/inter/Inter%5Bopsz%2Cwght%5D.ttf" -o "assets/fonts/Inter-Variable.ttf"
curl.exe -fsSL "https://raw.githubusercontent.com/JetBrains/JetBrainsMono/master/fonts/ttf/JetBrainsMono-Regular.ttf" -o "assets/fonts/JetBrainsMono-Regular.ttf"
curl.exe -fsSL "https://raw.githubusercontent.com/antijingoist/opendyslexic/main/compiled/OpenDyslexic-Regular.otf" -o "assets/fonts/OpenDyslexic-Regular.otf"
Get-ChildItem "assets/fonts" | Select-Object Name, Length
```
Expected: 3 non-empty font files in `assets/fonts/`.

- [ ] **Step 2: Write failing unit tests in `src/model.rs` and `src/project_store.rs`**

Add to `src/model.rs` (`#[cfg(test)] mod tests`):
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_settings_and_clip_record_deserialize_with_defaults() {
        let legacy_settings_json = r#"{
            "cache_dir_override": null,
            "export_dir_override": null,
            "initial_chunk_before_ms": 15000,
            "initial_chunk_after_ms": 30000,
            "expand_delta_ms": 30000
        }"#;
        let parsed: AppSettings = serde_json::from_str(legacy_settings_json).unwrap();
        assert_eq!(parsed.language, Language::En);
        assert_eq!(parsed.font_source, FontSource::Bundled);
        assert_eq!(parsed.cue_padding_ms, 300);
        assert!(!parsed.show_subtitles_in_player);

        let legacy_clip_json = r#"{
            "id": "clip-1",
            "title": "Scene",
            "start_ms": 1000,
            "end_ms": 5000,
            "audio_stream_index": 0,
            "exported_mp4_path": null,
            "updated_at": "2026-12-13T12:00:00Z"
        }"#;
        let clip: ClipRecord = serde_json::from_str(legacy_clip_json).unwrap();
        assert!(!clip.export_outdated);
        assert!(!clip.copied_to_clipboard);
    }
}
```
And add to `src/project_store.rs` tests:
```rust
#[test]
fn clipboard_cache_paths_and_tmp_cleanup_preserve_ready_clips() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::with_root(tmp.path().to_path_buf()).unwrap();
    let cache_dir = store.clipboard_cache_dir();
    std::fs::create_dir_all(&cache_dir).unwrap();

    let ready = store.clipboard_clip_path("clip-1");
    let orphan_tmp = cache_dir.join("clip-2.tmp.mp4");
    std::fs::write(&ready, b"mp4").unwrap();
    std::fs::write(&orphan_tmp, b"partial").unwrap();

    let removed = store.cleanup_orphaned_tmp_clipboard_clips().unwrap();
    assert_eq!(removed, 1);
    assert!(ready.exists());
    assert!(!orphan_tmp.exists());

    store.remove_clipboard_clip("clip-1");
    assert!(!ready.exists());
}
```

- [ ] **Step 3: Run tests to verify failure**

Run: `cargo test --lib model::tests project_store::tests`
Expected: FAIL because `Language`, `FontSource`, `cue_padding_ms`, `export_outdated`, `copied_to_clipboard`, and `clipboard_cache_dir` do not exist yet.

- [ ] **Step 4: Implement model fields and `ProjectStore` helpers**

In `src/model.rs`:
- Add `Language` (`En`, `Ru`), `FontSource` (`Bundled`, `System`, `OpenDyslexic`) enums with `#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)] #[serde(rename_all = "snake_case")]`.
- Add `#[serde(default)] pub export_outdated: bool` and `#[serde(default)] pub copied_to_clipboard: bool` to `ClipRecord`.
- Add `#[serde(default)] pub language: Language`, `#[serde(default)] pub font_source: FontSource`, and `#[serde(default = "default_cue_padding_ms")] pub cue_padding_ms: u64` (`fn default_cue_padding_ms() -> u64 { 300 }`) to `AppSettings` and `AppSettings::default()`.
- Update every existing struct literal constructing `ClipRecord` or `AppSettings` across `src/` and `tests/` if needed (check compiler errors; `..Default::default()` or explicit fields).

In `src/project_store.rs`:
- Implement `clipboard_cache_dir(&self) -> PathBuf` returning `self.root.join("clipboard_cache")`.
- Implement `clipboard_clip_path(&self, clip_id: &str) -> PathBuf` sanitizing `clip_id` (alphanumeric/`-`/`_`) + `.mp4`.
- Implement `remove_clipboard_clip(&self, clip_id: &str)` ignoring `NotFound`.
- Implement `cleanup_orphaned_tmp_clipboard_clips(&self) -> Result<usize, StoreError>` removing files ending in `.tmp.mp4` inside `clipboard_cache_dir`.
- Call `cleanup_orphaned_tmp_clipboard_clips()` in `src/main.rs` on startup alongside `cleanup_orphaned_tmp_segments`.

- [ ] **Step 5: Run tests and check build**

Run: `cargo test --lib`
Expected: PASS (all lib tests pass).

- [ ] **Step 6: Commit**

```powershell
git add assets/fonts src/model.rs src/project_store.rs src/main.rs src/app.rs tests/
git commit -m "feat: add UI redesign settings, clip status fields, clipboard cache paths, and OFL fonts"
```

---

### Task 2: NLE Graphite Theme, Dynamic Font Builder & Typed Localization

**Files:**
- Create: `src/ui/theme.rs`
- Create: `src/ui/i18n.rs`
- Modify: `src/ui/mod.rs`
- Modify: `src/app.rs:299-410`

**Interfaces:**
- Produces:
  - `ui::theme::BG_WINDOW`, `BG_PANEL`, `BG_CARD`, `BG_CARD_HOVER`, `BG_INPUT`, `BORDER`, `ACCENT`, `ACCENT_BRIGHT`, `SEGMENT_TEAL`, `CLIP_AMBER`, `CLIP_AMBER_DIM`, `SUCCESS`, `WARNING`, `DANGER`, `TEXT_PRIMARY`, `TEXT_MUTED` (`egui::Color32`)
  - `ui::theme::apply(ctx: &egui::Context, font_source: FontSource)`
  - `ui::theme::apply_fonts(ctx: &egui::Context, font_source: FontSource)`
  - `ui::theme::build_fonts(font_source: FontSource) -> egui::FontDefinitions`
  - `ui::i18n::Strings` struct (`pub fn tr(lang: Language) -> &'static Strings`) and dynamic formatters for parameterized labels (e.g. `remove_cache_button(lang, size_str)`, `download_selected(lang, count)`).

- [ ] **Step 1: Write failing tests for `ui::theme::build_fonts` and `ui::i18n::tr`**

In `src/ui/theme.rs` (`#[cfg(test)]`):
```rust
#[cfg(test)]
mod tests {
    use super::build_fonts;
    use crate::model::FontSource;

    #[test]
    fn build_fonts_populates_proportional_and_monospace_for_all_sources() {
        for source in [FontSource::Bundled, FontSource::System, FontSource::OpenDyslexic] {
            let defs = build_fonts(source);
            let prop = defs.families.get(&egui::FontFamily::Proportional).unwrap();
            let mono = defs.families.get(&egui::FontFamily::Monospace).unwrap();
            assert!(!prop.is_empty(), "Proportional empty for {source:?}");
            assert!(!mono.is_empty(), "Monospace empty for {source:?}");
            for font_name in prop.iter().chain(mono.iter()) {
                assert!(defs.font_data.contains_key(font_name), "missing font_data {font_name}");
            }
        }
    }
}
```
And in `src/ui/i18n.rs` (`#[cfg(test)]`):
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Language;

    #[test]
    fn en_and_ru_strings_are_non_empty_and_distinct() {
        let en = tr(Language::En);
        let ru = tr(Language::Ru);
        assert!(!en.library_title.is_empty());
        assert!(!ru.library_title.is_empty());
        assert_ne!(en.settings_title, ru.settings_title);
        assert_eq!(en.files_filter_clipped, "Clipped");
        assert!(!ru.files_filter_clipped.is_empty());
        assert!(!en.copy_mp4.is_empty());
        assert!(!ru.copy_mp4.is_empty());
    }
}
```

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --lib ui::theme ui::i18n`
Expected: FAIL (`module not found`).

- [ ] **Step 3: Implement `src/ui/theme.rs`, `src/ui/i18n.rs`, and wire into `src/ui/mod.rs` & `src/app.rs`**

Key implementation rules for `src/ui/theme.rs`:
- Embed `INTER_BYTES` (`../../assets/fonts/Inter-Variable.ttf`), `JB_MONO_BYTES` (`../../assets/fonts/JetBrainsMono-Regular.ttf`), `OPENDYSLEXIC_BYTES` (`../../assets/fonts/OpenDyslexic-Regular.otf`) via `include_bytes!`.
- `build_fonts(font_source)`: start from `egui::FontDefinitions::default()`, insert `"inter"` and `"jetbrains_mono"` always as fallback base.
  - `Bundled`: prepend `"inter"` to `Proportional`, `"jetbrains_mono"` to `Monospace`.
  - `OpenDyslexic`: insert `"opendyslexic"`, prepend `["opendyslexic", "inter"]` to `Proportional` (so Cyrillic always renders cleanly via `inter`), prepend `"jetbrains_mono"` to `Monospace`.
  - `System`: probe OS candidate paths (`C:\Windows\Fonts\segoeui.ttf`, `C:\Windows\Fonts\consola.ttf` on Windows; `/System/Library/Fonts/SFNS.ttf`, `/System/Library/Fonts/Supplemental/Arial.ttf`, `/System/Library/Fonts/Menlo.ttc` on macOS). Read via `std::fs::read`; if non-empty, insert `"system_ui"` / `"system_mono"` and prepend before `"inter"` / `"jetbrains_mono"`; if not found or unreadable, log `tracing::warn!` and fall back to `"inter"` / `"jetbrains_mono"`.
- `apply(ctx, font_source)`: configure `egui::Visuals::dark()` with NLE Graphite palette, `CornerRadius::same(6)` for widgets/windows, `item_spacing = vec2(8.0, 6.0)`, `button_padding = vec2(10.0, 5.0)`, `text_styles` scaled cleanly (`Heading` 18px, `Body` 13.5px, `Button` 13px, `Small` 11.5px, `Monospace` 13px), and call `apply_fonts(ctx, font_source)`.
- In `TorrNReelApp::new`: call `ui::theme::apply(&cc.egui_ctx, settings.font_source)`.
- In `TorrNReelApp::save_settings_from_draft`: if `font_source` changed, call `ui::theme::apply_fonts(&self.egui_ctx, self.settings.font_source)`.

- [ ] **Step 4: Run tests**

Run: `cargo test --lib ui::theme ui::i18n`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add src/ui/theme.rs src/ui/i18n.rs src/ui/mod.rs src/app.rs
git commit -m "feat: add NLE Graphite theme, bundled/system/OpenDyslexic fonts, and EN/RU i18n"
```

---

### Task 3: Shared UI Components & Redesigned Settings Modal

**Files:**
- Create: `src/ui/components.rs`
- Modify: `src/ui/mod.rs`
- Modify: `src/app.rs:388-406`

**Interfaces:**
- Produces:
  - `ui::components::BadgeTone { Neutral, Sky, Amber, Green, Yellow, Red }`
  - `ui::components::badge(ui: &mut egui::Ui, text: &str, tone: BadgeTone)`
  - `ui::components::primary_button(ui: &mut egui::Ui, enabled: bool, label: &str) -> egui::Response`
  - `ui::components::ghost_button(ui: &mut egui::Ui, enabled: bool, label: &str) -> egui::Response`
  - `ui::components::danger_button(ui: &mut egui::Ui, enabled: bool, label: &str) -> egui::Response`
  - `ui::components::search_input(ui: &mut egui::Ui, query: &mut String, hint: &str, clear_label: &str, width: f32) -> bool` (returns true if changed/cleared)
  - `ui::components::card_frame(ui: &egui::Ui) -> egui::Frame`
  - `ui::components::empty_state(ui: &mut egui::Ui, title: &str, body: &str, action_label: Option<&str>) -> bool`
  - `SettingsDraft::{language, font_source, cue_padding_ms}`

- [ ] **Step 1: Write failing test for `SettingsDraft` with new fields**

Update `settings_draft_roundtrips_app_settings` in `src/ui/mod.rs`:
```rust
#[test]
fn settings_draft_roundtrips_app_settings() {
    let original = AppSettings {
        cache_dir_override: Some(PathBuf::from("D:/cache")),
        export_dir_override: None,
        initial_chunk_before_ms: 12_000,
        initial_chunk_after_ms: 45_000,
        expand_delta_ms: 20_000,
        show_subtitles_in_player: true,
        language: crate::model::Language::Ru,
        font_source: crate::model::FontSource::OpenDyslexic,
        cue_padding_ms: 450,
    };
    let mut draft = SettingsDraft::from(&original);
    assert_eq!(draft.language, crate::model::Language::Ru);
    assert_eq!(draft.font_source, crate::model::FontSource::OpenDyslexic);
    assert_eq!(draft.cue_padding_ms, 450);

    draft.export_dir_override = "  D:/exports  ".to_string();
    let converted = draft.to_app_settings();
    assert_eq!(converted.language, crate::model::Language::Ru);
    assert_eq!(converted.font_source, crate::model::FontSource::OpenDyslexic);
    assert_eq!(converted.cue_padding_ms, 450);
}
```

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test --lib ui::tests::settings_draft_roundtrips_app_settings`
Expected: FAIL (missing `language`, `font_source`, `cue_padding_ms` on `SettingsDraft`).

- [ ] **Step 3: Implement `src/ui/components.rs` and update `show_settings_modal` in `src/ui/mod.rs`**

- Create `src/ui/components.rs` with clean, reusable NLE Graphite helpers (`badge`, `primary_button`, `ghost_button`, `danger_button`, `search_input`, `card_frame`, `empty_state`, `app_header_bar`).
- Update `SettingsDraft` in `src/ui/mod.rs` to include `language`, `font_source`, and `cue_padding_ms` (clamped `0..=2000`).
- Redesign `show_settings_modal(ctx, app)` with 4 card sections using `ui::i18n::tr(app.settings.language)`:
  1. **Interface & Fonts**: Language selector (`English` / `Русский` — NO language switcher in app header) + Font selector (`Bundled` / `System` / `OpenDyslexic`).
  2. **Storage Folders**: Cache dir override + Export dir override + actual path labels + restart note.
  3. **Chunk & Cue Windows**: `initial_chunk_before_secs`, `initial_chunk_after_secs`, `expand_delta_secs`, `cue_padding_ms`.
  4. **Player Subtitles**: `show_subtitles_in_player`.
- Also localize the global error banner in `src/app.rs` (`Error:` / `Dismiss`).

- [ ] **Step 4: Run tests**

Run: `cargo test --lib ui::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add src/ui/components.rs src/ui/mod.rs src/app.rs
git commit -m "feat: add shared UI components and redesign Settings modal with language and font selectors"
```

---

### Task 4: Redesign `LibraryView` and `FilesView`

**Files:**
- Modify: `src/ui/library_view.rs`
- Modify: `src/ui/files_view.rs`
- Modify: `src/app.rs:252-355, 511-640`

**Interfaces:**
- Consumes: `ui::theme`, `ui::i18n`, `ui::components`
- Produces:
  - `library_view::LibrarySort { Recent, Name, CacheSize, Clips }`
  - `library_view::LibraryUiState { search_query, sort_by, pending_remove_hash }`
  - `library_view::filter_and_sort_library(entries, cache_bytes_by_hash, query, sort_by) -> Vec<TorrentEntry>`
  - `files_view::FilesFilter { All, Cached, Clipped }`
  - `files_view::FilesUiState { search_query, filter }`
  - `files_view::filter_video_files<'a>(videos, torrent_state, query, filter) -> Vec<&'a TorrentFileInfo>`

- [ ] **Step 1: Write failing unit tests for `LibraryView` and `FilesView` filtering/sorting**

In `src/ui/library_view.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::{LibrarySort, filter_and_sort_library};
    use crate::model::{TorrentEntry, TorrentSource};
    use chrono::{Duration, Utc};
    use std::collections::HashMap;

    #[test]
    fn library_filter_and_sort_orders_by_recent_name_cache_and_clips() {
        let now = Utc::now();
        let make = |hash: &str, name: &str, mins_ago: i64, clips: usize| TorrentEntry {
            info_hash: hash.to_string(),
            name: name.to_string(),
            source: TorrentSource::Magnet { uri: format!("magnet:?xt=urn:btih:{hash}") },
            added_at: now - Duration::minutes(mins_ago),
            last_opened_at: now - Duration::minutes(mins_ago),
            video_count: 2,
            clip_count: clips,
        };
        let entries = vec![
            make("h1", "Zebra Movie", 30, 1),
            make("h2", "Alpha Series", 5, 4),
            make("h3", "Beta Clip Pack", 60, 2),
        ];
        let cache = HashMap::from([("h1".into(), 500), ("h2".into(), 100), ("h3".into(), 900)]);

        let recent = filter_and_sort_library(&entries, &cache, "", LibrarySort::Recent);
        assert_eq!(recent.iter().map(|e| e.info_hash.as_str()).collect::<Vec<_>>(), vec!["h2", "h1", "h3"]);

        let by_name = filter_and_sort_library(&entries, &cache, "", LibrarySort::Name);
        assert_eq!(by_name.iter().map(|e| e.info_hash.as_str()).collect::<Vec<_>>(), vec!["h2", "h3", "h1"]);

        let by_cache = filter_and_sort_library(&entries, &cache, "", LibrarySort::CacheSize);
        assert_eq!(by_cache.iter().map(|e| e.info_hash.as_str()).collect::<Vec<_>>(), vec!["h3", "h1", "h2"]);

        let filtered = filter_and_sort_library(&entries, &cache, "alpha", LibrarySort::Recent);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].info_hash, "h2");
    }
}
```
And in `src/ui/files_view.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::{FilesFilter, filter_video_files};
    use crate::model::{ClipRecord, FileKind, SegmentRecord, TorrentFileInfo, TorrentState, VideoFileState};
    use chrono::Utc;
    use std::path::PathBuf;

    #[test]
    fn files_filter_supports_all_cached_clipped_and_search() {
        let videos = vec![
            TorrentFileInfo { file_id: 0, relative_path: PathBuf::from("S01/E01.mkv"), size_bytes: 100, kind: FileKind::Video },
            TorrentFileInfo { file_id: 1, relative_path: PathBuf::from("S01/E02.mkv"), size_bytes: 200, kind: FileKind::Video },
            TorrentFileInfo { file_id: 2, relative_path: PathBuf::from("Extras/Bonus.mkv"), size_bytes: 50, kind: FileKind::Video },
        ];
        let state = TorrentState {
            info_hash: "abc".into(),
            videos: vec![
                VideoFileState {
                    file_id: 0, relative_path: PathBuf::from("S01/E01.mkv"), size_bytes: 100,
                    probe: None, selected_subtitle_file_id: None, selected_embedded_subtitle_index: None,
                    is_fully_downloaded: false,
                    segments: vec![SegmentRecord { id: "s1".into(), start_ms: 0, end_ms: 1000, file_name: "s1.mkv".into() }],
                    clips: vec![],
                },
                VideoFileState {
                    file_id: 1, relative_path: PathBuf::from("S01/E02.mkv"), size_bytes: 200,
                    probe: None, selected_subtitle_file_id: None, selected_embedded_subtitle_index: None,
                    is_fully_downloaded: true, segments: vec![],
                    clips: vec![ClipRecord { id: "c1".into(), title: "Clip".into(), start_ms: 0, end_ms: 500, audio_stream_index: 0, exported_mp4_path: None, export_outdated: false, copied_to_clipboard: false, updated_at: Utc::now() }],
                },
            ],
        };

        assert_eq!(filter_video_files(&videos, Some(&state), "", FilesFilter::All).len(), 3);
        assert_eq!(filter_video_files(&videos, Some(&state), "", FilesFilter::Cached).iter().map(|v| v.file_id).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(filter_video_files(&videos, Some(&state), "", FilesFilter::Clipped).iter().map(|v| v.file_id).collect::<Vec<_>>(), vec![1]);
        assert_eq!(filter_video_files(&videos, Some(&state), "bonus", FilesFilter::All).iter().map(|v| v.file_id).collect::<Vec<_>>(), vec![2]);
    }
}
```

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --lib ui::library_view ui::files_view`
Expected: FAIL.

- [ ] **Step 3: Implement `LibraryView`, `FilesView`, and wire `LibraryUiState` / `FilesUiState` in `src/app.rs`**

- Replace `delete_cache_on_remove` in `TorrNReelApp` with `library_ui: LibraryUiState` and `files_ui: FilesUiState`. Reset `files_ui` when opening a torrent or navigating back to library.
- Implement `library_view::show`:
  - `app_header_bar`: `TorrNReel` brand left, `⚙ Settings` right (NO language toggle).
  - Unified Add-Torrent card + drag-and-drop `.torrent` detection (`ctx.input(|i| ... hovered_files / dropped_files)` when `app.screen == Screen::Library && !app.settings_open && app.library_ui.pending_remove_hash.is_none() && app.opening_torrent.is_none()`). Show localized error if dropped files have no `.torrent`.
  - Search & sort toolbar (`Recent`, `Name`, `CacheSize`, `Clips`).
  - Wide card rows (Option A): full-width title, hover tooltip with `info_hash` + source, pills for videos/cache/clips/last-opened, `Open` (primary) and `Remove` (danger) right-aligned.
  - Empty library onboarding card & no-match filter card with `Reset filter`.
  - `confirm_modal` for `pending_remove_hash`: `Cancel`, `Remove from library` (`delete_cache = false`), `Remove & Delete Cache (<size>)` (`delete_cache = true`). Auto-close if hash no longer exists in `app.library`.
- Implement `files_view::show`:
  - `app_header_bar`: breadcrumbs `← Library / <Torrent Name>`, peer/speed pill, `Settings`.
  - Search input + filter pills `All (N)`, `Cached (K)`, `Clipped (M)` (using `tr(lang).files_filter_clipped`).
  - Rich file row cards (Option A): muted folder path above bold filename, size, duration, segments/clips badges, full download progress bar / `Full 100%` badge, `Download Full` / `Stop` + `Open` buttons (clicking the card title also opens the video).

- [ ] **Step 4: Run tests**

Run: `cargo test --lib`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add src/ui/library_view.rs src/ui/files_view.rs src/app.rs
git commit -m "feat: redesign LibraryView and FilesView with search, filters, drag-drop, and safe removal modal"
```

---

## Phase 2: `PlayerView` Center, Zoomable NLE Timeline, Preview & Hotkeys

### Task 5: Playhead Frame Stepping, Clip Preview Loop & Timecode Parsing

**Files:**
- Modify: `src/app.rs:1417-1425, 2095-2130`
- Modify: `src/ui/player_view.rs:23-105`

**Interfaces:**
- Produces:
  - `PlayerUiState::{preview_playing: bool, preview_loop: bool, local_view_start_ms: u64, local_view_end_ms: u64, editing_timecode: Option<MarkerTarget>, timecode_input: String}`
  - `TorrNReelApp::step_playhead_frame(&mut self, delta_frames: i32)`
  - `TorrNReelApp::start_clip_preview(&mut self)`
  - `TorrNReelApp::stop_clip_preview(&mut self)`
  - `player_view::parse_timecode_ms(raw: &str) -> Option<u64>`
  - `player_view::apply_preview_position(preview_playing: bool, preview_loop: bool, pos_ms: u64, clip_start_ms: u64, clip_end_ms: u64) -> PreviewAction` (`None | LoopTo(u64) | PauseAt(u64)`)

- [ ] **Step 1: Write failing unit tests in `src/ui/player_view.rs`**

```rust
#[test]
fn parse_timecode_ms_accepts_hms_ms_and_seconds() {
    assert_eq!(parse_timecode_ms("01:02:03.450"), Some(3_723_450));
    assert_eq!(parse_timecode_ms("02:03.500"), Some(123_500));
    assert_eq!(parse_timecode_ms("02:03"), Some(123_000));
    assert_eq!(parse_timecode_ms("45.25"), Some(45_250));
    assert_eq!(parse_timecode_ms("12"), Some(12_000));
    assert_eq!(parse_timecode_ms("bad"), None);
    assert_eq!(parse_timecode_ms("00:75:00"), None);
}

#[test]
fn apply_preview_position_loops_or_pauses_at_out() {
    assert_eq!(
        apply_preview_position(true, false, 14_999, 10_000, 15_000),
        PreviewAction::None
    );
    assert_eq!(
        apply_preview_position(true, false, 15_000, 10_000, 15_000),
        PreviewAction::PauseAt(15_000)
    );
    assert_eq!(
        apply_preview_position(true, true, 15_020, 10_000, 15_000),
        PreviewAction::LoopTo(10_000)
    );
    assert_eq!(
        apply_preview_position(false, true, 15_020, 10_000, 15_000),
        PreviewAction::None
    );
}
```

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --lib ui::player_view::tests`
Expected: FAIL.

- [ ] **Step 3: Implement `parse_timecode_ms`, `apply_preview_position`, `step_playhead_frame`, and preview loop**

- In `src/app.rs`:
  - Add `step_playhead_frame(&mut self, delta_frames: i32)`: sets `self.player_ui.pending_step_target = None; self.player_ui.preview_playing = false;` and sends `PlayerCommand::StepFrame { target_ms: self.player_position_ms, delta_frames }`.
  - Ensure `PlayerEvent::StepFrameResult { landed_ms, .. }` updates `self.player_position_ms = landed_ms;` unconditionally, and calls `apply_step_frame_result` only if `pending_step_target.is_some()`.
  - Implement `start_clip_preview` (checks valid `clip_end_ms > clip_start_ms` inside active segment, sets `preview_playing = true`, seeks to `clip_start_ms` and sends `PlayerCommand::Play`) and `stop_clip_preview` (`preview_playing = false`).
  - Manual `toggle_play_pause` (when pausing), `seek_global`, segment switching, and `delete_clip` clear `preview_playing = false`.
  - In `PlayerEvent::PositionUpdated(ms)` / `FrameReady { global_ms, .. }`: check `apply_preview_position` — if `LoopTo(start)`, call `seek_global(start)` while keeping `preview_playing = true`; if `PauseAt(end)`, set `preview_playing = false`, send `PlayerCommand::Pause` and `PlayerCommand::SeekGlobal(end)`.

- [ ] **Step 4: Run tests**

Run: `cargo test --lib ui::player_view::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add src/app.rs src/ui/player_view.rs
git commit -m "feat: add playhead frame stepping, clip In-Out preview loop, and timecode parser"
```

---

### Task 6: Compact Player Top Bar, Downloads Popover, Transport Bar & Editing Hotkeys

**Files:**
- Modify: `src/ui/player_view.rs:235-460, 800-960`

**Interfaces:**
- Consumes: `ui::theme`, `ui::i18n`, `ui::components`, `TorrNReelApp::{step_playhead_frame, start_clip_preview, stop_clip_preview, toggle_play_pause, seek_global}`
- Produces:
  - `player_view::compute_hotkey_action(ctx_wants_input: bool, has_segment: bool, input: &egui::InputState) -> Option<PlayerHotkeyAction>`

- [ ] **Step 1: Write unit tests for `PlayerUiState` hotkey/marker nudge invariants**

Add test in `src/ui/player_view.rs`:
```rust
#[test]
fn set_in_and_out_markers_clamp_and_maintain_order() {
    let mut ui = PlayerUiState::default();
    ui.clip_start_ms = 10_000;
    ui.clip_end_ms = 20_000;

    ui.set_in_at(15_000, 5_000, 30_000);
    assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (15_000, 20_000));

    // Setting In past current Out pushes Out forward inside segment
    ui.set_in_at(25_000, 5_000, 30_000);
    assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (25_000, 26_000));

    // Setting Out before current In pulls In back inside segment
    ui.set_out_at(8_000, 5_000, 30_000);
    assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (7_000, 8_000));
}
```

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test --lib ui::player_view::tests::set_in_and_out_markers`
Expected: FAIL.

- [ ] **Step 3: Implement `set_in_at`/`set_out_at`, compact top bar with downloads popover, transport bar, and hotkeys**

- **Top bar (`40px`):** `← Back`, truncated filename (`Label::new(...).truncate()` + full path `.on_hover_text()`), probe spinner/retry pill. Right side: `⚙ Settings`, `Peers • MB/s` pill, `Download Full` / progress + `Stop` / `Full 100%` badge, and if `!chunk_tasks.is_empty()` a clickable `⬇ N chunks ▾` badge using `egui::Popup::from_toggle_button_response` listing each chunk's range, progress bar, and `×` Cancel button.
- **Video viewport:** NLE cinema frame `#0A0C0F` with subtle border, clean centered empty-state message, localized subtitle overlay.
- **Transport bar:** `◀|` (`step_playhead_frame(-1)`), `▶ Play / ⏸ Pause`, `|▶` (`step_playhead_frame(1)`), monospace `HH:MM:SS.mmm / HH:MM:SS`, `▶ Clip` (`Shift+Space` toggles `start_clip_preview`/`stop_clip_preview`), `🔁 Loop` toggle button, `Go In` (`[`), `Set In` (`I`), `Set Out` (`O`), `Go Out` (`]`), volume slider + `%`, audio track selector.
- **Hotkeys (when `!ui.ctx().egui_wants_keyboard_input() && app.active_segment_id.is_some()`):**
  - `Shift+Space`: `start_clip_preview` / `stop_clip_preview`
  - `Space`: `toggle_play_pause`
  - `I` / `O`: `set_in_at` / `set_out_at` at `player_position_ms`
  - `[` / `]`: `seek_global(clip_start_ms)` / `seek_global(clip_end_ms)`
  - `Shift+ArrowLeft` / `Shift+ArrowRight`: seek `±1000 ms` clamped to `[seg_start, seg_end]`
  - `ArrowLeft` / `ArrowRight`: `step_playhead_frame(-1)` / `step_playhead_frame(1)`

- [ ] **Step 4: Run tests**

Run: `cargo test --lib ui::player_view`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add src/ui/player_view.rs
git commit -m "feat: redesign PlayerView top bar with downloads popover, transport controls, and NLE hotkeys"
```

---

### Task 7: Global Timeline Ruler & Zoomable NLE Local Trim Timeline

**Files:**
- Modify: `src/ui/player_view.rs:980-1585`

**Interfaces:**
- Produces:
  - `player_view::compute_ruler_ticks(start_ms: u64, end_ms: u64, max_ticks: usize) -> Vec<u64>`
  - `player_view::zoom_window_around(view_start: u64, view_end: u64, seg_start: u64, seg_end: u64, anchor_ms: u64, zoom_factor: f64, min_span_ms: u64) -> (u64, u64)`
  - `player_view::pan_window_by(view_start: u64, view_end: u64, seg_start: u64, seg_end: u64, delta_ms: i64) -> (u64, u64)`
  - `player_view::window_x_to_ms` / `ms_to_window_x`

- [ ] **Step 1: Write failing unit tests for zoom, pan, and ruler ticks**

```rust
#[test]
fn local_timeline_zoom_and_pan_stay_within_segment_bounds() {
    // Zoom in 2x around 50_000 on [0, 100_000]
    let (s, e) = zoom_window_around(0, 100_000, 0, 100_000, 50_000, 0.5, 2_000);
    assert_eq!((s, e), (25_000, 75_000));

    // Minimum span clamp (>= 2_000 ms)
    let (s2, e2) = zoom_window_around(49_000, 51_000, 0, 100_000, 50_000, 0.1, 2_000);
    assert_eq!(e2 - s2, 2_000);

    // Panning clamps cleanly to segment edges
    let (ps, pe) = pan_window_by(10_000, 30_000, 0, 100_000, -25_000);
    assert_eq!((ps, pe), (0, 20_000));
    let (ps2, pe2) = pan_window_by(80_000, 100_000, 0, 100_000, 15_000);
    assert_eq!((ps2, pe2), (80_000, 100_000));

    let ticks = compute_ruler_ticks(0, 120_000, 6);
    assert!(!ticks.is_empty());
    assert!(ticks.windows(2).all(|w| w[0] < w[1]));
}
```

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test --lib ui::player_view::tests::local_timeline_zoom_and_pan`
Expected: FAIL.

- [ ] **Step 3: Implement Global Timeline ruler & Local Zoomable NLE Trim Timeline**

- **Global Timeline (`render_global_timeline`):**
  - Render a clean 14px time ruler strip above the 30px track using `compute_ruler_ticks(0, duration_ms, 8)`.
  - Use NLE Graphite palette tokens (`BG_INPUT`, `SEGMENT_TEAL`, `ACCENT_BRIGHT`, `CLIP_AMBER`, `BORDER`).
- **Local NLE Trim Timeline (`render_local_timeline`):**
  - Sync `local_view_start_ms`/`local_view_end_ms` to `[seg_start, seg_end]` whenever active segment changes (for 100% videos longer than 5 minutes, initialize centered around markers/playhead or full fit, with `Fit` button always available).
  - Header bar: `Local Timeline`, segment range, zoom controls (`-`, `+`, `Fit`, `Zoom to Clip`), and `← -30s` / `+30s →` segment-expand buttons (when not 100% downloaded).
  - Single 48px interactive NLE track:
    - Mouse wheel scroll over track zooms around cursor (`zoom_window_around`, `MIN_LOCAL_VIEW_SPAN_MS = 2_000`).
    - Middle-mouse drag or `Shift+Drag` pans the window (`pan_window_by`).
    - Draws shaded amber trim range `[clip_start_ms .. clip_end_ms]`, left `[` handle (`In`) and right `]` handle (`Out`), crisp white playhead line with top diamond/cap.
    - Dragging `In` or `Out` handle (hit-test radius 10px) updates `clip_start_ms`/`clip_end_ms` (keeping `In < Out`) and calls throttled `app.seek_global(...)` so the preview frame updates live.
    - Clicking/dragging anywhere else on the track scrubs `playhead`.
  - Thin horizontal pan scrollbar below track whenever zoomed in (`view_span < seg_span`).
  - Bottom Precision Trim Strip:
    - `In:` clickable timecode (`HH:MM:SS.mmm` — clicking enters inline `TextEdit`; `Enter` parses via `parse_timecode_ms`, updates `clip_start_ms`, seeks playhead; `Escape` cancels) + `◀` / `▶` frame buttons (`step_marker_frame(MarkerTarget::Start, ...)`).
    - Center `Clip: X.XX s` amber badge.
    - `Out:` clickable editable timecode + `◀` / `▶` frame buttons (`step_marker_frame(MarkerTarget::End, ...)`).

- [ ] **Step 4: Run tests**

Run: `cargo test --lib`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add src/ui/player_view.rs
git commit -m "feat: add global timeline ruler and zoomable NLE local trim track with draggable In/Out handles"
```

---

## Phase 3: Multi-Cue Subtitles, Clips Panel, Non-Destructive Invalidation & Clipboard MP4

### Task 8: OS Clipboard File Copy (`clipboard.rs`), Non-Destructive Invalidation & Clipboard Render Pipeline

**Files:**
- Modify: `Cargo.toml`
- Create: `src/clipboard.rs`
- Modify: `src/lib.rs`
- Modify: `src/app.rs:1427-1660, 2000-2120`

**Interfaces:**
- Produces:
  - `clipboard::copy_file_to_clipboard(path: &Path) -> anyhow::Result<()>`
  - `app::ExportJobKind { Export, Clipboard }`
  - `app::ExportJobState { kind: ExportJobKind, progress: f32 }`
  - `TorrNReelApp::copy_active_clip_to_clipboard(&mut self)`
  - `TorrNReelApp::copy_saved_clip_to_clipboard(&mut self, clip_id: &str)`
  - Non-destructive `TorrNReelApp::save_active_clip` preserving `exported_mp4_path` with `export_outdated = true` on parameter change.

- [ ] **Step 1: Add `clipboard-win` to `Cargo.toml` and write failing tests for clip lifecycle state transitions**

In `Cargo.toml`:
```toml
[target.'cfg(windows)'.dependencies]
clipboard-win = "5"
```
Write unit tests in `src/app.rs` (`#[cfg(test)]`):
```rust
#[test]
fn apply_clip_param_change_preserves_exported_path_as_outdated_and_clears_copied() {
    let mut clip = ClipRecord {
        id: "c1".into(),
        title: "Old".into(),
        start_ms: 1_000,
        end_ms: 5_000,
        audio_stream_index: 0,
        exported_mp4_path: Some(PathBuf::from("D:/clips/c1.mp4")),
        export_outdated: false,
        copied_to_clipboard: true,
        updated_at: Utc::now(),
    };
    update_clip_record_fields(&mut clip, "New".into(), 1_200, 5_000, 0);
    assert_eq!(clip.exported_mp4_path, Some(PathBuf::from("D:/clips/c1.mp4")));
    assert!(clip.export_outdated);
    assert!(!clip.copied_to_clipboard);
}

#[test]
fn mark_clip_exported_clears_outdated_and_copied_flags() {
    let mut clip = ClipRecord {
        id: "c1".into(),
        title: "Clip".into(),
        start_ms: 1_000,
        end_ms: 5_000,
        audio_stream_index: 0,
        exported_mp4_path: Some(PathBuf::from("D:/clips/old.mp4")),
        export_outdated: true,
        copied_to_clipboard: true,
        updated_at: Utc::now(),
    };
    mark_clip_exported(&mut clip, PathBuf::from("D:/clips/new.mp4"));
    assert_eq!(clip.exported_mp4_path, Some(PathBuf::from("D:/clips/new.mp4")));
    assert!(!clip.export_outdated);
    assert!(!clip.copied_to_clipboard);
}
```

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --lib app::tests`
Expected: FAIL.

- [ ] **Step 3: Implement `src/clipboard.rs` and update `src/app.rs` clip export/clipboard pipeline**

- `src/clipboard.rs`:
  - `#[cfg(windows)]`: canonicalize/validate file exists, call `clipboard_win::set_clipboard(clipboard_win::formats::FileList(&[path_str]))` (with 1–2 short retries on transient `OpenClipboard` contention).
  - `#[cfg(target_os = "macos")]`: invoke `osascript -e 'on run argv' -e 'set the clipboard to POSIX file (item 1 of argv)' -e 'end run' <path>`.
  - `#[cfg(not(any(windows, target_os = "macos")))]`: return `Err(anyhow!("File clipboard copy is only supported on Windows and macOS"))`.
- In `src/app.rs`:
  - Extract pure `update_clip_record_fields` and `mark_clip_exported` helpers used by `save_active_clip` and `ExportFinished`.
  - When `update_clip_record_fields` detects `params_changed`: preserve `exported_mp4_path`, set `export_outdated = clip.exported_mp4_path.is_some()`, set `copied_to_clipboard = false`, and remove any cached `<clipboard_cache>/<clip_id>.mp4`.
  - Change `exporting_clips` to `HashMap<String, ExportJobState>` (`ExportJobKind::Export | Clipboard`, `progress: f32`).
  - Add `copy_active_clip_to_clipboard` (calls `save_active_clip` first so entity exists, then delegates to `copy_saved_clip_to_clipboard`) and `copy_saved_clip_to_clipboard(clip_id)`:
    - Fast path 1: if `exported_mp4_path` is `Some(p)`, `!export_outdated`, and `p.is_file()` -> `clipboard::copy_file_to_clipboard(&p)` immediately, do NOT set `copied_to_clipboard = true`, set transient `clipboard_toast`.
    - Fast path 2: if `copied_to_clipboard` is `true` and `store.clipboard_clip_path(clip_id).is_file()` -> `clipboard::copy_file_to_clipboard(&cached_path)` immediately.
    - Background encode path: verify covering downloaded segment/full file, spawn `clip_exporter::export_clip` to temporary `.tmp.mp4` inside `clipboard_cache_dir`, atomically rename to `store.clipboard_clip_path(&clip_id)`, send completion event, call `clipboard::copy_file_to_clipboard(&final_path)` on UI thread, set `clip.copied_to_clipboard = true` and persist `state.json`, set `clipboard_toast`.
  - In `delete_clip`: also call `self.store.remove_clipboard_clip(clip_id)`.

- [ ] **Step 4: Run tests**

Run: `cargo test --lib`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock src/clipboard.rs src/lib.rs src/app.rs
git commit -m "feat: add OS clipboard MP4 file copy, clipboard cache pipeline, and non-destructive export invalidation"
```

---

### Task 9: Subtitles Panel Redesign & Multi-Cue Quick Cutting (`Set In`, `Set Out`, `Use as Clip`)

**Files:**
- Modify: `src/ui/player_view.rs:465-775`
- Modify: `src/app.rs:252-355, 1178-1370`

**Interfaces:**
- Produces:
  - `app::PendingCueAction { mode: CueCutMode, start_ms: u64, end_ms: u64 }` (`CueCutMode { SetIn, SetOut, WholeClip }`)
  - `player_view::cue_marker_bounds(cue_start_ms: u64, cue_end_ms: u64, padding_ms: u64, duration_ms: u64) -> (u64, u64)`
  - `TorrNReelApp::apply_cue_cut_action(&mut self, info_hash: &str, file_id: usize, mode: CueCutMode, cue_start_ms: u64, cue_end_ms: u64)`

- [ ] **Step 1: Write failing unit tests for `cue_marker_bounds` and `CueCutMode`**

In `src/ui/player_view.rs`:
```rust
#[test]
fn cue_marker_bounds_applies_padding_and_clamps_to_duration() {
    assert_eq!(cue_marker_bounds(100, 2_000, 300, 60_000), (0, 2_300));
    assert_eq!(cue_marker_bounds(59_000, 59_900, 300, 60_000), (58_700, 60_000));
    assert_eq!(cue_marker_bounds(5_000, 5_000, 0, 60_000), (5_000, 5_001));
}
```

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test --lib ui::player_view::tests::cue_marker_bounds`
Expected: FAIL.

- [ ] **Step 3: Implement Subtitles panel overhaul and `apply_cue_cut_action`**

- Add `follow_subtitles: bool` (`default true`) to `PlayerUiState` and `pending_cue_action: Option<PendingCueAction>` to `TorrNReelApp`.
- Redesign `render_subtitles_panel`:
  - Source selector + search input with match counter (`M / N`) + `Follow` toggle pill.
  - Scrollable multi-line cue cards (using `ScrollArea::vertical().show` with wrapped text and highlighted query substrings, `●` sky coverage dot vs `○` muted dot, current-cue highlight + `scroll_to_me(Some(Align::Center))` when `follow_subtitles` and playback position changes cue).
  - Compact action buttons on each cue card: `[` (`Set In`), `]` (`Set Out`), `✂` (`Use as Clip`) calling `app.apply_cue_cut_action(...)`.
  - Keep external subtitle checkboxes + `Download Selected (N)` / `Clear` bar when `N > 0`.
- Implement `apply_cue_cut_action`:
  - Compute padded `(padded_start, padded_end)` via `cue_marker_bounds`.
  - If the active segment already covers the target timestamp (or `SetIn`/`SetOut` inside active segment), apply immediately (clamped to `[seg_start, seg_end]`) and seek playhead to the updated boundary.
  - Otherwise, store `pending_cue_action` and invoke `jump_or_fetch_at(info_hash, file_id, target_ms, true)` so as soon as `open_segment_in_player` loads the downloaded segment, `pending_cue_action` applies the `In` / `Out` / `WholeClip` markers automatically.

- [ ] **Step 4: Run tests**

Run: `cargo test --lib`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add src/ui/player_view.rs src/app.rs
git commit -m "feat: redesign subtitles panel with Follow mode, wrapped cards, and multi-cue Set In/Out/Clip actions"
```

---

### Task 10: Clips & Export Panel Overhaul, Delete Confirmation & Final Verification

**Files:**
- Modify: `src/ui/player_view.rs:1586-1760`

**Interfaces:**
- Consumes: `TorrNReelApp::{save_active_clip, export_active_clip, copy_active_clip_to_clipboard, copy_saved_clip_to_clipboard, start_clip_preview, open_saved_clip, delete_clip}`, `ui::components`, `ui::i18n`
- Produces:
  - `PlayerUiState::pending_delete_clip_id: Option<String>`
  - `player_view::clip_card_status(clip: &ClipRecord, export_job: Option<ExportJobState>) -> ClipCardStatus`

- [ ] **Step 1: Write failing unit tests for `clip_card_status`**

```rust
#[test]
fn clip_card_status_distinguishes_exported_outdated_copied_missing_and_markers() {
    let tmp = tempfile::tempdir().unwrap();
    let existing_mp4 = tmp.path().join("clip.mp4");
    std::fs::write(&existing_mp4, b"mp4").unwrap();
    let missing_mp4 = tmp.path().join("missing.mp4");

    let base = ClipRecord {
        id: "1".into(),
        title: "T".into(),
        start_ms: 0,
        end_ms: 1000,
        audio_stream_index: 0,
        exported_mp4_path: None,
        export_outdated: false,
        copied_to_clipboard: false,
        updated_at: Utc::now(),
    };
    assert_eq!(clip_card_status(&base, None), ClipCardStatus::MarkersOnly);

    let mut copied = base.clone();
    copied.copied_to_clipboard = true;
    assert_eq!(clip_card_status(&copied, None), ClipCardStatus::Copied);

    let mut exported = base.clone();
    exported.exported_mp4_path = Some(existing_mp4.clone());
    assert_eq!(clip_card_status(&exported, None), ClipCardStatus::Exported);

    let mut outdated = exported.clone();
    outdated.export_outdated = true;
    assert_eq!(clip_card_status(&outdated, None), ClipCardStatus::Outdated);

    let mut missing = base.clone();
    missing.exported_mp4_path = Some(missing_mp4);
    assert_eq!(clip_card_status(&missing, None), ClipCardStatus::FileMissing);
}
```

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test --lib ui::player_view::tests::clip_card_status`
Expected: FAIL.

- [ ] **Step 3: Implement `render_clips_panel` overhaul + `Delete Clip` confirmation modal**

- Active Clip Editor card:
  - Title input + `New Clip` button.
  - Monospace range & duration + active audio track summary label.
  - Action buttons: `Save Markers`, `Export MP4` (primary), `Copy MP4` (ghost/accent), `Open Folder`.
  - Progress bar when active clip is exporting or rendering for clipboard, plus transient clipboard confirmation toast (`Copied to clipboard`).
- Saved Clips list:
  - Highlighted amber border on currently selected clip.
  - Status badges using `clip_card_status`: Green `Exported`, Yellow `Outdated MP4`, Sky `Copied`, Yellow `File missing`, Neutral `Markers`.
  - Card actions: `Jump`, `▶` (jumps & calls `start_clip_preview`), `Copy MP4`, `Reveal` (when file exists on disk) or `Export` / `Re-export`, and `Delete` (sets `pending_delete_clip_id`).
- `Delete Clip` confirmation modal (`components::confirm_modal`): `Cancel` / `Delete Clip`.

- [ ] **Step 4: Run full test suite & clippy check**

Run: `cargo test; cargo clippy --all-targets`
Expected: All tests pass, zero errors.

- [ ] **Step 5: Commit**

```powershell
git add src/ui/player_view.rs
git commit -m "feat: redesign Clips and Export panel with status badges, preview, clipboard copy, and delete modal"
```

---

## Plan Self-Review Checklist
1. **Spec coverage:**
   - §1 (NLE Graphite theme, 3 font sources + dynamic switching, EN/RU in Settings only, shared components) -> Tasks 1, 2, 3.
   - §2 (`LibraryView` wide rows + search/sort + drag-drop + safe remove modal; `FilesView` search + `All`/`Cached`/`Clipped` + rich rows; `Settings` 4 cards + `cue_padding_ms`) -> Tasks 3, 4.
   - §3 (`PlayerView` compact top bar + chunks popover, transport + `▶ Clip`/`Loop`/`Go In`/`Go Out`, global ruler, zoomable/pannable NLE local track with `[`/`]` handles + clickable timecodes, hotkeys) -> Tasks 5, 6, 7.
   - §4 (Subtitles `Follow` + wrapped cards + `[`/`]`/`✂` quick cue actions; Clips Editor + `Copy MP4` clipboard workflow + `Copied` state + non-destructive `Outdated MP4` invalidation + delete confirmation) -> Tasks 8, 9, 10.
2. **Placeholder scan:** No TBDs, TODOs, or unspecified helpers.
3. **Type consistency:** `Language`, `FontSource`, `LibrarySort`, `FilesFilter`, `ExportJobKind`, `PendingCueAction`, `CueCutMode`, `ClipCardStatus`, `parse_timecode_ms`, `cue_marker_bounds` match consistently across tasks.
