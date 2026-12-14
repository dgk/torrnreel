use ffmpeg_the_third as ffmpeg;
use ffmpeg_the_third::rescale::Rescale;
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use torrnreel::chunk_cache::{
    ChunkCacheError, extract_embedded_subtitles, extract_embedded_subtitles_with_status,
    fetch_range_to_mkv, is_range_covered, local_to_global_ms, probe_video,
    reconcile_and_rebuild_segments,
};
use torrnreel::clip_exporter::{ExportRequest, export_clip};
use torrnreel::media_player::{MediaPlayerHandle, PlayerCommand, PlayerEvent};
use torrnreel::model::VideoFileState;

const SAMPLE_RATE: u32 = 48_000;
const WIDTH: u32 = 320;
const HEIGHT: u32 = 240;
const FPS: i32 = 25;
const DURATION_SECS: i32 = 6;

fn generate_synthetic_mkv(path: &Path) -> anyhow::Result<()> {
    generate_synthetic_media_with(path, "matroska", "libopenh264", 0)
}

fn generate_synthetic_media_with(
    path: &Path,
    container_format: &str,
    preferred_encoder: &str,
    max_b_frames: usize,
) -> anyhow::Result<()> {
    torrnreel::init_media()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut octx = ffmpeg::format::output_as(path, container_format)?;
    let global_header = octx
        .format()
        .flags()
        .contains(ffmpeg::format::Flags::GLOBAL_HEADER);

    // Stream 0: Video (320x240 @ 25fps, GOP=25 so keyframes occur every 1s)
    let v_codec = ffmpeg::encoder::find_by_name(preferred_encoder)
        .or_else(|| ffmpeg::encoder::find(ffmpeg::codec::Id::MPEG4))
        .ok_or_else(|| anyhow::anyhow!("no LGPL video encoder available for test fixture"))?;
    let mut v_enc = ffmpeg::codec::Context::new_with_codec(v_codec)
        .encoder()
        .video()?;
    v_enc.set_width(WIDTH);
    v_enc.set_height(HEIGHT);
    v_enc.set_format(ffmpeg::format::Pixel::YUV420P);
    v_enc.set_time_base(ffmpeg::Rational(1, FPS));
    v_enc.set_frame_rate(Some(ffmpeg::Rational(FPS, 1)));
    v_enc.set_bit_rate(400_000);
    v_enc.set_gop(FPS as u32);
    v_enc.set_max_b_frames(max_b_frames);
    if global_header {
        v_enc.set_flags(ffmpeg::codec::Flags::GLOBAL_HEADER);
    }
    let mut v_enc = v_enc.open_as(v_codec)?;
    let v_stream_idx = {
        let mut s = octx.add_stream(v_codec)?;
        s.copy_parameters_from_context(&v_enc);
        s.set_time_base(ffmpeg::Rational(1, 1000));
        s.set_rate(ffmpeg::Rational(FPS, 1));
        s.set_avg_frame_rate(ffmpeg::Rational(FPS, 1));
        s.index()
    };

    // Streams 1 & 2: Two AAC audio tracks (440 Hz eng, 880 Hz rus)
    let a_codec = ffmpeg::encoder::find(ffmpeg::codec::Id::AAC)
        .ok_or_else(|| anyhow::anyhow!("AAC encoder not available"))?;

    let mut open_audio_track = |lang: &str, title: &str| -> anyhow::Result<_> {
        let mut a_enc = ffmpeg::codec::Context::new_with_codec(a_codec)
            .encoder()
            .audio()?;
        a_enc.set_rate(SAMPLE_RATE as i32);
        a_enc.set_format(ffmpeg::format::Sample::F32(
            ffmpeg::format::sample::Type::Planar,
        ));
        a_enc.set_ch_layout(ffmpeg::ChannelLayout::STEREO);
        a_enc.set_bit_rate(128_000);
        a_enc.set_time_base(ffmpeg::Rational(1, SAMPLE_RATE as i32));
        if global_header {
            a_enc.set_flags(ffmpeg::codec::Flags::GLOBAL_HEADER);
        }
        let a_enc = a_enc.open_as(a_codec)?;
        let idx = {
            let mut s = octx.add_stream(a_codec)?;
            s.copy_parameters_from_context(&a_enc);
            s.set_time_base(ffmpeg::Rational(1, 1000));
            s.metadata_mut().set("language", lang);
            s.metadata_mut().set("title", title);
            s.index()
        };
        Ok((a_enc, idx))
    };

    let (mut a1_enc, a1_idx) = open_audio_track("eng", "Tone 440Hz")?;
    let (mut a2_enc, a2_idx) = open_audio_track("rus", "Tone 880Hz")?;

    octx.write_header()?;

    let v_out_tb = octx.stream(v_stream_idx).unwrap().time_base();
    let a1_out_tb = octx.stream(a1_idx).unwrap().time_base();
    let a2_out_tb = octx.stream(a2_idx).unwrap().time_base();

    // Encode 150 video frames (6 seconds @ 25 fps)
    let total_v_frames = (FPS * DURATION_SECS) as usize;
    let mut v_frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, WIDTH, HEIGHT);
    for idx in 0..total_v_frames {
        let y_base = ((idx * 3) % 180 + 32) as u8;
        let box_x = (idx * 4) % (WIDTH as usize - 32);
        let y_stride = v_frame.stride(0);
        {
            let y_plane = v_frame.data_mut(0);
            for row in 0..HEIGHT as usize {
                let row_slice = &mut y_plane[row * y_stride..row * y_stride + WIDTH as usize];
                row_slice.fill(y_base);
                if (80..160).contains(&row) {
                    row_slice[box_x..box_x + 32].fill(235);
                }
            }
        }
        let u_val = 96u8.wrapping_add((idx as u8).wrapping_mul(2));
        let v_val = 160u8.wrapping_sub((idx as u8).wrapping_mul(2));
        v_frame.data_mut(1).fill(u_val);
        v_frame.data_mut(2).fill(v_val);
        v_frame.set_pts(Some(idx as i64));

        v_enc.send_frame(&v_frame)?;
        drain_encoder_packets(
            &mut v_enc,
            &mut octx,
            v_stream_idx,
            ffmpeg::Rational(1, FPS),
            v_out_tb,
        )?;
    }
    v_enc.send_eof()?;
    drain_encoder_packets(
        &mut v_enc,
        &mut octx,
        v_stream_idx,
        ffmpeg::Rational(1, FPS),
        v_out_tb,
    )?;

    // Encode 6 seconds of audio on both tracks
    encode_sine_track(
        &mut a1_enc,
        &mut octx,
        a1_idx,
        a1_out_tb,
        440.0,
        DURATION_SECS as usize,
    )?;
    encode_sine_track(
        &mut a2_enc,
        &mut octx,
        a2_idx,
        a2_out_tb,
        880.0,
        DURATION_SECS as usize,
    )?;

    octx.write_trailer()?;
    Ok(())
}

fn encode_sine_track(
    enc: &mut ffmpeg::encoder::Audio,
    octx: &mut ffmpeg::format::context::Output,
    stream_idx: usize,
    out_tb: ffmpeg::Rational,
    freq_hz: f64,
    duration_secs: usize,
) -> anyhow::Result<()> {
    let frame_size = (enc.frame_size() as usize).max(1024);
    let total_samples = SAMPLE_RATE as usize * duration_secs;
    let enc_tb = ffmpeg::Rational(1, SAMPLE_RATE as i32);
    let mut sample_pos = 0usize;

    while sample_pos < total_samples {
        let mut frame = ffmpeg::frame::Audio::new(
            ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar),
            frame_size,
            ffmpeg::ChannelLayoutMask::STEREO,
        );
        frame.set_rate(SAMPLE_RATE);
        frame.set_pts(Some(sample_pos as i64));

        for i in 0..frame_size {
            let t = (sample_pos + i) as f64 / f64::from(SAMPLE_RATE);
            let sample = (TAU * freq_hz * t).sin() as f32 * 0.25;
            frame.plane_mut::<f32>(0)[i] = sample;
            frame.plane_mut::<f32>(1)[i] = sample;
        }

        enc.send_frame(&frame)?;
        drain_encoder_packets(enc, octx, stream_idx, enc_tb, out_tb)?;
        sample_pos += frame_size;
    }

    enc.send_eof()?;
    drain_encoder_packets(enc, octx, stream_idx, enc_tb, out_tb)?;
    Ok(())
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

