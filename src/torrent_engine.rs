use crate::chunk_cache;
use crate::model::{FileKind, TorrentFileInfo, TorrentSource, VideoFileState, VideoProbe};
use crate::project_store::ProjectStore;
use anyhow::{Context, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures::future::BoxFuture;
use librqbit::api::TorrentIdOrHash;
use librqbit::dht::{DhtPersistenceConfig, Id20};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, Api, DhtSessionConfig, Magnet,
    ManagedTorrent, Session, SessionOptions, SessionPersistenceConfig, TorrentStatsState,
    torrent_from_bytes,
};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_util::io::ReaderStream;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{debug, warn};
use uuid::Uuid;

const STREAM_READ_BUF_BYTES: usize = 65_536;
const MAX_SUBTITLE_BYTES: u64 = 64 * 1024 * 1024;
const DEFAULT_MAGNET_RESOLVE_TIMEOUT: Duration = Duration::from_secs(90);
const DEFAULT_SUBTITLE_READ_TIMEOUT: Duration = Duration::from_secs(30);
const FULL_DOWNLOAD_POLL_INTERVAL: Duration = Duration::from_millis(200);
const PROGRESS_EMIT_STEP: f32 = 0.005;
const STREAM_KEEPALIVE_GRACE: Duration = Duration::from_millis(1_500);
const STREAM_STALL_RECOVERY_AFTER: Duration = Duration::from_secs(15);
const STREAM_RECOVERY_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct TorrentEngineOptions {
    pub disable_dht: bool,
    pub disable_lsd: bool,
    pub disable_trackers: bool,
    pub magnet_resolve_timeout: Duration,
    pub subtitle_read_timeout: Duration,
}

impl Default for TorrentEngineOptions {
    fn default() -> Self {
        Self {
            disable_dht: false,
            disable_lsd: false,
            disable_trackers: false,
            magnet_resolve_timeout: DEFAULT_MAGNET_RESOLVE_TIMEOUT,
            subtitle_read_timeout: DEFAULT_SUBTITLE_READ_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenedTorrent {
    pub info_hash: String,
    pub name: String,
    pub source: TorrentSource,
    pub files: Vec<TorrentFileInfo>,
}

impl OpenedTorrent {
    pub fn video_files(&self) -> Vec<&TorrentFileInfo> {
        self.files
            .iter()
            .filter(|f| f.kind == FileKind::Video)
            .collect()
    }

    pub fn subtitle_files(&self) -> Vec<&TorrentFileInfo> {
        self.files
            .iter()
            .filter(|f| f.kind == FileKind::Subtitle)
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct ChunkDownloadRequest {
    pub info_hash: String,
    pub file_id: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    pub open_when_ready: bool,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct TorrentStatsSnapshot {
    pub download_speed_mbps: f64,
    pub upload_speed_mbps: f64,
    pub connected_peers: usize,
    pub progress_bytes: u64,
    pub total_bytes: u64,
    pub file_progress: Vec<u64>,
    pub total_pieces: u32,
    pub finished: bool,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    TaskProgress {
        task_id: String,
        info_hash: String,
        file_id: usize,
        progress: f32,
    },
    TaskCompleted {
        task_id: String,
        info_hash: String,
        file_id: usize,
        outcome: chunk_cache::ReconcileOutcome,
        open_when_ready: bool,
    },
    TaskCancelled {
        task_id: String,
        info_hash: String,
        file_id: usize,
    },
    TaskFailed {
        task_id: String,
        info_hash: String,
        file_id: usize,
        error: String,
    },
    FullDownloadCompleted {
        info_hash: String,
        file_id: usize,
        local_path: PathBuf,
    },
}

pub trait AsyncReadSeek: AsyncRead + AsyncSeek + Send + Unpin {}
impl<T: AsyncRead + AsyncSeek + Send + Unpin> AsyncReadSeek for T {}

pub struct OpenedMediaStream {
    pub reader: Box<dyn AsyncReadSeek>,
    pub len: u64,
    pub content_type: &'static str,
}

#[derive(Debug)]
pub enum StreamOpenError {
    NotFound(String),
    Internal(anyhow::Error),
}

pub trait MediaStreamSource: Send + Sync + 'static {
    fn open_stream(
        &self,
        torrent_id: &str,
        file_id: usize,
    ) -> BoxFuture<'static, Result<OpenedMediaStream, StreamOpenError>>;
}

#[derive(Default)]
struct FileKeepaliveEntry {
    active_streams: usize,
    generation: u64,
    keepalive: Option<Box<dyn AsyncReadSeek>>,
}

struct StreamCoordinator {
    session: Arc<Session>,
    runtime: tokio::runtime::Handle,
    torrents: Arc<Mutex<HashMap<String, ManagedEntry>>>,
    torrent_op_locks: Arc<AsyncLockMap<String>>,
    files: Mutex<HashMap<(String, usize), FileKeepaliveEntry>>,
    last_recovery_at: Mutex<HashMap<String, Instant>>,
    shutdown: CancellationToken,
}

fn current_file_have_bytes(handle: &ManagedTorrent, file_id: usize) -> u64 {
    handle
        .stats()
        .file_progress
        .get(file_id)
        .copied()
        .unwrap_or(0)
}

fn is_stream_file_finished(handle: &ManagedTorrent, file_id: usize) -> bool {
    let metadata = handle.metadata.load();
    let Some(meta) = metadata.as_ref() else {
        return false;
    };
    let Some(fi) = meta.file_infos.get(file_id) else {
        return false;
    };
    current_file_have_bytes(handle, file_id) >= fi.len
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TorrentPeerActivity {
    live: u32,
    connecting: u32,
    queued: u32,
    not_needed: u32,
}

impl TorrentPeerActivity {
    fn is_empty(self) -> bool {
        self.live == 0 && self.connecting == 0 && self.queued == 0 && self.not_needed == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StallBaseline {
    have_bytes: u64,
    fetched_bytes: u64,
}

fn current_fetched_bytes(handle: &ManagedTorrent) -> u64 {
    handle
        .live()
        .map(|l| l.stats_snapshot().fetched_bytes)
        .unwrap_or(0)
}

fn live_peer_activity(handle: &ManagedTorrent) -> Option<TorrentPeerActivity> {
    handle.live().map(|l| {
        let peers = l.stats_snapshot().peer_stats;
        TorrentPeerActivity {
            live: peers.live,
            connecting: peers.connecting,
            queued: peers.queued,
            not_needed: peers.not_needed,
        }
    })
}

fn should_trigger_stall_recovery(
    baseline: StallBaseline,
    current_have_bytes: u64,
    current_fetched_bytes: u64,
    connecting_peers: u32,
) -> bool {
    current_have_bytes <= baseline.have_bytes
        && current_fetched_bytes == baseline.fetched_bytes
        && connecting_peers == 0
}

fn should_recover_for_idle_stream(handle: &ManagedTorrent, file_id: usize) -> bool {
    let stats = handle.stats();
    matches!(stats.state, TorrentStatsState::Live)
        && !handle.is_paused()
        && stats.finished
        && !is_stream_file_finished(handle, file_id)
}

impl StreamCoordinator {
    async fn recover_torrent_locked(&self, hash: &str, handle: &Arc<ManagedTorrent>) -> bool {
        let within_cooldown = {
            let guard = self
                .last_recovery_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .get(hash)
                .is_some_and(|ts| ts.elapsed() < STREAM_RECOVERY_COOLDOWN)
        };
        if within_cooldown {
            return false;
        }
        if !matches!(handle.stats().state, TorrentStatsState::Live) || handle.is_paused() {
            return false;
        }
        if self.session.pause(handle).await.is_ok() {
            let _ = self.session.unpause(handle).await;
            self.last_recovery_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(hash.to_string(), Instant::now());
            return true;
        }
        false
    }

    async fn ensure_keepalive(&self, hash: &str, handle: &Arc<ManagedTorrent>, file_id: usize) {
        let has_keepalive = self
            .files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(hash.to_string(), file_id))
            .is_some_and(|e| e.keepalive.is_some());
        if has_keepalive
            || is_stream_file_finished(handle, file_id)
            || handle.is_paused()
            || self.shutdown.is_cancelled()
        {
            return;
        }
        if let Ok(mut ka) = handle.clone().stream(file_id).await {
            let _ = ka.seek(SeekFrom::End(0)).await;
            let mut discarded = None;
            {
                let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = files.get_mut(&(hash.to_string(), file_id))
                    && !self.shutdown.is_cancelled()
                    && entry.keepalive.is_none()
                {
                    entry.keepalive = Some(Box::new(ka));
                } else {
                    discarded = Some(ka);
                }
            }
            drop(discarded);
        }
    }

    async fn recover_if_stalled(&self, hash: &str, handle: &Arc<ManagedTorrent>, file_id: usize) {
        if self.shutdown.is_cancelled() {
            return;
        }
        let op_lock = torrent_op_lock_for(&self.torrent_op_locks, hash);
        let _op_guard = op_lock.lock().await;
        let still_open = self
            .torrents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(hash);
        if !still_open || self.shutdown.is_cancelled() || is_stream_file_finished(handle, file_id) {
            return;
        }
        self.recover_torrent_locked(hash, handle).await;
    }

    async fn prepare_stream(
        self: &Arc<Self>,
        hash: &str,
        handle: &Arc<ManagedTorrent>,
        file_id: usize,
    ) -> StreamActivityGuard {
        let (needs_idle_recovery, needs_keepalive) = {
            let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
            let entry = files.entry((hash.to_string(), file_id)).or_default();
            let idle = entry.active_streams == 0 && entry.keepalive.is_none();
            let no_ka = entry.keepalive.is_none();
            entry.active_streams += 1;
            entry.generation = entry.generation.wrapping_add(1);
            (idle, no_ka)
        };
        let guard = StreamActivityGuard {
            coordinator: Arc::clone(self),
            hash: hash.to_string(),
            file_id,
        };

        if needs_idle_recovery || needs_keepalive {
            let op_lock = torrent_op_lock_for(&self.torrent_op_locks, hash);
            let _op_guard = op_lock.lock().await;
            let still_open = self
                .torrents
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(hash);
            if still_open && !self.shutdown.is_cancelled() {
                let had_keepalive = self
                    .files
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&(hash.to_string(), file_id))
                    .is_some_and(|e| e.keepalive.is_some());

                // Open keepalive stream before any recovery so librqbit sets streams non-empty
                // and wakes any not_needed peers without tearing down active peer state.
                self.ensure_keepalive(hash, handle, file_id).await;

                if needs_idle_recovery
                    && !had_keepalive
                    && should_recover_for_idle_stream(handle, file_id)
                    && live_peer_activity(handle).is_some_and(TorrentPeerActivity::is_empty)
                    && self.recover_torrent_locked(hash, handle).await
                {
                    let dropped = {
                        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
                        files
                            .get_mut(&(hash.to_string(), file_id))
                            .and_then(|e| e.keepalive.take())
                    };
                    drop(dropped);
                    self.ensure_keepalive(hash, handle, file_id).await;
                }
            }
        }

        guard
    }

    fn clear_torrent(&self, hash: &str) {
        let mut drained = Vec::new();
        {
            let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
            files.retain(|(h, _), entry| {
                if h == hash {
                    if let Some(ka) = entry.keepalive.take() {
                        drained.push(ka);
                    }
                    false
                } else {
                    true
                }
            });
        }
        self.last_recovery_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(hash);
        drop(drained);
    }

    fn clear_all(&self) {
        let mut drained = Vec::new();
        {
            let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
            for (_, mut entry) in files.drain() {
                if let Some(ka) = entry.keepalive.take() {
                    drained.push(ka);
                }
            }
        }
        self.last_recovery_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        drop(drained);
    }
}

struct StreamActivityGuard {
    coordinator: Arc<StreamCoordinator>,
    hash: String,
    file_id: usize,
}

impl Drop for StreamActivityGuard {
    fn drop(&mut self) {
        let mut spawn_gen = None;
        let mut dropped_keepalive = None;
        {
            let mut files = self
                .coordinator
                .files
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let key = (self.hash.clone(), self.file_id);
            if let Some(entry) = files.get_mut(&key) {
                entry.active_streams = entry.active_streams.saturating_sub(1);
                entry.generation = entry.generation.wrapping_add(1);
                if entry.active_streams == 0 {
                    if self.coordinator.shutdown.is_cancelled() || entry.keepalive.is_none() {
                        dropped_keepalive = entry.keepalive.take();
                        files.remove(&key);
                    } else {
                        spawn_gen = Some(entry.generation);
                    }
                }
            }
        }
        drop(dropped_keepalive);

        if let Some(expected_gen) = spawn_gen {
            let coordinator = Arc::clone(&self.coordinator);
            let hash = self.hash.clone();
            let file_id = self.file_id;
            self.coordinator.runtime.spawn(async move {
                tokio::select! {
                    _ = coordinator.shutdown.cancelled() => {}
                    _ = tokio::time::sleep(STREAM_KEEPALIVE_GRACE) => {}
                }
                let mut dropped = None;
                {
                    let mut files = coordinator.files.lock().unwrap_or_else(|e| e.into_inner());
                    let key = (hash, file_id);
                    if let Some(entry) = files.get_mut(&key)
                        && (coordinator.shutdown.is_cancelled()
                            || (entry.active_streams == 0 && entry.generation == expected_gen))
                    {
                        dropped = entry.keepalive.take();
                        if entry.active_streams == 0 {
                            files.remove(&key);
                        }
                    }
                }
                drop(dropped);
            });
        }
    }
}

struct TrackedMediaStream {
    inner: Box<dyn AsyncReadSeek>,
    coordinator: Arc<StreamCoordinator>,
    hash: String,
    file_id: usize,
    handle: Arc<ManagedTorrent>,
    _activity: StreamActivityGuard,
    stall_sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    stall_baseline: Option<StallBaseline>,
    recovery_fut: Option<BoxFuture<'static, ()>>,
}

impl AsyncRead for TrackedMediaStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if let Some(fut) = &mut self.recovery_fut {
            match fut.as_mut().poll(cx) {
                Poll::Ready(()) => {
                    self.recovery_fut = None;
                    self.stall_sleep = None;
                    self.stall_baseline = None;
                }
                Poll::Pending => return Poll::Pending,
            }
        }

        match Pin::new(&mut *self.inner).poll_read(cx, buf) {
            Poll::Ready(res) => {
                self.stall_sleep = None;
                self.stall_baseline = None;
                Poll::Ready(res)
            }
            Poll::Pending => {
                if !self.handle.is_paused() && !is_stream_file_finished(&self.handle, self.file_id)
                {
                    let baseline = match self.stall_baseline {
                        Some(b) => b,
                        None => {
                            let b = StallBaseline {
                                have_bytes: current_file_have_bytes(&self.handle, self.file_id),
                                fetched_bytes: current_fetched_bytes(&self.handle),
                            };
                            self.stall_baseline = Some(b);
                            b
                        }
                    };
                    let sleep = self
                        .stall_sleep
                        .get_or_insert_with(|| Box::pin(tokio::time::sleep(STREAM_STALL_RECOVERY_AFTER)));
                    if sleep.as_mut().poll(cx).is_ready() {
                        let current_have = current_file_have_bytes(&self.handle, self.file_id);
                        let current_fetched = current_fetched_bytes(&self.handle);
                        let connecting_peers =
                            live_peer_activity(&self.handle).map_or(0, |p| p.connecting);
                        self.stall_sleep = None;
                        if should_trigger_stall_recovery(
                            baseline,
                            current_have,
                            current_fetched,
                            connecting_peers,
                        ) {
                            self.stall_baseline = None;
                            let coordinator = Arc::clone(&self.coordinator);
                            let hash = self.hash.clone();
                            let handle = Arc::clone(&self.handle);
                            let file_id = self.file_id;
                            let mut fut: BoxFuture<'static, ()> = Box::pin(async move {
                                coordinator
                                    .recover_if_stalled(&hash, &handle, file_id)
                                    .await;
                            });
                            if fut.as_mut().poll(cx).is_pending() {
                                self.recovery_fut = Some(fut);
                            } else {
                                cx.waker().wake_by_ref();
                            }
                        } else {
                            self.stall_baseline = Some(StallBaseline {
                                have_bytes: current_have,
                                fetched_bytes: current_fetched,
                            });
                            cx.waker().wake_by_ref();
                        }
                    }
                } else {
                    self.stall_sleep = None;
                    self.stall_baseline = None;
                }
                Poll::Pending
            }
        }
    }
}

impl AsyncSeek for TrackedMediaStream {
    fn start_seek(
        mut self: Pin<&mut Self>,
        position: SeekFrom,
    ) -> std::io::Result<()> {
        Pin::new(&mut *self.inner).start_seek(position)
    }

    fn poll_complete(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<u64>> {
        Pin::new(&mut *self.inner).poll_complete(cx)
    }
}

struct LibrqbitStreamSource {
    api: Api,
    coordinator: Arc<StreamCoordinator>,
}

impl MediaStreamSource for LibrqbitStreamSource {
    fn open_stream(
        &self,
        torrent_id: &str,
        file_id: usize,
    ) -> BoxFuture<'static, Result<OpenedMediaStream, StreamOpenError>> {
        let api = self.api.clone();
        let coordinator = Arc::clone(&self.coordinator);
        let torrent_id = torrent_id.to_string();
        Box::pin(async move {
            let idx = TorrentIdOrHash::parse(&torrent_id)
                .map_err(|e| StreamOpenError::NotFound(format!("invalid torrent id: {e:#}")))?;
            let maybe_handle = coordinator.session.get(idx);
            let tracked = if let Some(handle) = maybe_handle {
                let hash = handle.info_hash().as_string().to_ascii_lowercase();
                let activity = coordinator.prepare_stream(&hash, &handle, file_id).await;
                Some((hash, handle, activity))
            } else {
                None
            };

            let stream = api.api_stream(idx, file_id).await.map_err(|e| {
                if e.status() == StatusCode::NOT_FOUND {
                    StreamOpenError::NotFound(e.to_string())
                } else {
                    StreamOpenError::Internal(anyhow::anyhow!("{e}"))
                }
            })?;
            let len = stream.len();
            let content_type = api
                .torrent_file_mime_type(idx, file_id)
                .unwrap_or("application/octet-stream");
            let reader: Box<dyn AsyncReadSeek> = match tracked {
                Some((hash, handle, activity)) => Box::new(TrackedMediaStream {
                    inner: Box::new(stream),
                    coordinator,
                    hash,
                    file_id,
                    handle,
                    _activity: activity,
                    stall_sleep: None,
                    stall_baseline: None,
                    recovery_fut: None,
                }),
                None => Box::new(stream),
            };
            Ok(OpenedMediaStream {
                reader,
                len,
                content_type,
            })
        })
    }
}

/// Parses an HTTP `Range: bytes=...` header into half-open `[start, end_excl)` bounds.
pub fn parse_byte_range(header_value: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = header_value.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (start_str, end_str) = spec.split_once('-')?;
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        return Some((start, total_len));
    }

    let start: u64 = start_str.parse().ok()?;
    if start >= total_len {
        return None;
    }
    if end_str.is_empty() {
        return Some((start, total_len));
    }

    let end_inclusive: u64 = end_str.parse().ok()?;
    if end_inclusive < start {
        return None;
    }
    let end_excl = end_inclusive.saturating_add(1).min(total_len);
    Some((start, end_excl))
}

#[derive(Clone)]
struct StreamRouterState {
    source: Arc<dyn MediaStreamSource>,
    shutdown: CancellationToken,
}

/// Builds the embedded `axum` router serving `GET/HEAD /torrents/{id}/stream/{file_id}` with `206 Partial Content`.
pub fn build_stream_router(source: Arc<dyn MediaStreamSource>) -> Router {
    build_stream_router_with_shutdown(source, CancellationToken::new())
}

fn build_stream_router_with_shutdown(
    source: Arc<dyn MediaStreamSource>,
    shutdown: CancellationToken,
) -> Router {
    let state = StreamRouterState { source, shutdown };
    Router::new()
        .route("/torrents/{id}/stream/{file_id}", get(handle_stream_file))
        .route(
            "/torrents/{id}/stream/{file_id}/{*filename}",
            get(handle_stream_file),
        )
        .with_state(state)
}

async fn handle_stream_file(
    State(state): State<StreamRouterState>,
    method: Method,
    AxumPath(params): AxumPath<(String, usize)>,
    headers: HeaderMap,
) -> Response {
    let (id, file_id) = params;
    let mut opened = match state.source.open_stream(&id, file_id).await {
        Ok(s) => s,
        Err(StreamOpenError::NotFound(msg)) => return (StatusCode::NOT_FOUND, msg).into_response(),
        Err(StreamOpenError::Internal(err)) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}")).into_response();
        }
    };

    let total_len = opened.len;
    let mut out_headers = HeaderMap::new();
    out_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    out_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(opened.content_type),
    );

    if let Some(range_raw) = headers.get(header::RANGE) {
        let Ok(range_str) = range_raw.to_str() else {
            return unsatisfiable_range_response(total_len);
        };
        let Some((start, end_excl)) = parse_byte_range(range_str, total_len) else {
            return unsatisfiable_range_response(total_len);
        };

        let to_take = end_excl - start;
        out_headers.insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&to_take.to_string()).unwrap(),
        );
        out_headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{}/{total_len}", end_excl - 1)).unwrap(),
        );

        if method == Method::HEAD {
            return (StatusCode::PARTIAL_CONTENT, out_headers, Body::empty()).into_response();
        }

        if let Err(err) = opened.reader.seek(SeekFrom::Start(start)).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("stream seek failed: {err}"),
            )
                .into_response();
        }

        let limited = CancellableStreamReader::new(
            Box::new(opened.reader.take(to_take)),
            state.shutdown.clone(),
        );
        let stream = ReaderStream::with_capacity(limited, STREAM_READ_BUF_BYTES);
        return (
            StatusCode::PARTIAL_CONTENT,
            out_headers,
            Body::from_stream(stream),
        )
            .into_response();
    }

    out_headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&total_len.to_string()).unwrap(),
    );
    if method == Method::HEAD {
        return (StatusCode::OK, out_headers, Body::empty()).into_response();
    }

    let reader = CancellableStreamReader::new(opened.reader, state.shutdown.clone());
    let stream = ReaderStream::with_capacity(reader, STREAM_READ_BUF_BYTES);
    (StatusCode::OK, out_headers, Body::from_stream(stream)).into_response()
}

