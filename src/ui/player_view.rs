use crate::app::{CueCutMode, ExportJobKind, ExportJobState, TorrNReelApp};
use crate::chunk_cache;
use crate::model::{ClipRecord, DownloadKind, DownloadStatus};
use crate::torrent_engine::TorrentEngine;
use crate::ui;
use crate::ui::components::{
    BadgeTone, ConfirmAction, ConfirmActionStyle, ConfirmModalOutcome, badge, card_frame,
    confirm_modal, danger_button, empty_state, ghost_button, primary_button,
};
use crate::ui::{i18n, theme};
use eframe::egui;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const MIN_TIMELINE_SELECTION_MS: u64 = 1_000;
const DRAG_THRESHOLD_PX: f32 = 4.0;
const GLOBAL_RULER_HEIGHT: f32 = 14.0;
const GLOBAL_TRACK_HEIGHT: f32 = 30.0;
const LOCAL_RULER_HEIGHT: f32 = 14.0;
const LOCAL_TRACK_HEIGHT: f32 = 48.0;
const LOCAL_SCROLLBAR_HEIGHT: f32 = 8.0;
const MIN_LOCAL_VIEW_SPAN_MS: u64 = 2_000;
const HANDLE_HIT_RADIUS_PX: f32 = 10.0;
const LONG_FULL_VIDEO_THRESHOLD_MS: u64 = 300_000;
const CLIPBOARD_TOAST_DURATION: Duration = Duration::from_secs(3);

/// Primary display status for a saved clip card in [`render_clips_panel`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClipCardStatus {
    Exporting(f32),
    PreparingClipboard(f32),
    Exported,
    Outdated,
    Copied,
    FileMissing,
    MarkersOnly,
}

/// Computes the primary display status for `clip`, taking active background jobs into account.
pub fn clip_card_status(clip: &ClipRecord, export_job: Option<ExportJobState>) -> ClipCardStatus {
    if let Some(job) = export_job {
        return match job.kind {
            ExportJobKind::Export => ClipCardStatus::Exporting(job.progress),
            ExportJobKind::Clipboard => ClipCardStatus::PreparingClipboard(job.progress),
        };
    }

    if !clip.export_outdated
        && clip
            .exported_mp4_path
            .as_deref()
            .is_some_and(Path::is_file)
    {
        return ClipCardStatus::Exported;
    }

    if clip.copied_to_clipboard {
        return ClipCardStatus::Copied;
    }

    if let Some(path) = &clip.exported_mp4_path {
        if path.is_file() {
            return ClipCardStatus::Outdated;
        }
        return ClipCardStatus::FileMissing;
    }

    ClipCardStatus::MarkersOnly
}

/// Identifies which clip marker (`Start` or `End`) initiated a `StepFrame` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerTarget {
    Start,
    End,
}

/// Decision returned by [`apply_preview_position`] while clip In-to-Out preview is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewAction {
    None,
    LoopTo(u64),
    PauseAt(u64),
}

/// Parses a timecode string (`HH:MM:SS(.mmm)`, `MM:SS(.mmm)`, or `SS(.mmm)`) into milliseconds.
pub fn parse_timecode_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (int_part, ms_part) = match trimmed.split_once('.') {
        Some((int_s, frac_s)) => {
            if frac_s.is_empty()
                || frac_s.len() > 3
                || !frac_s.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let frac_val: u64 = frac_s.parse().ok()?;
            let scale = match frac_s.len() {
                1 => 100,
                2 => 10,
                3 => 1,
                _ => return None,
            };
            (int_s, frac_val * scale)
        }
        None => (trimmed, 0),
    };

    let parts: Vec<&str> = int_part.split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut nums = [0u64; 3];
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        nums[idx] = part.parse().ok()?;
    }

    let total_secs = match parts.len() {
        1 => nums[0],
        2 => {
            if nums[1] >= 60 {
                return None;
            }
            nums[0].checked_mul(60)?.checked_add(nums[1])?
        }
        3 => {
            if nums[1] >= 60 || nums[2] >= 60 {
                return None;
            }
            nums[0]
                .checked_mul(3600)?
                .checked_add(nums[1].checked_mul(60)?)?
                .checked_add(nums[2])?
        }
        _ => return None,
    };

    total_secs.checked_mul(1000)?.checked_add(ms_part)
}

/// NLE editing/playback action triggered by keyboard shortcuts in [`show`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerHotkeyAction {
    ToggleClipPreview,
    TogglePlayPause,
    SetIn,
    SetOut,
    GoIn,
    GoOut,
    SeekDeltaMs(i64),
    StepFrame(i32),
}

fn key_pressed_with_shift(input: &egui::InputState, target: egui::Key) -> Option<bool> {
    for event in &input.events {
        if let egui::Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } = event
            && *key == target
        {
            let has_non_shift = modifiers.alt
                || modifiers.ctrl
                || modifiers.command
                || modifiers.mac_cmd
                || input.modifiers.alt
                || input.modifiers.ctrl
                || input.modifiers.command
                || input.modifiers.mac_cmd;
            if !has_non_shift {
                return Some(modifiers.shift || input.modifiers.shift);
            }
        }
    }
    None
}

/// Evaluates player NLE hotkeys when keyboard input is not captured by a text field.
pub fn compute_hotkey_action(
    ctx_wants_input: bool,
    has_segment: bool,
    input: &egui::InputState,
) -> Option<PlayerHotkeyAction> {
    if ctx_wants_input || !has_segment {
        return None;
    }
    if let Some(shift) = key_pressed_with_shift(input, egui::Key::Space) {
        return Some(if shift {
            PlayerHotkeyAction::ToggleClipPreview
        } else {
            PlayerHotkeyAction::TogglePlayPause
        });
    }
    if key_pressed_with_shift(input, egui::Key::I) == Some(false) {
        return Some(PlayerHotkeyAction::SetIn);
    }
    if key_pressed_with_shift(input, egui::Key::O) == Some(false) {
        return Some(PlayerHotkeyAction::SetOut);
    }
    if key_pressed_with_shift(input, egui::Key::OpenBracket) == Some(false) {
        return Some(PlayerHotkeyAction::GoIn);
    }
    if key_pressed_with_shift(input, egui::Key::CloseBracket) == Some(false) {
        return Some(PlayerHotkeyAction::GoOut);
    }
    if let Some(shift) = key_pressed_with_shift(input, egui::Key::ArrowLeft) {
        return Some(if shift {
            PlayerHotkeyAction::SeekDeltaMs(-1_000)
        } else {
            PlayerHotkeyAction::StepFrame(-1)
        });
    }
    if let Some(shift) = key_pressed_with_shift(input, egui::Key::ArrowRight) {
        return Some(if shift {
            PlayerHotkeyAction::SeekDeltaMs(1_000)
        } else {
            PlayerHotkeyAction::StepFrame(1)
        });
    }
    None
}

/// Evaluates clip In-to-Out preview behavior at `pos_ms`.
pub fn apply_preview_position(
    preview_playing: bool,
    preview_loop: bool,
    pos_ms: u64,
    clip_start_ms: u64,
    clip_end_ms: u64,
) -> PreviewAction {
    if !preview_playing || clip_end_ms <= clip_start_ms || pos_ms < clip_end_ms {
        return PreviewAction::None;
    }
    if preview_loop {
        PreviewAction::LoopTo(clip_start_ms)
    } else {
        PreviewAction::PauseAt(clip_end_ms)
    }
}

/// Ephemeral UI state owned by Level 3 `PlayerView`.
#[derive(Debug)]
pub struct PlayerUiState {
    pub subtitle_query: String,
    pub follow_subtitles: bool,
    pub checked_cue_indices: HashSet<usize>,
    pub clip_title: String,
    pub clip_start_ms: u64,
    pub clip_end_ms: u64,
    pub editing_clip_id: Option<String>,
    pub pending_step_target: Option<MarkerTarget>,
    pub timeline_drag_anchor_ms: Option<u64>,
    pub timeline_drag_current_ms: Option<u64>,
    pub context_chunk_task: Option<(String, String)>,
    pub preview_playing: bool,
    pub preview_loop: bool,
    pub awaiting_preview_seek: bool,
    pub local_view_start_ms: u64,
    pub local_view_end_ms: u64,
    pub editing_timecode: Option<MarkerTarget>,
    pub timecode_input: String,
    pub pending_delete_clip_id: Option<String>,
    last_followed_cue_idx: Option<usize>,
    subtitle_row_heights: Vec<f32>,
    subtitle_cache_seq: u64,
    subtitle_cache_len: usize,
    subtitle_cache_width: f32,
    last_subtitle_scroll_y: Option<f32>,
    subtitle_scrollbar_dragging: bool,
    local_view_seg_bounds: Option<(u64, u64)>,
    local_drag_marker: Option<MarkerTarget>,
    local_scrub_active: bool,
    local_pan_anchor: Option<(f32, u64, u64)>,
    local_scrollbar_drag: Option<(f32, u64, u64)>,
    focus_timecode_edit: bool,
    last_live_seek_at: Option<(f64, u64)>,
}

impl Default for PlayerUiState {
    fn default() -> Self {
        Self {
            subtitle_query: String::new(),
            follow_subtitles: true,
            checked_cue_indices: HashSet::new(),
            clip_title: String::new(),
            clip_start_ms: 0,
            clip_end_ms: 0,
            editing_clip_id: None,
            pending_step_target: None,
            timeline_drag_anchor_ms: None,
            timeline_drag_current_ms: None,
            context_chunk_task: None,
            preview_playing: false,
            preview_loop: false,
            awaiting_preview_seek: false,
            local_view_start_ms: 0,
            local_view_end_ms: 0,
            editing_timecode: None,
            timecode_input: String::new(),
            pending_delete_clip_id: None,
            last_followed_cue_idx: None,
            subtitle_row_heights: Vec::new(),
            subtitle_cache_seq: 0,
            subtitle_cache_len: 0,
            subtitle_cache_width: 0.0,
            last_subtitle_scroll_y: None,
            subtitle_scrollbar_dragging: false,
            local_view_seg_bounds: None,
            local_drag_marker: None,
            local_scrub_active: false,
            local_pan_anchor: None,
            local_scrollbar_drag: None,
            focus_timecode_edit: false,
            last_live_seek_at: None,
        }
    }
}

impl PlayerUiState {
    /// Resets transient Level 3 UI state when switching to a different video.
    pub fn reset_for_video(&mut self) {
        self.subtitle_query.clear();
        self.follow_subtitles = true;
        self.checked_cue_indices.clear();
        self.clip_title.clear();
        self.clip_start_ms = 0;
        self.clip_end_ms = 0;
        self.editing_clip_id = None;
        self.pending_step_target = None;
        self.timeline_drag_anchor_ms = None;
        self.timeline_drag_current_ms = None;
        self.context_chunk_task = None;
        self.preview_playing = false;
        self.preview_loop = false;
        self.awaiting_preview_seek = false;
        self.local_view_start_ms = 0;
        self.local_view_end_ms = 0;
        self.editing_timecode = None;
        self.timecode_input.clear();
        self.pending_delete_clip_id = None;
        self.last_followed_cue_idx = None;
        self.subtitle_row_heights.clear();
        self.subtitle_cache_seq = 0;
        self.subtitle_cache_len = 0;
        self.subtitle_cache_width = 0.0;
        self.last_subtitle_scroll_y = None;
        self.subtitle_scrollbar_dragging = false;
        self.local_view_seg_bounds = None;
        self.local_drag_marker = None;
        self.local_scrub_active = false;
        self.local_pan_anchor = None;
        self.local_scrollbar_drag = None;
        self.focus_timecode_edit = false;
        self.last_live_seek_at = None;
    }

    /// Evaluates whether a live drag/scrub seek should be dispatched now or throttled,
    /// forcing final release seeks whenever `current_pos_ms != target_ms`.
    pub fn should_dispatch_live_seek(
        &mut self,
        ui_time: f64,
        target_ms: u64,
        current_pos_ms: u64,
        force: bool,
    ) -> bool {
        const LIVE_SEEK_INTERVAL_SECS: f64 = 0.04;
        if !force
            && let Some((last_time, last_ms)) = self.last_live_seek_at
            && (last_ms == target_ms || (ui_time - last_time) < LIVE_SEEK_INTERVAL_SECS)
        {
            return false;
        }
        if force && current_pos_ms == target_ms {
            self.last_live_seek_at = Some((ui_time, target_ms));
            return false;
        }
        self.last_live_seek_at = Some((ui_time, target_ms));
        true
    }

    /// Applies a `StepFrameResult::landed_ms` to the marker that requested the frame step.
    pub fn apply_step_frame_result(&mut self, landed_ms: u64, bounds: Option<(u64, u64)>) {
        let Some(target) = self.pending_step_target.take() else {
            return;
        };
        let (min_ms, max_ms) = bounds.unwrap_or((0, landed_ms.max(self.clip_end_ms)));
        if max_ms <= min_ms {
            return;
        }
        let clamped = landed_ms.clamp(min_ms, max_ms);
        match target {
            MarkerTarget::Start => {
                self.clip_start_ms = clamped.min(max_ms.saturating_sub(1));
                if self.clip_end_ms <= self.clip_start_ms {
                    self.clip_end_ms = (self.clip_start_ms + 1).min(max_ms);
                }
            }
            MarkerTarget::End => {
                self.clip_end_ms = clamped.max(min_ms.saturating_add(1));
                if self.clip_start_ms >= self.clip_end_ms {
                    self.clip_start_ms = self.clip_end_ms.saturating_sub(1).max(min_ms);
                }
            }
        }
    }

    /// Initializes clip markers to `[start_ms, end_ms]` only when no valid marker span is set.
    pub fn init_markers_if_unset(&mut self, start_ms: u64, end_ms: u64) {
        if self.clip_end_ms <= self.clip_start_ms && end_ms > start_ms {
            self.clip_start_ms = start_ms;
            self.clip_end_ms = end_ms;
        }
    }

    /// Ensures markers are clamped inside `[seg_start, seg_end]` if they have zero overlap
    /// with the newly opened segment (used when switching to an unrelated segment).
    pub fn ensure_markers_within_or_reset(&mut self, seg_start: u64, seg_end: u64) {
        if seg_end <= seg_start {
            return;
        }
        if self.clip_end_ms <= self.clip_start_ms
            || self.clip_end_ms <= seg_start
            || self.clip_start_ms >= seg_end
        {
            self.clip_start_ms = seg_start;
            self.clip_end_ms = seg_end;
        } else {
            self.clip_start_ms = self.clip_start_ms.clamp(seg_start, seg_end.saturating_sub(1));
            self.clip_end_ms = self.clip_end_ms.clamp(self.clip_start_ms + 1, seg_end);
        }
    }

    /// Sets the clip In marker at `pos_ms` clamped within `[seg_start, seg_end]` and keeps `In < Out`.
    pub fn set_in_at(&mut self, pos_ms: u64, seg_start: u64, seg_end: u64) {
        if seg_end <= seg_start {
            return;
        }
        let pos = pos_ms.clamp(seg_start, seg_end.saturating_sub(1));
        self.clip_start_ms = pos;
        self.clip_end_ms = if self.clip_end_ms <= pos {
            pos.saturating_add(1_000).min(seg_end)
        } else {
            self.clip_end_ms.min(seg_end)
        };
    }

    /// Sets the clip Out marker at `pos_ms` clamped within `[seg_start, seg_end]` and keeps `In < Out`.
    pub fn set_out_at(&mut self, pos_ms: u64, seg_start: u64, seg_end: u64) {
        if seg_end <= seg_start {
            return;
        }
        let min_out = seg_start.saturating_add(1).min(seg_end);
        let pos = pos_ms.clamp(min_out, seg_end);
        self.clip_end_ms = pos;
        self.clip_start_ms = if self.clip_start_ms >= pos {
            pos.saturating_sub(1_000).max(seg_start)
        } else {
            self.clip_start_ms.max(seg_start)
        };
    }

    /// Updates a dragged `In` or `Out` handle without crossing the opposite marker,
    /// keeping `seg_start <= clip_start_ms < clip_end_ms <= seg_end`.
    pub fn drag_marker_to(
        &mut self,
        target: MarkerTarget,
        target_ms: u64,
        seg_start: u64,
        seg_end: u64,
    ) {
        if seg_end <= seg_start {
            return;
        }
        self.ensure_markers_within_or_reset(seg_start, seg_end);
        match target {
            MarkerTarget::Start => {
                let max_in = self.clip_end_ms.saturating_sub(1).max(seg_start);
                self.clip_start_ms = target_ms.clamp(seg_start, max_in);
            }
            MarkerTarget::End => {
                let min_out = self.clip_start_ms.saturating_add(1).min(seg_end);
                self.clip_end_ms = target_ms.clamp(min_out, seg_end);
            }
        }
    }

    /// Applies an inline timecode edit for `target`, keeping `seg_start <= In < Out <= seg_end`.
    pub fn apply_timecode_edit(
        &mut self,
        target: MarkerTarget,
        target_ms: u64,
        seg_start: u64,
        seg_end: u64,
    ) {
        if seg_end <= seg_start {
            return;
        }
        match target {
            MarkerTarget::Start => {
                let max_in = seg_end.saturating_sub(1);
                self.clip_start_ms = target_ms.clamp(seg_start, max_in);
                if self.clip_end_ms <= self.clip_start_ms {
                    self.clip_end_ms = self.clip_start_ms.saturating_add(1).min(seg_end);
                }
                self.clip_end_ms = self.clip_end_ms.clamp(self.clip_start_ms + 1, seg_end);
            }
            MarkerTarget::End => {
                let min_out = seg_start.saturating_add(1).min(seg_end);
                self.clip_end_ms = target_ms.clamp(min_out, seg_end);
                if self.clip_start_ms >= self.clip_end_ms {
                    self.clip_start_ms = self.clip_end_ms.saturating_sub(1).max(seg_start);
                }
                self.clip_start_ms = self
                    .clip_start_ms
                    .clamp(seg_start, self.clip_end_ms.saturating_sub(1));
            }
        }
    }

