use crate::chunk_cache;
use crate::clip_exporter::{self, ExportRequest};
use crate::clipboard;
use crate::media_player::{MediaPlayerHandle, PlayerCommand, PlayerEvent};
use crate::model::{
    ActiveDownloadTask, AppSettings, ClipRecord, DownloadKind, DownloadStatus, SegmentRecord,
    TorrentEntry, TorrentSource, TorrentState, VideoFileState, VideoProbe,
};
use crate::project_store::ProjectStore;
use crate::subtitle_index::{self, SubtitleCue};
use crate::torrent_engine::{ChunkDownloadRequest, EngineEvent, OpenedTorrent, TorrentEngine};
use crate::ui::{
    self, SettingsDraft,
    files_view::FilesUiState,
    library_view::LibraryUiState,
    player_view::{MarkerTarget, PlayerUiState, PreviewAction, apply_preview_position},
};
use chrono::Utc;
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use uuid::Uuid;

pub const FULL_DOWNLOAD_SEGMENT_ID: &str = "__full_video__";

/// Distinguishes background MP4 renders targeted at permanent export vs. clipboard cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportJobKind {
    Export,
    Clipboard,
}

/// Active background MP4 render state for a clip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExportJobState {
    pub kind: ExportJobKind,
    pub progress: f32,
    pub start_ms: u64,
    pub end_ms: u64,
    pub audio_stream_index: usize,
}

