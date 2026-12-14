use crate::app::TorrNReelApp;
use crate::chunk_cache;
use crate::model::{ClipRecord, DownloadKind, DownloadStatus};
use crate::torrent_engine::TorrentEngine;
use crate::ui;
use crate::ui::components::{BadgeTone, badge, empty_state, ghost_button, primary_button};
use crate::ui::{i18n, theme};
use eframe::egui;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const MIN_TIMELINE_SELECTION_MS: u64 = 1_000;
const DRAG_THRESHOLD_PX: f32 = 4.0;
const GLOBAL_TIMELINE_HEIGHT: f32 = 34.0;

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
#[derive(Debug, Default)]
pub struct PlayerUiState {
    pub subtitle_query: String,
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
    pub local_view_start_ms: u64,
    pub local_view_end_ms: u64,
    pub editing_timecode: Option<MarkerTarget>,
    pub timecode_input: String,
}

impl PlayerUiState {
    /// Resets transient Level 3 UI state when switching to a different video.
    pub fn reset_for_video(&mut self) {
        self.subtitle_query.clear();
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
        self.local_view_start_ms = 0;
        self.local_view_end_ms = 0;
        self.editing_timecode = None;
        self.timecode_input.clear();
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
        if self.clip_end_ms <= pos {
            self.clip_end_ms = pos.saturating_add(1_000).min(seg_end);
        }
    }

