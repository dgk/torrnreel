use crate::chunk_cache::local_to_global_ms;
use anyhow::{Context, Result};
use ffmpeg_the_third as ffmpeg;
use ffmpeg_the_third::rescale::Rescale;
use rodio::Source;
use std::collections::VecDeque;
use std::fmt;
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const AUDIO_OUTPUT_RATE: u32 = 48_000;
const AUDIO_OUTPUT_CHANNELS: u16 = 2;
const AUDIO_PREBUFFER_MS: u64 = 350;
const AUDIO_MAX_QUEUED_FRAMES: usize = (AUDIO_OUTPUT_RATE as usize) * 2;
const AUDIO_POLL_BATCH_SAMPLES: usize = 1_024;
const MAX_QUEUED_VIDEO_FRAMES: usize = 32;
const POSITION_EMIT_INTERVAL: Duration = Duration::from_millis(50);
const MAX_PLAYBACK_WAIT: Duration = Duration::from_millis(15);
const STEP_BACKWARD_SEEK_MARGIN_MS: u64 = 2_000;
const MAX_INITIAL_AUDIO_GAP_MS: u64 = 2_000;

/// Control commands accepted by [`MediaPlayerHandle`].
#[derive(Debug, Clone)]
pub enum PlayerCommand {
    LoadSegment {
        path: PathBuf,
        segment_start_ms: u64,
        fps: f64,
        initial_global_ms: Option<u64>,
        auto_play: bool,
    },
    Play,
    Pause,
    Unload,
    SeekGlobal(u64),
    StepFrame {
        target_ms: u64,
        delta_frames: i32,
    },
    SetAudioTrack(usize),
    SetVolume(f32),
    Shutdown,
}

/// Events emitted by the media player worker thread.
#[derive(Clone)]
pub enum PlayerEvent {
    FrameReady {
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        global_ms: u64,
    },
    PositionUpdated(u64),
    PlaybackStateChanged {
        playing: bool,
    },
    StepFrameResult {
        target_ms: u64,
        landed_ms: u64,
    },
    Error(String),
}

impl fmt::Debug for PlayerEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameReady {
                rgba,
                width,
                height,
                global_ms,
            } => f
                .debug_struct("FrameReady")
                .field("rgba_len", &rgba.len())
                .field("width", width)
                .field("height", height)
                .field("global_ms", global_ms)
                .finish(),
            Self::PositionUpdated(ms) => f.debug_tuple("PositionUpdated").field(ms).finish(),
            Self::PlaybackStateChanged { playing } => f
                .debug_struct("PlaybackStateChanged")
                .field("playing", playing)
                .finish(),
            Self::StepFrameResult {
                target_ms,
                landed_ms,
            } => f
                .debug_struct("StepFrameResult")
                .field("target_ms", target_ms)
                .field("landed_ms", landed_ms)
                .finish(),
            Self::Error(err) => f.debug_tuple("Error").field(err).finish(),
        }
    }
}

/// Handle for driving the background media decoding and playback worker thread.
pub struct MediaPlayerHandle {
    cmd_tx: mpsc::Sender<PlayerCommand>,
    event_rx: mpsc::Receiver<PlayerEvent>,
    worker: Option<JoinHandle<()>>,
}

impl MediaPlayerHandle {
    /// Spawns a dedicated worker thread owning FFmpeg decode contexts and optional `rodio` audio output.
    pub fn spawn(repaint_cb: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();

        let worker = thread::Builder::new()
            .name("torrnreel-media-player".to_string())
            .spawn(move || run_worker(cmd_rx, event_tx, repaint_cb))
            .expect("failed to spawn media player worker thread");

        Self {
            cmd_tx,
            event_rx,
            worker: Some(worker),
        }
    }

    /// Sends a command to the media player worker thread.
    pub fn send(&self, cmd: PlayerCommand) -> std::result::Result<(), mpsc::SendError<PlayerCommand>> {
        self.cmd_tx.send(cmd)
    }

    /// Polls for the next [`PlayerEvent`] without blocking.
    pub fn try_recv(&self) -> std::result::Result<PlayerEvent, mpsc::TryRecvError> {
        self.event_rx.try_recv()
    }

    /// Blocks up to `timeout` waiting for the next [`PlayerEvent`].
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<PlayerEvent, mpsc::RecvTimeoutError> {
        self.event_rx.recv_timeout(timeout)
    }

    /// Returns a reference to the underlying event receiver.
    pub fn events(&self) -> &mpsc::Receiver<PlayerEvent> {
        &self.event_rx
    }

    /// Requests worker shutdown and waits for the worker thread to terminate.
    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(PlayerCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MediaPlayerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct AudioQueueInner {
    samples: VecDeque<f32>,
    ended: bool,
}

struct SharedAudioQueue {
    inner: Mutex<AudioQueueInner>,
    epoch: AtomicU64,
    played_frames: AtomicU64,
    active: AtomicBool,
    drained: AtomicBool,
    shutdown: AtomicBool,
}

impl SharedAudioQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(AudioQueueInner {
                samples: VecDeque::new(),
                ended: false,
            }),
            epoch: AtomicU64::new(0),
            played_frames: AtomicU64::new(0),
            active: AtomicBool::new(false),
            drained: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
        })
    }

    fn clear_and_pause(&self) {
        self.active.store(false, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut guard) = self.inner.lock() {
            guard.samples.clear();
            guard.ended = false;
        }
        self.played_frames.store(0, Ordering::Release);
        self.drained.store(false, Ordering::Release);
    }

    fn push_interleaved(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            guard.samples.extend(samples.iter().copied());
            self.drained.store(false, Ordering::Release);
        }
    }

    fn mark_ended(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.ended = true;
            if guard.samples.is_empty() {
                self.drained.store(true, Ordering::Release);
            }
        }
    }

    fn queued_frames(&self) -> usize {
        self.inner
            .lock()
            .map(|g| g.samples.len() / usize::from(AUDIO_OUTPUT_CHANNELS))
            .unwrap_or(0)
    }

    fn queued_ms(&self) -> u64 {
        (self.queued_frames() as u64).saturating_mul(1_000) / u64::from(AUDIO_OUTPUT_RATE)
    }

    fn played_ms(&self) -> u64 {
        let frames = self.played_frames.load(Ordering::Acquire);
        frames.saturating_mul(1_000) / u64::from(AUDIO_OUTPUT_RATE)
    }
}

struct StreamingAudioSource {
    queue: Arc<SharedAudioQueue>,
    local_buf: VecDeque<f32>,
    local_epoch: u64,
    channel_phase: u16,
}

impl StreamingAudioSource {
    fn new(queue: Arc<SharedAudioQueue>) -> Self {
        let epoch = queue.epoch.load(Ordering::Acquire);
        Self {
            queue,
            local_buf: VecDeque::with_capacity(AUDIO_POLL_BATCH_SAMPLES),
            local_epoch: epoch,
            channel_phase: 0,
        }
    }

    fn sync_epoch(&mut self) {
        let current = self.queue.epoch.load(Ordering::Acquire);
        if current != self.local_epoch {
            self.local_buf.clear();
            self.local_epoch = current;
            self.channel_phase = 0;
        }
    }
}

