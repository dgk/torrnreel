use ffmpeg_the_third as ffmpeg;
use ffmpeg_the_third::rescale::Rescale;
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;
use torrnreel::chunk_cache::{
    ChunkCacheError, fetch_range_to_mkv, is_range_covered, probe_video,
    reconcile_and_rebuild_segments,
};
use torrnreel::model::VideoFileState;

const SAMPLE_RATE: u32 = 48_000;
const WIDTH: u32 = 320;
const HEIGHT: u32 = 240;
const FPS: i32 = 25;
const DURATION_SECS: i32 = 6;

fn generate_synthetic_mkv(path: &Path) -> anyhow::Result<()> {
    torrnreel::init_media()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut octx = ffmpeg::format::output_as(path, "matroska")?;
    let global_header = octx
        .format()
        .flags()
        .contains(ffmpeg::format::Flags::GLOBAL_HEADER);

    // Stream 0: Video (libopenh264, 320x240 @ 25fps, GOP=25 so keyframes occur every 1s)
    let v_codec = ffmpeg::encoder::find_by_name("libopenh264")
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
    v_enc.set_max_b_frames(0);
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