    /// Initializes or re-clamps `local_view_start_ms`/`local_view_end_ms` when active segment
    /// bounds load, expand, or switch.
    pub fn sync_local_view_to_segment(
        &mut self,
        seg_start: u64,
        seg_end: u64,
        is_fully_downloaded: bool,
        playhead_ms: u64,
    ) {
        if seg_end <= seg_start {
            self.local_view_start_ms = seg_start;
            self.local_view_end_ms = seg_end;
            self.local_view_seg_bounds = None;
            return;
        }

        let init_window = |ui: &Self| -> (u64, u64) {
            let seg_span = seg_end - seg_start;
            if is_fully_downloaded && seg_span > LONG_FULL_VIDEO_THRESHOLD_MS {
                let has_valid_markers = ui.clip_end_ms > ui.clip_start_ms
                    && ui.clip_start_ms >= seg_start
                    && ui.clip_end_ms <= seg_end;
                let (center, init_span) = if has_valid_markers {
                    let clip_span = ui.clip_end_ms - ui.clip_start_ms;
                    let c = ui.clip_start_ms + clip_span / 2;
                    let w = clip_span.saturating_mul(2).clamp(60_000, LONG_FULL_VIDEO_THRESHOLD_MS);
                    (c, w.min(seg_span))
                } else {
                    (
                        playhead_ms.clamp(seg_start, seg_end),
                        120_000_u64.min(seg_span),
                    )
                };
                let mut vs = center.saturating_sub(init_span / 2).max(seg_start);
                let mut ve = vs.saturating_add(init_span).min(seg_end);
                if ve.saturating_sub(vs) < init_span {
                    vs = ve.saturating_sub(init_span).max(seg_start);
                }
                if ve <= vs {
                    ve = seg_end;
                }
                (vs, ve)
            } else {
                (seg_start, seg_end)
            }
        };

        let (vs, ve) = match self.local_view_seg_bounds {
            None => init_window(self),
            Some((prev_s, prev_e)) if (prev_s, prev_e) == (seg_start, seg_end) => {
                if self.local_view_end_ms <= self.local_view_start_ms {
                    init_window(self)
                } else {
                    let mut vs = self.local_view_start_ms.clamp(seg_start, seg_end.saturating_sub(1));
                    let mut ve = self.local_view_end_ms.clamp(vs + 1, seg_end);
                    if ve <= vs {
                        vs = seg_start;
                        ve = seg_end;
                    }
                    (vs, ve)
                }
            }
            Some((prev_s, prev_e)) if seg_start <= prev_s && seg_end >= prev_e => {
                // Active segment expanded (or 100% probe arrived): keep full fit if previously fitted,
                // otherwise clamp current zoomed window to new bounds.
                if self.local_view_start_ms <= prev_s && self.local_view_end_ms >= prev_e {
                    (seg_start, seg_end)
                } else if self.local_view_end_ms > self.local_view_start_ms {
                    let vs = self.local_view_start_ms.clamp(seg_start, seg_end.saturating_sub(1));
                    let ve = self.local_view_end_ms.clamp(vs + 1, seg_end);
                    (vs, ve)
                } else {
                    init_window(self)
                }
            }
            Some(_) => init_window(self),
        };

        self.local_view_start_ms = vs;
        self.local_view_end_ms = ve;
        self.local_view_seg_bounds = Some((seg_start, seg_end));
    }
}

fn sanitize_filename_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let is_illegal = matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'
        ) || ch.is_control();
        if is_illegal {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim().trim_matches('.');
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let upper = trimmed.to_ascii_uppercase();
    let is_windows_reserved = matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_windows_reserved {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn format_ms_for_filename(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    format!("{hours:02}-{minutes:02}-{seconds:02}")
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Sanitizes a clip filename into a safe `.mp4` filename without illegal Windows/macOS path characters.
pub fn sanitize_clip_filename(video_stem: &str, start_ms: u64, end_ms: u64, title: &str) -> String {
    let mut clean_stem = sanitize_filename_component(video_stem);
    if clean_stem.is_empty() {
        clean_stem = "clip".to_string();
    }
    let start_tag = format_ms_for_filename(start_ms);
    let end_tag = format_ms_for_filename(end_ms);
    let clean_title = sanitize_filename_component(title);

    let base = if clean_title.is_empty() {
        format!("{clean_stem}_{start_tag}_{end_tag}")
    } else {
        format!("{clean_stem}_{start_tag}_{end_tag}_{clean_title}")
    };
    let bounded = truncate_utf8(&base, 180).trim_end_matches(['.', ' ']);
    let final_base = if bounded.is_empty() { "clip" } else { bounded };
    format!("{final_base}.mp4")
}

/// Converts a timeline X coordinate into a clamped millisecond timestamp within `view_start_ms..=view_end_ms`.
pub fn window_x_to_ms(
    x: f32,
    rect_min_x: f32,
    rect_width: f32,
    view_start_ms: u64,
    view_end_ms: u64,
) -> u64 {
    if rect_width <= 0.0 || view_end_ms <= view_start_ms {
        return view_start_ms;
    }
    let span = (view_end_ms - view_start_ms) as f64;
    let t = ((x - rect_min_x) / rect_width).clamp(0.0, 1.0) as f64;
    view_start_ms.saturating_add((t * span).round().clamp(0.0, span) as u64)
}

/// Converts a millisecond timestamp clamped within `view_start_ms..=view_end_ms` into a timeline X coordinate.
pub fn ms_to_window_x(
    ms: u64,
    rect_min_x: f32,
    rect_width: f32,
    view_start_ms: u64,
    view_end_ms: u64,
) -> f32 {
    if rect_width <= 0.0 || view_end_ms <= view_start_ms {
        return rect_min_x;
    }
    let clamped = ms.clamp(view_start_ms, view_end_ms);
    let ratio = ((clamped - view_start_ms) as f64 / (view_end_ms - view_start_ms) as f64) as f32;
    rect_min_x + ratio * rect_width
}

/// Converts a timeline X coordinate into a clamped millisecond timestamp within `0..=duration_ms`.
pub fn timeline_x_to_ms(x: f32, rect_min_x: f32, rect_width: f32, duration_ms: u64) -> u64 {
    window_x_to_ms(x, rect_min_x, rect_width, 0, duration_ms)
}

/// Converts a millisecond timestamp within `0..=duration_ms` into a timeline X coordinate.
pub fn ms_to_timeline_x(ms: u64, rect_min_x: f32, rect_width: f32, duration_ms: u64) -> f32 {
    ms_to_window_x(ms, rect_min_x, rect_width, 0, duration_ms)
}

/// Computes clean, evenly-spaced ruler tick timestamps in `[start_ms, end_ms]` with at most `max_ticks` entries.
pub fn compute_ruler_ticks(start_ms: u64, end_ms: u64, max_ticks: usize) -> Vec<u64> {
    if end_ms <= start_ms || max_ticks == 0 {
        return Vec::new();
    }
    if max_ticks == 1 {
        return vec![start_ms];
    }

    const NICE_STEPS_MS: &[u64] = &[
        1, 2, 5, 10, 20, 50, 100, 200, 500, 1_000, 2_000, 5_000, 10_000, 15_000, 30_000, 60_000,
        120_000, 300_000, 600_000, 900_000, 1_800_000, 3_600_000, 7_200_000, 14_400_000,
        28_800_000,
    ];

    let count_for_step = |step: u64| -> (u64, usize) {
        let first = start_ms.div_ceil(step).saturating_mul(step);
        if first > end_ms {
            (first, 0)
        } else {
            let count = ((end_ms - first) / step) as usize + 1;
            (first, count)
        }
    };

    let chosen_step = NICE_STEPS_MS
        .iter()
        .copied()
        .find(|&step| {
            let (_, count) = count_for_step(step);
            count >= 2 && count <= max_ticks
        })
        .or_else(|| {
            NICE_STEPS_MS.iter().copied().find(|&step| {
                let (_, count) = count_for_step(step);
                count >= 1 && count <= max_ticks
            })
        })
        .unwrap_or_else(|| ((end_ms - start_ms) / max_ticks as u64).max(1));

    let (first, _) = count_for_step(chosen_step);
    let mut ticks = Vec::new();
    let mut t = first;
    while t <= end_ms && ticks.len() < max_ticks {
        ticks.push(t);
        match t.checked_add(chosen_step) {
            Some(next) if next > t => t = next,
            _ => break,
        }
    }
    if ticks.is_empty() {
        ticks.push(start_ms);
    }
    ticks
}

/// Zooms the local timeline view window around `anchor_ms` while staying within `[seg_start, seg_end]`
/// and clamping the minimum span to `min_span_ms`.
pub fn zoom_window_around(
    view_start: u64,
    view_end: u64,
    seg_start: u64,
    seg_end: u64,
    anchor_ms: u64,
    zoom_factor: f64,
    min_span_ms: u64,
) -> (u64, u64) {
    if seg_end <= seg_start {
        return (seg_start, seg_end);
    }
    let seg_span = seg_end - seg_start;
    let effective_min = min_span_ms.max(1).min(seg_span);

    let mut cur_start = view_start.clamp(seg_start, seg_end);
    let mut cur_end = view_end.clamp(seg_start, seg_end);
    if cur_end <= cur_start {
        cur_start = seg_start;
        cur_end = seg_end;
    }
    let cur_span = cur_end - cur_start;

    let factor = if zoom_factor.is_finite() && zoom_factor > 0.0 {
        zoom_factor
    } else {
        1.0
    };
    let new_span = ((cur_span as f64) * factor)
        .round()
        .clamp(effective_min as f64, seg_span as f64) as u64;

    let clamped_anchor = anchor_ms.clamp(cur_start, cur_end);
    let anchor_ratio = ((clamped_anchor - cur_start) as f64) / (cur_span as f64);
    let ideal_start = (clamped_anchor as f64) - (new_span as f64) * anchor_ratio;

    let mut new_start = if ideal_start <= seg_start as f64 {
        seg_start
    } else {
        ideal_start.round() as u64
    };
    let mut new_end = new_start.saturating_add(new_span);
    if new_end > seg_end {
        new_end = seg_end;
        new_start = seg_end.saturating_sub(new_span).max(seg_start);
    }
    (new_start, new_end)
}

/// Pans the local timeline view window by `delta_ms`, clamping cleanly to `[seg_start, seg_end]`
/// while preserving window span.
pub fn pan_window_by(
    view_start: u64,
    view_end: u64,
    seg_start: u64,
    seg_end: u64,
    delta_ms: i64,
) -> (u64, u64) {
    if seg_end <= seg_start {
        return (seg_start, seg_end);
    }
    let cur_start = view_start.clamp(seg_start, seg_end);
    let cur_end = view_end.clamp(seg_start, seg_end);
    if cur_end <= cur_start {
        return (seg_start, seg_end);
    }
    let span = cur_end - cur_start;
    if delta_ms < 0 {
        let shift = delta_ms.unsigned_abs().min(cur_start - seg_start);
        let new_start = cur_start - shift;
        (new_start, new_start + span)
    } else {
        let shift = (delta_ms as u64).min(seg_end - cur_end);
        let new_start = cur_start + shift;
        (new_start, new_start + span)
    }
}

/// Hit-tests `In` and `Out` trim handles within `radius_px`, returning the closest handle if in range.
pub fn hit_test_trim_handle(
    pointer_x: f32,
    in_x: Option<f32>,
    out_x: Option<f32>,
    radius_px: f32,
) -> Option<MarkerTarget> {
    let d_in = in_x
        .map(|x| (pointer_x - x).abs())
        .filter(|&d| d <= radius_px);
    let d_out = out_x
        .map(|x| (pointer_x - x).abs())
        .filter(|&d| d <= radius_px);
    match (d_in, d_out) {
        (Some(di), Some(do_)) => {
            if di <= do_ {
                Some(MarkerTarget::Start)
            } else {
                Some(MarkerTarget::End)
            }
        }
        (Some(_), None) => Some(MarkerTarget::Start),
        (None, Some(_)) => Some(MarkerTarget::End),
        (None, None) => None,
    }
}

/// Clamps a drag-selection `[anchor_ms, current_ms]` into `0..=duration_ms` with minimum span sanity.
pub fn clamp_selection_range(
    anchor_ms: u64,
    current_ms: u64,
    duration_ms: u64,
    min_span_ms: u64,
) -> (u64, u64) {
    if duration_ms == 0 {
        return (0, 0);
    }
    let min_span = min_span_ms.max(1).min(duration_ms);
    let mut start = anchor_ms.min(current_ms).min(duration_ms);
    let mut end = anchor_ms.max(current_ms).min(duration_ms);
    if end.saturating_sub(start) < min_span {
        end = start.saturating_add(min_span).min(duration_ms);
        if end.saturating_sub(start) < min_span {
            start = end.saturating_sub(min_span);
        }
    }
    (start, end)
}

fn toggle_clip_preview(app: &mut TorrNReelApp) {
    if app.player_ui.preview_playing {
        app.stop_clip_preview();
        if app.player_playing {
            app.toggle_play_pause();
        }
    } else {
        app.start_clip_preview();
    }
}

fn apply_hotkey_action(app: &mut TorrNReelApp, action: PlayerHotkeyAction) {
    match action {
        PlayerHotkeyAction::ToggleClipPreview => toggle_clip_preview(app),
        PlayerHotkeyAction::TogglePlayPause => app.toggle_play_pause(),
        PlayerHotkeyAction::SetIn => {
            if let Some((seg_start, seg_end)) = app.active_segment_bounds() {
                app.player_ui
                    .set_in_at(app.player_position_ms, seg_start, seg_end);
            }
        }
        PlayerHotkeyAction::SetOut => {
            if let Some((seg_start, seg_end)) = app.active_segment_bounds() {
                app.player_ui
                    .set_out_at(app.player_position_ms, seg_start, seg_end);
            }
        }
        PlayerHotkeyAction::GoIn => {
            let target = app.active_segment_bounds().map_or(
                app.player_ui.clip_start_ms,
                |(seg_start, seg_end)| app.player_ui.clip_start_ms.clamp(seg_start, seg_end),
            );
            app.seek_global(target);
        }
        PlayerHotkeyAction::GoOut => {
            let target = app.active_segment_bounds().map_or(
                app.player_ui.clip_end_ms,
                |(seg_start, seg_end)| app.player_ui.clip_end_ms.clamp(seg_start, seg_end),
            );
            app.seek_global(target);
        }
        PlayerHotkeyAction::SeekDeltaMs(delta_ms) => {
            if let Some((seg_start, seg_end)) = app.active_segment_bounds() {
                let target = if delta_ms >= 0 {
                    app.player_position_ms.saturating_add(delta_ms as u64)
                } else {
                    app.player_position_ms.saturating_sub(delta_ms.unsigned_abs())
                }
                .clamp(seg_start, seg_end);
                app.seek_global(target);
            }
        }
        PlayerHotkeyAction::StepFrame(delta_frames) => {
            app.step_playhead_frame(delta_frames);
        }
    }
}

/// Renders Level 3: Video Player, Subtitles, Timelines, and Clip Export view.
pub fn show(ui: &mut egui::Ui, app: &mut TorrNReelApp) {
    let tr = i18n::tr(app.settings.language);
    let Some(opened) = app.opened_torrent.clone() else {
        if empty_state(ui, tr.no_torrent_open, "", Some(tr.back_to_library)) {
            app.back_to_library();
        }
        return;
    };
    let Some(file_id) = app.active_video_id else {
        if empty_state(ui, tr.no_video_selected, "", Some(tr.back_button)) {
            app.back_from_player();
        }
        return;
    };

    let video_file_name = opened
        .files
        .iter()
        .find(|f| f.file_id == file_id)
        .map(|f| f.relative_path.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("Video #{file_id}"));

    if render_top_bar(ui, app, &opened.info_hash, file_id, &video_file_name) {
        return;
    }

    ui.add_space(6.0);

    let wants_keyboard = ui.ctx().egui_wants_keyboard_input();
    let hotkey_action = ui.input(|i| {
        compute_hotkey_action(wants_keyboard, app.active_segment_id.is_some(), i)
    });
    if let Some(action) = hotkey_action {
        apply_hotkey_action(app, action);
    }

    let subtitle_files: Vec<_> = opened
        .subtitle_files()
        .into_iter()
        .cloned()
        .collect();

    egui::Panel::left("player_subtitles_panel")
        .resizable(true)
        .default_size(290.0)
        .min_size(220.0)
        .max_size(380.0)
        .show(ui, |ui| {
            render_subtitles_panel(ui, app, &opened.info_hash, file_id, &subtitle_files);
        });

    egui::Panel::right("player_clips_panel")
        .resizable(true)
        .default_size(320.0)
        .min_size(260.0)
        .max_size(380.0)
        .show(ui, |ui| {
            render_clips_panel(ui, app, &opened.info_hash, file_id);
        });

    egui::CentralPanel::default().show(ui, |ui| {
        render_center_area(ui, app, &opened.info_hash, file_id);
    });
}

/// Returns `true` if navigation left the player view.
fn render_top_bar(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    info_hash: &str,
    file_id: usize,
    video_file_name: &str,
) -> bool {
    let lang = app.settings.language;
    let tr = i18n::tr(lang);

    let mut go_back = false;
    let mut open_settings = false;
    let mut retry_probe = false;
    let mut start_full = false;
    let mut stop_full = false;
    let mut cancel_task_id: Option<String> = None;

    let v_state = app.active_video_state().cloned();
    let is_fully_downloaded = v_state.as_ref().is_some_and(|v| v.is_fully_downloaded);
    let has_probe = v_state.as_ref().is_some_and(|v| v.probe.is_some());
    let is_probing = app.probing_video_id == Some(file_id);

    let full_task_id = TorrentEngine::full_download_task_id(info_hash, file_id);
    let full_progress = app
        .active_downloads
        .iter()
        .find(|t| t.task_id == full_task_id)
        .and_then(|t| match t.status {
            DownloadStatus::Running { progress } => Some(progress),
            _ => None,
        });
    let is_full_running = full_progress.is_some()
        || app.engine.is_full_download_active(info_hash, file_id);

    let chunk_tasks: Vec<_> = app
        .active_downloads
        .iter()
        .filter(|t| {
            t.info_hash.eq_ignore_ascii_case(info_hash)
                && t.file_id == file_id
                && matches!(t.kind, DownloadKind::Chunk { .. })
        })
        .cloned()
        .collect();

    let display_name = Path::new(video_file_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(video_file_name);

    egui::Frame::NONE
        .fill(theme::BG_PANEL)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            egui::Sides::new()
                .shrink_left()
                .truncate()
                .height(28.0)
                .show(
                    ui,
                    |ui| {
                        let prev_wrap = ui.style().wrap_mode;
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        if ghost_button(ui, true, tr.back_button).clicked() {
                            go_back = true;
                        }
                        ui.style_mut().wrap_mode = prev_wrap;

                        let reserve_probe_w = if is_probing {
                            let text_w = ui
                                .painter()
                                .layout_no_wrap(
                                    tr.probing_metadata.to_string(),
                                    egui::TextStyle::Small.resolve(ui.style()),
                                    theme::TEXT_MUTED,
                                )
                                .size()
                                .x;
                            text_w
                                + ui.spacing().interact_size.y
                                + ui.spacing().item_spacing.x * 3.0
                        } else if !has_probe {
                            let badge_w = ui
                                .painter()
                                .layout_no_wrap(
                                    tr.not_probed.to_string(),
                                    egui::TextStyle::Small.resolve(ui.style()),
                                    theme::WARNING,
                                )
                                .size()
                                .x
                                + 18.0;
                            let retry_w = ui
                                .painter()
                                .layout_no_wrap(
                                    tr.retry.to_string(),
                                    egui::TextStyle::Button.resolve(ui.style()),
                                    theme::TEXT_PRIMARY,
                                )
                                .size()
                                .x
                                + ui.spacing().button_padding.x * 2.0;
                            badge_w + retry_w + ui.spacing().item_spacing.x * 3.0
                        } else {
                            0.0
                        };
                        let max_name_w = (ui.available_width() - reserve_probe_w).max(60.0);
                        ui.scope(|ui| {
                            ui.set_max_width(max_name_w);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(display_name)
                                        .strong()
                                        .color(theme::TEXT_PRIMARY),
                                )
                                .truncate(),
                            )
                            .on_hover_text(video_file_name);
                        });

                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        if is_probing {
                            ui.spinner();
                            ui.label(
                                egui::RichText::new(tr.probing_metadata)
                                    .small()
                                    .color(theme::TEXT_MUTED),
                            );
                        } else if !has_probe {
                            let err_hint = app.probe_error.as_deref().unwrap_or(tr.not_probed);
                            ui.horizontal(|ui| {
                                badge(ui, tr.not_probed, BadgeTone::Yellow);
                            })
                            .response
                            .on_hover_text(err_hint);
                            if ghost_button(ui, true, tr.retry).clicked() {
                                retry_probe = true;
                            }
                        }
                        ui.style_mut().wrap_mode = prev_wrap;
                    },
                    |ui| {
                        let prev_wrap = ui.style().wrap_mode;
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);

                        if ghost_button(ui, true, &format!("⚙ {}", tr.settings_button)).clicked() {
                            open_settings = true;
                        }

                        if let Some(stats) = app.engine.torrent_stats(info_hash) {
                            let tone = if stats.connected_peers > 0 {
                                BadgeTone::Sky
                            } else {
                                BadgeTone::Neutral
                            };
                            badge(
                                ui,
                                &i18n::peers_speed(lang, stats.connected_peers, stats.download_speed_mbps),
                                tone,
                            );
                        }

                        if is_fully_downloaded {
                            badge(ui, tr.full_100_badge, BadgeTone::Green);
                        } else if is_full_running {
                            if ghost_button(ui, true, tr.stop).clicked() {
                                stop_full = true;
                            }
                            let pct = full_progress.unwrap_or(0.0).clamp(0.0, 1.0);
                            ui.add(
                                egui::ProgressBar::new(pct)
                                    .desired_width(110.0)
                                    .text(format!("{:.0}%", pct * 100.0)),
                            );
                        } else if ghost_button(ui, true, tr.download_full).clicked() {
                            start_full = true;
                        }

                        if !chunk_tasks.is_empty() {
                            let chunks_btn = ui.add(
                                egui::Button::new(
                                    egui::RichText::new(i18n::active_chunks_button(
                                        lang,
                                        chunk_tasks.len(),
                                    ))
                                    .small()
                                    .color(theme::ACCENT_BRIGHT),
                                )
                                .fill(egui::Color32::from_rgba_unmultiplied(0x02, 0x84, 0xC7, 36))
                                .stroke(egui::Stroke::new(1.0, theme::ACCENT))
                                .corner_radius(egui::CornerRadius::same(10)),
                            );
                            egui::Popup::from_toggle_button_response(&chunks_btn)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_min_width(280.0);
                                    for task in &chunk_tasks {
                                        let pct = match task.status {
                                            DownloadStatus::Running { progress } => {
                                                progress.clamp(0.0, 1.0)
                                            }
                                            _ => 0.0,
                                        };
                                        let range_label = match task.kind {
                                            DownloadKind::Chunk {
                                                start_ms, end_ms, ..
                                            } if end_ms > start_ms => format!(
                                                "{}–{}",
                                                ui::format_ms(start_ms),
                                                ui::format_ms(end_ms)
                                            ),
                                            _ => task.label.clone(),
                                        };
                                        ui.horizontal(|ui| {
                                            ui.monospace(&range_label);
                                            ui.add(
                                                egui::ProgressBar::new(pct)
                                                    .desired_width(90.0)
                                                    .text(format!("{:.0}%", pct * 100.0)),
                                            );
                                            if ghost_button(ui, true, "×")
                                                .on_hover_text(tr.cancel)
                                                .clicked()
                                            {
                                                cancel_task_id = Some(task.task_id.clone());
                                            }
                                        });
                                    }
                                });
                        }

                        ui.style_mut().wrap_mode = prev_wrap;
                    },
                );
        });

    if go_back {
        app.back_from_player();
        return true;
    }
    if open_settings {
        app.open_settings_modal();
    }
    if retry_probe {
        app.retry_probe_active_video();
    }
    if start_full {
        app.start_full_download(info_hash, file_id);
    }
    if stop_full {
        app.stop_full_download(info_hash, file_id);
    }
    if let Some(tid) = cancel_task_id {
        app.cancel_download_task(&tid);
    }

    false
}

