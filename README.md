# ClipChopper RS

**English** · [Русский](README.ru.md)

ClipChopper RS trims videos on Windows. Mark the start and end with **I** and **O**, then press **Ctrl+S**.

When the format and cut points allow it, ClipChopper copies the streams without re-encoding. Cropping or changing video settings requires re-encoding.

This is a Rust port of [Clip Chopper](https://github.com/StableForge/clip-chopper), originally written in C# and WinUI 3 by Valery Kirichenko and Vasily Vasilyev.

## Installation

Download one file from [Releases](https://github.com/IKitKatt/clip-chopper-rs/releases):

- **Setup.exe** — installs for the current user, no administrator rights needed.
- **Portable.zip** — extract the whole archive into a writable folder and run `clip-chopper-rs.exe`.

Both include FFmpeg and FFprobe. To check a download, compare `Get-FileHash <path-to-file>` with the matching entry in `SHA256SUMS.txt`.

## Editing

- Drop a file onto the window, or open one from the folder sidebar. Step through frames and set markers on the timeline.
- Pick an audio track, adjust the volume, or drag over the preview to crop the frame.
- **Save** uses your saved defaults, **Save as…** lets you choose a destination, and **Advanced Save…** opens video, audio, and output options.
- Export progress, elapsed time, and a cancel button appear at the bottom of the window.

## Shortcuts

| Key | Action |
|---|---|
| Space / K | Play / pause |
| J / ←, L / → | Back / forward 5 s (snaps to a 5 s grid) |
| Ctrl+← / Ctrl+→, `,` / `.` | Previous / next frame |
| `[` / I, `]` / O | Mark start / mark end |
| Ctrl+S | Quick save |
| Ctrl+Alt+S | Save frame as PNG |
| Shift (held) | Temporarily enable precise seeking |

## Build from source

Windows x64, stable Rust (MSVC), Visual Studio Build Tools with C++ and the Windows SDK, Git for Windows, and PowerShell 7. Run in PowerShell from the repository root:

```powershell
$env:PATH = "C:\Program Files\Git\usr\bin;$env:PATH"
.\scripts\Get-FFmpeg.ps1
$env:GPUI_SHADERS_DIR = "$PWD\shaders-fxc"
$env:CLIP_CHOPPER_FFMPEG = "$PWD\dist\ffmpeg.exe"
$env:CLIP_CHOPPER_FFPROBE = "$PWD\dist\ffprobe.exe"

$env:CLIP_CHOPPER_WORKDIR = (New-Item -ItemType Directory -Path "$env:TEMP\clip-chopper-$(New-Guid)").FullName
cargo test --locked -- --test-threads=1
cargo build --release --locked
.\target\release\clip-chopper-rs.exe
```

`Get-FFmpeg.ps1` downloads GyanD's FFmpeg 9.1 Essentials build, verifies its SHA-256, and extracts it into `dist/`. Precompiled GPUI shaders are in `shaders-fxc/`.

## Packaging

Install Inno Setup 6, then run this after building, using the version from `Cargo.toml`:

```powershell
.\scripts\Package.ps1 -Version 0.1.1
```

This produces:

- `release/ClipChopper-RS-0.1.1-Setup.exe`
- `release/ClipChopper-RS-0.1.1-Portable.zip`
- `release/SHA256SUMS.txt`

## Contributing

Branch from `dev` and target `dev` in all pull requests, including dependency updates. We merge `dev` into `main` only for releases.

[Contributing guidelines](CONTRIBUTING.md)

## Credits

- [Clip Chopper](https://github.com/StableForge/clip-chopper) — original interface and editing behavior ([upstream license](LICENSE)).
- [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) — interface and rendering.
- [FFmpeg and FFprobe](https://ffmpeg.org/) — metadata, decoding, and export.
- [rodio](https://github.com/RustAudio/rodio) — audio playback.

[Other dependencies, licenses, and FFmpeg sources](THIRD_PARTY_NOTICES.md)
