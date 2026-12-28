# ClipChopper RS

**English** · [Русский](README.ru.md) · [Download for Windows x64](https://github.com/IKitKatt/clip-chopper-rs/releases)

Trim a video in a few keystrokes. Open a file, mark the start and end with **I** and **O**, then press **Ctrl+S**. ClipChopper copies streams without quality loss when the format and cut points allow it. Cropping or changing video settings requires re-encoding.

This is a preview of the Rust port of [Clip Chopper](https://github.com/StableForge/clip-chopper), originally built with C# and WinUI 3 by Valery Kirichenko and Vasily Vasilyev.

## Installation

Choose one download from [Releases](https://github.com/IKitKatt/clip-chopper-rs/releases):

- **Setup.exe** installs for the current user without administrator rights.
- **Portable.zip** runs without installation. Extract the entire archive into a writable folder and run `clip-chopper-rs.exe`.

Both include FFmpeg and FFprobe. To verify a download, compare the output of `Get-FileHash <path-to-file>` with the matching entry in `SHA256SUMS.txt`.

## Editing

- Drop a file onto the window or open it from the folder sidebar. Step through frames and set markers on the timeline.
- Choose an audio track, adjust the volume or drag over the preview to crop the frame.
- **Save** uses your defaults, **Save as…** prompts for a destination, and **Advanced Save…** opens video, audio and output options.
- Track export progress and time or cancel the operation at the bottom of the window.

## Shortcuts

| Key | Action |
|---|---|
| Space / K | Play / pause |
| J / ←, L / → | Back / forward 5 s (snaps to a 5 s grid) |
| Ctrl+← / Ctrl+→, `,` / `.` | Previous / next frame |
| `[` / I, `]` / O | Mark start / mark stop |
| Ctrl+S | Quick save |
| Ctrl+Alt+S | Save frame as PNG |
| Shift (held) | Temporarily enable precise seeking |

## Build from source

Use Windows x64, stable Rust (MSVC), Visual Studio Build Tools with C++ and the Windows SDK, Git for Windows and PowerShell 7. Run these commands in PowerShell from the repository root:

```powershell
$env:PATH = "C:\Program Files\Git\usr\bin;$env:PATH"
.\scripts\Get-FFmpeg.ps1
$env:GPUI_SHADERS_DIR = "$PWD\shaders-fxc"
$env:CLIP_CHOPPER_FFMPEG = "$PWD\dist\ffmpeg.exe"
$env:CLIP_CHOPPER_FFPROBE = "$PWD\dist\ffprobe.exe"

cargo test --locked -- --test-threads=1
cargo build --release --locked
.\target\release\clip-chopper-rs.exe
```

The script downloads GyanD's FFmpeg 9.1 Essentials build into a local cache and verifies its SHA-256 before extracting files into `dist/`. Precompiled GPUI shaders are included in `shaders-fxc/`.

## Packaging and releases

Install Inno Setup 6. After building, run the following command using the version in `Cargo.toml`:

```powershell
.\scripts\Package.ps1 -Version 0.1.0
```

It uses the built executable and `dist/` and produces:

- `release/ClipChopper-RS-0.1.0-Setup.exe`
- `release/ClipChopper-RS-0.1.0-Portable.zip`
- `release/SHA256SUMS.txt`

GitHub Actions builds and tests pushes and pull requests. CodeQL scans the code and Dependabot checks for dependency updates. A `vX.Y.Z` tag matching the package version creates a **draft** release. Review the files and publish it manually.

## Credits

- [Clip Chopper](https://github.com/StableForge/clip-chopper) — original interface and editing behavior ([upstream license](LICENSE)).
- [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) — interface and rendering.
- [FFmpeg and FFprobe](https://ffmpeg.org/) — metadata, decoding and export.
- [rodio](https://github.com/RustAudio/rodio) — audio playback.

[Other dependencies, licenses and FFmpeg sources](THIRD_PARTY_NOTICES.md)