impl Iterator for StreamingAudioSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.queue.shutdown.load(Ordering::Acquire) {
            return None;
        }
        self.sync_epoch();
        if self.channel_phase == 0 && !self.queue.active.load(Ordering::Acquire) {
            return Some(0.0);
        }

        if self.local_buf.is_empty()
            && let Ok(mut guard) = self.queue.inner.lock()
        {
            let current = self.queue.epoch.load(Ordering::Acquire);
            if current != self.local_epoch {
                self.local_buf.clear();
                self.local_epoch = current;
                self.channel_phase = 0;
            }
            let available = guard.samples.len();
            let take = available.min(AUDIO_POLL_BATCH_SAMPLES);
            let aligned = take - (take % usize::from(AUDIO_OUTPUT_CHANNELS));
            for _ in 0..aligned {
                if let Some(s) = guard.samples.pop_front() {
                    self.local_buf.push_back(s);
                }
            }
            if self.local_buf.is_empty() && guard.ended {
                self.queue.drained.store(true, Ordering::Release);
            }
        }

        if let Some(sample) = self.local_buf.pop_front() {
            self.channel_phase += 1;
            if self.channel_phase >= AUDIO_OUTPUT_CHANNELS {
                self.channel_phase = 0;
                self.queue.played_frames.fetch_add(1, Ordering::Release);
            }
            Some(sample)
        } else {
            Some(0.0)
        }
    }
}

impl Source for StreamingAudioSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        NonZero::new(AUDIO_OUTPUT_CHANNELS).expect("non-zero audio channels")
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        NonZero::new(AUDIO_OUTPUT_RATE).expect("non-zero audio sample rate")
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

struct AudioOutput {
    _device_sink: rodio::MixerDeviceSink,
    player: rodio::Player,
    queue: Arc<SharedAudioQueue>,
}

impl AudioOutput {
    fn try_open() -> Option<Self> {
        let mut device_sink = match rodio::DeviceSinkBuilder::open_default_sink() {
            Ok(sink) => sink,
            Err(err) => {
                tracing::warn!(
                    "audio device unavailable ({err}); falling back to clock-only A/V sync"
                );
                return None;
            }
        };
        device_sink.log_on_drop(false);
        let player = rodio::Player::connect_new(device_sink.mixer());
        player.pause();
        let queue = SharedAudioQueue::new();
        player.append(StreamingAudioSource::new(queue.clone()));
        Some(Self {
            _device_sink: device_sink,
            player,
            queue,
        })
    }

    fn reset_and_pause(&self) {
        self.player.pause();
        self.queue.clear_and_pause();
    }

    fn set_playing(&self, playing: bool) {
        if playing {
            self.queue.active.store(true, Ordering::Release);
            self.player.play();
        } else {
            self.queue.active.store(false, Ordering::Release);
            self.player.pause();
        }
    }

    fn set_volume(&self, volume: f32) {
        self.player.set_volume(volume.max(0.0));
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.queue.shutdown.store(true, Ordering::Release);
        self.player.stop();
    }
}

enum DecodedStep {
    Video {
        pts_ms: u64,
        frame: ffmpeg::frame::Video,
    },
    Audio {
        pts_ms: u64,
        samples: Vec<f32>,
    },
    Eof,
}

struct LoadedMedia {
    segment_start_ms: u64,
    frame_dur_ms: u64,
    ictx: ffmpeg::format::context::Input,
    video_stream_idx: usize,
    video_tb: ffmpeg::Rational,
    video_decoder: ffmpeg::decoder::Video,
    sws: Option<ffmpeg::software::scaling::Context>,
    rgba_scratch: ffmpeg::frame::Video,
    audio_stream_idx: Option<usize>,
    audio_tb: Option<ffmpeg::Rational>,
    audio_decoder: Option<ffmpeg::decoder::Audio>,
    swr: Option<ffmpeg::software::resampling::Context>,
    demux_eof: bool,
    video_eof: bool,
    audio_eof: bool,
    video_queue: VecDeque<(u64, ffmpeg::frame::Video)>,
    last_emitted_local_ms: u64,
    last_position_emit_instant: Instant,
    clock_anchor_local_ms: u64,
    clock_anchor_instant: Instant,
    audio_anchor_local_ms: u64,
    audio_stream_started: bool,
    needs_resync_seek: bool,
}

impl LoadedMedia {
    fn open(
        path: &Path,
        segment_start_ms: u64,
        fps_hint: f64,
        desired_audio_stream: Option<usize>,
    ) -> Result<Self> {
        let ictx = ffmpeg::format::input(path)
            .with_context(|| format!("failed to open media segment {}", path.display()))?;
        let v_stream = ictx
            .streams()
            .best(ffmpeg::media::Type::Video)
            .ok_or_else(|| anyhow::anyhow!("no video stream in {}", path.display()))?;

        let video_stream_idx = v_stream.index();
        let video_tb = v_stream.time_base();
        let fps = resolve_fps(fps_hint, &v_stream);
        let frame_dur_ms = (1_000.0 / fps).round().max(1.0) as u64;

        let video_decoder = ffmpeg::codec::context::Context::from_parameters(v_stream.parameters())
            .context("failed to build video codec context")?
            .decoder()
            .video()
            .context("failed to open video decoder")?;

        let audio_stream_idx = resolve_audio_stream_index(&ictx, desired_audio_stream);
        let (audio_decoder, audio_tb) = match audio_stream_idx {
            Some(idx) => {
                let (dec, tb) = open_audio_decoder(&ictx, idx)?;
                (Some(dec), Some(tb))
            }
            None => (None, None),
        };

        let now = Instant::now();
        Ok(Self {
            segment_start_ms,
            frame_dur_ms,
            ictx,
            video_stream_idx,
            video_tb,
            video_decoder,
            sws: None,
            rgba_scratch: ffmpeg::frame::Video::empty(),
            audio_stream_idx,
            audio_tb,
            audio_decoder,
            swr: None,
            demux_eof: false,
            video_eof: false,
            audio_eof: audio_stream_idx.is_none(),
            video_queue: VecDeque::new(),
            last_emitted_local_ms: 0,
            last_position_emit_instant: now,
            clock_anchor_local_ms: 0,
            clock_anchor_instant: now,
            audio_anchor_local_ms: 0,
            audio_stream_started: false,
            needs_resync_seek: false,
        })
    }

    fn seek_and_reset(&mut self, local_ms: u64) -> Result<()> {
        seek_local_ms(&mut self.ictx, local_ms)?;
        self.video_decoder.flush();
        if let Some(a_dec) = self.audio_decoder.as_mut() {
            a_dec.flush();
        }
        self.swr = None;
        self.demux_eof = false;
        self.video_eof = false;
        self.audio_eof = self.audio_stream_idx.is_none();
        self.video_queue.clear();
        self.audio_stream_started = false;
        self.needs_resync_seek = false;
        Ok(())
    }

