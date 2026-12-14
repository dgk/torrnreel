use crate::model::{
    AudioTrack, EmbeddedSubtitleTrack, SegmentRecord, VideoFileState, VideoProbe,
};
use crate::subtitle_index::{SubtitleCue, clean_ass_dialogue_text};
use anyhow::{Context, Result};
use ffmpeg_the_third as ffmpeg;
use ffmpeg_the_third::rescale::Rescale;
use std::collections::HashSet;
use std::ffi::{CString, c_int, c_void};
use std::io::ErrorKind;
use std::mem::ManuallyDrop;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MERGE_ADJACENCY_TOLERANCE_MS: u64 = 500;
const STREAM_END_GUARD_MS: u64 = 1_000;
const MAX_PENDING_AUDIO_PACKETS: usize = 1_024;
const PROGRESS_STEP_THRESHOLD: f32 = 0.01;

#[derive(Debug, Error)]
pub enum ChunkCacheError {
    #[error("chunk operation cancelled")]
    Cancelled,
    #[error("invalid range [{start_ms}, {end_ms})")]
    InvalidRange { start_ms: u64, end_ms: u64 },
    #[error("no video stream found in {input}")]
    NoVideoStream { input: String },
    #[error("no video keyframe found in requested range [{start_ms}, {end_ms})")]
    NoVideoPackets { start_ms: u64, end_ms: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileOutcome {
    pub segment: SegmentRecord,
    pub absorbed_segment_ids: Vec<String>,
    pub currently_open_was_absorbed: bool,
    pub deleted_files: Vec<PathBuf>,
    pub pending_deletes: Vec<PathBuf>,
}

/// Builds the canonical segment file name for `file_id` and `[start_ms, end_ms)`.
pub fn segment_file_name(file_id: usize, start_ms: u64, end_ms: u64) -> String {
    format!("file_{file_id}_{start_ms}_{end_ms}.mkv")
}

fn unique_segment_file_name(file_id: usize, start_ms: u64, end_ms: u64) -> String {
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    format!("file_{file_id}_{start_ms}_{end_ms}_{short_id}.mkv")
}

/// Merges overlapping or directly touching `[start_ms, end_ms]` ranges into sorted disjoint intervals.
///
/// Degenerate intervals with `start >= end` are ignored.
pub fn merge_ranges(ranges: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut sorted: Vec<(u64, u64)> = ranges.iter().copied().filter(|&(s, e)| s < e).collect();
    if sorted.is_empty() {
        return Vec::new();
    }
    sorted.sort_unstable();

    let mut merged = Vec::with_capacity(sorted.len());
    let mut current = sorted[0];
    for &(start, end) in &sorted[1..] {
        if start <= current.1 {
            current.1 = current.1.max(end);
        } else {
            merged.push(current);
            current = (start, end);
        }
    }
    merged.push(current);
    merged
}

/// Returns `true` if `[start_ms, end_ms]` is fully covered by existing segments (or a full download).
pub fn is_range_covered(
    segments: &[SegmentRecord],
    is_fully_downloaded: bool,
    start_ms: u64,
    end_ms: u64,
) -> bool {
    if start_ms > end_ms {
        return false;
    }
    if is_fully_downloaded {
        return true;
    }
    let ranges: Vec<(u64, u64)> = segments.iter().map(|s| (s.start_ms, s.end_ms)).collect();
    merge_ranges(&ranges)
        .into_iter()
        .any(|(s, e)| s <= start_ms && end_ms <= e)
}

/// Finds a segment covering `time_ms`, preferring segments where `time_ms < end_ms` over boundary-end matches.
pub fn find_covering_segment(segments: &[SegmentRecord], time_ms: u64) -> Option<&SegmentRecord> {
    segments
        .iter()
        .filter(|s| s.start_ms <= time_ms && time_ms < s.end_ms)
        .max_by_key(|s| s.end_ms)
        .or_else(|| {
            segments
                .iter()
                .filter(|s| s.start_ms < s.end_ms && s.start_ms <= time_ms && time_ms <= s.end_ms)
                .max_by_key(|s| s.end_ms)
        })
}

/// Converts a global timestamp into a local offset within a segment starting at `segment_start_ms`.
pub fn global_to_local_ms(segment_start_ms: u64, global_ms: u64) -> Option<u64> {
    global_ms.checked_sub(segment_start_ms)
}

/// Converts a segment-local timestamp into a global media timestamp.
pub fn local_to_global_ms(segment_start_ms: u64, local_ms: u64) -> u64 {
    segment_start_ms.saturating_add(local_ms)
}

/// Computes `[start_ms, end_ms]` around `target_ms`, clamped to `[0, duration_ms]`.
pub fn compute_point_window(
    target_ms: u64,
    duration_ms: u64,
    before_ms: u64,
    after_ms: u64,
) -> (u64, u64) {
    let clamped = target_ms.min(duration_ms);
    let start = clamped.saturating_sub(before_ms);
    let end = clamped.saturating_add(after_ms).min(duration_ms);
    (start, end)
}

fn merged_frontier_for_segment(
    segments: &[SegmentRecord],
    active_chunks: &[(u64, u64)],
    seg_start_ms: u64,
    seg_end_ms: u64,
) -> (u64, u64) {
    let mut ranges: Vec<(u64, u64)> =
        Vec::with_capacity(segments.len() + active_chunks.len() + 1);
    ranges.push((seg_start_ms, seg_end_ms));
    ranges.extend(segments.iter().map(|s| (s.start_ms, s.end_ms)));
    ranges.extend_from_slice(active_chunks);
    merge_ranges(&ranges)
        .into_iter()
        .find(|&(s, e)| s <= seg_start_ms && seg_end_ms <= e)
        .unwrap_or((seg_start_ms, seg_end_ms))
}

/// Computes the next forward expansion `[start_ms, end_ms]` beyond both `segments` and `active_chunks`.
pub fn compute_next_expand_right(
    segments: &[SegmentRecord],
    active_chunks: &[(u64, u64)],
    seg_start_ms: u64,
    seg_end_ms: u64,
    duration_ms: u64,
    delta_ms: u64,
) -> Option<(u64, u64)> {
    if duration_ms == 0 || seg_end_ms <= seg_start_ms {
        return None;
    }
    let (_, frontier_end) = merged_frontier_for_segment(segments, active_chunks, seg_start_ms, seg_end_ms);
    if frontier_end >= duration_ms {
        return None;
    }
    let end_ms = frontier_end.saturating_add(delta_ms).min(duration_ms);
    let start_ms = frontier_end.saturating_sub(1_000).max(seg_start_ms);
    (end_ms > start_ms).then_some((start_ms, end_ms))
}

/// Computes the next backward expansion `[start_ms, end_ms]` before both `segments` and `active_chunks`.
pub fn compute_next_expand_left(
    segments: &[SegmentRecord],
    active_chunks: &[(u64, u64)],
    seg_start_ms: u64,
    seg_end_ms: u64,
    delta_ms: u64,
) -> Option<(u64, u64)> {
    if seg_end_ms <= seg_start_ms {
        return None;
    }
    let (frontier_start, _) = merged_frontier_for_segment(segments, active_chunks, seg_start_ms, seg_end_ms);
    if frontier_start == 0 {
        return None;
    }
    let start_ms = frontier_start.saturating_sub(delta_ms);
    let end_ms = frontier_start.saturating_add(1_000).min(seg_end_ms);
    (end_ms > start_ms).then_some((start_ms, end_ms))
}

/// Probes container duration, best video stream geometry/FPS, and all audio tracks.
pub fn probe_video(input: &str) -> Result<VideoProbe> {
    crate::init_media()?;
    let ictx = ffmpeg::format::input(input)
        .with_context(|| format!("failed to open media input for probing: {input}"))?;
    probe_from_input(&ictx, input)
}

fn probe_from_input(ictx: &ffmpeg::format::context::Input, input_label: &str) -> Result<VideoProbe> {
    let video_stream = ictx
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| ChunkCacheError::NoVideoStream {
            input: input_label.to_string(),
        })?;
    let v_params = video_stream.parameters();
    let width = v_params.width();
    let height = v_params.height();
    if width == 0 || height == 0 {
        anyhow::bail!("invalid video dimensions {width}x{height} in {input_label}");
    }

    let fps = extract_stream_fps(&video_stream);
    let duration_ms = extract_duration_ms(ictx, &video_stream);

    let audio_tracks = ictx
        .streams()
        .filter(|s| s.parameters().medium() == ffmpeg::media::Type::Audio)
        .map(|s| {
            let params = s.parameters();
            let meta = s.metadata();
            AudioTrack {
                stream_index: s.index(),
                codec: params.id().name().to_string(),
                language: non_empty_trimmed(meta.get("language")),
                title: non_empty_trimmed(meta.get("title")),
            }
        })
        .collect();

    let embedded_subtitle_tracks = ictx
        .streams()
        .filter(|s| {
            s.parameters().medium() == ffmpeg::media::Type::Subtitle
                && is_supported_text_subtitle_codec(s.parameters().id())
        })
        .map(|s| {
            let params = s.parameters();
            let meta = s.metadata();
            EmbeddedSubtitleTrack {
                stream_index: s.index(),
                codec: params.id().name().to_string(),
                language: non_empty_trimmed(meta.get("language")),
                title: non_empty_trimmed(meta.get("title")),
            }
        })
        .collect();

    Ok(VideoProbe {
        duration_ms,
        width,
        height,
        fps,
        audio_tracks,
        embedded_subtitle_tracks,
        subtitle_tracks_probed: true,
    })
}

fn is_supported_text_subtitle_codec(id: ffmpeg::codec::Id) -> bool {
    matches!(
        id,
        ffmpeg::codec::Id::SUBRIP
            | ffmpeg::codec::Id::SRT
            | ffmpeg::codec::Id::ASS
            | ffmpeg::codec::Id::SSA
            | ffmpeg::codec::Id::TEXT
            | ffmpeg::codec::Id::MOV_TEXT
            | ffmpeg::codec::Id::WEBVTT
    )
}

/// Result of extracting embedded text subtitle cues from a single downloaded block/file.
#[derive(Debug, Clone, Default)]
pub struct EmbeddedSubtitleExtractResult {
    pub cues: Vec<SubtitleCue>,
    pub segment_missing_subtitles: bool,
}

fn count_supported_subtitle_streams(path: &Path) -> usize {
    let Ok(_) = crate::init_media() else {
        return 0;
    };
    let Ok(ictx) = ffmpeg::format::input(path) else {
        return 0;
    };
    ictx.streams()
        .filter(|s| {
            s.parameters().medium() == ffmpeg::media::Type::Subtitle
                && is_supported_text_subtitle_codec(s.parameters().id())
        })
        .count()
}

/// Extracts decoded text subtitle cues for `track_ordinal` (0-based among supported
/// embedded text subtitle tracks) from a local `.mkv`/video file, shifting timestamps
/// by `segment_start_ms`.
pub fn extract_embedded_subtitles(
    path: &Path,
    segment_start_ms: u64,
    track_ordinal: usize,
) -> Result<Vec<SubtitleCue>> {
    extract_embedded_subtitles_with_status(path, segment_start_ms, track_ordinal).map(|r| r.cues)
}

/// Like [`extract_embedded_subtitles`], also reporting whether the inspected container lacks
/// the requested embedded subtitle track stream (e.g., segments cached by older builds).
pub fn extract_embedded_subtitles_with_status(
    path: &Path,
    segment_start_ms: u64,
    track_ordinal: usize,
) -> Result<EmbeddedSubtitleExtractResult> {
    crate::init_media()?;
    let mut ictx = ffmpeg::format::input(path).with_context(|| {
        format!(
            "failed to open media for subtitle extraction: {}",
            path.display()
        )
    })?;

    let (target_stream_idx, stream_tb, is_ass_like, mut decoder) = {
        let Some(stream) = ictx
            .streams()
            .filter(|s| {
                s.parameters().medium() == ffmpeg::media::Type::Subtitle
                    && is_supported_text_subtitle_codec(s.parameters().id())
            })
            .nth(track_ordinal)
        else {
            return Ok(EmbeddedSubtitleExtractResult {
                cues: Vec::new(),
                segment_missing_subtitles: true,
            });
        };

        let codec_id = stream.parameters().id();
        let is_ass_like = matches!(
            codec_id,
            ffmpeg::codec::Id::ASS
                | ffmpeg::codec::Id::SSA
                | ffmpeg::codec::Id::SUBRIP
                | ffmpeg::codec::Id::SRT
                | ffmpeg::codec::Id::MOV_TEXT
                | ffmpeg::codec::Id::WEBVTT
        );
        let tb = stream.time_base();
        let mut ctx = ffmpeg::codec::Context::from_parameters(stream.parameters())?;
        unsafe {
            (*ctx.as_mut_ptr()).pkt_timebase = tb.into();
        }
        let decoder = ctx
            .decoder()
            .subtitle()
            .with_context(|| format!("failed to open subtitle decoder for track #{track_ordinal}"))?;
        (stream.index(), tb, is_ass_like, decoder)
    };

    let mut cues = Vec::new();
    let mut sub = ffmpeg::Subtitle::new();
    for packet_item in ictx.packets() {
        let (stream, pkt) = packet_item?;
        if stream.index() != target_stream_idx {
            continue;
        }
        if !decoder.decode(&pkt, &mut sub)? {
            continue;
        }

        let base_pts_ms = sub
            .pts()
            .map(|pts_us| (pts_us.max(0) / 1_000) as u64)
            .or_else(|| {
                pkt.pts()
                    .map(|p| p.rescale(stream_tb, ffmpeg::Rational(1, 1000)).max(0) as u64)
            })
            .unwrap_or(0);
        let rel_start_ms = u64::from(sub.start());
        let start_ms = segment_start_ms.saturating_add(base_pts_ms.saturating_add(rel_start_ms));
        let sub_end_ms = u64::from(sub.end());
        let dur_ms = if sub_end_ms > rel_start_ms {
            sub_end_ms - rel_start_ms
        } else if pkt.duration() > 0 {
            pkt.duration()
                .rescale(stream_tb, ffmpeg::Rational(1, 1000))
                .max(1) as u64
        } else {
            2_000
        };
        let end_ms = start_ms.saturating_add(dur_ms);

        let lines: Vec<String> = sub
            .rects()
            .filter_map(|rect| {
                let raw = match (rect.ass(), rect.text()) {
                    (Some(ass), _) if !ass.trim().is_empty() => ass,
                    (_, Some(txt)) if !txt.trim().is_empty() => txt,
                    _ => return None,
                };
                let cleaned = if is_ass_like || rect.ass().is_some() {
                    clean_ass_dialogue_text(raw)
                } else {
                    raw.trim().to_string()
                };
                (!cleaned.is_empty()).then_some(cleaned)
            })
            .collect();
        if !lines.is_empty() {
            cues.push(SubtitleCue {
                start_ms,
                end_ms,
                text: lines.join("\n"),
            });
        }
    }

    Ok(EmbeddedSubtitleExtractResult {
        cues,
        segment_missing_subtitles: false,
    })
}

fn non_empty_trimmed(val: Option<&str>) -> Option<String> {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_stream_fps(stream: &ffmpeg::Stream<'_>) -> f64 {
    let candidates = [
        stream.avg_frame_rate(),
        stream.rate(),
        stream.parameters().framerate(),
    ];
    for r in candidates {
        if r.numerator() > 0 && r.denominator() > 0 {
            let fps = f64::from(r);
            if fps.is_finite() && fps > 0.0 {
                return fps;
            }
        }
    }
    0.0
}

fn extract_duration_ms(
    ictx: &ffmpeg::format::context::Input,
    video_stream: &ffmpeg::Stream<'_>,
) -> u64 {
    let raw_ctx_dur = ictx.duration();
    if raw_ctx_dur > 0 && raw_ctx_dur != ffmpeg::ffi::AV_NOPTS_VALUE {
        let ms = raw_ctx_dur.rescale(ffmpeg::rescale::TIME_BASE, ffmpeg::Rational(1, 1000));
        if ms > 0 {
            return ms as u64;
        }
    }

    let v_dur = video_stream.duration();
    if v_dur > 0 && v_dur != ffmpeg::ffi::AV_NOPTS_VALUE {
        let ms = v_dur.rescale(video_stream.time_base(), ffmpeg::Rational(1, 1000));
        if ms > 0 {
            return ms as u64;
        }
    }

    ictx.streams()
        .filter_map(|s| {
            let d = s.duration();
            if d > 0 && d != ffmpeg::ffi::AV_NOPTS_VALUE {
                let ms = d.rescale(s.time_base(), ffmpeg::Rational(1, 1000));
                (ms > 0).then_some(ms as u64)
            } else {
                None
            }
        })
        .max()
        .unwrap_or(0)
}

struct CancelTokenGuard(*mut CancellationToken);

impl Drop for CancelTokenGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated with `Box::into_raw` and is reclaimed once here.
            unsafe {
                drop(Box::from_raw(self.0));
            }
        }
    }
}

