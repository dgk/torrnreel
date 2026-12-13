fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" && target_env == "msvc" {
        // Static vcpkg FFmpeg requires these Windows system libraries that
        // ffmpeg-sys-the-third does not emit in its vcpkg branch.
        for lib in [
            "psapi",
            "uuid",
            "oleaut32",
            "shlwapi",
            "gdi32",
            "vfw32",
            "secur32",
            "ncrypt",
            "crypt32",
            "ws2_32",
            "mfuuid",
            "strmiids",
        ] {
            println!("cargo::rustc-link-lib={lib}");
        }
    }
}
