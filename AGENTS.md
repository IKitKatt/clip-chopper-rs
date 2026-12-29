# ClipChopper RS — agent / contributor reference

Windows x64 Rust + GPUI desktop app that trims videos. Stream-copy when the
format/cut points allow it; cropping or changed video settings require
re-encoding. This file is the practical reference; `README.md` is user-facing.

## Branching and releases

- Start work from `dev` and target `dev` for all changes, including documentation and dependency updates. See [CONTRIBUTING.md](CONTRIBUTING.md) for security PRs.
- `main` is the protected default branch. Only release PRs from `dev` go there.
- Only tag a release when explicitly requested. Tag the merged `main` commit with `vX.Y.Z` matching `Cargo.toml`. The release workflow creates a draft for review.

## Build and test (Windows x64, PowerShell 7)

Prerequisites: stable Rust (MSVC), Visual Studio Build Tools with C++ and the
Windows SDK, Git for Windows, PowerShell 7. Run from the repository root:

```powershell
$env:PATH = "C:\Program Files\Git\usr\bin;$env:PATH"  # Git usr/bin, for `sh` (CI parity)
.\scripts\Get-FFmpeg.ps1  # pinned FFmpeg 9.1; SHA-256-verified into dist/
$env:GPUI_SHADERS_DIR = "$PWD\shaders-fxc"
$env:CLIP_CHOPPER_WORKDIR = (New-Item -ItemType Directory -Path "$env:TEMP\clip-chopper-$(New-Guid)").FullName
$env:CLIP_CHOPPER_FFMPEG = "$PWD\dist\ffmpeg.exe"
$env:CLIP_CHOPPER_FFPROBE = "$PWD\dist\ffprobe.exe"

cargo test --locked -- --test-threads=1
cargo build --release --locked
.\target\release\clip-chopper-rs.exe
```

Tests live in `#[cfg(test)]` modules inside `src/`; they need the FFmpeg setup
above and a fresh `CLIP_CHOPPER_WORKDIR`. Keep `--locked` and `--test-threads=1`.

Packaging (after a release build; needs Inno Setup 6 / `ISCC`):

```powershell
.\scripts\Package.ps1 -Version 0.1.1  # must match Cargo.toml version
```

Produces `release/ClipChopper-RS-<version>-Setup.exe`,
`release/ClipChopper-RS-<version>-Portable.zip`, and `release/SHA256SUMS.txt`.
`Package.ps1` re-runs `Get-FFmpeg.ps1` and uses an explicit file allowlist —
never glob `dist/`.

## Architecture

| Path | Role |
|---|---|
| `src/main.rs` | Entry point: launch options (`--theme`, `--open`, `--expose-range`), GPUI app/window setup, panic log, headless screenshot mode. |
| `src/app.rs` | `RootView`: main editor UI, markers/timeline, save flow, polling. |
| `src/app/` | `advanced.rs` (Advanced Save dialog/pages), `advanced_window.rs`, `settings.rs` + `settings/about.rs`, `backdrop.rs` (Windows theme/accent/Mica). |
| `src/domain.rs` | Pure domain types and validation: streams, selections, save/naming settings, allowed extensions (`mp4`, `mkv`, `webm`, `mov`), launch options. |
| `src/config.rs` | JSON config/state persistence (`config.json` / `state.json`); `CLIP_CHOPPER_WORKDIR` overrides the config location. |
| `src/media.rs` | `ffprobe` probing and `MediaInfo`; resolves `CLIP_CHOPPER_FFPROBE`/`CLIP_CHOPPER_FFMPEG` (else exe-dir fallback). |
| `src/player.rs` | Playback: ffmpeg video pipe + `rodio` audio, seek/pause state machine. |
| `src/encoder/` | Export pipeline: `planning.rs` (output plan/preview), `execution.rs` (ffmpeg command build/run, retries), `container.rs`, `crop.rs`, `target_size.rs`. |
| `src/updates.rs` | GitHub release update check. |
| `src/icons.rs` | Icon assets. |
| `build.rs` | Windows-only resource embedding (`icon.ico`) via `winres`/`windres`. |
| `shaders-fxc/` | Precompiled GPUI shaders (`GPUI_SHADERS_DIR`). |
| `scripts/` | `Get-FFmpeg.ps1` (pinned 9.1 Essentials, SHA-256 check → `dist/`), `Package.ps1` (Inno Setup packaging). |
| `.github/workflows/` | `ci.yml` (Windows build/test/package on tags), `release.yml` (draft release on `v*` tags), `codeql.yml`. |

## Do not touch generated / user files

Do not edit or commit: `target/`, `dist/`, `release/`, `.cache/`,
`state.json`, `config.json`, `logs/`, `*.log`, or secrets/keys
(`.env*`, `*.pem`, `*.key`, …). These are generated or user-owned (see
`.gitignore`). Use the fresh `CLIP_CHOPPER_WORKDIR` for tests so state never
lands in the repo root.