struct CancelInput {
    ictx: ManuallyDrop<ffmpeg::format::context::Input>,
    cancel_ptr: *mut CancellationToken,
}

impl Drop for CancelInput {
    fn drop(&mut self) {
        // SAFETY: Drop `ictx` first so AVFormatContext stops invoking `cancel_interrupt_cb`
        // before reclaiming `cancel_ptr`.
        unsafe {
            ManuallyDrop::drop(&mut self.ictx);
            if !self.cancel_ptr.is_null() {
                drop(Box::from_raw(self.cancel_ptr));
            }
        }
    }
}

unsafe extern "C" fn cancel_interrupt_cb(opaque: *mut c_void) -> c_int {
    if opaque.is_null() {
        return 0;
    }
    // SAFETY: `opaque` points to `cancel_ptr` owned by `CancelInput` (or `CancelTokenGuard`
    // during open), which strictly outlives `ictx`.
    let cancelled = std::panic::catch_unwind(|| unsafe {
        let token = &*(opaque as *const CancellationToken);
        token.is_cancelled()
    })
    .unwrap_or(true);
    c_int::from(cancelled)
}

fn open_input_with_cancel(input: &str, cancel: &CancellationToken) -> Result<CancelInput> {
    if cancel.is_cancelled() {
        return Err(ChunkCacheError::Cancelled.into());
    }

    let c_input =
        CString::new(input).with_context(|| format!("media input contains NUL byte: {input}"))?;
    let cancel_ptr = Box::into_raw(Box::new(cancel.clone()));
    let guard = CancelTokenGuard(cancel_ptr);

    unsafe {
        let mut ps = ffmpeg::ffi::avformat_alloc_context();
        if ps.is_null() {
            anyhow::bail!("failed to allocate AVFormatContext for {input}");
        }
        (*ps).interrupt_callback = ffmpeg::ffi::AVIOInterruptCB {
            callback: Some(cancel_interrupt_cb),
            opaque: cancel_ptr as *mut c_void,
        };

        let open_ret = ffmpeg::ffi::avformat_open_input(
            &mut ps,
            c_input.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
        );
        if open_ret < 0 {
            if cancel.is_cancelled() {
                return Err(ChunkCacheError::Cancelled.into());
            }
            return Err(anyhow::Error::from(ffmpeg::Error::from(open_ret))
                .context(format!("failed to open media input: {input}")));
        }

        let info_ret = ffmpeg::ffi::avformat_find_stream_info(ps, std::ptr::null_mut());
        if info_ret < 0 {
            ffmpeg::ffi::avformat_close_input(&mut ps);
            if cancel.is_cancelled() {
                return Err(ChunkCacheError::Cancelled.into());
            }
            return Err(anyhow::Error::from(ffmpeg::Error::from(info_ret))
                .context(format!("failed to inspect streams in: {input}")));
        }

        let ictx = ffmpeg::format::context::Input::wrap(ps);
        let ptr = guard.0;
        std::mem::forget(guard);
        Ok(CancelInput {
            ictx: ManuallyDrop::new(ictx),
            cancel_ptr: ptr,
        })
    }
}