fn drain_encoder_packets(
    enc: &mut ffmpeg::encoder::Encoder,
    octx: &mut ffmpeg::format::context::Output,
    stream_idx: usize,
    in_tb: ffmpeg::Rational,
    out_tb: ffmpeg::Rational,
) -> anyhow::Result<()> {
    let mut pkt = ffmpeg::Packet::empty();
    loop {
        match enc.receive_packet(&mut pkt) {
            Ok(()) => {
                pkt.set_stream(stream_idx);
                pkt.rescale_ts(in_tb, out_tb);
                pkt.set_position(-1);
                pkt.write_interleaved(octx)?;
            }
            Err(ffmpeg::Error::Other { errno }) if errno == eagain_errno() => break,
            Err(ffmpeg::Error::Eof) => break,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[test]
fn probe_and_chunk_fetch_and_reconcile_expand_left_right() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();
    let src_str = src_path.to_string_lossy().into_owned();

    let probe = probe_video(&src_str).unwrap();
    assert!(
        (5_850..=6_150).contains(&probe.duration_ms),
        "unexpected duration: {}",
        probe.duration_ms
    );
    assert_eq!(probe.width, WIDTH);
    assert_eq!(probe.height, HEIGHT);
    assert!((probe.fps - f64::from(FPS)).abs() < 0.5, "fps={}", probe.fps);
    assert_eq!(probe.audio_tracks.len(), 2);
    assert_eq!(probe.audio_tracks[0].stream_index, 1);
    assert_eq!(probe.audio_tracks[0].codec, "aac");
    assert_eq!(probe.audio_tracks[0].language.as_deref(), Some("eng"));
    assert_eq!(probe.audio_tracks[0].title.as_deref(), Some("Tone 440Hz"));
    assert_eq!(probe.audio_tracks[1].stream_index, 2);
    assert_eq!(probe.audio_tracks[1].codec, "aac");
    assert_eq!(probe.audio_tracks[1].language.as_deref(), Some("rus"));
    assert_eq!(probe.audio_tracks[1].title.as_deref(), Some("Tone 880Hz"));

    let segments_dir = tmp.path().join("segments");
    std::fs::create_dir_all(&segments_dir).unwrap();
    let cancel = CancellationToken::new();

    // Fetch middle segment [2000, 4000]
    let seg1_raw = segments_dir.join("raw_mid.mkv");
    let mut progress_vals = Vec::new();
    let (s1, e1) = fetch_range_to_mkv(&src_str, &seg1_raw, 2_000, 4_000, &cancel, |p| {
        progress_vals.push(p);
    })
    .unwrap();
    assert!(s1 <= 2_000, "s1={s1}");
    assert!(e1 >= 4_000, "e1={e1}");
    assert_eq!(progress_vals.last().copied(), Some(1.0));
    assert!(seg1_raw.exists());

    let seg1_probe = probe_video(&seg1_raw.to_string_lossy()).unwrap();
    assert_eq!(seg1_probe.width, WIDTH);
    assert_eq!(seg1_probe.height, HEIGHT);
    assert_eq!(seg1_probe.audio_tracks.len(), 2);
    let expected_dur1 = e1 - s1;
    assert!(
        seg1_probe.duration_ms.abs_diff(expected_dur1) <= 200,
        "seg1 probed={}ms expected={}ms",
        seg1_probe.duration_ms,
        expected_dur1
    );
    assert_segment_timestamps_rebased(&seg1_raw, expected_dur1);

    let mut video = VideoFileState {
        file_id: 0,
        relative_path: PathBuf::from("synthetic.mkv"),
        size_bytes: std::fs::metadata(&src_path).unwrap().len(),
        probe: Some(probe.clone()),
        selected_subtitle_file_id: None,
        selected_embedded_subtitle_index: None,
        is_fully_downloaded: false,
        segments: vec![],
        clips: vec![],
    };

    let outcome1 = reconcile_and_rebuild_segments(
        &mut video,
        &segments_dir,
        &src_str,
        s1,
        e1,
        &seg1_raw,
        None,
        &cancel,
        |_| {},
    )
    .unwrap();
    assert!(!outcome1.currently_open_was_absorbed);
    assert_eq!(video.segments.len(), 1);
    let seg1_id = outcome1.segment.id.clone();
    let seg1_canonical = segments_dir.join(&outcome1.segment.file_name);
    assert!(seg1_canonical.exists());

    // Expand left: fetch [500, s1] and reconcile while seg1 is open
    let left_raw = segments_dir.join("raw_left.mkv");
    let (ls, le) = fetch_range_to_mkv(
        &src_str,
        &left_raw,
        500,
        outcome1.segment.start_ms.max(1_000),
        &cancel,
        |_| {},
    )
    .unwrap();
    let outcome2 = reconcile_and_rebuild_segments(
        &mut video,
        &segments_dir,
        &src_str,
        ls,
        le,
        &left_raw,
        Some(&seg1_id),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert!(outcome2.currently_open_was_absorbed);
    assert_eq!(outcome2.absorbed_segment_ids, vec![seg1_id]);
    assert_eq!(video.segments.len(), 1);
    assert!(video.segments[0].start_ms <= 500);
    assert!(video.segments[0].end_ms >= 4_000);
    assert!(!seg1_canonical.exists(), "absorbed seg1 file should be deleted");

    let seg2_canonical = segments_dir.join(&outcome2.segment.file_name);
    let seg2_probe = probe_video(&seg2_canonical.to_string_lossy()).unwrap();
    assert_eq!(seg2_probe.audio_tracks.len(), 2);
    let expected_dur2 = outcome2.segment.end_ms - outcome2.segment.start_ms;
    assert!(
        seg2_probe.duration_ms.abs_diff(expected_dur2) <= 200,
        "seg2 probed={}ms expected={}ms",
        seg2_probe.duration_ms,
        expected_dur2
    );

    // Expand right: fetch [seg2.end_ms, 5800] and reconcile while seg2 is open
    let seg2_id = outcome2.segment.id.clone();
    let right_raw = segments_dir.join("raw_right.mkv");
    let (rs, re) = fetch_range_to_mkv(
        &src_str,
        &right_raw,
        outcome2.segment.end_ms.saturating_sub(200),
        5_800,
        &cancel,
        |_| {},
    )
    .unwrap();
    let outcome3 = reconcile_and_rebuild_segments(
        &mut video,
        &segments_dir,
        &src_str,
        rs,
        re,
        &right_raw,
        Some(&seg2_id),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert!(outcome3.currently_open_was_absorbed);
    assert_eq!(outcome3.absorbed_segment_ids, vec![seg2_id]);
    assert_eq!(video.segments.len(), 1);
    assert!(video.segments[0].start_ms <= 500);
    assert!(video.segments[0].end_ms >= 5_800);
    assert!(!seg2_canonical.exists(), "absorbed seg2 file should be deleted");

    let seg3_canonical = segments_dir.join(&outcome3.segment.file_name);
    let seg3_probe = probe_video(&seg3_canonical.to_string_lossy()).unwrap();
    assert_eq!(seg3_probe.audio_tracks.len(), 2);
    let expected_dur3 = outcome3.segment.end_ms - outcome3.segment.start_ms;
    assert!(
        seg3_probe.duration_ms.abs_diff(expected_dur3) <= 200,
        "seg3 probed={}ms expected={}ms",
        seg3_probe.duration_ms,
        expected_dur3
    );
    assert_segment_timestamps_rebased(&seg3_canonical, expected_dur3);
    assert!(is_range_covered(&video.segments, false, 500, 5_800));

    // Verify no leftover .tmp.mkv files
    for entry in std::fs::read_dir(&segments_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp.mkv"), "leftover tmp file: {name}");
    }
}

#[test]
fn probe_and_chunk_cancel_cleans_tmp_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();
    let src_str = src_path.to_string_lossy().into_owned();

    let segments_dir = tmp.path().join("segments");
    std::fs::create_dir_all(&segments_dir).unwrap();
    let out_path = segments_dir.join("cancelled.mkv");

    let cancel = CancellationToken::new();
    let cancel_in_cb = cancel.clone();
    let err = fetch_range_to_mkv(&src_str, &out_path, 0, 5_000, &cancel, move |p| {
        if p > 0.05 {
            cancel_in_cb.cancel();
        }
    })
    .unwrap_err();
    assert!(
        matches!(err.downcast_ref::<ChunkCacheError>(), Some(ChunkCacheError::Cancelled)),
        "expected Cancelled error, got: {err:#}"
    );
    assert!(!out_path.exists());
    for entry in std::fs::read_dir(&segments_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp.mkv"), "leftover tmp file: {name}");
    }
}

#[test]
fn probe_and_chunk_reconcile_bridges_disjoint_segments() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();
    let src_str = src_path.to_string_lossy().into_owned();

    let segments_dir = tmp.path().join("segments");
    std::fs::create_dir_all(&segments_dir).unwrap();
    let cancel = CancellationToken::new();

    let mut video = VideoFileState {
        file_id: 2,
        relative_path: PathBuf::from("synthetic.mkv"),
        size_bytes: 0,
        probe: None,
        selected_subtitle_file_id: None,
        selected_embedded_subtitle_index: None,
        is_fully_downloaded: false,
        segments: vec![],
        clips: vec![],
    };

    let p1 = segments_dir.join("p1.mkv");
    let (s1, e1) = fetch_range_to_mkv(&src_str, &p1, 0, 1_500, &cancel, |_| {}).unwrap();
    let o1 = reconcile_and_rebuild_segments(&mut video, &segments_dir, &src_str, s1, e1, &p1, None, &cancel, |_| {}).unwrap();
    let id1 = o1.segment.id.clone();

    let p2 = segments_dir.join("p2.mkv");
    let (s2, e2) = fetch_range_to_mkv(&src_str, &p2, 4_200, 5_800, &cancel, |_| {}).unwrap();
    let o2 = reconcile_and_rebuild_segments(
        &mut video,
        &segments_dir,
        &src_str,
        s2,
        e2,
        &p2,
        Some(&id1),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert!(!o2.currently_open_was_absorbed);
    assert_eq!(video.segments.len(), 2);

    // Bridge [1400, 4300] across both disjoint segments
    let p3 = segments_dir.join("p3.mkv");
    let (s3, e3) = fetch_range_to_mkv(&src_str, &p3, 1_400, 4_300, &cancel, |_| {}).unwrap();
    let o3 = reconcile_and_rebuild_segments(
        &mut video,
        &segments_dir,
        &src_str,
        s3,
        e3,
        &p3,
        Some(&id1),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert!(o3.currently_open_was_absorbed);
    assert_eq!(o3.absorbed_segment_ids.len(), 2);
    assert_eq!(video.segments.len(), 1);
    assert_eq!(video.segments[0].start_ms, 0);
    assert!(video.segments[0].end_ms >= 5_800);
    assert!(!segments_dir.join(&o1.segment.file_name).exists());
    assert!(!segments_dir.join(&o2.segment.file_name).exists());
}

fn assert_segment_timestamps_rebased(path: &Path, expected_duration_ms: u64) {
    let mut ictx = ffmpeg::format::input(path).unwrap();
    let time_bases: Vec<ffmpeg::Rational> = ictx.streams().map(|s| s.time_base()).collect();
    let mut first_pts_ms: Vec<Option<i64>> = vec![None; time_bases.len()];
    let mut last_pts_ms: Vec<i64> = vec![0; time_bases.len()];

    for item in ictx.packets() {
        let (_, pkt) = item.unwrap();
        let idx = pkt.stream();
        if let Some(pts) = pkt.pts() {
            let ms = pts.rescale(time_bases[idx], ffmpeg::Rational(1, 1000));
            first_pts_ms[idx].get_or_insert(ms);
            last_pts_ms[idx] = last_pts_ms[idx].max(ms);
        }
    }

    assert_eq!(
        first_pts_ms[0],
        Some(0),
        "video stream first PTS should be rebased to 0ms in {}",
        path.display()
    );
    for (idx, first) in first_pts_ms.iter().enumerate().skip(1) {
        let ms = first.expect("audio stream should contain packets");
        assert!(
            (0..=50).contains(&ms),
            "audio stream {idx} first PTS {ms}ms should start near 0ms"
        );
        assert!(
            (last_pts_ms[idx] as u64).abs_diff(expected_duration_ms) <= 150,
            "audio stream {idx} last PTS {}ms should end near {}ms",
            last_pts_ms[idx],
            expected_duration_ms
        );
    }
    assert!(
        (last_pts_ms[0] as u64).abs_diff(expected_duration_ms) <= 150,
        "video last PTS {}ms should end near {}ms",
        last_pts_ms[0],
        expected_duration_ms
    );
}

#[test]
fn probe_and_chunk_bframe_keeps_local_zero_aligned() {
    let tmp = tempfile::TempDir::new().unwrap();
    // Use MP4 container for the B-frame source so `ctts`/`stts` preserve distinct `PTS > DTS`
    // across `ictx.seek`, exercising negative-DTS anchoring when remuxing into `.mkv`.
    let src_path = tmp.path().join("bframes.mp4");
    generate_synthetic_media_with(&src_path, "mp4", "mpeg4", 2).unwrap();
    let src_str = src_path.to_string_lossy().into_owned();

    // Seek to 2000ms just as `fetch_range_to_mkv` does and record the keyframe's PTS and DTS.
    let mut seek_ctx = ffmpeg::format::input(&src_path).unwrap();
    let src_tbs: Vec<ffmpeg::Rational> = seek_ctx.streams().map(|s| s.time_base()).collect();
    seek_ctx.seek(2_000_000, ..=2_000_000).unwrap();
    let mut target_kf_pts_ms = None;
    let mut target_kf_dts_ms = None;
    for item in seek_ctx.packets() {
        let (_, pkt) = item.unwrap();
        if pkt.stream() == 0 && pkt.is_key() {
            let tb = src_tbs[0];
            let p_ms = pkt.pts().unwrap().rescale(tb, ffmpeg::Rational(1, 1000)) as u64;
            let d_ms = pkt.dts().unwrap().rescale(tb, ffmpeg::Rational(1, 1000)) as u64;
            target_kf_pts_ms = Some(p_ms);
            target_kf_dts_ms = Some(d_ms);
            break;
        }
    }
    let src_kf_pts = target_kf_pts_ms.expect("expected keyframe after seek");
    let src_kf_dts = target_kf_dts_ms.expect("expected keyframe DTS after seek");
    assert!(
        src_kf_pts > src_kf_dts,
        "expected keyframe PTS ({src_kf_pts}ms) > DTS ({src_kf_dts}ms) after seek in B-frame MP4"
    );

    let out_path = tmp.path().join("bframe_seg.mkv");
    let cancel = CancellationToken::new();
    let (actual_start_ms, actual_end_ms) =
        fetch_range_to_mkv(&src_str, &out_path, 2_000, 4_000, &cancel, |_| {}).unwrap();
    assert_eq!(
        actual_start_ms,
        src_kf_dts,
        "actual_start_ms should anchor to min(dts, pts) so Matroska does not shift"
    );
    assert!(actual_end_ms >= 4_000);

    // Inspect rebased packet timestamps in the output segment:
    // - No negative DTS/PTS
    // - First video packet DTS == 0ms (zero Matroska avoid_negative_ts shift)
    // - local_to_global_ms(actual_start_ms, first_video_pts_ms) == src_kf_pts
    let mut seg_ctx = ffmpeg::format::input(&out_path).unwrap();
    let seg_tbs: Vec<ffmpeg::Rational> = seg_ctx.streams().map(|s| s.time_base()).collect();
    let mut first_v_pts: Option<i64> = None;
    let mut first_v_dts: Option<i64> = None;
    let mut first_a_pts: Option<i64> = None;
    for item in seg_ctx.packets() {
        let (_, pkt) = item.unwrap();
        let idx = pkt.stream();
        let tb = seg_tbs[idx];
        let pts_ms = pkt.pts().map(|p| p.rescale(tb, ffmpeg::Rational(1, 1000)));
        let dts_ms = pkt.dts().map(|d| d.rescale(tb, ffmpeg::Rational(1, 1000)));
        if let Some(p) = pts_ms {
            assert!(p >= 0, "negative PTS {p}ms on stream {idx}");
        }
        if let Some(d) = dts_ms {
            assert!(d >= 0, "negative DTS {d}ms on stream {idx}");
        }
        if idx == 0 && first_v_pts.is_none() {
            first_v_pts = pts_ms;
            first_v_dts = dts_ms;
        } else if idx == 1 && first_a_pts.is_none() {
            first_a_pts = pts_ms;
        }
    }

    assert_eq!(first_v_dts, Some(0), "first video DTS should be 0ms");
    let v_pts = first_v_pts.expect("video PTS present") as u64;
    assert_eq!(
        local_to_global_ms(actual_start_ms, v_pts),
        src_kf_pts,
        "rebased local video PTS must map back to exact original keyframe global PTS without shift"
    );
    let a_pts = first_a_pts.expect("audio PTS present");
    assert!(
        (0..=50).contains(&a_pts),
        "first audio PTS {a_pts}ms should start near local 0ms without avoid_negative_ts offset"
    );
}

#[test]
fn probe_and_chunk_reconcile_avoids_locked_open_file_collision() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();
    let src_str = src_path.to_string_lossy().into_owned();

    let segments_dir = tmp.path().join("segments");
    std::fs::create_dir_all(&segments_dir).unwrap();
    let cancel = CancellationToken::new();

    // Create two segments [3000, 4000] and [4000, 5000], with the open segment artificially
    // stored at the canonical merged filename `file_0_3000_6000.mkv` (simulating path collision
    // when an open file handle is still held by the player).
    let s_a_path = segments_dir.join("file_0_3000_6000.mkv");
    let (sa, ea) = fetch_range_to_mkv(&src_str, &s_a_path, 3_000, 4_000, &cancel, |_| {}).unwrap();
    let s_b_path = segments_dir.join("file_0_4000_5000.mkv");
    let (sb, eb) = fetch_range_to_mkv(&src_str, &s_b_path, 4_000, 5_000, &cancel, |_| {}).unwrap();

    let mut video = VideoFileState {
        file_id: 0,
        relative_path: PathBuf::from("synthetic.mkv"),
        size_bytes: 0,
        probe: None,
        selected_subtitle_file_id: None,
        selected_embedded_subtitle_index: None,
        is_fully_downloaded: false,
        segments: vec![
            torrnreel::model::SegmentRecord {
                id: "open-seg".into(),
                start_ms: sa,
                end_ms: ea,
                file_name: "file_0_3000_6000.mkv".into(),
            },
            torrnreel::model::SegmentRecord {
                id: "other-seg".into(),
                start_ms: sb,
                end_ms: eb,
                file_name: "file_0_4000_5000.mkv".into(),
            },
        ],
        clips: vec![],
    };

    // Keep open file handle (without FILE_SHARE_DELETE on Windows) to simulate player reading `open-seg`
    #[cfg(windows)]
    let open_handle = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&s_a_path)
            .unwrap()
    };
    #[cfg(not(windows))]
    let open_handle = std::fs::File::open(&s_a_path).unwrap();

    // Expand right to [5000, 6000], triggering merge of [3000, 6000] whose canonical name
    // `file_0_3000_6000.mkv` collides with the locked `open-seg` path.
    let new_raw = segments_dir.join("raw_tail.mkv");
    let (sn, en) = fetch_range_to_mkv(&src_str, &new_raw, 5_000, 6_000, &cancel, |_| {}).unwrap();
    let outcome = reconcile_and_rebuild_segments(
        &mut video,
        &segments_dir,
        &src_str,
        sn,
        en,
        &new_raw,
        Some("open-seg"),
        &cancel,
        |_| {},
    )
    .unwrap();

    assert!(outcome.currently_open_was_absorbed);
    assert_eq!(video.segments.len(), 1);
    assert_ne!(outcome.segment.file_name, "file_0_3000_6000.mkv");
    assert!(segments_dir.join(&outcome.segment.file_name).exists());
    #[cfg(windows)]
    assert!(
        outcome.pending_deletes.contains(&s_a_path),
        "locked open file should be queued in pending_deletes: {:?}",
        outcome.pending_deletes
    );
    drop(open_handle);
}

#[test]
fn probe_and_chunk_reconcile_eof_collapse_reuses_open_segment() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();
    let src_str = src_path.to_string_lossy().into_owned();

    let segments_dir = tmp.path().join("segments");
    std::fs::create_dir_all(&segments_dir).unwrap();
    let cancel = CancellationToken::new();

    // Existing open segment covers [4000, 6000] (at EOF).
    let open_path = segments_dir.join("file_0_4000_6000.mkv");
    let (sa, ea) = fetch_range_to_mkv(&src_str, &open_path, 4_000, 6_000, &cancel, |_| {}).unwrap();
    let mut video = VideoFileState {
        file_id: 0,
        relative_path: PathBuf::from("synthetic.mkv"),
        size_bytes: 0,
        probe: None,
        selected_subtitle_file_id: None,
        selected_embedded_subtitle_index: None,
        is_fully_downloaded: false,
        segments: vec![torrnreel::model::SegmentRecord {
            id: "eof-open".into(),
            start_ms: sa,
            end_ms: ea,
            file_name: "file_0_4000_6000.mkv".into(),
        }],
        clips: vec![],
    };

    #[cfg(windows)]
    let open_handle = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&open_path)
            .unwrap()
    };
    #[cfg(not(windows))]
    let open_handle = std::fs::File::open(&open_path).unwrap();

    // Simulate caller requesting past EOF [5500, 10000] whose fetch clamps at 6000 (`(5000, 6000)`),
    // and then reconcile re-fetching [4000, 10000] which collapses back to `[4000, 6000]`.
    let raw_tail = segments_dir.join("raw_eof.mkv");
    let (rs, _) = fetch_range_to_mkv(&src_str, &raw_tail, 5_500, 10_000, &cancel, |_| {}).unwrap();
    let outcome = reconcile_and_rebuild_segments(
        &mut video,
        &segments_dir,
        &src_str,
        rs,
        10_000,
        &raw_tail,
        Some("eof-open"),
        &cancel,
        |_| {},
    )
    .unwrap();

    assert!(!outcome.currently_open_was_absorbed);
    assert_eq!(outcome.segment.id, "eof-open");
    assert_eq!(outcome.segment.file_name, "file_0_4000_6000.mkv");
    assert!(outcome.pending_deletes.is_empty());
    assert!(!raw_tail.exists());
    assert_eq!(video.segments.len(), 1);
    drop(open_handle);
}