fn clip_matches_export_params(
    clip: &ClipRecord,
    expected_start_ms: u64,
    expected_end_ms: u64,
    expected_audio_stream_index: usize,
) -> bool {
    clip.start_ms == expected_start_ms
        && clip.end_ms == expected_end_ms
        && clip.audio_stream_index == expected_audio_stream_index
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExportFinishedEffect {
    None,
    PersistInMemory {
        clips: Vec<ClipRecord>,
        total_clip_count: usize,
    },
    CopiedToClipboardToast,
    CopiedToClipboardPersistInMemory {
        clips: Vec<ClipRecord>,
        total_clip_count: usize,
    },
    BannerError(String),
}

enum StateExportOutcome {
    NotApplied,
    Updated {
        clips: Vec<ClipRecord>,
        total_clip_count: usize,
        copied: bool,
    },
    BannerError(String),
}

#[allow(clippy::too_many_arguments)]
fn apply_export_to_state(
    state: &mut TorrentState,
    store: &ProjectStore,
    lang: crate::model::Language,
    kind: ExportJobKind,
    file_id: usize,
    clip_id: &str,
    expected_start_ms: u64,
    expected_end_ms: u64,
    expected_audio_stream_index: usize,
    output_path: PathBuf,
    copy_file_fn: impl FnOnce(&Path) -> Result<(), String>,
) -> StateExportOutcome {
    match kind {
        ExportJobKind::Export => {
            let Some(video) = state.videos.iter_mut().find(|v| v.file_id == file_id) else {
                return StateExportOutcome::NotApplied;
            };
            let Some(clip) = video.clips.iter_mut().find(|c| c.id == clip_id) else {
                return StateExportOutcome::NotApplied;
            };
            if !clip_matches_export_params(
                clip,
                expected_start_ms,
                expected_end_ms,
                expected_audio_stream_index,
            ) {
                return StateExportOutcome::NotApplied;
            }
            mark_clip_exported(clip, output_path);
            store.remove_clipboard_clip(clip_id);
            let clips = video.clips.clone();
            let total_clip_count = state.videos.iter().map(|v| v.clips.len()).sum();
            StateExportOutcome::Updated {
                clips,
                total_clip_count,
                copied: false,
            }
        }
        ExportJobKind::Clipboard => {
            let matches_clip = state
                .videos
                .iter()
                .find(|v| v.file_id == file_id)
                .and_then(|v| v.clips.iter().find(|c| c.id == clip_id))
                .is_some_and(|c| {
                    clip_matches_export_params(
                        c,
                        expected_start_ms,
                        expected_end_ms,
                        expected_audio_stream_index,
                    )
                });
            if !matches_clip {
                store.remove_clipboard_clip(clip_id);
                return StateExportOutcome::NotApplied;
            }
            if let Err(err) = copy_file_fn(&output_path) {
                return StateExportOutcome::BannerError(ui::i18n::clipboard_copy_failed(
                    lang, &err,
                ));
            }
            let Some(video) = state.videos.iter_mut().find(|v| v.file_id == file_id) else {
                return StateExportOutcome::NotApplied;
            };
            let Some(clip) = video.clips.iter_mut().find(|c| c.id == clip_id) else {
                return StateExportOutcome::NotApplied;
            };
            mark_clip_copied_to_clipboard(clip);
            let clips = video.clips.clone();
            let total_clip_count = state.videos.iter().map(|v| v.clips.len()).sum();
            StateExportOutcome::Updated {
                clips,
                total_clip_count,
                copied: true,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_export_finished(
    in_memory_state: Option<&mut TorrentState>,
    store: &ProjectStore,
    lang: crate::model::Language,
    kind: ExportJobKind,
    info_hash: &str,
    file_id: usize,
    clip_id: &str,
    expected_start_ms: u64,
    expected_end_ms: u64,
    expected_audio_stream_index: usize,
    output_path: PathBuf,
    copy_file_fn: impl FnOnce(&Path) -> Result<(), String>,
) -> ExportFinishedEffect {
    if let Some(state) = in_memory_state.filter(|s| s.info_hash.eq_ignore_ascii_case(info_hash)) {
        return match apply_export_to_state(
            state,
            store,
            lang,
            kind,
            file_id,
            clip_id,
            expected_start_ms,
            expected_end_ms,
            expected_audio_stream_index,
            output_path,
            copy_file_fn,
        ) {
            StateExportOutcome::NotApplied => ExportFinishedEffect::None,
            StateExportOutcome::BannerError(err) => ExportFinishedEffect::BannerError(err),
            StateExportOutcome::Updated {
                clips,
                total_clip_count,
                copied: false,
            } => ExportFinishedEffect::PersistInMemory {
                clips,
                total_clip_count,
            },
            StateExportOutcome::Updated {
                clips,
                total_clip_count,
                copied: true,
            } => ExportFinishedEffect::CopiedToClipboardPersistInMemory {
                clips,
                total_clip_count,
            },
        };
    }

    let Ok(mut disk_state) = store.load_torrent_state(info_hash) else {
        return ExportFinishedEffect::None;
    };
    match apply_export_to_state(
        &mut disk_state,
        store,
        lang,
        kind,
        file_id,
        clip_id,
        expected_start_ms,
        expected_end_ms,
        expected_audio_stream_index,
        output_path,
        copy_file_fn,
    ) {
        StateExportOutcome::NotApplied => ExportFinishedEffect::None,
        StateExportOutcome::BannerError(err) => ExportFinishedEffect::BannerError(err),
        StateExportOutcome::Updated { copied, .. } => {
            let _ = store.save_torrent_state(&disk_state);
            if copied {
                ExportFinishedEffect::CopiedToClipboardToast
            } else {
                ExportFinishedEffect::None
            }
        }
    }
}

fn process_preview_position(player_ui: &mut PlayerUiState, pos_ms: u64) -> PreviewAction {
    if player_ui.awaiting_preview_seek {
        if pos_ms < player_ui.clip_end_ms {
            player_ui.awaiting_preview_seek = false;
        } else {
            return PreviewAction::None;
        }
    }
    apply_preview_position(
        player_ui.preview_playing,
        player_ui.preview_loop,
        pos_ms,
        player_ui.clip_start_ms,
        player_ui.clip_end_ms,
    )
}

fn handle_preview_playback_state_changed(player_ui: &mut PlayerUiState, playing: bool) {
    if !playing && !player_ui.awaiting_preview_seek {
        player_ui.preview_playing = false;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClipboardCopyPlan {
    CopyExisting(PathBuf),
    EncodeToCache(PathBuf),
}

/// Updates a clip's editable fields, preserving `exported_mp4_path` as outdated if parameters changed.
fn update_clip_record_fields(
    clip: &mut ClipRecord,
    title: String,
    start_ms: u64,
    end_ms: u64,
    audio_stream_index: usize,
) -> bool {
    let params_changed = clip.start_ms != start_ms
        || clip.end_ms != end_ms
        || clip.audio_stream_index != audio_stream_index;
    clip.title = title;
    clip.start_ms = start_ms;
    clip.end_ms = end_ms;
    clip.audio_stream_index = audio_stream_index;
    if params_changed {
        clip.export_outdated = clip.exported_mp4_path.is_some();
        clip.copied_to_clipboard = false;
    }
    clip.updated_at = Utc::now();
    params_changed
}

/// Records a completed permanent MP4 export and clears outdated/clipboard-cache flags.
fn mark_clip_exported(clip: &mut ClipRecord, output_path: PathBuf) {
    clip.exported_mp4_path = Some(output_path);
    clip.export_outdated = false;
    clip.copied_to_clipboard = false;
    clip.updated_at = Utc::now();
}

/// Records that a clip now has an up-to-date MP4 rendered in the clipboard cache.
fn mark_clip_copied_to_clipboard(clip: &mut ClipRecord) {
    clip.copied_to_clipboard = true;
    clip.updated_at = Utc::now();
}

/// Resolves whether a clipboard copy can reuse an existing MP4 or needs a background render.
fn plan_clipboard_copy(
    clip: &ClipRecord,
    clipboard_cache_path: PathBuf,
    file_exists: impl Fn(&Path) -> bool,
) -> ClipboardCopyPlan {
    if !clip.export_outdated
        && let Some(exported) = &clip.exported_mp4_path
        && file_exists(exported)
    {
        return ClipboardCopyPlan::CopyExisting(exported.clone());
    }
    if clip.copied_to_clipboard && file_exists(&clipboard_cache_path) {
        return ClipboardCopyPlan::CopyExisting(clipboard_cache_path);
    }
    ClipboardCopyPlan::EncodeToCache(clipboard_cache_path)
}

/// Top-level 3-screen navigation enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Library,
    Files,
    Player,
}

/// Computes the initial screen after opening a torrent based on its video count.
///
/// Torrents with exactly 1 video file skip Level 2 (`Files`) and go straight to `Player`.
pub fn initial_screen_for_video_count(video_count: usize) -> Screen {
    if video_count == 1 {
        Screen::Player
    } else {
        Screen::Files
    }
}

/// Computes the destination screen when clicking `← Back` from `Screen::Player`.
pub fn back_screen_from_player(video_count: usize) -> Screen {
    if video_count >= 2 {
        Screen::Files
    } else {
        Screen::Library
    }
}

/// Determines whether a newly finished segment should auto-open in the player.
///
/// Returns `true` only when no segment is currently active in the player, or when the
/// task was explicitly requested with `open_when_ready = true` and the user has not
/// manually switched to another segment while waiting.
pub fn should_auto_open_segment(
    active_segment_id: Option<&str>,
    open_when_ready: bool,
    user_switched_manually: bool,
) -> bool {
    active_segment_id.is_none() || (open_when_ready && !user_switched_manually)
}

/// Determines whether a completed chunk task should auto-open in the player.
///
/// Superseded single-open tasks (where a newer `pending_single_open_task` replaced
/// `task_id`) are prevented from hijacking the player ahead of the latest click.
pub fn should_auto_open_completed_task(
    active_segment_id: Option<&str>,
    open_when_ready: bool,
    is_pending_single_open: bool,
    user_switched_manually: bool,
) -> bool {
    should_auto_open_segment(
        active_segment_id,
        open_when_ready && is_pending_single_open,
        user_switched_manually,
    )
}

/// Action plan for opening a saved clip in the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedClipOpenPlan {
    SeekFull,
    SwitchToFull,
    SeekCurrentSegment,
    SwitchToSegment(SegmentRecord),
    FetchRange { start_ms: u64, end_ms: u64 },
}

/// Computes how [`TorrNReelApp::open_saved_clip`] should load or fetch a saved clip.
///
/// Reuses an existing segment only when it covers the full `[clip.start_ms, clip.end_ms]`
/// range (or when the full video is downloaded).
pub fn plan_saved_clip_open(
    v_state: &VideoFileState,
    active_segment_id: Option<&str>,
    clip: &ClipRecord,
    segment_exists: impl Fn(&SegmentRecord) -> bool,
) -> SavedClipOpenPlan {
    if v_state.is_fully_downloaded {
        return if active_segment_id == Some(FULL_DOWNLOAD_SEGMENT_ID) {
            SavedClipOpenPlan::SeekFull
        } else {
            SavedClipOpenPlan::SwitchToFull
        };
    }

    if let Some(seg) = v_state.segments.iter().find(|s| {
        s.start_ms <= clip.start_ms && clip.end_ms <= s.end_ms && segment_exists(s)
    }) {
        if active_segment_id == Some(seg.id.as_str()) {
            SavedClipOpenPlan::SeekCurrentSegment
        } else {
            SavedClipOpenPlan::SwitchToSegment(seg.clone())
        }
    } else {
        SavedClipOpenPlan::FetchRange {
            start_ms: clip.start_ms,
            end_ms: clip.end_ms,
        }
    }
}

/// Selected subtitle source for a video file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleSource {
    External(usize),
    Embedded(usize),
}

/// Returns the effective selected subtitle source for `video` (external file takes precedence).
pub fn selected_subtitle_source(video: &VideoFileState) -> Option<SubtitleSource> {
    if let Some(id) = video.selected_subtitle_file_id {
        Some(SubtitleSource::External(id))
    } else {
        video
            .selected_embedded_subtitle_index
            .map(SubtitleSource::Embedded)
    }
}

/// Returns `true` only when an async subtitle load still matches the active torrent, video, selection, and generation.
#[allow(clippy::too_many_arguments)]
pub fn should_apply_loaded_subtitles(
    opened_info_hash: Option<&str>,
    active_video_id: Option<usize>,
    selected_subtitle_source: Option<SubtitleSource>,
    expected_seq: u64,
    loaded_info_hash: &str,
    loaded_file_id: usize,
    loaded_subtitle_source: SubtitleSource,
    loaded_seq: u64,
) -> bool {
    opened_info_hash == Some(loaded_info_hash)
        && active_video_id == Some(loaded_file_id)
        && selected_subtitle_source == Some(loaded_subtitle_source)
        && expected_seq == loaded_seq
}

/// Returns `true` if a newly probed video without external subtitles should default to `Embedded(0)`.
pub fn should_auto_select_embedded_subtitle(
    video: &VideoFileState,
    has_external_subtitles: bool,
    probe: &VideoProbe,
) -> bool {
    !has_external_subtitles
        && !probe.embedded_subtitle_tracks.is_empty()
        && video.selected_subtitle_file_id.is_none()
        && video.selected_embedded_subtitle_index.is_none()
}

/// Action mode for quick-cutting clip markers from a subtitle cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueCutMode {
    SetIn,
    SetOut,
    WholeClip,
}

/// Deferred subtitle-cue marker action awaiting a chunk/segment load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingCueAction {
    pub mode: CueCutMode,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Returns `true` when `[seg_start, seg_end]` already covers the boundary(ies) needed by `action`.
pub fn active_segment_covers_cue_action(
    action: PendingCueAction,
    seg_start: u64,
    seg_end: u64,
) -> bool {
    if seg_end <= seg_start {
        return false;
    }
    match action.mode {
        CueCutMode::SetIn => seg_start <= action.start_ms && action.start_ms <= seg_end,
        CueCutMode::SetOut => seg_start <= action.end_ms && action.end_ms <= seg_end,
        CueCutMode::WholeClip => seg_start <= action.start_ms && action.end_ms <= seg_end,
    }
}

/// Applies a [`PendingCueAction`] onto `player_ui` markers within `[seg_start, seg_end]`,
/// returning the playhead seek timestamp in milliseconds when applied.
pub fn apply_pending_cue_to_ui(
    player_ui: &mut PlayerUiState,
    action: PendingCueAction,
    seg_start: u64,
    seg_end: u64,
) -> Option<u64> {
    if seg_end <= seg_start {
        return None;
    }
    match action.mode {
        CueCutMode::SetIn => {
            player_ui.set_in_at(action.start_ms, seg_start, seg_end);
            Some(player_ui.clip_start_ms)
        }
        CueCutMode::SetOut => {
            player_ui.set_out_at(action.end_ms, seg_start, seg_end);
            Some(player_ui.clip_end_ms)
        }
        CueCutMode::WholeClip => {
            let s = action.start_ms.clamp(seg_start, seg_end.saturating_sub(1));
            let e = action.end_ms.clamp(s.saturating_add(1), seg_end);
            player_ui.clip_start_ms = s;
            player_ui.clip_end_ms = e;
            Some(s)
        }
    }
}

/// Returns `true` if `active_downloads` already has a chunk download for `(info_hash, file_id)`
/// covering `[start_ms, end_ms]` with compatible auto-open semantics.
pub fn has_covering_active_chunk(
    active_downloads: &[ActiveDownloadTask],
    info_hash: &str,
    file_id: usize,
    start_ms: u64,
    end_ms: u64,
    open_when_ready: bool,
) -> bool {
    active_downloads.iter().any(|task| {
        task.info_hash == info_hash
            && task.file_id == file_id
            && match task.kind {
                DownloadKind::Chunk {
                    start_ms: active_s,
                    end_ms: active_e,
                    open_when_ready: active_open,
                } => {
                    active_s <= start_ms
                        && end_ms <= active_e
                        && (!open_when_ready || active_open)
                }
                DownloadKind::FullVideo => false,
            }
    })
}

enum AppAsyncEvent {
    TorrentOpened {
        opened: OpenedTorrent,
        state: TorrentState,
        library: Vec<TorrentEntry>,
        cache_bytes: HashMap<String, u64>,
    },
    TorrentRemoved {
        library: Vec<TorrentEntry>,
        cache_bytes: HashMap<String, u64>,
    },
    TorrentClosed {
        info_hash: String,
    },
    VideoProbed {
        info_hash: String,
        file_id: usize,
        probe: VideoProbe,
    },
    ProbeFailed {
        info_hash: String,
        file_id: usize,
        error: String,
    },
    SubtitlesLoaded {
        info_hash: String,
        file_id: usize,
        source: SubtitleSource,
        cues: Vec<SubtitleCue>,
        segments_missing_subtitles: bool,
        seq: u64,
    },
    ExportProgress {
        clip_id: String,
        progress: f32,
    },
    ExportFinished {
        kind: ExportJobKind,
        info_hash: String,
        file_id: usize,
        clip_id: String,
        expected_start_ms: u64,
        expected_end_ms: u64,
        expected_audio_stream_index: usize,
        result: Result<PathBuf, String>,
    },
    FullDownloadError {
        task_id: String,
        error: String,
    },
    Error(String),
}

pub struct TorrNReelApp {
    pub rt: tokio::runtime::Handle,
    pub egui_ctx: egui::Context,
    pub store: Arc<ProjectStore>,
    pub engine: Arc<TorrentEngine>,
    pub screen: Screen,
    pub library: Vec<TorrentEntry>,
    pub cache_bytes_by_hash: HashMap<String, u64>,
    pub magnet_input: String,
    pub library_ui: LibraryUiState,
    pub files_ui: FilesUiState,
    pub opening_torrent: Option<String>,
    pub opened_torrent: Option<OpenedTorrent>,
    pub torrent_state: Option<TorrentState>,
    pub active_video_id: Option<usize>,
    pub active_segment_id: Option<String>,
    pub user_switched_manually: bool,
    pub pending_single_open_task: Option<String>,
    pub active_downloads: Vec<ActiveDownloadTask>,
    pub player: MediaPlayerHandle,
    pub texture: Option<egui::TextureHandle>,
    pub player_playing: bool,
    pub player_position_ms: u64,
    pub player_volume: f32,
    pub player_audio_track: usize,
    pub active_subtitles: Vec<SubtitleCue>,
    pub active_subtitle_source: Option<SubtitleSource>,
    pub loading_subtitle_source: Option<SubtitleSource>,
    pub subtitle_load_seq: u64,
    pub active_segments_missing_subtitles: bool,
    pub probing_video_id: Option<usize>,
    pub probe_error: Option<String>,
    pub player_ui: PlayerUiState,
    pub pending_open_target_ms: Option<(String, u64)>,
    pub pending_cue_action: Option<PendingCueAction>,
    pub pending_segment_deletes: Vec<PathBuf>,
    pub exporting_clips: HashMap<String, ExportJobState>,
    pub clipboard_toast: Option<(String, Instant)>,
    pub banner_error: Option<String>,
    pub settings_open: bool,
    pub settings: AppSettings,
    pub settings_draft: SettingsDraft,
    engine_rx: UnboundedReceiver<EngineEvent>,
    ui_tx: UnboundedSender<AppAsyncEvent>,
    ui_rx: UnboundedReceiver<AppAsyncEvent>,
    closing_torrents: HashMap<String, tokio::sync::watch::Receiver<bool>>,
}

impl TorrNReelApp {
    /// Creates the application state, wires repaint callbacks, and spawns the media player worker.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        rt: tokio::runtime::Handle,
        store: Arc<ProjectStore>,
        engine: Arc<TorrentEngine>,
    ) -> Self {
        let egui_ctx = cc.egui_ctx.clone();
        let repaint_ctx = egui_ctx.clone();
        let repaint_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            repaint_ctx.request_repaint();
        });
        engine.set_repaint_callback(Arc::clone(&repaint_cb));
        let player = MediaPlayerHandle::spawn(repaint_cb);

        let engine_rx = engine.subscribe_events();
        let (ui_tx, ui_rx) = unbounded_channel();

        let library = store.load_library().unwrap_or_default();
        let cache_bytes_by_hash = compute_library_cache_sizes(&store, &library);
        let settings = store.settings().unwrap_or_default();
        ui::theme::apply(&egui_ctx, settings.font_source);
        let settings_draft = SettingsDraft::from(&settings);

        Self {
            rt,
            egui_ctx,
            store,
            engine,
            screen: Screen::Library,
            library,
            cache_bytes_by_hash,
            magnet_input: String::new(),
            library_ui: LibraryUiState::default(),
            files_ui: FilesUiState::default(),
            opening_torrent: None,
            opened_torrent: None,
            torrent_state: None,
            active_video_id: None,
            active_segment_id: None,
            user_switched_manually: false,
            pending_single_open_task: None,
            active_downloads: Vec::new(),
            player,
            texture: None,
            player_playing: false,
            player_position_ms: 0,
            player_volume: 1.0,
            player_audio_track: 0,
            active_subtitles: Vec::new(),
            active_subtitle_source: None,
            loading_subtitle_source: None,
            subtitle_load_seq: 0,
            active_segments_missing_subtitles: false,
            probing_video_id: None,
            probe_error: None,
            player_ui: PlayerUiState::default(),
            pending_open_target_ms: None,
            pending_cue_action: None,
            pending_segment_deletes: Vec::new(),
            exporting_clips: HashMap::new(),
            clipboard_toast: None,
            banner_error: None,
            settings_open: false,
            settings,
            settings_draft,
            engine_rx,
            ui_tx,
            ui_rx,
            closing_torrents: HashMap::new(),
        }
    }

    /// Returns the currently active video's persisted state, if any.
    pub fn active_video_state(&self) -> Option<&VideoFileState> {
        let video_id = self.active_video_id?;
        self.torrent_state
            .as_ref()?
            .videos
            .iter()
            .find(|v| v.file_id == video_id)
    }

    /// Returns a mutable reference to the currently active video's persisted state, if any.
    pub fn active_video_state_mut(&mut self) -> Option<&mut VideoFileState> {
        let video_id = self.active_video_id?;
        self.torrent_state
            .as_mut()?
            .videos
            .iter_mut()
            .find(|v| v.file_id == video_id)
    }

    /// Opens the Settings modal seeded with current settings.
    pub fn open_settings_modal(&mut self) {
        self.settings_draft = SettingsDraft::from(&self.settings);
        self.settings_open = true;
    }

    /// Persists the Settings modal draft to `ProjectStore`.
    pub fn save_settings_from_draft(&mut self) {
        let updated = self.settings_draft.to_app_settings();
        let font_changed = updated.font_source != self.settings.font_source;
        match self.store.update_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
                if font_changed {
                    ui::theme::apply_fonts(&self.egui_ctx, self.settings.font_source);
                }
            }
            Err(err) => {
                self.banner_error = Some(ui::i18n::save_settings_failed(
                    self.settings.language,
                    &err.to_string(),
                ));
            }
        }
    }

    /// Opens a `magnet:` URI asynchronously via `TorrentEngine`.
    pub fn open_magnet_uri(&mut self, uri: String) {
        if self.opening_torrent.is_some() {
            return;
        }
        let trimmed = uri.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.banner_error = None;
        self.opening_torrent =
            Some(ui::i18n::tr(self.settings.language).resolving_magnet.to_string());
        self.spawn_open_source(TorrentSource::Magnet { uri: trimmed });
    }

    /// Opens a `.torrent` file asynchronously via `TorrentEngine`.
    pub fn open_torrent_file(&mut self, path: PathBuf) {
        if self.opening_torrent.is_some() {
            return;
        }
        self.banner_error = None;
        let display = path.display().to_string();
        self.opening_torrent = Some(ui::i18n::opening_target(self.settings.language, &display));
        self.spawn_open_source(TorrentSource::TorrentFile {
            original_path: path.clone(),
            stored_path: path,
        });
    }

    /// Re-opens an existing entry from the Library view.
    pub fn open_library_entry(&mut self, entry: &TorrentEntry) {
        if self.opening_torrent.is_some() {
            return;
        }
        self.banner_error = None;
        self.opening_torrent = Some(ui::i18n::opening_target(
            self.settings.language,
            &entry.name,
        ));
        self.spawn_open_source(entry.source.clone());
    }

    fn spawn_open_source(&self, source: TorrentSource) {
        let engine = Arc::clone(&self.engine);
        let store = Arc::clone(&self.store);
        let ui_tx = self.ui_tx.clone();
        let repaint = self.repaint_trigger();
        let pending_closes: Vec<tokio::sync::watch::Receiver<bool>> =
            self.closing_torrents.values().cloned().collect();

        self.rt.spawn(async move {
            await_pending_closes(pending_closes).await;
            let open_res = match &source {
                TorrentSource::Magnet { uri } => engine.open_magnet(uri).await,
                TorrentSource::TorrentFile {
                    original_path,
                    stored_path,
                } => {
                    let target = if stored_path.is_file() {
                        stored_path.as_path()
                    } else {
                        original_path.as_path()
                    };
                    engine.open_torrent_file(target).await
                }
            };

            let opened = match open_res {
                Ok(opened) => opened,
                Err(err) => {
                    let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                        "Failed to open torrent: {err:#}"
                    )));
                    repaint();
                    return;
                }
            };

            let store_res = tokio::task::spawn_blocking({
                let store = Arc::clone(&store);
                let opened = opened.clone();
                move || sync_opened_torrent_to_store(&store, &opened)
            })
            .await;

            match store_res {
                Ok(Ok((state, library, cache_bytes))) => {
                    let _ = ui_tx.send(AppAsyncEvent::TorrentOpened {
                        opened,
                        state,
                        library,
                        cache_bytes,
                    });
                }
                Ok(Err(err)) => {
                    let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                        "Failed to load torrent state: {err:#}"
                    )));
                }
                Err(err) => {
                    let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                        "Torrent state task panicked: {err}"
                    )));
                }
            }
            repaint();
        });
    }

    /// Removes a torrent entry from the library (and optionally deletes its disk cache).
    pub fn remove_library_entry(&mut self, info_hash: &str, delete_cache: bool) {
        let store = Arc::clone(&self.store);
        let engine = Arc::clone(&self.engine);
        let ui_tx = self.ui_tx.clone();
        let hash = info_hash.trim().to_ascii_lowercase();
        let repaint = self.repaint_trigger();
        let pending_closes: Vec<tokio::sync::watch::Receiver<bool>> = self
            .closing_torrents
            .get(&hash)
            .cloned()
            .into_iter()
            .collect();

        let _ = self.player.send(PlayerCommand::Unload);

        self.rt.spawn(async move {
            await_pending_closes(pending_closes).await;
            let _ = engine.remove_torrent_from_session(&hash).await;
            let res = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
                store.remove_torrent(&hash, delete_cache)?;
                let library = store.load_library()?;
                let cache_bytes = compute_library_cache_sizes(&store, &library);
                Ok((library, cache_bytes))
            })
            .await;

            match res {
                Ok(Ok((library, cache_bytes))) => {
                    let _ = ui_tx.send(AppAsyncEvent::TorrentRemoved {
                        library,
                        cache_bytes,
                    });
                }
                Ok(Err(err)) => {
                    let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                        "Failed to remove torrent: {err:#}"
                    )));
                }
                Err(err) => {
                    let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                        "Remove torrent task panicked: {err}"
                    )));
                }
            }
            repaint();
        });
    }

    /// Returns from Level 2 (`Files`) or single-video Level 3 (`Player`) to `Screen::Library`.
    pub fn back_to_library(&mut self) {
        let _ = self.player.send(PlayerCommand::Unload);
        if let Some(opened) = self.opened_torrent.take() {
            let hash = opened.info_hash;
            self.active_downloads.retain(|t| t.info_hash != hash);
            self.spawn_close_torrent(hash);
        }
        self.torrent_state = None;
        self.active_video_id = None;
        self.active_segment_id = None;
        self.user_switched_manually = false;
        self.pending_single_open_task = None;
        self.pending_open_target_ms = None;
        self.pending_cue_action = None;
        self.active_subtitles.clear();
        self.active_subtitle_source = None;
        self.loading_subtitle_source = None;
        self.subtitle_load_seq = self.subtitle_load_seq.wrapping_add(1);
        self.active_segments_missing_subtitles = false;
        self.probing_video_id = None;
        self.probe_error = None;
        self.player_ui.reset_for_video();
        self.files_ui = FilesUiState::default();
        self.texture = None;
        self.player_playing = false;
        self.player_position_ms = 0;
        self.clipboard_toast = None;
        self.cleanup_pending_deletes();

        if let Ok(library) = self.store.load_library() {
            self.cache_bytes_by_hash = compute_library_cache_sizes(&self.store, &library);
            self.library = library;
        }
        self.screen = Screen::Library;
    }

    /// Navigates backward from `Screen::Player` using `back_screen_from_player`.
    pub fn back_from_player(&mut self) {
        let video_count = self
            .opened_torrent
            .as_ref()
            .map_or(0, |t| t.video_files().len());
        match back_screen_from_player(video_count) {
            Screen::Files => {
                let _ = self.player.send(PlayerCommand::Unload);
                self.player_playing = false;
                if let (Some(opened), Some(file_id)) = (&self.opened_torrent, self.active_video_id)
                {
                    self.engine
                        .set_currently_open_segment(&opened.info_hash, file_id, None);
                }
                self.active_video_id = None;
                self.active_segment_id = None;
                self.pending_single_open_task = None;
                self.pending_open_target_ms = None;
                self.pending_cue_action = None;
                self.active_subtitles.clear();
                self.active_subtitle_source = None;
                self.loading_subtitle_source = None;
                self.subtitle_load_seq = self.subtitle_load_seq.wrapping_add(1);
                self.active_segments_missing_subtitles = false;
                self.probing_video_id = None;
                self.probe_error = None;
                self.player_ui.reset_for_video();
                self.texture = None;
                self.clipboard_toast = None;
                self.cleanup_pending_deletes();
                self.screen = Screen::Files;
            }
            Screen::Library | Screen::Player => {
                self.back_to_library();
            }
        }
    }

    /// Selects a video file and opens Level 3 (`Screen::Player`), triggering probe & subtitle load as needed.
    pub fn open_video_in_player(&mut self, file_id: usize) {
        let Some(opened) = self.opened_torrent.clone() else {
            return;
        };

        self.active_video_id = Some(file_id);
        self.active_segment_id = None;
        self.user_switched_manually = false;
        self.pending_single_open_task = None;
        self.pending_open_target_ms = None;
        self.pending_cue_action = None;
        self.texture = None;
        self.player_playing = false;
        self.player_position_ms = 0;
        self.player_audio_track = 0;
        self.active_subtitles.clear();
        self.active_subtitle_source = None;
        self.loading_subtitle_source = None;
        self.subtitle_load_seq = self.subtitle_load_seq.wrapping_add(1);
        self.active_segments_missing_subtitles = false;
        self.probe_error = None;
        self.player_ui.reset_for_video();
        self.clipboard_toast = None;
        self.screen = Screen::Player;

        let _ = self.player.send(PlayerCommand::SetAudioTrack(0));
        let _ = self
            .player
            .send(PlayerCommand::SetVolume(self.player_volume));

        let (need_probe, sub_source, fps, duration_ms, existing_local, local_full_missing) = {
            let v_state = self
                .torrent_state
                .as_ref()
                .and_then(|s| s.videos.iter().find(|v| v.file_id == file_id));
            let need_probe = v_state.is_none_or(|v| {
                v.probe
                    .as_ref()
                    .is_none_or(|p| !p.subtitle_tracks_probed)
            });
            let fps = v_state
                .and_then(|v| v.probe.as_ref())
                .map_or(0.0, |p| p.fps);
            let duration_ms = v_state
                .and_then(|v| v.probe.as_ref())
                .map_or(0, |p| p.duration_ms);
            let sub_source = v_state.and_then(selected_subtitle_source);
            let was_fully_downloaded = v_state.is_some_and(|v| v.is_fully_downloaded);

            let local_full = self
                .engine
                .local_file_path(&opened.info_hash, file_id)
                .map(|p| (FULL_DOWNLOAD_SEGMENT_ID.to_string(), p, 0u64, duration_ms));
            let local_full_missing = was_fully_downloaded && local_full.is_none();
            let first_segment = v_state.and_then(|v| {
                let seg_dir = self.store.segments_dir(&opened.info_hash);
                v.segments.iter().find_map(|seg| {
                    let path = seg_dir.join(&seg.file_name);
                    path.is_file()
                        .then(|| (seg.id.clone(), path, seg.start_ms, seg.end_ms))
                })
            });

            (
                need_probe,
                sub_source,
                fps,
                duration_ms,
                local_full.or(first_segment),
                local_full_missing,
            )
        };
        if local_full_missing {
            self.reload_opened_torrent_state(&opened.info_hash);
        }

        if let Some((seg_id, path, start_ms, end_ms)) = existing_local {
            let track_seg_id = (seg_id != FULL_DOWNLOAD_SEGMENT_ID).then(|| seg_id.clone());
            self.engine
                .set_currently_open_segment(&opened.info_hash, file_id, track_seg_id);
            if seg_id == FULL_DOWNLOAD_SEGMENT_ID {
                if duration_ms > 0 {
                    self.player_ui
                        .init_markers_if_unset(0, 30_000.min(duration_ms));
                }
            } else {
                self.player_ui.init_markers_if_unset(start_ms, end_ms);
            }
            self.active_segment_id = Some(seg_id);
            let _ = self.player.send(PlayerCommand::LoadSegment {
                path,
                segment_start_ms: start_ms,
                fps,
                initial_global_ms: Some(start_ms),
                auto_play: false,
            });
        } else {
            self.engine
                .set_currently_open_segment(&opened.info_hash, file_id, None);
        }

        if need_probe {
            self.spawn_probe_video(opened.info_hash.clone(), file_id);
        }
        match sub_source {
            Some(SubtitleSource::External(sub_id)) => {
                self.spawn_load_subtitles(opened.info_hash, file_id, sub_id);
            }
            Some(SubtitleSource::Embedded(ord)) => {
                self.spawn_load_embedded_subtitles(opened.info_hash, file_id, ord);
            }
            None => {}
        }
    }

    /// Retries probing video metadata for the currently open video.
    pub fn retry_probe_active_video(&mut self) {
        if self.probing_video_id.is_some() {
            return;
        }
        let (Some(opened), Some(file_id)) = (&self.opened_torrent, self.active_video_id) else {
            return;
        };
        self.probe_error = None;
        self.banner_error = None;
        let hash = opened.info_hash.clone();
        self.spawn_probe_video(hash, file_id);
    }

    fn spawn_probe_video(&mut self, info_hash: String, file_id: usize) {
        self.probing_video_id = Some(file_id);
        self.probe_error = None;
        let engine = Arc::clone(&self.engine);
        let ui_tx = self.ui_tx.clone();
        let repaint = self.repaint_trigger();

        self.rt.spawn(async move {
            match engine.probe_video_file(&info_hash, file_id).await {
                Ok(probe) => {
                    let _ = ui_tx.send(AppAsyncEvent::VideoProbed {
                        info_hash,
                        file_id,
                        probe,
                    });
                }
                Err(err) => {
                    let _ = ui_tx.send(AppAsyncEvent::ProbeFailed {
                        info_hash,
                        file_id,
                        error: format!("Failed to probe video metadata: {err:#}"),
                    });
                }
            }
            repaint();
        });
    }

    fn spawn_load_subtitles(
        &mut self,
        info_hash: String,
        file_id: usize,
        subtitle_file_id: usize,
    ) {
        let source = SubtitleSource::External(subtitle_file_id);
        self.loading_subtitle_source = Some(source);
        self.subtitle_load_seq = self.subtitle_load_seq.wrapping_add(1);
        let seq = self.subtitle_load_seq;
        let engine = Arc::clone(&self.engine);
        let ui_tx = self.ui_tx.clone();
        let repaint = self.repaint_trigger();
        let ext = self
            .opened_torrent
            .as_ref()
            .and_then(|t| t.files.iter().find(|f| f.file_id == subtitle_file_id))
            .and_then(|f| f.relative_path.extension())
            .and_then(|e| e.to_str())
            .unwrap_or("srt")
            .to_string();

        self.rt.spawn(async move {
            match engine.read_subtitle_bytes(&info_hash, subtitle_file_id).await {
                Ok(bytes) => {
                    let cues = subtitle_index::parse_subtitles(&bytes, &ext);
                    let _ = ui_tx.send(AppAsyncEvent::SubtitlesLoaded {
                        info_hash,
                        file_id,
                        source,
                        cues,
                        segments_missing_subtitles: false,
                        seq,
                    });
                }
                Err(err) => {
                    let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                        "Failed to load subtitle file: {err:#}"
                    )));
                }
            }
            repaint();
        });
    }

    fn spawn_load_embedded_subtitles(
        &mut self,
        info_hash: String,
        file_id: usize,
        track_ordinal: usize,
    ) {
        let source = SubtitleSource::Embedded(track_ordinal);
        let extract_inputs: Vec<(PathBuf, u64)> = if let Some(full_path) =
            self.engine.local_file_path(&info_hash, file_id)
        {
            vec![(full_path, 0)]
        } else {
            let seg_dir = self.store.segments_dir(&info_hash);
            self.torrent_state
                .as_ref()
                .filter(|s| s.info_hash.eq_ignore_ascii_case(&info_hash))
                .and_then(|s| s.videos.iter().find(|v| v.file_id == file_id))
                .map(|v| {
                    v.segments
                        .iter()
                        .filter_map(|seg| {
                            let path = seg_dir.join(&seg.file_name);
                            path.is_file().then_some((path, seg.start_ms))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };

        if extract_inputs.is_empty() {
            self.loading_subtitle_source = None;
            self.active_subtitle_source = Some(source);
            self.active_subtitles.clear();
            self.active_segments_missing_subtitles = false;
            return;
        }

        self.subtitle_load_seq = self.subtitle_load_seq.wrapping_add(1);
        let seq = self.subtitle_load_seq;
        self.loading_subtitle_source = Some(source);
        let ui_tx = self.ui_tx.clone();
        let repaint = self.repaint_trigger();

        self.rt.spawn(async move {
            let (cues, segments_missing_subtitles) = tokio::task::spawn_blocking(move || -> (Vec<SubtitleCue>, bool) {
                let mut all_cues = Vec::new();
                let mut any_missing = false;
                for (path, seg_start_ms) in extract_inputs {
                    match chunk_cache::extract_embedded_subtitles_with_status(
                        &path,
                        seg_start_ms,
                        track_ordinal,
                    ) {
                        Ok(res) => {
                            if res.segment_missing_subtitles {
                                any_missing = true;
                            }
                            all_cues.extend(res.cues);
                        }
                        Err(err) => {
                            tracing::warn!(
                                path = %path.display(),
                                track_ordinal,
                                err = %err,
                                "failed to extract embedded subtitles from downloaded block"
                            );
                        }
                    }
                }
                (subtitle_index::merge_subtitle_cues(all_cues), any_missing)
            })
            .await
            .unwrap_or_default();

            let _ = ui_tx.send(AppAsyncEvent::SubtitlesLoaded {
                info_hash,
                file_id,
                source,
                cues,
                segments_missing_subtitles,
                seq,
            });
            repaint();
        });
    }

    /// Re-fetches downloaded segments for the active video so older cached blocks include subtitle streams.
    pub fn refresh_segments_for_embedded_subtitles(&mut self) {
        let Some(v) = self.active_video_state().cloned() else {
            return;
        };
        if v.is_fully_downloaded || v.segments.is_empty() {
            return;
        }
        for seg in v.segments {
            let label = format!(
                "{}–{} (refresh subs)",
                ui::format_ms(seg.start_ms),
                ui::format_ms(seg.end_ms)
            );
            self.spawn_chunk_download_for_active_video(
                seg.start_ms,
                seg.end_ms,
                false,
                None,
                label,
            );
        }
    }

    fn refresh_embedded_subtitles_if_active(&mut self, info_hash: &str, file_id: usize) {
        if self
            .opened_torrent
            .as_ref()
            .is_some_and(|t| t.info_hash == info_hash)
            && self.active_video_id == Some(file_id)
            && let Some(SubtitleSource::Embedded(ord)) =
                self.active_video_state().and_then(selected_subtitle_source)
        {
            self.spawn_load_embedded_subtitles(info_hash.to_string(), file_id, ord);
        }
    }

    /// Starts full video download for `file_id` and tracks it in `active_downloads`.
    pub fn start_full_download(&mut self, info_hash: &str, file_id: usize) {
        let task_id = TorrentEngine::full_download_task_id(info_hash, file_id);
        if self.active_downloads.iter().any(|t| t.task_id == task_id) {
            return;
        }
        let label = self
            .opened_torrent
            .as_ref()
            .and_then(|t| t.files.iter().find(|f| f.file_id == file_id))
            .map(|f| f.relative_path.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("Video #{file_id}"));

        self.active_downloads.push(ActiveDownloadTask {
            task_id: task_id.clone(),
            info_hash: info_hash.to_string(),
            file_id,
            label,
            kind: DownloadKind::FullVideo,
            status: DownloadStatus::Running { progress: 0.0 },
        });

        let engine = Arc::clone(&self.engine);
        let ui_tx = self.ui_tx.clone();
        let hash = info_hash.to_string();
        let repaint = self.repaint_trigger();

        self.rt.spawn(async move {
            if let Err(err) = engine.start_full_download(&hash, file_id).await {
                let _ = ui_tx.send(AppAsyncEvent::FullDownloadError {
                    task_id,
                    error: format!("Failed to start full download: {err:#}"),
                });
            }
            repaint();
        });
    }

    /// Stops full video download for `file_id`, preserving downloaded pieces and segments.
    pub fn stop_full_download(&mut self, info_hash: &str, file_id: usize) {
        let task_id = TorrentEngine::full_download_task_id(info_hash, file_id);
        self.active_downloads.retain(|t| t.task_id != task_id);

        let engine = Arc::clone(&self.engine);
        let ui_tx = self.ui_tx.clone();
        let hash = info_hash.to_string();
        let repaint = self.repaint_trigger();

        self.rt.spawn(async move {
            if let Err(err) = engine.stop_full_download(&hash, file_id).await {
                let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                    "Failed to stop full download: {err:#}"
                )));
            }
            repaint();
        });
    }

    /// Selects an external or embedded subtitle source for the active video, persists it, and loads its cues.
    pub fn select_subtitle_source(&mut self, source: Option<SubtitleSource>) {
        let (Some(opened), Some(file_id)) = (&self.opened_torrent, self.active_video_id) else {
            return;
        };
        let hash = opened.info_hash.clone();
        let (ext_id, emb_idx) = match source {
            Some(SubtitleSource::External(id)) => (Some(id), None),
            Some(SubtitleSource::Embedded(ord)) => (None, Some(ord)),
            None => (None, None),
        };
        if let Some(v) = self.active_video_state_mut() {
            v.selected_subtitle_file_id = ext_id;
            v.selected_embedded_subtitle_index = emb_idx;
        }
        self.active_subtitle_source = source;
        self.loading_subtitle_source = None;
        self.subtitle_load_seq = self.subtitle_load_seq.wrapping_add(1);
        self.active_subtitles.clear();
        self.active_segments_missing_subtitles = false;
        self.player_ui.checked_cue_indices.clear();

        self.persist_subtitle_selection(hash.clone(), file_id, ext_id, emb_idx);

        match source {
            Some(SubtitleSource::External(sub_id)) => {
                self.spawn_load_subtitles(hash, file_id, sub_id);
            }
            Some(SubtitleSource::Embedded(ord)) => {
                self.spawn_load_embedded_subtitles(hash, file_id, ord);
            }
            None => {}
        }
    }

    fn persist_subtitle_selection(
        &self,
        info_hash: String,
        file_id: usize,
        ext_id: Option<usize>,
        emb_idx: Option<usize>,
    ) {
        let store = Arc::clone(&self.store);
        self.rt.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                let mut state = store.load_torrent_state(&info_hash)?;
                if let Some(v) = state.videos.iter_mut().find(|v| v.file_id == file_id) {
                    v.selected_subtitle_file_id = ext_id;
                    v.selected_embedded_subtitle_index = emb_idx;
                    store.save_torrent_state(&state)?;
                }
                Ok(())
            })
            .await;
        });
    }

    /// Returns active chunk `[start_ms, end_ms]` ranges currently downloading for the active video.
    pub fn active_chunk_ranges_for_active_video(&self) -> Vec<(u64, u64)> {
        let (Some(opened), Some(file_id)) = (&self.opened_torrent, self.active_video_id) else {
            return Vec::new();
        };
        self.active_downloads
            .iter()
            .filter_map(|task| {
                if task.info_hash == opened.info_hash
                    && task.file_id == file_id
                    && let DownloadKind::Chunk {
                        start_ms, end_ms, ..
                    } = task.kind
                {
                    Some((start_ms, end_ms))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Starts a parallel chunk download for the currently active video, skipping duplicate covering chunks.
    pub fn spawn_chunk_download_for_active_video(
        &mut self,
        start_ms: u64,
        end_ms: u64,
        open_when_ready: bool,
        jump_target_ms: Option<u64>,
        label: String,
    ) {
        let (Some(opened), Some(file_id)) = (&self.opened_torrent, self.active_video_id) else {
            return;
        };
        if end_ms <= start_ms {
            return;
        }
        let info_hash = opened.info_hash.clone();
        if has_covering_active_chunk(
            &self.active_downloads,
            &info_hash,
            file_id,
            start_ms,
            end_ms,
            open_when_ready,
        ) {
            return;
        }
        let req = ChunkDownloadRequest {
            info_hash: info_hash.clone(),
            file_id,
            start_ms,
            end_ms,
            open_when_ready,
            label: label.clone(),
        };

        match self.engine.spawn_chunk_download(req) {
            Ok(task_id) => {
                self.active_downloads.push(ActiveDownloadTask {
                    task_id: task_id.clone(),
                    info_hash,
                    file_id,
                    label,
                    kind: DownloadKind::Chunk {
                        start_ms,
                        end_ms,
                        open_when_ready,
                    },
                    status: DownloadStatus::Running { progress: 0.0 },
                });
                if open_when_ready {
                    self.user_switched_manually = false;
                    self.pending_single_open_task = Some(task_id.clone());
                    self.pending_open_target_ms = jump_target_ms.map(|t| (task_id, t));
                }
            }
            Err(err) => {
                self.banner_error = Some(ui::i18n::start_chunk_failed(
                    self.settings.language,
                    &format!("{err:#}"),
                ));
            }
        }
    }

    /// Cancels an active chunk or full download task.
    pub fn cancel_download_task(&mut self, task_id: &str) {
        if let (Some(opened), Some(file_id)) = (&self.opened_torrent, self.active_video_id)
            && task_id == TorrentEngine::full_download_task_id(&opened.info_hash, file_id)
        {
            let hash = opened.info_hash.clone();
            self.stop_full_download(&hash, file_id);
            return;
        }
        self.engine.cancel_task(task_id);
        self.active_downloads.retain(|t| t.task_id != task_id);
        if self.pending_single_open_task.as_deref() == Some(task_id) {
            self.pending_single_open_task = None;
            self.pending_cue_action = None;
        }
        if self
            .pending_open_target_ms
            .as_ref()
            .is_some_and(|(id, _)| id == task_id)
        {
            self.pending_open_target_ms = None;
        }
    }

    /// Jumps playhead to `target_ms` if covered locally, or fetches a window around `target_ms`.
    pub fn jump_or_fetch_at(
        &mut self,
        info_hash: &str,
        file_id: usize,
        target_ms: u64,
        open_when_ready: bool,
    ) {
        let Some(v_state) = self.active_video_state().cloned() else {
            return;
        };
        let duration_ms = v_state.probe.as_ref().map_or(0, |p| p.duration_ms);
        let fps = v_state.probe.as_ref().map_or(0.0, |p| p.fps);

        if v_state.is_fully_downloaded {
            if let Some(local_path) = self.engine.local_file_path(info_hash, file_id) {
                if self.active_segment_id.as_deref() == Some(FULL_DOWNLOAD_SEGMENT_ID) {
                    self.seek_global(target_ms);
                } else {
                    self.switch_to_loaded_file(
                        info_hash,
                        file_id,
                        FULL_DOWNLOAD_SEGMENT_ID.to_string(),
                        local_path,
                        0,
                        fps,
                        target_ms,
                        true,
                    );
                }
                return;
            }
            self.reload_opened_torrent_state(info_hash);
        }

        if let Some(seg) = crate::chunk_cache::find_covering_segment(&v_state.segments, target_ms)
        {
            let seg_path = self.store.segments_dir(info_hash).join(&seg.file_name);
            if seg_path.is_file() {
                if self.active_segment_id.as_deref() == Some(seg.id.as_str()) {
                    self.seek_global(target_ms);
                } else {
                    self.switch_to_loaded_file(
                        info_hash,
                        file_id,
                        seg.id.clone(),
                        seg_path,
                        seg.start_ms,
                        fps,
                        target_ms,
                        true,
                    );
                    if self.player_ui.editing_clip_id.is_none() {
                        self.player_ui
                            .ensure_markers_within_or_reset(seg.start_ms, seg.end_ms);
                    }
                }
                return;
            }
        }

        if duration_ms == 0 {
            self.banner_error = Some(
                ui::i18n::tr(self.settings.language)
                    .err_video_duration_not_probed
                    .to_string(),
            );
            return;
        }

        let (start_ms, end_ms) = crate::chunk_cache::compute_point_window(
            target_ms,
            duration_ms,
            self.settings.initial_chunk_before_ms,
            self.settings.initial_chunk_after_ms,
        );
        if end_ms > start_ms {
            let label = format!("{}–{}", ui::format_ms(start_ms), ui::format_ms(end_ms));
            self.spawn_chunk_download_for_active_video(
                start_ms,
                end_ms,
                open_when_ready,
                Some(target_ms),
                label,
            );
        }
    }

    /// Applies `Set In`, `Set Out`, or `Use as Clip` from a subtitle cue, seeking immediately
    /// when covered by the active segment or fetching/switching segments with `pending_cue_action`.
    pub fn apply_cue_cut_action(
        &mut self,
        info_hash: &str,
        file_id: usize,
        mode: CueCutMode,
        cue_start_ms: u64,
        cue_end_ms: u64,
    ) {
        self.pending_cue_action = None;
        if self
            .opened_torrent
            .as_ref()
            .is_none_or(|t| t.info_hash != info_hash)
            || self.active_video_id != Some(file_id)
        {
            return;
        }
        let Some(v_state) = self.active_video_state().cloned() else {
            return;
        };
        let duration_ms = v_state.probe.as_ref().map_or(0, |p| p.duration_ms);
        let (padded_start, padded_end) = crate::ui::player_view::cue_marker_bounds(
            cue_start_ms,
            cue_end_ms,
            self.settings.cue_padding_ms,
            duration_ms,
        );
        let action = PendingCueAction {
            mode,
            start_ms: padded_start,
            end_ms: padded_end,
        };

        if let Some((seg_start, seg_end)) = self.active_segment_bounds()
            && active_segment_covers_cue_action(action, seg_start, seg_end)
        {
            if let Some(seek_ms) =
                apply_pending_cue_to_ui(&mut self.player_ui, action, seg_start, seg_end)
            {
                self.seek_global(seek_ms);
            }
            return;
        }

        let target_ms = match mode {
            CueCutMode::SetIn => padded_start,
            CueCutMode::SetOut => padded_end,
            CueCutMode::WholeClip => {
                if let Some((seg_start, seg_end)) = self.active_segment_bounds()
                    && seg_start <= padded_start
                    && padded_start <= seg_end
                    && padded_end > seg_end
                {
                    padded_end
                } else {
                    padded_start
                }
            }
        };

        self.pending_cue_action = Some(action);
        self.jump_or_fetch_at(info_hash, file_id, target_ms, true);

        if let Some((seg_start, seg_end)) = self.active_segment_bounds()
            && seg_start <= target_ms
            && target_ms <= seg_end
            && let Some(pending) = self.pending_cue_action.take()
        {
            if let Some(seek_ms) =
                apply_pending_cue_to_ui(&mut self.player_ui, pending, seg_start, seg_end)
            {
                self.seek_global(seek_ms);
            }
        } else if self.pending_single_open_task.is_none() {
            self.pending_cue_action = None;
        }
    }

    /// Loads a saved clip into the editor and switches/downloads its covering segment.
    pub fn open_saved_clip(&mut self, info_hash: &str, file_id: usize, clip: &ClipRecord) {
        self.pending_cue_action = None;
        self.stop_clip_preview();
        self.player_ui.editing_clip_id = Some(clip.id.clone());
        self.player_ui.clip_title = clip.title.clone();
        self.player_ui.clip_start_ms = clip.start_ms;
        self.player_ui.clip_end_ms = clip.end_ms;

        let track_count = self
            .active_video_state()
            .and_then(|v| v.probe.as_ref())
            .map_or(0, |p| p.audio_tracks.len());
        if track_count > 0 && clip.audio_stream_index < track_count {
            self.set_player_audio_track(clip.audio_stream_index);
        }

        let Some(v_state) = self.active_video_state().cloned() else {
            return;
        };
        let fps = v_state.probe.as_ref().map_or(0.0, |p| p.fps);
        let seg_dir = self.store.segments_dir(info_hash);
        let plan = plan_saved_clip_open(
            &v_state,
            self.active_segment_id.as_deref(),
            clip,
            |s| seg_dir.join(&s.file_name).is_file(),
        );

        match plan {
            SavedClipOpenPlan::SeekFull | SavedClipOpenPlan::SeekCurrentSegment => {
                self.seek_global(clip.start_ms);
            }
            SavedClipOpenPlan::SwitchToFull => {
                if let Some(local_path) = self.engine.local_file_path(info_hash, file_id) {
                    self.switch_to_loaded_file(
                        info_hash,
                        file_id,
                        FULL_DOWNLOAD_SEGMENT_ID.to_string(),
                        local_path,
                        0,
                        fps,
                        clip.start_ms,
                        true,
                    );
                } else {
                    self.reload_opened_torrent_state(info_hash);
                    let label =
                        format!("{}–{}", ui::format_ms(clip.start_ms), ui::format_ms(clip.end_ms));
                    self.spawn_chunk_download_for_active_video(
                        clip.start_ms,
                        clip.end_ms,
                        true,
                        Some(clip.start_ms),
                        label,
                    );
                }
            }
            SavedClipOpenPlan::SwitchToSegment(seg) => {
                let seg_path = seg_dir.join(&seg.file_name);
                self.switch_to_loaded_file(
                    info_hash,
                    file_id,
                    seg.id,
                    seg_path,
                    seg.start_ms,
                    fps,
                    clip.start_ms,
                    true,
                );
            }
            SavedClipOpenPlan::FetchRange { start_ms, end_ms } => {
                let label = format!("{}–{}", ui::format_ms(start_ms), ui::format_ms(end_ms));
                self.spawn_chunk_download_for_active_video(
                    start_ms,
                    end_ms,
                    true,
                    Some(clip.start_ms),
                    label,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn switch_to_loaded_file(
        &mut self,
        info_hash: &str,
        file_id: usize,
        segment_id: String,
        path: PathBuf,
        segment_start_ms: u64,
        fps: f64,
        jump_ms: u64,
        is_user_switch: bool,
    ) {
        self.user_switched_manually = is_user_switch;
        self.stop_clip_preview();
        self.active_segment_id = Some(segment_id.clone());
        let track_seg_id = (segment_id != FULL_DOWNLOAD_SEGMENT_ID).then_some(segment_id);
        self.engine
            .set_currently_open_segment(info_hash, file_id, track_seg_id);
        let _ = self.player.send(PlayerCommand::LoadSegment {
            path,
            segment_start_ms,
            fps,
            initial_global_ms: Some(jump_ms),
            auto_play: false,
        });
    }

    /// Returns `(start_ms, end_ms)` of the currently open segment or full video.
    pub fn active_segment_bounds(&self) -> Option<(u64, u64)> {
        let seg_id = self.active_segment_id.as_deref()?;
        let v_state = self.active_video_state()?;
        if seg_id == FULL_DOWNLOAD_SEGMENT_ID {
            let dur = v_state.probe.as_ref().map_or(0, |p| p.duration_ms);
            return (dur > 0).then_some((0, dur));
        }
        v_state
            .segments
            .iter()
            .find(|s| s.id == seg_id)
            .map(|s| (s.start_ms, s.end_ms))
    }

    /// Toggles playback between Play and Pause.
    pub fn toggle_play_pause(&mut self) {
        if self.active_segment_id.is_none() {
            return;
        }
        if self.player_playing {
            self.stop_clip_preview();
            let _ = self.player.send(PlayerCommand::Pause);
        } else {
            let _ = self.player.send(PlayerCommand::Play);
        }
    }

    /// Updates player volume (`0.0..=1.0`).
    pub fn set_player_volume(&mut self, volume: f32) {
        let clamped = volume.clamp(0.0, 1.0);
        self.player_volume = clamped;
        let _ = self.player.send(PlayerCommand::SetVolume(clamped));
    }

    /// Updates active audio track using the 0-based ordinal index into `probe.audio_tracks`.
    pub fn set_player_audio_track(&mut self, ordinal: usize) {
        self.player_audio_track = ordinal;
        let _ = self.player.send(PlayerCommand::SetAudioTrack(ordinal));
    }

    /// Seeks playback to a global timestamp in milliseconds.
    pub fn seek_global(&mut self, global_ms: u64) {
        self.stop_clip_preview();
        self.player_position_ms = global_ms;
        let _ = self.player.send(PlayerCommand::SeekGlobal(global_ms));
    }

    /// Steps one frame forward (`+1`) or backward (`-1`) for the specified clip marker.
    pub fn step_marker_frame(&mut self, target: MarkerTarget, target_ms: u64, delta_frames: i32) {
        self.stop_clip_preview();
        self.player_ui.pending_step_target = Some(target);
        let _ = self.player.send(PlayerCommand::StepFrame {
            target_ms,
            delta_frames,
        });
    }

    /// Steps the main playhead by `delta_frames` without mutating clip In/Out markers.
    pub fn step_playhead_frame(&mut self, delta_frames: i32) {
        self.player_ui.pending_step_target = None;
        self.stop_clip_preview();
        let _ = self.player.send(PlayerCommand::StepFrame {
            target_ms: self.player_position_ms,
            delta_frames,
        });
    }

    /// Starts clip In-to-Out preview playback when `[clip_start_ms, clip_end_ms]` is valid inside the active segment.
    pub fn start_clip_preview(&mut self) {
        let Some((seg_start, seg_end)) = self.active_segment_bounds() else {
            return;
        };
        let start_ms = self.player_ui.clip_start_ms;
        let end_ms = self.player_ui.clip_end_ms;
        if end_ms <= start_ms || start_ms < seg_start || end_ms > seg_end {
            return;
        }
        self.seek_global(start_ms);
        self.player_ui.preview_playing = true;
        self.player_ui.awaiting_preview_seek = true;
        let _ = self.player.send(PlayerCommand::Play);
    }

    /// Clears clip In-to-Out preview playback mode.
    pub fn stop_clip_preview(&mut self) {
        self.player_ui.preview_playing = false;
        self.player_ui.awaiting_preview_seek = false;
    }

    /// Creates or updates the active `ClipRecord` and persists `state.json` and `library.json`.
    pub fn save_active_clip(&mut self) -> Option<String> {
        if self
            .player_ui
            .editing_clip_id
            .as_ref()
            .is_some_and(|id| self.exporting_clips.contains_key(id))
        {
            return None;
        }
        let start_ms = self.player_ui.clip_start_ms;
        let end_ms = self.player_ui.clip_end_ms;
        if end_ms <= start_ms {
            self.banner_error = Some(
                ui::i18n::tr(self.settings.language)
                    .err_clip_end_before_start
                    .to_string(),
            );
            return None;
        }
        let info_hash = self.opened_torrent.as_ref()?.info_hash.clone();
        let file_id = self.active_video_id?;
        let audio_stream_index = self.player_audio_track;
        let trimmed_title = self.player_ui.clip_title.trim();
        let title = if trimmed_title.is_empty() {
            format!("Clip {}", ui::format_ms(start_ms))
        } else {
            trimmed_title.to_string()
        };
        let editing_id = self.player_ui.editing_clip_id.clone();

        let (saved_id, params_changed, updated_clips, total_clip_count) = {
            let state = self.torrent_state.as_mut()?;
            let video = state.videos.iter_mut().find(|v| v.file_id == file_id)?;

            let (clip_id, params_changed) = if let Some(existing_id) = editing_id
                && let Some(existing) = video.clips.iter_mut().find(|c| c.id == existing_id)
            {
                let changed = update_clip_record_fields(
                    existing,
                    title.clone(),
                    start_ms,
                    end_ms,
                    audio_stream_index,
                );
                (existing.id.clone(), changed)
            } else {
                let id = Uuid::new_v4().to_string();
                video.clips.push(ClipRecord {
                    id: id.clone(),
                    title: title.clone(),
                    start_ms,
                    end_ms,
                    audio_stream_index,
                    exported_mp4_path: None,
                    updated_at: Utc::now(),
                    export_outdated: false,
                    copied_to_clipboard: false,
                });
                (id, false)
            };

            video.clips.sort_by_key(|c| (c.start_ms, c.end_ms));
            let clips_clone = video.clips.clone();
            let total_clips: usize = state.videos.iter().map(|v| v.clips.len()).sum();
            (clip_id, params_changed, clips_clone, total_clips)
        };

        if params_changed {
            self.store.remove_clipboard_clip(&saved_id);
        }
        self.player_ui.editing_clip_id = Some(saved_id.clone());
        self.player_ui.clip_title = title;
        self.persist_video_clips(&info_hash, file_id, updated_clips, total_clip_count);
        Some(saved_id)
    }

    /// Deletes a saved clip by `clip_id` and persists `state.json` and `library.json`.
    pub fn delete_clip(&mut self, clip_id: &str) {
        let Some(info_hash) = self.opened_torrent.as_ref().map(|t| t.info_hash.clone()) else {
            return;
        };
        let Some(file_id) = self.active_video_id else {
            return;
        };

        let (updated_clips, total_clip_count) = {
            let Some(state) = self.torrent_state.as_mut() else {
                return;
            };
            let Some(video) = state.videos.iter_mut().find(|v| v.file_id == file_id) else {
                return;
            };
            video.clips.retain(|c| c.id != clip_id);
            let clips_clone = video.clips.clone();
            let total_clips: usize = state.videos.iter().map(|v| v.clips.len()).sum();
            (clips_clone, total_clips)
        };

        if self.player_ui.editing_clip_id.as_deref() == Some(clip_id) {
            self.player_ui.editing_clip_id = None;
        }
        self.stop_clip_preview();
        self.exporting_clips.remove(clip_id);
        self.store.remove_clipboard_clip(clip_id);
        self.persist_video_clips(&info_hash, file_id, updated_clips, total_clip_count);
    }

    /// Saves/updates the active clip and runs `clip_exporter::export_clip` in the background.
    pub fn export_active_clip(&mut self) {
        if self
            .player_ui
            .editing_clip_id
            .as_ref()
            .is_some_and(|id| self.exporting_clips.contains_key(id))
        {
            return;
        }
        let Some(clip_id) = self.save_active_clip() else {
            return;
        };
        self.export_saved_clip(&clip_id);
    }

    /// Exports a saved clip's MP4 directly without mutating markers or forcing a playback jump.
    pub fn export_saved_clip(&mut self, clip_id: &str) {
        if self.exporting_clips.contains_key(clip_id) {
            return;
        }
        let (Some(opened), Some(file_id)) = (&self.opened_torrent, self.active_video_id) else {
            return;
        };
        let info_hash = opened.info_hash.clone();
        let video_stem = opened
            .files
            .iter()
            .find(|f| f.file_id == file_id)
            .and_then(|f| f.relative_path.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("video_{file_id}"));

        let Some(v_state) = self.active_video_state().cloned() else {
            return;
        };
        let Some(clip) = v_state.clips.iter().find(|c| c.id == clip_id).cloned() else {
            return;
        };

        let out_name = ui::player_view::sanitize_clip_filename(
            &video_stem,
            clip.start_ms,
            clip.end_ms,
            &clip.title,
        );
        let output_path = self.store.clips_dir().join(out_name);
        self.spawn_clip_render_job(
            ExportJobKind::Export,
            info_hash,
            file_id,
            &v_state,
            &clip,
            output_path,
        );
    }

    /// Saves/updates the active clip and copies its MP4 to the OS clipboard (encoding to cache if needed).
    pub fn copy_active_clip_to_clipboard(&mut self) {
        if self
            .player_ui
            .editing_clip_id
            .as_ref()
            .is_some_and(|id| self.exporting_clips.contains_key(id))
        {
            return;
        }
        let Some(clip_id) = self.save_active_clip() else {
            return;
        };
        self.copy_saved_clip_to_clipboard(&clip_id);
    }

    /// Copies a saved clip's MP4 to the OS clipboard, using fast paths when an up-to-date file exists.
    pub fn copy_saved_clip_to_clipboard(&mut self, clip_id: &str) {
        if self.exporting_clips.contains_key(clip_id) {
            return;
        }
        let (Some(opened), Some(file_id)) = (&self.opened_torrent, self.active_video_id) else {
            return;
        };
        let info_hash = opened.info_hash.clone();
        let Some(v_state) = self.active_video_state().cloned() else {
            return;
        };
        let Some(clip) = v_state.clips.iter().find(|c| c.id == clip_id).cloned() else {
            return;
        };

        match plan_clipboard_copy(&clip, self.store.clipboard_clip_path(clip_id), |p| p.is_file()) {
            ClipboardCopyPlan::CopyExisting(path) => {
                self.copy_existing_file_to_clipboard(&path);
            }
            ClipboardCopyPlan::EncodeToCache(output_path) => {
                self.spawn_clip_render_job(
                    ExportJobKind::Clipboard,
                    info_hash,
                    file_id,
                    &v_state,
                    &clip,
                    output_path,
                );
            }
        }
    }

    fn copy_existing_file_to_clipboard(&mut self, path: &Path) -> bool {
        match clipboard::copy_file_to_clipboard(path) {
            Ok(()) => {
                let msg = ui::i18n::tr(self.settings.language)
                    .copied_to_clipboard_toast
                    .to_string();
                self.clipboard_toast = Some((msg, Instant::now()));
                true
            }
            Err(err) => {
                self.banner_error = Some(ui::i18n::clipboard_copy_failed(
                    self.settings.language,
                    &format!("{err:#}"),
                ));
                false
            }
        }
    }

    fn spawn_clip_render_job(
        &mut self,
        kind: ExportJobKind,
        info_hash: String,
        file_id: usize,
        v_state: &VideoFileState,
        clip: &ClipRecord,
        output_path: PathBuf,
    ) {
        let covering_source = if v_state.is_fully_downloaded {
            if let Some(local_path) = self.engine.local_file_path(&info_hash, file_id) {
                Some((local_path, 0u64))
            } else {
                self.reload_opened_torrent_state(&info_hash);
                None
            }
        } else {
            let seg_dir = self.store.segments_dir(&info_hash);
            v_state.segments.iter().find_map(|seg| {
                if seg.start_ms <= clip.start_ms && clip.end_ms <= seg.end_ms {
                    let path = seg_dir.join(&seg.file_name);
                    path.is_file().then_some((path, seg.start_ms))
                } else {
                    None
                }
            })
        };

        let Some((source_path, segment_start_ms)) = covering_source else {
            self.banner_error = Some(
                ui::i18n::tr(self.settings.language)
                    .err_no_segment_covers_clip
                    .to_string(),
            );
            return;
        };

        let clip_id = clip.id.clone();
        let expected_start_ms = clip.start_ms;
        let expected_end_ms = clip.end_ms;
        let expected_audio_stream_index = clip.audio_stream_index;
        let req = ExportRequest {
            source_path,
            segment_start_ms,
            clip_start_ms: expected_start_ms,
            clip_end_ms: expected_end_ms,
            audio_stream_index: expected_audio_stream_index,
            output_path,
        };

        self.exporting_clips.insert(
            clip_id.clone(),
            ExportJobState {
                kind,
                progress: 0.0,
                start_ms: expected_start_ms,
                end_ms: expected_end_ms,
                audio_stream_index: expected_audio_stream_index,
            },
        );
        let ui_tx = self.ui_tx.clone();
        let repaint = self.repaint_trigger();

        self.rt.spawn(async move {
            let prog_tx = ui_tx.clone();
            let prog_repaint = Arc::clone(&repaint);
            let prog_clip_id = clip_id.clone();

            let res = tokio::task::spawn_blocking(move || {
                clip_exporter::export_clip(req, move |progress| {
                    let _ = prog_tx.send(AppAsyncEvent::ExportProgress {
                        clip_id: prog_clip_id.clone(),
                        progress,
                    });
                    prog_repaint();
                })
            })
            .await;

            let mapped = match res {
                Ok(Ok(path)) => Ok(path),
                Ok(Err(err)) => Err(format!("{err:#}")),
                Err(err) => Err(format!("Export worker panicked: {err}")),
            };
            let _ = ui_tx.send(AppAsyncEvent::ExportFinished {
                kind,
                info_hash,
                file_id,
                clip_id,
                expected_start_ms,
                expected_end_ms,
                expected_audio_stream_index,
                result: mapped,
            });
            repaint();
        });
    }

    fn persist_video_clips(
        &self,
        info_hash: &str,
        file_id: usize,
        clips: Vec<ClipRecord>,
        total_clip_count: usize,
    ) {
        let store = Arc::clone(&self.store);
        let hash = info_hash.to_string();
        let ui_tx = self.ui_tx.clone();
        let repaint = self.repaint_trigger();

        self.rt.spawn(async move {
            let res = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                let mut state = store.load_torrent_state(&hash)?;
                if let Some(video) = state.videos.iter_mut().find(|v| v.file_id == file_id) {
                    video.clips = clips;
                    store.save_torrent_state(&state)?;
                }
                if let Some(mut entry) = store.find_torrent_by_hash(&hash)? {
                    entry.clip_count = total_clip_count;
                    store.upsert_torrent_entry(entry)?;
                }
                Ok(())
            })
            .await;

            match res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                        "Failed to save clips: {err:#}"
                    )));
                    repaint();
                }
                Err(err) => {
                    let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                        "Save clips task panicked: {err}"
                    )));
                    repaint();
                }
            }
        });
    }

    fn cleanup_pending_deletes(&mut self) {
        self.pending_segment_deletes
            .retain(|path| match std::fs::remove_file(path) {
                Ok(()) => false,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                Err(_) => true,
            });
    }

    fn repaint_trigger(&self) -> Arc<dyn Fn() + Send + Sync> {
        let ctx = self.egui_ctx.clone();
        Arc::new(move || ctx.request_repaint())
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.engine_rx.try_recv() {
            self.handle_engine_event(ev);
        }
        while let Ok(ev) = self.ui_rx.try_recv() {
            self.handle_async_event(ev);
        }
        while let Ok(ev) = self.player.try_recv() {
            self.handle_player_event(ctx, ev);
        }
    }

    fn handle_engine_event(&mut self, ev: EngineEvent) {
        match ev {
            EngineEvent::TaskProgress {
                task_id,
                info_hash,
                file_id,
                progress,
            } => {
                if let Some(task) = self
                    .active_downloads
                    .iter_mut()
                    .find(|t| t.task_id == task_id)
                {
                    task.status = DownloadStatus::Running { progress };
                } else {
                    let kind = if task_id == TorrentEngine::full_download_task_id(&info_hash, file_id)
                    {
                        DownloadKind::FullVideo
                    } else {
                        DownloadKind::Chunk {
                            start_ms: 0,
                            end_ms: 0,
                            open_when_ready: false,
                        }
                    };
                    self.active_downloads.push(ActiveDownloadTask {
                        task_id,
                        info_hash,
                        file_id,
                        label: format!("File #{file_id}"),
                        kind,
                        status: DownloadStatus::Running { progress },
                    });
                }
            }
            EngineEvent::TaskCompleted {
                task_id,
                info_hash,
                file_id,
                outcome,
                open_when_ready,
            } => {
                self.active_downloads.retain(|t| t.task_id != task_id);
                let is_pending_single_open =
                    self.pending_single_open_task.as_deref() == Some(task_id.as_str());
                if is_pending_single_open {
                    self.pending_single_open_task = None;
                }
                let target_pos = if self
                    .pending_open_target_ms
                    .as_ref()
                    .is_some_and(|(id, _)| id == &task_id)
                {
                    self.pending_open_target_ms.take().map(|(_, pos)| pos)
                } else {
                    None
                };
                if !outcome.pending_deletes.is_empty() {
                    self.pending_segment_deletes
                        .extend(outcome.pending_deletes.iter().cloned());
                }
                self.reload_opened_torrent_state(&info_hash);
                self.refresh_embedded_subtitles_if_active(&info_hash, file_id);

                if self
                    .opened_torrent
                    .as_ref()
                    .is_some_and(|t| t.info_hash == info_hash)
                    && self.active_video_id == Some(file_id)
                {
                    let is_full_open =
                        self.active_segment_id.as_deref() == Some(FULL_DOWNLOAD_SEGMENT_ID);
                    let should_reload = !is_full_open
                        && (outcome.currently_open_was_absorbed
                            || should_auto_open_completed_task(
                                self.active_segment_id.as_deref(),
                                open_when_ready,
                                is_pending_single_open,
                                self.user_switched_manually,
                            ));
                    if should_reload {
                        let fps = self
                            .active_video_state()
                            .and_then(|v| v.probe.as_ref())
                            .map_or(0.0, |p| p.fps);
                        let seg_path = self
                            .store
                            .segments_dir(&info_hash)
                            .join(&outcome.segment.file_name);
                        if outcome.currently_open_was_absorbed {
                            self.player_ui
                                .init_markers_if_unset(outcome.segment.start_ms, outcome.segment.end_ms);
                        } else {
                            self.stop_clip_preview();
                            if self.player_ui.editing_clip_id.is_none() {
                                self.player_ui
                                    .ensure_markers_within_or_reset(outcome.segment.start_ms, outcome.segment.end_ms);
                            }
                        }

                        let cue_seek_ms = if is_pending_single_open {
                            self.pending_cue_action.take().and_then(|action| {
                                apply_pending_cue_to_ui(
                                    &mut self.player_ui,
                                    action,
                                    outcome.segment.start_ms,
                                    outcome.segment.end_ms,
                                )
                            })
                        } else {
                            None
                        };
                        if cue_seek_ms.is_some() {
                            self.stop_clip_preview();
                        }
                        let initial_pos = if let Some(seek_ms) = cue_seek_ms {
                            Some(seek_ms)
                        } else if outcome.currently_open_was_absorbed {
                            Some(self.player_position_ms)
                        } else {
                            Some(
                                target_pos
                                    .map(|t| t.clamp(outcome.segment.start_ms, outcome.segment.end_ms))
                                    .unwrap_or(outcome.segment.start_ms),
                            )
                        };
                        let auto_play = if cue_seek_ms.is_some() {
                            false
                        } else {
                            outcome.currently_open_was_absorbed && self.player_playing
                        };

                        self.active_segment_id = Some(outcome.segment.id.clone());
                        self.engine.set_currently_open_segment(
                            &info_hash,
                            file_id,
                            Some(outcome.segment.id),
                        );
                        let _ = self.player.send(PlayerCommand::LoadSegment {
                            path: seg_path,
                            segment_start_ms: outcome.segment.start_ms,
                            fps,
                            initial_global_ms: initial_pos,
                            auto_play,
                        });
                    } else if is_pending_single_open {
                        self.pending_cue_action = None;
                    }
                }
            }
            EngineEvent::TaskCancelled { task_id, .. } => {
                self.active_downloads.retain(|t| t.task_id != task_id);
                if self.pending_single_open_task.as_deref() == Some(task_id.as_str()) {
                    self.pending_single_open_task = None;
                    self.pending_cue_action = None;
                }
                if self
                    .pending_open_target_ms
                    .as_ref()
                    .is_some_and(|(id, _)| id == &task_id)
                {
                    self.pending_open_target_ms = None;
                }
            }
            EngineEvent::TaskFailed {
                task_id, error, ..
            } => {
                self.active_downloads.retain(|t| t.task_id != task_id);
                if self.pending_single_open_task.as_deref() == Some(task_id.as_str()) {
                    self.pending_single_open_task = None;
                    self.pending_cue_action = None;
                }
                if self
                    .pending_open_target_ms
                    .as_ref()
                    .is_some_and(|(id, _)| id == &task_id)
                {
                    self.pending_open_target_ms = None;
                }
                self.banner_error = Some(error);
            }
            EngineEvent::FullDownloadCompleted {
                info_hash,
                file_id,
                local_path,
            } => {
                let full_id = TorrentEngine::full_download_task_id(&info_hash, file_id);
                self.active_downloads.retain(|t| t.task_id != full_id);
                self.reload_opened_torrent_state(&info_hash);
                self.refresh_embedded_subtitles_if_active(&info_hash, file_id);

                if self
                    .opened_torrent
                    .as_ref()
                    .is_some_and(|t| t.info_hash == info_hash)
                    && self.active_video_id == Some(file_id)
                {
                    let (fps, duration_ms) = self
                        .active_video_state()
                        .and_then(|v| v.probe.as_ref())
                        .map_or((0.0, 0), |p| (p.fps, p.duration_ms));
                    if duration_ms > 0 {
                        self.player_ui
                            .init_markers_if_unset(0, 30_000.min(duration_ms));
                    }
                    let cue_seek_ms = if duration_ms > 0 {
                        self.pending_cue_action.take().and_then(|action| {
                            apply_pending_cue_to_ui(&mut self.player_ui, action, 0, duration_ms)
                        })
                    } else {
                        self.pending_cue_action = None;
                        None
                    };
                    let keep_pos = self.active_segment_id.as_ref().map(|_| self.player_position_ms);
                    let keep_playing = cue_seek_ms.is_none()
                        && self.active_segment_id.is_some()
                        && self.player_playing;
                    self.active_segment_id = Some(FULL_DOWNLOAD_SEGMENT_ID.to_string());
                    self.engine
                        .set_currently_open_segment(&info_hash, file_id, None);
                    let _ = self.player.send(PlayerCommand::LoadSegment {
                        path: local_path,
                        segment_start_ms: 0,
                        fps,
                        initial_global_ms: cue_seek_ms.or(keep_pos).or(Some(0)),
                        auto_play: keep_playing,
                    });
                }
            }
        }
    }

    fn handle_async_event(&mut self, ev: AppAsyncEvent) {
        match ev {
            AppAsyncEvent::TorrentOpened {
                opened,
                state,
                library,
                cache_bytes,
            } => {
                self.opening_torrent = None;
                self.magnet_input.clear();
                self.library_ui.pending_remove_hash = None;
                self.files_ui = FilesUiState::default();
                self.library = library;
                self.cache_bytes_by_hash = cache_bytes;

                let first_video_id = opened.video_files().first().map(|v| v.file_id);
                let video_count = opened.video_files().len();
                let next_screen = initial_screen_for_video_count(video_count);

                self.opened_torrent = Some(opened);
                self.torrent_state = Some(state);
                self.active_video_id = None;
                self.active_segment_id = None;
                self.user_switched_manually = false;
                self.pending_single_open_task = None;
                self.pending_open_target_ms = None;
                self.pending_cue_action = None;
                self.pending_cue_action = None;
                self.clipboard_toast = None;

                if next_screen == Screen::Player
                    && let Some(video_id) = first_video_id
                {
                    self.open_video_in_player(video_id);
                } else {
                    self.screen = next_screen;
                }
            }
            AppAsyncEvent::TorrentRemoved {
                library,
                cache_bytes,
            } => {
                self.library = library;
                self.cache_bytes_by_hash = cache_bytes;
            }
            AppAsyncEvent::TorrentClosed { info_hash } => {
                if self
                    .closing_torrents
                    .get(&info_hash)
                    .is_some_and(|rx| *rx.borrow())
                {
                    self.closing_torrents.remove(&info_hash);
                }
            }
            AppAsyncEvent::VideoProbed {
                info_hash,
                file_id,
                probe,
            } => {
                if self.probing_video_id == Some(file_id) {
                    self.probing_video_id = None;
                    self.probe_error = None;
                }
                let duration_ms = probe.duration_ms;
                let has_external_subs = self
                    .opened_torrent
                    .as_ref()
                    .filter(|t| t.info_hash == info_hash)
                    .is_some_and(|t| !t.subtitle_files().is_empty());
                let mut auto_selected_embedded = false;
                if let Some(state) = self
                    .torrent_state
                    .as_mut()
                    .filter(|s| s.info_hash == info_hash)
                    && let Some(video) = state.videos.iter_mut().find(|v| v.file_id == file_id)
                {
                    if should_auto_select_embedded_subtitle(video, has_external_subs, &probe) {
                        video.selected_embedded_subtitle_index = Some(0);
                        auto_selected_embedded = true;
                    }
                    video.probe = Some(probe);
                }
                if auto_selected_embedded {
                    self.persist_subtitle_selection(info_hash.clone(), file_id, None, Some(0));
                }
                self.refresh_embedded_subtitles_if_active(&info_hash, file_id);
                if self.active_video_id == Some(file_id)
                    && self.active_segment_id.as_deref() == Some(FULL_DOWNLOAD_SEGMENT_ID)
                    && duration_ms > 0
                {
                    self.player_ui
                        .init_markers_if_unset(0, 30_000.min(duration_ms));
                }
            }
            AppAsyncEvent::ProbeFailed {
                info_hash,
                file_id,
                error,
            } => {
                if self.probing_video_id == Some(file_id) {
                    self.probing_video_id = None;
                }
                if self
                    .opened_torrent
                    .as_ref()
                    .is_some_and(|t| t.info_hash == info_hash)
                    && self.active_video_id == Some(file_id)
                {
                    self.probe_error = Some(error.clone());
                }
                self.banner_error = Some(error);
            }
            AppAsyncEvent::SubtitlesLoaded {
                info_hash,
                file_id,
                source,
                cues,
                segments_missing_subtitles,
                seq,
            } => {
                if seq == self.subtitle_load_seq && self.loading_subtitle_source == Some(source) {
                    self.loading_subtitle_source = None;
                }
                let opened_hash = self.opened_torrent.as_ref().map(|t| t.info_hash.as_str());
                let selected_sub = self.active_video_state().and_then(selected_subtitle_source);
                if should_apply_loaded_subtitles(
                    opened_hash,
                    self.active_video_id,
                    selected_sub,
                    self.subtitle_load_seq,
                    &info_hash,
                    file_id,
                    source,
                    seq,
                ) {
                    self.active_subtitle_source = Some(source);
                    self.active_subtitles = cues;
                    self.active_segments_missing_subtitles = segments_missing_subtitles;
                }
            }
            AppAsyncEvent::ExportProgress { clip_id, progress } => {
                if let Some(job) = self.exporting_clips.get_mut(&clip_id) {
                    job.progress = progress;
                }
            }
            AppAsyncEvent::ExportFinished {
                kind,
                info_hash,
                file_id,
                clip_id,
                expected_start_ms,
                expected_end_ms,
                expected_audio_stream_index,
                result,
            } => {
                self.exporting_clips.remove(&clip_id);
                match result {
                    Ok(output_path) => {
                        let effect = finalize_export_finished(
                            self.torrent_state.as_mut(),
                            &self.store,
                            self.settings.language,
                            kind,
                            &info_hash,
                            file_id,
                            &clip_id,
                            expected_start_ms,
                            expected_end_ms,
                            expected_audio_stream_index,
                            output_path,
                            |path| {
                                clipboard::copy_file_to_clipboard(path)
                                    .map_err(|err| format!("{err:#}"))
                            },
                        );
                        match effect {
                            ExportFinishedEffect::None => {}
                            ExportFinishedEffect::PersistInMemory {
                                clips,
                                total_clip_count,
                            } => {
                                self.persist_video_clips(
                                    &info_hash,
                                    file_id,
                                    clips,
                                    total_clip_count,
                                );
                            }
                            ExportFinishedEffect::CopiedToClipboardToast => {
                                let msg = ui::i18n::tr(self.settings.language)
                                    .copied_to_clipboard_toast
                                    .to_string();
                                self.clipboard_toast = Some((msg, Instant::now()));
                            }
                            ExportFinishedEffect::CopiedToClipboardPersistInMemory {
                                clips,
                                total_clip_count,
                            } => {
                                let msg = ui::i18n::tr(self.settings.language)
                                    .copied_to_clipboard_toast
                                    .to_string();
                                self.clipboard_toast = Some((msg, Instant::now()));
                                self.persist_video_clips(
                                    &info_hash,
                                    file_id,
                                    clips,
                                    total_clip_count,
                                );
                            }
                            ExportFinishedEffect::BannerError(err) => {
                                self.banner_error = Some(err);
                            }
                        }
                    }
                    Err(err) => {
                        self.banner_error = Some(match kind {
                            ExportJobKind::Export => {
                                ui::i18n::clip_export_failed(self.settings.language, &err)
                            }
                            ExportJobKind::Clipboard => {
                                ui::i18n::clipboard_export_failed(self.settings.language, &err)
                            }
                        });
                    }
                }
            }
            AppAsyncEvent::FullDownloadError { task_id, error } => {
                self.active_downloads.retain(|t| t.task_id != task_id);
                self.banner_error = Some(error);
            }
            AppAsyncEvent::Error(msg) => {
                self.opening_torrent = None;
                self.probing_video_id = None;
                self.loading_subtitle_source = None;
                self.banner_error = Some(msg);
            }
        }
    }

    fn handle_player_position(&mut self, pos_ms: u64) {
        let was_awaiting_seek = self.player_ui.awaiting_preview_seek;
        let action = process_preview_position(&mut self.player_ui, pos_ms);
        if !(was_awaiting_seek && self.player_ui.awaiting_preview_seek) {
            self.player_position_ms = pos_ms;
        }
        match action {
            PreviewAction::None => {}
            PreviewAction::LoopTo(start) => {
                self.seek_global(start);
                self.player_ui.preview_playing = true;
                self.player_ui.awaiting_preview_seek = true;
            }
            PreviewAction::PauseAt(end) => {
                self.stop_clip_preview();
                let _ = self.player.send(PlayerCommand::Pause);
                let _ = self.player.send(PlayerCommand::SeekGlobal(end));
                self.player_position_ms = end;
            }
        }
        self.cleanup_pending_deletes();
    }

    fn handle_player_event(&mut self, ctx: &egui::Context, ev: PlayerEvent) {
        match ev {
            PlayerEvent::FrameReady {
                rgba,
                width,
                height,
                global_ms,
            } => {
                let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
                if self.screen == Screen::Player
                    && rgba.len() == expected
                    && width > 0
                    && height > 0
                {
                    let image =
                        egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
                    match &mut self.texture {
                        Some(tex) => tex.set(image, egui::TextureOptions::LINEAR),
                        None => {
                            self.texture = Some(ctx.load_texture(
                                "torrnreel_video_frame",
                                image,
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                    }
                }
                self.handle_player_position(global_ms);
            }
            PlayerEvent::PositionUpdated(ms) => {
                self.handle_player_position(ms);
            }
            PlayerEvent::PlaybackStateChanged { playing } => {
                self.player_playing = playing;
                handle_preview_playback_state_changed(&mut self.player_ui, playing);
                self.cleanup_pending_deletes();
            }
            PlayerEvent::StepFrameResult { landed_ms, .. } => {
                self.player_position_ms = landed_ms;
                if self.player_ui.pending_step_target.is_some() {
                    let bounds = self.active_segment_bounds();
                    self.player_ui.apply_step_frame_result(landed_ms, bounds);
                }
            }
            PlayerEvent::Error(msg) => {
                self.player_ui.pending_step_target = None;
                self.stop_clip_preview();
                self.banner_error = Some(msg);
                self.cleanup_pending_deletes();
            }
        }
    }

    fn spawn_close_torrent(&mut self, hash: String) {
        let normalized = hash.trim().to_ascii_lowercase();
        let prev_close = self.closing_torrents.get(&normalized).cloned();
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        self.closing_torrents.insert(normalized.clone(), done_rx);

        let engine = Arc::clone(&self.engine);
        let ui_tx = self.ui_tx.clone();
        let repaint = self.repaint_trigger();
        self.rt.spawn(async move {
            await_pending_closes(prev_close.into_iter().collect()).await;
            let _ = engine.close_torrent(&normalized).await;
            let _ = done_tx.send(true);
            let _ = ui_tx.send(AppAsyncEvent::TorrentClosed {
                info_hash: normalized,
            });
            repaint();
        });
    }

    fn reload_opened_torrent_state(&mut self, info_hash: &str) {
        if !self
            .opened_torrent
            .as_ref()
            .is_some_and(|t| t.info_hash.eq_ignore_ascii_case(info_hash))
        {
            return;
        }
        if let Ok(state) = self.store.load_torrent_state(info_hash) {
            self.torrent_state = Some(state);
        }
    }
}

impl eframe::App for TorrNReelApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events(&ctx);

        if let Some(err_msg) = self.banner_error.clone() {
            let tr = ui::i18n::tr(self.settings.language);
            egui::Panel::top("error_banner").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        ui::theme::DANGER,
                        format!("{}: {err_msg}", tr.error_prefix),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui::components::ghost_button(ui, true, tr.dismiss).clicked() {
                            self.banner_error = None;
                        }
                    });
                });
            });
        }

        egui::CentralPanel::default().show(ui, |ui| match self.screen {
            Screen::Library => ui::library_view::show(ui, self),
            Screen::Files => ui::files_view::show(ui, self),
            Screen::Player => ui::player_view::show(ui, self),
        });

        ui::show_settings_modal(&ctx, self);
    }

    fn on_exit(&mut self) {
        self.player.shutdown();
        self.cleanup_pending_deletes();
    }
}

