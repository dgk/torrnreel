# torrnreel

**Watch and listen to media from torrents without waiting for the download to finish.**

Traditional torrent workflows force you to juggle a torrent client, wait for files to complete, and then open them in a separate media player. **torrnreel** combines torrent streaming and built-in media playback into a single desktop app—add a torrent, pick a file, and start watching right away.

## Building from Source (Windows)

### Prerequisites

- [Rust](https://rustup.rs/) (stable, `x86_64-pc-windows-msvc`)
- [vcpkg](https://github.com/microsoft/vcpkg) with static FFmpeg (`x64-windows-static-md`)

```powershell
# Install FFmpeg via vcpkg
vcpkg install ffmpeg:x64-windows-static-md

# Set environment variables
$env:VCPKG_ROOT = "C:\vcpkg"
$env:VCPKGRS_DYNAMIC = "0"

# Build release binary
cargo build --release
```

The compiled executable will be at `target\release\torrnreel.exe`.

## Releases & CI

Windows `x86_64` builds are produced via the manual GitHub Actions workflow [`Build Windows EXE (CalVer)`](.github/workflows/build-windows.yml):

- **Versioning**: CalVer (`YYYY.MM.N.N`), where the 4th segment is used for hotfix/patch releases.
- **Artifacts**: Uploads `torrnreel-<version>-windows-x86_64.exe` and publishes a GitHub Release tagged `v<version>`.