/// Computes padded `(start_ms, end_ms)` clip bounds from a subtitle cue, clamped to `duration_ms`.
pub fn cue_marker_bounds(
    cue_start_ms: u64,
    cue_end_ms: u64,
    padding_ms: u64,
    duration_ms: u64,
) -> (u64, u64) {
    let raw_start = cue_start_ms.saturating_sub(padding_ms);
    let raw_end = cue_end_ms.max(cue_start_ms).saturating_add(padding_ms);
    if duration_ms == 0 {
        return (raw_start, raw_end.max(raw_start.saturating_add(1)));
    }
    let start = raw_start.min(duration_ms.saturating_sub(1));
    let end = raw_end.clamp(start.saturating_add(1), duration_ms);
    (start, end)
}

fn lowercase_query_chars(query: &str) -> Vec<char> {
    query
        .trim()
        .chars()
        .flat_map(char::to_lowercase)
        .collect()
}

fn contains_case_insensitive_lower(text: &str, query_lower: &[char]) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    for (start_byte, _) in text.char_indices() {
        let rest = &text[start_byte..];
        let mut q_idx = 0usize;
        for ch in rest.chars() {
            let mut matched_all = true;
            for lc in ch.to_lowercase() {
                if q_idx < query_lower.len() && lc == query_lower[q_idx] {
                    q_idx += 1;
                } else {
                    matched_all = false;
                    break;
                }
            }
            if !matched_all {
                break;
            }
            if q_idx == query_lower.len() {
                return true;
            }
        }
    }
    false
}

fn find_case_insensitive_ranges_lower(text: &str, query_lower: &[char]) -> Vec<(usize, usize)> {
    if query_lower.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut char_iter = text.char_indices().peekable();
    while let Some(&(start_byte, _)) = char_iter.peek() {
        let rest = &text[start_byte..];
        let mut q_idx = 0usize;
        let mut match_end_byte: Option<usize> = None;
        for (rel_byte, ch) in rest.char_indices() {
            let mut matched_all = true;
            for lc in ch.to_lowercase() {
                if q_idx < query_lower.len() && lc == query_lower[q_idx] {
                    q_idx += 1;
                } else {
                    matched_all = false;
                    break;
                }
            }
            if !matched_all {
                break;
            }
            if q_idx == query_lower.len() {
                match_end_byte = Some(start_byte + rel_byte + ch.len_utf8());
                break;
            }
        }
        if let Some(end_byte) = match_end_byte {
            ranges.push((start_byte, end_byte));
            while let Some(&(b, _)) = char_iter.peek() {
                if b < end_byte {
                    char_iter.next();
                } else {
                    break;
                }
            }
        } else {
            char_iter.next();
        }
    }
    ranges
}

#[cfg(test)]
fn find_case_insensitive_ranges(text: &str, query: &str) -> Vec<(usize, usize)> {
    let query_lower = lowercase_query_chars(query);
    find_case_insensitive_ranges_lower(text, &query_lower)
}

fn build_cue_text_job(
    text: &str,
    query_lower: &[char],
    font_id: &egui::FontId,
    base_color: egui::Color32,
    wrap_width: f32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob {
        wrap: egui::text::TextWrapping {
            max_width: wrap_width.max(40.0),
            ..Default::default()
        },
        ..Default::default()
    };
    let normal_fmt = egui::TextFormat {
        font_id: font_id.clone(),
        color: base_color,
        ..Default::default()
    };
    let highlight_fmt = egui::TextFormat {
        font_id: font_id.clone(),
        color: theme::CLIP_AMBER,
        background: egui::Color32::from_rgba_unmultiplied(0xF5, 0x9E, 0x0B, 48),
        underline: egui::Stroke::new(1.0, theme::CLIP_AMBER),
        ..Default::default()
    };
    let ranges = find_case_insensitive_ranges_lower(text, query_lower);
    let mut cursor = 0usize;
    for (s, e) in ranges {
        if s > cursor {
            job.append(&text[cursor..s], 0.0, normal_fmt.clone());
        }
        job.append(&text[s..e], 0.0, highlight_fmt.clone());
        cursor = e;
    }
    if cursor < text.len() {
        job.append(&text[cursor..], 0.0, normal_fmt);
    }
    job
}

fn estimate_cue_card_height(text: &str, wrap_width: f32) -> f32 {
    let chars_per_line = (wrap_width.max(80.0) / 7.2).max(12.0);
    let mut lines = 0usize;
    for line in text.split('\n') {
        let char_count = line.chars().count().max(1);
        lines += ((char_count as f32) / chars_per_line).ceil() as usize;
    }
    43.0 + (lines.max(1) as f32) * 18.0
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct VirtualCueWindow {
    top_spacer: f32,
    bottom_spacer: f32,
    first_vis_pos: usize,
    last_vis_pos: usize,
    active_target_y: Option<(f32, f32)>,
}

#[allow(clippy::too_many_arguments)]
fn compute_virtualized_cue_window(
    cues: &[crate::subtitle_index::SubtitleCue],
    filtered_indices: &[usize],
    cached_heights: &[f32],
    wrap_width: f32,
    viewport_min_y: f32,
    viewport_max_y: f32,
    overscan_px: f32,
    active_cue_idx: Option<usize>,
) -> VirtualCueWindow {
    let min_vis_y = (viewport_min_y - overscan_px).max(0.0);
    let max_vis_y = viewport_max_y + overscan_px;

    let mut y = 0.0_f32;
    let mut top_spacer = 0.0_f32;
    let mut first_vis_pos = filtered_indices.len();
    let mut last_vis_pos = filtered_indices.len();
    let mut vis_bottom_y = 0.0_f32;
    let mut active_target_y = None;

    for (pos, &cue_idx) in filtered_indices.iter().enumerate() {
        let h = cached_heights
            .get(cue_idx)
            .copied()
            .filter(|&v| v > 0.0)
            .unwrap_or_else(|| estimate_cue_card_height(&cues[cue_idx].text, wrap_width));
        let row_top = y;
        let row_bottom = y + h;
        if active_cue_idx == Some(cue_idx) {
            active_target_y = Some((row_top, row_bottom));
        }
        if first_vis_pos == filtered_indices.len() && row_bottom >= min_vis_y {
            first_vis_pos = pos;
            top_spacer = row_top;
        }
        if pos >= first_vis_pos && row_top <= max_vis_y {
            last_vis_pos = pos + 1;
            vis_bottom_y = row_bottom;
        }
        y = row_bottom;
    }

    if first_vis_pos == filtered_indices.len() {
        top_spacer = y;
        vis_bottom_y = y;
    }
    let bottom_spacer = (y - vis_bottom_y).max(0.0);

    VirtualCueWindow {
        top_spacer,
        bottom_spacer,
        first_vis_pos,
        last_vis_pos,
        active_target_y,
    }
}

#[allow(clippy::too_many_arguments)]
fn detect_manual_subtitle_scroll(
    scrollbar_dragging: &mut bool,
    scroll_outer_rect: egui::Rect,
    inner_rect: egui::Rect,
    pointer_pos: Option<egui::Pos2>,
    primary_down: bool,
    primary_pressed: bool,
    scroll_delta_y: f32,
    prev_offset_y: Option<f32>,
    curr_offset_y: f32,
) -> bool {
    if primary_pressed
        && pointer_pos.is_some_and(|p| scroll_outer_rect.contains(p) && p.x >= inner_rect.max.x - 2.0)
    {
        *scrollbar_dragging = true;
    } else if !primary_down {
        *scrollbar_dragging = false;
    }

    let wheel_scrolled =
        pointer_pos.is_some_and(|p| scroll_outer_rect.contains(p)) && scroll_delta_y.abs() > 0.1;
    let bar_dragged = *scrollbar_dragging
        && primary_down
        && prev_offset_y.is_some_and(|prev| (curr_offset_y - prev).abs() > 0.1);

    wheel_scrolled || bar_dragged
}

fn cue_action_button(
    ui: &mut egui::Ui,
    label: &str,
    tooltip: &str,
    accent: bool,
) -> egui::Response {
    let (fill, border, fg) = if accent {
        (
            theme::CLIP_AMBER_DIM,
            theme::CLIP_AMBER,
            theme::CLIP_AMBER,
        )
    } else {
        (theme::BG_PANEL, theme::BORDER, theme::TEXT_PRIMARY)
    };
    let btn = egui::Button::new(egui::RichText::new(label).monospace().small().color(fg))
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, border))
        .corner_radius(egui::CornerRadius::same(4))
        .min_size(egui::vec2(22.0, 20.0));
    ui.add(btn).on_hover_text(tooltip)
}

