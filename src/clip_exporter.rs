use crate::chunk_cache::global_to_local_ms;
use anyhow::{Context, Result};
use ffmpeg_the_third as ffmpeg;
use ffmpeg_the_third::rescale::Rescale;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const MIN_VIDEO_BITRATE: f64 = 500_000.0;
const MAX_VIDEO_BITRATE: f64 = 25_000_000.0;
const DEFAULT_FPS: f64 = 25.0;
const AAC_DEFAULT_BITRATE: usize = 192_000;
const PROGRESS_STEP_THRESHOLD: f32 = 0.01;
const DEMUX_TAIL_GUARD_US: i64 = 2_000_000;

const PREFERRED_PIXEL_FORMATS: [ffmpeg::format::Pixel; 2] = [
    ffmpeg::format::Pixel::NV12,
    ffmpeg::format::Pixel::YUV420P,
];

/// Parameters describing a clip export job from a local segment or full video file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRequest {
    pub source_path: PathBuf,
    pub segment_start_ms: u64,
    pub clip_start_ms: u64,
    pub clip_end_ms: u64,
    /// Strictly 0-based audio track ordinal (`audio_indices.get(audio_stream_index)`).
    pub audio_stream_index: usize,
    pub output_path: PathBuf,
}

/// Selected LGPL-compatible H.264 encoder and pixel format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderCandidate {
    pub name: &'static str,
    pub pixel_format: ffmpeg::format::Pixel,
}

/// Rounds video dimensions down to the nearest even values required by H.264 encoders.
pub fn even_dimensions(width: u32, height: u32) -> (u32, u32) {
    (width & !1, height & !1)
}

/// Computes an automatic H.264 target bitrate in bits/sec from resolution and FPS.
pub fn compute_auto_video_bitrate(width: u32, height: u32, fps: f64) -> usize {
    let eff_fps = if fps.is_finite() && fps > 0.0 {
        fps.clamp(1.0, 240.0)
    } else {
        DEFAULT_FPS
    };
    let raw = f64::from(width) * f64::from(height) * eff_fps * 0.15;
    raw.clamp(MIN_VIDEO_BITRATE, MAX_VIDEO_BITRATE).round() as usize
}

/// Selects the preferred available LGPL H.264 encoder for the current platform.
pub fn select_lgpl_h264_encoder() -> Result<EncoderCandidate> {
    crate::init_media()?;
    for &name in lgpl_h264_candidates() {
        let Some(codec) = ffmpeg::encoder::find_by_name(name).and_then(|c| c.video()) else {
            continue;
        };
        if let Some(pixel_format) = pick_supported_pixel_formats(codec).into_iter().next() {
            return Ok(EncoderCandidate { name, pixel_format });
        }
    }
    anyhow::bail!("no LGPL H.264 encoder (h264_mf/h264_videotoolbox/libopenh264) available")
}

/// Exports `[clip_start_ms, clip_end_ms]` from `source_path` to an `.mp4` with `+faststart`.
///
/// Writes to a sibling `.tmp.mp4` file and atomically renames on success; removes the temporary
/// file if any error occurs.
pub fn export_clip(req: ExportRequest, mut on_progress: impl FnMut(f32) + Send) -> Result<PathBuf> {
    crate::init_media()?;
    validate_request(&req)?;

    let local_start_ms = global_to_local_ms(req.segment_start_ms, req.clip_start_ms)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "clip_start_ms ({}) precedes segment_start_ms ({})",
                req.clip_start_ms,
                req.segment_start_ms
            )
        })?;
    let local_end_ms = global_to_local_ms(req.segment_start_ms, req.clip_end_ms)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "clip_end_ms ({}) precedes segment_start_ms ({})",
                req.clip_end_ms,
                req.segment_start_ms
            )
        })?;

    if let Some(parent) = req.output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_path = make_temp_mp4_path(&req.output_path);
    let result = export_clip_to_tmp(
        &req,
        &tmp_path,
        local_start_ms,
        local_end_ms,
        &mut on_progress,
    );

    match result {
        Ok(()) => {
            if let Err(err) = std::fs::rename(&tmp_path, &req.output_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err).with_context(|| {
                    format!(
                        "failed to move exported clip into {}",
                        req.output_path.display()
                    )
                });
            }
            on_progress(1.0);
            Ok(req.output_path)
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(err)
        }
    }
}

fn validate_request(req: &ExportRequest) -> Result<()> {
    if req.clip_end_ms <= req.clip_start_ms {
        anyhow::bail!(
            "invalid clip range [{}, {}): clip_end_ms must exceed clip_start_ms",
            req.clip_start_ms,
            req.clip_end_ms
        );
    }
    if req.clip_start_ms < req.segment_start_ms {
        anyhow::bail!(
            "clip_start_ms ({}) must be >= segment_start_ms ({})",
            req.clip_start_ms,
            req.segment_start_ms
        );
    }
    Ok(())
}

fn make_temp_mp4_path(out_path: &Path) -> PathBuf {
    let stem = out_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("clip");
    out_path.with_file_name(format!("{stem}.{}.tmp.mp4", Uuid::new_v4()))
}

fn lgpl_h264_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &["h264_mf", "libopenh264"]
    }
    #[cfg(target_os = "macos")]
    {
        &["h264_videotoolbox", "libopenh264"]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        &["libopenh264"]
    }
}