async fn await_pending_closes(pending_closes: Vec<tokio::sync::watch::Receiver<bool>>) {
    for mut rx in pending_closes {
        let _ = rx.wait_for(|done| *done).await;
    }
}

fn compute_library_cache_sizes(
    store: &ProjectStore,
    entries: &[TorrentEntry],
) -> HashMap<String, u64> {
    entries
        .iter()
        .map(|entry| {
            let bytes = store.compute_torrent_cache_bytes(&entry.info_hash);
            (entry.info_hash.clone(), bytes)
        })
        .collect()
}

fn sync_opened_torrent_to_store(
    store: &ProjectStore,
    opened: &OpenedTorrent,
) -> anyhow::Result<(TorrentState, Vec<TorrentEntry>, HashMap<String, u64>)> {
    let mut state = store.load_torrent_state(&opened.info_hash)?;
    let subs = opened.subtitle_files();
    let videos = opened.video_files();
    let mut state_dirty = false;

    for v in &videos {
        if let Some(existing) = state.videos.iter_mut().find(|s| s.file_id == v.file_id) {
            if existing.relative_path != v.relative_path {
                existing.relative_path = v.relative_path.clone();
                state_dirty = true;
            }
            if existing.size_bytes != v.size_bytes {
                existing.size_bytes = v.size_bytes;
                state_dirty = true;
            }
            if existing.selected_subtitle_file_id.is_none()
                && let Some(matched) = subtitle_index::match_best_subtitle(&v.relative_path, &subs)
            {
                existing.selected_subtitle_file_id = Some(matched);
                state_dirty = true;
            }
        } else {
            let matched_sub = subtitle_index::match_best_subtitle(&v.relative_path, &subs);
            state.videos.push(VideoFileState {
                file_id: v.file_id,
                relative_path: v.relative_path.clone(),
                size_bytes: v.size_bytes,
                probe: None,
                selected_subtitle_file_id: matched_sub,
                selected_embedded_subtitle_index: None,
                is_fully_downloaded: false,
                segments: Vec::new(),
                clips: Vec::new(),
            });
            state_dirty = true;
        }
    }

    if state_dirty {
        store.save_torrent_state(&state)?;
    }

    let now = Utc::now();
    let existing_entry = store.find_torrent_by_hash(&opened.info_hash)?;
    let clip_count: usize = state.videos.iter().map(|v| v.clips.len()).sum();
    let entry = TorrentEntry {
        info_hash: opened.info_hash.clone(),
        name: opened.name.clone(),
        source: opened.source.clone(),
        added_at: existing_entry.map_or(now, |e| e.added_at),
        last_opened_at: now,
        video_count: videos.len(),
        clip_count,
    };
    store.upsert_torrent_entry(entry)?;

    let library = store.load_library()?;
    let cache_bytes = compute_library_cache_sizes(store, &library);
    Ok((state, library, cache_bytes))
}