fn render_subtitles_panel(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    info_hash: &str,
    file_id: usize,
    subtitle_files: &[crate::model::TorrentFileInfo],
) {
    let lang = app.settings.language;
    let tr = i18n::tr(lang);

    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(tr.subtitles_title)
                .heading()
                .strong()
                .color(theme::TEXT_PRIMARY),
        );
        if app.loading_subtitle_source.is_some() && !app.active_subtitles.is_empty() {
            ui.spinner();
            ui.label(
                egui::RichText::new(tr.updating)
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let follow = app.player_ui.follow_subtitles;
            let follow_resp = if follow {
                primary_button(ui, true, tr.subtitles_follow)
            } else {
                ghost_button(ui, true, tr.subtitles_follow)
            };
            if follow_resp.clicked() {
                app.player_ui.follow_subtitles = !follow;
                app.player_ui.last_followed_cue_idx = None;
            }
        });
    });
    ui.add_space(6.0);

    let embedded_tracks = app
        .active_video_state()
        .and_then(|v| v.probe.as_ref())
        .map(|p| p.embedded_subtitle_tracks.clone())
        .unwrap_or_default();

    if subtitle_files.is_empty() && embedded_tracks.is_empty() {
        if app.probing_video_id == Some(file_id) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr.checking_embedded_subtitles);
            });
        } else {
            ui.label(
                egui::RichText::new(tr.no_subtitles_found).color(theme::TEXT_MUTED),
            );
        }
        return;
    }

    let selected_source = app
        .active_video_state()
        .and_then(crate::app::selected_subtitle_source);

    let selected_label = match selected_source {
        Some(crate::app::SubtitleSource::External(id)) => subtitle_files
            .iter()
            .find(|f| f.file_id == id)
            .map(|f| {
                f.relative_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| f.relative_path.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| tr.none.to_string()),
        Some(crate::app::SubtitleSource::Embedded(ord)) => embedded_tracks
            .get(ord)
            .map(|track| {
                format_stream_track_label(
                    tr.embedded_track_prefix,
                    ord,
                    track.language.as_deref(),
                    track.title.as_deref(),
                    &track.codec,
                )
            })
            .unwrap_or_else(|| i18n::embedded_track_numbered(lang, ord + 1)),
        None => tr.none.to_string(),
    };

    let mut next_selected: Option<Option<crate::app::SubtitleSource>> = None;
    egui::ComboBox::from_id_salt("subtitle_file_combo")
        .width(ui.available_width())
        .selected_text(selected_label)
        .show_ui(ui, |ui| {
            if ui.selectable_label(selected_source.is_none(), tr.none).clicked() {
                next_selected = Some(None);
            }
            for sub in subtitle_files {
                let name = sub.relative_path.to_string_lossy();
                let source = crate::app::SubtitleSource::External(sub.file_id);
                if ui
                    .selectable_label(selected_source == Some(source), name.as_ref())
                    .clicked()
                {
                    next_selected = Some(Some(source));
                }
            }
            for (ord, track) in embedded_tracks.iter().enumerate() {
                let label = format_stream_track_label(
                    tr.embedded_track_prefix,
                    ord,
                    track.language.as_deref(),
                    track.title.as_deref(),
                    &track.codec,
                );
                let source = crate::app::SubtitleSource::Embedded(ord);
                if ui
                    .selectable_label(selected_source == Some(source), label)
                    .clicked()
                {
                    next_selected = Some(Some(source));
                }
            }
        });
    if let Some(sel) = next_selected {
        app.player_ui.last_followed_cue_idx = None;
        app.select_subtitle_source(sel);
    }

    let query_lower = lowercase_query_chars(&app.player_ui.subtitle_query);
    let filtered_indices: Vec<usize> = app
        .active_subtitles
        .iter()
        .enumerate()
        .filter(|(_, cue)| contains_case_insensitive_lower(&cue.text, &query_lower))
        .map(|(idx, _)| idx)
        .collect();

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let total_cues = app.active_subtitles.len();
        let has_query = !app.player_ui.subtitle_query.is_empty();
        let counter_text = (total_cues > 0)
            .then(|| format!("{} / {}", filtered_indices.len(), total_cues));
        let reserved_counter = counter_text.as_ref().map_or(0.0, |t| {
            ui.painter()
                .layout_no_wrap(
                    t.clone(),
                    egui::TextStyle::Small.resolve(ui.style()),
                    theme::TEXT_MUTED,
                )
                .size()
                .x
                + 18.0
                + ui.spacing().item_spacing.x
        });
        let reserved_clear = if has_query {
            ui.painter()
                .layout_no_wrap(
                    tr.clear.to_string(),
                    egui::TextStyle::Button.resolve(ui.style()),
                    theme::TEXT_PRIMARY,
                )
                .size()
                .x
                + ui.spacing().button_padding.x * 2.0
                + ui.spacing().item_spacing.x
        } else {
            0.0
        };
        let input_width = (ui.available_width() - reserved_counter - reserved_clear - 4.0).max(60.0);

        let edit_resp = ui.add(
            egui::TextEdit::singleline(&mut app.player_ui.subtitle_query)
                .desired_width(input_width)
                .hint_text(tr.subtitles_search_hint),
        );
        if edit_resp.changed() {
            app.player_ui.last_followed_cue_idx = None;
        }
        if has_query && ghost_button(ui, true, tr.clear).clicked() {
            app.player_ui.subtitle_query.clear();
            app.player_ui.last_followed_cue_idx = None;
        }
        if let Some(counter) = counter_text {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let tone = if query_lower.is_empty() {
                    BadgeTone::Neutral
                } else if filtered_indices.is_empty() {
                    BadgeTone::Red
                } else {
                    BadgeTone::Sky
                };
                badge(ui, &counter, tone);
            });
        }
    });

    let duration_ms = app
        .active_video_state()
        .and_then(|v| v.probe.as_ref())
        .map_or(0, |p| p.duration_ms);
    let is_fully_downloaded = app
        .active_video_state()
        .is_some_and(|v| v.is_fully_downloaded);

    let is_external_source =
        matches!(selected_source, Some(crate::app::SubtitleSource::External(_)));
    let selected_count = app.player_ui.checked_cue_indices.len();
    if is_external_source && !is_fully_downloaded && selected_count > 0 {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let can_batch = duration_ms > 0;
            if primary_button(ui, can_batch, &i18n::download_selected(lang, selected_count))
                .on_disabled_hover_text(tr.probing_metadata)
                .clicked()
            {
                let mut indices: Vec<usize> = app.player_ui.checked_cue_indices.drain().collect();
                indices.sort_unstable();
                let before = app.settings.initial_chunk_before_ms;
                let after = app.settings.initial_chunk_after_ms;
                let targets: Vec<(u64, u64)> = indices
                    .into_iter()
                    .filter_map(|idx| app.active_subtitles.get(idx).map(|c| c.start_ms))
                    .map(|t| chunk_cache::compute_point_window(t, duration_ms, before, after))
                    .filter(|(s, e)| e > s)
                    .collect();

                for (start_ms, end_ms) in targets {
                    let label = format!("{}–{}", ui::format_ms(start_ms), ui::format_ms(end_ms));
                    app.spawn_chunk_download_for_active_video(
                        start_ms,
                        end_ms,
                        false,
                        None,
                        label,
                    );
                }
            }
            if ghost_button(ui, true, tr.clear).clicked() {
                app.player_ui.checked_cue_indices.clear();
            }
        });
    }

    ui.separator();

    if selected_source.is_some()
        && app.loading_subtitle_source == selected_source
        && app.active_subtitles.is_empty()
    {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(tr.loading_subtitle_cues);
        });
        return;
    }

    if let Some(source) = selected_source
        && app.active_subtitles.is_empty()
    {
        match source {
            crate::app::SubtitleSource::External(_) => {
                ui.label(
                    egui::RichText::new(tr.subtitle_file_empty).color(theme::TEXT_MUTED),
                );
            }
            crate::app::SubtitleSource::Embedded(_) => {
                if app.active_segments_missing_subtitles {
                    ui.label(
                        egui::RichText::new(tr.older_segments_missing_subtitles)
                            .color(theme::TEXT_MUTED),
                    );
                    ui.add_space(4.0);
                    if ghost_button(ui, true, tr.refresh_subtitles_segments).clicked() {
                        app.refresh_segments_for_embedded_subtitles();
                    }
                } else {
                    ui.label(
                        egui::RichText::new(tr.no_embedded_subtitles_yet).color(theme::TEXT_MUTED),
                    );
                }
            }
        }
        return;
    }

    if app.active_segments_missing_subtitles
        && matches!(selected_source, Some(crate::app::SubtitleSource::Embedded(_)))
    {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(tr.older_segments_missing_subtitles)
                    .small()
                    .color(theme::TEXT_MUTED),
            );
            if ghost_button(ui, true, tr.refresh).clicked() {
                app.refresh_segments_for_embedded_subtitles();
            }
        });
        ui.add_space(4.0);
    }

    if filtered_indices.is_empty() {
        ui.label(egui::RichText::new(tr.no_matching_cues).color(theme::TEXT_MUTED));
        return;
    }

    let segments = app
        .active_video_state()
        .map(|v| v.segments.clone())
        .unwrap_or_default();

    let active_cue_idx = app
        .active_subtitles
        .iter()
        .rposition(|cue| app.player_position_ms >= cue.start_ms && app.player_position_ms <= cue.end_ms);
    if !app.player_ui.follow_subtitles || active_cue_idx.is_none() {
        app.player_ui.last_followed_cue_idx = None;
    }

    let body_font = egui::TextStyle::Body.resolve(ui.style());
    let mut jump_cue_ms: Option<u64> = None;
    let mut pending_cut_action: Option<(CueCutMode, u64, u64)> = None;
    let scroll_outer_rect = ui.available_rect_before_wrap();

    let scroll_out = egui::ScrollArea::vertical()
        .id_salt("subtitles_scroll")
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, viewport| {
            let avail_w = ui.available_width();
            if app.player_ui.subtitle_cache_seq != app.subtitle_load_seq
                || app.player_ui.subtitle_cache_len != app.active_subtitles.len()
                || (app.player_ui.subtitle_cache_width - avail_w).abs() > 2.0
            {
                app.player_ui.subtitle_row_heights.clear();
                app.player_ui
                    .subtitle_row_heights
                    .resize(app.active_subtitles.len(), 0.0);
                app.player_ui.subtitle_cache_seq = app.subtitle_load_seq;
                app.player_ui.subtitle_cache_len = app.active_subtitles.len();
                app.player_ui.subtitle_cache_width = avail_w;
            }

            let wrap_width = (avail_w - 16.0).max(40.0);
            let win = compute_virtualized_cue_window(
                &app.active_subtitles,
                &filtered_indices,
                &app.player_ui.subtitle_row_heights,
                wrap_width,
                viewport.min.y,
                viewport.max.y,
                60.0,
                active_cue_idx,
            );

            let content_origin = ui.cursor().min;
            if app.player_ui.follow_subtitles
                && let Some(target_cue) = active_cue_idx
                && app.player_ui.last_followed_cue_idx != Some(target_cue)
                && !filtered_indices[win.first_vis_pos..win.last_vis_pos].contains(&target_cue)
                && let Some((target_top, target_bottom)) = win.active_target_y
            {
                let target_rect = egui::Rect::from_min_max(
                    egui::pos2(content_origin.x, content_origin.y + target_top),
                    egui::pos2(
                        content_origin.x + avail_w.max(40.0),
                        content_origin.y + target_bottom,
                    ),
                );
                ui.scroll_to_rect(target_rect, Some(egui::Align::Center));
            }

            let prev_spacing_y = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;

            if win.top_spacer > 0.0 {
                ui.allocate_space(egui::vec2(avail_w.max(1.0), win.top_spacer));
            }

            for &cue_idx in &filtered_indices[win.first_vis_pos..win.last_vis_pos] {
                let cue = &app.active_subtitles[cue_idx];
                let covered = is_fully_downloaded
                    || chunk_cache::find_covering_segment(&segments, cue.start_ms).is_some();
                let is_current_cue = app.player_position_ms >= cue.start_ms
                    && app.player_position_ms <= cue.end_ms;
                let mut checked = app.player_ui.checked_cue_indices.contains(&cue_idx);

                let card_fill = if is_current_cue {
                    egui::Color32::from_rgba_unmultiplied(0x02, 0x84, 0xC7, 28)
                } else {
                    theme::BG_CARD
                };
                let card_stroke = if is_current_cue {
                    egui::Stroke::new(1.5, theme::ACCENT_BRIGHT)
                } else {
                    egui::Stroke::new(1.0, theme::BORDER)
                };

                let card_resp = egui::Frame::NONE
                    .fill(card_fill)
                    .stroke(card_stroke)
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = prev_spacing_y;
                        ui.horizontal(|ui| {
                            if is_external_source
                                && !is_fully_downloaded
                                && ui.checkbox(&mut checked, "").changed()
                            {
                                if checked {
                                    app.player_ui.checked_cue_indices.insert(cue_idx);
                                } else {
                                    app.player_ui.checked_cue_indices.remove(&cue_idx);
                                }
                            }

                            let (dot_char, dot_color) = if covered {
                                ("●", theme::ACCENT_BRIGHT)
                            } else {
                                ("○", theme::TEXT_MUTED)
                            };
                            ui.label(egui::RichText::new(dot_char).small().color(dot_color));
                            ui.label(
                                egui::RichText::new(ui::format_ms(cue.start_ms))
                                    .monospace()
                                    .small()
                                    .color(if is_current_cue {
                                        theme::ACCENT_BRIGHT
                                    } else {
                                        theme::TEXT_MUTED
                                    }),
                            );

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if cue_action_button(
                                        ui,
                                        "✂",
                                        tr.cue_use_as_clip_tooltip,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        pending_cut_action = Some((
                                            CueCutMode::WholeClip,
                                            cue.start_ms,
                                            cue.end_ms,
                                        ));
                                    }
                                    if cue_action_button(ui, "]", tr.cue_set_out_tooltip, false)
                                        .clicked()
                                    {
                                        pending_cut_action =
                                            Some((CueCutMode::SetOut, cue.start_ms, cue.end_ms));
                                    }
                                    if cue_action_button(ui, "[", tr.cue_set_in_tooltip, false)
                                        .clicked()
                                    {
                                        pending_cut_action =
                                            Some((CueCutMode::SetIn, cue.start_ms, cue.end_ms));
                                    }
                                },
                            );
                        });

                        ui.add_space(3.0);
                        let text_color = if is_current_cue || covered {
                            theme::TEXT_PRIMARY
                        } else {
                            theme::TEXT_MUTED
                        };
                        let job = build_cue_text_job(
                            &cue.text,
                            &query_lower,
                            &body_font,
                            text_color,
                            ui.available_width(),
                        );
                        let text_resp = ui
                            .add(egui::Label::new(job).sense(egui::Sense::click()))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(if covered {
                                format!("{}\n{}", cue.text, tr.cue_jump_tooltip)
                            } else {
                                format!("{}\n{}", cue.text, tr.cue_download_open_tooltip)
                            });
                        if text_resp.clicked() {
                            jump_cue_ms = Some(cue.start_ms);
                        }
                    })
                    .response;

                if app.player_ui.follow_subtitles
                    && active_cue_idx == Some(cue_idx)
                    && app.player_ui.last_followed_cue_idx != Some(cue_idx)
                {
                    card_resp.scroll_to_me(Some(egui::Align::Center));
                    app.player_ui.last_followed_cue_idx = Some(cue_idx);
                }

                ui.allocate_space(egui::vec2(avail_w.max(1.0), 4.0));
                if let Some(slot) = app.player_ui.subtitle_row_heights.get_mut(cue_idx) {
                    *slot = card_resp.rect.height() + 4.0;
                }
            }

            if win.bottom_spacer > 0.0 {
                ui.allocate_space(egui::vec2(avail_w.max(1.0), win.bottom_spacer));
            }
            ui.spacing_mut().item_spacing.y = prev_spacing_y;
        });

    let curr_offset_y = scroll_out.state.clamped_offset().y;
    let (pointer_pos, primary_down, primary_pressed, scroll_delta_y) = ui.input(|i| {
        (
            i.pointer.hover_pos().or_else(|| i.pointer.interact_pos()),
            i.pointer.primary_down(),
            i.pointer.primary_pressed(),
            i.smooth_scroll_delta.y,
        )
    });
    let manual_scroll = detect_manual_subtitle_scroll(
        &mut app.player_ui.subtitle_scrollbar_dragging,
        scroll_outer_rect,
        scroll_out.inner_rect,
        pointer_pos,
        primary_down,
        primary_pressed,
        scroll_delta_y,
        app.player_ui.last_subtitle_scroll_y,
        curr_offset_y,
    );
    app.player_ui.last_subtitle_scroll_y = Some(curr_offset_y);
    if manual_scroll && app.player_ui.follow_subtitles {
        app.player_ui.follow_subtitles = false;
        app.player_ui.last_followed_cue_idx = None;
    }

    if let Some((mode, cue_start_ms, cue_end_ms)) = pending_cut_action {
        app.apply_cue_cut_action(info_hash, file_id, mode, cue_start_ms, cue_end_ms);
    } else if let Some(target_ms) = jump_cue_ms {
        app.jump_or_fetch_at(info_hash, file_id, target_ms, true);
    }
}

fn render_center_area(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    info_hash: &str,
    file_id: usize,
) {
    let v_state = app.active_video_state().cloned();
    let probe = v_state.as_ref().and_then(|v| v.probe.clone());
    let duration_ms = probe.as_ref().map_or(0, |p| p.duration_ms);

    egui::Panel::bottom("player_center_controls")
        .resizable(false)
        .show(ui, |ui| {
            ui.add_space(4.0);
            render_transport_controls(ui, app, probe.as_ref());
            ui.add_space(6.0);
            render_global_timeline(
                ui,
                app,
                info_hash,
                file_id,
                duration_ms,
                v_state.as_ref(),
            );
            ui.add_space(6.0);
            render_local_timeline(ui, app, duration_ms, v_state.as_ref());
        });

    egui::CentralPanel::default().show(ui, |ui| {
        render_video_canvas(ui, app, probe.as_ref());
    });
}

fn render_video_canvas(
    ui: &mut egui::Ui,
    app: &TorrNReelApp,
    probe: Option<&crate::model::VideoProbe>,
) {
    let tr = i18n::tr(app.settings.language);
    let avail = ui.available_size();
    let rect = ui.allocate_exact_size(avail, egui::Sense::hover()).0;
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, theme::BG_VIEWPORT);
    painter.rect_stroke(
        rect,
        6.0,
        egui::Stroke::new(1.0, theme::BORDER),
        egui::StrokeKind::Inside,
    );

    if let Some(tex) = &app.texture {
        let tex_size = tex.resolution_vec2();
        let aspect = if tex_size.y > 0.0 {
            tex_size.x / tex_size.y
        } else if let Some(p) = probe
            && p.height > 0
        {
            p.width as f32 / p.height as f32
        } else {
            16.0 / 9.0
        };

        let mut draw_w = rect.width();
        let mut draw_h = draw_w / aspect;
        if draw_h > rect.height() {
            draw_h = rect.height();
            draw_w = draw_h * aspect;
        }
        let draw_rect =
            egui::Rect::from_center_size(rect.center(), egui::vec2(draw_w, draw_h));
        painter.image(
            tex.id(),
            draw_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );

        if app.settings.show_subtitles_in_player
            && let Some(cue) =
                crate::subtitle_index::active_cue_at(&app.active_subtitles, app.player_position_ms)
        {
            let max_width = (draw_rect.width() * 0.85).max(120.0);
            let font_size = (draw_rect.height() * 0.045).clamp(14.0, 24.0);
            let galley = painter.layout(
                cue.text.clone(),
                egui::FontId::proportional(font_size),
                theme::TEXT_PRIMARY,
                max_width,
            );
            let pad = egui::vec2(12.0, 6.0);
            let bottom_margin = (draw_rect.height() * 0.05).clamp(12.0, 28.0);
            let box_size = galley.size() + pad * 2.0;
            let box_center_x = draw_rect.center().x;
            let box_bottom = draw_rect.bottom() - bottom_margin;
            let box_rect = egui::Rect::from_min_size(
                egui::pos2(box_center_x - box_size.x * 0.5, box_bottom - box_size.y),
                box_size,
            );
            painter.rect_filled(
                box_rect,
                6.0,
                egui::Color32::from_rgba_unmultiplied(10, 12, 15, 205),
            );
            painter.rect_stroke(
                box_rect,
                6.0,
                egui::Stroke::new(1.0, theme::BORDER),
                egui::StrokeKind::Inside,
            );
            painter.galley(box_rect.min + pad, galley, theme::TEXT_PRIMARY);
        }
    } else {
        let message = if app.pending_single_open_task.is_some() {
            tr.starting
        } else if app.probing_video_id == app.active_video_id {
            tr.probing_metadata
        } else {
            tr.no_segment_loaded
        };
        let wrap_w = (rect.width() - 32.0).max(120.0);
        let galley = painter.layout(
            message.to_string(),
            egui::FontId::proportional(14.5),
            theme::TEXT_MUTED,
            wrap_w,
        );
        let text_pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, theme::TEXT_MUTED);
    }
}

fn toggle_pill_button(ui: &mut egui::Ui, enabled: bool, active: bool, label: &str) -> egui::Response {
    if active {
        primary_button(ui, enabled, label)
    } else {
        ghost_button(ui, enabled, label)
    }
}

fn render_transport_controls(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    probe: Option<&crate::model::VideoProbe>,
) {
    let tr = i18n::tr(app.settings.language);
    let duration_ms = probe.map_or(0, |p| p.duration_ms);
    let seg_bounds = app.active_segment_bounds();
    let has_loaded_segment = seg_bounds.is_some();
    let has_valid_clip = seg_bounds.is_some_and(|(seg_start, seg_end)| {
        app.player_ui.clip_end_ms > app.player_ui.clip_start_ms
            && app.player_ui.clip_start_ms >= seg_start
            && app.player_ui.clip_end_ms <= seg_end
    });

    egui::Frame::NONE
        .fill(theme::BG_PANEL)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let prev_wrap = ui.style().wrap_mode;
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            ui.horizontal_wrapped(|ui| {
                if ghost_button(ui, has_loaded_segment, "◀|")
                    .on_hover_text("←")
                    .clicked()
                {
                    app.step_playhead_frame(-1);
                }

                let play_label = if app.player_playing {
                    format!("⏸ {}", tr.pause_label)
                } else {
                    format!("▶ {}", tr.play_label)
                };
                if primary_button(ui, has_loaded_segment, &play_label)
                    .on_hover_text("Space")
                    .clicked()
                {
                    app.toggle_play_pause();
                }

                if ghost_button(ui, has_loaded_segment, "|▶")
                    .on_hover_text("→")
                    .clicked()
                {
                    app.step_playhead_frame(1);
                }

                ui.monospace(format!(
                    "{} / {}",
                    ui::format_ms_precise(app.player_position_ms),
                    ui::format_ms(duration_ms)
                ));

                ui.separator();

                let clip_btn_label = format!("▶ {}", tr.preview_clip_button);
                if toggle_pill_button(
                    ui,
                    has_valid_clip,
                    app.player_ui.preview_playing,
                    &clip_btn_label,
                )
                .on_hover_text("Shift+Space")
                .clicked()
                {
                    toggle_clip_preview(app);
                }

                let loop_label = format!("🔁 {}", tr.loop_button);
                if toggle_pill_button(ui, true, app.player_ui.preview_loop, &loop_label).clicked()
                {
                    app.player_ui.preview_loop = !app.player_ui.preview_loop;
                }
            });

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ghost_button(ui, has_loaded_segment, tr.go_in_button)
                    .on_hover_text("[")
                    .clicked()
                    && let Some((seg_start, seg_end)) = seg_bounds
                {
                    app.seek_global(app.player_ui.clip_start_ms.clamp(seg_start, seg_end));
                }
                if ghost_button(ui, has_loaded_segment, tr.set_in_button)
                    .on_hover_text("I")
                    .clicked()
                    && let Some((seg_start, seg_end)) = seg_bounds
                {
                    app.player_ui
                        .set_in_at(app.player_position_ms, seg_start, seg_end);
                }
                if ghost_button(ui, has_loaded_segment, tr.set_out_button)
                    .on_hover_text("O")
                    .clicked()
                    && let Some((seg_start, seg_end)) = seg_bounds
                {
                    app.player_ui
                        .set_out_at(app.player_position_ms, seg_start, seg_end);
                }
                if ghost_button(ui, has_loaded_segment, tr.go_out_button)
                    .on_hover_text("]")
                    .clicked()
                    && let Some((seg_start, seg_end)) = seg_bounds
                {
                    app.seek_global(app.player_ui.clip_end_ms.clamp(seg_start, seg_end));
                }

                ui.separator();
                ui.label(format!("{}:", tr.volume_label));
                let mut vol = app.player_volume;
                ui.style_mut().spacing.slider_width = 84.0;
                if ui
                    .add(
                        egui::Slider::new(&mut vol, 0.0..=1.0)
                            .show_value(false)
                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                    )
                    .changed()
                {
                    app.set_player_volume(vol);
                }
                ui.monospace(format!("{:.0}%", app.player_volume * 100.0));

                if let Some(p) = probe
                    && !p.audio_tracks.is_empty()
                {
                    ui.separator();
                    ui.label(format!("{}:", tr.audio_label));
                    let current_idx = app.player_audio_track.min(p.audio_tracks.len() - 1);
                    let current_label = format_audio_track_label(
                        app.settings.language,
                        current_idx,
                        &p.audio_tracks[current_idx],
                    );
                    let mut next_track: Option<usize> = None;
                    egui::ComboBox::from_id_salt("player_audio_track_combo")
                        .selected_text(current_label)
                        .show_ui(ui, |ui| {
                            for (ordinal, track) in p.audio_tracks.iter().enumerate() {
                                let label = format_audio_track_label(
                                    app.settings.language,
                                    ordinal,
                                    track,
                                );
                                if ui
                                    .selectable_label(ordinal == current_idx, label)
                                    .clicked()
                                {
                                    next_track = Some(ordinal);
                                }
                            }
                        });
                    if let Some(ordinal) = next_track {
                        app.set_player_audio_track(ordinal);
                    }
                }
            });
            ui.style_mut().wrap_mode = prev_wrap;
        });
}

fn format_audio_track_label(
    lang: crate::model::Language,
    ordinal: usize,
    track: &crate::model::AudioTrack,
) -> String {
    format_stream_track_label(
        i18n::tr(lang).track_prefix,
        ordinal,
        track.language.as_deref(),
        track.title.as_deref(),
        &track.codec,
    )
}