fn unsatisfiable_range_response(total_len: u64) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
        headers.insert(header::CONTENT_RANGE, val);
    }
    (StatusCode::RANGE_NOT_SATISFIABLE, headers, Body::empty()).into_response()
}

struct CancellableStreamReader {
    inner: Box<dyn AsyncRead + Send + Unpin>,
    shutdown: CancellationToken,
}

impl CancellableStreamReader {
    fn new(inner: Box<dyn AsyncRead + Send + Unpin>, shutdown: CancellationToken) -> Self {
        Self { inner, shutdown }
    }
}

impl AsyncRead for CancellableStreamReader {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.shutdown.is_cancelled() {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "torrent engine shutting down",
            )));
        }
        std::pin::Pin::new(&mut *self.inner).poll_read(cx, buf)
    }
}

/// Computes the `only_files` index set keeping all `Subtitle` files and explicitly requested `full_video_ids`.
pub fn compute_only_files_set(
    files: &[TorrentFileInfo],
    full_video_ids: &HashSet<usize>,
) -> HashSet<usize> {
    files
        .iter()
        .filter(|f| {
            f.kind == FileKind::Subtitle
                || (f.kind == FileKind::Video && full_video_ids.contains(&f.file_id))
        })
        .map(|f| f.file_id)
        .collect()
}

struct ActiveFullDownload {
    run_id: Uuid,
    cancel: CancellationToken,
}

struct ManagedEntry {
    handle: Arc<ManagedTorrent>,
    files: Vec<TorrentFileInfo>,
    full_video_ids: HashSet<usize>,
    fully_downloaded_video_ids: HashSet<usize>,
    full_download_tasks: HashMap<usize, ActiveFullDownload>,
}

enum TaskKindHandle {
    Chunk {
        info_hash: String,
        file_id: usize,
        cancel: CancellationToken,
    },
    FullDownload {
        info_hash: String,
        file_id: usize,
        run_id: Uuid,
        cancel: CancellationToken,
    },
}

type AsyncLockMap<K> = Mutex<HashMap<K, Arc<tokio::sync::Mutex<()>>>>;
type RepaintCallbackSlot = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;

pub struct TorrentEngine {
    store: Arc<ProjectStore>,
    session: Arc<Session>,
    runtime: tokio::runtime::Handle,
    stream_port: u16,
    options: TorrentEngineOptions,
    torrents: Arc<Mutex<HashMap<String, ManagedEntry>>>,
    torrent_op_locks: Arc<AsyncLockMap<String>>,
    stream_coordinator: Arc<StreamCoordinator>,
    reconcile_locks: AsyncLockMap<(String, usize)>,
    currently_open_segments: Arc<Mutex<HashMap<(String, usize), String>>>,
    task_tokens: Arc<Mutex<HashMap<String, TaskKindHandle>>>,
    subscribers: Arc<Mutex<Vec<UnboundedSender<EngineEvent>>>>,
    repaint_cb: RepaintCallbackSlot,
    shutdown_token: CancellationToken,
    _shutdown_drop_guard: DropGuard,
}

impl TorrentEngine {
    /// Creates a new `TorrentEngine` backed by a shared `librqbit::Session` and embedded HTTP `Range` server.
    pub async fn new(store: Arc<ProjectStore>) -> anyhow::Result<Self> {
        Self::new_with_options(store, TorrentEngineOptions::default()).await
    }

    /// Creates a new `TorrentEngine` with custom session/timeout options (useful in tests).
    pub async fn new_with_options(
        store: Arc<ProjectStore>,
        options: TorrentEngineOptions,
    ) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Handle::current();
        let torrents_root = store.torrents_root();
        std::fs::create_dir_all(&torrents_root)?;

        let dht = if options.disable_dht {
            None
        } else {
            Some(DhtSessionConfig {
                persistence: Some(DhtPersistenceConfig {
                    config_filename: Some(store.root().join("dht.json")),
                    dump_interval: None,
                }),
                ..Default::default()
            })
        };