/// Fetches `[start_ms, end_ms]` from `input` by packet-copying video and all audio streams into `out_path` (Matroska),
/// starting at the nearest keyframe at or before `start_ms` and rebasing local timestamps so `0ms` equals `actual_start_ms`.
pub fn fetch_range_to_mkv(
    input: &str,
    out_path: &Path,
    start_ms: u64,
    end_ms: u64,
    cancel: &CancellationToken,
    mut on_progress: impl FnMut(f32),
) -> Result<(u64, u64)> {
    crate::init_media()?;
    if cancel.is_cancelled() {
        return Err(ChunkCacheError::Cancelled.into());
    }
    if end_ms <= start_ms {
        return Err(ChunkCacheError::InvalidRange { start_ms, end_ms }.into());
    }
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_path = make_temp_mkv_path(out_path);
    let result = fetch_range_into_tmp(
        input,
        &tmp_path,
        start_ms,
        end_ms,
        cancel,
        &mut on_progress,
    );

    match result {
        Ok(bounds) => {
            if cancel.is_cancelled() {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(ChunkCacheError::Cancelled.into());
            }
            if let Err(err) = std::fs::rename(&tmp_path, out_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err.into());
            }
            on_progress(1.0);
            Ok(bounds)
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(err)
        }
    }
}