    /// Sets the clip Out marker at `pos_ms` clamped within `[seg_start, seg_end]` and keeps `In < Out`.
    pub fn set_out_at(&mut self, pos_ms: u64, seg_start: u64, seg_end: u64) {
        if seg_end <= seg_start {
            return;
        }
        let min_out = seg_start.saturating_add(1).min(seg_end);
        let pos = pos_ms.clamp(min_out, seg_end);
        self.clip_end_ms = pos;
        if self.clip_start_ms >= pos {
            self.clip_start_ms = pos.saturating_sub(1_000).max(seg_start);
        }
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

/// Converts a timeline X coordinate into a clamped millisecond timestamp within `0..=duration_ms`.
pub fn timeline_x_to_ms(x: f32, rect_min_x: f32, rect_width: f32, duration_ms: u64) -> u64 {
    if rect_width <= 0.0 || duration_ms == 0 {
        return 0;
    }
    let t = ((x - rect_min_x) / rect_width).clamp(0.0, 1.0) as f64;
    (t * duration_ms as f64).round().clamp(0.0, duration_ms as f64) as u64
}

/// Converts a millisecond timestamp within `0..=duration_ms` into a timeline X coordinate.
pub fn ms_to_timeline_x(ms: u64, rect_min_x: f32, rect_width: f32, duration_ms: u64) -> f32 {
    if rect_width <= 0.0 || duration_ms == 0 {
        return rect_min_x;
    }
    let ratio = (ms.min(duration_ms) as f64 / duration_ms as f64) as f32;
    rect_min_x + ratio * rect_width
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

    let hotkey_action = ui.input(|i| {
        compute_hotkey_action(
            ui.ctx().egui_wants_keyboard_input(),
            app.active_segment_id.is_some(),
            i,
        )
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
        .default_size(300.0)
        .min_size(220.0)
        .max_size(480.0)
        .show(ui, |ui| {
            render_subtitles_panel(ui, app, &opened.info_hash, file_id, &subtitle_files);
        });

    egui::Panel::right("player_clips_panel")
        .resizable(true)
        .default_size(320.0)
        .min_size(250.0)
        .max_size(480.0)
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

                        let reserve_probe_w = if is_probing || !has_probe { 150.0 } else { 0.0 };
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

fn render_subtitles_panel(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    info_hash: &str,
    file_id: usize,
    subtitle_files: &[crate::model::TorrentFileInfo],
) {
    ui.horizontal(|ui| {
        ui.heading("Subtitles");
        if app.loading_subtitle_source.is_some() && !app.active_subtitles.is_empty() {
            ui.spinner();
            ui.small("Updating...");
        }
    });
    ui.add_space(4.0);

    let embedded_tracks = app
        .active_video_state()
        .and_then(|v| v.probe.as_ref())
        .map(|p| p.embedded_subtitle_tracks.clone())
        .unwrap_or_default();

    if subtitle_files.is_empty() && embedded_tracks.is_empty() {
        if app.probing_video_id == Some(file_id) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking for embedded subtitle tracks...");
            });
        } else {
            ui.label("No external or embedded subtitles found.");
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
            .unwrap_or_else(|| "Select subtitle source...".to_string()),
        Some(crate::app::SubtitleSource::Embedded(ord)) => embedded_tracks
            .get(ord)
            .map(|track| {
                format_stream_track_label(
                    "Embedded",
                    ord,
                    track.language.as_deref(),
                    track.title.as_deref(),
                    &track.codec,
                )
            })
            .unwrap_or_else(|| format!("Embedded #{}", ord + 1)),
        None => "Select subtitle source...".to_string(),
    };

    let mut next_selected: Option<Option<crate::app::SubtitleSource>> = None;
    egui::ComboBox::from_id_salt("subtitle_file_combo")
        .width(ui.available_width())
        .selected_text(selected_label)
        .show_ui(ui, |ui| {
            if ui.selectable_label(selected_source.is_none(), "None").clicked() {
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
                    "Embedded",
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
        app.select_subtitle_source(sel);
    }

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.player_ui.subtitle_query)
                .desired_width((ui.available_width() - 56.0).max(100.0))
                .hint_text("Search subtitles..."),
        );
        if ui
            .add_enabled(
                !app.player_ui.subtitle_query.is_empty(),
                egui::Button::new("Clear"),
            )
            .clicked()
        {
            app.player_ui.subtitle_query.clear();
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
    if is_external_source {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let can_batch = selected_count > 0 && duration_ms > 0 && !is_fully_downloaded;
            if ui
                .add_enabled(
                    can_batch,
                    egui::Button::new(format!("Download Selected ({selected_count})")),
                )
                .on_disabled_hover_text(if is_fully_downloaded {
                    "Full video is already downloaded"
                } else if duration_ms == 0 {
                    "Waiting for video duration probe"
                } else {
                    "Check one or more subtitle cues first"
                })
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
            if selected_count > 0 && ui.small_button("Uncheck All").clicked() {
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
            ui.label("Loading subtitle cues...");
        });
        return;
    }

    if let Some(source) = selected_source
        && app.active_subtitles.is_empty()
    {
        match source {
            crate::app::SubtitleSource::External(_) => {
                ui.label("Subtitle file contains no cues.");
            }
            crate::app::SubtitleSource::Embedded(_) => {
                if app.active_segments_missing_subtitles {
                    ui.label(
                        "Downloaded blocks were cached without embedded subtitle streams.",
                    );
                    ui.add_space(4.0);
                    if ui
                        .button("Refresh Subtitles in Downloaded Segments")
                        .clicked()
                    {
                        app.refresh_segments_for_embedded_subtitles();
                    }
                } else {
                    ui.label(
                        "No subtitles extracted yet. Download video segments or the full video to load embedded subtitles from downloaded blocks.",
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
            ui.small("Some older segments lack subtitle streams.");
            if ui.small_button("Refresh").clicked() {
                app.refresh_segments_for_embedded_subtitles();
            }
        });
        ui.add_space(4.0);
    }

    let query = app.player_ui.subtitle_query.trim().to_lowercase();
    let filtered_indices: Vec<usize> = app
        .active_subtitles
        .iter()
        .enumerate()
        .filter(|(_, cue)| query.is_empty() || cue.text.to_lowercase().contains(&query))
        .map(|(idx, _)| idx)
        .collect();

    if filtered_indices.is_empty() {
        ui.label("No matching subtitle cues.");
        return;
    }

    let segments = app
        .active_video_state()
        .map(|v| v.segments.clone())
        .unwrap_or_default();

    let mut jump_cue_ms: Option<u64> = None;

    egui::ScrollArea::vertical()
        .id_salt("subtitles_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, 26.0, filtered_indices.len(), |ui, row_range| {
            for row in row_range {
                let cue_idx = filtered_indices[row];
                let cue = &app.active_subtitles[cue_idx];
                let covered = is_fully_downloaded
                    || chunk_cache::find_covering_segment(&segments, cue.start_ms).is_some();
                let mut checked = app.player_ui.checked_cue_indices.contains(&cue_idx);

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

                    let one_line = cue.text.replace('\n', " ");
                    let prefix = if covered { "▶" } else { "⬇" };
                    let label_text =
                        format!("{prefix} [{}] {}", ui::format_ms(cue.start_ms), one_line);
                    let is_current_cue = app.player_position_ms >= cue.start_ms
                        && app.player_position_ms <= cue.end_ms;
                    let rich_label = if is_current_cue {
                        egui::RichText::new(label_text)
                            .strong()
                            .color(egui::Color32::from_rgb(130, 210, 255))
                    } else {
                        egui::RichText::new(label_text)
                    };
                    let resp = ui
                        .add(
                            egui::Button::new(rich_label)
                                .frame(false)
                                .wrap_mode(egui::TextWrapMode::Truncate),
                        )
                        .on_hover_text(if covered {
                            format!("{}\nClick to jump to timestamp", cue.text)
                        } else {
                            format!("{}\nClick to download & open segment", cue.text)
                        });
                    if resp.clicked() {
                        jump_cue_ms = Some(cue.start_ms);
                    }
                });
            }
        });

    if let Some(target_ms) = jump_cue_ms {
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

                ui.separator();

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
                    let current_label =
                        format_audio_track_label(current_idx, &p.audio_tracks[current_idx]);
                    let mut next_track: Option<usize> = None;
                    egui::ComboBox::from_id_salt("player_audio_track_combo")
                        .selected_text(current_label)
                        .show_ui(ui, |ui| {
                            for (ordinal, track) in p.audio_tracks.iter().enumerate() {
                                let label = format_audio_track_label(ordinal, track);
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
        });
}

fn format_audio_track_label(ordinal: usize, track: &crate::model::AudioTrack) -> String {
    format_stream_track_label(
        "Track",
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

fn render_global_timeline(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    info_hash: &str,
    file_id: usize,
    duration_ms: u64,
    v_state: Option<&crate::model::VideoFileState>,
) {
    ui.horizontal(|ui| {
        ui.strong("Global Timeline");
        ui.small("(Click to jump/download • Drag to select a parallel range)");
    });

    let desired_size = egui::vec2(ui.available_width(), GLOBAL_TIMELINE_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(desired_size, egui::Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    // Base track
    painter.rect_filled(rect, 4.0, egui::Color32::from_rgb(32, 36, 44));
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, egui::Color32::from_rgb(64, 70, 82)),
        egui::StrokeKind::Middle,
    );

    if duration_ms == 0 {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Duration unavailable — probe video metadata first",
            egui::FontId::proportional(12.0),
            egui::Color32::GRAY,
        );
        return;
    }

    let segments = v_state.map(|v| v.segments.as_slice()).unwrap_or(&[]);
    let clips = v_state.map(|v| v.clips.as_slice()).unwrap_or(&[]);
    let is_fully_downloaded = v_state.is_some_and(|v| v.is_fully_downloaded);

    // 1. Completed segments (teal/blue)
    if is_fully_downloaded {
        painter.rect_filled(
            rect.shrink(2.0),
            3.0,
            egui::Color32::from_rgb(36, 130, 148),
        );
    } else {
        for seg in segments {
            let x0 = ms_to_timeline_x(seg.start_ms, rect.min.x, rect.width(), duration_ms);
            let x1 = ms_to_timeline_x(seg.end_ms, rect.min.x, rect.width(), duration_ms)
                .max(x0 + 2.0);
            let is_active = app.active_segment_id.as_deref() == Some(seg.id.as_str());
            let fill = if is_active {
                egui::Color32::from_rgb(48, 165, 185)
            } else {
                egui::Color32::from_rgb(32, 108, 132)
            };
            let seg_rect = egui::Rect::from_min_max(
                egui::pos2(x0, rect.min.y + 3.0),
                egui::pos2(x1, rect.max.y - 3.0),
            );
            painter.rect_filled(seg_rect, 2.0, fill);
        }
    }

    // 2. Active downloading chunks (striped/pulsing)
    let pulse_t = (ui.input(|i| i.time) * 3.0).sin() * 0.5 + 0.5;
    let pulse_alpha = (110.0 + pulse_t * 95.0) as u8;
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
                egui::pos2(x0, rect.min.y + 4.0),
                egui::pos2(x1, rect.max.y - 4.0),
            );
            painter.rect_filled(
                chunk_rect,
                2.0,
                egui::Color32::from_rgba_unmultiplied(90, 195, 255, pulse_alpha),
            );
            // Diagonal stripe accent
            let stripe_step = 8.0;
            let mut sx = chunk_rect.min.x;
            while sx < chunk_rect.max.x {
                let x_end = (sx + chunk_rect.height()).min(chunk_rect.max.x);
                let y_end = chunk_rect.min.y + (x_end - sx);
                painter.line_segment(
                    [egui::pos2(sx, chunk_rect.min.y), egui::pos2(x_end, y_end)],
                    egui::Stroke::new(1.5, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 110)),
                );
                sx += stripe_step;
            }
            let progress = match task.status {
                DownloadStatus::Running { progress } => {
                    let prog_w = chunk_rect.width() * progress.clamp(0.0, 1.0);
                    let prog_rect = egui::Rect::from_min_max(
                        egui::pos2(chunk_rect.min.x, chunk_rect.max.y - 4.0),
                        egui::pos2(chunk_rect.min.x + prog_w, chunk_rect.max.y),
                    );
                    painter.rect_filled(prog_rect, 0.0, egui::Color32::LIGHT_BLUE);
                    Some(progress)
                }
                _ => None,
            };
            let cancel_badge = if chunk_rect.width() >= 18.0 {
                let badge = egui::Rect::from_min_size(
                    egui::pos2(chunk_rect.max.x - 14.0, chunk_rect.min.y + 1.0),
                    egui::vec2(13.0, 13.0),
                );
                painter.rect_filled(
                    badge,
                    2.0,
                    egui::Color32::from_rgba_unmultiplied(20, 24, 30, 200),
                );
                painter.text(
                    badge.center(),
                    egui::Align2::CENTER_CENTER,
                    "×",
                    egui::FontId::proportional(11.0),
                    egui::Color32::WHITE,
                );
                Some(badge)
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

    // 3. Saved clips (orange blocks along upper/middle band)
    let mut clip_hit_rects: Vec<(egui::Rect, ClipRecord)> = Vec::with_capacity(clips.len());
    for clip in clips {
        let x0 = ms_to_timeline_x(clip.start_ms, rect.min.x, rect.width(), duration_ms);
        let x1 = ms_to_timeline_x(clip.end_ms, rect.min.x, rect.width(), duration_ms).max(x0 + 5.0);
        let is_editing = app.player_ui.editing_clip_id.as_deref() == Some(clip.id.as_str());
        let clip_rect = egui::Rect::from_min_max(
            egui::pos2(x0, rect.min.y + 4.0),
            egui::pos2(x1, rect.min.y + 13.0),
        );
        let fill = if is_editing {
            egui::Color32::from_rgb(255, 175, 45)
        } else {
            egui::Color32::from_rgb(235, 130, 30)
        };
        painter.rect_filled(clip_rect, 2.0, fill);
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
                egui::Color32::from_rgba_unmultiplied(255, 225, 90, 90),
            );
            painter.rect_stroke(
                sel_rect,
                2.0,
                egui::Stroke::new(1.5, egui::Color32::YELLOW),
                egui::StrokeKind::Middle,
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
                .on_hover_text(format!("Click × to stop download ({})", chunk.label));
        } else if let Some(clip) = hovered_clip {
            response.clone().on_hover_text(format!(
                "Clip: {} ({} – {}) — click to open",
                clip.title,
                ui::format_ms(clip.start_ms),
                ui::format_ms(clip.end_ms)
            ));
        } else if let Some(chunk) = hovered_chunk {
            let pct_txt = chunk
                .progress
                .map(|p| format!(" ({:.0}%)", p.clamp(0.0, 1.0) * 100.0))
                .unwrap_or_default();
            response.clone().on_hover_text(format!(
                "Downloading {}{} — click × or right-click to stop",
                chunk.label, pct_txt
            ));
        } else if let (Some(a_ms), Some(b_ms)) = (
            app.player_ui.timeline_drag_anchor_ms,
            app.player_ui.timeline_drag_current_ms,
        ) {
            let (sel_s, sel_e) =
                clamp_selection_range(a_ms, b_ms, duration_ms, MIN_TIMELINE_SELECTION_MS);
            response.clone().on_hover_text(format!(
                "Select range: {} – {} ({:.1} s)",
                ui::format_ms(sel_s),
                ui::format_ms(sel_e),
                (sel_e - sel_s) as f64 / 1000.0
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
                .button(format!("Stop download ({ctx_label})"))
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
    let is_fully_downloaded = v_state.is_some_and(|v| v.is_fully_downloaded);
    let Some((seg_start, seg_end)) = app.active_segment_bounds() else {
        ui.group(|ui| {
            ui.label("Local Segment Timeline: no segment open yet.");
        });
        return;
    };
    if seg_end <= seg_start {
        return;
    }

    let expand_secs = (app.settings.expand_delta_ms / 1000).max(1);

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Local Timeline");
            ui.label(format!(
                "Segment: {} – {}",
                ui::format_ms(seg_start),
                ui::format_ms(seg_end)
            ));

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

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            next_right.is_some(),
                            egui::Button::new(format!("+{expand_secs}s →")),
                        )
                        .on_hover_text("Expand active segment forward")
                        .clicked()
                        && let Some((start_ms, end_ms)) = next_right
                    {
                        let label = format!("Expand +{}s", expand_secs);
                        app.spawn_chunk_download_for_active_video(
                            start_ms, end_ms, true, None, label,
                        );
                    }

                    if ui
                        .add_enabled(
                            next_left.is_some(),
                            egui::Button::new(format!("← -{expand_secs}s")),
                        )
                        .on_hover_text("Expand active segment backward")
                        .clicked()
                        && let Some((start_ms, end_ms)) = next_left
                    {
                        let label = format!("Expand -{}s", expand_secs);
                        app.spawn_chunk_download_for_active_video(
                            start_ms, end_ms, true, None, label,
                        );
                    }
                });
            }
        });

        ui.add_space(4.0);

        let is_narrow = ui.available_width() < 420.0;

        // Playback scrubber within active segment
        let mut seek_ms = app.player_position_ms.clamp(seg_start, seg_end);
        ui.horizontal(|ui| {
            ui.label("Seek:");
            let slider_w = (ui.available_width() - 105.0).max(90.0);
            ui.style_mut().spacing.slider_width = slider_w;
            let resp = ui.add(
                egui::Slider::new(&mut seek_ms, seg_start..=seg_end).show_value(false),
            );
            if resp.changed() {
                app.seek_global(seek_ms);
            }
            ui.monospace(ui::format_ms_precise(app.player_position_ms));
        });

        // Start & End marker rows (responsive wrap when width < 420.0)
        render_marker_row(
            ui,
            app,
            MarkerTarget::Start,
            seg_start,
            seg_end,
            is_narrow,
        );
        render_marker_row(
            ui,
            app,
            MarkerTarget::End,
            seg_start,
            seg_end,
            is_narrow,
        );

        let at_left_edge = app.player_ui.clip_start_ms <= seg_start && seg_start > 0;
        let at_right_edge =
            app.player_ui.clip_end_ms >= seg_end && duration_ms > 0 && seg_end < duration_ms;
        if !is_fully_downloaded && (at_left_edge || at_right_edge) {
            ui.colored_label(
                egui::Color32::LIGHT_YELLOW,
                "Expand segment with -30s / +30s to widen bounds",
            );
        }
    });
}