        let session_opts = SessionOptions {
            dht,
            disable_local_service_discovery: options.disable_lsd,
            disable_trackers: options.disable_trackers,
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(store.root().join("librqbit_session")),
            }),
            ..Default::default()
        };

        let session = Session::new_with_opts(torrents_root, session_opts)
            .await
            .context("failed to initialize librqbit session")?;

        let shutdown_token = CancellationToken::new();
        let shutdown_drop_guard = shutdown_token.clone().drop_guard();

        let torrents = Arc::new(Mutex::new(HashMap::new()));
        let torrent_op_locks = Arc::new(Mutex::new(HashMap::new()));
        let stream_coordinator = Arc::new(StreamCoordinator {
            session: session.clone(),
            runtime: runtime.clone(),
            torrents: Arc::clone(&torrents),
            torrent_op_locks: Arc::clone(&torrent_op_locks),
            files: Mutex::new(HashMap::new()),
            last_recovery_at: Mutex::new(HashMap::new()),
            shutdown: shutdown_token.clone(),
        });

        let api = Api::new(session.clone(), None, None);
        let router = build_stream_router_with_shutdown(
            Arc::new(LibrqbitStreamSource {
                api,
                coordinator: Arc::clone(&stream_coordinator),
            }),
            shutdown_token.clone(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("failed to bind embedded torrent HTTP stream listener")?;
        let stream_port = listener.local_addr()?.port();

        let server_shutdown = shutdown_token.clone();
        runtime.spawn(async move {
            let server = axum::serve(listener, router).with_graceful_shutdown(async move {
                server_shutdown.cancelled().await;
            });
            if let Err(err) = server.await {
                warn!("embedded torrent HTTP stream server exited with error: {err:#}");
            }
        });

        Ok(Self {
            store,
            session,
            runtime,
            stream_port,
            options,
            torrents,
            torrent_op_locks,
            stream_coordinator,
            reconcile_locks: Mutex::new(HashMap::new()),
            currently_open_segments: Arc::new(Mutex::new(HashMap::new())),
            task_tokens: Arc::new(Mutex::new(HashMap::new())),
            subscribers: Arc::new(Mutex::new(Vec::new())),
            repaint_cb: Arc::new(Mutex::new(None)),
            shutdown_token,
            _shutdown_drop_guard: shutdown_drop_guard,
        })
    }

    pub fn store(&self) -> &Arc<ProjectStore> {
        &self.store
    }

    pub fn stream_port(&self) -> u16 {
        self.stream_port
    }

    pub fn classify_file(path: &Path) -> FileKind {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return FileKind::Other;
        };
        match ext.to_ascii_lowercase().as_str() {
            "mkv" | "mp4" | "avi" | "mov" | "webm" | "ts" | "m4v" => FileKind::Video,
            "srt" | "ass" | "ssa" => FileKind::Subtitle,
            _ => FileKind::Other,
        }
    }

    pub fn subscribe_events(&self) -> UnboundedReceiver<EngineEvent> {
        let (tx, rx) = unbounded_channel();
        let mut subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        subs.push(tx);
        rx
    }

    pub fn set_repaint_callback(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self.repaint_cb.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    pub fn set_currently_open_segment(
        &self,
        info_hash: &str,
        file_id: usize,
        segment_id: Option<String>,
    ) {
        let Ok(hash) = normalize_info_hash(info_hash) else {
            return;
        };
        let mut map = self
            .currently_open_segments
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(id) = segment_id {
            map.insert((hash, file_id), id);
        } else {
            map.remove(&(hash, file_id));
        }
    }

    pub fn stream_url(&self, info_hash: &str, file_id: usize) -> String {
        let normalized = normalize_info_hash(info_hash).unwrap_or_else(|_| info_hash.trim().to_ascii_lowercase());
        format!(
            "http://127.0.0.1:{}/torrents/{}/stream/{}",
            self.stream_port, normalized, file_id
        )
    }

    pub fn full_download_task_id(info_hash: &str, file_id: usize) -> String {
        let normalized = info_hash.trim().to_ascii_lowercase();
        format!("full:{normalized}:{file_id}")
    }

    pub fn is_full_download_active(&self, info_hash: &str, file_id: usize) -> bool {
        let Ok(hash) = normalize_info_hash(info_hash) else {
            return false;
        };
        let guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(&hash)
            .is_some_and(|e| e.full_download_tasks.contains_key(&file_id))
    }

    pub fn local_file_path(&self, info_hash: &str, file_id: usize) -> Option<PathBuf> {
        let hash = normalize_info_hash(info_hash).ok()?;
        let (handle, file_info, is_finalized_video) = {
            let guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.get(&hash)?;
            let file_info = entry.files.iter().find(|f| f.file_id == file_id)?.clone();
            let finalized = entry.fully_downloaded_video_ids.contains(&file_id);
            (entry.handle.clone(), file_info, finalized)
        };

        let output_folder = handle.output_folder().to_path_buf();
        let candidate = output_folder.join(&file_info.relative_path);
        if file_info.kind == FileKind::Video {
            if !is_finalized_video {
                return None;
            }
            if is_complete_file_on_disk(&output_folder, &file_info) {
                return Some(candidate);
            }
            // Finalized video is missing or incomplete on disk: clear state so user can re-download.
            {
                let mut guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = guard.get_mut(&hash) {
                    entry.fully_downloaded_video_ids.remove(&file_id);
                }
            }
            clear_finalized_video_in_store(&self.store, &hash, file_id);
            return None;
        }

        let stats = handle.stats();
        if matches!(
            stats.state,
            TorrentStatsState::Initializing { .. } | TorrentStatsState::Error
        ) {
            return None;
        }
        let have_bytes = stats.file_progress.get(file_id).copied().unwrap_or(0);
        if have_bytes < file_info.size_bytes {
            return None;
        }

        candidate.is_file().then_some(candidate)
    }

    pub fn torrent_stats(&self, info_hash: &str) -> Option<TorrentStatsSnapshot> {
        let hash = normalize_info_hash(info_hash).ok()?;
        let handle = {
            let guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&hash)?.handle.clone()
        };
        let stats = handle.stats();
        let total_pieces = handle
            .metadata
            .load()
            .as_ref()
            .map(|m| m.info.lengths().total_pieces())
            .unwrap_or(0);
        let (download_speed_mbps, upload_speed_mbps, connected_peers) = match &stats.live {
            Some(live) => (
                live.download_speed.mbps,
                live.upload_speed.mbps,
                live.snapshot.peer_stats.live as usize,
            ),
            None => (0.0, 0.0, 0),
        };
        Some(TorrentStatsSnapshot {
            download_speed_mbps,
            upload_speed_mbps,
            connected_peers,
            progress_bytes: stats.progress_bytes,
            total_bytes: stats.total_bytes,
            file_progress: stats.file_progress,
            total_pieces,
            finished: stats.finished,
        })
    }

    /// Returns the currently active `only_files` IDs for an opened torrent (primarily for diagnostics/tests).
    pub fn selected_file_ids(&self, info_hash: &str) -> Option<HashSet<usize>> {
        let hash = normalize_info_hash(info_hash).ok()?;
        let handle = {
            let guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&hash)?.handle.clone()
        };
        handle.only_files().map(|ids| ids.into_iter().collect())
    }

    /// Opens a `magnet:` URI, fetching metadata if needed and enabling only subtitle files by default.
    pub async fn open_magnet(&self, uri: &str) -> anyhow::Result<OpenedTorrent> {
        let trimmed = uri.trim();
        let magnet = Magnet::parse(trimmed).context("invalid magnet URI")?;
        let id20 = magnet
            .as_id20()
            .context("magnet link does not contain a BitTorrent v1 info_hash")?;
        let hash = id20.as_string().to_ascii_lowercase();
        let source = TorrentSource::Magnet {
            uri: trimmed.to_string(),
        };

        let op_lock = torrent_op_lock_for(&self.torrent_op_locks, &hash);
        let _op_guard = op_lock.lock().await;

        if !self.is_torrent_active_in_engine(&hash, id20) {
            let _ = self.store.cleanup_orphaned_tmp_segments(&hash);
        }

        if let Some(existing) = self.session.get(TorrentIdOrHash::Hash(id20)) {
            return self
                .register_existing_handle(&hash, existing, source)
                .await;
        }

        let stored_torrent = self.store.torrent_dir(&hash).join("source.torrent");
        if stored_torrent.is_file()
            && let Ok(cached_bytes) = tokio::fs::read(&stored_torrent).await
            && let Ok(opened) = self
                .add_torrent_bytes_and_register(&hash, id20, cached_bytes, source.clone(), None)
                .await
        {
            return Ok(opened);
        }

        let data_dir_str = self.ensure_data_dir_str(&hash)?;

        let list_only_resp = tokio::time::timeout(
            self.options.magnet_resolve_timeout,
            self.session.add_torrent(
                AddTorrent::from_url(trimmed),
                Some(AddTorrentOptions {
                    list_only: true,
                    paused: false,
                    only_files: Some(Vec::new()),
                    output_folder: Some(data_dir_str),
                    disable_trackers: self.options.disable_trackers,
                    ..Default::default()
                }),
            ),
        )
        .await
        .context("timed out resolving magnet metadata from peers/DHT")??;

        let list_only = match list_only_resp {
            AddTorrentResponse::ListOnly(resp) => resp,
            AddTorrentResponse::AlreadyManaged(_, handle)
            | AddTorrentResponse::Added(_, handle) => {
                return self
                    .register_existing_handle(&hash, handle, source)
                    .await;
            }
        };

        let raw_bytes = list_only.torrent_bytes.to_vec();
        if let Err(err) = self.store.save_torrent_bytes(&hash, &raw_bytes) {
            warn!(info_hash = %hash, "failed caching magnet torrent metadata: {err}");
        }
        let initial_peers = (!list_only.seen_peers.is_empty()).then_some(list_only.seen_peers);

        self.add_torrent_bytes_and_register(&hash, id20, raw_bytes, source, initial_peers)
            .await
    }

    async fn add_torrent_bytes_and_register(
        &self,
        hash: &str,
        id20: Id20,
        raw_bytes: Vec<u8>,
        source: TorrentSource,
        initial_peers: Option<Vec<SocketAddr>>,
    ) -> anyhow::Result<OpenedTorrent> {
        if let Some(existing) = self.session.get(TorrentIdOrHash::Hash(id20)) {
            return self.register_existing_handle(hash, existing, source).await;
        }

        let files = {
            let parsed = torrent_from_bytes(&raw_bytes)
                .with_context(|| format!("failed to parse cached torrent bytes for {hash}"))?;
            let validated_info = parsed.info.data.validate()?;
            classify_meta_files(&validated_info)
        };
        let initial_only_files: Vec<usize> =
            compute_only_files_set(&files, &HashSet::new()).into_iter().collect();
        let data_dir_str = self.ensure_data_dir_str(hash)?;

        let add_resp = self
            .session
            .add_torrent(
                AddTorrent::from_bytes(raw_bytes),
                Some(AddTorrentOptions {
                    paused: false,
                    overwrite: true,
                    only_files: Some(initial_only_files),
                    output_folder: Some(data_dir_str),
                    initial_peers,
                    disable_trackers: self.options.disable_trackers,
                    ..Default::default()
                }),
            )
            .await
            .context("failed to add torrent bytes to session")?;

        let handle = add_resp
            .into_handle()
            .context("unexpected list-only response when adding torrent bytes")?;

        self.register_existing_handle(hash, handle, source).await
    }

    /// Opens a `.torrent` file, copies it into `ProjectStore`, and enables only subtitle files by default.
    pub async fn open_torrent_file(&self, path: &Path) -> anyhow::Result<OpenedTorrent> {
        let raw_bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("failed to read torrent file: {}", path.display()))?;
        let id20 = {
            let parsed = torrent_from_bytes(&raw_bytes)
                .with_context(|| format!("failed to parse torrent file: {}", path.display()))?;
            let _validated_info = parsed.info.data.validate()?;
            parsed.info_hash
        };
        let hash = id20.as_string().to_ascii_lowercase();

        let op_lock = torrent_op_lock_for(&self.torrent_op_locks, &hash);
        let _op_guard = op_lock.lock().await;

        if !self.is_torrent_active_in_engine(&hash, id20) {
            let _ = self.store.cleanup_orphaned_tmp_segments(&hash);
        }

        let stored_path = self.store.torrent_dir(&hash).join("source.torrent");
        let stored_path = if paths_refer_to_same_file(path, &stored_path) {
            stored_path
        } else {
            self.store.copy_torrent_file(&hash, path)?
        };

        let source = TorrentSource::TorrentFile {
            original_path: path.to_path_buf(),
            stored_path,
        };

        self.add_torrent_bytes_and_register(&hash, id20, raw_bytes, source, None)
            .await
    }

    async fn register_existing_handle(
        &self,
        hash: &str,
        handle: Arc<ManagedTorrent>,
        source: TorrentSource,
    ) -> anyhow::Result<OpenedTorrent> {
        handle
            .wait_until_initialized()
            .await
            .context("torrent initialization failed")?;

        let (name, files) = handle.with_metadata(|meta| {
            let files: Vec<TorrentFileInfo> = meta
                .file_infos
                .iter()
                .enumerate()
                .filter_map(|(file_id, fi)| {
                    if fi.attrs.padding {
                        return None;
                    }
                    Some(TorrentFileInfo {
                        file_id,
                        kind: Self::classify_file(&fi.relative_filename),
                        relative_path: fi.relative_filename.clone(),
                        size_bytes: fi.len,
                    })
                })
                .collect();
            let name = handle
                .name()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| format!("torrent_{}", &hash[..hash.len().min(8)]));
            (name, files)
        })?;

        let output_folder = handle.output_folder().to_path_buf();
        let pers_fully_downloaded: HashSet<usize> = tokio::task::spawn_blocking({
            let store = self.store.clone();
            let hash = hash.to_string();
            let files = files.clone();
            move || verify_finalized_videos_on_disk(&store, &hash, &output_folder, &files)
        })
        .await
        .unwrap_or_default();

        let desired_only_files = {
            let mut guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .entry(hash.to_string())
                .or_insert_with(|| ManagedEntry {
                    handle: handle.clone(),
                    files: files.clone(),
                    full_video_ids: HashSet::new(),
                    fully_downloaded_video_ids: pers_fully_downloaded.clone(),
                    full_download_tasks: HashMap::new(),
                });
            entry.handle = handle.clone();
            entry.files = files.clone();
            entry.fully_downloaded_video_ids = pers_fully_downloaded;
            compute_only_files_set(&entry.files, &entry.full_video_ids)
        };

        let current_only_files: Option<HashSet<usize>> =
            handle.only_files().map(|v| v.into_iter().collect());
        if current_only_files.as_ref() != Some(&desired_only_files) {
            self.session
                .update_only_files(&handle, &desired_only_files)
                .await
                .context("failed to update only_files for torrent")?;
        }

        if handle.is_paused() {
            self.session.unpause(&handle).await?;
        }

        Ok(OpenedTorrent {
            info_hash: hash.to_string(),
            name,
            source,
            files,
        })
    }

    /// Reads the full byte contents of a subtitle file from disk or via on-demand `librqbit` stream.
    pub async fn read_subtitle_bytes(
        &self,
        info_hash: &str,
        file_id: usize,
    ) -> anyhow::Result<Vec<u8>> {
        let hash = normalize_info_hash(info_hash)?;
        let (handle, file_info) = self.get_handle_and_file(&hash, file_id)?;
        if file_info.size_bytes > MAX_SUBTITLE_BYTES {
            bail!(
                "refusing to load oversized file ({} bytes) into memory as subtitle",
                file_info.size_bytes
            );
        }

        if let Some(path) = self.local_file_path(&hash, file_id) {
            return tokio::fs::read(&path)
                .await
                .with_context(|| format!("failed reading subtitle file {}", path.display()));
        }

        handle.wait_until_initialized().await?;
        let mut stream = handle
            .stream(file_id)
            .await
            .with_context(|| format!("failed opening stream for subtitle file {file_id}"))?;

        let mut buf = Vec::with_capacity(file_info.size_bytes as usize);
        tokio::time::timeout(
            self.options.subtitle_read_timeout,
            stream.read_to_end(&mut buf),
        )
        .await
        .with_context(|| format!("timed out downloading subtitle file {file_id}"))?
        .with_context(|| format!("failed reading subtitle stream for file {file_id}"))?;

        Ok(buf)
    }

    /// Probes a video file (from local full file if complete, else via HTTP `Range` stream) and persists `VideoProbe`.
    pub async fn probe_video_file(
        &self,
        info_hash: &str,
        file_id: usize,
    ) -> anyhow::Result<VideoProbe> {
        let hash = normalize_info_hash(info_hash)?;
        let (_, file_info) = self.get_handle_and_file(&hash, file_id)?;
        if file_info.kind != FileKind::Video {
            bail!("file_id {file_id} is not a video file");
        }

        let input_source = self
            .local_file_path(&hash, file_id)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.stream_url(&hash, file_id));

        let probe = tokio::task::spawn_blocking(move || chunk_cache::probe_video(&input_source))
            .await
            .context("probe task panicked")??;

        let lock = self.reconcile_lock_for(&hash, file_id);
        let _guard = lock.lock().await;
        let store = self.store.clone();
        let hash_clone = hash.clone();
        let probe_clone = probe.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let mut state = store.load_torrent_state(&hash_clone)?;
            let video = ensure_video_state_mut(&mut state, &file_info);
            video.probe = Some(probe_clone);
            store.save_torrent_state(&state)?;
            Ok(())
        })
        .await
        .context("save probe task panicked")??;

        Ok(probe)
    }

    /// Enables full download of `file_id`, monitors progress, and triggers `finalize_full_download` at 100%.
    pub async fn start_full_download(&self, info_hash: &str, file_id: usize) -> anyhow::Result<()> {
        let hash = normalize_info_hash(info_hash)?;
        let op_lock = torrent_op_lock_for(&self.torrent_op_locks, &hash);
        let _op_guard = op_lock.lock().await;

        let (handle, file_info, only_files, started_task, task_id, was_in_full_ids) = {
            let mut guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .get_mut(&hash)
                .with_context(|| format!("torrent {hash} is not opened"))?;
            let file_info = entry
                .files
                .iter()
                .find(|f| f.file_id == file_id)
                .with_context(|| format!("file_id {file_id} not found in torrent {hash}"))?
                .clone();
            if file_info.kind != FileKind::Video {
                bail!("file_id {file_id} is not a video file");
            }

            let was_in_full_ids = !entry.full_video_ids.insert(file_id);
            let only_files = compute_only_files_set(&entry.files, &entry.full_video_ids);
            let task_id = Self::full_download_task_id(&hash, file_id);
            let started_task = match entry.full_download_tasks.entry(file_id) {
                std::collections::hash_map::Entry::Vacant(vacant) => {
                    let token = self.shutdown_token.child_token();
                    let run_id = Uuid::new_v4();
                    vacant.insert(ActiveFullDownload {
                        run_id,
                        cancel: token.clone(),
                    });
                    Some((run_id, token))
                }
                std::collections::hash_map::Entry::Occupied(_) => None,
            };
            (
                entry.handle.clone(),
                file_info,
                only_files,
                started_task,
                task_id,
                was_in_full_ids,
            )
        };

        let setup_res = apply_full_download_start(&self.session, &handle, &only_files).await;
        if let Err(err) = setup_res {
            if let Some(restored) = self.rollback_full_download_state(
                &hash,
                file_id,
                was_in_full_ids,
                started_task.as_ref().map(|(run_id, _)| *run_id),
            ) && restored != only_files
            {
                let _ = self.session.update_only_files(&handle, &restored).await;
            }
            return Err(err);
        }

        let Some((run_id, cancel)) = started_task else {
            return Ok(());
        };

        {
            let mut tasks = self.task_tokens.lock().unwrap_or_else(|e| e.into_inner());
            tasks.insert(
                task_id.clone(),
                TaskKindHandle::FullDownload {
                    info_hash: hash.clone(),
                    file_id,
                    run_id,
                    cancel: cancel.clone(),
                },
            );
        }

        let store = self.store.clone();
        let subscribers = self.subscribers.clone();
        let repaint_cb = self.repaint_cb.clone();
        let reconcile_lock = self.reconcile_lock_for(&hash, file_id);
        let torrents = self.torrents.clone();
        let task_tokens = self.task_tokens.clone();
        self.runtime.spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = tokio::time::sleep(Duration::from_millis(25)) => {}
            }
            let mut last_progress = -1.0f32;
            loop {
                if cancel.is_cancelled() {
                    emit_event(
                        &subscribers,
                        &repaint_cb,
                        EngineEvent::TaskCancelled {
                            task_id: task_id.clone(),
                            info_hash: hash.clone(),
                            file_id,
                        },
                    );
                    break;
                }

                let stats = handle.stats();
                if let TorrentStatsState::Error = stats.state {
                    let msg = stats
                        .error
                        .unwrap_or_else(|| "torrent entered error state".to_string());
                    emit_event(
                        &subscribers,
                        &repaint_cb,
                        EngineEvent::TaskFailed {
                            task_id: task_id.clone(),
                            info_hash: hash.clone(),
                            file_id,
                            error: msg,
                        },
                    );
                    break;
                }

                let have_bytes = stats.file_progress.get(file_id).copied().unwrap_or(0);
                let total = file_info.size_bytes;
                let progress = if total == 0 {
                    1.0
                } else {
                    (have_bytes as f32 / total as f32).clamp(0.0, 1.0)
                };

                if last_progress < 0.0 || (progress - last_progress).abs() >= PROGRESS_EMIT_STEP {
                    last_progress = progress;
                    emit_event(
                        &subscribers,
                        &repaint_cb,
                        EngineEvent::TaskProgress {
                            task_id: task_id.clone(),
                            info_hash: hash.clone(),
                            file_id,
                            progress,
                        },
                    );
                }

                let is_initialized = !matches!(
                    stats.state,
                    TorrentStatsState::Initializing { .. } | TorrentStatsState::Error
                );
                let local_path = handle.output_folder().join(&file_info.relative_path);
                if is_initialized && have_bytes >= total && local_path.is_file() {
                    if last_progress < 1.0 {
                        emit_event(
                            &subscribers,
                            &repaint_cb,
                            EngineEvent::TaskProgress {
                                task_id: task_id.clone(),
                                info_hash: hash.clone(),
                                file_id,
                                progress: 1.0,
                            },
                        );
                    }

                    let _reconcile_guard = reconcile_lock.lock().await;
                    if cancel.is_cancelled() {
                        emit_event(
                            &subscribers,
                            &repaint_cb,
                            EngineEvent::TaskCancelled {
                                task_id: task_id.clone(),
                                info_hash: hash.clone(),
                                file_id,
                            },
                        );
                        break;
                    }
                    let finalize_res = tokio::task::spawn_blocking({
                        let store = store.clone();
                        let hash = hash.clone();
                        let file_info = file_info.clone();
                        move || finalize_video_state(&store, &hash, &file_info)
                    })
                    .await;

                    match finalize_res {
                        Ok(Ok(pending_deletes)) => {
                            {
                                let mut guard = torrents.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(entry) = guard.get_mut(&hash) {
                                    entry.fully_downloaded_video_ids.insert(file_id);
                                }
                            }
                            cancel_chunk_tasks_for_video(&task_tokens, &hash, file_id);
                            if !pending_deletes.is_empty() {
                                schedule_pending_deletes(
                                    tokio::runtime::Handle::current(),
                                    pending_deletes,
                                    cancel.clone(),
                                );
                            }
                            emit_event(
                                &subscribers,
                                &repaint_cb,
                                EngineEvent::FullDownloadCompleted {
                                    info_hash: hash.clone(),
                                    file_id,
                                    local_path,
                                },
                            );
                        }
                        Ok(Err(err)) => {
                            emit_event(
                                &subscribers,
                                &repaint_cb,
                                EngineEvent::TaskFailed {
                                    task_id: task_id.clone(),
                                    info_hash: hash.clone(),
                                    file_id,
                                    error: format!("{err:#}"),
                                },
                            );
                        }
                        Err(join_err) => {
                            emit_event(
                                &subscribers,
                                &repaint_cb,
                                EngineEvent::TaskFailed {
                                    task_id: task_id.clone(),
                                    info_hash: hash.clone(),
                                    file_id,
                                    error: format!("finalize task panicked: {join_err}"),
                                },
                            );
                        }
                    }
                    break;
                }

                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = tokio::time::sleep(FULL_DOWNLOAD_POLL_INTERVAL) => {}
                }
            }

            {
                let mut guard = torrents.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = guard.get_mut(&hash)
                    && entry
                        .full_download_tasks
                        .get(&file_id)
                        .is_some_and(|active| active.run_id == run_id)
                {
                    entry.full_download_tasks.remove(&file_id);
                }
            }
            {
                let mut tasks = task_tokens.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(
                    tasks.get(&task_id),
                    Some(TaskKindHandle::FullDownload {
                        run_id: stored_run_id,
                        ..
                    }) if *stored_run_id == run_id
                ) {
                    tasks.remove(&task_id);
                }
            }
        });

        Ok(())
    }

    /// Stops full download of `file_id`, returning it to on-demand mode while preserving downloaded pieces/segments.
    pub async fn stop_full_download(&self, info_hash: &str, file_id: usize) -> anyhow::Result<()> {
        let hash = normalize_info_hash(info_hash)?;
        let op_lock = torrent_op_lock_for(&self.torrent_op_locks, &hash);
        let _op_guard = op_lock.lock().await;

        let (handle, only_files, cancelled_task) = {
            let mut guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .get_mut(&hash)
                .with_context(|| format!("torrent {hash} is not opened"))?;
            entry.full_video_ids.remove(&file_id);
            let only_files = compute_only_files_set(&entry.files, &entry.full_video_ids);
            let task = entry.full_download_tasks.remove(&file_id);
            (entry.handle.clone(), only_files, task)
        };

        if let Some(active) = cancelled_task {
            active.cancel.cancel();
            let full_id = Self::full_download_task_id(&hash, file_id);
            let mut tasks = self.task_tokens.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                tasks.get(&full_id),
                Some(TaskKindHandle::FullDownload { run_id, .. }) if *run_id == active.run_id
            ) {
                tasks.remove(&full_id);
            }
        }

        self.session
            .update_only_files(&handle, &only_files)
            .await
            .context("failed to disable full download in only_files")?;
        Ok(())
    }

    /// Spawns a parallel chunk download task (no queue) and returns its `task_id`.
    pub fn spawn_chunk_download(&self, req: ChunkDownloadRequest) -> anyhow::Result<String> {
        if req.end_ms <= req.start_ms {
            bail!(
                "invalid chunk download range [{}, {})",
                req.start_ms,
                req.end_ms
            );
        }
        let hash = normalize_info_hash(&req.info_hash)?;
        let (_, file_info) = self.get_handle_and_file(&hash, req.file_id)?;
        if file_info.kind != FileKind::Video {
            bail!("file_id {} is not a video file", req.file_id);
        }
        if self.local_file_path(&hash, req.file_id).is_some() {
            bail!("video file {} is already fully downloaded", req.file_id);
        }

        let task_id = Uuid::new_v4().to_string();
        let cancel = self.shutdown_token.child_token();
        self.task_tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                task_id.clone(),
                TaskKindHandle::Chunk {
                    info_hash: hash.clone(),
                    file_id: req.file_id,
                    cancel: cancel.clone(),
                },
            );

        let input_source = self.stream_url(&hash, req.file_id);
        let store = self.store.clone();
        let subscribers = self.subscribers.clone();
        let repaint_cb = self.repaint_cb.clone();
        let reconcile_lock = self.reconcile_lock_for(&hash, req.file_id);
        let task_tokens = self.task_tokens.clone();
        let currently_open_segments = self.currently_open_segments.clone();
        let _ = req.label;

        let file_id = req.file_id;
        let start_ms = req.start_ms;
        let end_ms = req.end_ms;
        let open_when_ready = req.open_when_ready;
        let task_id_ret = task_id.clone();

        self.runtime.spawn(async move {
            let outcome_res = execute_chunk_download_task(ChunkTaskContext {
                task_id: task_id.clone(),
                hash: hash.clone(),
                file_info,
                input_source,
                start_ms,
                end_ms,
                currently_open_segments,
                store,
                reconcile_lock,
                cancel: cancel.clone(),
                subscribers: subscribers.clone(),
                repaint_cb: repaint_cb.clone(),
            })
            .await;

            task_tokens
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&task_id);

            match outcome_res {
                Ok(ChunkTaskExit::Completed(outcome)) => {
                    emit_event(
                        &subscribers,
                        &repaint_cb,
                        EngineEvent::TaskCompleted {
                            task_id,
                            info_hash: hash,
                            file_id,
                            outcome,
                            open_when_ready,
                        },
                    );
                }
                Ok(ChunkTaskExit::Cancelled) => {
                    emit_event(
                        &subscribers,
                        &repaint_cb,
                        EngineEvent::TaskCancelled {
                            task_id,
                            info_hash: hash,
                            file_id,
                        },
                    );
                }
                Err(err) => {
                    if cancel.is_cancelled()
                        || matches!(
                            err.downcast_ref::<chunk_cache::ChunkCacheError>(),
                            Some(chunk_cache::ChunkCacheError::Cancelled)
                        )
                    {
                        emit_event(
                            &subscribers,
                            &repaint_cb,
                            EngineEvent::TaskCancelled {
                                task_id,
                                info_hash: hash,
                                file_id,
                            },
                        );
                    } else {
                        emit_event(
                            &subscribers,
                            &repaint_cb,
                            EngineEvent::TaskFailed {
                                task_id,
                                info_hash: hash,
                                file_id,
                                error: format!("{err:#}"),
                            },
                        );
                    }
                }
            }
        });

        Ok(task_id_ret)
    }

    /// Cancels an active chunk or full-download task by `task_id`.
    pub fn cancel_task(&self, task_id: &str) {
        let entry = self
            .task_tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(task_id);
        let Some(handle) = entry else {
            return;
        };

        match handle {
            TaskKindHandle::Chunk { cancel, .. } => cancel.cancel(),
            TaskKindHandle::FullDownload {
                info_hash,
                file_id,
                run_id,
                cancel,
            } => {
                cancel.cancel();
                {
                    let mut guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = guard.get_mut(&info_hash) {
                        entry.full_video_ids.remove(&file_id);
                        if entry
                            .full_download_tasks
                            .get(&file_id)
                            .is_some_and(|active| active.run_id == run_id)
                        {
                            entry.full_download_tasks.remove(&file_id);
                        }
                    }
                }
                let session = self.session.clone();
                let torrents = self.torrents.clone();
                let op_locks = self.torrent_op_locks.clone();
                self.runtime.spawn(async move {
                    let op_lock = torrent_op_lock_for(&op_locks, &info_hash);
                    let _op_guard = op_lock.lock().await;
                    let maybe_update = {
                        let guard = torrents.lock().unwrap_or_else(|e| e.into_inner());
                        guard.get(&info_hash).map(|entry| {
                            let only_files =
                                compute_only_files_set(&entry.files, &entry.full_video_ids);
                            (entry.handle.clone(), only_files)
                        })
                    };
                    if let Some((torrent_handle, only_files)) = maybe_update
                        && let Err(err) =
                            session.update_only_files(&torrent_handle, &only_files).await
                    {
                        warn!("failed updating only_files during cancel_task: {err:#}");
                    }
                });
            }
        }
    }

    fn cancel_and_detach_local_state(&self, hash: &str) {
        let tokens_to_cancel: Vec<CancellationToken> = {
            let mut guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            let mut tokens = Vec::new();
            if let Some(mut entry) = guard.remove(hash) {
                for (_, active) in entry.full_download_tasks.drain() {
                    tokens.push(active.cancel);
                }
            }
            let mut tasks = self.task_tokens.lock().unwrap_or_else(|e| e.into_inner());
            tasks.retain(|_, handle| match handle {
                TaskKindHandle::Chunk {
                    info_hash, cancel, ..
                } if info_hash == hash => {
                    tokens.push(cancel.clone());
                    false
                }
                TaskKindHandle::FullDownload {
                    info_hash, cancel, ..
                } if info_hash == hash => {
                    tokens.push(cancel.clone());
                    false
                }
                _ => true,
            });
            self.currently_open_segments
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(h, _), _| h != hash);
            tokens
        };
        for token in tokens_to_cancel {
            token.cancel();
        }
        self.stream_coordinator.clear_torrent(hash);
    }

    /// Cancels active tasks for `info_hash` and pauses the torrent in the session (preserving fastresume state).
    pub async fn close_torrent(&self, info_hash: &str) -> anyhow::Result<()> {
        let hash = normalize_info_hash(info_hash)?;
        let id20 = Id20::from_str(&hash)?;
        let op_lock = torrent_op_lock_for(&self.torrent_op_locks, &hash);
        let _op_guard = op_lock.lock().await;

        self.cancel_and_detach_local_state(&hash);

        if let Some(existing) = self.session.get(TorrentIdOrHash::Hash(id20))
            && !existing.is_paused()
        {
            let _ = self.session.pause(&existing).await;
        }
        Ok(())
    }

    /// Cancels active tasks for `info_hash` and removes the torrent from the live session and persistence DB.
    pub async fn remove_torrent_from_session(&self, info_hash: &str) -> anyhow::Result<()> {
        let hash = normalize_info_hash(info_hash)?;
        let id20 = Id20::from_str(&hash)?;
        let op_lock = torrent_op_lock_for(&self.torrent_op_locks, &hash);
        let _op_guard = op_lock.lock().await;

        self.cancel_and_detach_local_state(&hash);

        if self.session.get(TorrentIdOrHash::Hash(id20)).is_some() {
            self.session
                .delete(TorrentIdOrHash::Hash(id20), false)
                .await
                .context("failed to detach torrent from session")?;
        }
        Ok(())
    }

    /// Stops the embedded HTTP server, all background tasks, and the `librqbit::Session`.
    pub async fn shutdown(&self) {
        let handles: Vec<Arc<ManagedTorrent>> = {
            let guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            guard.values().map(|e| e.handle.clone()).collect()
        };
        for handle in handles {
            if !handle.is_paused() {
                let _ = self.session.pause(&handle).await;
            }
        }
        self.shutdown_token.cancel();
        self.stream_coordinator.clear_all();
        self.session.stop().await;
    }

    fn rollback_full_download_state(
        &self,
        hash: &str,
        file_id: usize,
        was_in_full_ids: bool,
        inserted_run_id: Option<Uuid>,
    ) -> Option<HashSet<usize>> {
        let mut guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
        guard.get_mut(hash).map(|entry| {
            if !was_in_full_ids {
                entry.full_video_ids.remove(&file_id);
            }
            if let Some(run_id) = inserted_run_id
                && entry
                    .full_download_tasks
                    .get(&file_id)
                    .is_some_and(|active| active.run_id == run_id)
            {
                entry.full_download_tasks.remove(&file_id);
            }
            compute_only_files_set(&entry.files, &entry.full_video_ids)
        })
    }

    fn is_torrent_active_in_engine(&self, hash: &str, id20: Id20) -> bool {
        let in_map = self
            .torrents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(hash);
        in_map || self.session.get(TorrentIdOrHash::Hash(id20)).is_some()
    }

    fn ensure_data_dir_str(&self, hash: &str) -> anyhow::Result<String> {
        let data_dir = self.store.torrent_data_dir(hash);
        std::fs::create_dir_all(&data_dir)?;
        data_dir
            .to_str()
            .context("torrent data directory path is not valid UTF-8")
            .map(ToOwned::to_owned)
    }

    fn reconcile_lock_for(&self, hash: &str, file_id: usize) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self
            .reconcile_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard
            .entry((hash.to_string(), file_id))
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn get_handle_and_file(
        &self,
        hash: &str,
        file_id: usize,
    ) -> anyhow::Result<(Arc<ManagedTorrent>, TorrentFileInfo)> {
        let guard = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard
            .get(hash)
            .with_context(|| format!("torrent {hash} is not opened"))?;
        let file_info = entry
            .files
            .iter()
            .find(|f| f.file_id == file_id)
            .with_context(|| format!("file_id {file_id} not found in torrent {hash}"))?
            .clone();
        Ok((entry.handle.clone(), file_info))
    }
}