fn make_temp_mkv_path(out_path: &Path) -> PathBuf {
    let stem = out_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("segment");
    out_path.with_file_name(format!("{stem}.{}.tmp.mkv", Uuid::new_v4()))
}

struct PacketTiming {
    pts_us: i64,
    pts_ms: u64,
    dts_us: Option<i64>,
    dts_ms: Option<u64>,
    dur_ms: u64,
}

fn inspect_packet_timing(
    pkt: &ffmpeg::Packet,
    in_tb: ffmpeg::Rational,
    is_video: bool,
    fallback_frame_dur_ms: u64,
) -> Option<PacketTiming> {
    let raw_ts = pkt.pts().or_else(|| pkt.dts())?;
    let pts_us = raw_ts.rescale(in_tb, ffmpeg::rescale::TIME_BASE);
    let pts_ms = (pts_us / 1_000).max(0) as u64;
    let dts_us = pkt
        .dts()
        .map(|d| d.rescale(in_tb, ffmpeg::rescale::TIME_BASE));
    let dts_ms = dts_us.map(|u| (u / 1_000).max(0) as u64);
    let dur_ms = if pkt.duration() > 0 {
        pkt.duration()
            .rescale(in_tb, ffmpeg::Rational(1, 1000))
            .max(0) as u64
    } else if is_video {
        fallback_frame_dur_ms
    } else {
        0
    };
    Some(PacketTiming {
        pts_us,
        pts_ms,
        dts_us,
        dts_ms,
        dur_ms,
    })
}

struct RemuxSetup {
    fallback_frame_dur_ms: u64,
    in_time_bases: Vec<ffmpeg::Rational>,
    out_time_bases: Vec<ffmpeg::Rational>,
    stream_map: Vec<Option<usize>>,
    num_av_streams: usize,
    num_out_streams: usize,
}

fn setup_remux_streams(
    ictx: &ffmpeg::format::context::Input,
    octx: &mut ffmpeg::format::context::Output,
    input_label: &str,
) -> Result<RemuxSetup> {
    let v_stream = ictx
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| ChunkCacheError::NoVideoStream {
            input: input_label.to_string(),
        })?;
    let video_in_idx = v_stream.index();
    let fps = extract_stream_fps(&v_stream);
    let fallback_frame_dur_ms = if fps > 0.0 {
        (1000.0 / fps).round().max(1.0) as u64
    } else {
        40
    };

    let nb_streams = ictx.nb_streams() as usize;
    let mut in_time_bases = vec![ffmpeg::Rational(1, 1000); nb_streams];
    let mut stream_map: Vec<Option<usize>> = vec![None; nb_streams];

    in_time_bases[video_in_idx] = v_stream.time_base();
    add_copied_stream(octx, &v_stream)?;
    stream_map[video_in_idx] = Some(0);

    let mut next_out_idx = 1usize;
    for in_stream in ictx.streams() {
        let in_idx = in_stream.index();
        in_time_bases[in_idx] = in_stream.time_base();
        if in_stream.parameters().medium() == ffmpeg::media::Type::Audio {
            add_copied_stream(octx, &in_stream)?;
            stream_map[in_idx] = Some(next_out_idx);
            next_out_idx += 1;
        }
    }
    let num_av_streams = next_out_idx;

    for in_stream in ictx.streams() {
        let in_idx = in_stream.index();
        if in_stream.parameters().medium() == ffmpeg::media::Type::Subtitle
            && is_supported_text_subtitle_codec(in_stream.parameters().id())
        {
            add_copied_stream(octx, &in_stream)?;
            stream_map[in_idx] = Some(next_out_idx);
            next_out_idx += 1;
        }
    }

    octx.write_header()?;
    let out_time_bases: Vec<ffmpeg::Rational> = octx.streams().map(|s| s.time_base()).collect();

    Ok(RemuxSetup {
        fallback_frame_dur_ms,
        in_time_bases,
        out_time_bases,
        stream_map,
        num_av_streams,
        num_out_streams: next_out_idx,
    })
}

#[allow(clippy::too_many_arguments)]
fn flush_pending_audio(
    pending_audio: &mut Vec<(usize, ffmpeg::Packet)>,
    setup: &RemuxSetup,
    anchor_us: i64,
    end_ms: u64,
    last_written_dts: &mut [Option<i64>],
    stream_written_end_ms: &mut [u64],
    octx: &mut ffmpeg::format::context::Output,
) -> Result<()> {
    for (a_in_idx, mut a_pkt) in pending_audio.drain(..) {
        let Some(a_out_idx) = setup.stream_map[a_in_idx] else {
            continue;
        };
        let a_in_tb = setup.in_time_bases[a_in_idx];
        let a_out_tb = setup.out_time_bases[a_out_idx];
        let Some(timing) = inspect_packet_timing(&a_pkt, a_in_tb, false, 0) else {
            continue;
        };
        if timing.pts_us < anchor_us
            || timing.dts_us.is_some_and(|d| d < anchor_us)
            || timing.pts_ms >= end_ms
        {
            continue;
        }
        write_rebased_packet(
            &mut a_pkt,
            a_out_idx,
            a_in_tb,
            a_out_tb,
            anchor_us,
            &mut last_written_dts[a_out_idx],
            octx,
        )?;
        stream_written_end_ms[a_out_idx] =
            stream_written_end_ms[a_out_idx].max(timing.pts_ms.saturating_add(timing.dur_ms));
    }
    Ok(())
}