#[cfg(test)]
mod tests {
    use super::{
        ClipboardCopyPlan, CueCutMode, PendingCueAction, SavedClipOpenPlan, Screen, SubtitleSource,
        active_segment_covers_cue_action, apply_pending_cue_to_ui, await_pending_closes,
        back_screen_from_player, has_covering_active_chunk, initial_screen_for_video_count,
        mark_clip_copied_to_clipboard, mark_clip_exported, plan_clipboard_copy,
        plan_saved_clip_open, selected_subtitle_source, should_apply_loaded_subtitles,
        should_auto_select_embedded_subtitle, should_auto_open_completed_task,
        should_auto_open_segment, sync_opened_torrent_to_store, update_clip_record_fields,
    };
    use crate::model::{
        ActiveDownloadTask, ClipRecord, DownloadKind, DownloadStatus, FileKind, SegmentRecord,
        TorrentFileInfo, TorrentSource, VideoFileState,
    };
    use crate::project_store::ProjectStore;
    use crate::torrent_engine::{OpenedTorrent, TorrentEngine, TorrentEngineOptions};
    use chrono::Utc;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[test]
    fn navigation_routing_skips_files_view_for_single_video() {
        assert_eq!(initial_screen_for_video_count(1), Screen::Player);
        assert_eq!(initial_screen_for_video_count(2), Screen::Files);
        assert_eq!(initial_screen_for_video_count(5), Screen::Files);
        assert_eq!(initial_screen_for_video_count(0), Screen::Files);

        assert_eq!(back_screen_from_player(0), Screen::Library);
        assert_eq!(back_screen_from_player(1), Screen::Library);
        assert_eq!(back_screen_from_player(2), Screen::Files);
        assert_eq!(back_screen_from_player(4), Screen::Files);
    }