struct ChunkTaskContext {
    task_id: String,
    hash: String,
    file_info: TorrentFileInfo,
    input_source: String,
    start_ms: u64,
    end_ms: u64,
    currently_open_segments: Arc<Mutex<HashMap<(String, usize), String>>>,
    store: Arc<ProjectStore>,
    reconcile_lock: Arc<tokio::sync::Mutex<()>>,
    cancel: CancellationToken,
    subscribers: Arc<Mutex<Vec<UnboundedSender<EngineEvent>>>>,
    repaint_cb: RepaintCallbackSlot,
}

enum ChunkTaskExit {
    Completed(chunk_cache::ReconcileOutcome),
    Cancelled,
}

async fn execute_chunk_download_task(ctx: ChunkTaskContext) -> anyhow::Result<ChunkTaskExit> {
    if ctx.cancel.is_cancelled() {
        return Ok(ChunkTaskExit::Cancelled);
    }

    let segments_dir = ctx.store.segments_dir(&ctx.hash);
    let file_id = ctx.file_info.file_id;

    // Fast path: abort if already fully downloaded or reuse an existing local segment covering [start_ms, end_ms].
    {
        let _guard = ctx.reconcile_lock.lock().await;
        let state = ctx.store.load_torrent_state(&ctx.hash)?;
        if let Some(video) = state.videos.iter().find(|v| v.file_id == file_id) {
            if video.is_fully_downloaded {
                return Ok(ChunkTaskExit::Cancelled);
            }
            if let Some(existing) = video.segments.iter().find(|seg| {
                seg.start_ms <= ctx.start_ms
                    && ctx.end_ms <= seg.end_ms
                    && segments_dir.join(&seg.file_name).is_file()
            }) {
                emit_event(
                    &ctx.subscribers,
                    &ctx.repaint_cb,
                    EngineEvent::TaskProgress {
                        task_id: ctx.task_id.clone(),
                        info_hash: ctx.hash.clone(),
                        file_id,
                        progress: 1.0,
                    },
                );
                return Ok(ChunkTaskExit::Completed(chunk_cache::ReconcileOutcome {
                    segment: existing.clone(),
                    absorbed_segment_ids: Vec::new(),
                    currently_open_was_absorbed: false,
                    deleted_files: Vec::new(),
                    pending_deletes: Vec::new(),
                }));
            }
        }
    }

    let tmp_path = segments_dir.join(format!("chunk_{file_id}_{}.tmp.mkv", Uuid::new_v4()));

    let fetch_res = tokio::task::spawn_blocking({
        let input_source = ctx.input_source.clone();
        let tmp_path = tmp_path.clone();
        let cancel = ctx.cancel.clone();
        let subscribers = ctx.subscribers.clone();
        let repaint_cb = ctx.repaint_cb.clone();
        let task_id = ctx.task_id.clone();
        let hash = ctx.hash.clone();
        let start_ms = ctx.start_ms;
        let end_ms = ctx.end_ms;
        move || {
            let mut last_emitted = -1.0f32;
            chunk_cache::fetch_range_to_mkv(
                &input_source,
                &tmp_path,
                start_ms,
                end_ms,
                &cancel,
                |p| {
                    let scaled = (p * 0.9).clamp(0.0, 0.9);
                    if last_emitted < 0.0 || (scaled - last_emitted).abs() >= PROGRESS_EMIT_STEP {
                        last_emitted = scaled;
                        emit_event(
                            &subscribers,
                            &repaint_cb,
                            EngineEvent::TaskProgress {
                                task_id: task_id.clone(),
                                info_hash: hash.clone(),
                                file_id,
                                progress: scaled,
                            },
                        );
                    }
                },
            )
        }
    })
    .await
    .context("chunk download blocking task panicked")?;

    let (actual_start_ms, actual_end_ms) = match fetch_res {
        Ok(bounds) => bounds,
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            if ctx.cancel.is_cancelled() {
                return Ok(ChunkTaskExit::Cancelled);
            }
            return Err(err);
        }
    };

    if ctx.cancel.is_cancelled() {
        let _ = std::fs::remove_file(&tmp_path);
        return Ok(ChunkTaskExit::Cancelled);
    }

    let _reconcile_guard = ctx.reconcile_lock.lock().await;
    if ctx.cancel.is_cancelled() {
        let _ = std::fs::remove_file(&tmp_path);
        return Ok(ChunkTaskExit::Cancelled);
    }

    let reconcile_res = tokio::task::spawn_blocking({
        let store = ctx.store.clone();
        let hash = ctx.hash.clone();
        let file_info = ctx.file_info.clone();
        let segments_dir = segments_dir.clone();
        let input_source = ctx.input_source.clone();
        let tmp_path_inner = tmp_path.clone();
        let currently_open_segments = ctx.currently_open_segments.clone();
        let cancel = ctx.cancel.clone();
        let subscribers = ctx.subscribers.clone();
        let repaint_cb = ctx.repaint_cb.clone();
        let task_id = ctx.task_id.clone();
        move || -> anyhow::Result<Option<chunk_cache::ReconcileOutcome>> {
            let currently_open = currently_open_segments
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(hash.clone(), file_id))
                .cloned();
            let mut state = store.load_torrent_state(&hash)?;
            let video = ensure_video_state_mut(&mut state, &file_info);
            if video.is_fully_downloaded {
                let _ = std::fs::remove_file(&tmp_path_inner);
                return Ok(None);
            }
            let outcome = chunk_cache::reconcile_and_rebuild_segments(
                video,
                &segments_dir,
                &input_source,
                actual_start_ms,
                actual_end_ms,
                &tmp_path_inner,
                currently_open.as_deref(),
                &cancel,
                |p| {
                    let scaled = (0.9 + p * 0.1).clamp(0.9, 1.0);
                    emit_event(
                        &subscribers,
                        &repaint_cb,
                        EngineEvent::TaskProgress {
                            task_id: task_id.clone(),
                            info_hash: hash.clone(),
                            file_id,
                            progress: scaled,
                        },
                    );
                },
            )?;
            store.save_torrent_state(&state)?;
            if outcome.currently_open_was_absorbed {
                currently_open_segments
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert((hash.clone(), file_id), outcome.segment.id.clone());
            }
            Ok(Some(outcome))
        }
    })
    .await
    .context("reconcile blocking task panicked")?;

    match reconcile_res {
        Ok(Some(outcome)) => {
            if !outcome.pending_deletes.is_empty() {
                schedule_pending_deletes(
                    tokio::runtime::Handle::current(),
                    outcome.pending_deletes.clone(),
                    ctx.cancel.clone(),
                );
            }
            Ok(ChunkTaskExit::Completed(outcome))
        }
        Ok(None) => {
            let _ = std::fs::remove_file(&tmp_path);
            Ok(ChunkTaskExit::Cancelled)
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            if ctx.cancel.is_cancelled() {
                return Ok(ChunkTaskExit::Cancelled);
            }
            Err(err)
        }
    }
}

