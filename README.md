# torrnreel

A desktop application written in Rust (`eframe` / `egui`) combining BitTorrent (`librqbit`) and media playback (`ffmpeg-the-third`, `rodio`).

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