fn collect_until<F>(
    player: &MediaPlayerHandle,
    timeout: Duration,
    mut pred: F,
) -> (Vec<PlayerEvent>, bool)
where
    F: FnMut(&PlayerEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    let mut events = Vec::new();
    while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
        if rem.is_zero() {
            break;
        }
        match player.recv_timeout(rem.min(Duration::from_millis(50))) {
            Ok(ev) => {
                let matched = pred(&ev);
                events.push(ev);
                if matched {
                    return (events, true);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    (events, false)
}

#[test]
fn player_load_segment_emits_rgba_frame_and_maps_global_ms() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();

    let repaints = Arc::new(AtomicUsize::new(0));
    let repaints_cb = repaints.clone();
    let mut player = MediaPlayerHandle::spawn(Arc::new(move || {
        repaints_cb.fetch_add(1, Ordering::Relaxed);
    }));

    player
        .send(PlayerCommand::LoadSegment {
            path: src_path.clone(),
            segment_start_ms: 0,
            fps: f64::from(FPS),
            initial_global_ms: None,
            auto_play: false,
        })
        .unwrap();

    let (events, found) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::FrameReady { .. })
    });
    assert!(found, "expected FrameReady after LoadSegment, got {events:?}");
    assert!(
        !events.iter().any(|e| matches!(e, PlayerEvent::Error(_))),
        "unexpected error event: {events:?}"
    );
    assert!(repaints.load(Ordering::Relaxed) >= 1, "expected repaint callback");

    let frame = events
        .iter()
        .find_map(|e| match e {
            PlayerEvent::FrameReady {
                rgba,
                width,
                height,
                global_ms,
            } => Some((rgba, *width, *height, *global_ms)),
            _ => None,
        })
        .unwrap();
    assert_eq!(frame.1, WIDTH);
    assert_eq!(frame.2, HEIGHT);
    assert_eq!(frame.0.len(), (WIDTH * HEIGHT * 4) as usize);
    assert!(frame.3 <= 50, "expected global_ms near 0, got {}", frame.3);

    // Also test non-zero segment_start_ms with initial_global_ms seek
    let seg_path = tmp.path().join("seg_2000_4000.mkv");
    let cancel = CancellationToken::new();
    let (seg_start_ms, _) = fetch_range_to_mkv(
        &src_path.to_string_lossy(),
        &seg_path,
        2_000,
        4_000,
        &cancel,
        |_| {},
    )
    .unwrap();

    let target_global = seg_start_ms + 500;
    player
        .send(PlayerCommand::LoadSegment {
            path: seg_path,
            segment_start_ms: seg_start_ms,
            fps: f64::from(FPS),
            initial_global_ms: Some(target_global),
            auto_play: false,
        })
        .unwrap();

    let (events2, found2) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::FrameReady { .. })
    });
    assert!(found2, "expected FrameReady for offset segment, got {events2:?}");
    let landed = events2
        .iter()
        .find_map(|e| match e {
            PlayerEvent::FrameReady {
                width,
                height,
                global_ms,
                ..
            } => Some((*width, *height, *global_ms)),
            _ => None,
        })
        .unwrap();
    assert_eq!(landed.0, WIDTH);
    assert_eq!(landed.1, HEIGHT);
    assert!(
        landed.2.abs_diff(target_global) <= 60,
        "expected global_ms near {target_global}, got {}",
        landed.2
    );

    player.send(PlayerCommand::Shutdown).unwrap();
    player.shutdown();
}