    #[test]
    fn should_auto_open_segment_never_hijacks_open_player_on_parallel_chunks() {
        // Player has no active segment -> always auto-open regardless of flags.
        assert!(should_auto_open_segment(None, false, false));
        assert!(should_auto_open_segment(None, true, false));
        assert!(should_auto_open_segment(None, false, true));
        assert!(should_auto_open_segment(None, true, true));

        // Player already has an active segment open:
        // 2nd+ parallel chunk or drag-select (open_when_ready = false) must NOT hijack.
        assert!(!should_auto_open_segment(Some("seg_1"), false, false));
        assert!(!should_auto_open_segment(Some("seg_1"), false, true));

        // Explicit single-click wait (open_when_ready = true) only opens if user did NOT switch manually.
        assert!(should_auto_open_segment(Some("seg_1"), true, false));
        assert!(!should_auto_open_segment(Some("seg_1"), true, true));

        // Superseded single-open task must NOT hijack when a newer click owns pending_single_open_task.
        assert!(!should_auto_open_completed_task(
            Some("seg_1"),
            true,
            false,
            false
        ));
        assert!(should_auto_open_completed_task(
            Some("seg_1"),
            true,
            true,
            false
        ));
    }

    #[test]
    fn sync_opened_torrent_initializes_videos_auto_matches_subtitles_and_dedups_library() {
        let dir = TempDir::new().unwrap();
        let store = ProjectStore::with_root(dir.path().to_path_buf()).unwrap();
        let opened = OpenedTorrent {
            info_hash: "deadbeef1234".to_string(),
            name: "Season 1".to_string(),
            source: TorrentSource::Magnet {
                uri: "magnet:?xt=urn:btih:deadbeef1234".to_string(),
            },
            files: vec![
                TorrentFileInfo {
                    file_id: 0,
                    relative_path: PathBuf::from("Show.S01E01.mkv"),
                    size_bytes: 1_000_000,
                    kind: FileKind::Video,
                },
                TorrentFileInfo {
                    file_id: 1,
                    relative_path: PathBuf::from("Show.S01E01.en.srt"),
                    size_bytes: 5_000,
                    kind: FileKind::Subtitle,
                },
            ],
        };

        let (state1, lib1, _) = sync_opened_torrent_to_store(&store, &opened).unwrap();
        assert_eq!(state1.videos.len(), 1);
        assert_eq!(state1.videos[0].selected_subtitle_file_id, Some(1));
        assert_eq!(lib1.len(), 1);
        assert_eq!(lib1[0].video_count, 1);

        let (state2, lib2, _) = sync_opened_torrent_to_store(&store, &opened).unwrap();
        assert_eq!(state2.videos.len(), 1);
        assert_eq!(lib2.len(), 1);
        assert_eq!(lib2[0].added_at, lib1[0].added_at);
    }