    fn next_decoded_item(&mut self, decode_audio: bool) -> Result<DecodedStep> {
        loop {
            if !self.video_eof {
                let mut v_frame = ffmpeg::frame::Video::empty();
                match self.video_decoder.receive_frame(&mut v_frame) {
                    Ok(()) => {
                        let pts_ms = frame_pts_ms(&v_frame, self.video_tb)
                            .unwrap_or(self.last_emitted_local_ms);
                        return Ok(DecodedStep::Video {
                            pts_ms,
                            frame: v_frame,
                        });
                    }
                    Err(err) if is_eagain(&err) => {}
                    Err(ffmpeg::Error::Eof) => {
                        self.video_eof = true;
                    }
                    Err(err) => return Err(err.into()),
                }
            }

            if decode_audio
                && !self.audio_eof
                && let (Some(a_dec), Some(a_tb)) = (self.audio_decoder.as_mut(), self.audio_tb)
            {
                let mut a_frame = ffmpeg::frame::Audio::empty();
                match a_dec.receive_frame(&mut a_frame) {
                    Ok(()) => {
                        let pts_ms = frame_pts_ms(&a_frame, a_tb).unwrap_or(0);
                        let mut samples = Vec::new();
                        resample_audio_frame(&mut self.swr, &a_frame, &mut samples)?;
                        return Ok(DecodedStep::Audio { pts_ms, samples });
                    }
                    Err(err) if is_eagain(&err) => {}
                    Err(ffmpeg::Error::Eof) => {
                        self.audio_eof = true;
                        let mut tail = Vec::new();
                        flush_audio_resampler(&mut self.swr, &mut tail);
                        if !tail.is_empty() {
                            return Ok(DecodedStep::Audio {
                                pts_ms: self.last_emitted_local_ms,
                                samples: tail,
                            });
                        }
                    }
                    Err(err) => return Err(err.into()),
                }
            }

            if self.demux_eof {
                if self.video_eof && (!decode_audio || self.audio_eof) {
                    return Ok(DecodedStep::Eof);
                }
                continue;
            }

            let mut pkt = ffmpeg::Packet::empty();
            match pkt.read(&mut self.ictx) {
                Ok(()) => {
                    let stream = pkt.stream();
                    if stream == self.video_stream_idx {
                        if let Err(err) = self.video_decoder.send_packet(&pkt)
                            && !is_eagain(&err)
                        {
                            tracing::debug!("skipping unreadable video packet: {err}");
                        }
                    } else if decode_audio
                        && Some(stream) == self.audio_stream_idx
                        && let Some(a_dec) = self.audio_decoder.as_mut()
                        && let Err(err) = a_dec.send_packet(&pkt)
                        && !is_eagain(&err)
                    {
                        tracing::debug!("skipping unreadable audio packet: {err}");
                    }
                }
                Err(ffmpeg::Error::Eof) => {
                    self.demux_eof = true;
                    let _ = self.video_decoder.send_eof();
                    if let Some(a_dec) = self.audio_decoder.as_mut() {
                        let _ = a_dec.send_eof();
                    }
                }
                Err(err) => return Err(err.into()),
            }
        }
    }

    fn frame_to_rgba(&mut self, frame: &ffmpeg::frame::Video) -> Result<(Vec<u8>, u32, u32)> {
        convert_video_to_rgba(&mut self.sws, &mut self.rgba_scratch, frame)
    }

    fn current_clock_local_ms(&mut self, volume: f32, audio_out: Option<&AudioOutput>) -> u64 {
        let wall_ms = self
            .clock_anchor_local_ms
            .saturating_add(self.clock_anchor_instant.elapsed().as_millis() as u64);

        let Some(out) = audio_out else {
            return wall_ms;
        };
        if volume <= 0.0001
            || self.audio_stream_idx.is_none()
            || !self.audio_stream_started
            || out.queue.drained.load(Ordering::Acquire)
        {
            return wall_ms;
        }

        let audio_ms = self.audio_anchor_local_ms.saturating_add(out.queue.played_ms());
        self.clock_anchor_local_ms = audio_ms;
        self.clock_anchor_instant = Instant::now();
        audio_ms
    }

    fn snapshot_wall_clock(&mut self, playing: bool, volume: f32, audio_out: Option<&AudioOutput>) -> u64 {
        let now_ms = if playing {
            self.current_clock_local_ms(volume, audio_out)
        } else {
            self.clock_anchor_local_ms
        };
        self.clock_anchor_local_ms = now_ms;
        self.clock_anchor_instant = Instant::now();
        now_ms
    }
}

struct WorkerState {
    playing: bool,
    volume: f32,
    desired_audio_stream: Option<usize>,
    audio_out: Option<AudioOutput>,
    loaded: Option<LoadedMedia>,
    event_tx: mpsc::Sender<PlayerEvent>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
}

impl WorkerState {
    fn emit(&self, event: PlayerEvent) {
        let _ = self.event_tx.send(event);
    }

    fn emit_and_repaint(&self, event: PlayerEvent) {
        self.emit(event);
        (self.repaint_cb)();
    }

    fn emit_error(&self, msg: impl Into<String>) {
        self.emit_and_repaint(PlayerEvent::Error(msg.into()));
    }

    fn set_playing_state(&mut self, playing: bool) {
        self.playing = playing;
        if let Some(out) = self.audio_out.as_ref() {
            out.set_playing(playing);
        }
        self.emit_and_repaint(PlayerEvent::PlaybackStateChanged { playing });
    }

    fn handle_load_segment(
        &mut self,
        path: PathBuf,
        segment_start_ms: u64,
        fps: f64,
        initial_global_ms: Option<u64>,
        auto_play: bool,
    ) {
        if let Some(out) = self.audio_out.as_ref() {
            out.reset_and_pause();
        }
        self.loaded = None;

        let mut media = match LoadedMedia::open(&path, segment_start_ms, fps, self.desired_audio_stream)
        {
            Ok(m) => m,
            Err(err) => {
                self.set_playing_state(false);
                self.emit_error(format!("{err:#}"));
                return;
            }
        };

        let target_local_ms = initial_global_ms
            .unwrap_or(segment_start_ms)
            .saturating_sub(segment_start_ms);

        if let Err(err) = self.seek_media_to_local(&mut media, target_local_ms, auto_play) {
            self.set_playing_state(false);
            self.emit_error(format!("{err:#}"));
            return;
        }

        let start_play = auto_play && !media.video_eof;
        self.loaded = Some(media);
        self.set_playing_state(start_play);
    }

    fn handle_seek_global(&mut self, global_ms: u64) {
        let was_playing = self.playing;
        if let Some(out) = self.audio_out.as_ref() {
            out.reset_and_pause();
        }

        let Some(mut media) = self.loaded.take() else {
            return;
        };
        let target_local_ms = global_ms.saturating_sub(media.segment_start_ms);
        let res = self.seek_media_to_local(&mut media, target_local_ms, was_playing);
        if let Err(err) = res {
            self.loaded = Some(media);
            self.set_playing_state(false);
            self.emit_error(format!("{err:#}"));
            return;
        }

        let should_play = was_playing && !media.video_eof;
        self.loaded = Some(media);
        if should_play != was_playing {
            self.set_playing_state(should_play);
        } else if let Some(out) = self.audio_out.as_ref() {
            out.set_playing(should_play);
        }
    }

    fn handle_play(&mut self) {
        if self.playing {
            return;
        }
        let Some(mut media) = self.loaded.take() else {
            return;
        };
        let need_reseek =
            media.needs_resync_seek || (media.video_eof && media.video_queue.is_empty());
        if need_reseek {
            let resume_local = if media.video_eof && media.video_queue.is_empty() {
                0
            } else {
                media.clock_anchor_local_ms
            };
            if let Some(out) = self.audio_out.as_ref() {
                out.reset_and_pause();
            }
            if let Err(err) = self.seek_media_to_local(&mut media, resume_local, true) {
                self.loaded = Some(media);
                self.emit_error(format!("{err:#}"));
                return;
            }
        } else {
            media.clock_anchor_instant = Instant::now();
        }
        self.loaded = Some(media);
        self.set_playing_state(true);
    }

    fn handle_pause(&mut self) {
        if let Some(media) = self.loaded.as_mut() {
            media.snapshot_wall_clock(self.playing, self.volume, self.audio_out.as_ref());
        }
        if self.playing {
            self.set_playing_state(false);
        } else if let Some(out) = self.audio_out.as_ref() {
            out.set_playing(false);
        }
    }

    fn handle_unload(&mut self) {
        if self.playing {
            self.set_playing_state(false);
        }
        if let Some(out) = self.audio_out.as_ref() {
            out.reset_and_pause();
        }
        self.loaded = None;
    }