fn fetch_range_into_tmp(
    input: &str,
    tmp_path: &Path,
    start_ms: u64,
    end_ms: u64,
    cancel: &CancellationToken,
    on_progress: &mut impl FnMut(f32),
) -> Result<(u64, u64)> {
    let mut cancel_input = open_input_with_cancel(input, cancel)?;
    let ictx = &mut cancel_input.ictx;

    let mut octx = ffmpeg::format::output_as(tmp_path, "matroska")
        .with_context(|| format!("failed to create matroska output: {}", tmp_path.display()))?;
    let setup = setup_remux_streams(ictx, &mut octx, input)?;

    seek_backward_to_ms(ictx, start_ms, cancel)?;

    let video_out_idx = 0usize;
    let mut anchor_us: Option<i64> = None;
    let mut actual_start_ms: Option<u64> = None;
    let mut pending_audio: Vec<(usize, ffmpeg::Packet)> = Vec::new();
    let mut stream_past_end = vec![false; setup.num_out_streams];
    let mut stream_written_end_ms = vec![0u64; setup.num_out_streams];
    let mut last_written_dts: Vec<Option<i64>> = vec![None; setup.num_out_streams];
    let mut video_written_frames = 0usize;
    let mut last_reported_progress = 0.0f32;
    on_progress(0.0);

    for packet_item in ictx.packets() {
        if cancel.is_cancelled() {
            return Err(ChunkCacheError::Cancelled.into());
        }

        let (_, mut pkt) = match packet_item {
            Ok(pair) => pair,
            Err(err) => {
                if cancel.is_cancelled() {
                    return Err(ChunkCacheError::Cancelled.into());
                }
                return Err(err.into());
            }
        };

        let in_idx = pkt.stream();
        let Some(out_idx) = setup.stream_map.get(in_idx).copied().flatten() else {
            continue;
        };

        let in_tb = setup.in_time_bases[in_idx];
        let out_tb = setup.out_time_bases[out_idx];
        let is_video = out_idx == video_out_idx;
        let Some(timing) =
            inspect_packet_timing(&pkt, in_tb, is_video, setup.fallback_frame_dur_ms)
        else {
            continue;
        };

        let Some(anchor) = anchor_us else {
            if is_video {
                if !pkt.is_key() {
                    continue;
                }
                // Anchor to min(dts, pts) so B-frame keyframes (`PTS > DTS`) keep `new_dts >= 0`
                // and Matroska does not trigger `avoid_negative_ts` shifting away from `actual_start_ms`.
                let anchor = timing.dts_us.map_or(timing.pts_us, |d| d.min(timing.pts_us));
                let a_start_ms = (anchor.max(0) / 1_000) as u64;
                anchor_us = Some(anchor);
                actual_start_ms = Some(a_start_ms);

                write_rebased_packet(
                    &mut pkt,
                    out_idx,
                    in_tb,
                    out_tb,
                    anchor,
                    &mut last_written_dts[out_idx],
                    &mut octx,
                )?;
                video_written_frames += 1;
                stream_written_end_ms[video_out_idx] = stream_written_end_ms[video_out_idx]
                    .max(timing.pts_ms.saturating_add(timing.dur_ms));

                flush_pending_audio(
                    &mut pending_audio,
                    &setup,
                    anchor,
                    end_ms,
                    &mut last_written_dts,
                    &mut stream_written_end_ms,
                    &mut octx,
                )?;
            } else {
                if pending_audio.len() >= MAX_PENDING_AUDIO_PACKETS {
                    pending_audio.remove(0);
                }
                pending_audio.push((in_idx, pkt));
            }
            continue;
        };

        if timing.pts_us < anchor || timing.dts_us.is_some_and(|d| d < anchor) {
            continue;
        }

        if stream_past_end[out_idx] {
            if stream_past_end[..setup.num_av_streams].iter().all(|&done| done)
                || (stream_past_end[video_out_idx]
                    && timing.pts_ms > end_ms.saturating_add(STREAM_END_GUARD_MS))
            {
                break;
            }
            continue;
        }

        if timing.pts_ms >= end_ms
            && (out_idx >= setup.num_av_streams || stream_written_end_ms[out_idx] >= end_ms)
        {
            let decode_ms = timing.dts_ms.unwrap_or(timing.pts_ms);
            if !is_video || decode_ms >= end_ms {
                stream_past_end[out_idx] = true;
                if stream_past_end[..setup.num_av_streams].iter().all(|&done| done) {
                    break;
                }
            }
            continue;
        }

        write_rebased_packet(
            &mut pkt,
            out_idx,
            in_tb,
            out_tb,
            anchor,
            &mut last_written_dts[out_idx],
            &mut octx,
        )?;
        if is_video {
            video_written_frames += 1;
            let a_start = actual_start_ms.unwrap_or(0);
            let span = end_ms.saturating_sub(a_start).max(1) as f32;
            let p = ((timing.pts_ms.saturating_sub(a_start)) as f32 / span).clamp(0.0, 0.99);
            if p - last_reported_progress >= PROGRESS_STEP_THRESHOLD {
                last_reported_progress = p;
                on_progress(p);
            }
        }
        stream_written_end_ms[out_idx] =
            stream_written_end_ms[out_idx].max(timing.pts_ms.saturating_add(timing.dur_ms));
    }

    if cancel.is_cancelled() {
        return Err(ChunkCacheError::Cancelled.into());
    }

    let a_start_ms = actual_start_ms.ok_or(ChunkCacheError::NoVideoPackets { start_ms, end_ms })?;
    if video_written_frames == 0 {
        return Err(ChunkCacheError::NoVideoPackets { start_ms, end_ms }.into());
    }
    let a_end_ms = stream_written_end_ms[video_out_idx].max(a_start_ms.saturating_add(1));

    octx.write_trailer()?;
    drop(octx);

    Ok((a_start_ms, a_end_ms))
}

fn add_copied_stream(
    octx: &mut ffmpeg::format::context::Output,
    in_stream: &ffmpeg::Stream<'_>,
) -> Result<()> {
    let mut out_stream = octx.add_stream(None::<ffmpeg::Codec>)?;
    out_stream.set_parameters(in_stream.parameters());
    // Clear source container codec_tag so Matroska picks the proper container tag for the codec ID.
    unsafe {
        (*out_stream.parameters_mut().as_mut_ptr()).codec_tag = 0;
    }
    out_stream.set_rate(in_stream.rate());
    out_stream.set_avg_frame_rate(in_stream.avg_frame_rate());
    out_stream.set_sample_aspect_ratio(in_stream.sample_aspect_ratio());
    for (k, v) in in_stream.metadata().iter() {
        out_stream.metadata_mut().set(k, v);
    }
    Ok(())
}

fn seek_backward_to_ms(
    ictx: &mut ffmpeg::format::context::Input,
    start_ms: u64,
    cancel: &CancellationToken,
) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(ChunkCacheError::Cancelled.into());
    }
    let seek_us = (start_ms as i64).saturating_mul(1_000);
    let first_err = match ictx.seek(seek_us, ..=seek_us) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };
    if cancel.is_cancelled() {
        return Err(ChunkCacheError::Cancelled.into());
    }
    if ictx.seek(seek_us, ..).is_ok() {
        return Ok(());
    }
    if cancel.is_cancelled() {
        return Err(ChunkCacheError::Cancelled.into());
    }
    if start_ms == 0 {
        return Ok(());
    }
    Err(anyhow::Error::from(first_err)
        .context(format!("failed to seek media input to {start_ms}ms")))
}

