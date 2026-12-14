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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmbeddedSubtitleTrack {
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
    #[serde(default)]
    pub embedded_subtitle_tracks: Vec<EmbeddedSubtitleTrack>,
    #[serde(default)]
    pub subtitle_tracks_probed: bool,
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
    #[serde(default)]
    pub selected_embedded_subtitle_index: Option<usize>,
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
    #[serde(default)]
    pub show_subtitles_in_player: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            cache_dir_override: None,
            export_dir_override: None,
            initial_chunk_before_ms: 15_000,
            initial_chunk_after_ms: 30_000,
            expand_delta_ms: 30_000,
            show_subtitles_in_player: false,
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