fn pick_supported_pixel_formats(codec: ffmpeg::codec::Video) -> Vec<ffmpeg::format::Pixel> {
    match codec.supported_formats() {
        ffmpeg::codec::config::Supported::All => {
            if codec.name() == "libopenh264" {
                vec![ffmpeg::format::Pixel::YUV420P, ffmpeg::format::Pixel::NV12]
            } else {
                PREFERRED_PIXEL_FORMATS.to_vec()
            }
        }
        ffmpeg::codec::config::Supported::Specific(iter) => {
            let supported: Vec<ffmpeg::format::Pixel> = iter.collect();
            PREFERRED_PIXEL_FORMATS
                .iter()
                .copied()
                .filter(|fmt| supported.contains(fmt))
                .collect()
        }
    }
}

fn open_video_encoder_from_candidates(
    candidates: &[&'static str],
    width: u32,
    height: u32,
    fps_rational: ffmpeg::Rational,
    bit_rate: usize,
    gop: u32,
    global_header: bool,
) -> Result<(ffmpeg::encoder::video::Encoder, EncoderCandidate)> {
    let mut last_err: Option<anyhow::Error> = None;

    for &name in candidates {
        let Some(raw_codec) = ffmpeg::encoder::find_by_name(name) else {
            continue;
        };
        let Some(codec) = raw_codec.video() else {
            continue;
        };
        for pix_fmt in pick_supported_pixel_formats(codec) {
            let mut v_enc = match ffmpeg::codec::Context::new_with_codec(raw_codec)
                .encoder()
                .video()
            {
                Ok(enc) => enc,
                Err(err) => {
                    last_err = Some(err.into());
                    continue;
                }
            };
            v_enc.set_width(width);
            v_enc.set_height(height);
            v_enc.set_format(pix_fmt);
            v_enc.set_time_base(ffmpeg::Rational(1, 1000));
            v_enc.set_frame_rate(Some(fps_rational));
            v_enc.set_bit_rate(bit_rate);
            v_enc.set_max_bit_rate(bit_rate.saturating_mul(3) / 2);
            v_enc.set_gop(gop);
            v_enc.set_max_b_frames(0);
            if global_header {
                v_enc.set_flags(ffmpeg::codec::Flags::GLOBAL_HEADER);
            }
            match v_enc.open_as(codec) {
                Ok(opened) => {
                    return Ok((
                        opened,
                        EncoderCandidate {
                            name,
                            pixel_format: pix_fmt,
                        },
                    ));
                }
                Err(err) => {
                    tracing::warn!(
                        encoder = name,
                        ?pix_fmt,
                        "H.264 encoder open_as failed; trying next candidate: {err}"
                    );
                    last_err = Some(err.into());
                }
            }
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no LGPL H.264 encoder available")))
}

struct AudioOutputPipeline {
    in_stream_idx: usize,
    in_tb: ffmpeg::Rational,
    decoder: ffmpeg::decoder::Audio,
    encoder: ffmpeg::encoder::audio::Encoder,
    out_stream_idx: usize,
    out_tb: ffmpeg::Rational,
    out_rate: u32,
    out_layout: ffmpeg::ChannelLayout<'static>,
    out_mask: ffmpeg::ChannelLayoutMask,
    frame_size: usize,
    supports_small_last_frame: bool,
    swr: Option<ffmpeg::software::resampling::Context>,
    planar_bufs: Vec<VecDeque<f32>>,
    started: bool,
    done: bool,
    skip_leading_samples: usize,
    total_pushed_samples: usize,
    max_total_samples: usize,
    pts_cursor_samples: i64,
    next_expected_in_pts_us: i64,
    last_written_dts: Option<i64>,
}

impl AudioOutputPipeline {
    #[allow(clippy::too_many_arguments)]
    fn push_resampled_frame(
        &mut self,
        resampled: &ffmpeg::frame::Audio,
        octx: &mut ffmpeg::format::context::Output,
    ) -> Result<()> {
        let count = resampled.samples();
        if count == 0 {
            return Ok(());
        }
        let channels = self.planar_bufs.len();
        let skip = self.skip_leading_samples.min(count);
        self.skip_leading_samples -= skip;

        let remaining_cap = self
            .max_total_samples
            .saturating_sub(self.total_pushed_samples);
        let take = (count - skip).min(remaining_cap);
        if take > 0 {
            for (ch, buf) in self.planar_bufs.iter_mut().enumerate().take(channels) {
                let plane = resampled.plane::<f32>(ch);
                buf.extend(&plane[skip..skip + take]);
            }
            self.total_pushed_samples += take;
        }
        if self.total_pushed_samples >= self.max_total_samples {
            self.done = true;
        }
        self.drain_full_frames(octx)
    }

    fn drain_full_frames(&mut self, octx: &mut ffmpeg::format::context::Output) -> Result<()> {
        let channels = self.planar_bufs.len();
        while self.planar_bufs[0].len() >= self.frame_size {
            self.encode_chunk(self.frame_size, self.frame_size, channels, octx)?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        octx: &mut ffmpeg::format::context::Output,
    ) -> Result<()> {
        if let Some(mut swr) = self.swr.take() {
            let res = (|| -> Result<()> {
                loop {
                    if self.total_pushed_samples >= self.max_total_samples {
                        break;
                    }
                    let mut flush_frame = ffmpeg::frame::Audio::new(
                        ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
                        self.frame_size,
                        self.out_mask,
                    );
                    flush_frame.set_rate(self.out_rate);
                    match swr.flush(&mut flush_frame) {
                        Ok(_) => {
                            let n = flush_frame.samples();
                            if n == 0 {
                                break;
                            }
                            self.push_resampled_frame(&flush_frame, octx)?;
                        }
                        Err(_) => break,
                    }
                }
                Ok(())
            })();
            self.swr = Some(swr);
            res?;
        }

        self.drain_full_frames(octx)?;

        let remaining = self.planar_bufs[0].len();
        if remaining > 0 {
            let channels = self.planar_bufs.len();
            let target_samples = if self.supports_small_last_frame {
                remaining
            } else {
                self.frame_size
            };
            self.encode_chunk(remaining, target_samples, channels, octx)?;
        }

        self.encoder.send_eof()?;
        let enc_tb = ffmpeg::Rational(1, self.out_rate as i32);
        drain_encoder_packets(
            &mut self.encoder,
            octx,
            self.out_stream_idx,
            enc_tb,
            self.out_tb,
            &mut self.last_written_dts,
        )
    }

    fn encode_chunk(
        &mut self,
        take_samples: usize,
        frame_samples: usize,
        channels: usize,
        octx: &mut ffmpeg::format::context::Output,
    ) -> Result<()> {
        let mut frame = ffmpeg::frame::Audio::new(
            ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
            frame_samples,
            self.out_mask,
        );
        frame.set_rate(self.out_rate);
        frame.set_pts(Some(self.pts_cursor_samples));

        for (ch, buf) in self.planar_bufs.iter_mut().enumerate().take(channels) {
            let plane = frame.plane_mut::<f32>(ch);
            for slot in plane.iter_mut().take(take_samples) {
                *slot = buf.pop_front().unwrap_or(0.0);
            }
            if frame_samples > take_samples {
                plane[take_samples..frame_samples].fill(0.0);
            }
        }

        self.pts_cursor_samples += frame_samples as i64;
        self.encoder.send_frame(&frame)?;
        let enc_tb = ffmpeg::Rational(1, self.out_rate as i32);
        drain_encoder_packets(
            &mut self.encoder,
            octx,
            self.out_stream_idx,
            enc_tb,
            self.out_tb,
            &mut self.last_written_dts,
        )
    }
}

fn export_clip_to_tmp(
    req: &ExportRequest,
    tmp_path: &Path,
    local_start_ms: u64,
    local_end_ms: u64,
    on_progress: &mut impl FnMut(f32),
) -> Result<()> {
    let mut ictx = ffmpeg::format::input(&req.source_path).with_context(|| {
        format!(
            "failed to open media source for clip export: {}",
            req.source_path.display()
        )
    })?;

    let v_stream = ictx
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| {
            anyhow::anyhow!("no video stream found in {}", req.source_path.display())
        })?;
    let v_in_idx = v_stream.index();
    let v_in_tb = v_stream.time_base();
    let v_sar = v_stream.sample_aspect_ratio();
    let (fps, fps_rational) = extract_stream_fps_rational(&v_stream);
    let v_params = v_stream.parameters();
    let param_w = v_params.width();
    let param_h = v_params.height();
    let mut v_dec = ffmpeg::codec::context::Context::from_parameters(v_params)
        .context("failed to create video decoder context")?
        .decoder()
        .video()
        .context("failed to open video decoder")?;

    let raw_w = v_dec.width().max(param_w);
    let raw_h = v_dec.height().max(param_h);
    let (out_w, out_h) = even_dimensions(raw_w, raw_h);
    if out_w == 0 || out_h == 0 {
        anyhow::bail!("invalid source video dimensions {raw_w}x{raw_h}");
    }

    let mut octx = ffmpeg::format::output_as(tmp_path, "mp4")
        .with_context(|| format!("failed to create MP4 output: {}", tmp_path.display()))?;
    let global_header = octx
        .format()
        .flags()
        .contains(ffmpeg::format::Flags::GLOBAL_HEADER);

    let bit_rate = compute_auto_video_bitrate(out_w, out_h, fps);
    let gop = (fps.round() as u32).clamp(12, 120);
    let (mut v_enc, candidate) = open_video_encoder_from_candidates(
        lgpl_h264_candidates(),
        out_w,
        out_h,
        fps_rational,
        bit_rate,
        gop,
        global_header,
    )?;

    let v_out_idx = {
        let mut s = octx.add_stream(None::<ffmpeg::Codec>)?;
        s.copy_parameters_from_context(&v_enc);
        s.set_time_base(ffmpeg::Rational(1, 1000));
        s.set_rate(fps_rational);
        s.set_avg_frame_rate(fps_rational);
        if v_sar.numerator() > 0 && v_sar.denominator() > 0 {
            s.set_sample_aspect_ratio(v_sar);
        }
        s.index()
    };

    let local_start_us = (local_start_ms as i64).saturating_mul(1_000);
    let local_end_us = (local_end_ms as i64).saturating_mul(1_000);

    let audio_in_idx = resolve_audio_stream_index(&ictx, req.audio_stream_index);
    let mut audio_pipe = if let Some(a_idx) = audio_in_idx {
        Some(open_audio_pipeline(
            &ictx,
            &mut octx,
            a_idx,
            global_header,
            local_start_us,
            local_end_us,
        )?)
    } else {
        None
    };

    let mut mux_opts = ffmpeg::Dictionary::new();
    mux_opts.set("movflags", "+faststart");
    let _unused = octx
        .write_header_with(mux_opts)
        .context("failed to write MP4 header with movflags=+faststart")?;

    let v_out_tb = octx.stream(v_out_idx).unwrap().time_base();
    if let Some(pipe) = audio_pipe.as_mut() {
        pipe.out_tb = octx.stream(pipe.out_stream_idx).unwrap().time_base();
    }

    seek_local_ms(&mut ictx, local_start_ms)?;
    on_progress(0.0);

    let mut sws: Option<ffmpeg::software::scaling::Context> = None;
    let mut enc_v_frame = ffmpeg::frame::Video::new(candidate.pixel_format, out_w, out_h);
    let mut video_done = false;
    let mut video_demux_done = false;
    let mut video_frames_encoded = 0usize;
    let mut next_min_v_pts = 0i64;
    let mut last_v_dts: Option<i64> = None;
    let mut fallback_pre_start_frame: Option<ffmpeg::frame::Video> = None;
    let mut last_reported_progress = 0.0f32;

    let v_enc_tb = ffmpeg::Rational(1, 1000);
    let span_us = (local_end_us - local_start_us).max(1) as f32;

    let mut demux_eof = false;
    loop {
        let audio_done = audio_pipe.as_ref().is_none_or(|p| p.done);
        if (video_done || video_demux_done) && audio_done {
            break;
        }

        let mut pkt = ffmpeg::Packet::empty();
        match pkt.read(&mut ictx) {
            Ok(()) => {
                let pkt_stream = pkt.stream();
                if pkt_stream == v_in_idx {
                    if video_done || video_demux_done {
                        if let Some(ts) = pkt.pts().or_else(|| pkt.dts()) {
                            let ts_us = ts.rescale(v_in_tb, ffmpeg::rescale::TIME_BASE);
                            if ts_us > local_end_us.saturating_add(DEMUX_TAIL_GUARD_US)
                                && let Some(pipe) = audio_pipe.as_mut()
                            {
                                pipe.done = true;
                            }
                        }
                        continue;
                    }
                    if let Err(err) = v_dec.send_packet(&pkt)
                        && !is_eagain(&err)
                    {
                        tracing::debug!("skipping unreadable video packet during export: {err}");
                    }
                    drain_video_decoder(
                        &mut v_dec,
                        v_in_tb,
                        local_start_us,
                        local_end_us,
                        out_w,
                        out_h,
                        candidate.pixel_format,
                        &mut sws,
                        &mut enc_v_frame,
                        &mut v_enc,
                        &mut octx,
                        v_out_idx,
                        v_enc_tb,
                        v_out_tb,
                        &mut video_done,
                        &mut video_frames_encoded,
                        &mut next_min_v_pts,
                        &mut last_v_dts,
                        &mut fallback_pre_start_frame,
                        span_us,
                        &mut last_reported_progress,
                        on_progress,
                    )?;
                } else if let Some(pipe) = audio_pipe.as_mut()
                    && pkt_stream == pipe.in_stream_idx
                {
                    if pipe.done {
                        if let Some(ts) = pkt.pts().or_else(|| pkt.dts()) {
                            let ts_us = ts.rescale(pipe.in_tb, ffmpeg::rescale::TIME_BASE);
                            if ts_us > local_end_us.saturating_add(DEMUX_TAIL_GUARD_US) {
                                // Stop reading more packets once audio is well past clip end,
                                // while leaving `video_done` false until `v_dec` is flushed.
                                video_demux_done = true;
                            }
                        }
                        continue;
                    }
                    if let Err(err) = pipe.decoder.send_packet(&pkt)
                        && !is_eagain(&err)
                    {
                        tracing::debug!("skipping unreadable audio packet during export: {err}");
                    }
                    drain_audio_decoder(pipe, local_start_us, local_end_us, &mut octx)?;
                }
            }
            Err(ffmpeg::Error::Eof) => {
                demux_eof = true;
                break;
            }
            Err(err) => return Err(err.into()),
        }
    }

    if demux_eof || !video_done {
        let _ = v_dec.send_eof();
        drain_video_decoder(
            &mut v_dec,
            v_in_tb,
            local_start_us,
            local_end_us,
            out_w,
            out_h,
            candidate.pixel_format,
            &mut sws,
            &mut enc_v_frame,
            &mut v_enc,
            &mut octx,
            v_out_idx,
            v_enc_tb,
            v_out_tb,
            &mut video_done,
            &mut video_frames_encoded,
            &mut next_min_v_pts,
            &mut last_v_dts,
            &mut fallback_pre_start_frame,
            span_us,
            &mut last_reported_progress,
            on_progress,
        )?;
    }

    // If clip boundaries fell strictly between two adjacent source frames, encode the nearest
    // boundary frame at PTS 0 so the exported MP4 still has valid video.
    if video_frames_encoded == 0
        && let Some(fallback) = fallback_pre_start_frame.take()
    {
        encode_video_frame(
            &fallback,
            0,
            out_w,
            out_h,
            candidate.pixel_format,
            &mut sws,
            &mut enc_v_frame,
            &mut v_enc,
            &mut octx,
            v_out_idx,
            v_enc_tb,
            v_out_tb,
            &mut last_v_dts,
        )?;
        video_frames_encoded += 1;
    }

    if video_frames_encoded == 0 {
        anyhow::bail!(
            "no video frames found in [{local_start_ms}ms, {local_end_ms}ms) of {}",
            req.source_path.display()
        );
    }

    v_enc.send_eof()?;
    drain_encoder_packets(
        &mut v_enc,
        &mut octx,
        v_out_idx,
        v_enc_tb,
        v_out_tb,
        &mut last_v_dts,
    )?;

    if let Some(pipe) = audio_pipe.as_mut() {
        if !pipe.done {
            let _ = pipe.decoder.send_eof();
            drain_audio_decoder(pipe, local_start_us, local_end_us, &mut octx)?;
        }
        pipe.finish(&mut octx)?;
    }

    octx.write_trailer()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn drain_video_decoder(
    v_dec: &mut ffmpeg::decoder::Video,
    v_in_tb: ffmpeg::Rational,
    local_start_us: i64,
    local_end_us: i64,
    out_w: u32,
    out_h: u32,
    out_pix_fmt: ffmpeg::format::Pixel,
    sws: &mut Option<ffmpeg::software::scaling::Context>,
    enc_frame: &mut ffmpeg::frame::Video,
    v_enc: &mut ffmpeg::encoder::video::Encoder,
    octx: &mut ffmpeg::format::context::Output,
    v_out_idx: usize,
    v_enc_tb: ffmpeg::Rational,
    v_out_tb: ffmpeg::Rational,
    video_done: &mut bool,
    video_frames_encoded: &mut usize,
    next_min_v_pts: &mut i64,
    last_v_dts: &mut Option<i64>,
    fallback_pre_start_frame: &mut Option<ffmpeg::frame::Video>,
    span_us: f32,
    last_reported_progress: &mut f32,
    on_progress: &mut impl FnMut(f32),
) -> Result<()> {
    loop {
        let mut frame = ffmpeg::frame::Video::empty();
        match v_dec.receive_frame(&mut frame) {
            Ok(()) => {
                if *video_done {
                    continue;
                }
                let pts_us = frame
                    .pts()
                    .or_else(|| frame.timestamp())
                    .map(|p| p.rescale(v_in_tb, ffmpeg::rescale::TIME_BASE))
                    .unwrap_or(*next_min_v_pts * 1_000 + local_start_us);

                if pts_us < local_start_us {
                    *fallback_pre_start_frame = Some(frame);
                    continue;
                }

                if pts_us >= local_end_us {
                    if *video_frames_encoded == 0 && fallback_pre_start_frame.is_none() {
                        *fallback_pre_start_frame = Some(frame);
                    }
                    *video_done = true;
                    continue;
                }

                let raw_rebased_ms = ((pts_us - local_start_us) + 500) / 1_000;
                let enc_pts = raw_rebased_ms.max(*next_min_v_pts);
                *next_min_v_pts = enc_pts + 1;

                encode_video_frame(
                    &frame,
                    enc_pts,
                    out_w,
                    out_h,
                    out_pix_fmt,
                    sws,
                    enc_frame,
                    v_enc,
                    octx,
                    v_out_idx,
                    v_enc_tb,
                    v_out_tb,
                    last_v_dts,
                )?;
                *video_frames_encoded += 1;

                let p = ((pts_us - local_start_us).max(0) as f32 / span_us).clamp(0.0, 0.99);
                if p - *last_reported_progress >= PROGRESS_STEP_THRESHOLD {
                    *last_reported_progress = p;
                    on_progress(p);
                }
            }
            Err(err) if is_eagain(&err) => break,
            Err(ffmpeg::Error::Eof) => {
                *video_done = true;
                break;
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn encode_video_frame(
    src_frame: &ffmpeg::frame::Video,
    enc_pts: i64,
    out_w: u32,
    out_h: u32,
    out_pix_fmt: ffmpeg::format::Pixel,
    sws_opt: &mut Option<ffmpeg::software::scaling::Context>,
    enc_frame: &mut ffmpeg::frame::Video,
    v_enc: &mut ffmpeg::encoder::video::Encoder,
    octx: &mut ffmpeg::format::context::Output,
    v_out_idx: usize,
    v_enc_tb: ffmpeg::Rational,
    v_out_tb: ffmpeg::Rational,
    last_v_dts: &mut Option<i64>,
) -> Result<()> {
    let in_w = src_frame.width();
    let in_h = src_frame.height();
    let in_fmt = src_frame.format();
    if in_w == 0 || in_h == 0 {
        anyhow::bail!("decoded video frame has zero dimensions");
    }

    let needs_rebuild = sws_opt.as_ref().is_none_or(|ctx| {
        let inp = ctx.input();
        inp.format != in_fmt || inp.width != in_w || inp.height != in_h
    });
    if needs_rebuild {
        *sws_opt = Some(
            ffmpeg::software::scaling::Context::get(
                in_fmt,
                in_w,
                in_h,
                out_pix_fmt,
                out_w,
                out_h,
                ffmpeg::software::scaling::Flags::BILINEAR,
            )
            .context("failed to create swscale context for export")?,
        );
    }

    let sws = sws_opt.as_mut().unwrap();
    if enc_frame.format() != out_pix_fmt
        || enc_frame.width() != out_w
        || enc_frame.height() != out_h
    {
        *enc_frame = ffmpeg::frame::Video::new(out_pix_fmt, out_w, out_h);
    }

    sws.run(src_frame, enc_frame)
        .context("swscale conversion failed during clip export")?;
    enc_frame.set_pts(Some(enc_pts));

    v_enc.send_frame(enc_frame)?;
    drain_encoder_packets(v_enc, octx, v_out_idx, v_enc_tb, v_out_tb, last_v_dts)
}

fn open_audio_pipeline(
    ictx: &ffmpeg::format::context::Input,
    octx: &mut ffmpeg::format::context::Output,
    audio_in_idx: usize,
    global_header: bool,
    local_start_us: i64,
    local_end_us: i64,
) -> Result<AudioOutputPipeline> {
    let stream = ictx
        .stream(audio_in_idx)
        .ok_or_else(|| anyhow::anyhow!("audio stream {audio_in_idx} not found"))?;
    let in_tb = stream.time_base();
    let decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .context("failed to create audio decoder context")?
        .decoder()
        .audio()
        .context("failed to open audio decoder")?;

    let a_raw_codec = ffmpeg::encoder::find(ffmpeg::codec::Id::AAC)
        .ok_or_else(|| anyhow::anyhow!("LGPL AAC encoder not available"))?;
    let a_codec = a_raw_codec
        .audio()
        .ok_or_else(|| anyhow::anyhow!("LGPL AAC encoder not available"))?;

    let out_rate = pick_aac_sample_rate(a_codec, decoder.rate());
    let out_layout = pick_aac_channel_layout(a_codec, decoder.ch_layout());
    let out_mask = out_layout
        .mask()
        .unwrap_or(ffmpeg::ChannelLayoutMask::STEREO);
    let out_channels = out_layout.channels().max(1) as usize;

    let mut a_enc = ffmpeg::codec::Context::new_with_codec(a_raw_codec)
        .encoder()
        .audio()?;
    a_enc.set_rate(out_rate);
    a_enc.set_ch_layout(out_layout.clone());
    a_enc.set_format(ffmpeg::format::Sample::F32(
        ffmpeg::format::sample::Type::Planar,
    ));
    a_enc.set_bit_rate(AAC_DEFAULT_BITRATE);
    a_enc.set_time_base(ffmpeg::Rational(1, out_rate));
    if global_header {
        a_enc.set_flags(ffmpeg::codec::Flags::GLOBAL_HEADER);
    }
    let encoder = a_enc
        .open_as(a_codec)
        .context("failed to open AAC audio encoder")?;

    let frame_size = (encoder.frame_size() as usize).max(1024);
    let supports_small_last_frame = a_codec.capabilities().intersects(
        ffmpeg::codec::Capabilities::SMALL_LAST_FRAME
            | ffmpeg::codec::Capabilities::VARIABLE_FRAME_SIZE,
    );

    let out_stream_idx = {
        let mut s = octx.add_stream(None::<ffmpeg::Codec>)?;
        s.copy_parameters_from_context(&encoder);
        s.set_time_base(ffmpeg::Rational(1, out_rate));
        s.index()
    };

    let clip_span_us = (local_end_us - local_start_us).max(0) as u128;
    let max_total_samples = ((clip_span_us * (out_rate as u128)) / 1_000_000) as usize;

    Ok(AudioOutputPipeline {
        in_stream_idx: audio_in_idx,
        in_tb,
        decoder,
        encoder,
        out_stream_idx,
        out_tb: ffmpeg::Rational(1, out_rate),
        out_rate: out_rate as u32,
        out_layout,
        out_mask,
        frame_size,
        supports_small_last_frame,
        swr: None,
        planar_bufs: vec![VecDeque::new(); out_channels],
        started: false,
        done: false,
        skip_leading_samples: 0,
        total_pushed_samples: 0,
        max_total_samples,
        pts_cursor_samples: 0,
        next_expected_in_pts_us: 0,
        last_written_dts: None,
    })
}

fn drain_audio_decoder(
    pipe: &mut AudioOutputPipeline,
    local_start_us: i64,
    local_end_us: i64,
    octx: &mut ffmpeg::format::context::Output,
) -> Result<()> {
    loop {
        let mut frame = ffmpeg::frame::Audio::empty();
        match pipe.decoder.receive_frame(&mut frame) {
            Ok(()) => {
                if pipe.done || frame.samples() == 0 {
                    continue;
                }
                let in_rate = frame.rate().max(1);
                let frame_dur_us =
                    ((frame.samples() as i64).saturating_mul(1_000_000)) / i64::from(in_rate);
                let frame_pts_us = frame
                    .pts()
                    .or_else(|| frame.timestamp())
                    .map(|p| p.rescale(pipe.in_tb, ffmpeg::rescale::TIME_BASE))
                    .unwrap_or(pipe.next_expected_in_pts_us);
                pipe.next_expected_in_pts_us = frame_pts_us.saturating_add(frame_dur_us);
                let frame_end_us = frame_pts_us.saturating_add(frame_dur_us);

                if frame_end_us <= local_start_us {
                    continue;
                }
                if frame_pts_us >= local_end_us {
                    pipe.done = true;
                    continue;
                }

                if !pipe.started {
                    pipe.started = true;
                    if frame_pts_us < local_start_us {
                        let skip_us = (local_start_us - frame_pts_us) as u128;
                        pipe.skip_leading_samples =
                            ((skip_us * u128::from(pipe.out_rate)) / 1_000_000) as usize;
                        pipe.pts_cursor_samples = 0;
                    } else {
                        let delay_us = (frame_pts_us - local_start_us) as u128;
                        pipe.skip_leading_samples = 0;
                        pipe.pts_cursor_samples =
                            ((delay_us * u128::from(pipe.out_rate)) / 1_000_000) as i64;
                    }
                }

                let src_fmt = frame.format();
                let src_layout = normalize_channel_layout(frame.ch_layout());
                let src_mask = src_layout
                    .mask()
                    .unwrap_or(ffmpeg::ChannelLayoutMask::STEREO);

                let needs_rebuild = pipe.swr.as_ref().is_none_or(|ctx| {
                    let inp = ctx.input();
                    inp.format != src_fmt || inp.rate != in_rate || inp.channel_layout != src_mask
                });
                if needs_rebuild {
                    pipe.swr = Some(
                        ffmpeg::software::resampling::Context::get2(
                            src_fmt,
                            src_layout,
                            in_rate,
                            ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
                            pipe.out_layout.clone(),
                            pipe.out_rate,
                        )
                        .context("failed to create audio resampler for clip export")?,
                    );
                }

                let est_out = ((frame.samples() as u64).saturating_mul(u64::from(pipe.out_rate))
                    / u64::from(in_rate))
                .saturating_add(128) as usize;
                let mut resampled = ffmpeg::frame::Audio::new(
                    ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
                    est_out,
                    pipe.out_mask,
                );
                resampled.set_rate(pipe.out_rate);

                let swr = pipe.swr.as_mut().unwrap();
                let _delay = swr.run(&frame, &mut resampled)?;
                pipe.push_resampled_frame(&resampled, octx)?;
            }
            Err(err) if is_eagain(&err) => break,
            Err(ffmpeg::Error::Eof) => {
                pipe.done = true;
                break;
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn drain_encoder_packets(
    enc: &mut ffmpeg::encoder::Encoder,
    octx: &mut ffmpeg::format::context::Output,
    stream_idx: usize,
    in_tb: ffmpeg::Rational,
    out_tb: ffmpeg::Rational,
    last_dts: &mut Option<i64>,
) -> Result<()> {
    let mut pkt = ffmpeg::Packet::empty();
    loop {
        match enc.receive_packet(&mut pkt) {
            Ok(()) => {
                pkt.set_stream(stream_idx);
                pkt.rescale_ts(in_tb, out_tb);
                if pkt.dts().is_none() && pkt.pts().is_some() {
                    pkt.set_dts(pkt.pts());
                }
                if let Some(d) = pkt.dts() {
                    let mono_d = match *last_dts {
                        Some(prev) if d <= prev => prev + 1,
                        _ => d,
                    };
                    if mono_d != d {
                        pkt.set_dts(Some(mono_d));
                    }
                    if let Some(p) = pkt.pts()
                        && p < mono_d
                    {
                        pkt.set_pts(Some(mono_d));
                    }
                    *last_dts = Some(mono_d);
                }
                pkt.set_position(-1);
                pkt.write_interleaved(octx)?;
            }
            Err(err) if is_eagain(&err) => break,
            Err(ffmpeg::Error::Eof) => break,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn resolve_audio_stream_index(
    ictx: &ffmpeg::format::context::Input,
    ordinal: usize,
) -> Option<usize> {
    let audio_indices: Vec<usize> = ictx
        .streams()
        .filter(|s| s.parameters().medium() == ffmpeg::media::Type::Audio)
        .map(|s| s.index())
        .collect();
    if audio_indices.is_empty() {
        return None;
    }
    audio_indices.get(ordinal).copied().or_else(|| {
        tracing::warn!(
            requested_ordinal = ordinal,
            available_tracks = audio_indices.len(),
            "audio track ordinal out of range; falling back to audio track 0"
        );
        audio_indices.first().copied()
    })
}

fn extract_stream_fps_rational(stream: &ffmpeg::Stream<'_>) -> (f64, ffmpeg::Rational) {
    let candidates = [
        stream.avg_frame_rate(),
        stream.rate(),
        stream.parameters().framerate(),
    ];
    for r in candidates {
        if r.numerator() > 0 && r.denominator() > 0 {
            let fps = f64::from(r);
            if fps.is_finite() && (1.0..=240.0).contains(&fps) {
                return (fps, r);
            }
        }
    }
    (DEFAULT_FPS, ffmpeg::Rational(25, 1))
}

fn pick_aac_sample_rate(codec: ffmpeg::codec::Audio, src_rate: u32) -> i32 {
    let src_i32 = src_rate as i32;
    match codec.supported_rates() {
        ffmpeg::codec::config::Supported::All => {
            if src_i32 == 48_000 || src_i32 == 44_100 {
                src_i32
            } else {
                48_000
            }
        }
        ffmpeg::codec::config::Supported::Specific(iter) => {
            let rates: Vec<i32> = iter.collect();
            if (src_i32 == 48_000 || src_i32 == 44_100) && rates.contains(&src_i32) {
                src_i32
            } else if rates.contains(&48_000) {
                48_000
            } else if rates.contains(&44_100) {
                44_100
            } else if src_i32 > 0 && rates.contains(&src_i32) {
                src_i32
            } else {
                rates.into_iter().max().unwrap_or(48_000)
            }
        }
    }
}

fn normalize_channel_layout(raw: ffmpeg::ChannelLayout<'_>) -> ffmpeg::ChannelLayout<'static> {
    if let Some(mask) = raw.mask()
        && let Some(owned) = ffmpeg::ChannelLayout::from_mask(mask)
    {
        return owned;
    }
    let ch = raw.channels().clamp(1, 6);
    let def = ffmpeg::ChannelLayout::default_for_channels(ch);
    if def.mask().is_some() {
        def
    } else {
        ffmpeg::ChannelLayout::STEREO
    }
}

fn pick_aac_channel_layout(
    codec: ffmpeg::codec::Audio,
    src_layout: ffmpeg::ChannelLayout<'_>,
) -> ffmpeg::ChannelLayout<'static> {
    let candidate = normalize_channel_layout(src_layout);
    let supported = match codec.supported_layouts() {
        ffmpeg::codec::config::Supported::All => return candidate,
        ffmpeg::codec::config::Supported::Specific(iter) => iter
            .filter_map(|l| l.mask().and_then(ffmpeg::ChannelLayout::from_mask))
            .collect::<Vec<_>>(),
    };
    if candidate.channels() <= 6 && supported.iter().any(|l| l.mask() == candidate.mask()) {
        candidate
    } else if supported
        .iter()
        .any(|l| l.mask() == Some(ffmpeg::ChannelLayoutMask::STEREO))
    {
        ffmpeg::ChannelLayout::STEREO
    } else {
        supported
            .into_iter()
            .next()
            .unwrap_or(ffmpeg::ChannelLayout::STEREO)
    }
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
        .with_context(|| format!("failed to seek source to {local_ms}ms"))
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
    fn auto_video_bitrate_scales_with_resolution_and_clamps_minimum() {
        let hd1080 = compute_auto_video_bitrate(1920, 1080, 24.0);
        assert!(
            (5_000_000..=10_000_000).contains(&hd1080),
            "1080p@24 bitrate out of expected ~6-8Mbps range: {hd1080}"
        );

        let hd720 = compute_auto_video_bitrate(1280, 720, 24.0);
        assert!(
            (3_000_000..=5_000_000).contains(&hd720),
            "720p@24 bitrate out of expected ~3-5Mbps range: {hd720}"
        );

        let tiny = compute_auto_video_bitrate(320, 240, 25.0);
        assert!(
            tiny >= 500_000,
            "320x240@25 bitrate should clamp at >= 500_000, got {tiny}"
        );
    }

    #[test]
    fn even_dimensions_rounds_odd_values_down() {
        assert_eq!(even_dimensions(321, 241), (320, 240));
        assert_eq!(even_dimensions(1920, 1080), (1920, 1080));
    }

    #[test]
    fn select_lgpl_h264_encoder_finds_valid_candidate() {
        let candidate = select_lgpl_h264_encoder().expect("LGPL H.264 encoder should exist");
        assert!(
            ["h264_mf", "h264_videotoolbox", "libopenh264"].contains(&candidate.name),
            "unexpected encoder candidate: {}",
            candidate.name
        );
        assert!(
            PREFERRED_PIXEL_FORMATS.contains(&candidate.pixel_format),
            "unexpected pixel format: {:?}",
            candidate.pixel_format
        );
    }

    #[test]
    fn open_video_encoder_falls_back_when_primary_fails() {
        crate::init_media().unwrap();
        let (_enc, picked) = open_video_encoder_from_candidates(
            &["nonexistent_hw_encoder", "libopenh264"],
            320,
            240,
            ffmpeg::Rational(25, 1),
            compute_auto_video_bitrate(320, 240, 25.0),
            25,
            true,
        )
        .expect("should fall back to libopenh264");
        assert_eq!(picked.name, "libopenh264");
        assert_eq!(picked.pixel_format, ffmpeg::format::Pixel::YUV420P);
    }

    #[test]
    fn resolve_audio_stream_index_uses_zero_based_ordinal_ignoring_subtitles() {
        crate::init_media().unwrap();
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("with_sub.mkv");

        {
            let mut octx = ffmpeg::format::output_as(&path, "matroska").unwrap();

            let v_raw = ffmpeg::encoder::find(ffmpeg::codec::Id::MPEG4).unwrap();
            let mut v_enc = ffmpeg::codec::Context::new_with_codec(v_raw)
                .encoder()
                .video()
                .unwrap();
            v_enc.set_width(64);
            v_enc.set_height(64);
            v_enc.set_format(ffmpeg::format::Pixel::YUV420P);
            v_enc.set_time_base(ffmpeg::Rational(1, 25));
            v_enc.set_frame_rate(Some(ffmpeg::Rational(25, 1)));
            let mut v_enc = v_enc.open_as(v_raw).unwrap();
            {
                let mut s = octx.add_stream(v_raw).unwrap();
                s.copy_parameters_from_context(&v_enc);
                s.set_time_base(ffmpeg::Rational(1, 1000));
                assert_eq!(s.index(), 0);
            }

            // Stream 1: Subtitle stream interleaved before audio streams
            {
                let mut sub_s = octx.add_stream(None::<ffmpeg::Codec>).unwrap();
                sub_s.set_time_base(ffmpeg::Rational(1, 1000));
                assert_eq!(sub_s.index(), 1);
                unsafe {
                    let codecpar = (*sub_s.as_mut_ptr()).codecpar;
                    (*codecpar).codec_type = ffmpeg::media::Type::Subtitle.into();
                    (*codecpar).codec_id = ffmpeg::codec::Id::SUBRIP.into();
                }
            }

            // Streams 2 & 3: Two AAC audio tracks
            let a_raw = ffmpeg::encoder::find(ffmpeg::codec::Id::AAC).unwrap();
            let mut audio_encs = Vec::new();
            for expected_stream_idx in [2usize, 3usize] {
                let mut a_enc = ffmpeg::codec::Context::new_with_codec(a_raw)
                    .encoder()
                    .audio()
                    .unwrap();
                a_enc.set_rate(48_000);
                a_enc.set_ch_layout(ffmpeg::ChannelLayout::STEREO);
                a_enc.set_format(ffmpeg::format::Sample::F32(
                    ffmpeg::format::sample::Type::Planar,
                ));
                a_enc.set_time_base(ffmpeg::Rational(1, 48_000));
                let a_enc = a_enc.open_as(a_raw).unwrap();
                let mut s = octx.add_stream(a_raw).unwrap();
                s.copy_parameters_from_context(&a_enc);
                s.set_time_base(ffmpeg::Rational(1, 1000));
                assert_eq!(s.index(), expected_stream_idx);
                audio_encs.push((a_enc, expected_stream_idx));
            }

            octx.write_header().unwrap();
            let v_tb = octx.stream(0).unwrap().time_base();
            let mut vf = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, 64, 64);
            vf.data_mut(0).fill(128);
            vf.data_mut(1).fill(128);
            vf.data_mut(2).fill(128);
            vf.set_pts(Some(0));
            v_enc.send_frame(&vf).unwrap();
            let _ = v_enc.send_eof();
            let mut pkt = ffmpeg::Packet::empty();
            while v_enc.receive_packet(&mut pkt).is_ok() {
                pkt.set_stream(0);
                pkt.rescale_ts(ffmpeg::Rational(1, 25), v_tb);
                pkt.set_position(-1);
                pkt.write_interleaved(&mut octx).unwrap();
            }

            for (mut enc, idx) in audio_encs {
                let tb = octx.stream(idx).unwrap().time_base();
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
                let _ = enc.send_eof();
                while enc.receive_packet(&mut pkt).is_ok() {
                    pkt.set_stream(idx);
                    pkt.rescale_ts(ffmpeg::Rational(1, 48_000), tb);
                    pkt.set_position(-1);
                    pkt.write_interleaved(&mut octx).unwrap();
                }
            }

            octx.write_trailer().unwrap();
        }

        let ictx = ffmpeg::format::input(&path).unwrap();
        assert_eq!(resolve_audio_stream_index(&ictx, 0), Some(2));
        assert_eq!(resolve_audio_stream_index(&ictx, 1), Some(3));
        assert_eq!(resolve_audio_stream_index(&ictx, 5), Some(2));
    }
}