fn render_marker_row(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    target: MarkerTarget,
    seg_start: u64,
    seg_end: u64,
    is_narrow: bool,
) {
    let (label, set_label, range_min, range_max, current_val) = match target {
        MarkerTarget::Start => (
            "Start:",
            "Set In [",
            seg_start,
            seg_end.saturating_sub(1),
            app.player_ui.clip_start_ms,
        ),
        MarkerTarget::End => (
            "End:  ",
            "Set Out ]",
            seg_start.saturating_add(1).min(seg_end),
            seg_end,
            app.player_ui.clip_end_ms,
        ),
    };

    let mut slider_val = current_val.clamp(range_min, range_max);
    let mut step_delta: Option<i32> = None;
    let mut set_in_out_clicked = false;
    let mut slider_changed = false;

    let draw_slider = |ui: &mut egui::Ui, slider_w: f32, val: &mut u64| -> bool {
        ui.label(label);
        ui.style_mut().spacing.slider_width = slider_w;
        let changed = ui
            .add(egui::Slider::new(val, range_min..=range_max).show_value(false))
            .changed();
        ui.monospace(ui::format_ms_precise(current_val));
        changed
    };

    let draw_buttons = |ui: &mut egui::Ui, step: &mut Option<i32>, set_clicked: &mut bool| {
        if ui.small_button("◀ Frame").clicked() {
            *step = Some(-1);
        }
        if ui.small_button("Frame ▶").clicked() {
            *step = Some(1);
        }
        if ui.small_button(set_label).clicked() {
            *set_clicked = true;
        }
    };

    if is_narrow {
        ui.horizontal(|ui| {
            let slider_w = (ui.available_width() - 140.0).max(80.0);
            slider_changed = draw_slider(ui, slider_w, &mut slider_val);
        });
        ui.horizontal_wrapped(|ui| {
            draw_buttons(ui, &mut step_delta, &mut set_in_out_clicked);
        });
    } else {
        ui.horizontal(|ui| {
            let slider_w = (ui.available_width() - 310.0).max(90.0);
            slider_changed = draw_slider(ui, slider_w, &mut slider_val);
            draw_buttons(ui, &mut step_delta, &mut set_in_out_clicked);
        });
    }

    if slider_changed {
        match target {
            MarkerTarget::Start => {
                app.player_ui.clip_start_ms = slider_val;
                if app.player_ui.clip_end_ms <= slider_val {
                    app.player_ui.clip_end_ms = (slider_val + 1).min(seg_end);
                }
            }
            MarkerTarget::End => {
                app.player_ui.clip_end_ms = slider_val;
                if app.player_ui.clip_start_ms >= slider_val {
                    app.player_ui.clip_start_ms = slider_val.saturating_sub(1).max(seg_start);
                }
            }
        }
    }

    if let Some(delta) = step_delta {
        app.step_marker_frame(target, current_val, delta);
    }

    if set_in_out_clicked {
        match target {
            MarkerTarget::Start => {
                app.player_ui
                    .set_in_at(app.player_position_ms, seg_start, seg_end);
            }
            MarkerTarget::End => {
                app.player_ui
                    .set_out_at(app.player_position_ms, seg_start, seg_end);
            }
        }
    }
}