fn format_stream_track_label(
    prefix: &str,
    ordinal: usize,
    language: Option<&str>,
    title: Option<&str>,
    codec: &str,
) -> String {
    let mut parts = Vec::new();
    if let Some(lang) = language {
        parts.push(lang.to_string());
    }
    if let Some(t) = title {
        parts.push(t.to_string());
    }
    parts.push(codec.to_string());
    format!("{prefix} {} ({})", ordinal + 1, parts.join(", "))
}

fn format_ruler_tick(tick_ms: u64, span_ms: u64) -> String {
    if span_ms < 10_000 && !tick_ms.is_multiple_of(1000) {
        format!("{}.{}", ui::format_ms(tick_ms), (tick_ms % 1000) / 100)
    } else {
        ui::format_ms(tick_ms)
    }
}

fn render_time_ruler(
    ui: &egui::Ui,
    ruler_rect: egui::Rect,
    view_start_ms: u64,
    view_end_ms: u64,
    max_ticks: usize,
) {
    if view_end_ms <= view_start_ms || ruler_rect.width() <= 0.0 {
        return;
    }
    let painter = ui.painter_at(ruler_rect);
    let ticks = compute_ruler_ticks(view_start_ms, view_end_ms, max_ticks);
    let span_ms = view_end_ms - view_start_ms;
    let font = egui::FontId::monospace(10.0);
    let mut last_label_right_x = ruler_rect.min.x - 10.0;

    for tick_ms in ticks {
        let x = ms_to_window_x(
            tick_ms,
            ruler_rect.min.x,
            ruler_rect.width(),
            view_start_ms,
            view_end_ms,
        );
        painter.line_segment(
            [
                egui::pos2(x, ruler_rect.max.y - 4.0),
                egui::pos2(x, ruler_rect.max.y),
            ],
            egui::Stroke::new(1.0, theme::BORDER),
        );

        let label = format_ruler_tick(tick_ms, span_ms);
        let galley = painter.layout_no_wrap(label, font.clone(), theme::TEXT_MUTED);
        let text_w = galley.size().x;
        let (draw_x, label_left_x, label_right_x) = if x - text_w * 0.5 < ruler_rect.min.x + 2.0 {
            let left = ruler_rect.min.x + 2.0;
            (left, left, left + text_w)
        } else if x + text_w * 0.5 > ruler_rect.max.x - 2.0 {
            let left = (ruler_rect.max.x - 2.0 - text_w).max(ruler_rect.min.x + 2.0);
            (left, left, left + text_w)
        } else {
            let left = x - text_w * 0.5;
            (left, left, left + text_w)
        };

        if label_left_x >= last_label_right_x + 6.0 {
            painter.galley(
                egui::pos2(draw_x, ruler_rect.min.y),
                galley,
                theme::TEXT_MUTED,
            );
            last_label_right_x = label_right_x;
        }
    }
}

fn seek_global_throttled(app: &mut TorrNReelApp, ui_time: f64, target_ms: u64, force: bool) {
    if app
        .player_ui
        .should_dispatch_live_seek(ui_time, target_ms, app.player_position_ms, force)
    {
        app.seek_global(target_ms);
    }
}

fn draw_playhead_with_cap(painter: &egui::Painter, rect: egui::Rect, px: f32) {
    let cap_half_w = 5.0;
    let cap_h = 6.0;
    let top_y = rect.min.y + 1.0;
    let cap_points = vec![
        egui::pos2(px, top_y),
        egui::pos2(px + cap_half_w, top_y + cap_h * 0.5),
        egui::pos2(px, top_y + cap_h),
        egui::pos2(px - cap_half_w, top_y + cap_h * 0.5),
    ];
    painter.line_segment(
        [
            egui::pos2(px, top_y + cap_h * 0.5),
            egui::pos2(px, rect.max.y),
        ],
        egui::Stroke::new(2.0, egui::Color32::WHITE),
    );
    painter.add(egui::Shape::convex_polygon(
        cap_points,
        egui::Color32::WHITE,
        egui::Stroke::new(1.0, theme::BG_VIEWPORT),
    ));
}

fn draw_trim_bracket_handle(
    painter: &egui::Painter,
    rect: egui::Rect,
    x: f32,
    is_start: bool,
    highlighted: bool,
) {
    let color = if highlighted {
        egui::Color32::from_rgb(0xFB, 0xBF, 0x24)
    } else {
        theme::CLIP_AMBER
    };
    let arm_dir = if is_start { 1.0 } else { -1.0 };
    let arm_len = 7.0;
    let top_y = rect.min.y + 2.0;
    let bot_y = rect.max.y - 2.0;

    painter.line_segment(
        [egui::pos2(x, top_y), egui::pos2(x, bot_y)],
        egui::Stroke::new(3.0, color),
    );
    painter.line_segment(
        [egui::pos2(x, top_y), egui::pos2(x + arm_dir * arm_len, top_y)],
        egui::Stroke::new(2.5, color),
    );
    painter.line_segment(
        [egui::pos2(x, bot_y), egui::pos2(x + arm_dir * arm_len, bot_y)],
        egui::Stroke::new(2.5, color),
    );
}

fn render_global_timeline(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    info_hash: &str,
    file_id: usize,
    duration_ms: u64,
    v_state: Option<&crate::model::VideoFileState>,
) {
    let tr = i18n::tr(app.settings.language);
    ui.horizontal_wrapped(|ui| {
        ui.strong(tr.global_timeline_title);
        ui.label(
            egui::RichText::new(format!("({})", tr.global_timeline_hint))
                .small()
                .color(theme::TEXT_MUTED),
        );
    });

    if duration_ms > 0 {
        let (ruler_rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), GLOBAL_RULER_HEIGHT),
            egui::Sense::hover(),
        );
        render_time_ruler(ui, ruler_rect, 0, duration_ms, 8);
    }

    let desired_size = egui::vec2(ui.available_width(), GLOBAL_TRACK_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(desired_size, egui::Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    // Base track
    painter.rect_filled(rect, 4.0, theme::BG_INPUT);
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, theme::BORDER),
        egui::StrokeKind::Inside,
    );

    if duration_ms == 0 {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            tr.duration_unavailable,
            egui::FontId::proportional(12.0),
            theme::TEXT_MUTED,
        );
        return;
    }

    let segments = v_state.map(|v| v.segments.as_slice()).unwrap_or(&[]);
    let clips = v_state.map(|v| v.clips.as_slice()).unwrap_or(&[]);
    let is_fully_downloaded = v_state.is_some_and(|v| v.is_fully_downloaded);

    // 1. Completed segments (NLE Graphite teal/sky)
    if is_fully_downloaded {
        painter.rect_filled(rect.shrink(2.0), 3.0, theme::SEGMENT_TEAL);
    } else {
        for seg in segments {
            let x0 = ms_to_timeline_x(seg.start_ms, rect.min.x, rect.width(), duration_ms);
            let x1 = ms_to_timeline_x(seg.end_ms, rect.min.x, rect.width(), duration_ms)
                .max(x0 + 2.0);
            let is_active = app.active_segment_id.as_deref() == Some(seg.id.as_str());
            let fill = if is_active {
                theme::ACCENT
            } else {
                theme::SEGMENT_TEAL
            };
            let seg_rect = egui::Rect::from_min_max(
                egui::pos2(x0, rect.min.y + 3.0),
                egui::pos2(x1, rect.max.y - 3.0),
            );
            painter.rect_filled(seg_rect, 2.0, fill);
            if is_active {
                painter.line_segment(
                    [
                        egui::pos2(seg_rect.min.x, seg_rect.min.y),
                        egui::pos2(seg_rect.max.x, seg_rect.min.y),
                    ],
                    egui::Stroke::new(1.5, theme::ACCENT_BRIGHT),
                );
            }
        }
    }

    // 2. Active downloading chunks (striped/pulsing sky accent)
    let pulse_t = (ui.input(|i| i.time) * 3.0).sin() * 0.5 + 0.5;
    let pulse_alpha = (90.0 + pulse_t * 95.0) as u8;
    struct ActiveChunkOverlay {
        chunk_rect: egui::Rect,
        cancel_badge: Option<egui::Rect>,
        task_id: String,
        label: String,
        progress: Option<f32>,
    }
    let mut active_chunk_overlays: Vec<ActiveChunkOverlay> = Vec::new();
    for task in &app.active_downloads {
        if !task.info_hash.eq_ignore_ascii_case(info_hash) || task.file_id != file_id {
            continue;
        }
        if let DownloadKind::Chunk {
            start_ms, end_ms, ..
        } = task.kind
            && end_ms > start_ms
        {
            let x0 = ms_to_timeline_x(start_ms, rect.min.x, rect.width(), duration_ms);
            let x1 = ms_to_timeline_x(end_ms, rect.min.x, rect.width(), duration_ms).max(x0 + 3.0);
            let chunk_rect = egui::Rect::from_min_max(
                egui::pos2(x0, rect.min.y + 3.0),
                egui::pos2(x1, rect.max.y - 3.0),
            );
            painter.rect_filled(
                chunk_rect,
                2.0,
                egui::Color32::from_rgba_unmultiplied(0x38, 0xBD, 0xF8, pulse_alpha),
            );
            let stripe_step = 8.0;
            let mut sx = chunk_rect.min.x;
            while sx < chunk_rect.max.x {
                let x_end = (sx + chunk_rect.height()).min(chunk_rect.max.x);
                let y_end = chunk_rect.min.y + (x_end - sx);
                painter.line_segment(
                    [egui::pos2(sx, chunk_rect.min.y), egui::pos2(x_end, y_end)],
                    egui::Stroke::new(
                        1.5,
                        egui::Color32::from_rgba_unmultiplied(0xF1, 0xF5, 0xF9, 110),
                    ),
                );
                sx += stripe_step;
            }
            let progress = match task.status {
                DownloadStatus::Running { progress } => {
                    let prog_w = chunk_rect.width() * progress.clamp(0.0, 1.0);
                    let prog_rect = egui::Rect::from_min_max(
                        egui::pos2(chunk_rect.min.x, chunk_rect.max.y - 3.0),
                        egui::pos2(chunk_rect.min.x + prog_w, chunk_rect.max.y),
                    );
                    painter.rect_filled(prog_rect, 0.0, theme::ACCENT_BRIGHT);
                    Some(progress)
                }
                _ => None,
            };
            let cancel_badge = if chunk_rect.width() >= 18.0 {
                let badge_rect = egui::Rect::from_min_size(
                    egui::pos2(chunk_rect.max.x - 14.0, chunk_rect.min.y + 1.0),
                    egui::vec2(13.0, 13.0),
                );
                painter.rect_filled(badge_rect, 2.0, theme::BG_INPUT);
                painter.text(
                    badge_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "×",
                    egui::FontId::proportional(11.0),
                    theme::TEXT_PRIMARY,
                );
                Some(badge_rect)
            } else {
                None
            };
            active_chunk_overlays.push(ActiveChunkOverlay {
                chunk_rect,
                cancel_badge,
                task_id: task.task_id.clone(),
                label: format!("{}–{}", ui::format_ms(start_ms), ui::format_ms(end_ms)),
                progress,
            });
            ui.ctx().request_repaint();
        }
    }

    // 3. Saved clips (amber markers along upper band)
    let mut clip_hit_rects: Vec<(egui::Rect, ClipRecord)> = Vec::with_capacity(clips.len());
    for clip in clips {
        let x0 = ms_to_timeline_x(clip.start_ms, rect.min.x, rect.width(), duration_ms);
        let x1 = ms_to_timeline_x(clip.end_ms, rect.min.x, rect.width(), duration_ms).max(x0 + 5.0);
        let is_editing = app.player_ui.editing_clip_id.as_deref() == Some(clip.id.as_str());
        let clip_rect = egui::Rect::from_min_max(
            egui::pos2(x0, rect.min.y + 4.0),
            egui::pos2(x1, rect.min.y + 12.0),
        );
        painter.rect_filled(clip_rect, 2.0, theme::CLIP_AMBER);
        if is_editing {
            painter.rect_stroke(
                clip_rect,
                2.0,
                egui::Stroke::new(1.0, theme::TEXT_PRIMARY),
                egui::StrokeKind::Outside,
            );
        }
        clip_hit_rects.push((clip_rect, clip.clone()));
    }

    // 4. Drag-select overlay (only when dragged beyond click threshold)
    if let (Some(a_ms), Some(b_ms)) = (
        app.player_ui.timeline_drag_anchor_ms,
        app.player_ui.timeline_drag_current_ms,
    ) {
        let a_x = ms_to_timeline_x(a_ms, rect.min.x, rect.width(), duration_ms);
        let b_x = ms_to_timeline_x(b_ms, rect.min.x, rect.width(), duration_ms);
        if (b_x - a_x).abs() > DRAG_THRESHOLD_PX {
            let (sel_s, sel_e) =
                clamp_selection_range(a_ms, b_ms, duration_ms, MIN_TIMELINE_SELECTION_MS);
            let x0 = ms_to_timeline_x(sel_s, rect.min.x, rect.width(), duration_ms);
            let x1 = ms_to_timeline_x(sel_e, rect.min.x, rect.width(), duration_ms);
            let sel_rect = egui::Rect::from_min_max(
                egui::pos2(x0, rect.min.y),
                egui::pos2(x1, rect.max.y),
            );
            painter.rect_filled(
                sel_rect,
                2.0,
                egui::Color32::from_rgba_unmultiplied(0x38, 0xBD, 0xF8, 64),
            );
            painter.rect_stroke(
                sel_rect,
                2.0,
                egui::Stroke::new(1.5, theme::ACCENT_BRIGHT),
                egui::StrokeKind::Inside,
            );
        }
    }

    // 5. Playhead
    let playhead_x = ms_to_timeline_x(app.player_position_ms, rect.min.x, rect.width(), duration_ms);
    painter.line_segment(
        [
            egui::pos2(playhead_x, rect.min.y),
            egui::pos2(playhead_x, rect.max.y),
        ],
        egui::Stroke::new(2.0, egui::Color32::WHITE),
    );

    // Interactions
    if let Some(hover_pos) = response.hover_pos() {
        let hover_ms = timeline_x_to_ms(hover_pos.x, rect.min.x, rect.width(), duration_ms);
        let hovered_cancel = active_chunk_overlays.iter().find(|c| {
            c.cancel_badge
                .is_some_and(|b| b.expand(2.0).contains(hover_pos))
        });
        let hovered_chunk = active_chunk_overlays
            .iter()
            .find(|c| c.chunk_rect.expand(2.0).contains(hover_pos));
        let hovered_clip = clip_hit_rects
            .iter()
            .find(|(r, _)| r.expand(3.0).contains(hover_pos))
            .map(|(_, c)| c);
        if let Some(chunk) = hovered_cancel {
            response
                .clone()
                .on_hover_text(i18n::click_x_stop_download(
                    app.settings.language,
                    &chunk.label,
                ));
        } else if let Some(clip) = hovered_clip {
            response.clone().on_hover_text(i18n::timeline_clip_tooltip(
                app.settings.language,
                &clip.title,
                &ui::format_ms(clip.start_ms),
                &ui::format_ms(clip.end_ms),
            ));
        } else if let Some(chunk) = hovered_chunk {
            let pct_txt = chunk
                .progress
                .map(|p| format!(" ({:.0}%)", p.clamp(0.0, 1.0) * 100.0))
                .unwrap_or_default();
            response
                .clone()
                .on_hover_text(i18n::downloading_chunk_tooltip(
                    app.settings.language,
                    &chunk.label,
                    &pct_txt,
                ));
        } else if let (Some(a_ms), Some(b_ms)) = (
            app.player_ui.timeline_drag_anchor_ms,
            app.player_ui.timeline_drag_current_ms,
        ) {
            let (sel_s, sel_e) =
                clamp_selection_range(a_ms, b_ms, duration_ms, MIN_TIMELINE_SELECTION_MS);
            response.clone().on_hover_text(i18n::select_range_tooltip(
                app.settings.language,
                &ui::format_ms(sel_s),
                &ui::format_ms(sel_e),
                (sel_e - sel_s) as f64 / 1000.0,
            ));
        } else {
            response.clone().on_hover_text(ui::format_ms(hover_ms));
        }
    }

    if response.secondary_clicked()
        && let Some(pos) = response.interact_pointer_pos()
    {
        app.player_ui.context_chunk_task = active_chunk_overlays
            .iter()
            .find(|c| c.chunk_rect.expand(2.0).contains(pos))
            .map(|c| (c.task_id.clone(), c.label.clone()));
    }

    if let Some((ctx_task_id, ctx_label)) = app.player_ui.context_chunk_task.clone() {
        let mut cancel_from_menu = false;
        let menu_resp = egui::Popup::context_menu(&response).show(|ui| {
            if ui
                .button(i18n::stop_download_label(app.settings.language, &ctx_label))
                .clicked()
            {
                cancel_from_menu = true;
                ui.close();
            }
        });
        if cancel_from_menu {
            app.cancel_download_task(&ctx_task_id);
            app.player_ui.context_chunk_task = None;
        } else if menu_resp.is_none() {
            app.player_ui.context_chunk_task = None;
        }
    }

    if response.drag_started()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let anchor_ms = timeline_x_to_ms(pos.x, rect.min.x, rect.width(), duration_ms);
        app.player_ui.timeline_drag_anchor_ms = Some(anchor_ms);
        app.player_ui.timeline_drag_current_ms = Some(anchor_ms);
    }

    if response.dragged()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let cur_ms = timeline_x_to_ms(pos.x, rect.min.x, rect.width(), duration_ms);
        if app.player_ui.timeline_drag_anchor_ms.is_none() {
            app.player_ui.timeline_drag_anchor_ms = Some(cur_ms);
        }
        app.player_ui.timeline_drag_current_ms = Some(cur_ms);
    }

    let mut point_click: Option<(egui::Pos2, u64)> = None;
    if response.drag_stopped() {
        if let (Some(anchor_ms), Some(current_ms)) = (
            app.player_ui.timeline_drag_anchor_ms.take(),
            app.player_ui.timeline_drag_current_ms.take(),
        ) {
            let anchor_x = ms_to_timeline_x(anchor_ms, rect.min.x, rect.width(), duration_ms);
            let current_x = ms_to_timeline_x(current_ms, rect.min.x, rect.width(), duration_ms);
            if (current_x - anchor_x).abs() > DRAG_THRESHOLD_PX {
                if !is_fully_downloaded {
                    let (start_ms, end_ms) = clamp_selection_range(
                        anchor_ms,
                        current_ms,
                        duration_ms,
                        MIN_TIMELINE_SELECTION_MS,
                    );
                    let label = format!("{}–{}", ui::format_ms(start_ms), ui::format_ms(end_ms));
                    app.spawn_chunk_download_for_active_video(
                        start_ms,
                        end_ms,
                        false,
                        None,
                        label,
                    );
                }
            } else {
                let click_pos = response
                    .interact_pointer_pos()
                    .unwrap_or_else(|| egui::pos2(anchor_x, rect.center().y));
                point_click = Some((click_pos, anchor_ms));
            }
        }
    } else if response.clicked()
        && let Some(pos) = response.interact_pointer_pos()
    {
        app.player_ui.timeline_drag_anchor_ms = None;
        app.player_ui.timeline_drag_current_ms = None;
        let target_ms = timeline_x_to_ms(pos.x, rect.min.x, rect.width(), duration_ms);
        point_click = Some((pos, target_ms));
    }

    if let Some((click_pos, target_ms)) = point_click {
        if let Some(cancel_chunk) = active_chunk_overlays.iter().find(|c| {
            c.cancel_badge
                .is_some_and(|b| b.expand(2.0).contains(click_pos))
        }) {
            app.cancel_download_task(&cancel_chunk.task_id);
        } else if let Some((_, clicked_clip)) = clip_hit_rects
            .iter()
            .find(|(r, _)| r.expand(3.0).contains(click_pos))
        {
            app.open_saved_clip(info_hash, file_id, clicked_clip);
        } else {
            app.jump_or_fetch_at(info_hash, file_id, target_ms, true);
        }
    }
}

