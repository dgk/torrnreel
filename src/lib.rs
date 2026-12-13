pub mod chunk_cache;
pub mod model;
pub mod project_store;
pub mod subtitle_index;
pub mod torrent_engine;

pub fn init_media() -> Result<(), ffmpeg_the_third::Error> {
    ffmpeg_the_third::init()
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