fn render_clips_panel(
    ui: &mut egui::Ui,
    app: &mut TorrNReelApp,
    info_hash: &str,
    file_id: usize,
) {
    ui.heading("Clips & Export");
    ui.add_space(4.0);

    let start_ms = app.player_ui.clip_start_ms;
    let end_ms = app.player_ui.clip_end_ms;
    let has_valid_range = end_ms > start_ms;
    let clip_dur_ms = end_ms.saturating_sub(start_ms);

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label("Title:");
            ui.add(
                egui::TextEdit::singleline(&mut app.player_ui.clip_title)
                    .desired_width((ui.available_width() - 70.0).max(100.0))
                    .hint_text("Optional clip title"),
            );
        });

        ui.add_space(4.0);
        ui.monospace(format!(
            "{} – {} ({:.2} s)",
            ui::format_ms_precise(start_ms),
            ui::format_ms_precise(end_ms),
            clip_dur_ms as f64 / 1000.0
        ));

        let active_export_progress = app
            .player_ui
            .editing_clip_id
            .as_ref()
            .and_then(|id| app.exporting_clips.get(id).copied());

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(has_valid_range, egui::Button::new("Save Markers"))
                .clicked()
            {
                app.save_active_clip();
            }

            let export_busy = active_export_progress.is_some();
            if ui
                .add_enabled(has_valid_range && !export_busy, egui::Button::new("Export MP4"))
                .clicked()
            {
                app.export_active_clip();
            }

            if app.player_ui.editing_clip_id.is_some()
                && ui.button("New Clip").clicked()
            {
                app.player_ui.editing_clip_id = None;
                app.player_ui.clip_title.clear();
            }

            if ui.button("Open Folder").clicked() {
                let dir = app.store.clips_dir();
                if let Err(err) = std::fs::create_dir_all(&dir).and_then(|_| open_folder_in_file_manager(&dir)) {
                    app.banner_error = Some(format!("Failed to open export folder: {err}"));
                }
            }
        });

        if let Some(progress) = active_export_progress {
            ui.add_space(4.0);
            ui.add(
                egui::ProgressBar::new(progress.clamp(0.0, 1.0))
                    .text(format!("Exporting MP4: {:.0}%", progress * 100.0)),
            );
        }
    });

    ui.add_space(8.0);
    ui.strong("Saved Clips");
    ui.separator();

    let clips = app
        .active_video_state()
        .map(|v| v.clips.clone())
        .unwrap_or_default();

    if clips.is_empty() {
        ui.label("No saved clips yet. Set Start / End markers and click Save Markers or Export MP4.");
        return;
    }

    let mut action_jump: Option<ClipRecord> = None;
    let mut action_reveal: Option<PathBuf> = None;
    let mut action_delete: Option<String> = None;

    egui::ScrollArea::vertical()
        .id_salt("saved_clips_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for clip in &clips {
                let is_selected = app.player_ui.editing_clip_id.as_deref() == Some(clip.id.as_str());
                let export_prog = app.exporting_clips.get(&clip.id).copied();
                let dur_s = clip.end_ms.saturating_sub(clip.start_ms) as f64 / 1000.0;

                let frame = if is_selected {
                    egui::Frame::group(ui.style())
                        .stroke(egui::Stroke::new(1.5, egui::Color32::from_rgb(255, 165, 45)))
                } else {
                    egui::Frame::group(ui.style())
                };

                frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong(&clip.title);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Delete").clicked() {
                                action_delete = Some(clip.id.clone());
                            }
                            if ui.small_button("Jump").clicked() {
                                action_jump = Some(clip.clone());
                            }
                        });
                    });

                    ui.small(format!(
                        "{} – {} ({dur_s:.2} s)",
                        ui::format_ms_precise(clip.start_ms),
                        ui::format_ms_precise(clip.end_ms)
                    ));

                    if let Some(progress) = export_prog {
                        ui.add(
                            egui::ProgressBar::new(progress.clamp(0.0, 1.0))
                                .text(format!("Exporting: {:.0}%", progress * 100.0)),
                        );
                    } else if let Some(mp4_path) = &clip.exported_mp4_path {
                        ui.horizontal(|ui| {
                            if mp4_path.is_file() {
                                ui.colored_label(egui::Color32::LIGHT_GREEN, "Exported");
                                if ui.small_button("Reveal File").clicked() {
                                    action_reveal = Some(mp4_path.clone());
                                }
                            } else {
                                ui.colored_label(
                                    egui::Color32::YELLOW,
                                    "Exported file missing on disk",
                                );
                            }
                        });
                    } else {
                        ui.small("Not exported yet");
                    }
                });
                ui.add_space(4.0);
            }
        });

    if let Some(clip) = action_jump {
        app.open_saved_clip(info_hash, file_id, &clip);
    }
    if let Some(path) = action_reveal
        && let Err(err) = reveal_file_in_file_manager(&path)
    {
        app.banner_error = Some(format!("Failed to reveal file: {err}"));
    }
    if let Some(clip_id) = action_delete {
        app.delete_clip(&clip_id);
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
        MarkerTarget, PlayerUiState, PreviewAction, apply_preview_position, clamp_selection_range,
        ms_to_timeline_x, parse_timecode_ms, sanitize_clip_filename, timeline_x_to_ms,
    };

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
}