    fn handle_step_frame(&mut self, target_ms: u64, delta_frames: i32) {
        if self.playing {
            self.set_playing_state(false);
        }
        if let Some(out) = self.audio_out.as_ref() {
            out.reset_and_pause();
        }

        let Some(mut media) = self.loaded.take() else {
            return;
        };
        let target_local_ms = target_ms.saturating_sub(media.segment_start_ms);
        let chosen = if delta_frames >= 0 {
            step_forward(&mut media, target_local_ms, delta_frames as usize)
        } else {
            step_backward(&mut media, target_local_ms, delta_frames.unsigned_abs() as usize)
        };

        match chosen {
            Ok(Some((chosen_pts_ms, frame))) => {
                match media.frame_to_rgba(&frame) {
                    Ok((rgba, width, height)) => {
                        let global_ms = local_to_global_ms(media.segment_start_ms, chosen_pts_ms);
                        let now = Instant::now();
                        media.last_emitted_local_ms = chosen_pts_ms;
                        media.last_position_emit_instant = now;
                        media.clock_anchor_local_ms = chosen_pts_ms;
                        media.clock_anchor_instant = now;
                        media.audio_anchor_local_ms = chosen_pts_ms;
                        media.video_queue.clear();
                        media.needs_resync_seek = true;

                        self.emit(PlayerEvent::FrameReady {
                            rgba,
                            width,
                            height,
                            global_ms,
                        });
                        self.emit(PlayerEvent::PositionUpdated(global_ms));
                        self.emit_and_repaint(PlayerEvent::StepFrameResult {
                            target_ms,
                            landed_ms: global_ms,
                        });
                    }
                    Err(err) => self.emit_error(format!("{err:#}")),
                }
            }
            Ok(None) => {
                self.emit_error("no video frames decoded during step".to_string());
            }
            Err(err) => {
                self.emit_error(format!("{err:#}"));
            }
        }
        self.loaded = Some(media);
    }

    fn handle_set_audio_track(&mut self, requested_stream: usize) {
        self.desired_audio_stream = Some(requested_stream);
        let Some(mut media) = self.loaded.take() else {
            return;
        };

        let resolved = resolve_audio_stream_index(&media.ictx, Some(requested_stream));
        if resolved == media.audio_stream_idx {
            self.loaded = Some(media);
            return;
        }

        let current_local_ms =
            media.snapshot_wall_clock(self.playing, self.volume, self.audio_out.as_ref());
        let was_playing = self.playing;
        if let Some(out) = self.audio_out.as_ref() {
            out.reset_and_pause();
        }

        media.audio_stream_idx = resolved;
        media.swr = None;
        match resolved {
            Some(idx) => match open_audio_decoder(&media.ictx, idx) {
                Ok((dec, tb)) => {
                    media.audio_decoder = Some(dec);
                    media.audio_tb = Some(tb);
                    media.audio_eof = false;
                }
                Err(err) => {
                    media.audio_decoder = None;
                    media.audio_tb = None;
                    media.audio_stream_idx = None;
                    media.audio_eof = true;
                    tracing::warn!("failed to open audio track {idx}: {err:#}");
                }
            },
            None => {
                media.audio_decoder = None;
                media.audio_tb = None;
                media.audio_eof = true;
            }
        }

        if let Err(err) = self.seek_media_to_local(&mut media, current_local_ms, was_playing) {
            self.loaded = Some(media);
            self.set_playing_state(false);
            self.emit_error(format!("{err:#}"));
            return;
        }

        let should_play = was_playing && !media.video_eof;
        self.loaded = Some(media);
        if should_play != was_playing {
            self.set_playing_state(should_play);
        } else if let Some(out) = self.audio_out.as_ref() {
            out.set_playing(should_play);
        }
    }

    fn handle_set_volume(&mut self, volume: f32) {
        if !volume.is_finite() {
            return;
        }
        let clamped = volume.clamp(0.0, 2.0);
        let was_muted = self.volume <= 0.0001;
        let now_muted = clamped <= 0.0001;

        if let Some(media) = self.loaded.as_mut() {
            if !was_muted && now_muted {
                media.snapshot_wall_clock(self.playing, self.volume, self.audio_out.as_ref());
            } else if was_muted
                && !now_muted
                && let Some(out) = self.audio_out.as_ref()
                && media.audio_stream_idx.is_some()
                && media.audio_stream_started
                && !out.queue.drained.load(Ordering::Acquire)
            {
                let audio_ms = media.audio_anchor_local_ms.saturating_add(out.queue.played_ms());
                media.clock_anchor_local_ms = audio_ms;
                media.clock_anchor_instant = Instant::now();
            }
        }

        self.volume = clamped;
        if let Some(out) = self.audio_out.as_ref() {
            out.set_volume(clamped);
        }
    }

    fn seek_media_to_local(
        &self,
        media: &mut LoadedMedia,
        target_local_ms: u64,
        prepare_audio: bool,
    ) -> Result<()> {
        media.seek_and_reset(target_local_ms)?;

        let decode_audio = prepare_audio && self.audio_out.is_some() && media.audio_stream_idx.is_some();
        let mut buffered_audio: Vec<(u64, Vec<f32>)> = Vec::new();
        let mut chosen_video: Option<(u64, ffmpeg::frame::Video)> = None;

        loop {
            match media.next_decoded_item(decode_audio)? {
                DecodedStep::Video { pts_ms, frame } => {
                    chosen_video = Some((pts_ms, frame));
                    if pts_ms >= target_local_ms {
                        break;
                    }
                }
                DecodedStep::Audio { pts_ms, samples } => {
                    if decode_audio {
                        buffered_audio.push((pts_ms, samples));
                    }
                }
                DecodedStep::Eof => break,
            }
        }

        let (landed_local_ms, video_frame) = match chosen_video {
            Some(pair) => pair,
            None => anyhow::bail!("segment contains no decodable video frames"),
        };

        let (rgba, width, height) = media.frame_to_rgba(&video_frame)?;
        let global_ms = local_to_global_ms(media.segment_start_ms, landed_local_ms);
        let now = Instant::now();
        media.last_emitted_local_ms = landed_local_ms;
        media.last_position_emit_instant = now;
        media.clock_anchor_local_ms = landed_local_ms;
        media.clock_anchor_instant = now;
        media.audio_anchor_local_ms = landed_local_ms;
        media.audio_stream_started = false;
        media.needs_resync_seek =
            !decode_audio && self.audio_out.is_some() && media.audio_stream_idx.is_some();

        if decode_audio && let Some(out) = self.audio_out.as_ref() {
            for (a_pts_ms, samples) in buffered_audio {
                push_aligned_audio(media, out, a_pts_ms, &samples, landed_local_ms);
            }
            if media.audio_eof {
                out.queue.mark_ended();
            }
        }

        self.emit(PlayerEvent::FrameReady {
            rgba,
            width,
            height,
            global_ms,
        });
        self.emit_and_repaint(PlayerEvent::PositionUpdated(global_ms));
        Ok(())
    }