fn render_local_timeline(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    duration_ms: u64,
    v_state: Option<&crate::model::VideoFileState>,
) {
    let tr = i18n::tr(app.settings.language);
    let is_fully_downloaded = v_state.is_some_and(|v| v.is_fully_downloaded);
    let Some((seg_start, seg_end)) = app.active_segment_bounds() else {
        egui::Frame::NONE
            .fill(theme::BG_PANEL)
            .stroke(egui::Stroke::new(1.0, theme::BORDER))
            .corner_radius(egui::CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new(tr.local_timeline_empty).color(theme::TEXT_MUTED));
            });
        return;
    };
    if seg_end <= seg_start {
        return;
    }

    app.player_ui.sync_local_view_to_segment(
        seg_start,
        seg_end,
        is_fully_downloaded,
        app.player_position_ms,
    );

    let seg_span = seg_end - seg_start;
    let expand_secs = (app.settings.expand_delta_ms / 1000).max(1);

    egui::Frame::NONE
        .fill(theme::BG_PANEL)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            // 1. Header bar: title, segment range, zoom controls, segment expand buttons
            let view_start = app.player_ui.local_view_start_ms;
            let view_end = app.player_ui.local_view_end_ms;
            let view_span = view_end.saturating_sub(view_start);
            let min_zoom_span = MIN_LOCAL_VIEW_SPAN_MS.min(seg_span);
            let can_zoom_out = view_span < seg_span;
            let can_zoom_in = view_span > min_zoom_span;
            let has_valid_clip = app.player_ui.clip_end_ms > app.player_ui.clip_start_ms
                && app.player_ui.clip_start_ms >= seg_start
                && app.player_ui.clip_end_ms <= seg_end;
            let zoom_anchor = if app.player_position_ms >= view_start
                && app.player_position_ms <= view_end
            {
                app.player_position_ms
            } else {
                view_start + view_span / 2
            };

            egui::Sides::new().show(
                ui,
                |ui| {
                    ui.strong(tr.local_timeline_title);
                    ui.label(
                        egui::RichText::new(format!(
                            "{} – {}",
                            ui::format_ms(seg_start),
                            ui::format_ms(seg_end)
                        ))
                        .small()
                        .color(theme::TEXT_MUTED),
                    );
                },
                |ui| {
                    if !is_fully_downloaded {
                        let segments = v_state.map(|v| v.segments.as_slice()).unwrap_or(&[]);
                        let active_chunks = app.active_chunk_ranges_for_active_video();
                        let next_right = chunk_cache::compute_next_expand_right(
                            segments,
                            &active_chunks,
                            seg_start,
                            seg_end,
                            duration_ms,
                            app.settings.expand_delta_ms,
                        );
                        let next_left = chunk_cache::compute_next_expand_left(
                            segments,
                            &active_chunks,
                            seg_start,
                            seg_end,
                            app.settings.expand_delta_ms,
                        );

                        let lang = app.settings.language;
                        let fwd_label = i18n::expand_forward_button(lang, expand_secs);
                        if ghost_button(ui, next_right.is_some(), &fwd_label)
                            .on_hover_text(tr.expand_forward_tooltip)
                            .clicked()
                            && let Some((start_ms, end_ms)) = next_right
                        {
                            let label = i18n::expand_task_label(lang, expand_secs as i64);
                            app.spawn_chunk_download_for_active_video(
                                start_ms, end_ms, true, None, label,
                            );
                        }

                        let bwd_label = i18n::expand_backward_button(lang, expand_secs);
                        if ghost_button(ui, next_left.is_some(), &bwd_label)
                            .on_hover_text(tr.expand_backward_tooltip)
                            .clicked()
                            && let Some((start_ms, end_ms)) = next_left
                        {
                            let label = i18n::expand_task_label(lang, -(expand_secs as i64));
                            app.spawn_chunk_download_for_active_video(
                                start_ms, end_ms, true, None, label,
                            );
                        }
                    }
                },
            );

            ui.horizontal_wrapped(|ui| {
                if ghost_button(ui, can_zoom_out, "−")
                    .on_hover_text(tr.zoom_out_tooltip)
                    .clicked()
                {
                    let (ns, ne) = zoom_window_around(
                        view_start,
                        view_end,
                        seg_start,
                        seg_end,
                        zoom_anchor,
                        2.0,
                        MIN_LOCAL_VIEW_SPAN_MS,
                    );
                    app.player_ui.local_view_start_ms = ns;
                    app.player_ui.local_view_end_ms = ne;
                }
                if ghost_button(ui, can_zoom_in, "+")
                    .on_hover_text(tr.zoom_in_tooltip)
                    .clicked()
                {
                    let (ns, ne) = zoom_window_around(
                        view_start,
                        view_end,
                        seg_start,
                        seg_end,
                        zoom_anchor,
                        0.5,
                        MIN_LOCAL_VIEW_SPAN_MS,
                    );
                    app.player_ui.local_view_start_ms = ns;
                    app.player_ui.local_view_end_ms = ne;
                }
                if ghost_button(ui, can_zoom_out, tr.zoom_fit).clicked() {
                    app.player_ui.local_view_start_ms = seg_start;
                    app.player_ui.local_view_end_ms = seg_end;
                }
                if ghost_button(ui, has_valid_clip, tr.zoom_to_clip).clicked() {
                    let clip_s = app.player_ui.clip_start_ms;
                    let clip_e = app.player_ui.clip_end_ms;
                    let clip_len = clip_e - clip_s;
                    let pad = (clip_len / 6).max(500);
                    let mut target_s = clip_s.saturating_sub(pad).max(seg_start);
                    let mut target_e = clip_e.saturating_add(pad).min(seg_end);
                    if target_e.saturating_sub(target_s) < min_zoom_span {
                        let center = clip_s + clip_len / 2;
                        target_s = center.saturating_sub(min_zoom_span / 2).max(seg_start);
                        target_e = target_s.saturating_add(min_zoom_span).min(seg_end);
                        target_s = target_e.saturating_sub(min_zoom_span).max(seg_start);
                    }
                    app.player_ui.local_view_start_ms = target_s;
                    app.player_ui.local_view_end_ms = target_e;
                }
            });

            ui.add_space(4.0);

            // Re-read potentially updated view window from zoom buttons above
            let view_start = app.player_ui.local_view_start_ms;
            let view_end = app.player_ui.local_view_end_ms;

            // 2. Local zoomed time ruler
            let (ruler_rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), LOCAL_RULER_HEIGHT),
                egui::Sense::hover(),
            );
            render_time_ruler(ui, ruler_rect, view_start, view_end, 8);

            // 3. Single 48px interactive NLE track
            let (rect, response) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), LOCAL_TRACK_HEIGHT),
                egui::Sense::click_and_drag(),
            );
            let painter = ui.painter_at(rect);

            painter.rect_filled(rect, 4.0, theme::BG_INPUT);
            painter.rect_stroke(
                rect,
                4.0,
                egui::Stroke::new(1.0, theme::BORDER),
                egui::StrokeKind::Inside,
            );

            // Subtle internal vertical grid ticks
            for tick_ms in compute_ruler_ticks(view_start, view_end, 16) {
                let x = ms_to_window_x(tick_ms, rect.min.x, rect.width(), view_start, view_end);
                painter.line_segment(
                    [
                        egui::pos2(x, rect.min.y + 1.0),
                        egui::pos2(x, rect.max.y - 1.0),
                    ],
                    egui::Stroke::new(
                        1.0,
                        egui::Color32::from_rgba_unmultiplied(0x2A, 0x30, 0x3B, 140),
                    ),
                );
            }

            // Shaded amber trim range [clip_start_ms .. clip_end_ms]
            let clip_start = app.player_ui.clip_start_ms;
            let clip_end = app.player_ui.clip_end_ms;
            if clip_end > clip_start && clip_end > view_start && clip_start < view_end {
                let trim_x0 =
                    ms_to_window_x(clip_start, rect.min.x, rect.width(), view_start, view_end);
                let trim_x1 =
                    ms_to_window_x(clip_end, rect.min.x, rect.width(), view_start, view_end);
                let trim_rect = egui::Rect::from_min_max(
                    egui::pos2(trim_x0, rect.min.y + 2.0),
                    egui::pos2(trim_x1, rect.max.y - 2.0),
                );
                painter.rect_filled(
                    trim_rect,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(0xF5, 0x9E, 0x0B, 52),
                );
                painter.line_segment(
                    [
                        egui::pos2(trim_rect.min.x, trim_rect.min.y),
                        egui::pos2(trim_rect.max.x, trim_rect.min.y),
                    ],
                    egui::Stroke::new(2.0, theme::CLIP_AMBER),
                );
                painter.line_segment(
                    [
                        egui::pos2(trim_rect.min.x, trim_rect.max.y),
                        egui::pos2(trim_rect.max.x, trim_rect.max.y),
                    ],
                    egui::Stroke::new(2.0, theme::CLIP_AMBER),
                );
            }

            let visible_in_x = (clip_start >= view_start && clip_start <= view_end)
                .then(|| ms_to_window_x(clip_start, rect.min.x, rect.width(), view_start, view_end));
            let visible_out_x = (clip_end >= view_start && clip_end <= view_end)
                .then(|| ms_to_window_x(clip_end, rect.min.x, rect.width(), view_start, view_end));

            let hover_handle = response.hover_pos().and_then(|pos| {
                hit_test_trim_handle(pos.x, visible_in_x, visible_out_x, HANDLE_HIT_RADIUS_PX)
            });

            if let Some(in_x) = visible_in_x {
                let highlighted = app.player_ui.local_drag_marker == Some(MarkerTarget::Start)
                    || hover_handle == Some(MarkerTarget::Start);
                draw_trim_bracket_handle(&painter, rect, in_x, true, highlighted);
            }
            if let Some(out_x) = visible_out_x {
                let highlighted = app.player_ui.local_drag_marker == Some(MarkerTarget::End)
                    || hover_handle == Some(MarkerTarget::End);
                draw_trim_bracket_handle(&painter, rect, out_x, false, highlighted);
            }

            // Crisp white playhead line with top diamond/cap
            if app.player_position_ms >= view_start && app.player_position_ms <= view_end {
                let px = ms_to_window_x(
                    app.player_position_ms,
                    rect.min.x,
                    rect.width(),
                    view_start,
                    view_end,
                );
                draw_playhead_with_cap(&painter, rect, px);
            }

            // Cursor feedback & tooltip
            let shift_held = ui.input(|i| i.modifiers.shift);
            if app.player_ui.local_pan_anchor.is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if app.player_ui.local_drag_marker.is_some() || hover_handle.is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            } else if response.hovered() && shift_held {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }

            if let Some(hover_pos) = response.hover_pos() {
                let hover_ms =
                    window_x_to_ms(hover_pos.x, rect.min.x, rect.width(), view_start, view_end);
                let tooltip = match hover_handle {
                    Some(MarkerTarget::Start) => {
                        format!("{}: {}", tr.in_label, ui::format_ms_precise(clip_start))
                    }
                    Some(MarkerTarget::End) => {
                        format!("{}: {}", tr.out_label, ui::format_ms_precise(clip_end))
                    }
                    None => ui::format_ms_precise(hover_ms),
                };
                response.clone().on_hover_text(tooltip);
            }

            // Mouse wheel zoom around cursor
            if response.hovered()
                && let Some(hover_pos) = response.hover_pos()
            {
                let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll_y.abs() > 0.1 {
                    let anchor_ms = window_x_to_ms(
                        hover_pos.x,
                        rect.min.x,
                        rect.width(),
                        view_start,
                        view_end,
                    );
                    let factor = 0.85_f64.powf((scroll_y / 40.0) as f64).clamp(0.4, 2.5);
                    let (ns, ne) = zoom_window_around(
                        view_start,
                        view_end,
                        seg_start,
                        seg_end,
                        anchor_ms,
                        factor,
                        MIN_LOCAL_VIEW_SPAN_MS,
                    );
                    app.player_ui.local_view_start_ms = ns;
                    app.player_ui.local_view_end_ms = ne;
                }
            }

            // Track drag & click interactions (pan, handle drag, playhead scrub)
            let ui_time = ui.input(|i| i.time);
            let view_start = app.player_ui.local_view_start_ms;
            let view_end = app.player_ui.local_view_end_ms;

            if response.drag_started()
                && let Some(pos) = response.interact_pointer_pos()
            {
                if response.drag_started_by(egui::PointerButton::Middle) || shift_held {
                    app.player_ui.local_pan_anchor = Some((pos.x, view_start, view_end));
                    app.player_ui.local_scrub_active = false;
                } else if response.drag_started_by(egui::PointerButton::Primary) {
                    if let Some(target) =
                        hit_test_trim_handle(pos.x, visible_in_x, visible_out_x, HANDLE_HIT_RADIUS_PX)
                    {
                        app.player_ui.local_drag_marker = Some(target);
                        app.player_ui.local_scrub_active = false;
                    } else {
                        app.player_ui.local_scrub_active = true;
                        let target_ms =
                            window_x_to_ms(pos.x, rect.min.x, rect.width(), view_start, view_end)
                                .clamp(seg_start, seg_end);
                        seek_global_throttled(app, ui_time, target_ms, true);
                    }
                }
            }

            if response.dragged()
                && let Some(pos) = response.interact_pointer_pos()
            {
                if let Some((anchor_x, anchor_vs, anchor_ve)) = app.player_ui.local_pan_anchor {
                    let dx = pos.x - anchor_x;
                    let span = anchor_ve.saturating_sub(anchor_vs) as f64;
                    let delta_ms = if rect.width() > 0.0 {
                        (-(dx as f64 / rect.width() as f64) * span).round() as i64
                    } else {
                        0
                    };
                    let (ns, ne) = pan_window_by(anchor_vs, anchor_ve, seg_start, seg_end, delta_ms);
                    app.player_ui.local_view_start_ms = ns;
                    app.player_ui.local_view_end_ms = ne;
                } else if let Some(target) = app.player_ui.local_drag_marker {
                    let raw_ms =
                        window_x_to_ms(pos.x, rect.min.x, rect.width(), view_start, view_end);
                    app.player_ui
                        .drag_marker_to(target, raw_ms, seg_start, seg_end);
                    let marker_ms = match target {
                        MarkerTarget::Start => app.player_ui.clip_start_ms,
                        MarkerTarget::End => app.player_ui.clip_end_ms,
                    };
                    seek_global_throttled(app, ui_time, marker_ms, false);
                } else if response.dragged_by(egui::PointerButton::Primary) {
                    app.player_ui.local_scrub_active = true;
                    let target_ms =
                        window_x_to_ms(pos.x, rect.min.x, rect.width(), view_start, view_end)
                            .clamp(seg_start, seg_end);
                    seek_global_throttled(app, ui_time, target_ms, false);
                }
            }

            if response.drag_stopped() {
                if let Some(target) = app.player_ui.local_drag_marker.take() {
                    let marker_ms = match target {
                        MarkerTarget::Start => app.player_ui.clip_start_ms,
                        MarkerTarget::End => app.player_ui.clip_end_ms,
                    };
                    seek_global_throttled(app, ui_time, marker_ms, true);
                } else if app.player_ui.local_scrub_active
                    && let Some(pos) = response
                        .interact_pointer_pos()
                        .or_else(|| ui.input(|i| i.pointer.interact_pos()))
                {
                    let final_ms =
                        window_x_to_ms(pos.x, rect.min.x, rect.width(), view_start, view_end)
                            .clamp(seg_start, seg_end);
                    seek_global_throttled(app, ui_time, final_ms, true);
                }
                app.player_ui.local_scrub_active = false;
                app.player_ui.local_pan_anchor = None;
            } else if response.clicked()
                && let Some(pos) = response.interact_pointer_pos()
                && !shift_held
                && hit_test_trim_handle(pos.x, visible_in_x, visible_out_x, HANDLE_HIT_RADIUS_PX)
                    .is_none()
            {
                let target_ms =
                    window_x_to_ms(pos.x, rect.min.x, rect.width(), view_start, view_end)
                        .clamp(seg_start, seg_end);
                seek_global_throttled(app, ui_time, target_ms, true);
            }

            // 4. Thin horizontal pan scrollbar when zoomed in
            let view_start = app.player_ui.local_view_start_ms;
            let view_end = app.player_ui.local_view_end_ms;
            if view_end.saturating_sub(view_start) < seg_span {
                ui.add_space(3.0);
                render_local_scrollbar(ui, app, seg_start, seg_end);
            }

            ui.add_space(6.0);

            // 5. Bottom Precision Trim Strip: In timecode+frame | Clip badge | Out timecode+frame
            render_precision_trim_strip(ui, app, seg_start, seg_end);

            let at_left_edge = app.player_ui.clip_start_ms <= seg_start && seg_start > 0;
            let at_right_edge =
                app.player_ui.clip_end_ms >= seg_end && duration_ms > 0 && seg_end < duration_ms;
            if !is_fully_downloaded && (at_left_edge || at_right_edge) {
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(i18n::expand_segment_bounds_hint(
                        app.settings.language,
                        expand_secs,
                    ))
                    .small()
                    .color(theme::WARNING),
                );
            }
        });
}