fn write_rebased_packet(
    pkt: &mut ffmpeg::Packet,
    out_idx: usize,
    in_tb: ffmpeg::Rational,
    out_tb: ffmpeg::Rational,
    anchor_us: i64,
    last_dts: &mut Option<i64>,
    octx: &mut ffmpeg::format::context::Output,
) -> Result<()> {
    let mut new_pts = pkt
        .pts()
        .map(|p| (p.rescale(in_tb, ffmpeg::rescale::TIME_BASE) - anchor_us).rescale(ffmpeg::rescale::TIME_BASE, out_tb));
    let mut new_dts = pkt
        .dts()
        .map(|d| (d.rescale(in_tb, ffmpeg::rescale::TIME_BASE) - anchor_us).rescale(ffmpeg::rescale::TIME_BASE, out_tb));

    if let Some(d) = new_dts {
        let mono_d = match *last_dts {
            Some(prev) if d < prev => prev,
            _ => d,
        };
        new_dts = Some(mono_d);
        if let Some(p) = new_pts
            && p < mono_d
        {
            new_pts = Some(mono_d);
        }
        *last_dts = Some(mono_d);
    }

    pkt.set_pts(new_pts);
    pkt.set_dts(new_dts);
    let new_dur = if pkt.duration() > 0 {
        pkt.duration().rescale(in_tb, out_tb)
    } else {
        0
    };
    pkt.set_duration(new_dur);
    pkt.set_stream(out_idx);
    pkt.set_position(-1);
    pkt.write_interleaved(octx)?;
    Ok(())
}

/// Reconciles a newly fetched segment `[new_start_ms, new_end_ms]` at `new_segment_path` against `video.segments`.
///
/// Any existing segments overlapping or within 500ms adjacency are absorbed into a single contiguous `.mkv`
/// (re-fetched from `input_source` when the merged span exceeds `new_segment_path`), old absorbed files are
/// removed, and `ReconcileOutcome` reports whether `currently_open_segment_id` was absorbed.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_and_rebuild_segments(
    video: &mut VideoFileState,
    segments_dir: &Path,
    input_source: &str,
    new_start_ms: u64,
    new_end_ms: u64,
    new_segment_path: &Path,
    currently_open_segment_id: Option<&str>,
    cancel: &CancellationToken,
    mut on_progress: impl FnMut(f32),
) -> Result<ReconcileOutcome> {
    if new_end_ms <= new_start_ms {
        return Err(ChunkCacheError::InvalidRange {
            start_ms: new_start_ms,
            end_ms: new_end_ms,
        }
        .into());
    }
    std::fs::create_dir_all(segments_dir)?;

    let (absorbed_indices, merged_start, merged_end) =
        find_merge_cluster(&video.segments, new_start_ms, new_end_ms);

    if absorbed_indices.is_empty() {
        let file_name = segment_file_name(video.file_id, new_start_ms, new_end_ms);
        let final_path = segments_dir.join(&file_name);
        move_file_replacing(new_segment_path, &final_path)?;

        let record = SegmentRecord {
            id: Uuid::new_v4().to_string(),
            start_ms: new_start_ms,
            end_ms: new_end_ms,
            file_name,
        };
        video.segments.push(record.clone());
        video.segments.sort_by_key(|s| (s.start_ms, s.end_ms));
        on_progress(1.0);

        return Ok(ReconcileOutcome {
            segment: record,
            absorbed_segment_ids: Vec::new(),
            currently_open_was_absorbed: false,
            deleted_files: Vec::new(),
            pending_deletes: Vec::new(),
        });
    }

    if absorbed_indices.len() == 1 {
        let idx = absorbed_indices[0];
        let existing = &video.segments[idx];
        let existing_path = resolve_segment_path(segments_dir, &existing.file_name)?;
        if existing.start_ms == merged_start
            && existing.end_ms == merged_end
            && existing_path.exists()
            && count_supported_subtitle_streams(new_segment_path)
                <= count_supported_subtitle_streams(&existing_path)
        {
            let mut deleted_files = Vec::new();
            if new_segment_path != existing_path
                && remove_file_if_present(new_segment_path)?
            {
                deleted_files.push(new_segment_path.to_path_buf());
            }
            on_progress(1.0);
            return Ok(ReconcileOutcome {
                segment: existing.clone(),
                absorbed_segment_ids: Vec::new(),
                currently_open_was_absorbed: false,
                deleted_files,
                pending_deletes: Vec::new(),
            });
        }
    }

    let (actual_start, actual_end, final_path, final_file_name, final_absorbed) =
        if new_start_ms <= merged_start && new_end_ms >= merged_end {
            let absorbed_paths = collect_absorbed_paths(&video.segments, &absorbed_indices, segments_dir)?;
            let (target, file_name) = pick_non_colliding_target(
                segments_dir,
                video.file_id,
                new_start_ms,
                new_end_ms,
                &absorbed_paths,
            );
            move_file_replacing(new_segment_path, &target)?;
            on_progress(1.0);
            (
                new_start_ms,
                new_end_ms,
                target,
                file_name,
                absorbed_indices,
            )
        } else {
            let staging_path =
                segments_dir.join(format!("merge_{}.{}.tmp.mkv", video.file_id, Uuid::new_v4()));
            let (mut act_s, mut act_e) = fetch_range_to_mkv(
                input_source,
                &staging_path,
                merged_start,
                merged_end,
                cancel,
                &mut on_progress,
            )?;

            // Keyframe rounding can pull `act_s` earlier into another adjacent segment; re-cluster once if needed.
            let (expanded_absorbed, exp_start, exp_end) =
                find_merge_cluster(&video.segments, act_s, act_e);
            let final_absorbed = if expanded_absorbed.len() > absorbed_indices.len() {
                let _ = std::fs::remove_file(&staging_path);
                let (s2, e2) = fetch_range_to_mkv(
                    input_source,
                    &staging_path,
                    exp_start,
                    exp_end,
                    cancel,
                    &mut on_progress,
                )?;
                act_s = s2;
                act_e = e2;
                expanded_absorbed
            } else {
                absorbed_indices
            };

            // If re-fetching collapsed back to the exact bounds of a single existing segment
            // (e.g. expanding past EOF), reuse that segment without touching a potentially open file.
            if final_absorbed.len() == 1 {
                let existing = &video.segments[final_absorbed[0]];
                let existing_path = resolve_segment_path(segments_dir, &existing.file_name)?;
                if existing.start_ms == act_s
                    && existing.end_ms == act_e
                    && existing_path.exists()
                {
                    let _ = std::fs::remove_file(&staging_path);
                    let mut deleted_files = Vec::new();
                    if new_segment_path != existing_path
                        && remove_file_if_present(new_segment_path)?
                    {
                        deleted_files.push(new_segment_path.to_path_buf());
                    }
                    on_progress(1.0);
                    return Ok(ReconcileOutcome {
                        segment: existing.clone(),
                        absorbed_segment_ids: Vec::new(),
                        currently_open_was_absorbed: false,
                        deleted_files,
                        pending_deletes: Vec::new(),
                    });
                }
            }

            let absorbed_paths = collect_absorbed_paths(&video.segments, &final_absorbed, segments_dir)?;
            let (target, file_name) = pick_non_colliding_target(
                segments_dir,
                video.file_id,
                act_s,
                act_e,
                &absorbed_paths,
            );
            if let Err(err) = move_file_replacing(&staging_path, &target) {
                let _ = std::fs::remove_file(&staging_path);
                return Err(err);
            }
            (act_s, act_e, target, file_name, final_absorbed)
        };

    let absorbed_set: HashSet<usize> = final_absorbed.iter().copied().collect();
    let mut absorbed_ids = Vec::with_capacity(final_absorbed.len());
    let mut old_paths = Vec::with_capacity(final_absorbed.len() + 1);
    for &idx in &final_absorbed {
        let seg = &video.segments[idx];
        absorbed_ids.push(seg.id.clone());
        let p = resolve_segment_path(segments_dir, &seg.file_name)?;
        if p != final_path {
            old_paths.push(p);
        }
    }
    if new_segment_path != final_path {
        old_paths.push(new_segment_path.to_path_buf());
    }

    let currently_open_was_absorbed = currently_open_segment_id
        .is_some_and(|open_id| absorbed_ids.iter().any(|id| id == open_id));

    let record = SegmentRecord {
        id: Uuid::new_v4().to_string(),
        start_ms: actual_start,
        end_ms: actual_end,
        file_name: final_file_name,
    };

    let mut next_segments: Vec<SegmentRecord> = video
        .segments
        .iter()
        .enumerate()
        .filter(|(idx, _)| !absorbed_set.contains(idx))
        .map(|(_, seg)| seg.clone())
        .collect();
    next_segments.push(record.clone());
    next_segments.sort_by_key(|s| (s.start_ms, s.end_ms));
    video.segments = next_segments;

    let mut deleted_files = Vec::new();
    let mut pending_deletes = Vec::new();
    for path in old_paths {
        match std::fs::remove_file(&path) {
            Ok(()) => deleted_files.push(path),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) if is_windows_sharing_violation(&err) => {
                pending_deletes.push(path);
            }
            Err(err) => return Err(err.into()),
        }
    }

    Ok(ReconcileOutcome {
        segment: record,
        absorbed_segment_ids: absorbed_ids,
        currently_open_was_absorbed,
        deleted_files,
        pending_deletes,
    })
}