    #[test]
    fn open_saved_clip_plan_requires_full_segment_coverage_and_never_reuses_partial_segment() {
        let clip = ClipRecord {
            id: "clip_1".to_string(),
            title: "Saved Clip".to_string(),
            start_ms: 10_000,
            end_ms: 30_000,
            audio_stream_index: 0,
            exported_mp4_path: None,
            updated_at: Utc::now(),
            export_outdated: false,
            copied_to_clipboard: false,
        };
        let partial_seg = SegmentRecord {
            id: "seg_partial".to_string(),
            start_ms: 0,
            end_ms: 20_000,
            file_name: "file_0_0_20000.mkv".to_string(),
        };
        let full_seg = SegmentRecord {
            id: "seg_full".to_string(),
            start_ms: 5_000,
            end_ms: 35_000,
            file_name: "file_0_5000_35000.mkv".to_string(),
        };

        let mut v_state = VideoFileState {
            file_id: 0,
            relative_path: PathBuf::from("movie.mkv"),
            size_bytes: 1_000_000,
            probe: None,
            selected_subtitle_file_id: None,
            selected_embedded_subtitle_index: None,
            is_fully_downloaded: false,
            segments: vec![partial_seg.clone()],
            clips: vec![clip.clone()],
        };

        // Partial segment only covering clip.start_ms must NOT be reused; fetch full clip range.
        assert_eq!(
            plan_saved_clip_open(&v_state, Some(&partial_seg.id), &clip, |_| true),
            SavedClipOpenPlan::FetchRange {
                start_ms: 10_000,
                end_ms: 30_000
            }
        );

        // Segment covering the entire [clip.start_ms, clip.end_ms] is reused.
        v_state.segments.push(full_seg.clone());
        assert_eq!(
            plan_saved_clip_open(&v_state, Some(&partial_seg.id), &clip, |_| true),
            SavedClipOpenPlan::SwitchToSegment(full_seg.clone())
        );
        assert_eq!(
            plan_saved_clip_open(&v_state, Some(&full_seg.id), &clip, |_| true),
            SavedClipOpenPlan::SeekCurrentSegment
        );
    }