#[test]
fn player_step_frame_forward_and_backward() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();

    let mut player = MediaPlayerHandle::spawn(Arc::new(|| {}));
    player
        .send(PlayerCommand::LoadSegment {
            path: src_path,
            segment_start_ms: 0,
            fps: f64::from(FPS),
            initial_global_ms: None,
            auto_play: false,
        })
        .unwrap();
    let (_, loaded) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::FrameReady { .. })
    });
    assert!(loaded, "initial LoadSegment did not emit FrameReady");

    // Step +1 frame from 1000ms -> ~1040ms (+/- 20ms at 25fps)
    player
        .send(PlayerCommand::StepFrame {
            target_ms: 1_000,
            delta_frames: 1,
        })
        .unwrap();
    let (fwd_events, fwd_done) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::StepFrameResult { .. })
    });
    assert!(fwd_done, "missing StepFrameResult for +1: {fwd_events:?}");
    assert!(
        !fwd_events.iter().any(|e| matches!(e, PlayerEvent::Error(_))),
        "unexpected error on forward step: {fwd_events:?}"
    );
    let (fwd_target, fwd_landed) = fwd_events
        .iter()
        .find_map(|e| match e {
            PlayerEvent::StepFrameResult {
                target_ms,
                landed_ms,
            } => Some((*target_ms, *landed_ms)),
            _ => None,
        })
        .unwrap();
    assert_eq!(fwd_target, 1_000);
    assert!(
        (1_020..=1_060).contains(&fwd_landed),
        "expected forward step near 1040ms (+/- 20ms), got {fwd_landed}ms"
    );
    let fwd_rgba = fwd_events
        .iter()
        .find_map(|e| match e {
            PlayerEvent::FrameReady {
                rgba,
                width,
                height,
                global_ms,
            } => Some((rgba.clone(), *width, *height, *global_ms)),
            _ => None,
        })
        .expect("expected FrameReady for forward step");
    assert_eq!(fwd_rgba.1, WIDTH);
    assert_eq!(fwd_rgba.2, HEIGHT);
    assert_eq!(fwd_rgba.0.len(), (WIDTH * HEIGHT * 4) as usize);
    assert_eq!(fwd_rgba.3, fwd_landed);

    // Step -1 frame from 1000ms -> ~960ms (+/- 20ms at 25fps)
    player
        .send(PlayerCommand::StepFrame {
            target_ms: 1_000,
            delta_frames: -1,
        })
        .unwrap();
    let (bwd_events, bwd_done) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::StepFrameResult { .. })
    });
    assert!(bwd_done, "missing StepFrameResult for -1: {bwd_events:?}");
    assert!(
        !bwd_events.iter().any(|e| matches!(e, PlayerEvent::Error(_))),
        "unexpected error on backward step: {bwd_events:?}"
    );
    let (bwd_target, bwd_landed) = bwd_events
        .iter()
        .find_map(|e| match e {
            PlayerEvent::StepFrameResult {
                target_ms,
                landed_ms,
            } => Some((*target_ms, *landed_ms)),
            _ => None,
        })
        .unwrap();
    assert_eq!(bwd_target, 1_000);
    assert!(
        (940..=980).contains(&bwd_landed),
        "expected backward step near 960ms (+/- 20ms), got {bwd_landed}ms"
    );
    let bwd_rgba = bwd_events
        .iter()
        .find_map(|e| match e {
            PlayerEvent::FrameReady {
                rgba,
                width,
                height,
                global_ms,
            } => Some((rgba.clone(), *width, *height, *global_ms)),
            _ => None,
        })
        .expect("expected FrameReady for backward step");
    assert_eq!(bwd_rgba.1, WIDTH);
    assert_eq!(bwd_rgba.2, HEIGHT);
    assert_eq!(bwd_rgba.3, bwd_landed);
    assert_ne!(
        fwd_rgba.0, bwd_rgba.0,
        "forward and backward stepped frames should have distinct pixel contents"
    );

    player.shutdown();
}