fn render_local_scrollbar(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    seg_start: u64,
    seg_end: u64,
) {
    let seg_span = seg_end.saturating_sub(seg_start);
    if seg_span == 0 {
        return;
    }
    let view_start = app.player_ui.local_view_start_ms;
    let view_end = app.player_ui.local_view_end_ms;
    let view_span = view_end.saturating_sub(view_start);

    let (sb_rect, sb_resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), LOCAL_SCROLLBAR_HEIGHT),
        egui::Sense::click_and_drag(),
    );
    let painter = ui.painter_at(sb_rect);
    painter.rect_filled(sb_rect, 3.0, theme::BG_INPUT);

    let left_ratio = (view_start.saturating_sub(seg_start) as f32) / (seg_span as f32);
    let width_ratio = (view_span as f32) / (seg_span as f32);
    let thumb_w = (width_ratio * sb_rect.width())
        .max(24.0)
        .min(sb_rect.width());
    let max_thumb_x = (sb_rect.max.x - thumb_w).max(sb_rect.min.x);
    let thumb_x0 = (sb_rect.min.x + left_ratio * sb_rect.width()).clamp(sb_rect.min.x, max_thumb_x);
    let thumb_rect = egui::Rect::from_min_size(
        egui::pos2(thumb_x0, sb_rect.min.y + 1.0),
        egui::vec2(thumb_w, (sb_rect.height() - 2.0).max(2.0)),
    );
    let thumb_color = if sb_resp.hovered() || app.player_ui.local_scrollbar_drag.is_some() {
        theme::ACCENT_BRIGHT
    } else {
        theme::BORDER
    };
    painter.rect_filled(thumb_rect, 3.0, thumb_color);

    if sb_resp.drag_started_by(egui::PointerButton::Primary)
        && let Some(pos) = sb_resp.interact_pointer_pos()
    {
        if thumb_rect.expand(2.0).contains(pos) {
            app.player_ui.local_scrollbar_drag = Some((pos.x, view_start, view_end));
        } else {
            // Jump view center to clicked position on scrollbar track
            let center_ms =
                window_x_to_ms(pos.x, sb_rect.min.x, sb_rect.width(), seg_start, seg_end);
            let cur_center = view_start + view_span / 2;
            let delta = center_ms as i64 - cur_center as i64;
            let (ns, ne) = pan_window_by(view_start, view_end, seg_start, seg_end, delta);
            app.player_ui.local_view_start_ms = ns;
            app.player_ui.local_view_end_ms = ne;
            app.player_ui.local_scrollbar_drag = Some((pos.x, ns, ne));
        }
    }
    if sb_resp.dragged_by(egui::PointerButton::Primary)
        && let Some((anchor_x, anchor_vs, anchor_ve)) = app.player_ui.local_scrollbar_drag
        && let Some(pos) = sb_resp.interact_pointer_pos()
    {
        let dx = pos.x - anchor_x;
        let delta_ms = if sb_rect.width() > 0.0 {
            ((dx as f64 / sb_rect.width() as f64) * seg_span as f64).round() as i64
        } else {
            0
        };
        let (ns, ne) = pan_window_by(anchor_vs, anchor_ve, seg_start, seg_end, delta_ms);
        app.player_ui.local_view_start_ms = ns;
        app.player_ui.local_view_end_ms = ne;
    }
    if sb_resp.drag_stopped() {
        app.player_ui.local_scrollbar_drag = None;
    } else if sb_resp.clicked()
        && let Some(pos) = sb_resp.interact_pointer_pos()
        && !thumb_rect.expand(2.0).contains(pos)
    {
        let center_ms = window_x_to_ms(pos.x, sb_rect.min.x, sb_rect.width(), seg_start, seg_end);
        let cur_center = view_start + view_span / 2;
        let delta = center_ms as i64 - cur_center as i64;
        let (ns, ne) = pan_window_by(view_start, view_end, seg_start, seg_end, delta);
        app.player_ui.local_view_start_ms = ns;
        app.player_ui.local_view_end_ms = ne;
    }
}

fn render_precision_trim_strip(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    seg_start: u64,
    seg_end: u64,
) {
    let clip_secs = app
        .player_ui
        .clip_end_ms
        .saturating_sub(app.player_ui.clip_start_ms) as f64
        / 1000.0;
    let clip_badge_text = i18n::clip_duration_badge(app.settings.language, clip_secs);

    if ui.available_width() < 680.0 {
        ui.horizontal_wrapped(|ui| {
            render_precision_marker_control(ui, app, MarkerTarget::Start, seg_start, seg_end);
            ui.add_space(6.0);
            badge(ui, &clip_badge_text, BadgeTone::Amber);
            ui.add_space(6.0);
            render_precision_marker_control(ui, app, MarkerTarget::End, seg_start, seg_end);
        });
    } else {
        ui.horizontal(|ui| {
            render_precision_marker_control(ui, app, MarkerTarget::Start, seg_start, seg_end);
            ui.add_space(6.0);
            badge(ui, &clip_badge_text, BadgeTone::Amber);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // right_to_left renders in reverse visual order if added sequentially;
                // wrap inside left_to_right so `Out: [time] ◀ ▶` keeps natural order.
                ui.horizontal(|ui| {
                    render_precision_marker_control(
                        ui,
                        app,
                        MarkerTarget::End,
                        seg_start,
                        seg_end,
                    );
                });
            });
        });
    }
}

fn render_precision_marker_control(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    target: MarkerTarget,
    seg_start: u64,
    seg_end: u64,
) {
    let tr = i18n::tr(app.settings.language);
    let (label, current_val) = match target {
        MarkerTarget::Start => (tr.in_label, app.player_ui.clip_start_ms),
        MarkerTarget::End => (tr.out_label, app.player_ui.clip_end_ms),
    };

    ui.label(egui::RichText::new(format!("{label}:")).color(theme::CLIP_AMBER));

    if app.player_ui.editing_timecode == Some(target) {
        let edit_resp = ui.add(
            egui::TextEdit::singleline(&mut app.player_ui.timecode_input)
                .desired_width(96.0)
                .font(egui::TextStyle::Monospace),
        );
        if app.player_ui.focus_timecode_edit {
            edit_resp.request_focus();
            app.player_ui.focus_timecode_edit = false;
        }
        let escape_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
        if escape_pressed {
            app.player_ui.editing_timecode = None;
            app.player_ui.timecode_input.clear();
        } else if enter_pressed && (edit_resp.has_focus() || edit_resp.lost_focus()) {
            if let Some(parsed_ms) = parse_timecode_ms(&app.player_ui.timecode_input) {
                app.player_ui
                    .apply_timecode_edit(target, parsed_ms, seg_start, seg_end);
                let updated_ms = match target {
                    MarkerTarget::Start => app.player_ui.clip_start_ms,
                    MarkerTarget::End => app.player_ui.clip_end_ms,
                };
                app.seek_global(updated_ms);
            }
            app.player_ui.editing_timecode = None;
            app.player_ui.timecode_input.clear();
        } else if edit_resp.lost_focus() {
            app.player_ui.editing_timecode = None;
            app.player_ui.timecode_input.clear();
        }
    } else {
        let tc_text = egui::RichText::new(ui::format_ms_precise(current_val))
            .monospace()
            .color(theme::TEXT_PRIMARY);
        let tc_btn = egui::Button::new(tc_text)
            .fill(theme::BG_INPUT)
            .stroke(egui::Stroke::new(1.0, theme::BORDER))
            .corner_radius(egui::CornerRadius::same(4));
        if ui
            .add(tc_btn)
            .on_hover_text(tr.click_to_edit_timecode)
            .clicked()
        {
            app.player_ui.editing_timecode = Some(target);
            app.player_ui.timecode_input = ui::format_ms_precise(current_val);
            app.player_ui.focus_timecode_edit = true;
        }
    }

    if ghost_button(ui, true, "◀")
        .on_hover_text(tr.step_back_frame_tooltip)
        .clicked()
    {
        app.step_marker_frame(target, current_val, -1);
    }
    if ghost_button(ui, true, "▶")
        .on_hover_text(tr.step_forward_frame_tooltip)
        .clicked()
    {
        app.step_marker_frame(target, current_val, 1);
    }
}

fn active_audio_track_summary(app: &TorrNReelApp) -> Option<String> {
    let probe = app.active_video_state()?.probe.as_ref()?;
    if probe.audio_tracks.is_empty() {
        return None;
    }
    let idx = app.player_audio_track.min(probe.audio_tracks.len() - 1);
    Some(format_audio_track_label(
        app.settings.language,
        idx,
        &probe.audio_tracks[idx],
    ))
}

fn render_clip_job_progress(ui: &mut egui::Ui, lang: crate::model::Language, job: ExportJobState) {
    let clamped = job.progress.clamp(0.0, 1.0);
    let pct = clamped * 100.0;
    let text = match job.kind {
        ExportJobKind::Export => i18n::exporting_progress(lang, pct),
        ExportJobKind::Clipboard => i18n::preparing_clipboard_progress(lang, pct),
    };
    ui.add(egui::ProgressBar::new(clamped).text(text));
}

fn render_clip_status_badge(
    ui: &mut egui::Ui,
    lang: crate::model::Language,
    status: ClipCardStatus,
) {
    let tr = i18n::tr(lang);
    match status {
        ClipCardStatus::Exporting(progress) | ClipCardStatus::PreparingClipboard(progress) => {
            let pct = progress.clamp(0.0, 1.0) * 100.0;
            badge(ui, &format!("{pct:.0}%"), BadgeTone::Sky);
        }
        ClipCardStatus::Exported => badge(ui, tr.status_exported, BadgeTone::Green),
        ClipCardStatus::Outdated => badge(ui, tr.status_outdated, BadgeTone::Yellow),
        ClipCardStatus::Copied => badge(ui, tr.status_copied, BadgeTone::Sky),
        ClipCardStatus::FileMissing => badge(ui, tr.status_file_missing, BadgeTone::Yellow),
        ClipCardStatus::MarkersOnly => badge(ui, tr.status_markers, BadgeTone::Neutral),
    }
}

fn render_clips_panel(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    info_hash: &str,
    file_id: usize,
) {
    let lang = app.settings.language;
    let tr = i18n::tr(lang);

    ui.heading(tr.clips_export_title);
    ui.add_space(6.0);

    let start_ms = app.player_ui.clip_start_ms;
    let end_ms = app.player_ui.clip_end_ms;
    let has_valid_range = end_ms > start_ms;
    let clip_dur_ms = end_ms.saturating_sub(start_ms);

    let active_export_job = app
        .player_ui
        .editing_clip_id
        .as_ref()
        .and_then(|id| app.exporting_clips.get(id).copied());
    let active_busy = active_export_job.is_some();

    card_frame(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());

        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tr.clip_title_label).color(theme::TEXT_MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let prev_wrap = ui.style().wrap_mode;
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                if app.player_ui.editing_clip_id.is_some()
                    && ghost_button(ui, true, tr.new_clip).clicked()
                {
                    app.player_ui.editing_clip_id = None;
                    app.player_ui.clip_title.clear();
                }
                ui.style_mut().wrap_mode = prev_wrap;
                ui.add(
                    egui::TextEdit::singleline(&mut app.player_ui.clip_title)
                        .desired_width(ui.available_width().clamp(40.0, 210.0))
                        .hint_text(tr.clip_title_hint),
                );
            });
        });

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!(
                "{} – {}  •  {:.2} s",
                ui::format_ms_precise(start_ms),
                ui::format_ms_precise(end_ms),
                clip_dur_ms as f64 / 1000.0
            ))
            .monospace()
            .color(theme::TEXT_PRIMARY),
        );

        if let Some(track_label) = active_audio_track_summary(app) {
            ui.label(
                egui::RichText::new(format!("{}: {track_label}", tr.audio_label))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        }

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ghost_button(ui, has_valid_range && !active_busy, tr.save_markers).clicked() {
                app.save_active_clip();
            }
            if primary_button(ui, has_valid_range && !active_busy, tr.export_mp4).clicked() {
                app.export_active_clip();
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ghost_button(ui, has_valid_range && !active_busy, tr.copy_mp4).clicked() {
                app.copy_active_clip_to_clipboard();
            }
            if ghost_button(ui, true, tr.open_folder).clicked() {
                let dir = app.store.clips_dir();
                if let Err(err) =
                    std::fs::create_dir_all(&dir).and_then(|_| open_folder_in_file_manager(&dir))
                {
                    app.banner_error = Some(i18n::open_folder_failed(lang, &err.to_string()));
                }
            }
        });

        if let Some(job) = active_export_job {
            ui.add_space(6.0);
            render_clip_job_progress(ui, lang, job);
        }

        if let Some((msg, shown_at)) = app.clipboard_toast.clone() {
            let elapsed = shown_at.elapsed();
            if elapsed >= CLIPBOARD_TOAST_DURATION {
                app.clipboard_toast = None;
            } else {
                ui.add_space(6.0);
                badge(ui, &msg, BadgeTone::Green);
                ui.ctx()
                    .request_repaint_after(CLIPBOARD_TOAST_DURATION.saturating_sub(elapsed));
            }
        }
    });

    let clips = app
        .active_video_state()
        .map(|v| v.clips.clone())
        .unwrap_or_default();

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.strong(tr.saved_clips_title);
        if !clips.is_empty() {
            badge(ui, &i18n::clips_count(lang, clips.len()), BadgeTone::Neutral);
        }
    });
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);

    if clips.is_empty() {
        app.player_ui.pending_delete_clip_id = None;
        empty_state(ui, tr.saved_clips_title, tr.no_saved_clips, None);
        return;
    }

    let mut action_jump: Option<ClipRecord> = None;
    let mut action_preview: Option<ClipRecord> = None;
    let mut action_copy: Option<String> = None;
    let mut action_export: Option<String> = None;
    let mut action_reveal: Option<PathBuf> = None;
    let mut action_delete: Option<String> = None;

    egui::ScrollArea::vertical()
        .id_salt("saved_clips_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for clip in &clips {
                let is_selected =
                    app.player_ui.editing_clip_id.as_deref() == Some(clip.id.as_str());
                let export_job = app.exporting_clips.get(&clip.id).copied();
                let status = clip_card_status(clip, export_job);
                let dur_s = clip.end_ms.saturating_sub(clip.start_ms) as f64 / 1000.0;

                let frame = if is_selected {
                    card_frame(ui).stroke(egui::Stroke::new(1.5, theme::CLIP_AMBER))
                } else {
                    card_frame(ui)
                };

                frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());

                    egui::Sides::new()
                        .shrink_left()
                        .truncate()
                        .show(
                            ui,
                            |ui| {
                                let title_resp = ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&clip.title)
                                            .strong()
                                            .color(theme::TEXT_PRIMARY),
                                    )
                                    .truncate(),
                                );
                                if clip.title.chars().count() > 28 {
                                    title_resp.on_hover_text(&clip.title);
                                }
                            },
                            |ui| {
                                render_clip_status_badge(ui, lang, status);
                            },
                        );

                    ui.label(
                        egui::RichText::new(format!(
                            "{} – {}  •  {dur_s:.2} s",
                            ui::format_ms_precise(clip.start_ms),
                            ui::format_ms_precise(clip.end_ms)
                        ))
                        .monospace()
                        .small()
                        .color(theme::TEXT_MUTED),
                    );

                    if let Some(job) = export_job {
                        ui.add_space(6.0);
                        render_clip_job_progress(ui, lang, job);
                    }

                    ui.add_space(6.0);
                    let card_busy = export_job.is_some();
                    ui.horizontal(|ui| {
                        if ghost_button(ui, true, tr.jump).clicked() {
                            action_jump = Some(clip.clone());
                        }
                        if ghost_button(ui, true, "▶")
                            .on_hover_text(tr.preview_clip_button)
                            .clicked()
                        {
                            action_preview = Some(clip.clone());
                        }
                        if ghost_button(ui, !card_busy, tr.copy_mp4).clicked() {
                            action_copy = Some(clip.id.clone());
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if let Some(mp4_path) = clip.exported_mp4_path.as_ref().filter(|p| p.is_file())
                            && ghost_button(ui, true, tr.reveal_file).clicked()
                        {
                            action_reveal = Some(mp4_path.clone());
                        }

                        if !matches!(
                            status,
                            ClipCardStatus::Exported
                                | ClipCardStatus::Exporting(_)
                                | ClipCardStatus::PreparingClipboard(_)
                        ) {
                            let label = if clip.exported_mp4_path.is_some() {
                                tr.reexport_mp4
                            } else {
                                tr.export_mp4
                            };
                            if ghost_button(ui, true, label).clicked() {
                                action_export = Some(clip.id.clone());
                            }
                        }

                        if danger_button(ui, true, tr.delete).clicked() {
                            action_delete = Some(clip.id.clone());
                        }
                    });
                });
                ui.add_space(6.0);
            }
        });

    if let Some(clip) = action_jump {
        app.open_saved_clip(info_hash, file_id, &clip);
    }
    if let Some(clip) = action_preview {
        app.open_saved_clip(info_hash, file_id, &clip);
        app.start_clip_preview();
    }
    if let Some(clip_id) = action_copy {
        app.copy_saved_clip_to_clipboard(&clip_id);
    }
    if let Some(clip_id) = action_export {
        app.export_saved_clip(&clip_id);
    }
    if let Some(path) = action_reveal
        && let Err(err) = reveal_file_in_file_manager(&path)
    {
        app.banner_error = Some(i18n::reveal_file_failed(lang, &err.to_string()));
    }
    if let Some(clip_id) = action_delete {
        app.player_ui.pending_delete_clip_id = Some(clip_id);
    }

    if let Some(target_clip_id) = app.player_ui.pending_delete_clip_id.clone() {
        if let Some(target_clip) = clips.iter().find(|c| c.id == target_clip_id) {
            let body = i18n::delete_clip_body(lang, &target_clip.title);
            let actions = [ConfirmAction {
                label: tr.delete_clip_confirm_button,
                style: ConfirmActionStyle::Danger,
            }];
            match confirm_modal(
                ui.ctx(),
                "player_delete_clip_modal",
                tr.delete_clip_modal_title,
                &body,
                tr.cancel,
                &actions,
            ) {
                ConfirmModalOutcome::Open => {}
                ConfirmModalOutcome::Cancelled => {
                    app.player_ui.pending_delete_clip_id = None;
                }
                ConfirmModalOutcome::Action(0) => {
                    app.player_ui.pending_delete_clip_id = None;
                    app.delete_clip(&target_clip_id);
                }
                ConfirmModalOutcome::Action(_) => {}
            }
        } else {
            app.player_ui.pending_delete_clip_id = None;
        }
    }
}

fn open_folder_in_file_manager(dir: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer").arg(dir).spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(dir).spawn()?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Command::new("xdg-open").arg(dir).spawn()?;
        Ok(())
    }
}