    fn step_playback(&mut self) -> Duration {
        let Some(mut media) = self.loaded.take() else {
            return MAX_PLAYBACK_WAIT;
        };

        // Fill audio buffer ahead and decode next video frame if needed.
        let decode_audio = self.audio_out.is_some() && media.audio_stream_idx.is_some();
        loop {
            let need_audio = decode_audio
                && !media.audio_eof
                && self
                    .audio_out
                    .as_ref()
                    .is_some_and(|out| out.queue.queued_ms() < AUDIO_PREBUFFER_MS);
            let need_video = media.video_queue.is_empty() && !media.video_eof;
            let audio_queue_full = self
                .audio_out
                .as_ref()
                .is_some_and(|out| out.queue.queued_frames() >= AUDIO_MAX_QUEUED_FRAMES);
            let video_queue_full = media.video_queue.len() >= MAX_QUEUED_VIDEO_FRAMES;

            if (!need_audio && !need_video)
                || (need_audio && !need_video && (audio_queue_full || video_queue_full))
            {
                break;
            }

            match media.next_decoded_item(decode_audio) {
                Ok(DecodedStep::Video { pts_ms, frame }) => {
                    if media.video_queue.len() < MAX_QUEUED_VIDEO_FRAMES {
                        media.video_queue.push_back((pts_ms, frame));
                    }
                    if !need_audio {
                        break;
                    }
                }
                Ok(DecodedStep::Audio { pts_ms, samples }) => {
                    if let Some(out) = self.audio_out.as_ref() {
                        let anchor_ms = media.audio_anchor_local_ms;
                        push_aligned_audio(&mut media, out, pts_ms, &samples, anchor_ms);
                    }
                }
                Ok(DecodedStep::Eof) => {
                    if let Some(out) = self.audio_out.as_ref() {
                        out.queue.mark_ended();
                    }
                    break;
                }
                Err(err) => {
                    self.loaded = Some(media);
                    self.set_playing_state(false);
                    self.emit_error(format!("{err:#}"));
                    return MAX_PLAYBACK_WAIT;
                }
            }
        }

        if media.audio_eof && let Some(out) = self.audio_out.as_ref() {
            out.queue.mark_ended();
        }

        let clock_local_ms = media.current_clock_local_ms(self.volume, self.audio_out.as_ref());

        let wait = if let Some((v_pts_ms, _)) = media.video_queue.front() {
            if *v_pts_ms <= clock_local_ms {
                let (pts_ms, frame) = media.video_queue.pop_front().unwrap();
                match media.frame_to_rgba(&frame) {
                    Ok((rgba, width, height)) => {
                        let global_ms = local_to_global_ms(media.segment_start_ms, pts_ms);
                        media.last_emitted_local_ms = pts_ms;
                        self.emit(PlayerEvent::FrameReady {
                            rgba,
                            width,
                            height,
                            global_ms,
                        });
                        if media.last_position_emit_instant.elapsed() >= POSITION_EMIT_INTERVAL {
                            media.last_position_emit_instant = Instant::now();
                            let pos_global =
                                local_to_global_ms(media.segment_start_ms, clock_local_ms);
                            self.emit(PlayerEvent::PositionUpdated(pos_global));
                        }
                        (self.repaint_cb)();
                    }
                    Err(err) => {
                        self.loaded = Some(media);
                        self.set_playing_state(false);
                        self.emit_error(format!("{err:#}"));
                        return MAX_PLAYBACK_WAIT;
                    }
                }
                Duration::ZERO
            } else {
                let delta = v_pts_ms.saturating_sub(clock_local_ms);
                if media.last_position_emit_instant.elapsed() >= POSITION_EMIT_INTERVAL {
                    media.last_position_emit_instant = Instant::now();
                    let pos_global = local_to_global_ms(media.segment_start_ms, clock_local_ms);
                    self.emit_and_repaint(PlayerEvent::PositionUpdated(pos_global));
                }
                Duration::from_millis(delta).min(MAX_PLAYBACK_WAIT)
            }
        } else if media.video_eof {
            let end_local_ms = media.last_emitted_local_ms.saturating_add(media.frame_dur_ms);
            let audio_done = match (self.audio_out.as_ref(), media.audio_stream_idx) {
                (Some(out), Some(_)) => out.queue.drained.load(Ordering::Acquire),
                _ => true,
            };
            if clock_local_ms >= end_local_ms && audio_done {
                let final_global = local_to_global_ms(media.segment_start_ms, clock_local_ms);
                media.clock_anchor_local_ms = clock_local_ms;
                media.clock_anchor_instant = Instant::now();
                self.loaded = Some(media);
                self.emit(PlayerEvent::PositionUpdated(final_global));
                self.set_playing_state(false);
                return MAX_PLAYBACK_WAIT;
            }
            MAX_PLAYBACK_WAIT
        } else {
            Duration::from_millis(1)
        };

        self.loaded = Some(media);
        wait
    }
}

fn push_aligned_audio(
    media: &mut LoadedMedia,
    out: &AudioOutput,
    pts_ms: u64,
    samples: &[f32],
    anchor_local_ms: u64,
) {
    if samples.is_empty() {
        return;
    }
    let ch = usize::from(AUDIO_OUTPUT_CHANNELS);
    let total_frames = samples.len() / ch;
    let frame_dur_ms = (total_frames as u64).saturating_mul(1_000) / u64::from(AUDIO_OUTPUT_RATE);

    if !media.audio_stream_started {
        let frame_end_ms = pts_ms.saturating_add(frame_dur_ms);
        if frame_end_ms <= anchor_local_ms {
            return;
        }
        media.audio_stream_started = true;
        if pts_ms > anchor_local_ms {
            let gap_ms = (pts_ms - anchor_local_ms).min(MAX_INITIAL_AUDIO_GAP_MS);
            let silence_frames =
                ((gap_ms.saturating_mul(u64::from(AUDIO_OUTPUT_RATE))) / 1_000) as usize;
            if silence_frames > 0 {
                out.queue.push_interleaved(&vec![0.0; silence_frames * ch]);
            }
            out.queue.push_interleaved(samples);
        } else {
            let skip_ms = anchor_local_ms - pts_ms;
            let skip_frames =
                ((skip_ms.saturating_mul(u64::from(AUDIO_OUTPUT_RATE))) / 1_000) as usize;
            let start_sample = (skip_frames * ch).min(samples.len());
            out.queue.push_interleaved(&samples[start_sample..]);
        }
    } else {
        out.queue.push_interleaved(samples);
    }
}

fn step_forward(
    media: &mut LoadedMedia,
    target_local_ms: u64,
    delta_frames: usize,
) -> Result<Option<(u64, ffmpeg::frame::Video)>> {
    media.seek_and_reset(target_local_ms)?;
    let mut found_base = false;
    let mut remaining = delta_frames;
    let mut last_frame: Option<(u64, ffmpeg::frame::Video)> = None;

    loop {
        match media.next_decoded_item(false)? {
            DecodedStep::Video { pts_ms, frame } => {
                if !found_base {
                    last_frame = Some((pts_ms, frame));
                    if pts_ms >= target_local_ms {
                        found_base = true;
                        if remaining == 0 {
                            return Ok(last_frame);
                        }
                        remaining -= 1;
                    }
                } else if remaining == 0 {
                    return Ok(Some((pts_ms, frame)));
                } else {
                    last_frame = Some((pts_ms, frame));
                    remaining -= 1;
                }
            }
            DecodedStep::Audio { .. } => {}
            DecodedStep::Eof => return Ok(last_frame),
        }
    }
}

fn step_backward(
    media: &mut LoadedMedia,
    target_local_ms: u64,
    back_steps: usize,
) -> Result<Option<(u64, ffmpeg::frame::Video)>> {
    let keep = back_steps.max(1);
    let search_start = target_local_ms.saturating_sub(STEP_BACKWARD_SEEK_MARGIN_MS);

    for attempt_start in [search_start, 0] {
        media.seek_and_reset(attempt_start)?;
        let mut history: VecDeque<(u64, ffmpeg::frame::Video)> = VecDeque::with_capacity(keep);
        let mut fallback_first: Option<(u64, ffmpeg::frame::Video)> = None;
        let mut saw_before_target = false;

        loop {
            match media.next_decoded_item(false)? {
                DecodedStep::Video { pts_ms, frame } => {
                    if pts_ms < target_local_ms {
                        saw_before_target = true;
                        if history.len() == keep {
                            history.pop_front();
                        }
                        history.push_back((pts_ms, frame));
                    } else {
                        if fallback_first.is_none() {
                            fallback_first = Some((pts_ms, frame));
                        }
                        break;
                    }
                }
                DecodedStep::Audio { .. } => {}
                DecodedStep::Eof => break,
            }
        }

        if saw_before_target || attempt_start == 0 {
            return Ok(history.pop_front().or(fallback_first));
        }
    }

    Ok(None)
}