fn is_complete_file_on_disk(output_folder: &Path, file_info: &TorrentFileInfo) -> bool {
    let candidate = output_folder.join(&file_info.relative_path);
    candidate.is_file()
        && std::fs::metadata(&candidate)
            .map(|m| m.len() == file_info.size_bytes)
            .unwrap_or(false)
}

fn verify_finalized_videos_on_disk(
    store: &ProjectStore,
    hash: &str,
    output_folder: &Path,
    files: &[TorrentFileInfo],
) -> HashSet<usize> {
    let Ok(mut state) = store.load_torrent_state(hash) else {
        return HashSet::new();
    };
    let mut verified = HashSet::new();
    let mut dirty = false;
    for video in &mut state.videos {
        if !video.is_fully_downloaded {
            continue;
        }
        let valid = files
            .iter()
            .find(|f| f.file_id == video.file_id)
            .is_some_and(|fi| is_complete_file_on_disk(output_folder, fi));
        if valid {
            verified.insert(video.file_id);
        } else {
            video.is_fully_downloaded = false;
            dirty = true;
        }
    }
    if dirty {
        let _ = store.save_torrent_state(&state);
    }
    verified
}

fn clear_finalized_video_in_store(store: &ProjectStore, hash: &str, file_id: usize) {
    if let Ok(mut state) = store.load_torrent_state(hash)
        && let Some(video) = state.videos.iter_mut().find(|v| v.file_id == file_id)
        && video.is_fully_downloaded
    {
        video.is_fully_downloaded = false;
        let _ = store.save_torrent_state(&state);
    }
}

fn torrent_op_lock_for(locks: &AsyncLockMap<String>, hash: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut guard = locks.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(hash.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

async fn apply_full_download_start(
    session: &Arc<Session>,
    handle: &Arc<ManagedTorrent>,
    only_files: &HashSet<usize>,
) -> anyhow::Result<()> {
    handle.wait_until_initialized().await?;
    session
        .update_only_files(handle, only_files)
        .await
        .context("failed to enable file for full download")?;
    if handle.is_paused() {
        session.unpause(handle).await?;
    }
    Ok(())
}

fn cancel_chunk_tasks_for_video(
    task_tokens: &Mutex<HashMap<String, TaskKindHandle>>,
    target_hash: &str,
    target_file_id: usize,
) {
    let tokens: Vec<CancellationToken> = {
        let guard = task_tokens.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .filter_map(|handle| match handle {
                TaskKindHandle::Chunk {
                    info_hash,
                    file_id,
                    cancel,
                } if info_hash == target_hash && *file_id == target_file_id => Some(cancel.clone()),
                _ => None,
            })
            .collect()
    };
    for token in tokens {
        token.cancel();
    }
}

fn finalize_video_state(
    store: &ProjectStore,
    info_hash: &str,
    file_info: &TorrentFileInfo,
) -> anyhow::Result<Vec<PathBuf>> {
    let segments_dir = store.segments_dir(info_hash);
    let mut state = store.load_torrent_state(info_hash)?;
    let video = ensure_video_state_mut(&mut state, file_info);

    let pending_deletes = match chunk_cache::finalize_full_download(video, &segments_dir) {
        Ok(_) => Vec::new(),
        Err(err) => {
            let is_locked = err
                .downcast_ref::<std::io::Error>()
                .is_some_and(is_sharing_violation);
            if !is_locked {
                return Err(err);
            }
            let mut pending = Vec::new();
            for seg in &video.segments {
                let path = segments_dir.join(&seg.file_name);
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) if is_sharing_violation(&e) => pending.push(path),
                    Err(e) => return Err(e.into()),
                }
            }
            video.segments.clear();
            video.is_fully_downloaded = true;
            pending
        }
    };

    store.save_torrent_state(&state)?;
    Ok(pending_deletes)
}

fn is_sharing_violation(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        err.raw_os_error() == Some(32) || err.kind() == std::io::ErrorKind::PermissionDenied
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

fn schedule_pending_deletes(
    runtime: tokio::runtime::Handle,
    mut paths: Vec<PathBuf>,
    cancel: CancellationToken,
) {
    runtime.spawn(async move {
        for _ in 0..30 {
            if paths.is_empty() || cancel.is_cancelled() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            paths.retain(|path| match std::fs::remove_file(path) {
                Ok(()) => false,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(_) => true,
            });
        }
    });
}

fn ensure_video_state_mut<'a>(
    state: &'a mut crate::model::TorrentState,
    file_info: &TorrentFileInfo,
) -> &'a mut VideoFileState {
    if let Some(pos) = state
        .videos
        .iter()
        .position(|v| v.file_id == file_info.file_id)
    {
        return &mut state.videos[pos];
    }
    state.videos.push(VideoFileState {
        file_id: file_info.file_id,
        relative_path: file_info.relative_path.clone(),
        size_bytes: file_info.size_bytes,
        probe: None,
        selected_subtitle_file_id: None,
        selected_embedded_subtitle_index: None,
        is_fully_downloaded: false,
        segments: Vec::new(),
        clips: Vec::new(),
    });
    let len = state.videos.len();
    &mut state.videos[len - 1]
}

fn classify_meta_files<B: AsRef<[u8]>>(
    info: &librqbit::ValidatedTorrentMetaV1Info<B>,
) -> Vec<TorrentFileInfo> {
    info.iter_file_details_ext()
        .enumerate()
        .filter_map(|(file_id, fd)| {
            if fd.details.attrs().padding {
                return None;
            }
            let rel_path = fd.details.filename.to_pathbuf();
            Some(TorrentFileInfo {
                file_id,
                kind: TorrentEngine::classify_file(&rel_path),
                relative_path: rel_path,
                size_bytes: fd.details.len,
            })
        })
        .collect()
}