fn reveal_file_in_file_manager(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg("-R").arg(path).spawn()?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let target = path.parent().unwrap_or(path);
        Command::new("xdg-open").arg(target).spawn()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ClipCardStatus, MarkerTarget, PlayerUiState, PreviewAction, apply_preview_position,
        build_cue_text_job, clamp_selection_range, clip_card_status, compute_ruler_ticks,
        cue_marker_bounds, find_case_insensitive_ranges, hit_test_trim_handle, ms_to_timeline_x,
        ms_to_window_x, pan_window_by, parse_timecode_ms, sanitize_clip_filename,
        timeline_x_to_ms, window_x_to_ms, zoom_window_around,
    };
    use crate::app::{ExportJobKind, ExportJobState};
    use crate::model::ClipRecord;
    use chrono::Utc;

    #[test]
    fn player_ui_state_applies_step_frame_and_preserves_overlapping_markers() {
        let mut state = PlayerUiState::default();
        state.init_markers_if_unset(10_000, 30_000);
        assert_eq!((state.clip_start_ms, state.clip_end_ms), (10_000, 30_000));

        // Expanding segment preserves existing markers when they overlap the new bounds
        state.ensure_markers_within_or_reset(5_000, 60_000);
        assert_eq!((state.clip_start_ms, state.clip_end_ms), (10_000, 30_000));

        // Step frame updates the targeted marker to landed_ms
        state.pending_step_target = Some(MarkerTarget::Start);
        state.apply_step_frame_result(12_340, Some((5_000, 60_000)));
        assert_eq!(state.clip_start_ms, 12_340);
        assert_eq!(state.pending_step_target, None);

        state.pending_step_target = Some(MarkerTarget::End);
        state.apply_step_frame_result(28_760, Some((5_000, 60_000)));
        assert_eq!(state.clip_end_ms, 28_760);

        // Switching to a disjoint segment resets markers to the new segment's bounds
        state.ensure_markers_within_or_reset(100_000, 145_000);
        assert_eq!((state.clip_start_ms, state.clip_end_ms), (100_000, 145_000));
    }

    #[test]
    fn sanitize_clip_filename_produces_safe_mp4_without_illegal_chars() {
        let name = sanitize_clip_filename("Movie.S01E01", 10_000, 25_000, "My: Clip?");
        assert!(name.ends_with(".mp4"), "expected .mp4 suffix, got {name:?}");
        assert!(name.contains("Movie.S01E01"), "expected video stem in {name:?}");
        for bad in ['<', '>', ':', '"', '/', '\\', '|', '?', '*', '\0'] {
            assert!(
                !name.contains(bad),
                "filename {name:?} should not contain illegal char {bad:?}"
            );
        }

        let blank_title = sanitize_clip_filename("CON", 0, 5_000, "   ...   ");
        assert!(blank_title.ends_with(".mp4"));
        assert!(!blank_title.starts_with('.'));
        assert_ne!(blank_title, ".mp4");
    }

    #[test]
    fn timeline_coordinates_roundtrip_and_clamp_drag_selection() {
        let rect_min_x = 120.0_f32;
        let rect_width = 800.0_f32;
        let duration_ms = 120_000_u64;

        let mid_x = ms_to_timeline_x(60_000, rect_min_x, rect_width, duration_ms);
        assert!((mid_x - 520.0).abs() < 0.01, "expected 520.0, got {mid_x}");
        assert_eq!(
            timeline_x_to_ms(mid_x, rect_min_x, rect_width, duration_ms),
            60_000
        );

        // Out-of-bounds X clamps cleanly to [0, duration_ms]
        assert_eq!(
            timeline_x_to_ms(rect_min_x - 50.0, rect_min_x, rect_width, duration_ms),
            0
        );
        assert_eq!(
            timeline_x_to_ms(rect_min_x + rect_width + 50.0, rect_min_x, rect_width, duration_ms),
            duration_ms
        );

        // Roundtrip arbitrary points within 1px precision
        for sample_ms in [0, 15_000, 42_300, 99_900, 120_000] {
            let x = ms_to_timeline_x(sample_ms, rect_min_x, rect_width, duration_ms);
            let roundtrip = timeline_x_to_ms(x, rect_min_x, rect_width, duration_ms);
            assert!(
                roundtrip.abs_diff(sample_ms) <= 150,
                "sample {sample_ms} -> x={x} -> {roundtrip}"
            );
        }

        // Drag selection orders reversed endpoints, clamps to duration, and enforces min span
        assert_eq!(
            clamp_selection_range(80_000, 20_000, duration_ms, 1_000),
            (20_000, 80_000)
        );
        assert_eq!(
            clamp_selection_range(50_000, 50_100, duration_ms, 1_000),
            (50_000, 51_000)
        );
        assert_eq!(
            clamp_selection_range(119_800, 150_000, duration_ms, 1_000),
            (119_000, 120_000)
        );
        assert_eq!(clamp_selection_range(100, 200, 0, 1_000), (0, 0));
    }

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

    #[test]
    fn player_ui_state_reset_for_video_clears_preview_and_timecode_fields() {
        let mut state = PlayerUiState {
            preview_playing: true,
            preview_loop: true,
            local_view_start_ms: 1_000,
            local_view_end_ms: 9_000,
            editing_timecode: Some(MarkerTarget::Start),
            timecode_input: "00:01:00.000".to_string(),
            ..PlayerUiState::default()
        };
        state.reset_for_video();
        assert!(!state.preview_playing);
        assert!(!state.preview_loop);
        assert_eq!(state.local_view_start_ms, 0);
        assert_eq!(state.local_view_end_ms, 0);
        assert_eq!(state.editing_timecode, None);
        assert!(state.timecode_input.is_empty());
    }

    #[test]
    fn set_in_and_out_markers_clamp_and_maintain_order() {
        let mut ui = PlayerUiState {
            clip_start_ms: 10_000,
            clip_end_ms: 20_000,
            ..Default::default()
        };

        ui.set_in_at(15_000, 5_000, 30_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (15_000, 20_000));

        // Setting In past current Out pushes Out forward inside segment
        ui.set_in_at(25_000, 5_000, 30_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (25_000, 26_000));

        // Setting Out before current In pulls In back inside segment
        ui.set_out_at(8_000, 5_000, 30_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (7_000, 8_000));

        // Out-of-bounds opposite marker is clamped into [seg_start, seg_end]
        ui.clip_start_ms = 10_000;
        ui.clip_end_ms = 90_000;
        ui.set_in_at(12_000, 5_000, 30_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (12_000, 30_000));

        ui.clip_start_ms = 1_000;
        ui.clip_end_ms = 20_000;
        ui.set_out_at(18_000, 5_000, 30_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (5_000, 18_000));
    }

    fn eval_hotkey_with_key(
        ctx_wants_input: bool,
        has_segment: bool,
        key: super::egui::Key,
        modifiers: super::egui::Modifiers,
    ) -> Option<super::PlayerHotkeyAction> {
        let ctx = super::egui::Context::default();
        let raw = super::egui::RawInput {
            screen_rect: Some(super::egui::Rect::from_min_size(
                super::egui::Pos2::ZERO,
                super::egui::vec2(800.0, 600.0),
            )),
            events: vec![super::egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        };
        let mut result = None;
        let mut out = ctx.run_ui(raw, |ui| {
            result = ui.input(|i| super::compute_hotkey_action(ctx_wants_input, has_segment, i));
        });
        out.textures_delta.clear();
        result
    }

    #[test]
    fn compute_hotkey_action_maps_nle_shortcuts_and_respects_guards() {
        use super::PlayerHotkeyAction;
        use super::egui::{Key, Modifiers};

        assert_eq!(
            eval_hotkey_with_key(true, true, Key::Space, Modifiers::NONE),
            None
        );
        assert_eq!(
            eval_hotkey_with_key(false, false, Key::Space, Modifiers::NONE),
            None
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::Space, Modifiers::SHIFT),
            Some(PlayerHotkeyAction::ToggleClipPreview)
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::Space, Modifiers::NONE),
            Some(PlayerHotkeyAction::TogglePlayPause)
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::I, Modifiers::NONE),
            Some(PlayerHotkeyAction::SetIn)
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::O, Modifiers::NONE),
            Some(PlayerHotkeyAction::SetOut)
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::OpenBracket, Modifiers::NONE),
            Some(PlayerHotkeyAction::GoIn)
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::CloseBracket, Modifiers::NONE),
            Some(PlayerHotkeyAction::GoOut)
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::ArrowLeft, Modifiers::SHIFT),
            Some(PlayerHotkeyAction::SeekDeltaMs(-1_000))
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::ArrowRight, Modifiers::SHIFT),
            Some(PlayerHotkeyAction::SeekDeltaMs(1_000))
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::ArrowLeft, Modifiers::NONE),
            Some(PlayerHotkeyAction::StepFrame(-1))
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::ArrowRight, Modifiers::NONE),
            Some(PlayerHotkeyAction::StepFrame(1))
        );
        assert_eq!(
            eval_hotkey_with_key(false, true, Key::I, Modifiers::CTRL),
            None
        );
    }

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

    #[test]
    fn window_x_and_ms_roundtrip_and_clamp() {
        let rect_min_x = 80.0_f32;
        let rect_width = 600.0_f32;
        let view_start = 20_000_u64;
        let view_end = 80_000_u64;

        let mid_x = ms_to_window_x(50_000, rect_min_x, rect_width, view_start, view_end);
        assert!((mid_x - 380.0).abs() < 0.01, "expected 380.0, got {mid_x}");
        assert_eq!(
            window_x_to_ms(mid_x, rect_min_x, rect_width, view_start, view_end),
            50_000
        );

        // Out-of-bounds inputs clamp to [view_start, view_end] and [rect_min_x, rect_min_x + rect_width]
        assert_eq!(
            window_x_to_ms(rect_min_x - 40.0, rect_min_x, rect_width, view_start, view_end),
            view_start
        );
        assert_eq!(
            window_x_to_ms(
                rect_min_x + rect_width + 40.0,
                rect_min_x,
                rect_width,
                view_start,
                view_end
            ),
            view_end
        );
        assert_eq!(
            ms_to_window_x(5_000, rect_min_x, rect_width, view_start, view_end),
            rect_min_x
        );
        assert_eq!(
            ms_to_window_x(95_000, rect_min_x, rect_width, view_start, view_end),
            rect_min_x + rect_width
        );

        for sample_ms in [20_000, 27_500, 41_234, 65_800, 80_000] {
            let x = ms_to_window_x(sample_ms, rect_min_x, rect_width, view_start, view_end);
            let rt = window_x_to_ms(x, rect_min_x, rect_width, view_start, view_end);
            assert!(rt.abs_diff(sample_ms) <= 100);
        }
    }

    #[test]
    fn local_timeline_handle_drag_and_timecode_edit_clamp_within_segment() {
        let mut ui = PlayerUiState {
            clip_start_ms: 20_000,
            clip_end_ms: 40_000,
            ..Default::default()
        };

        // Dragging In past Out stops at Out - 1 without moving Out
        ui.drag_marker_to(MarkerTarget::Start, 45_000, 10_000, 60_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (39_999, 40_000));

        // Dragging In below seg_start clamps to seg_start
        ui.drag_marker_to(MarkerTarget::Start, 2_000, 10_000, 60_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (10_000, 40_000));

        // Dragging Out before In stops at In + 1 without moving In
        ui.drag_marker_to(MarkerTarget::End, 5_000, 10_000, 60_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (10_000, 10_001));

        // Dragging Out past seg_end clamps to seg_end
        ui.drag_marker_to(MarkerTarget::End, 80_000, 10_000, 60_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (10_000, 60_000));

        // Inline timecode edit keeps In < Out inside [seg_start, seg_end]
        ui.apply_timecode_edit(MarkerTarget::Start, 55_000, 10_000, 60_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (55_000, 60_000));
        ui.apply_timecode_edit(MarkerTarget::End, 20_000, 10_000, 60_000);
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (19_999, 20_000));

        // Hit-test selects closest handle within radius 10px
        assert_eq!(
            hit_test_trim_handle(105.0, Some(100.0), Some(300.0), 10.0),
            Some(MarkerTarget::Start)
        );
        assert_eq!(
            hit_test_trim_handle(294.0, Some(100.0), Some(300.0), 10.0),
            Some(MarkerTarget::End)
        );
        assert_eq!(
            hit_test_trim_handle(200.0, Some(100.0), Some(300.0), 10.0),
            None
        );

        // Sync local view across segment load, expand, and long 100% file
        let mut sync_ui = PlayerUiState {
            clip_start_ms: 120_000,
            clip_end_ms: 140_000,
            ..Default::default()
        };
        sync_ui.sync_local_view_to_segment(100_000, 160_000, false, 125_000);
        assert_eq!(
            (sync_ui.local_view_start_ms, sync_ui.local_view_end_ms),
            (100_000, 160_000)
        );
        // Expanding full-fitted segment expands view to new bounds
        sync_ui.sync_local_view_to_segment(70_000, 190_000, false, 125_000);
        assert_eq!(
            (sync_ui.local_view_start_ms, sync_ui.local_view_end_ms),
            (70_000, 190_000)
        );
        // Long 100% video (> 5 min) initializes zoomed around markers rather than 1 hour
        let mut full_ui = PlayerUiState {
            clip_start_ms: 600_000,
            clip_end_ms: 620_000,
            ..Default::default()
        };
        full_ui.sync_local_view_to_segment(0, 3_600_000, true, 605_000);
        assert!(full_ui.local_view_end_ms - full_ui.local_view_start_ms < 3_600_000);
        assert!(full_ui.local_view_start_ms <= 600_000);
        assert!(full_ui.local_view_end_ms >= 620_000);
    }

    #[test]
    fn live_seek_throttle_drops_bursts_and_forces_final_scrub_release() {
        let mut ui = PlayerUiState::default();
        let mut simulated_pos_ms = 0;

        // Initial scrub start forces seek
        assert!(ui.should_dispatch_live_seek(1.000, 10_000, simulated_pos_ms, true));
        simulated_pos_ms = 10_000;

        // Burst within 40 ms is throttled when force == false
        assert!(!ui.should_dispatch_live_seek(1.015, 14_500, simulated_pos_ms, false));
        assert_eq!(simulated_pos_ms, 10_000);

        // Final scrub release within 40 ms forces seek when position differs
        assert!(ui.should_dispatch_live_seek(1.020, 14_500, simulated_pos_ms, true));
        simulated_pos_ms = 14_500;

        // Redundant forced seek to already-synced position is skipped
        assert!(!ui.should_dispatch_live_seek(1.030, 14_500, simulated_pos_ms, true));

        // Reset clears scrub and seek throttle state
        ui.local_scrub_active = true;
        ui.reset_for_video();
        assert!(!ui.local_scrub_active);
        assert!(ui.should_dispatch_live_seek(1.035, 14_500, 0, false));
    }

    #[test]
    fn cue_marker_bounds_applies_padding_and_clamps_to_duration() {
        assert_eq!(cue_marker_bounds(100, 2_000, 300, 60_000), (0, 2_300));
        assert_eq!(cue_marker_bounds(59_000, 59_900, 300, 60_000), (58_700, 60_000));
        assert_eq!(cue_marker_bounds(5_000, 5_000, 0, 60_000), (5_000, 5_001));
        assert_eq!(cue_marker_bounds(100, 2_000, 300, 0), (0, 2_300));
    }

    #[test]
    fn player_ui_state_follow_subtitles_defaults_true_and_resets() {
        let mut ui = PlayerUiState::default();
        assert!(ui.follow_subtitles);
        ui.follow_subtitles = false;
        ui.last_followed_cue_idx = Some(4);
        ui.reset_for_video();
        assert!(ui.follow_subtitles);
        assert_eq!(ui.last_followed_cue_idx, None);
    }

    #[test]
    fn find_case_insensitive_ranges_matches_ascii_and_cyrillic() {
        let text = "Hello WORLD, Привет мир";
        assert_eq!(
            find_case_insensitive_ranges(text, "world"),
            vec![(6, 11)]
        );
        let rus_start = text.find("Привет").unwrap();
        let rus_end = rus_start + "Привет".len();
        assert_eq!(
            find_case_insensitive_ranges(text, "привет"),
            vec![(rus_start, rus_end)]
        );
        assert!(find_case_insensitive_ranges(text, "   ").is_empty());

        let font = eframe::egui::FontId::proportional(13.5);
        let query_lower = super::lowercase_query_chars("hello");
        let job = build_cue_text_job(
            "Line one\nHello world!",
            &query_lower,
            &font,
            crate::ui::theme::TEXT_PRIMARY,
            240.0,
        );
        assert_eq!(job.text, "Line one\nHello world!");
        assert_eq!(job.sections.len(), 3);
        assert_eq!(job.sections[1].format.color, crate::ui::theme::CLIP_AMBER);
        assert!(super::contains_case_insensitive_lower(
            "Привет мир",
            &super::lowercase_query_chars("МИР")
        ));
        assert!(!super::contains_case_insensitive_lower(
            "Привет мир",
            &super::lowercase_query_chars("пока")
        ));
    }

    #[test]
    fn subtitle_virtualization_renders_only_visible_window_and_detects_manual_scroll() {
        use crate::subtitle_index::SubtitleCue;

        let cues: Vec<SubtitleCue> = (0..2500)
            .map(|i| SubtitleCue {
                start_ms: (i as u64) * 2_000,
                end_ms: (i as u64) * 2_000 + 1_500,
                text: format!("Subtitle line #{i} with enough text"),
            })
            .collect();
        let filtered: Vec<usize> = (0..cues.len()).collect();
        let cached = vec![0.0_f32; cues.len()];

        let win = super::compute_virtualized_cue_window(
            &cues,
            &filtered,
            &cached,
            260.0,
            5_000.0,
            5_400.0,
            60.0,
            Some(2_000),
        );
        let visible_count = win.last_vis_pos.saturating_sub(win.first_vis_pos);
        assert!(visible_count > 0 && visible_count < 30, "got {visible_count}");
        assert!(win.top_spacer > 4_000.0);
        assert!(win.bottom_spacer > 10_000.0);
        assert!(win.active_target_y.is_some());

        let outer = super::egui::Rect::from_min_max(
            super::egui::pos2(0.0, 0.0),
            super::egui::pos2(300.0, 500.0),
        );
        let inner = super::egui::Rect::from_min_max(
            super::egui::pos2(0.0, 0.0),
            super::egui::pos2(288.0, 500.0),
        );
        let mut bar_dragging = false;

        // Wheel scroll while hovered pauses Follow
        assert!(super::detect_manual_subtitle_scroll(
            &mut bar_dragging,
            outer,
            inner,
            Some(super::egui::pos2(100.0, 200.0)),
            false,
            false,
            -24.0,
            Some(100.0),
            100.0,
        ));
        // Wheel scroll outside subtitle area does not pause Follow
        assert!(!super::detect_manual_subtitle_scroll(
            &mut bar_dragging,
            outer,
            inner,
            Some(super::egui::pos2(400.0, 200.0)),
            false,
            false,
            -24.0,
            Some(100.0),
            100.0,
        ));
        // Scrollbar drag pauses Follow
        assert!(!super::detect_manual_subtitle_scroll(
            &mut bar_dragging,
            outer,
            inner,
            Some(super::egui::pos2(292.0, 150.0)),
            true,
            true,
            0.0,
            Some(100.0),
            100.0,
        ));
        assert!(bar_dragging);
        assert!(super::detect_manual_subtitle_scroll(
            &mut bar_dragging,
            outer,
            inner,
            Some(super::egui::pos2(292.0, 180.0)),
            true,
            false,
            0.0,
            Some(100.0),
            145.0,
        ));

        // Verify outer item_spacing.y=0.0 matches recorded row height (card.height() + 4.0) with no extra spacing drift
        let ctx = super::egui::Context::default();
        let raw = super::egui::RawInput {
            screen_rect: Some(super::egui::Rect::from_min_size(
                super::egui::Pos2::ZERO,
                super::egui::vec2(320.0, 400.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let prev_spacing_y = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;
            let start_y = ui.cursor().min.y;
            let mut recorded_sum = 0.0_f32;
            for idx in 0..3 {
                let card_resp = super::egui::Frame::NONE
                    .inner_margin(super::egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = prev_spacing_y;
                        ui.label(format!("Cue {idx}"));
                        ui.label("Second line");
                    })
                    .response;
                ui.allocate_space(super::egui::vec2(ui.available_width(), 4.0));
                recorded_sum += card_resp.rect.height() + 4.0;
            }
            let total_advance = ui.cursor().min.y - start_y;
            ui.spacing_mut().item_spacing.y = prev_spacing_y;
            assert!(
                (total_advance - recorded_sum).abs() < 0.01,
                "row height accounting drifted: total_advance={total_advance}, recorded_sum={recorded_sum}"
            );
        });
        out.textures_delta.clear();
    }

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

    #[test]
    fn clip_card_status_reflects_active_export_and_clipboard_jobs() {
        let clip = ClipRecord {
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
        assert_eq!(
            clip_card_status(
                &clip,
                Some(ExportJobState {
                    kind: ExportJobKind::Export,
                    progress: 0.45,
                    start_ms: 0,
                    end_ms: 1000,
                    audio_stream_index: 0,
                })
            ),
            ClipCardStatus::Exporting(0.45)
        );
        assert_eq!(
            clip_card_status(
                &clip,
                Some(ExportJobState {
                    kind: ExportJobKind::Clipboard,
                    progress: 0.75,
                    start_ms: 0,
                    end_ms: 1000,
                    audio_stream_index: 0,
                })
            ),
            ClipCardStatus::PreparingClipboard(0.75)
        );
    }

    #[test]
    fn player_ui_state_resets_pending_delete_clip_id() {
        let mut state = PlayerUiState {
            pending_delete_clip_id: Some("clip-1".to_string()),
            ..PlayerUiState::default()
        };
        state.reset_for_video();
        assert_eq!(state.pending_delete_clip_id, None);
    }
}