fn find_merge_cluster(
    segments: &[SegmentRecord],
    initial_start: u64,
    initial_end: u64,
) -> (Vec<usize>, u64, u64) {
    let mut merged_start = initial_start;
    let mut merged_end = initial_end;
    let mut included = vec![false; segments.len()];

    loop {
        let mut added = false;
        for (idx, seg) in segments.iter().enumerate() {
            if included[idx] {
                continue;
            }
            let touches = seg.start_ms <= merged_end.saturating_add(MERGE_ADJACENCY_TOLERANCE_MS)
                && merged_start <= seg.end_ms.saturating_add(MERGE_ADJACENCY_TOLERANCE_MS);
            if touches {
                included[idx] = true;
                merged_start = merged_start.min(seg.start_ms);
                merged_end = merged_end.max(seg.end_ms);
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    let indices: Vec<usize> = included
        .into_iter()
        .enumerate()
        .filter_map(|(i, yes)| yes.then_some(i))
        .collect();
    (indices, merged_start, merged_end)
}

fn collect_absorbed_paths(
    segments: &[SegmentRecord],
    absorbed_indices: &[usize],
    segments_dir: &Path,
) -> Result<Vec<PathBuf>> {
    absorbed_indices
        .iter()
        .map(|&idx| resolve_segment_path(segments_dir, &segments[idx].file_name))
        .collect()
}

fn pick_non_colliding_target(
    segments_dir: &Path,
    file_id: usize,
    start_ms: u64,
    end_ms: u64,
    absorbed_paths: &[PathBuf],
) -> (PathBuf, String) {
    let default_name = segment_file_name(file_id, start_ms, end_ms);
    let default_target = segments_dir.join(&default_name);
    if absorbed_paths.iter().any(|p| p == &default_target) {
        let unique_name = unique_segment_file_name(file_id, start_ms, end_ms);
        (segments_dir.join(&unique_name), unique_name)
    } else {
        (default_target, default_name)
    }
}

fn is_cross_device_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(windows)]
    if err.raw_os_error() == Some(17) {
        return true;
    }
    #[cfg(unix)]
    if err.raw_os_error() == Some(18) {
        return true;
    }
    false
}

fn move_file_replacing(src: &Path, dst: &Path) -> Result<()> {
    if src == dst {
        return Ok(());
    }
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(err) if is_cross_device_error(&err) => {
            let dst_stem = dst
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("segment");
            let tmp_sibling = dst.with_file_name(format!("{dst_stem}.{}.tmp.mkv", Uuid::new_v4()));
            let copy_res = (|| -> std::io::Result<()> {
                std::fs::copy(src, &tmp_sibling)?;
                std::fs::rename(&tmp_sibling, dst)?;
                Ok(())
            })();
            if let Err(copy_err) = copy_res {
                let _ = std::fs::remove_file(&tmp_sibling);
                return Err(copy_err.into());
            }
            let _ = std::fs::remove_file(src);
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

fn remove_file_if_present(path: &Path) -> Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn is_windows_sharing_violation(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        err.raw_os_error() == Some(32) || err.kind() == ErrorKind::PermissionDenied
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

fn resolve_segment_path(segments_dir: &Path, file_name: &str) -> Result<PathBuf> {
    let mut components = Path::new(file_name).components();
    let is_plain_file_name = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    );
    if !is_plain_file_name {
        anyhow::bail!("unsafe segment file name: {file_name:?}");
    }
    Ok(segments_dir.join(file_name))
}

/// Marks `video` as completely downloaded and removes its temporary segment `.mkv` files from `segments_dir`.
pub fn finalize_full_download(
    video: &mut VideoFileState,
    segments_dir: &Path,
) -> Result<Vec<PathBuf>> {
    let mut deleted = Vec::with_capacity(video.segments.len());
    for seg in &video.segments {
        let path = resolve_segment_path(segments_dir, &seg.file_name)?;
        if remove_file_if_present(&path)? {
            deleted.push(path);
        }
    }
    video.segments.clear();
    video.is_fully_downloaded = true;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SegmentRecord, VideoFileState};
    use std::path::PathBuf;

    #[test]
    fn merges_overlapping_and_adjacent_intervals() {
        let merged = merge_ranges(&[
            (10_000, 30_000),
            (29_500, 50_000),
            (50_000, 70_000),
            (90_000, 100_000),
        ]);
        assert_eq!(merged, vec![(10_000, 70_000), (90_000, 100_000)]);
    }

    #[test]
    fn merge_ranges_handles_empty_unsorted_contained_and_degenerate_ranges() {
        assert_eq!(merge_ranges(&[]), Vec::<(u64, u64)>::new());
        assert_eq!(
            merge_ranges(&[(5_000, 5_000), (6_000, 4_000)]),
            Vec::<(u64, u64)>::new()
        );
        assert_eq!(
            merge_ranges(&[(40_000, 60_000), (10_000, 50_000), (20_000, 30_000)]),
            vec![(10_000, 60_000)]
        );
    }

    #[test]
    fn converts_global_and_local_ms_safely() {
        assert_eq!(global_to_local_ms(12_000, 15_500), Some(3_500));
        assert_eq!(global_to_local_ms(12_000, 10_000), None);
        assert_eq!(local_to_global_ms(12_000, 3_500), 15_500);
    }

    #[test]
    fn point_window_clamps_to_duration() {
        assert_eq!(
            compute_point_window(5_000, 120_000, 15_000, 30_000),
            (0, 35_000)
        );
        assert_eq!(
            compute_point_window(110_000, 120_000, 15_000, 30_000),
            (95_000, 120_000)
        );
        assert_eq!(
            compute_point_window(150_000, 120_000, 15_000, 30_000),
            (105_000, 120_000)
        );
        assert_eq!(compute_point_window(5_000, 0, 15_000, 30_000), (0, 0));
    }

    #[test]
    fn expand_right_and_left_advance_past_active_downloading_chunks() {
        let segs = vec![SegmentRecord {
            id: "s1".into(),
            start_ms: 100_000,
            end_ms: 145_000,
            file_name: "seg.mkv".into(),
        }];
        let duration_ms = 300_000;
        let delta_ms = 30_000;

        let r1 = compute_next_expand_right(&segs, &[], 100_000, 145_000, duration_ms, delta_ms).unwrap();
        assert_eq!(r1, (144_000, 175_000));

        // Second click while `r1` is still downloading advances to `174_000..205_000` instead of duplicating `r1`.
        let r2 = compute_next_expand_right(&segs, &[r1], 100_000, 145_000, duration_ms, delta_ms).unwrap();
        assert_eq!(r2, (174_000, 205_000));

        // Clicking when active chunk already reaches duration returns None.
        assert!(compute_next_expand_right(&segs, &[(144_000, duration_ms)], 100_000, 145_000, duration_ms, delta_ms).is_none());

        let l1 = compute_next_expand_left(&segs, &[], 100_000, 145_000, delta_ms).unwrap();
        assert_eq!(l1, (70_000, 101_000));

        let l2 = compute_next_expand_left(&segs, &[l1], 100_000, 145_000, delta_ms).unwrap();
        assert_eq!(l2, (40_000, 71_000));

        assert!(compute_next_expand_left(&segs, &[(0, 101_000)], 100_000, 145_000, delta_ms).is_none());
    }

    #[test]
    fn checks_range_coverage_and_finds_covering_segment() {
        let segments = vec![
            SegmentRecord {
                id: "s1".into(),
                start_ms: 1_000,
                end_ms: 5_000,
                file_name: "file_0_1000_5000.mkv".into(),
            },
            SegmentRecord {
                id: "s2".into(),
                start_ms: 5_000,
                end_ms: 10_000,
                file_name: "file_0_5000_10000.mkv".into(),
            },
            SegmentRecord {
                id: "s3".into(),
                start_ms: 20_000,
                end_ms: 25_000,
                file_name: "file_0_20000_25000.mkv".into(),
            },
        ];

        assert!(is_range_covered(&segments, false, 2_000, 8_000));
        assert!(!is_range_covered(&segments, false, 8_000, 22_000));
        assert!(!is_range_covered(&segments, false, 8_000, 4_000));
        assert!(is_range_covered(&segments, true, 8_000, 22_000));

        assert_eq!(
            find_covering_segment(&segments, 3_000).map(|s| s.id.as_str()),
            Some("s1")
        );
        assert_eq!(
            find_covering_segment(&segments, 5_000).map(|s| s.id.as_str()),
            Some("s2")
        );
        assert_eq!(
            find_covering_segment(&segments, 25_000).map(|s| s.id.as_str()),
            Some("s3")
        );
        assert!(find_covering_segment(&segments, 15_000).is_none());
    }

    #[test]
    fn full_download_finalization_clears_segments_only_when_complete() {
        let tmp = tempfile::TempDir::new().unwrap();
        let seg_file = tmp.path().join("file_0_1000_5000.mkv");
        let other_video_seg = tmp.path().join("file_1_0_5000.mkv");
        std::fs::write(&seg_file, b"mkv").unwrap();
        std::fs::write(&other_video_seg, b"other").unwrap();
        let mut video = VideoFileState {
            file_id: 0,
            relative_path: PathBuf::from("a.mkv"),
            size_bytes: 100,
            probe: None,
            selected_subtitle_file_id: None,
            selected_embedded_subtitle_index: None,
            is_fully_downloaded: false,
            segments: vec![SegmentRecord {
                id: "s1".into(),
                start_ms: 1000,
                end_ms: 5000,
                file_name: "file_0_1000_5000.mkv".into(),
            }],
            clips: vec![],
        };
        let deleted = finalize_full_download(&mut video, tmp.path()).unwrap();
        assert_eq!(deleted.len(), 1);
        assert!(video.is_fully_downloaded);
        assert!(video.segments.is_empty());
        assert!(!seg_file.exists());
        assert!(other_video_seg.exists());
    }

    #[test]
    fn move_file_replacing_does_not_mask_missing_source_or_non_cross_device_errors() {
        let tmp = tempfile::TempDir::new().unwrap();
        let missing_src = tmp.path().join("does_not_exist.mkv");
        let dst = tmp.path().join("target.mkv");
        std::fs::write(&dst, b"keep-existing-content").unwrap();

        let err = move_file_replacing(&missing_src, &dst).unwrap_err();
        assert_eq!(
            std::fs::read(&dst).unwrap(),
            b"keep-existing-content",
            "existing destination must not be touched on rename error: {err:#}"
        );

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let real_src = tmp.path().join("src.mkv");
            std::fs::write(&real_src, b"new-content").unwrap();
            // FILE_SHARE_READ (1) without FILE_SHARE_DELETE matches C stdio / FFmpeg file locks.
            let locked = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&dst)
                .unwrap();
            let lock_err = move_file_replacing(&real_src, &dst).unwrap_err();
            let io_err = lock_err.downcast_ref::<std::io::Error>().expect("io error");
            assert_ne!(io_err.kind(), ErrorKind::CrossesDevices);
            assert_eq!(std::fs::read(&dst).unwrap(), b"keep-existing-content");
            assert!(real_src.exists());
            drop(locked);
        }
    }
}