#[test]
fn player_audio_track_switching_and_playback_without_errors() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();

    let mut player = MediaPlayerHandle::spawn(Arc::new(|| {}));
    player
        .send(PlayerCommand::LoadSegment {
            path: src_path,
            segment_start_ms: 0,
            fps: f64::from(FPS),
            initial_global_ms: None,
            auto_play: true,
        })
        .unwrap();

    let (init_events, started) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::FrameReady { .. })
    });
    assert!(started, "expected initial frame: {init_events:?}");
    assert!(
        !init_events.iter().any(|e| matches!(e, PlayerEvent::Error(_))),
        "unexpected error on LoadSegment(auto_play=true): {init_events:?}"
    );

    // Switch between 0-based audio track ordinals 0, 1, and out-of-range fallback 99 while playing
    player.send(PlayerCommand::SetAudioTrack(0)).unwrap();
    std::thread::sleep(Duration::from_millis(120));
    player.send(PlayerCommand::SetAudioTrack(1)).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    player.send(PlayerCommand::SetAudioTrack(99)).unwrap();
    std::thread::sleep(Duration::from_millis(120));
    player.send(PlayerCommand::SetVolume(0.0)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    player.send(PlayerCommand::SetVolume(0.8)).unwrap();
    std::thread::sleep(Duration::from_millis(100));

    player.send(PlayerCommand::Pause).unwrap();
    let (play_events, paused) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::PlaybackStateChanged { playing: false })
    });
    assert!(paused, "expected PlaybackStateChanged(playing: false): {play_events:?}");

    let all_events: Vec<PlayerEvent> = init_events.into_iter().chain(play_events).collect();
    assert!(
        !all_events.iter().any(|e| matches!(e, PlayerEvent::Error(_))),
        "unexpected PlayerEvent::Error during track switch / playback: {all_events:?}"
    );
    let progressed = all_events.iter().any(|e| match e {
        PlayerEvent::FrameReady { global_ms, .. } => *global_ms > 40,
        PlayerEvent::PositionUpdated(ms) => *ms > 40,
        _ => false,
    });
    assert!(
        progressed,
        "expected playback position/frames to advance during playback: {all_events:?}"
    );

    player.shutdown();
}

#[test]
fn player_seek_global_step_offset_segment_and_play_resume() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();

    let seg_path = tmp.path().join("offset_seg.mkv");
    let cancel = CancellationToken::new();
    let (seg_start_ms, _) = fetch_range_to_mkv(
        &src_path.to_string_lossy(),
        &seg_path,
        2_000,
        5_000,
        &cancel,
        |_| {},
    )
    .unwrap();

    let mut player = MediaPlayerHandle::spawn(Arc::new(|| {}));
    player
        .send(PlayerCommand::LoadSegment {
            path: seg_path,
            segment_start_ms: seg_start_ms,
            fps: f64::from(FPS),
            initial_global_ms: None,
            auto_play: false,
        })
        .unwrap();
    let (_, loaded) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::FrameReady { .. })
    });
    assert!(loaded);

    let seek_target = seg_start_ms + 1_200;
    player.send(PlayerCommand::SeekGlobal(seek_target)).unwrap();
    let (seek_events, seeked) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::FrameReady { .. })
    });
    assert!(seeked, "expected FrameReady after SeekGlobal: {seek_events:?}");
    let seek_landed = seek_events
        .iter()
        .find_map(|e| match e {
            PlayerEvent::FrameReady { global_ms, .. } => Some(*global_ms),
            _ => None,
        })
        .unwrap();
    assert!(
        seek_landed.abs_diff(seek_target) <= 60,
        "expected SeekGlobal near {seek_target}, got {seek_landed}"
    );

    let step_anchor = seg_start_ms + 1_000;
    player
        .send(PlayerCommand::StepFrame {
            target_ms: step_anchor,
            delta_frames: -1,
        })
        .unwrap();
    let (step_events, stepped) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::StepFrameResult { .. })
    });
    assert!(stepped, "expected StepFrameResult on offset segment: {step_events:?}");
    let step_landed = step_events
        .iter()
        .find_map(|e| match e {
            PlayerEvent::StepFrameResult { landed_ms, .. } => Some(*landed_ms),
            _ => None,
        })
        .unwrap();
    let expected_back = step_anchor - 40;
    assert!(
        step_landed.abs_diff(expected_back) <= 20,
        "expected offset segment -1 step near {expected_back}, got {step_landed}"
    );

    // Resuming Play after StepFrame should advance cleanly from stepped position
    player.send(PlayerCommand::Play).unwrap();
    std::thread::sleep(Duration::from_millis(250));
    player.send(PlayerCommand::Pause).unwrap();
    let (resume_events, paused) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::PlaybackStateChanged { playing: false })
    });
    assert!(paused);
    assert!(!resume_events
        .iter()
        .any(|e| matches!(e, PlayerEvent::Error(_))));
    let advanced_after_resume = resume_events.iter().any(|e| match e {
        PlayerEvent::FrameReady { global_ms, .. } => *global_ms > step_landed + 40,
        PlayerEvent::PositionUpdated(ms) => *ms > step_landed + 40,
        _ => false,
    });
    assert!(
        advanced_after_resume,
        "expected Play after StepFrame to advance past {step_landed}: {resume_events:?}"
    );

    player.shutdown();
}

