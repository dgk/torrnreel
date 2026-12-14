use crate::media_player::{MediaPlayerHandle, PlayerCommand, PlayerEvent};
use crate::model::{
    ActiveDownloadTask, AppSettings, DownloadKind, DownloadStatus, TorrentEntry, TorrentSource,
    TorrentState, VideoFileState, VideoProbe,
};
use crate::project_store::ProjectStore;
use crate::subtitle_index::{self, SubtitleCue};
use crate::torrent_engine::{EngineEvent, OpenedTorrent, TorrentEngine};
use crate::ui::{self, SettingsDraft};
use chrono::Utc;
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

pub const FULL_DOWNLOAD_SEGMENT_ID: &str = "__full_video__";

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
    VideoProbed {
        info_hash: String,
        file_id: usize,
        probe: VideoProbe,
    },
    SubtitlesLoaded {
        info_hash: String,
        subtitle_file_id: usize,
        cues: Vec<SubtitleCue>,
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
    pub delete_cache_on_remove: HashSet<String>,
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
    pub active_subtitle_file_id: Option<usize>,
    pub probing_video_id: Option<usize>,
    pub banner_error: Option<String>,
    pub settings_open: bool,
    pub settings: AppSettings,
    pub settings_draft: SettingsDraft,
    engine_rx: UnboundedReceiver<EngineEvent>,
    ui_tx: UnboundedSender<AppAsyncEvent>,
    ui_rx: UnboundedReceiver<AppAsyncEvent>,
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
            delete_cache_on_remove: HashSet::new(),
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
            active_subtitle_file_id: None,
            probing_video_id: None,
            banner_error: None,
            settings_open: false,
            settings,
            settings_draft,
            engine_rx,
            ui_tx,
            ui_rx,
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
        match self.store.update_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
            }
            Err(err) => {
                self.banner_error = Some(format!("Failed to save settings: {err}"));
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
        self.opening_torrent = Some("Resolving magnet metadata...".to_string());
        self.spawn_open_source(TorrentSource::Magnet { uri: trimmed });
    }

    /// Opens a `.torrent` file asynchronously via `TorrentEngine`.
    pub fn open_torrent_file(&mut self, path: PathBuf) {
        if self.opening_torrent.is_some() {
            return;
        }
        self.banner_error = None;
        self.opening_torrent = Some(format!("Opening {}...", path.display()));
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
        self.opening_torrent = Some(format!("Opening {}...", entry.name));
        self.spawn_open_source(entry.source.clone());
    }

    fn spawn_open_source(&self, source: TorrentSource) {
        let engine = Arc::clone(&self.engine);
        let store = Arc::clone(&self.store);
        let ui_tx = self.ui_tx.clone();
        let repaint = self.repaint_trigger();

        self.rt.spawn(async move {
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
        let hash = info_hash.to_string();
        let repaint = self.repaint_trigger();

        self.delete_cache_on_remove.remove(&hash);

        self.rt.spawn(async move {
            let _ = engine.close_torrent(&hash).await;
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
        let _ = self.player.send(PlayerCommand::Pause);
        if let Some(opened) = self.opened_torrent.take() {
            let engine = Arc::clone(&self.engine);
            let hash = opened.info_hash;
            self.active_downloads.retain(|t| t.info_hash != hash);
            self.rt.spawn(async move {
                let _ = engine.close_torrent(&hash).await;
            });
        }
        self.torrent_state = None;
        self.active_video_id = None;
        self.active_segment_id = None;
        self.user_switched_manually = false;
        self.pending_single_open_task = None;
        self.active_subtitles.clear();
        self.active_subtitle_file_id = None;
        self.probing_video_id = None;
        self.texture = None;
        self.player_playing = false;
        self.player_position_ms = 0;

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
                let _ = self.player.send(PlayerCommand::Pause);
                self.player_playing = false;
                if let (Some(opened), Some(file_id)) = (&self.opened_torrent, self.active_video_id)
                {
                    self.engine
                        .set_currently_open_segment(&opened.info_hash, file_id, None);
                }
                self.active_video_id = None;
                self.active_segment_id = None;
                self.pending_single_open_task = None;
                self.active_subtitles.clear();
                self.active_subtitle_file_id = None;
                self.probing_video_id = None;
                self.texture = None;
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
        self.texture = None;
        self.player_playing = false;
        self.player_position_ms = 0;
        self.player_audio_track = 0;
        self.active_subtitles.clear();
        self.active_subtitle_file_id = None;
        self.screen = Screen::Player;

        let (need_probe, sub_file_id, fps, existing_local) = {
            let v_state = self
                .torrent_state
                .as_ref()
                .and_then(|s| s.videos.iter().find(|v| v.file_id == file_id));
            let need_probe = v_state.is_none_or(|v| v.probe.is_none());
            let fps = v_state
                .and_then(|v| v.probe.as_ref())
                .map_or(0.0, |p| p.fps);
            let sub_id = v_state.and_then(|v| v.selected_subtitle_file_id);

            let local_full = self
                .engine
                .local_file_path(&opened.info_hash, file_id)
                .map(|p| (FULL_DOWNLOAD_SEGMENT_ID.to_string(), p, 0u64));
            let first_segment = v_state.and_then(|v| {
                let seg_dir = self.store.segments_dir(&opened.info_hash);
                v.segments.iter().find_map(|seg| {
                    let path = seg_dir.join(&seg.file_name);
                    path.is_file()
                        .then(|| (seg.id.clone(), path, seg.start_ms))
                })
            });

            (need_probe, sub_id, fps, local_full.or(first_segment))
        };

        if let Some((seg_id, path, start_ms)) = existing_local {
            let track_seg_id = (seg_id != FULL_DOWNLOAD_SEGMENT_ID).then(|| seg_id.clone());
            self.engine
                .set_currently_open_segment(&opened.info_hash, file_id, track_seg_id);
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
        if let Some(sub_id) = sub_file_id {
            self.spawn_load_subtitles(opened.info_hash, sub_id);
        }
    }

    fn spawn_probe_video(&mut self, info_hash: String, file_id: usize) {
        self.probing_video_id = Some(file_id);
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
                    let _ = ui_tx.send(AppAsyncEvent::Error(format!(
                        "Failed to probe video metadata: {err:#}"
                    )));
                }
            }
            repaint();
        });
    }

    fn spawn_load_subtitles(&self, info_hash: String, subtitle_file_id: usize) {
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
                        subtitle_file_id,
                        cues,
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
                if self.pending_single_open_task.as_deref() == Some(task_id.as_str()) {
                    self.pending_single_open_task = None;
                }
                self.reload_opened_torrent_state(&info_hash);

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
                            || should_auto_open_segment(
                                self.active_segment_id.as_deref(),
                                open_when_ready,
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
                        let initial_pos = if outcome.currently_open_was_absorbed {
                            Some(self.player_position_ms)
                        } else {
                            Some(outcome.segment.start_ms)
                        };
                        let auto_play = outcome.currently_open_was_absorbed && self.player_playing;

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
                    }
                }
            }
            EngineEvent::TaskCancelled { task_id, .. } => {
                self.active_downloads.retain(|t| t.task_id != task_id);
                if self.pending_single_open_task.as_deref() == Some(task_id.as_str()) {
                    self.pending_single_open_task = None;
                }
            }
            EngineEvent::TaskFailed {
                task_id, error, ..
            } => {
                self.active_downloads.retain(|t| t.task_id != task_id);
                if self.pending_single_open_task.as_deref() == Some(task_id.as_str()) {
                    self.pending_single_open_task = None;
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

                if self
                    .opened_torrent
                    .as_ref()
                    .is_some_and(|t| t.info_hash == info_hash)
                    && self.active_video_id == Some(file_id)
                {
                    let fps = self
                        .active_video_state()
                        .and_then(|v| v.probe.as_ref())
                        .map_or(0.0, |p| p.fps);
                    let keep_pos = self.active_segment_id.as_ref().map(|_| self.player_position_ms);
                    let keep_playing = self.active_segment_id.is_some() && self.player_playing;
                    self.active_segment_id = Some(FULL_DOWNLOAD_SEGMENT_ID.to_string());
                    self.engine
                        .set_currently_open_segment(&info_hash, file_id, None);
                    let _ = self.player.send(PlayerCommand::LoadSegment {
                        path: local_path,
                        segment_start_ms: 0,
                        fps,
                        initial_global_ms: keep_pos.or(Some(0)),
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
            AppAsyncEvent::VideoProbed {
                info_hash,
                file_id,
                probe,
            } => {
                if self.probing_video_id == Some(file_id) {
                    self.probing_video_id = None;
                }
                if let Some(state) = self
                    .torrent_state
                    .as_mut()
                    .filter(|s| s.info_hash == info_hash)
                    && let Some(video) = state.videos.iter_mut().find(|v| v.file_id == file_id)
                {
                    video.probe = Some(probe);
                }
            }
            AppAsyncEvent::SubtitlesLoaded {
                info_hash,
                subtitle_file_id,
                cues,
            } => {
                if self
                    .opened_torrent
                    .as_ref()
                    .is_some_and(|t| t.info_hash == info_hash)
                {
                    self.active_subtitle_file_id = Some(subtitle_file_id);
                    self.active_subtitles = cues;
                }
            }
            AppAsyncEvent::FullDownloadError { task_id, error } => {
                self.active_downloads.retain(|t| t.task_id != task_id);
                self.banner_error = Some(error);
            }
            AppAsyncEvent::Error(msg) => {
                self.opening_torrent = None;
                self.probing_video_id = None;
                self.banner_error = Some(msg);
            }
        }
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
                self.player_position_ms = global_ms;
            }
            PlayerEvent::PositionUpdated(ms) => {
                self.player_position_ms = ms;
            }
            PlayerEvent::PlaybackStateChanged { playing } => {
                self.player_playing = playing;
            }
            PlayerEvent::StepFrameResult { landed_ms, .. } => {
                self.player_position_ms = landed_ms;
            }
            PlayerEvent::Error(msg) => {
                self.banner_error = Some(msg);
            }
        }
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

    fn render_player_placeholder(&mut self, ui: &mut egui::Ui) {
        let video_name = self
            .opened_torrent
            .as_ref()
            .and_then(|t| {
                let id = self.active_video_id?;
                t.files.iter().find(|f| f.file_id == id)
            })
            .map(|f| f.relative_path.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Unknown video".to_string());

        let mut go_back = false;
        let mut open_settings = false;
        ui.horizontal(|ui| {
            if ui.button("← Back").clicked() {
                go_back = true;
            }
            ui.heading(&video_name);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Settings").clicked() {
                    open_settings = true;
                }
            });
        });
        if go_back {
            self.back_from_player();
            return;
        }
        if open_settings {
            self.open_settings_modal();
        }

        ui.separator();
        if let Some(probe) = self.active_video_state().and_then(|v| v.probe.as_ref()) {
            ui.label(format!(
                "Duration: {} | Resolution: {}x{} | FPS: {:.2} | Audio tracks: {}",
                ui::format_ms(probe.duration_ms),
                probe.width,
                probe.height,
                probe.fps,
                probe.audio_tracks.len()
            ));
        } else if self.probing_video_id == self.active_video_id {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Probing video metadata...");
            });
        }
        ui.add_space(12.0);
        ui.label("Player workspace will be rendered here (Task 9).");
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
            egui::Panel::top("error_banner").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(egui::Color32::LIGHT_RED, format!("Error: {err_msg}"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Dismiss").clicked() {
                            self.banner_error = None;
                        }
                    });
                });
            });
        }

        egui::CentralPanel::default().show(ui, |ui| match self.screen {
            Screen::Library => ui::library_view::show(ui, self),
            Screen::Files => ui::files_view::show(ui, self),
            Screen::Player => self.render_player_placeholder(ui),
        });

        ui::show_settings_modal(&ctx, self);
    }

    fn on_exit(&mut self) {
        self.player.shutdown();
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
        Screen, back_screen_from_player, initial_screen_for_video_count, should_auto_open_segment,
        sync_opened_torrent_to_store,
    };
    use crate::model::{FileKind, TorrentFileInfo, TorrentSource};
    use crate::project_store::ProjectStore;
    use crate::torrent_engine::OpenedTorrent;
    use std::path::PathBuf;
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
}