fn run_worker(
    cmd_rx: mpsc::Receiver<PlayerCommand>,
    event_tx: mpsc::Sender<PlayerEvent>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = crate::init_media();
    let audio_out = AudioOutput::try_open();
    let mut state = WorkerState {
        playing: false,
        volume: 1.0,
        desired_audio_stream: None,
        audio_out,
        loaded: None,
        event_tx,
        repaint_cb,
    };

    let mut pending_cmd: Option<PlayerCommand> = None;

    loop {
        let cmd = if let Some(next) = pending_cmd.take() {
            Some(next)
        } else if !state.playing || state.loaded.is_none() {
            match cmd_rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        } else {
            match cmd_rx.try_recv() {
                Ok(c) => Some(c),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        };

        if let Some(mut cmd) = cmd {
            // Coalesce consecutive SeekGlobal or SetVolume bursts without dropping ordering of other commands.
            loop {
                match (&cmd, cmd_rx.try_recv()) {
                    (_, Err(mpsc::TryRecvError::Empty)) => break,
                    (_, Err(mpsc::TryRecvError::Disconnected)) => {
                        return;
                    }
                    (PlayerCommand::SeekGlobal(_), Ok(next @ PlayerCommand::SeekGlobal(_))) => {
                        cmd = next;
                    }
                    (PlayerCommand::SetVolume(_), Ok(next @ PlayerCommand::SetVolume(_))) => {
                        cmd = next;
                    }
                    (_, Ok(next)) => {
                        pending_cmd = Some(next);
                        break;
                    }
                }
            }

            match cmd {
                PlayerCommand::LoadSegment {
                    path,
                    segment_start_ms,
                    fps,
                    initial_global_ms,
                    auto_play,
                } => state.handle_load_segment(
                    path,
                    segment_start_ms,
                    fps,
                    initial_global_ms,
                    auto_play,
                ),
                PlayerCommand::Play => state.handle_play(),
                PlayerCommand::Pause => state.handle_pause(),
                PlayerCommand::Unload => state.handle_unload(),
                PlayerCommand::SeekGlobal(ms) => state.handle_seek_global(ms),
                PlayerCommand::StepFrame {
                    target_ms,
                    delta_frames,
                } => state.handle_step_frame(target_ms, delta_frames),
                PlayerCommand::SetAudioTrack(idx) => state.handle_set_audio_track(idx),
                PlayerCommand::SetVolume(vol) => state.handle_set_volume(vol),
                PlayerCommand::Shutdown => break,
            }
            continue;
        }

        let wait = state.step_playback();
        if !wait.is_zero() && state.playing {
            match cmd_rx.recv_timeout(wait) {
                Ok(c) => pending_cmd = Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
}

fn resolve_fps(fps_hint: f64, stream: &ffmpeg::Stream<'_>) -> f64 {
    if fps_hint.is_finite() && fps_hint > 0.0 {
        return fps_hint;
    }
    for r in [
        stream.avg_frame_rate(),
        stream.rate(),
        stream.parameters().framerate(),
    ] {
        if r.numerator() > 0 && r.denominator() > 0 {
            let f = f64::from(r);
            if f.is_finite() && f > 0.0 {
                return f;
            }
        }
    }
    25.0
}

fn resolve_audio_stream_index(
    ictx: &ffmpeg::format::context::Input,
    requested: Option<usize>,
) -> Option<usize> {
    let audio_indices: Vec<usize> = ictx
        .streams()
        .filter(|s| s.parameters().medium() == ffmpeg::media::Type::Audio)
        .map(|s| s.index())
        .collect();
    if audio_indices.is_empty() {
        return None;
    }
    match requested {
        Some(ordinal) => audio_indices
            .get(ordinal)
            .copied()
            .or_else(|| audio_indices.first().copied()),
        None => audio_indices.first().copied(),
    }
}

fn open_audio_decoder(
    ictx: &ffmpeg::format::context::Input,
    stream_idx: usize,
) -> Result<(ffmpeg::decoder::Audio, ffmpeg::Rational)> {
    let stream = ictx
        .stream(stream_idx)
        .ok_or_else(|| anyhow::anyhow!("audio stream {stream_idx} not found"))?;
    let tb = stream.time_base();
    let dec = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .context("failed to create audio codec context")?
        .decoder()
        .audio()
        .context("failed to open audio decoder")?;
    Ok((dec, tb))
}

fn seek_local_ms(ictx: &mut ffmpeg::format::context::Input, local_ms: u64) -> Result<()> {
    let seek_us = (local_ms as i64).saturating_mul(1_000);
    if ictx.seek(seek_us, ..=seek_us).is_ok() {
        return Ok(());
    }
    if ictx.seek(seek_us, ..).is_ok() {
        return Ok(());
    }
    if local_ms == 0 {
        return Ok(());
    }
    ictx.seek(0, ..)
        .with_context(|| format!("failed to seek segment to {local_ms}ms"))
}

fn frame_pts_ms(frame: &ffmpeg::Frame, tb: ffmpeg::Rational) -> Option<u64> {
    let raw = frame.pts().or_else(|| frame.timestamp())?;
    let ms = raw.rescale(tb, ffmpeg::Rational(1, 1000));
    Some(ms.max(0) as u64)
}

fn convert_video_to_rgba(
    sws_opt: &mut Option<ffmpeg::software::scaling::Context>,
    scratch: &mut ffmpeg::frame::Video,
    frame: &ffmpeg::frame::Video,
) -> Result<(Vec<u8>, u32, u32)> {
    let width = frame.width();
    let height = frame.height();
    let src_fmt = frame.format();
    if width == 0 || height == 0 {
        anyhow::bail!("decoded video frame has zero dimensions");
    }

    let needs_rebuild = sws_opt.as_ref().is_none_or(|ctx| {
        let inp = ctx.input();
        inp.format != src_fmt || inp.width != width || inp.height != height
    });
    if needs_rebuild {
        *sws_opt = Some(
            ffmpeg::software::scaling::Context::get(
                src_fmt,
                width,
                height,
                ffmpeg::format::Pixel::RGBA,
                width,
                height,
                ffmpeg::software::scaling::Flags::BILINEAR,
            )
            .context("failed to create swscale RGBA context")?,
        );
    }

    let sws = sws_opt.as_mut().unwrap();
    if scratch.format() != ffmpeg::format::Pixel::RGBA
        || scratch.width() != width
        || scratch.height() != height
    {
        *scratch = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGBA, width, height);
    }

    sws.run(frame, scratch)
        .context("swscale RGBA conversion failed")?;

    let row_bytes = (width as usize) * 4;
    let stride = scratch.stride(0);
    let src = scratch.data(0);
    let mut rgba = Vec::with_capacity(row_bytes * (height as usize));
    if stride == row_bytes {
        rgba.extend_from_slice(&src[..row_bytes * (height as usize)]);
    } else {
        for row in 0..(height as usize) {
            let start = row * stride;
            rgba.extend_from_slice(&src[start..start + row_bytes]);
        }
    }
    Ok((rgba, width, height))
}

fn resample_audio_frame(
    swr_opt: &mut Option<ffmpeg::software::resampling::Context>,
    frame: &ffmpeg::frame::Audio,
    out_samples: &mut Vec<f32>,
) -> Result<()> {
    let in_samples = frame.samples();
    if in_samples == 0 {
        return Ok(());
    }

    let src_fmt = frame.format();
    let src_rate = frame.rate().max(1);
    let raw_layout = frame.ch_layout();
    let src_layout = if raw_layout.mask().is_some() {
        raw_layout
    } else {
        let def = ffmpeg::ChannelLayout::default_for_channels(raw_layout.channels().max(1));
        if def.mask().is_some() {
            def
        } else {
            ffmpeg::ChannelLayout::STEREO
        }
    };
    let src_mask = src_layout
        .mask()
        .unwrap_or(ffmpeg::ChannelLayoutMask::STEREO);

    let needs_rebuild = swr_opt.as_ref().is_none_or(|ctx| {
        let inp = ctx.input();
        inp.format != src_fmt || inp.rate != src_rate || inp.channel_layout != src_mask
    });
    if needs_rebuild {
        *swr_opt = Some(
            ffmpeg::software::resampling::Context::get2(
                src_fmt,
                src_layout,
                src_rate,
                ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
                ffmpeg::ChannelLayout::STEREO,
                AUDIO_OUTPUT_RATE,
            )
            .context("failed to create swresample context")?,
        );
    }

    let swr = swr_opt.as_mut().unwrap();
    let est_out = ((in_samples as u64).saturating_mul(u64::from(AUDIO_OUTPUT_RATE))
        / u64::from(src_rate))
    .saturating_add(128) as usize;
    let mut out_frame = ffmpeg::frame::Audio::new(
        ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
        est_out,
        ffmpeg::ChannelLayoutMask::STEREO,
    );
    out_frame.set_rate(AUDIO_OUTPUT_RATE);

    let _delay = swr.run(frame, &mut out_frame)?;
    append_packed_stereo_samples(&out_frame, out_samples);
    Ok(())
}

fn flush_audio_resampler(
    swr_opt: &mut Option<ffmpeg::software::resampling::Context>,
    out_samples: &mut Vec<f32>,
) {
    let Some(swr) = swr_opt.as_mut() else {
        return;
    };
    loop {
        let mut flush_frame = ffmpeg::frame::Audio::new(
            ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
            1024,
            ffmpeg::ChannelLayoutMask::STEREO,
        );
        flush_frame.set_rate(AUDIO_OUTPUT_RATE);
        match swr.flush(&mut flush_frame) {
            Ok(_) => {
                let before = out_samples.len();
                append_packed_stereo_samples(&flush_frame, out_samples);
                if out_samples.len() == before {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn append_packed_stereo_samples(frame: &ffmpeg::frame::Audio, out: &mut Vec<f32>) {
    let count = frame.samples();
    if count == 0 {
        return;
    }
    let pairs = frame.plane::<(f32, f32)>(0);
    out.reserve(count * 2);
    for &(l, r) in pairs {
        out.push(l);
        out.push(r);
    }
}

const fn eagain_errno() -> i32 {
    if cfg!(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "ios",
        target_os = "openbsd",
        target_os = "netbsd"
    )) {
        35
    } else {
        11
    }
}

fn is_eagain(err: &ffmpeg::Error) -> bool {
    matches!(err, ffmpeg::Error::Other { errno } if *errno == eagain_errno())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_audio_source_tracks_played_frames_resets_epoch_and_drains() {
        let queue = SharedAudioQueue::new();
        let mut src = StreamingAudioSource::new(queue.clone());

        // Inactive returns silence without advancing played_frames.
        assert_eq!(src.next(), Some(0.0));
        assert_eq!(queue.played_frames.load(Ordering::Acquire), 0);

        // Activate and push 3 stereo frames (6 f32 samples).
        queue.push_interleaved(&[0.1, -0.1, 0.2, -0.2, 0.3, -0.3]);
        queue.active.store(true, Ordering::Release);

        let mut yielded = Vec::new();
        for _ in 0..6 {
            yielded.push(src.next().unwrap());
        }
        assert_eq!(yielded, vec![0.1, -0.1, 0.2, -0.2, 0.3, -0.3]);
        assert_eq!(queue.played_frames.load(Ordering::Acquire), 3);

        // Clear and bump epoch resets played_frames and drops queued samples.
        queue.push_interleaved(&[0.9, 0.9, 0.8, 0.8]);
        queue.clear_and_pause();
        assert_eq!(queue.played_frames.load(Ordering::Acquire), 0);
        assert_eq!(queue.queued_frames(), 0);
        assert_eq!(src.next(), Some(0.0));

        // Mark ended with empty queue drains cleanly.
        queue.active.store(true, Ordering::Release);
        queue.mark_ended();
        assert_eq!(src.next(), Some(0.0));
        assert!(queue.drained.load(Ordering::Acquire));

        // Shutdown terminates iterator.
        queue.shutdown.store(true, Ordering::Release);
        assert_eq!(src.next(), None);
    }

    #[test]
    fn resample_audio_frame_produces_exact_48khz_stereo_sample_counts() {
        crate::init_media().unwrap();

        // 48kHz planar stereo -> exact 1:1 count (1024 stereo frames = 2048 f32 samples).
        let mut swr = None;
        let mut in48 = ffmpeg::frame::Audio::new(
            ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
            1024,
            ffmpeg::ChannelLayoutMask::STEREO,
        );
        in48.set_rate(48_000);
        in48.plane_mut::<f32>(0).fill(0.25);
        in48.plane_mut::<f32>(1).fill(-0.25);

        let mut out = Vec::new();
        resample_audio_frame(&mut swr, &in48, &mut out).unwrap();
        assert_eq!(out.len(), 1024 * 2);
        assert!((out[0] - 0.25).abs() < 1e-5);
        assert!((out[1] + 0.25).abs() < 1e-5);

        // Switching input rate to 44.1kHz mono rebuilds SwrContext cleanly;
        // steady-state frames yield ~480 stereo frames/10ms and EOF flush drains the sinc filter tail.
        let mut in44 = ffmpeg::frame::Audio::new(
            ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
            441,
            ffmpeg::ChannelLayoutMask::MONO,
        );
        in44.set_rate(44_100);
        in44.plane_mut::<f32>(0).fill(0.5);

        let mut out44 = Vec::new();
        resample_audio_frame(&mut swr, &in44, &mut out44).unwrap();
        let first_frames = out44.len() / 2;
        out44.clear();
        resample_audio_frame(&mut swr, &in44, &mut out44).unwrap();
        let second_frames = out44.len() / 2;
        assert!(
            (475..=485).contains(&second_frames),
            "expected steady-state ~480 stereo frames for 10ms @ 44.1kHz -> 48kHz, got {second_frames} (first={first_frames})"
        );

        let mut tail = Vec::new();
        flush_audio_resampler(&mut swr, &mut tail);
        let total_frames = first_frames + second_frames + (tail.len() / 2);
        assert!(
            (955..=965).contains(&total_frames),
            "expected 20ms total ~960 frames after EOF flush, got {total_frames}"
        );
    }

    #[test]
    fn streaming_audio_source_preserves_buffer_and_phase_across_pause() {
        let queue = SharedAudioQueue::new();
        let mut src = StreamingAudioSource::new(queue.clone());

        queue.push_interleaved(&[0.1, -0.1, 0.2, -0.2, 0.3, -0.3]);
        queue.active.store(true, Ordering::Release);

        // Consume frame 0 (L, R) and half of frame 1 (L only, channel_phase == 1)
        assert_eq!(src.next(), Some(0.1));
        assert_eq!(src.next(), Some(-0.1));
        assert_eq!(src.next(), Some(0.2));
        assert_eq!(queue.played_frames.load(Ordering::Acquire), 1);

        // Pause mid-stereo-frame: completes current R sample, then outputs silence without dropping frame 2
        queue.active.store(false, Ordering::Release);
        assert_eq!(src.next(), Some(-0.2));
        assert_eq!(queue.played_frames.load(Ordering::Acquire), 2);
        assert_eq!(src.next(), Some(0.0));
        assert_eq!(src.next(), Some(0.0));
        assert_eq!(queue.played_frames.load(Ordering::Acquire), 2);

        // Resume: frame 2 (0.3, -0.3) is still intact!
        queue.active.store(true, Ordering::Release);
        assert_eq!(src.next(), Some(0.3));
        assert_eq!(src.next(), Some(-0.3));
        assert_eq!(queue.played_frames.load(Ordering::Acquire), 3);
    }

    fn create_tiny_two_audio_mkv(path: &Path) {
        crate::init_media().unwrap();
        let mut octx = ffmpeg::format::output_as(path, "matroska").unwrap();

        let v_codec = ffmpeg::encoder::find(ffmpeg::codec::Id::MPEG4).unwrap();
        let mut v_enc = ffmpeg::codec::Context::new_with_codec(v_codec)
            .encoder()
            .video()
            .unwrap();
        v_enc.set_width(64);
        v_enc.set_height(64);
        v_enc.set_format(ffmpeg::format::Pixel::YUV420P);
        v_enc.set_time_base(ffmpeg::Rational(1, 25));
        v_enc.set_frame_rate(Some(ffmpeg::Rational(25, 1)));
        let mut v_enc = v_enc.open_as(v_codec).unwrap();
        {
            let mut s = octx.add_stream(v_codec).unwrap();
            s.copy_parameters_from_context(&v_enc);
            s.set_time_base(ffmpeg::Rational(1, 1000));
        }

        let a_codec = ffmpeg::encoder::find(ffmpeg::codec::Id::AAC).unwrap();
        let mut open_a = || {
            let mut a_enc = ffmpeg::codec::Context::new_with_codec(a_codec)
                .encoder()
                .audio()
                .unwrap();
            a_enc.set_rate(48_000);
            a_enc.set_format(ffmpeg::format::Sample::F32(
                ffmpeg::format::sample::Type::Planar,
            ));
            a_enc.set_ch_layout(ffmpeg::ChannelLayout::STEREO);
            a_enc.set_time_base(ffmpeg::Rational(1, 48_000));
            let a_enc = a_enc.open_as(a_codec).unwrap();
            let mut s = octx.add_stream(a_codec).unwrap();
            s.copy_parameters_from_context(&a_enc);
            s.set_time_base(ffmpeg::Rational(1, 1000));
            (a_enc, s.index())
        };
        let (mut a1, a1_idx) = open_a();
        let (mut a2, a2_idx) = open_a();

        octx.write_header().unwrap();
        let v_tb = octx.stream(0).unwrap().time_base();
        let a1_tb = octx.stream(a1_idx).unwrap().time_base();
        let a2_tb = octx.stream(a2_idx).unwrap().time_base();

        let mut vf = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, 64, 64);
        vf.data_mut(0).fill(128);
        vf.data_mut(1).fill(128);
        vf.data_mut(2).fill(128);
        vf.set_pts(Some(0));
        v_enc.send_frame(&vf).unwrap();
        let mut pkt = ffmpeg::Packet::empty();
        while v_enc.receive_packet(&mut pkt).is_ok() {
            pkt.set_stream(0);
            pkt.rescale_ts(ffmpeg::Rational(1, 25), v_tb);
            pkt.set_position(-1);
            pkt.write_interleaved(&mut octx).unwrap();
        }
        v_enc.send_eof().unwrap();
        while v_enc.receive_packet(&mut pkt).is_ok() {
            pkt.set_stream(0);
            pkt.rescale_ts(ffmpeg::Rational(1, 25), v_tb);
            pkt.set_position(-1);
            pkt.write_interleaved(&mut octx).unwrap();
        }

        for (enc, idx, tb) in [(&mut a1, a1_idx, a1_tb), (&mut a2, a2_idx, a2_tb)] {
            let mut af = ffmpeg::frame::Audio::new(
                ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
                1024,
                ffmpeg::ChannelLayoutMask::STEREO,
            );
            af.set_rate(48_000);
            af.plane_mut::<f32>(0).fill(0.0);
            af.plane_mut::<f32>(1).fill(0.0);
            af.set_pts(Some(0));
            enc.send_frame(&af).unwrap();
            while enc.receive_packet(&mut pkt).is_ok() {
                pkt.set_stream(idx);
                pkt.rescale_ts(ffmpeg::Rational(1, 48_000), tb);
                pkt.set_position(-1);
                pkt.write_interleaved(&mut octx).unwrap();
            }
            enc.send_eof().unwrap();
            while enc.receive_packet(&mut pkt).is_ok() {
                pkt.set_stream(idx);
                pkt.rescale_ts(ffmpeg::Rational(1, 48_000), tb);
                pkt.set_position(-1);
                pkt.write_interleaved(&mut octx).unwrap();
            }
        }
        octx.write_trailer().unwrap();
    }

    #[test]
    fn worker_set_audio_track_ordinal_resync_and_unmute_clock_sync() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("two_tracks.mkv");
        create_tiny_two_audio_mkv(&path);

        let ictx = ffmpeg::format::input(&path).unwrap();
        assert_eq!(resolve_audio_stream_index(&ictx, None), Some(1));
        assert_eq!(resolve_audio_stream_index(&ictx, Some(0)), Some(1));
        assert_eq!(resolve_audio_stream_index(&ictx, Some(1)), Some(2));
        assert_eq!(resolve_audio_stream_index(&ictx, Some(42)), Some(1));
        drop(ictx);

        let (event_tx, _event_rx) = mpsc::channel();
        let audio_out = AudioOutput::try_open();
        let mut state = WorkerState {
            playing: false,
            volume: 1.0,
            desired_audio_stream: None,
            audio_out,
            loaded: None,
            event_tx,
            repaint_cb: Arc::new(|| {}),
        };

        // Paused LoadSegment marks needs_resync_seek when audio output + audio stream exist
        state.handle_load_segment(path, 0, 25.0, None, false);
        let media = state.loaded.as_ref().unwrap();
        assert_eq!(media.audio_stream_idx, Some(1));
        assert_eq!(media.needs_resync_seek, state.audio_out.is_some());

        // Strictly 0-based SetAudioTrack switches between stream 1 and stream 2
        state.handle_set_audio_track(1);
        assert_eq!(state.loaded.as_ref().unwrap().audio_stream_idx, Some(2));
        state.handle_set_audio_track(0);
        assert_eq!(state.loaded.as_ref().unwrap().audio_stream_idx, Some(1));
        state.handle_set_audio_track(99);
        assert_eq!(state.loaded.as_ref().unwrap().audio_stream_idx, Some(1));

        // Unmuting preserves audio_anchor_local_ms and syncs clock_anchor_local_ms to audio clock
        if state.audio_out.is_some() {
            {
                let media = state.loaded.as_mut().unwrap();
                media.audio_anchor_local_ms = 1_000;
                media.audio_stream_started = true;
                media.clock_anchor_local_ms = 1_500;
            }
            state
                .audio_out
                .as_ref()
                .unwrap()
                .queue
                .played_frames
                .store(48_000 / 2, Ordering::Release); // 500ms played -> audio=1500ms
            state.handle_set_volume(0.0); // mute snapshots
            state.loaded.as_mut().unwrap().clock_anchor_local_ms = 1_999; // simulate wall drift while muted
            state.handle_set_volume(0.75); // unmute should sync to audio clock (1500ms)
            let media = state.loaded.as_ref().unwrap();
            assert_eq!(media.audio_anchor_local_ms, 1_000);
            assert_eq!(media.clock_anchor_local_ms, 1_500);
        }
    }
}