    #[test]
    fn stale_subtitle_load_does_not_overwrite_none_or_newly_selected_subtitle() {
        // Explicit None selected -> stale load rejected
        assert!(!should_apply_loaded_subtitles(
            Some("abc"),
            Some(0),
            None,
            1,
            "abc",
            0,
            SubtitleSource::External(1),
            1
        ));
        // User switched to another subtitle (External(2) or Embedded(0)) while External(1) was loading -> rejected
        assert!(!should_apply_loaded_subtitles(
            Some("abc"),
            Some(0),
            Some(SubtitleSource::External(2)),
            2,
            "abc",
            0,
            SubtitleSource::External(1),
            1
        ));
        assert!(!should_apply_loaded_subtitles(
            Some("abc"),
            Some(0),
            Some(SubtitleSource::Embedded(0)),
            2,
            "abc",
            0,
            SubtitleSource::External(1),
            1
        ));
        // Older generation of same Embedded(0) finishes late -> rejected
        assert!(!should_apply_loaded_subtitles(
            Some("abc"),
            Some(0),
            Some(SubtitleSource::Embedded(0)),
            5,
            "abc",
            0,
            SubtitleSource::Embedded(0),
            4
        ));
        // User switched to another video (1) -> rejected
        assert!(!should_apply_loaded_subtitles(
            Some("abc"),
            Some(1),
            Some(SubtitleSource::Embedded(0)),
            3,
            "abc",
            0,
            SubtitleSource::Embedded(0),
            3
        ));
        // Matching torrent, active video, selected subtitle, and sequence -> accepted
        assert!(should_apply_loaded_subtitles(
            Some("abc"),
            Some(0),
            Some(SubtitleSource::Embedded(0)),
            5,
            "abc",
            0,
            SubtitleSource::Embedded(0),
            5
        ));
    }

    #[test]
    fn auto_select_embedded_subtitle_defaults_when_no_external_subs_exist() {
        let mut video = VideoFileState {
            file_id: 0,
            relative_path: PathBuf::from("movie.mkv"),
            size_bytes: 1_000,
            probe: None,
            selected_subtitle_file_id: None,
            selected_embedded_subtitle_index: None,
            is_fully_downloaded: false,
            segments: Vec::new(),
            clips: Vec::new(),
        };
        let probe = crate::model::VideoProbe {
            duration_ms: 60_000,
            width: 1280,
            height: 720,
            fps: 24.0,
            audio_tracks: Vec::new(),
            embedded_subtitle_tracks: vec![crate::model::EmbeddedSubtitleTrack {
                stream_index: 2,
                codec: "subrip".into(),
                language: Some("rus".into()),
                title: None,
            }],
            subtitle_tracks_probed: true,
        };
        assert!(should_auto_select_embedded_subtitle(&video, false, &probe));
        assert!(!should_auto_select_embedded_subtitle(&video, true, &probe));

        video.selected_embedded_subtitle_index = Some(1);
        assert_eq!(selected_subtitle_source(&video), Some(SubtitleSource::Embedded(1)));
        assert!(!should_auto_select_embedded_subtitle(&video, false, &probe));
    }