#[test]
fn player_handles_video_only_file_and_error_recovery() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();

    // Strip audio tracks into a video-only .mkv container
    let video_only_path = tmp.path().join("video_only.mkv");
    {
        let mut ictx = ffmpeg::format::input(&src_path).unwrap();
        let mut octx = ffmpeg::format::output_as(&video_only_path, "matroska").unwrap();
        let v_stream = ictx.streams().best(ffmpeg::media::Type::Video).unwrap();
        let v_idx = v_stream.index();
        let in_tb = v_stream.time_base();
        {
            let mut out_s = octx.add_stream(None::<ffmpeg::Codec>).unwrap();
            out_s.set_parameters(v_stream.parameters());
            unsafe {
                (*out_s.parameters_mut().as_mut_ptr()).codec_tag = 0;
            }
            out_s.set_rate(v_stream.rate());
            out_s.set_avg_frame_rate(v_stream.avg_frame_rate());
        }
        octx.write_header().unwrap();
        let out_tb = octx.stream(0).unwrap().time_base();
        for item in ictx.packets() {
            let (_, mut pkt) = item.unwrap();
            if pkt.stream() == v_idx {
                pkt.set_stream(0);
                pkt.rescale_ts(in_tb, out_tb);
                pkt.set_position(-1);
                pkt.write_interleaved(&mut octx).unwrap();
            }
        }
        octx.write_trailer().unwrap();
    }

    let mut player = MediaPlayerHandle::spawn(Arc::new(|| {}));
    player
        .send(PlayerCommand::LoadSegment {
            path: tmp.path().join("does_not_exist.mkv"),
            segment_start_ms: 0,
            fps: f64::from(FPS),
            initial_global_ms: None,
            auto_play: false,
        })
        .unwrap();
    let (err_events, got_err) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::Error(_))
    });
    assert!(got_err, "expected Error on missing segment: {err_events:?}");

    // Worker stays healthy and loads video-only file next
    player
        .send(PlayerCommand::LoadSegment {
            path: video_only_path,
            segment_start_ms: 0,
            fps: f64::from(FPS),
            initial_global_ms: None,
            auto_play: true,
        })
        .unwrap();
    let (init_events, got_frame) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::FrameReady { .. })
    });
    assert!(got_frame, "expected FrameReady on video-only mkv: {init_events:?}");
    std::thread::sleep(Duration::from_millis(250));
    player.send(PlayerCommand::Pause).unwrap();
    let (play_events, paused) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::PlaybackStateChanged { playing: false })
    });
    assert!(paused);
    let all: Vec<PlayerEvent> = init_events.into_iter().chain(play_events).collect();
    assert!(!all.iter().any(|e| matches!(e, PlayerEvent::Error(_))));
    assert!(
        all.iter().any(|e| match e {
            PlayerEvent::FrameReady { global_ms, .. } => *global_ms > 80,
            PlayerEvent::PositionUpdated(ms) => *ms > 80,
            _ => false,
        }),
        "expected clock-only playback to advance on video-only file: {all:?}"
    );

    player.shutdown();
}

#[test]
fn player_playback_emits_early_sequential_frames_without_startup_skip() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();

    let mut player = MediaPlayerHandle::spawn(Arc::new(|| {}));
    player
        .send(PlayerCommand::LoadSegment {
            path: src_path,
            segment_start_ms: 0,
            fps: f64::from(FPS),
            initial_global_ms: None,
            auto_play: true,
        })
        .unwrap();

    let (init_events, started) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::FrameReady { .. })
    });
    assert!(started, "expected initial frame: {init_events:?}");

    std::thread::sleep(Duration::from_millis(500));
    player.send(PlayerCommand::Pause).unwrap();
    let (play_events, paused) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::PlaybackStateChanged { playing: false })
    });
    assert!(paused);

    let frame_times: Vec<u64> = init_events
        .into_iter()
        .chain(play_events)
        .filter_map(|e| match e {
            PlayerEvent::FrameReady { global_ms, .. } => Some(global_ms),
            _ => None,
        })
        .collect();

    let early_frames: Vec<u64> = frame_times
        .iter()
        .copied()
        .filter(|&ms| (1..=300).contains(&ms))
        .collect();
    assert!(
        early_frames.len() >= 4,
        "expected sequential early frames inside 1..=300ms (no ~350ms prebuffer drop), got early={early_frames:?}, all={frame_times:?}"
    );

    player.shutdown();
}

#[test]
fn player_paused_load_then_play_advances_cleanly() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();

    let mut player = MediaPlayerHandle::spawn(Arc::new(|| {}));
    player
        .send(PlayerCommand::LoadSegment {
            path: src_path,
            segment_start_ms: 0,
            fps: f64::from(FPS),
            initial_global_ms: None,
            auto_play: false,
        })
        .unwrap();

    let (init_events, loaded) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::PlaybackStateChanged { playing: false })
    });
    assert!(loaded, "expected LoadSegment to emit paused state: {init_events:?}");
    assert!(
        init_events
            .iter()
            .any(|e| matches!(e, PlayerEvent::FrameReady { .. })),
        "expected initial FrameReady: {init_events:?}"
    );

    player.send(PlayerCommand::Play).unwrap();
    let (start_events, started) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::PlaybackStateChanged { playing: true })
    });
    assert!(started, "expected PlaybackStateChanged(playing: true): {start_events:?}");

    std::thread::sleep(Duration::from_millis(450));
    player.send(PlayerCommand::Pause).unwrap();
    let (play_events, paused) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::PlaybackStateChanged { playing: false })
    });
    assert!(paused);
    let combined: Vec<PlayerEvent> = start_events.into_iter().chain(play_events).collect();
    assert!(!combined.iter().any(|e| matches!(e, PlayerEvent::Error(_))));
    let early: Vec<u64> = combined
        .iter()
        .filter_map(|e| match e {
            PlayerEvent::FrameReady { global_ms, .. } if (1..=350).contains(global_ms) => {
                Some(*global_ms)
            }
            _ => None,
        })
        .collect();
    assert!(
        early.len() >= 3,
        "expected early frames after paused LoadSegment -> Play, got early={early:?}, all={combined:?}"
    );

    player.shutdown();
}

fn mp4_top_level_atoms(path: &Path) -> Vec<String> {
    let bytes = std::fs::read(path).unwrap();
    let mut atoms = Vec::new();
    let mut offset = 0usize;
    while offset + 8 <= bytes.len() {
        let size32 = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as u64;
        let fourcc = String::from_utf8_lossy(&bytes[offset + 4..offset + 8]).into_owned();
        atoms.push(fourcc);
        let box_size = if size32 == 1 {
            if offset + 16 > bytes.len() {
                break;
            }
            u64::from_be_bytes(bytes[offset + 8..offset + 16].try_into().unwrap())
        } else if size32 == 0 {
            (bytes.len() - offset) as u64
        } else {
            size32
        };
        if box_size < 8 {
            break;
        }
        offset = offset.saturating_add(box_size as usize);
    }
    atoms
}

