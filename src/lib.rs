pub mod app;
pub mod chunk_cache;
pub mod clip_exporter;
pub mod clipboard;
pub mod media_player;
pub mod model;
pub mod project_store;
pub mod subtitle_index;
pub mod torrent_engine;
pub mod ui;

pub fn init_media() -> Result<(), ffmpeg_the_third::Error> {
    static NETWORK_INIT: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    ffmpeg_the_third::init()?;
    let ret = *NETWORK_INIT.get_or_init(|| unsafe { ffmpeg_the_third::ffi::avformat_network_init() });
    if ret < 0 {
        return Err(ffmpeg_the_third::Error::from(ret));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn ffmpeg_initializes_and_has_lgpl_encoders() {
        super::init_media().expect("ffmpeg init should succeed");
        let has_openh264 = ffmpeg_the_third::codec::encoder::find_by_name("libopenh264").is_some();
        let has_mf = ffmpeg_the_third::codec::encoder::find_by_name("h264_mf").is_some();
        let has_vt = ffmpeg_the_third::codec::encoder::find_by_name("h264_videotoolbox").is_some();
        assert!(
            has_openh264 || has_mf || has_vt,
            "at least one LGPL H.264 encoder must be linked"
        );
    }
}