fn normalize_info_hash(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric()) {
        bail!("invalid torrent info_hash: {raw:?}");
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn emit_event(
    subscribers: &Arc<Mutex<Vec<UnboundedSender<EngineEvent>>>>,
    repaint_cb: &RepaintCallbackSlot,
    event: EngineEvent,
) {
    {
        let mut guard = subscribers.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|tx| tx.send(event.clone()).is_ok());
    }
    let cb = repaint_cb
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(cb) = cb {
        cb();
    } else {
        debug!("emitted engine event with no UI repaint callback registered");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FileKind, TorrentFileInfo};
    use crate::project_store::ProjectStore;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    #[test]
    fn classify_file_identifies_video_subtitle_and_other() {
        for ext in ["mkv", "mp4", "avi", "mov", "webm", "ts", "m4v", "MKV", "Mp4", "TS"] {
            let p = PathBuf::from(format!("Movies/Sample.{ext}"));
            assert_eq!(
                TorrentEngine::classify_file(&p),
                FileKind::Video,
                "expected Video for {p:?}"
            );
        }

        for ext in ["srt", "ass", "ssa", "SRT", "Ass"] {
            let p = PathBuf::from(format!("Subs/Track.{ext}"));
            assert_eq!(
                TorrentEngine::classify_file(&p),
                FileKind::Subtitle,
                "expected Subtitle for {p:?}"
            );
        }

        for name in ["movie.nfo", "poster.jpg", "cover.PNG", "README", "movie.mkv.bak"] {
            let p = Path::new(name);
            assert_eq!(
                TorrentEngine::classify_file(p),
                FileKind::Other,
                "expected Other for {p:?}"
            );
        }
    }

    #[test]
    fn compute_only_files_set_keeps_subtitles_and_explicit_full_videos_only() {
        let files = vec![
            TorrentFileInfo {
                file_id: 0,
                relative_path: PathBuf::from("ep1.mkv"),
                size_bytes: 1_000_000,
                kind: FileKind::Video,
            },
            TorrentFileInfo {
                file_id: 1,
                relative_path: PathBuf::from("ep1.srt"),
                size_bytes: 20_000,
                kind: FileKind::Subtitle,
            },
            TorrentFileInfo {
                file_id: 2,
                relative_path: PathBuf::from("ep2.mp4"),
                size_bytes: 2_000_000,
                kind: FileKind::Video,
            },
            TorrentFileInfo {
                file_id: 3,
                relative_path: PathBuf::from("info.nfo"),
                size_bytes: 512,
                kind: FileKind::Other,
            },
            TorrentFileInfo {
                file_id: 5,
                relative_path: PathBuf::from("ep2.ass"),
                size_bytes: 30_000,
                kind: FileKind::Subtitle,
            },
        ];

        let default_only = compute_only_files_set(&files, &HashSet::new());
        assert_eq!(default_only, HashSet::from([1, 5]));

        let with_video_2 = compute_only_files_set(&files, &HashSet::from([2]));
        assert_eq!(with_video_2, HashSet::from([1, 2, 5]));

        let ignores_invalid = compute_only_files_set(&files, &HashSet::from([3, 999]));
        assert_eq!(ignores_invalid, HashSet::from([1, 5]));
    }

    #[test]
    fn parse_byte_range_handles_inclusive_open_suffix_and_invalid_ranges() {
        assert_eq!(parse_byte_range("bytes=0-4", 10), Some((0, 5)));
        assert_eq!(parse_byte_range("bytes=5-", 10), Some((5, 10)));
        assert_eq!(parse_byte_range("bytes=-3", 10), Some((7, 10)));
        assert_eq!(parse_byte_range("bytes=-50", 10), Some((0, 10)));
        assert_eq!(parse_byte_range("bytes=5-999", 10), Some((5, 10)));
        assert!(parse_byte_range("bytes=10-12", 10).is_none());
        assert!(parse_byte_range("bytes=7-3", 10).is_none());
        assert!(parse_byte_range("bytes=-0", 10).is_none());
        assert!(parse_byte_range("bytes=0-0", 0).is_none());
        assert!(parse_byte_range("items=0-4", 10).is_none());
    }

    struct MemoryStreamSource {
        payload: Vec<u8>,
    }

    impl MediaStreamSource for MemoryStreamSource {
        fn open_stream(
            &self,
            torrent_id: &str,
            file_id: usize,
        ) -> futures::future::BoxFuture<'static, Result<OpenedMediaStream, StreamOpenError>>
        {
            let valid = torrent_id == "abc123" && file_id == 0;
            let data = self.payload.clone();
            Box::pin(async move {
                if !valid {
                    return Err(StreamOpenError::NotFound("not found".into()));
                }
                let len = data.len() as u64;
                Ok(OpenedMediaStream {
                    reader: Box::new(std::io::Cursor::new(data)),
                    len,
                    content_type: "video/x-matroska",
                })
            })
        }
    }

    async fn send_http_get(
        addr: std::net::SocketAddr,
        path: &str,
        range_header: Option<&str>,
    ) -> (u16, String, Vec<u8>) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
        if let Some(range) = range_header {
            req.push_str(&format!("Range: {range}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let split_pos = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP response should have header separator");
        let headers = String::from_utf8_lossy(&raw[..split_pos]).to_string();
        let status_line = headers.lines().next().unwrap();
        let status_code: u16 = status_line.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = raw[split_pos + 4..].to_vec();
        (status_code, headers, body)
    }

    #[tokio::test]
    async fn http_range_endpoint_serves_206_partial_content_full_and_416() {
        let payload = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ".to_vec();
        let router = build_stream_router(Arc::new(MemoryStreamSource {
            payload: payload.clone(),
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });

        let (status, headers, body) =
            send_http_get(addr, "/torrents/abc123/stream/0", Some("bytes=2-6")).await;
        assert_eq!(status, 206);
        assert!(headers.to_ascii_lowercase().contains("accept-ranges: bytes"));
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("content-range: bytes 2-6/36"),
            "headers: {headers}"
        );
        assert!(
            headers.to_ascii_lowercase().contains("content-length: 5"),
            "headers: {headers}"
        );
        assert_eq!(body, b"23456");

        let (status, headers, body) =
            send_http_get(addr, "/torrents/abc123/stream/0", Some("bytes=32-")).await;
        assert_eq!(status, 206);
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("content-range: bytes 32-35/36"),
            "headers: {headers}"
        );
        assert_eq!(body, b"WXYZ");

        let (status, _, body) =
            send_http_get(addr, "/torrents/abc123/stream/0", Some("bytes=-4")).await;
        assert_eq!(status, 206);
        assert_eq!(body, b"WXYZ");

        let (status, headers, body) = send_http_get(addr, "/torrents/abc123/stream/0", None).await;
        assert_eq!(status, 200);
        assert!(
            headers.to_ascii_lowercase().contains("content-length: 36"),
            "headers: {headers}"
        );
        assert_eq!(body, payload);

        let (status, headers, _) =
            send_http_get(addr, "/torrents/abc123/stream/0", Some("bytes=100-120")).await;
        assert_eq!(status, 416);
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("content-range: bytes */36"),
            "headers: {headers}"
        );

        let (status, _, _) = send_http_get(addr, "/torrents/missing/stream/0", None).await;
        assert_eq!(status, 404);

        server.abort();
    }

    #[tokio::test]
    async fn torrent_engine_opens_torrent_enables_only_subtitles_and_preserves_source() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("src_media");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("movie.mkv"), vec![0x1A; 64 * 1024]).unwrap();
        std::fs::write(
            src_dir.join("movie.srt"),
            b"1\n00:00:01,000 --> 00:00:02,000\nHello\n",
        )
        .unwrap();
        std::fs::write(src_dir.join("readme.nfo"), b"info").unwrap();

        let spawner = librqbit::spawn_utils::BlockingSpawner::new(2);
        let created = librqbit::create_torrent(
            &src_dir,
            librqbit::CreateTorrentOptions {
                name: Some("sample_pack"),
                trackers: vec![],
                piece_length: Some(16 * 1024),
            },
            &spawner,
        )
        .await
        .unwrap();
        let torrent_path = dir.path().join("sample.torrent");
        std::fs::write(&torrent_path, created.as_bytes().unwrap()).unwrap();

        let store = Arc::new(ProjectStore::with_root(dir.path().join("app_data")).unwrap());
        let engine = TorrentEngine::new_with_options(
            store.clone(),
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let opened = engine.open_torrent_file(&torrent_path).await.unwrap();
        assert_eq!(
            opened.info_hash,
            created.info_hash().as_string().to_ascii_lowercase()
        );
        assert_eq!(opened.files.len(), 3);

        let video = opened
            .files
            .iter()
            .find(|f| f.kind == FileKind::Video)
            .unwrap();
        let subtitle = opened
            .files
            .iter()
            .find(|f| f.kind == FileKind::Subtitle)
            .unwrap();

        let stored_torrent = store.torrent_dir(&opened.info_hash).join("source.torrent");
        assert!(stored_torrent.exists());
        assert!(!std::fs::read(&stored_torrent).unwrap().is_empty());

        // Reopening directly from stored_torrent must not truncate it
        let reopened = engine.open_torrent_file(&stored_torrent).await.unwrap();
        assert_eq!(reopened.info_hash, opened.info_hash);
        assert!(!std::fs::read(&stored_torrent).unwrap().is_empty());

        assert!(
            engine
                .local_file_path(&opened.info_hash, video.file_id)
                .is_none()
        );
        let url = engine.stream_url(&opened.info_hash, video.file_id);
        assert_eq!(
            url,
            format!(
                "http://127.0.0.1:{}/torrents/{}/stream/{}",
                engine.stream_port(),
                opened.info_hash,
                video.file_id
            )
        );

        let only_files = engine
            .selected_file_ids(&opened.info_hash)
            .expect("opened torrent should have only_files");
        assert_eq!(only_files, HashSet::from([subtitle.file_id]));

        engine.shutdown().await;
    }

    fn generate_test_mkv(path: &Path, duration_secs: i32) -> anyhow::Result<()> {
        use ffmpeg_the_third as ffmpeg;

        crate::init_media()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let fps = 25i32;
        let width = 320u32;
        let height = 240u32;
        let sample_rate = 48_000u32;

        let mut octx = ffmpeg::format::output_as(path, "matroska")?;
        let global_header = octx
            .format()
            .flags()
            .contains(ffmpeg::format::Flags::GLOBAL_HEADER);

        let v_codec = ffmpeg::encoder::find_by_name("libopenh264")
            .or_else(|| ffmpeg::encoder::find(ffmpeg::codec::Id::MPEG4))
            .ok_or_else(|| anyhow::anyhow!("no LGPL video encoder found"))?;
        let mut v_enc = ffmpeg::codec::Context::new_with_codec(v_codec)
            .encoder()
            .video()?;
        v_enc.set_width(width);
        v_enc.set_height(height);
        v_enc.set_format(ffmpeg::format::Pixel::YUV420P);
        v_enc.set_time_base(ffmpeg::Rational(1, fps));
        v_enc.set_frame_rate(Some(ffmpeg::Rational(fps, 1)));
        v_enc.set_bit_rate(300_000);
        v_enc.set_gop(fps as u32);
        if global_header {
            v_enc.set_flags(ffmpeg::codec::Flags::GLOBAL_HEADER);
        }
        let mut v_enc = v_enc.open_as(v_codec)?;
        let v_stream_idx = {
            let mut s = octx.add_stream(v_codec)?;
            s.copy_parameters_from_context(&v_enc);
            s.set_time_base(ffmpeg::Rational(1, 1000));
            s.set_rate(ffmpeg::Rational(fps, 1));
            s.set_avg_frame_rate(ffmpeg::Rational(fps, 1));
            s.index()
        };

        let a_codec = ffmpeg::encoder::find(ffmpeg::codec::Id::AAC)
            .ok_or_else(|| anyhow::anyhow!("AAC encoder not found"))?;
        let mut a_enc = ffmpeg::codec::Context::new_with_codec(a_codec)
            .encoder()
            .audio()?;
        a_enc.set_rate(sample_rate as i32);
        a_enc.set_format(ffmpeg::format::Sample::F32(
            ffmpeg::format::sample::Type::Planar,
        ));
        a_enc.set_ch_layout(ffmpeg::ChannelLayout::STEREO);
        a_enc.set_bit_rate(96_000);
        a_enc.set_time_base(ffmpeg::Rational(1, sample_rate as i32));
        if global_header {
            a_enc.set_flags(ffmpeg::codec::Flags::GLOBAL_HEADER);
        }
        let mut a_enc = a_enc.open_as(a_codec)?;
        let a_stream_idx = {
            let mut s = octx.add_stream(a_codec)?;
            s.copy_parameters_from_context(&a_enc);
            s.set_time_base(ffmpeg::Rational(1, 1000));
            s.metadata_mut().set("language", "eng");
            s.metadata_mut().set("title", "Main");
            s.index()
        };

        octx.write_header()?;
        let v_out_tb = octx.stream(v_stream_idx).unwrap().time_base();
        let a_out_tb = octx.stream(a_stream_idx).unwrap().time_base();

        let total_v_frames = (fps * duration_secs) as usize;
        let mut v_frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, width, height);
        for idx in 0..total_v_frames {
            let y_stride = v_frame.stride(0);
            let y_val = ((idx * 5) % 180 + 32) as u8;
            for row in 0..height as usize {
                v_frame.data_mut(0)[row * y_stride..row * y_stride + width as usize].fill(y_val);
            }
            for plane in [1usize, 2usize] {
                let stride = v_frame.stride(plane);
                for row in 0..(height as usize / 2) {
                    v_frame.data_mut(plane)[row * stride..row * stride + (width as usize / 2)]
                        .fill(128);
                }
            }
            v_frame.set_pts(Some(idx as i64));
            v_enc.send_frame(&v_frame)?;
            let mut pkt = ffmpeg::Packet::empty();
            while v_enc.receive_packet(&mut pkt).is_ok() {
                pkt.rescale_ts(ffmpeg::Rational(1, fps), v_out_tb);
                pkt.set_stream(v_stream_idx);
                pkt.write_interleaved(&mut octx)?;
            }
        }
        v_enc.send_eof()?;
        let mut pkt = ffmpeg::Packet::empty();
        while v_enc.receive_packet(&mut pkt).is_ok() {
            pkt.rescale_ts(ffmpeg::Rational(1, fps), v_out_tb);
            pkt.set_stream(v_stream_idx);
            pkt.write_interleaved(&mut octx)?;
        }

        let frame_samples = a_enc.frame_size().max(1024) as usize;
        let total_samples = sample_rate as usize * duration_secs as usize;
        let mut a_frame = ffmpeg::frame::Audio::new(
            ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
            frame_samples,
            ffmpeg::ChannelLayoutMask::STEREO,
        );
        a_frame.set_rate(sample_rate);
        let mut written_samples = 0usize;
        while written_samples < total_samples {
            let count = frame_samples.min(total_samples - written_samples);
            a_frame.set_samples(count);
            for ch in 0..2 {
                let data = a_frame.plane_mut::<f32>(ch);
                for (i, sample) in data.iter_mut().enumerate().take(count) {
                    let t = (written_samples + i) as f64 / sample_rate as f64;
                    *sample = (2.0 * std::f64::consts::PI * 440.0 * t).sin() as f32 * 0.2;
                }
            }
            a_frame.set_pts(Some(written_samples as i64));
            a_enc.send_frame(&a_frame)?;
            let mut apkt = ffmpeg::Packet::empty();
            while a_enc.receive_packet(&mut apkt).is_ok() {
                apkt.rescale_ts(ffmpeg::Rational(1, sample_rate as i32), a_out_tb);
                apkt.set_stream(a_stream_idx);
                apkt.write_interleaved(&mut octx)?;
            }
            written_samples += count;
        }
        a_enc.send_eof()?;
        let mut apkt = ffmpeg::Packet::empty();
        while a_enc.receive_packet(&mut apkt).is_ok() {
            apkt.rescale_ts(ffmpeg::Rational(1, sample_rate as i32), a_out_tb);
            apkt.set_stream(a_stream_idx);
            apkt.write_interleaved(&mut octx)?;
        }

        octx.write_trailer()?;
        Ok(())
    }

    async fn spawn_local_tracker(peer_addr: std::net::SocketAddr) -> (std::net::SocketAddr, CancellationToken) {
        let cancel = CancellationToken::new();
        let port = peer_addr.port();
        let mut body = Vec::new();
        body.extend_from_slice(b"d8:intervali60e5:peers6:");
        body.extend_from_slice(&[127, 0, 0, 1]);
        body.extend_from_slice(&port.to_be_bytes());
        body.push(b'e');

        let router = Router::new().route(
            "/announce",
            get(move || {
                let body = body.clone();
                async move { (StatusCode::OK, body) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_cancel = cancel.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { server_cancel.cancelled().await })
                .await;
        });
        (addr, cancel)
    }

    async fn start_local_seeder(
        root: &Path,
        seed_dir: &Path,
    ) -> (
        Arc<Session>,
        PathBuf,
        String,
        CancellationToken,
    ) {
        std::fs::create_dir_all(root).unwrap();
        let seeder = Session::new_with_opts(
            root.to_path_buf(),
            SessionOptions {
                dht: None,
                disable_local_service_discovery: true,
                disable_trackers: true,
                listen: Some(librqbit::ListenerOptions {
                    mode: librqbit::ListenerMode::TcpOnly,
                    listen_addr: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                    ipv4_only: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let listen_addr = seeder.listen_addr().expect("seeder should listen on TCP");
        let (tracker_addr, tracker_cancel) = spawn_local_tracker(listen_addr).await;

        let (created, handle) = seeder
            .create_and_serve_torrent(
                seed_dir,
                librqbit::CreateTorrentOptions {
                    name: Some("local_film"),
                    trackers: vec![format!("http://{tracker_addr}/announce")],
                    piece_length: Some(16 * 1024),
                },
            )
            .await
            .unwrap();
        handle.wait_until_completed().await.unwrap();

        let torrent_path = root.join("local_film.torrent");
        std::fs::write(&torrent_path, created.as_bytes().unwrap()).unwrap();
        let magnet = created.as_magnet().to_string();
        (seeder, torrent_path, magnet, tracker_cancel)
    }

    #[tokio::test]
    async fn torrent_engine_streams_unselected_video_and_completes_full_download() {
        let dir = TempDir::new().unwrap();
        let seed_dir = dir.path().join("seed_media");
        std::fs::create_dir_all(&seed_dir).unwrap();
        let src_mkv = seed_dir.join("film.mkv");
        generate_test_mkv(&src_mkv, 7).unwrap();
        let original_mkv_bytes = std::fs::read(&src_mkv).unwrap();
        std::fs::write(seed_dir.join("corrupt.mp4"), vec![0u8; 32 * 1024]).unwrap();
        let srt_bytes = b"1\n00:00:01,000 --> 00:00:02,000\nFirst cue\n".to_vec();
        std::fs::write(seed_dir.join("film.srt"), &srt_bytes).unwrap();
        std::fs::write(seed_dir.join("notes.nfo"), b"ignored metadata").unwrap();

        let (seeder, torrent_path, _magnet, tracker_cancel) =
            start_local_seeder(&dir.path().join("seeder"), &seed_dir).await;

        let store = Arc::new(ProjectStore::with_root(dir.path().join("leecher_app")).unwrap());
        let engine = TorrentEngine::new_with_options(
            store.clone(),
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut events = engine.subscribe_events();
        let repaint_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_clone = repaint_hits.clone();
        engine.set_repaint_callback(Arc::new(move || {
            hits_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }));

        let opened = engine.open_torrent_file(&torrent_path).await.unwrap();
        let video_id = opened
            .video_files()
            .into_iter()
            .find(|f| f.relative_path.ends_with("film.mkv"))
            .expect("should have film.mkv")
            .file_id;
        let corrupt_video_id = opened
            .video_files()
            .into_iter()
            .find(|f| f.relative_path.ends_with("corrupt.mp4"))
            .expect("should have corrupt.mp4")
            .file_id;
        let sub_id = opened
            .subtitle_files()
            .first()
            .expect("should have subtitle file")
            .file_id;

        // Only subtitle file is selected; video stays unselected.
        assert_eq!(
            engine.selected_file_ids(&opened.info_hash),
            Some(HashSet::from([sub_id]))
        );
        assert!(engine.local_file_path(&opened.info_hash, video_id).is_none());

        // Subtitle bytes download automatically and read cleanly.
        let downloaded_srt = engine
            .read_subtitle_bytes(&opened.info_hash, sub_id)
            .await
            .unwrap();
        assert_eq!(downloaded_srt, srt_bytes);

        // Stream unselected video over HTTP 206 Partial Content on demand.
        let stream_addr: std::net::SocketAddr = format!("127.0.0.1:{}", engine.stream_port())
            .parse()
            .unwrap();
        let stream_path = format!("/torrents/{}/stream/{}", opened.info_hash, video_id);
        let (status, headers, range_bytes) =
            send_http_get(stream_addr, &stream_path, Some("bytes=0-63")).await;
        assert_eq!(status, 206);
        assert!(headers.to_ascii_lowercase().contains("accept-ranges: bytes"));
        assert_eq!(range_bytes, &original_mkv_bytes[..64]);

        // Probe unselected video directly over HTTP stream_url before full download.
        let pre_probe = engine
            .probe_video_file(&opened.info_hash, video_id)
            .await
            .unwrap();
        assert_eq!(pre_probe.width, 320);
        assert_eq!(pre_probe.height, 240);
        assert_eq!(pre_probe.audio_tracks.len(), 1);
        assert!((6500..=7500).contains(&pre_probe.duration_ms));

        // Duplicate open must NOT delete active .tmp.mkv files.
        let seg_dir = store.segments_dir(&opened.info_hash);
        std::fs::create_dir_all(&seg_dir).unwrap();
        let active_tmp = seg_dir.join("active_inflight.tmp.mkv");
        std::fs::write(&active_tmp, b"inflight").unwrap();
        engine.open_torrent_file(&torrent_path).await.unwrap();
        assert!(active_tmp.exists());
        std::fs::remove_file(&active_tmp).unwrap();

        // Spawn two parallel chunk downloads via TorrentEngine::spawn_chunk_download over HTTP stream_url,
        // plus one cancelled task and one out-of-range failing task.
        let t1 = engine
            .spawn_chunk_download(ChunkDownloadRequest {
                info_hash: opened.info_hash.clone(),
                file_id: video_id,
                start_ms: 1_000,
                end_ms: 2_000,
                open_when_ready: true,
                label: "Chunk 1".into(),
            })
            .unwrap();
        let t2 = engine
            .spawn_chunk_download(ChunkDownloadRequest {
                info_hash: opened.info_hash.clone(),
                file_id: video_id,
                start_ms: 5_100,
                end_ms: 6_200,
                open_when_ready: false,
                label: "Chunk 2".into(),
            })
            .unwrap();
        let t_cancel = engine
            .spawn_chunk_download(ChunkDownloadRequest {
                info_hash: opened.info_hash.clone(),
                file_id: video_id,
                start_ms: 2_200,
                end_ms: 3_400,
                open_when_ready: false,
                label: "Cancelled".into(),
            })
            .unwrap();
        engine.cancel_task(&t_cancel);
        let t_fail = engine
            .spawn_chunk_download(ChunkDownloadRequest {
                info_hash: opened.info_hash.clone(),
                file_id: corrupt_video_id,
                start_ms: 0,
                end_ms: 1_000,
                open_when_ready: false,
                label: "CorruptMp4".into(),
            })
            .unwrap();

        let mut completed_open_flags = HashMap::new();
        let mut saw_cancelled = false;
        let mut saw_failed = false;
        let mut saw_progress = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while completed_open_flags.len() < 2 || !saw_cancelled || !saw_failed {
            let ev = tokio::time::timeout_at(deadline, events.recv())
                .await
                .expect("timed out waiting for parallel chunk events")
                .expect("event channel closed");
            match ev {
                EngineEvent::TaskProgress { .. } => {
                    saw_progress = true;
                }
                EngineEvent::TaskCompleted {
                    task_id,
                    open_when_ready,
                    ..
                } => {
                    completed_open_flags.insert(task_id, open_when_ready);
                }
                EngineEvent::TaskCancelled { task_id, .. } if task_id == t_cancel => {
                    saw_cancelled = true;
                }
                EngineEvent::TaskFailed { task_id, .. } if task_id == t_fail => {
                    saw_failed = true;
                }
                EngineEvent::TaskFailed { task_id, error, .. } => {
                    panic!("unexpected task failure for {task_id}: {error}");
                }
                _ => {}
            }
        }
        assert!(saw_progress);
        assert_eq!(completed_open_flags.get(&t1), Some(&true));
        assert_eq!(completed_open_flags.get(&t2), Some(&false));

        let state_after_chunks = store.load_torrent_state(&opened.info_hash).unwrap();
        let chunk_v_state = state_after_chunks
            .videos
            .iter()
            .find(|v| v.file_id == video_id)
            .unwrap();
        assert_eq!(chunk_v_state.segments.len(), 2);
        let chunk_paths: Vec<PathBuf> = chunk_v_state
            .segments
            .iter()
            .map(|s| seg_dir.join(&s.file_name))
            .collect();
        for p in &chunk_paths {
            assert!(p.is_file());
        }

        // Start full download and cancel it via TorrentEngine::cancel_task(full_download_task_id).
        engine
            .start_full_download(&opened.info_hash, video_id)
            .await
            .unwrap();
        assert!(engine.is_full_download_active(&opened.info_hash, video_id));
        let full_tid = TorrentEngine::full_download_task_id(&opened.info_hash, video_id);
        engine.cancel_task(&full_tid);
        assert!(!engine.is_full_download_active(&opened.info_hash, video_id));
        loop {
            let ev = tokio::time::timeout_at(
                tokio::time::Instant::now() + Duration::from_secs(10),
                events.recv(),
            )
            .await
            .expect("timed out waiting for full-download TaskCancelled")
            .expect("event channel closed");
            if let EngineEvent::TaskCancelled { task_id, .. } = ev
                && task_id == full_tid
            {
                break;
            }
        }
        // Wait for async update_only_files launched by cancel_task to restore subtitle-only selection.
        let restore_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while engine.selected_file_ids(&opened.info_hash) != Some(HashSet::from([sub_id])) {
            assert!(
                tokio::time::Instant::now() < restore_deadline,
                "only_files was not restored after cancel_task on full download"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Start & stop full download preserves existing segments and resets only_files.
        engine
            .start_full_download(&opened.info_hash, video_id)
            .await
            .unwrap();
        assert!(engine.is_full_download_active(&opened.info_hash, video_id));
        engine
            .stop_full_download(&opened.info_hash, video_id)
            .await
            .unwrap();
        assert!(!engine.is_full_download_active(&opened.info_hash, video_id));
        assert_eq!(
            engine.selected_file_ids(&opened.info_hash),
            Some(HashSet::from([sub_id]))
        );
        for p in &chunk_paths {
            assert!(p.is_file());
        }

        // Resume full download and wait for FullDownloadCompleted + segment cleanup.
        engine
            .start_full_download(&opened.info_hash, video_id)
            .await
            .unwrap();
        let full_local_path = loop {
            let ev = tokio::time::timeout_at(
                tokio::time::Instant::now() + Duration::from_secs(30),
                events.recv(),
            )
            .await
            .expect("timed out waiting for FullDownloadCompleted")
            .expect("event channel closed");
            match ev {
                EngineEvent::FullDownloadCompleted {
                    file_id,
                    local_path,
                    ..
                } if file_id == video_id => break local_path,
                EngineEvent::TaskFailed { error, .. } => {
                    panic!("unexpected failure during full download: {error}");
                }
                _ => {}
            }
        };

        assert!(repaint_hits.load(std::sync::atomic::Ordering::Relaxed) > 0);
        assert!(!engine.is_full_download_active(&opened.info_hash, video_id));
        assert_eq!(
            engine.local_file_path(&opened.info_hash, video_id),
            Some(full_local_path.clone())
        );
        assert_eq!(std::fs::read(&full_local_path).unwrap(), original_mkv_bytes);

        let stats_snapshot = engine.torrent_stats(&opened.info_hash).unwrap();
        assert!(stats_snapshot.total_pieces > 0);
        assert_eq!(
            stats_snapshot.file_progress.get(video_id).copied(),
            Some(original_mkv_bytes.len() as u64)
        );

        let final_state = store.load_torrent_state(&opened.info_hash).unwrap();
        let final_v = final_state
            .videos
            .iter()
            .find(|v| v.file_id == video_id)
            .unwrap();
        assert!(final_v.is_fully_downloaded);
        assert!(final_v.segments.is_empty());
        for p in &chunk_paths {
            assert!(!p.exists(), "segment {p:?} should have been removed");
        }

        // Probe video once fully downloaded locally and persist probe into state.json.
        let probe = engine
            .probe_video_file(&opened.info_hash, video_id)
            .await
            .unwrap();
        assert_eq!(probe.width, 320);
        assert_eq!(probe.height, 240);
        assert_eq!(probe.audio_tracks.len(), 1);
        assert!((6500..=7500).contains(&probe.duration_ms));
        let probed_state = store.load_torrent_state(&opened.info_hash).unwrap();
        assert!(
            probed_state
                .videos
                .iter()
                .find(|v| v.file_id == video_id)
                .unwrap()
                .probe
                .is_some()
        );

        engine.close_torrent(&opened.info_hash).await.unwrap();
        tracker_cancel.cancel();
        engine.shutdown().await;
        seeder.stop().await;
    }

    #[tokio::test]
    async fn chunk_task_aborts_without_writing_stale_segment_after_full_download() {
        let dir = TempDir::new().unwrap();
        let src_mkv = dir.path().join("source.mkv");
        generate_test_mkv(&src_mkv, 5).unwrap();
        let store = Arc::new(ProjectStore::with_root(dir.path().join("app_data")).unwrap());
        let hash = "fedcba9876543210fedcba9876543210fedcba98".to_string();
        let file_info = TorrentFileInfo {
            file_id: 0,
            relative_path: PathBuf::from("source.mkv"),
            size_bytes: std::fs::metadata(&src_mkv).unwrap().len(),
            kind: FileKind::Video,
        };
        let subscribers = Arc::new(Mutex::new(Vec::new()));
        let repaint_cb = Arc::new(Mutex::new(None));
        let reconcile_lock = Arc::new(tokio::sync::Mutex::new(()));
        let currently_open_segments = Arc::new(Mutex::new(HashMap::new()));
        let input_source = src_mkv.to_string_lossy().into_owned();

        // Simulate in-flight fetch completing while reconcile_lock is held by full-download finalization.
        let held_guard = reconcile_lock.lock().await;
        let task_fut = tokio::spawn({
            let store = store.clone();
            let hash = hash.clone();
            let file_info = file_info.clone();
            let reconcile_lock = reconcile_lock.clone();
            let currently_open_segments = currently_open_segments.clone();
            let subscribers = subscribers.clone();
            let repaint_cb = repaint_cb.clone();
            let input_source = input_source.clone();
            async move {
                execute_chunk_download_task(ChunkTaskContext {
                    task_id: "race-task".into(),
                    hash,
                    file_info,
                    input_source,
                    start_ms: 1_000,
                    end_ms: 2_500,
                    currently_open_segments,
                    store,
                    reconcile_lock,
                    cancel: CancellationToken::new(),
                    subscribers,
                    repaint_cb,
                })
                .await
            }
        });

        // Wait briefly so fetch_range_to_mkv runs and parks on reconcile_lock, then finalize full download.
        tokio::time::sleep(Duration::from_millis(150)).await;
        finalize_video_state(&store, &hash, &file_info).unwrap();
        drop(held_guard);

        let res = task_fut.await.unwrap().unwrap();
        assert!(matches!(res, ChunkTaskExit::Cancelled));

        // Fast path when already fully downloaded also aborts cleanly.
        let fast_res = execute_chunk_download_task(ChunkTaskContext {
            task_id: "fast-race-task".into(),
            hash: hash.clone(),
            file_info: file_info.clone(),
            input_source,
            start_ms: 500,
            end_ms: 1_500,
            currently_open_segments,
            store: store.clone(),
            reconcile_lock,
            cancel: CancellationToken::new(),
            subscribers,
            repaint_cb,
        })
        .await
        .unwrap();
        assert!(matches!(fast_res, ChunkTaskExit::Cancelled));

        let final_state = store.load_torrent_state(&hash).unwrap();
        let v = final_state.videos.iter().find(|v| v.file_id == 0).unwrap();
        assert!(v.is_fully_downloaded);
        assert!(v.segments.is_empty());

        let seg_dir = store.segments_dir(&hash);
        if seg_dir.exists() {
            assert_eq!(std::fs::read_dir(&seg_dir).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn start_full_download_rollback_clears_transient_state() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("src_media");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("movie.mkv"), vec![0x1A; 32 * 1024]).unwrap();
        std::fs::write(src_dir.join("movie.srt"), b"1\n00:00:01,000 --> 00:00:02,000\nHi\n")
            .unwrap();

        let spawner = librqbit::spawn_utils::BlockingSpawner::new(2);
        let created = librqbit::create_torrent(
            &src_dir,
            librqbit::CreateTorrentOptions {
                name: Some("rollback_pack"),
                trackers: vec![],
                piece_length: Some(16 * 1024),
            },
            &spawner,
        )
        .await
        .unwrap();
        let torrent_path = dir.path().join("rollback.torrent");
        std::fs::write(&torrent_path, created.as_bytes().unwrap()).unwrap();

        let store = Arc::new(ProjectStore::with_root(dir.path().join("app_data")).unwrap());
        let engine = TorrentEngine::new_with_options(
            store,
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let opened = engine.open_torrent_file(&torrent_path).await.unwrap();
        let video_id = opened.video_files()[0].file_id;
        let sub_id = opened.subtitle_files()[0].file_id;

        let run_id = Uuid::new_v4();
        {
            let mut guard = engine.torrents.lock().unwrap();
            let entry = guard.get_mut(&opened.info_hash).unwrap();
            entry.full_video_ids.insert(video_id);
            entry.full_download_tasks.insert(
                video_id,
                ActiveFullDownload {
                    run_id,
                    cancel: CancellationToken::new(),
                },
            );
        }
        assert!(engine.is_full_download_active(&opened.info_hash, video_id));

        let restored = engine
            .rollback_full_download_state(&opened.info_hash, video_id, false, Some(run_id))
            .unwrap();
        assert_eq!(restored, HashSet::from([sub_id]));
        assert!(!engine.is_full_download_active(&opened.info_hash, video_id));

        engine.shutdown().await;
    }

    #[tokio::test]
    async fn chunk_coordinator_runs_parallel_reconciles_merges_and_cancels() {
        let dir = TempDir::new().unwrap();
        let src_mkv = dir.path().join("source.mkv");
        generate_test_mkv(&src_mkv, 7).unwrap();
        let store = Arc::new(ProjectStore::with_root(dir.path().join("app_data")).unwrap());
        let hash = "0123456789abcdef0123456789abcdef01234567".to_string();
        let file_info = TorrentFileInfo {
            file_id: 0,
            relative_path: PathBuf::from("source.mkv"),
            size_bytes: std::fs::metadata(&src_mkv).unwrap().len(),
            kind: FileKind::Video,
        };

        let (sub_tx, mut sub_rx) = unbounded_channel();
        let subscribers = Arc::new(Mutex::new(vec![sub_tx]));
        let repaint_cb = Arc::new(Mutex::new(None));
        let reconcile_lock = Arc::new(tokio::sync::Mutex::new(()));
        let currently_open_segments = Arc::new(Mutex::new(HashMap::new()));
        let input_source = src_mkv.to_string_lossy().into_owned();

        // First download [1000, 2000] and mark it currently open.
        let exit1 = execute_chunk_download_task(ChunkTaskContext {
            task_id: "t1".into(),
            hash: hash.clone(),
            file_info: file_info.clone(),
            input_source: input_source.clone(),
            start_ms: 1_000,
            end_ms: 2_000,
            currently_open_segments: currently_open_segments.clone(),
            store: store.clone(),
            reconcile_lock: reconcile_lock.clone(),
            cancel: CancellationToken::new(),
            subscribers: subscribers.clone(),
            repaint_cb: repaint_cb.clone(),
        })
        .await
        .unwrap();

        let seg1 = match exit1 {
            ChunkTaskExit::Completed(out) => {
                assert!(!out.currently_open_was_absorbed);
                out.segment
            }
            ChunkTaskExit::Cancelled => panic!("unexpected cancel"),
        };
        currently_open_segments
            .lock()
            .unwrap()
            .insert((hash.clone(), 0), seg1.id.clone());

        // Run overlapping [1800, 3500] and disjoint [4000, 4800] in parallel + 1 cancelled task.
        let cancel_tok = CancellationToken::new();
        cancel_tok.cancel();
        let (r2, r3, r_cancel) = tokio::join!(
            execute_chunk_download_task(ChunkTaskContext {
                task_id: "t2".into(),
                hash: hash.clone(),
                file_info: file_info.clone(),
                input_source: input_source.clone(),
                start_ms: 1_800,
                end_ms: 3_200,
                currently_open_segments: currently_open_segments.clone(),
                store: store.clone(),
                reconcile_lock: reconcile_lock.clone(),
                cancel: CancellationToken::new(),
                subscribers: subscribers.clone(),
                repaint_cb: repaint_cb.clone(),
            }),
            execute_chunk_download_task(ChunkTaskContext {
                task_id: "t3".into(),
                hash: hash.clone(),
                file_info: file_info.clone(),
                input_source: input_source.clone(),
                start_ms: 5_100,
                end_ms: 6_200,
                currently_open_segments: currently_open_segments.clone(),
                store: store.clone(),
                reconcile_lock: reconcile_lock.clone(),
                cancel: CancellationToken::new(),
                subscribers: subscribers.clone(),
                repaint_cb: repaint_cb.clone(),
            }),
            execute_chunk_download_task(ChunkTaskContext {
                task_id: "t_cancel".into(),
                hash: hash.clone(),
                file_info: file_info.clone(),
                input_source: input_source.clone(),
                start_ms: 0,
                end_ms: 1_000,
                currently_open_segments: currently_open_segments.clone(),
                store: store.clone(),
                reconcile_lock: reconcile_lock.clone(),
                cancel: cancel_tok,
                subscribers: subscribers.clone(),
                repaint_cb: repaint_cb.clone(),
            }),
        );

        assert!(matches!(r_cancel.unwrap(), ChunkTaskExit::Cancelled));
        let out2 = match r2.unwrap() {
            ChunkTaskExit::Completed(out) => out,
            ChunkTaskExit::Cancelled => panic!("t2 should complete"),
        };
        assert!(out2.currently_open_was_absorbed);
        assert!(out2.absorbed_segment_ids.contains(&seg1.id));
        assert!(matches!(r3.unwrap(), ChunkTaskExit::Completed(_)));

        let state = store.load_torrent_state(&hash).unwrap();
        let v_state = state.videos.iter().find(|v| v.file_id == 0).unwrap();
        assert_eq!(v_state.segments.len(), 2);

        let seg_dir = store.segments_dir(&hash);
        for entry in std::fs::read_dir(&seg_dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.ends_with(".tmp.mkv"), "leftover tmp file: {name}");
        }

        // Verify progress events were emitted.
        let mut saw_progress = false;
        while let Ok(ev) = sub_rx.try_recv() {
            if matches!(ev, EngineEvent::TaskProgress { .. }) {
                saw_progress = true;
            }
        }
        assert!(saw_progress);
    }

    #[tokio::test]
    async fn torrent_engine_opens_magnet_via_local_tracker_and_fetches_subtitles() {
        let dir = TempDir::new().unwrap();
        let seed_dir = dir.path().join("seed_magnet");
        std::fs::create_dir_all(&seed_dir).unwrap();
        std::fs::write(seed_dir.join("clip.mp4"), vec![0x42u8; 32 * 1024]).unwrap();
        let srt_bytes = b"1\n00:00:00,500 --> 00:00:01,500\nMagnet sub\n".to_vec();
        std::fs::write(seed_dir.join("clip.srt"), &srt_bytes).unwrap();

        let (seeder, _torrent_path, magnet, tracker_cancel) =
            start_local_seeder(&dir.path().join("seeder"), &seed_dir).await;

        let store = Arc::new(ProjectStore::with_root(dir.path().join("leecher_app")).unwrap());
        let engine = TorrentEngine::new_with_options(
            store,
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: false,
                magnet_resolve_timeout: Duration::from_secs(20),
                subtitle_read_timeout: Duration::from_secs(20),
            },
        )
        .await
        .unwrap();

        let opened = engine.open_magnet(&magnet).await.unwrap();
        assert_eq!(opened.video_files().len(), 1);
        assert_eq!(opened.subtitle_files().len(), 1);
        let sub_id = opened.subtitle_files()[0].file_id;
        assert_eq!(
            engine.selected_file_ids(&opened.info_hash),
            Some(HashSet::from([sub_id]))
        );

        let sub_read = engine
            .read_subtitle_bytes(&opened.info_hash, sub_id)
            .await
            .unwrap();
        assert_eq!(sub_read, srt_bytes);

        tracker_cancel.cancel();
        engine.shutdown().await;
        seeder.stop().await;
    }

    #[tokio::test]
    async fn reopened_finalized_video_resolves_local_file_path_and_clears_if_deleted_from_disk() {
        let dir = TempDir::new().unwrap();
        let seed_dir = dir.path().join("seed_restart");
        std::fs::create_dir_all(&seed_dir).unwrap();
        let src_mkv = seed_dir.join("movie.mkv");
        generate_test_mkv(&src_mkv, 4).unwrap();
        let original_mkv_bytes = std::fs::read(&src_mkv).unwrap();
        std::fs::write(
            seed_dir.join("movie.srt"),
            b"1\n00:00:00,000 --> 00:00:01,000\nHello\n",
        )
        .unwrap();

        let (seeder, torrent_path, _magnet, tracker_cancel) =
            start_local_seeder(&dir.path().join("seeder"), &seed_dir).await;

        let app_data = dir.path().join("app_data");
        let store = Arc::new(ProjectStore::with_root(app_data.clone()).unwrap());
        let engine = TorrentEngine::new_with_options(
            store.clone(),
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut events = engine.subscribe_events();
        let opened = engine.open_torrent_file(&torrent_path).await.unwrap();
        let video_id = opened.video_files()[0].file_id;
        let sub_id = opened.subtitle_files()[0].file_id;

        engine
            .start_full_download(&opened.info_hash, video_id)
            .await
            .unwrap();

        let full_local_path = loop {
            let ev = tokio::time::timeout(Duration::from_secs(30), events.recv())
                .await
                .expect("timed out waiting for FullDownloadCompleted")
                .expect("event channel closed");
            match ev {
                EngineEvent::FullDownloadCompleted {
                    file_id,
                    local_path,
                    ..
                } if file_id == video_id => break local_path,
                EngineEvent::TaskFailed { error, .. } => {
                    panic!("unexpected failure during full download: {error}");
                }
                _ => {}
            }
        };
        assert_eq!(std::fs::read(&full_local_path).unwrap(), original_mkv_bytes);

        engine.close_torrent(&opened.info_hash).await.unwrap();
        tracker_cancel.cancel();
        engine.shutdown().await;
        seeder.stop().await;

        // Reopen in a fresh TorrentEngine (no seeder, subtitles-only `only_files` by default).
        let store2 = Arc::new(ProjectStore::with_root(app_data.clone()).unwrap());
        let engine2 = TorrentEngine::new_with_options(
            store2.clone(),
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let reopened = engine2.open_torrent_file(&torrent_path).await.unwrap();
        assert_eq!(
            engine2.selected_file_ids(&reopened.info_hash),
            Some(HashSet::from([sub_id]))
        );
        assert_eq!(
            engine2.local_file_path(&reopened.info_hash, video_id),
            Some(full_local_path.clone())
        );
        let persisted_ok = store2.load_torrent_state(&reopened.info_hash).unwrap();
        assert!(
            persisted_ok
                .videos
                .iter()
                .find(|v| v.file_id == video_id)
                .unwrap()
                .is_fully_downloaded
        );
        engine2.shutdown().await;

        // Delete the finalized video file from disk and reopen in a third engine:
        // `local_file_path()` must return None and `is_fully_downloaded` must be cleared.
        std::fs::remove_file(&full_local_path).unwrap();
        let store3 = Arc::new(ProjectStore::with_root(app_data).unwrap());
        let engine3 = TorrentEngine::new_with_options(
            store3.clone(),
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let reopened_missing = engine3.open_torrent_file(&torrent_path).await.unwrap();
        assert!(
            engine3
                .local_file_path(&reopened_missing.info_hash, video_id)
                .is_none()
        );
        let persisted_cleared = store3
            .load_torrent_state(&reopened_missing.info_hash)
            .unwrap();
        assert!(
            !persisted_cleared
                .videos
                .iter()
                .find(|v| v.file_id == video_id)
                .unwrap()
                .is_fully_downloaded
        );
        engine3.shutdown().await;
    }

    #[tokio::test]
    async fn rapid_stop_then_start_full_download_preserves_new_task_token() {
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
                name: Some("rapid_restart_pack"),
                trackers: vec![],
                piece_length: Some(16 * 1024),
            },
            &spawner,
        )
        .await
        .unwrap();
        let torrent_path = dir.path().join("rapid.torrent");
        std::fs::write(&torrent_path, created.as_bytes().unwrap()).unwrap();

        let store = Arc::new(ProjectStore::with_root(dir.path().join("app_data")).unwrap());
        let engine = TorrentEngine::new_with_options(
            store,
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let opened = engine.open_torrent_file(&torrent_path).await.unwrap();
        let video_id = opened.video_files()[0].file_id;
        let task_id = TorrentEngine::full_download_task_id(&opened.info_hash, video_id);

        engine
            .start_full_download(&opened.info_hash, video_id)
            .await
            .unwrap();
        engine
            .stop_full_download(&opened.info_hash, video_id)
            .await
            .unwrap();
        engine
            .start_full_download(&opened.info_hash, video_id)
            .await
            .unwrap();

        // Allow the cancelled first monitor task to unwind completely.
        tokio::time::sleep(Duration::from_millis(120)).await;

        assert!(engine.is_full_download_active(&opened.info_hash, video_id));
        assert!(
            engine
                .task_tokens
                .lock()
                .unwrap()
                .contains_key(&task_id)
        );

        engine.stop_full_download(&opened.info_hash, video_id).await.unwrap();
        engine.shutdown().await;
    }

    #[test]
    fn should_trigger_stall_recovery_tracks_fetched_bytes_and_connecting_peers() {
        let baseline = StallBaseline {
            have_bytes: 0,
            fetched_bytes: 512 * 1024,
        };

        // Active multi-MB piece download: fetched_bytes advances while have_bytes is still 0.
        assert!(!should_trigger_stall_recovery(
            baseline,
            0,
            1_536 * 1024,
            0,
        ));

        // Completed piece progress also prevents stall recovery.
        assert!(!should_trigger_stall_recovery(
            baseline,
            4 * 1024 * 1024,
            512 * 1024,
            0,
        ));

        // Peers actively connecting/handshaking must not be disconnected.
        assert!(!should_trigger_stall_recovery(
            baseline,
            0,
            512 * 1024,
            2,
        ));

        // Both have_bytes and fetched_bytes stalled with connecting == 0 triggers recovery.
        assert!(should_trigger_stall_recovery(
            baseline,
            0,
            512 * 1024,
            0,
        ));
    }

    #[tokio::test]
    async fn open_magnet_caches_source_torrent_and_reopens_offline_fast() {
        let dir = TempDir::new().unwrap();
        let seed_dir = dir.path().join("seed_magnet_cache");
        std::fs::create_dir_all(&seed_dir).unwrap();
        std::fs::write(seed_dir.join("movie.mkv"), vec![0x22u8; 32 * 1024]).unwrap();
        let srt_bytes = b"1\n00:00:00,500 --> 00:00:01,500\nOffline cached magnet sub\n".to_vec();
        std::fs::write(seed_dir.join("movie.srt"), &srt_bytes).unwrap();

        let (seeder, _torrent_path, magnet, tracker_cancel) =
            start_local_seeder(&dir.path().join("seeder"), &seed_dir).await;

        let app_data = dir.path().join("leecher_app");
        let store = Arc::new(ProjectStore::with_root(app_data.clone()).unwrap());
        let engine = TorrentEngine::new_with_options(
            store.clone(),
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: false,
                magnet_resolve_timeout: Duration::from_secs(20),
                subtitle_read_timeout: Duration::from_secs(20),
            },
        )
        .await
        .unwrap();

        let opened = engine.open_magnet(&magnet).await.unwrap();
        let cached_source = store.torrent_dir(&opened.info_hash).join("source.torrent");
        assert!(cached_source.is_file(), "open_magnet must cache source.torrent locally");
        engine.close_torrent(&opened.info_hash).await.unwrap();
        tracker_cancel.cancel();
        engine.shutdown().await;
        seeder.stop().await;

        // Fresh engine completely offline (no seeder, no trackers, no DHT):
        // opening the magnet URI must succeed quickly using cached source.torrent + fastresume.
        let store2 = Arc::new(ProjectStore::with_root(app_data).unwrap());
        let engine2 = TorrentEngine::new_with_options(
            store2.clone(),
            TorrentEngineOptions {
                disable_dht: true,
                disable_lsd: true,
                disable_trackers: true,
                magnet_resolve_timeout: Duration::from_secs(2),
                subtitle_read_timeout: Duration::from_secs(2),
            },
        )
        .await
        .unwrap();

        let reopened = engine2.open_magnet(&magnet).await.unwrap();
        assert_eq!(reopened.info_hash, opened.info_hash);
        assert_eq!(reopened.files.len(), 2);
        engine2.remove_torrent_from_session(&reopened.info_hash).await.unwrap();
        store2.remove_torrent(&reopened.info_hash, true).unwrap();
        assert!(!store2.torrent_dir(&reopened.info_hash).exists());
        engine2.shutdown().await;
    }
}