fn measure_exported_audio_hz(mp4_path: &Path) -> f64 {
    let mut ictx = ffmpeg::format::input(mp4_path).unwrap();
    let a_stream = ictx.streams().best(ffmpeg::media::Type::Audio).unwrap();
    let a_idx = a_stream.index();
    let mut a_dec = ffmpeg::codec::context::Context::from_parameters(a_stream.parameters())
        .unwrap()
        .decoder()
        .audio()
        .unwrap();

    let mut swr: Option<ffmpeg::software::resampling::Context> = None;
    let mut mono_samples: Vec<f32> = Vec::new();
    let mut frame = ffmpeg::frame::Audio::empty();

    let mut drain_dec = |dec: &mut ffmpeg::decoder::Audio,
                         swr: &mut Option<ffmpeg::software::resampling::Context>,
                         out: &mut Vec<f32>| {
        while dec.receive_frame(&mut frame).is_ok() {
            if frame.samples() == 0 {
                continue;
            }
            let src_layout = if frame.ch_layout().mask().is_some() {
                frame.ch_layout()
            } else {
                ffmpeg::ChannelLayout::STEREO
            };
            let swr_ctx = swr.get_or_insert_with(|| {
                ffmpeg::software::resampling::Context::get2(
                    frame.format(),
                    src_layout,
                    frame.rate().max(1),
                    ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
                    ffmpeg::ChannelLayout::MONO,
                    SAMPLE_RATE,
                )
                .unwrap()
            });
            let est_out = ((frame.samples() as u64 * u64::from(SAMPLE_RATE))
                / u64::from(frame.rate().max(1)))
            .saturating_add(128) as usize;
            let mut resampled = ffmpeg::frame::Audio::new(
                ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
                est_out,
                ffmpeg::ChannelLayoutMask::MONO,
            );
            resampled.set_rate(SAMPLE_RATE);
            swr_ctx.run(&frame, &mut resampled).unwrap();
            let n = resampled.samples();
            if n > 0 {
                out.extend_from_slice(&resampled.plane::<f32>(0)[..n]);
            }
        }
    };

    for item in ictx.packets() {
        let (_, pkt) = item.unwrap();
        if pkt.stream() == a_idx && a_dec.send_packet(&pkt).is_ok() {
            drain_dec(&mut a_dec, &mut swr, &mut mono_samples);
        }
    }
    let _ = a_dec.send_eof();
    drain_dec(&mut a_dec, &mut swr, &mut mono_samples);

    let skip = (SAMPLE_RATE as usize) / 10;
    let window = &mono_samples[skip.min(mono_samples.len())..];
    let crossings = window
        .windows(2)
        .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
        .count();
    let secs = window.len() as f64 / f64::from(SAMPLE_RATE);
    crossings as f64 / secs
}

#[test]
fn export_clip_selects_audio_tracks_and_writes_faststart_mp4() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();

    for (audio_ordinal, expected_hz_range, out_name) in [
        (0usize, 390.0..=490.0, "clip_track0.mp4"),
        (1usize, 820.0..=940.0, "clip_track1.mp4"),
    ] {
        let out_path = tmp.path().join(out_name);
        let mut progress = Vec::new();
        let produced = export_clip(
            ExportRequest {
                source_path: src_path.clone(),
                segment_start_ms: 0,
                clip_start_ms: 1_200,
                clip_end_ms: 3_700,
                audio_stream_index: audio_ordinal,
                output_path: out_path.clone(),
            },
            |p| progress.push(p),
        )
        .unwrap();

        assert_eq!(produced, out_path);
        assert!(out_path.exists(), "exported MP4 missing for ordinal {audio_ordinal}");
        assert_eq!(progress.last().copied(), Some(1.0));
        assert!(progress.windows(2).all(|w| w[0] <= w[1] && w[1] <= 1.0));

        let probe = probe_video(&out_path.to_string_lossy()).unwrap();
        assert_eq!(probe.width, WIDTH);
        assert_eq!(probe.height, HEIGHT);
        assert_eq!(
            probe.audio_tracks.len(),
            1,
            "expected exactly 1 audio track in exported mp4"
        );
        assert_eq!(probe.audio_tracks[0].codec, "aac");
        assert!(
            probe.duration_ms.abs_diff(2_500) <= 150,
            "expected exported duration 2500ms +/- 150ms, got {}ms",
            probe.duration_ms
        );

        let ictx = ffmpeg::format::input(&out_path).unwrap();
        let v_stream = ictx.streams().best(ffmpeg::media::Type::Video).unwrap();
        assert_eq!(v_stream.parameters().id(), ffmpeg::codec::Id::H264);

        let atoms = mp4_top_level_atoms(&out_path);
        let moov_pos = atoms.iter().position(|a| a == "moov").expect("missing moov atom");
        let mdat_pos = atoms.iter().position(|a| a == "mdat").expect("missing mdat atom");
        assert!(
            moov_pos < mdat_pos,
            "expected movflags=+faststart (moov before mdat), atoms={atoms:?}"
        );

        let measured_hz = measure_exported_audio_hz(&out_path);
        assert!(
            expected_hz_range.contains(&measured_hz),
            "ordinal {audio_ordinal}: expected audio ~{expected_hz_range:?} Hz, measured {measured_hz:.1} Hz"
        );
    }

    for entry in std::fs::read_dir(tmp.path()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp.mp4"), "leftover tmp file: {name}");
    }
}

#[test]
fn export_clip_from_offset_segment_and_cleanup_on_failure() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src_path = tmp.path().join("synthetic.mkv");
    generate_synthetic_mkv(&src_path).unwrap();

    let seg_path = tmp.path().join("seg_offset.mkv");
    let cancel = CancellationToken::new();
    let (seg_start_ms, _) = fetch_range_to_mkv(
        &src_path.to_string_lossy(),
        &seg_path,
        2_000,
        5_500,
        &cancel,
        |_| {},
    )
    .unwrap();
    assert!(seg_start_ms > 0, "expected non-zero segment_start_ms, got {seg_start_ms}");

    let out_dir = tmp.path().join("exports");
    let clip_path = out_dir.join("offset_clip.mp4");
    let clip_start = seg_start_ms + 400;
    let clip_end = seg_start_ms + 2_200;
    export_clip(
        ExportRequest {
            source_path: seg_path.clone(),
            segment_start_ms: seg_start_ms,
            clip_start_ms: clip_start,
            clip_end_ms: clip_end,
            audio_stream_index: 1,
            output_path: clip_path.clone(),
        },
        |_| {},
    )
    .unwrap();

    let probe = probe_video(&clip_path.to_string_lossy()).unwrap();
    assert_eq!(probe.audio_tracks.len(), 1);
    assert_eq!(probe.audio_tracks[0].codec, "aac");
    assert!(
        probe.duration_ms.abs_diff(1_800) <= 150,
        "expected 1800ms +/- 150ms, got {}ms",
        probe.duration_ms
    );
    let measured_hz = measure_exported_audio_hz(&clip_path);
    assert!(
        (820.0..=940.0).contains(&measured_hz),
        "expected ~880Hz on ordinal 1 from offset segment, measured {measured_hz:.1} Hz"
    );

    // Invalid range & missing source must fail without leaving .tmp.mp4 files
    let bad_out = out_dir.join("should_fail.mp4");
    assert!(
        export_clip(
            ExportRequest {
                source_path: seg_path.clone(),
                segment_start_ms: seg_start_ms,
                clip_start_ms: clip_end,
                clip_end_ms: clip_start,
                audio_stream_index: 0,
                output_path: bad_out.clone(),
            },
            |_| {},
        )
        .is_err()
    );
    assert!(
        export_clip(
            ExportRequest {
                source_path: seg_path,
                segment_start_ms: seg_start_ms,
                clip_start_ms: seg_start_ms.saturating_sub(100),
                clip_end_ms: clip_end,
                audio_stream_index: 0,
                output_path: bad_out.clone(),
            },
            |_| {},
        )
        .is_err()
    );
    assert!(
        export_clip(
            ExportRequest {
                source_path: tmp.path().join("missing.mkv"),
                segment_start_ms: 0,
                clip_start_ms: 0,
                clip_end_ms: 1_000,
                audio_stream_index: 0,
                output_path: bad_out.clone(),
            },
            |_| {},
        )
        .is_err()
    );
    assert!(!bad_out.exists());

    for entry in std::fs::read_dir(&out_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp.mp4"), "leftover tmp file: {name}");
    }
}