    #[test]
    fn duplicate_covering_active_chunk_download_is_skipped() {
        let tasks = vec![ActiveDownloadTask {
            task_id: "t1".into(),
            info_hash: "abc".into(),
            file_id: 0,
            label: "Chunk".into(),
            kind: DownloadKind::Chunk {
                start_ms: 10_000,
                end_ms: 40_000,
                open_when_ready: false,
            },
            status: DownloadStatus::Running { progress: 0.5 },
        }];
        assert!(has_covering_active_chunk(&tasks, "abc", 0, 10_000, 40_000, false));
        assert!(has_covering_active_chunk(&tasks, "abc", 0, 15_000, 35_000, false));
        // Extending beyond active range or targeting a different video is allowed.
        assert!(!has_covering_active_chunk(&tasks, "abc", 0, 39_000, 70_000, false));
        assert!(!has_covering_active_chunk(&tasks, "abc", 1, 10_000, 40_000, false));
    }

    #[tokio::test]
    async fn immediate_reopen_waits_for_pending_close_before_opening() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("src_media");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("movie.mkv"), vec![0x1A; 32 * 1024]).unwrap();
        std::fs::write(
            src_dir.join("movie.srt"),
            b"1\n00:00:01,000 --> 00:00:02,000\nHi\n",
        )
        .unwrap();

        let spawner = librqbit::spawn_utils::BlockingSpawner::new(2);
        let created = librqbit::create_torrent(
            &src_dir,
            librqbit::CreateTorrentOptions {
                name: Some("reopen_race_pack"),
                trackers: vec![],
                piece_length: Some(16 * 1024),
            },
            &spawner,
        )
        .await
        .unwrap();
        let torrent_path = dir.path().join("reopen.torrent");
        std::fs::write(&torrent_path, created.as_bytes().unwrap()).unwrap();

        let store = Arc::new(ProjectStore::with_root(dir.path().join("app_data")).unwrap());
        let engine = Arc::new(
            TorrentEngine::new_with_options(
                store,
                TorrentEngineOptions {
                    disable_dht: true,
                    disable_lsd: true,
                    disable_trackers: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap(),
        );

        let opened = engine.open_torrent_file(&torrent_path).await.unwrap();
        let hash = opened.info_hash.clone();
        let sub_id = opened.subtitle_files()[0].file_id;

        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        let close_handle = tokio::spawn({
            let engine = Arc::clone(&engine);
            let hash = hash.clone();
            async move {
                // Delay close execution so the reopen task would otherwise race ahead.
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                engine.close_torrent(&hash).await.unwrap();
                let _ = done_tx.send(true);
            }
        });

        let open_handle = tokio::spawn({
            let engine = Arc::clone(&engine);
            let torrent_path = torrent_path.clone();
            async move {
                await_pending_closes(vec![done_rx]).await;
                engine.open_torrent_file(&torrent_path).await.unwrap()
            }
        });

        let (close_res, open_res) = tokio::join!(close_handle, open_handle);
        close_res.unwrap();
        let reopened = open_res.unwrap();
        assert_eq!(reopened.info_hash, hash);
        // The reopened torrent must remain active in the engine (not detached by close_torrent).
        assert_eq!(
            engine.selected_file_ids(&hash),
            Some(std::collections::HashSet::from([sub_id]))
        );

        engine.shutdown().await;
    }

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

    #[test]
    fn mark_clip_copied_sets_flag_and_preserves_existing_export_state() {
        let mut clip = ClipRecord {
            id: "c1".into(),
            title: "Clip".into(),
            start_ms: 1_000,
            end_ms: 5_000,
            audio_stream_index: 0,
            exported_mp4_path: Some(PathBuf::from("D:/clips/old.mp4")),
            export_outdated: true,
            copied_to_clipboard: false,
            updated_at: Utc::now(),
        };
        mark_clip_copied_to_clipboard(&mut clip);
        assert!(clip.copied_to_clipboard);
        assert!(clip.export_outdated);
        assert_eq!(clip.exported_mp4_path, Some(PathBuf::from("D:/clips/old.mp4")));
    }

    #[test]
    fn title_only_update_preserves_export_and_clipboard_flags() {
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
        let params_changed = update_clip_record_fields(&mut clip, "Renamed".into(), 1_000, 5_000, 0);
        assert!(!params_changed);
        assert_eq!(clip.title, "Renamed");
        assert!(!clip.export_outdated);
        assert!(clip.copied_to_clipboard);
    }

    #[test]
    fn plan_clipboard_copy_prefers_fresh_export_then_cache_then_encode() {
        let exported_path = PathBuf::from("D:/clips/c1.mp4");
        let cache_path = PathBuf::from("D:/cache/c1.mp4");
        let mut clip = ClipRecord {
            id: "c1".into(),
            title: "Clip".into(),
            start_ms: 1_000,
            end_ms: 5_000,
            audio_stream_index: 0,
            exported_mp4_path: Some(exported_path.clone()),
            export_outdated: false,
            copied_to_clipboard: true,
            updated_at: Utc::now(),
        };

        // Fast path 1: non-outdated exported MP4 on disk wins over clipboard cache.
        assert_eq!(
            plan_clipboard_copy(&clip, cache_path.clone(), |_| true),
            ClipboardCopyPlan::CopyExisting(exported_path.clone())
        );

        // Outdated exported MP4 falls back to fast path 2 if clipboard cache file exists.
        clip.export_outdated = true;
        assert_eq!(
            plan_clipboard_copy(&clip, cache_path.clone(), |p| p == cache_path),
            ClipboardCopyPlan::CopyExisting(cache_path.clone())
        );

        // If clipboard cache file is missing on disk, must encode to cache.
        assert_eq!(
            plan_clipboard_copy(&clip, cache_path.clone(), |p| p == exported_path),
            ClipboardCopyPlan::EncodeToCache(cache_path.clone())
        );

        // Fresh export missing on disk and not copied yet -> encode to cache.
        clip.export_outdated = false;
        clip.copied_to_clipboard = false;
        assert_eq!(
            plan_clipboard_copy(&clip, cache_path.clone(), |_| false),
            ClipboardCopyPlan::EncodeToCache(cache_path)
        );
    }

    #[test]
    fn pending_cue_action_applies_set_in_set_out_and_whole_clip_on_segment_open() {
        let mut ui = crate::ui::player_view::PlayerUiState::default();
        ui.clip_start_ms = 10_000;
        ui.clip_end_ms = 25_000;

        // SetIn updates In marker and returns seek position at new In
        let set_in = PendingCueAction {
            mode: CueCutMode::SetIn,
            start_ms: 12_000,
            end_ms: 15_000,
        };
        assert_eq!(
            apply_pending_cue_to_ui(&mut ui, set_in, 10_000, 40_000),
            Some(12_000)
        );
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (12_000, 25_000));

        // SetOut from a later cue updates Out marker while preserving In
        let set_out = PendingCueAction {
            mode: CueCutMode::SetOut,
            start_ms: 28_000,
            end_ms: 33_000,
        };
        assert_eq!(
            apply_pending_cue_to_ui(&mut ui, set_out, 10_000, 40_000),
            Some(33_000)
        );
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (12_000, 33_000));

        // WholeClip replaces both In and Out clamped to segment bounds and seeks to In
        let whole = PendingCueAction {
            mode: CueCutMode::WholeClip,
            start_ms: 8_000,
            end_ms: 42_000,
        };
        assert_eq!(
            apply_pending_cue_to_ui(&mut ui, whole, 10_000, 40_000),
            Some(10_000)
        );
        assert_eq!((ui.clip_start_ms, ui.clip_end_ms), (10_000, 40_000));

        // Coverage check distinguishes single-boundary vs whole-clip requirements
        assert!(active_segment_covers_cue_action(set_in, 10_000, 40_000));
        assert!(!active_segment_covers_cue_action(whole, 10_000, 40_000));
        assert!(active_segment_covers_cue_action(
            PendingCueAction {
                mode: CueCutMode::WholeClip,
                start_ms: 12_000,
                end_ms: 33_000,
            },
            10_000,
            40_000
        ));
    }

    #[test]
    fn export_finished_verifies_clip_params_and_falls_back_to_store_when_in_library() {
        use super::{ExportFinishedEffect, ExportJobKind, finalize_export_finished};
        use crate::model::{Language, TorrentState};
        use std::sync::atomic::{AtomicBool, Ordering};

        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::with_root(tmp.path().to_path_buf()).unwrap();
        let info_hash = "0123456789abcdef0123456789abcdef01234567";

        let clip = ClipRecord {
            id: "clip-1".to_string(),
            title: "Clip".to_string(),
            start_ms: 10_000,
            end_ms: 20_000,
            audio_stream_index: 1,
            exported_mp4_path: Some(tmp.path().join("old.mp4")),
            export_outdated: true,
            copied_to_clipboard: false,
            updated_at: Utc::now(),
        };
        let state = TorrentState {
            info_hash: info_hash.to_string(),
            videos: vec![VideoFileState {
                file_id: 7,
                relative_path: PathBuf::from("movie.mkv"),
                size_bytes: 1_000_000,
                probe: None,
                selected_subtitle_file_id: None,
                selected_embedded_subtitle_index: None,
                is_fully_downloaded: false,
                segments: vec![],
                clips: vec![clip],
            }],
        };
        store.save_torrent_state(&state).unwrap();

        // 1. Param mismatch on Export does NOT clear export_outdated or overwrite path.
        let mut mem_state = state.clone();
        let effect = finalize_export_finished(
            Some(&mut mem_state),
            &store,
            Language::En,
            ExportJobKind::Export,
            info_hash,
            7,
            "clip-1",
            10_000,
            25_000, // mismatched end_ms
            1,
            tmp.path().join("new.mp4"),
            |_| Ok(()),
        );
        assert_eq!(effect, ExportFinishedEffect::None);
        assert!(mem_state.videos[0].clips[0].export_outdated);
        assert_eq!(
            mem_state.videos[0].clips[0].exported_mp4_path,
            Some(tmp.path().join("old.mp4"))
        );

        // 2. Fallback to ProjectStore when torrent_state is None (e.g. navigated to Library):
        // Clipboard job copies to OS clipboard, sets copied_to_clipboard=true, persists, and keeps cache file.
        std::fs::create_dir_all(store.clipboard_cache_dir()).unwrap();
        let cache_file = store.clipboard_clip_path("clip-1");
        std::fs::write(&cache_file, b"mp4-bytes").unwrap();
        let copied_called = AtomicBool::new(false);

        let clip_effect = finalize_export_finished(
            None,
            &store,
            Language::En,
            ExportJobKind::Clipboard,
            info_hash,
            7,
            "clip-1",
            10_000,
            20_000,
            1,
            cache_file.clone(),
            |p| {
                assert_eq!(p, cache_file);
                copied_called.store(true, Ordering::SeqCst);
                Ok(())
            },
        );
        assert_eq!(clip_effect, ExportFinishedEffect::CopiedToClipboardToast);
        assert!(copied_called.load(Ordering::SeqCst));
        assert!(cache_file.is_file());
        let reloaded = store.load_torrent_state(info_hash).unwrap();
        assert!(reloaded.videos[0].clips[0].copied_to_clipboard);

        // 3. Export fallback persists exported_mp4_path and clears export_outdated when torrent_state is different.
        let mut other_state = TorrentState {
            info_hash: "ffffffffffffffffffffffffffffffffffffffff".to_string(),
            videos: vec![],
        };
        let exported_path = tmp.path().join("final.mp4");
        let export_effect = finalize_export_finished(
            Some(&mut other_state),
            &store,
            Language::En,
            ExportJobKind::Export,
            info_hash,
            7,
            "clip-1",
            10_000,
            20_000,
            1,
            exported_path.clone(),
            |_| Ok(()),
        );
        assert_eq!(export_effect, ExportFinishedEffect::None);
        let reloaded_after_export = store.load_torrent_state(info_hash).unwrap();
        let saved_clip = &reloaded_after_export.videos[0].clips[0];
        assert_eq!(saved_clip.exported_mp4_path, Some(exported_path));
        assert!(!saved_clip.export_outdated);
        assert!(!saved_clip.copied_to_clipboard);
        assert!(!cache_file.exists());

        // 4. Missing clip in stored state deletes freshly rendered clipboard cache file without copying.
        let orphan_cache = store.clipboard_clip_path("missing-clip");
        std::fs::write(&orphan_cache, b"orphan").unwrap();
        let orphan_copied = AtomicBool::new(false);
        let missing_effect = finalize_export_finished(
            None,
            &store,
            Language::En,
            ExportJobKind::Clipboard,
            info_hash,
            7,
            "missing-clip",
            10_000,
            20_000,
            1,
            orphan_cache.clone(),
            |_| {
                orphan_copied.store(true, Ordering::SeqCst);
                Ok(())
            },
        );
        assert_eq!(missing_effect, ExportFinishedEffect::None);
        assert!(!orphan_copied.load(Ordering::SeqCst));
        assert!(!orphan_cache.exists());
    }

    #[test]
    fn preview_seek_guard_ignores_stale_positions_and_clears_on_eof() {
        use super::{handle_preview_playback_state_changed, process_preview_position};
        use crate::ui::player_view::{PlayerUiState, PreviewAction};

        let mut ui = PlayerUiState::default();
        ui.clip_start_ms = 10_000;
        ui.clip_end_ms = 15_000;
        ui.preview_playing = true;
        ui.preview_loop = true;
        ui.awaiting_preview_seek = true;

        // Stale queued frames >= clip_end_ms while awaiting seek must not trigger duplicate LoopTo.
        assert_eq!(process_preview_position(&mut ui, 15_020), PreviewAction::None);
        assert!(ui.awaiting_preview_seek);
        assert!(ui.preview_playing);

        // Stale PlaybackStateChanged { playing: false } while awaiting seek does not drop preview_playing.
        handle_preview_playback_state_changed(&mut ui, false);
        assert!(ui.preview_playing);

        // Once a frame < clip_end_ms arrives, guard clears.
        assert_eq!(process_preview_position(&mut ui, 10_040), PreviewAction::None);
        assert!(!ui.awaiting_preview_seek);

        // Subsequent frame >= clip_end_ms triggers LoopTo.
        assert_eq!(
            process_preview_position(&mut ui, 15_005),
            PreviewAction::LoopTo(10_000)
        );

        // Reaching EOF before clip_end_ms clears preview_playing when not awaiting a loop seek.
        handle_preview_playback_state_changed(&mut ui, false);
        assert!(!ui.preview_playing);
    }
}