#[test]
fn probe_and_remux_preserve_and_extract_embedded_subtitles() {
    torrnreel::init_media().unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let base_path = tmp.path().join("base.mkv");
    generate_synthetic_mkv(&base_path).unwrap();

    // Mux a copy containing two raw UTF-8 (S_TEXT/UTF8 / SUBRIP) subtitle tracks alongside
    // the video and two audio streams to verify probing, segment copy, and cue extraction.
    let src_path = tmp.path().join("with_subs.mkv");
    {
        let mut ictx = ffmpeg::format::input(&base_path).unwrap();
        let mut octx = ffmpeg::format::output_as(&src_path, "matroska").unwrap();

        let mut stream_tbs = Vec::new();
        for in_s in ictx.streams() {
            stream_tbs.push(in_s.time_base());
            let mut out_s = octx.add_stream(None::<ffmpeg::Codec>).unwrap();
            out_s.set_parameters(in_s.parameters());
            unsafe {
                (*out_s.parameters_mut().as_mut_ptr()).codec_tag = 0;
            }
            for (k, v) in in_s.metadata().iter() {
                out_s.metadata_mut().set(k, v);
            }
        }

        let mut add_sub_stream = |lang: &str, title: &str| -> usize {
            let mut sub_s = octx.add_stream(None::<ffmpeg::Codec>).unwrap();
            unsafe {
                let p = sub_s.parameters_mut().as_mut_ptr();
                (*p).codec_type = ffmpeg::media::Type::Subtitle.into();
                (*p).codec_id = ffmpeg::codec::Id::SUBRIP.into();
            }
            sub_s.set_time_base(ffmpeg::Rational(1, 1000));
            sub_s.metadata_mut().set("language", lang);
            sub_s.metadata_mut().set("title", title);
            sub_s.index()
        };
        let sub_rus_idx = add_sub_stream("rus", "Russian Subtitles");
        let sub_eng_idx = add_sub_stream("eng", "English Subtitles");

        octx.write_header().unwrap();
        let out_tbs: Vec<ffmpeg::Rational> = octx.streams().map(|s| s.time_base()).collect();

        for packet_item in ictx.packets() {
            let (stream, mut pkt) = packet_item.unwrap();
            let idx = stream.index();
            pkt.set_stream(idx);
            pkt.rescale_ts(stream_tbs[idx], out_tbs[idx]);
            pkt.write_interleaved(&mut octx).unwrap();
        }

        let write_sub_cue = |octx: &mut ffmpeg::format::context::Output,
                             stream_idx: usize,
                             start_ms: i64,
                             dur_ms: i64,
                             text: &str| {
            let mut pkt = ffmpeg::Packet::copy(text.as_bytes());
            pkt.set_stream(stream_idx);
            pkt.set_pts(Some(start_ms));
            pkt.set_dts(Some(start_ms));
            pkt.set_duration(dur_ms);
            pkt.rescale_ts(ffmpeg::Rational(1, 1000), out_tbs[stream_idx]);
            pkt.write_interleaved(octx).unwrap();
        };

        write_sub_cue(&mut octx, sub_rus_idx, 500, 1_000, "Привет, мир");
        write_sub_cue(&mut octx, sub_rus_idx, 2_200, 1_200, "Вторая реплика");
        write_sub_cue(&mut octx, sub_rus_idx, 3_600, 1_000, "Третья строка");
        write_sub_cue(&mut octx, sub_eng_idx, 2_300, 1_100, "<i>Second line</i>");

        octx.write_trailer().unwrap();
    }

    let src_str = src_path.to_string_lossy().into_owned();
    let probe = probe_video(&src_str).unwrap();
    assert_eq!(probe.audio_tracks.len(), 2, "audio tracks must stay intact");
    assert_eq!(probe.embedded_subtitle_tracks.len(), 2);
    assert_eq!(probe.embedded_subtitle_tracks[0].language.as_deref(), Some("rus"));
    assert_eq!(probe.embedded_subtitle_tracks[0].title.as_deref(), Some("Russian Subtitles"));
    assert_eq!(probe.embedded_subtitle_tracks[1].language.as_deref(), Some("eng"));

    // Extract directly from full file at offset 0.
    let full_rus = extract_embedded_subtitles(&src_path, 0, 0).unwrap();
    assert_eq!(full_rus.len(), 3);
    assert_eq!(full_rus[1].text, "Вторая реплика");
    assert!((2_150..=2_250).contains(&full_rus[1].start_ms));

    // Fetch sub-segment [2000, 5000] and verify embedded subtitle streams are remuxed
    // and extracted with global timestamps shifted by segment_start_ms.
    let seg_path = tmp.path().join("seg_2000_5000.mkv");
    let cancel = CancellationToken::new();
    let (seg_start_ms, _seg_end_ms) =
        fetch_range_to_mkv(&src_str, &seg_path, 2_000, 5_000, &cancel, |_| {}).unwrap();
    assert!(seg_start_ms >= 2_000, "expected segment start >= 2000ms, got {seg_start_ms}");

    let seg_probe = probe_video(&seg_path.to_string_lossy()).unwrap();
    assert_eq!(seg_probe.audio_tracks.len(), 2);
    assert_eq!(seg_probe.embedded_subtitle_tracks.len(), 2);
    assert_eq!(
        seg_probe.embedded_subtitle_tracks[0].language.as_deref(),
        Some("rus")
    );

    let seg_rus = extract_embedded_subtitles(&seg_path, seg_start_ms, 0).unwrap();
    assert!(
        seg_rus.iter().any(|c| c.text == "Вторая реплика" && c.start_ms.abs_diff(2_200) <= 50),
        "expected segment rus cues with global timestamp ~2200ms, got {seg_rus:?}"
    );
    assert!(
        seg_rus.iter().any(|c| c.text == "Третья строка" && c.start_ms.abs_diff(3_600) <= 50),
        "expected segment rus cues with global timestamp ~3600ms, got {seg_rus:?}"
    );

    let seg_eng = extract_embedded_subtitles(&seg_path, seg_start_ms, 1).unwrap();
    assert!(
        seg_eng.iter().any(|c| c.text == "Second line" && c.start_ms.abs_diff(2_300) <= 50),
        "expected stripped eng cue 'Second line' around 2300ms, got {seg_eng:?}"
    );

    // Legacy segment without subtitle streams must report `segment_missing_subtitles`
    // and be replaced when reconciled with a segment carrying subtitles for the exact same span.
    let seg_dir = tmp.path().join("legacy_segs");
    std::fs::create_dir_all(&seg_dir).unwrap();
    let base_str = base_path.to_string_lossy().into_owned();
    let legacy_path = seg_dir.join("file_0_legacy.mkv");
    let (leg_start, leg_end) =
        fetch_range_to_mkv(&base_str, &legacy_path, 2_000, 5_000, &cancel, |_| {}).unwrap();
    assert_eq!((leg_start, leg_end), (seg_start_ms, _seg_end_ms));

    let status_missing = extract_embedded_subtitles_with_status(&legacy_path, leg_start, 0).unwrap();
    assert!(status_missing.segment_missing_subtitles);
    assert!(status_missing.cues.is_empty());

    let mut video = VideoFileState {
        file_id: 0,
        relative_path: PathBuf::from("with_subs.mkv"),
        size_bytes: 0,
        probe: Some(probe),
        selected_subtitle_file_id: None,
        selected_embedded_subtitle_index: Some(0),
        is_fully_downloaded: false,
        segments: vec![torrnreel::model::SegmentRecord {
            id: "legacy-id".into(),
            start_ms: leg_start,
            end_ms: leg_end,
            file_name: "file_0_legacy.mkv".into(),
        }],
        clips: vec![],
    };

    let outcome = reconcile_and_rebuild_segments(
        &mut video,
        &seg_dir,
        &src_str,
        seg_start_ms,
        _seg_end_ms,
        &seg_path,
        Some("legacy-id"),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(video.segments.len(), 1);
    let refreshed_path = seg_dir.join(&outcome.segment.file_name);
    let refreshed = extract_embedded_subtitles_with_status(&refreshed_path, outcome.segment.start_ms, 0).unwrap();
    assert!(!refreshed.segment_missing_subtitles);
    assert!(
        refreshed.cues.iter().any(|c| c.text == "Вторая реплика"),
        "expected legacy segment replacement to carry embedded subtitles, got {:?}",
        refreshed.cues
    );
}

#[test]
fn player_unload_releases_file_handle_so_cache_dir_deletes_cleanly() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cache_dir = tmp.path().join("torrent_cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let seg_path = cache_dir.join("file_0_0_6000.mkv");
    generate_synthetic_mkv(&seg_path).unwrap();

    let mut player = MediaPlayerHandle::spawn(Arc::new(|| {}));
    player
        .send(PlayerCommand::LoadSegment {
            path: seg_path.clone(),
            segment_start_ms: 0,
            fps: f64::from(FPS),
            initial_global_ms: Some(0),
            auto_play: false,
        })
        .unwrap();

    let (events, found) = collect_until(&player, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::FrameReady { .. })
    });
    assert!(found, "player failed to emit initial frame: {events:?}");

    player.send(PlayerCommand::Unload).unwrap();
    // Wait briefly for the player worker thread to drop its open media context.
    let mut deleted = false;
    for _ in 0..20 {
        if std::fs::remove_dir_all(&cache_dir).is_ok() {
            deleted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        deleted && !cache_dir.exists(),
        "expected Unload to release file handle on {}",
        seg_path.display()
    );
    player.shutdown();
}



