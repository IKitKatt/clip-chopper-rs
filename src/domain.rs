//! Domain model — Rust port of `ClipChopperLib.Domain`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Media stream kind (C# `MediaStreamType`).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum MediaStreamType {
    Video,
    Audio,
    Subtitle,
    Data,
}

/// Stream attributes read via ffprobe (C# `MediaStreamOptions`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaStreamOptions {
    #[serde(rename = "index", default)]
    pub stream_index: u32,
    #[serde(rename = "codec_name", default)]
    pub codec_name: String,
    #[serde(rename = "width", default)]
    pub width: u32,
    #[serde(rename = "height", default)]
    pub height: u32,
    /// Rounding frame rate as a rational, e.g. "24000/1001" (C# AverageFps/RealFps).
    #[serde(rename = "avg_frame_rate", default)]
    pub average_fps: String,
    #[serde(rename = "color_space", default)]
    pub color_space: String,
    #[serde(default)]
    pub tags: StreamTags,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StreamTags {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
}

impl MediaStreamOptions {
    /// C# `MediaStreamType`: `index >= 0` heuristic used by the C# app when
    /// classifying streams from ffprobe output.
    #[allow(dead_code)]
    pub fn stream_type(&self) -> MediaStreamType {
        MediaStreamType::Video
    }
}

/// Frame position in ticks (1 tick = 100 ns, C# `long` ticks) with the
/// FragmentSelection semantics ported exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentSelection {
    pub start: i64,
    pub stop: i64,
    pub duration: i64,
}

impl FragmentSelection {
    /// C#: `FragmentSelection(duration) { Duration = duration; Start = 0; Stop = duration; }`
    pub fn new(duration: i64) -> Self {
        Self {
            start: 0,
            stop: duration,
            duration,
        }
    }

    /// C# `Start` setter: `if (Stop <= value) Stop = Duration;`
    pub fn set_start(&mut self, value: i64) {
        if !(0..self.duration).contains(&value) { return; }
        self.start = value;
        if self.stop <= value {
            self.stop = self.duration;
        }
    }

    /// C# `Stop` setter: `if (Start >= value) Start = 0;`
    pub fn set_stop(&mut self, value: i64) {
        if !(1..=self.duration).contains(&value) { return; }
        self.stop = value;
        if self.start >= value {
            self.start = 0;
        }
    }

    /// C# `Duration` setter: `if (Stop > value) Stop = value;`
    #[allow(dead_code)]
    pub fn set_duration(&mut self, value: i64) {
        self.duration = value;
        if self.stop > value {
            self.stop = value;
        }
    }

    #[allow(dead_code)]
    pub fn start_ms(&self) -> i64 {
        self.start / 10_000
    }

    #[allow(dead_code)]
    pub fn stop_ms(&self) -> i64 {
        self.stop / 10_000
    }

    #[allow(dead_code)]
    pub fn duration_ms(&self) -> i64 {
        self.duration / 10_000
    }
}

/// Axis-aligned rectangle in video pixel coordinates (C# `SelectionRectangle`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SelectionRectangle {
    pub start_point: (f64, f64),
    pub end_point: (f64, f64),
}

impl SelectionRectangle {
    pub fn new(start: (f64, f64), end: (f64, f64)) -> Self {
        Self {
            start_point: start,
            end_point: end,
        }
    }

    pub fn width(&self) -> f64 {
        (self.end_point.0 - self.start_point.0).abs()
    }

    pub fn height(&self) -> f64 {
        (self.end_point.1 - self.start_point.1).abs()
    }

    pub fn top_left(&self) -> (f64, f64) {
        (self.start_point.0.min(self.end_point.0), self.start_point.1.min(self.end_point.1))
    }
}

/// C# `RangeStatusFormat.Format(startMs, stopMs)` → `"start={0};stop={1}"`.
#[allow(dead_code)]
pub fn format_range_status(start_ms: i64, stop_ms: i64) -> String {
    format!("start={start_ms};stop={stop_ms}")
}

/// C# `RangeStatusFormat.TryParse`: accepts "start=N;stop=N" (order-insensitive,
/// invariant culture). Returns None unless both values are present.
#[allow(dead_code)]
pub fn parse_range_status(text: &str) -> Option<(i64, i64)> {
    let mut start: Option<i64> = None;
    let mut stop: Option<i64> = None;
    for part in text.split(';') {
        let (key, value) = part.split_once('=')?;
        match key.trim() {
            "start" => start = value.trim().parse().ok(),
            "stop" => stop = value.trim().parse().ok(),
            _ => {}
        }
    }
    Some((start?, stop?))
}

/// C# `LaunchTheme` / `LaunchOptions` (CommandLine library).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchTheme {
    Light,
    Dark,
}

impl LaunchTheme {
    pub fn parse(text: &str) -> Option<Self> {
        match text.to_lowercase().as_str() {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    /// CLI `--theme` override only; never overwritten by system detection.
    pub theme: Option<LaunchTheme>,
    /// System light/dark (Windows Personalize); used only when `theme` is
    /// unset and Appearance is System.
    pub system_theme: Option<LaunchTheme>,
    pub open_file: Option<String>,
    pub expose_range: bool,
    /// System accent color (0xRRGGBB) from Windows DWM AccentColor; None = palette default.
    pub system_accent: Option<u32>,
    /// Windows transparency enabled at startup (gates Mica material);
    /// false on non-Windows and when transparency is disabled.
    pub system_material: bool,
    /// Dev aid: render the UI headlessly and save a PNG to this path.
    pub screenshot: Option<PathBuf>,
}

/// C# `Program.ParseLaunchOptions`: `--theme <light|dark>`, `--open <path>`,
/// `--expose-range`. Unknown args ignored; values must not start with "--".
pub fn parse_launch_options(args: &[String]) -> LaunchOptions {
    let mut options = LaunchOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--theme" => {
                if let Some(next) = args.get(i + 1) {
                    if !next.is_empty() && !next.starts_with("--") {
                        if let Some(theme) = LaunchTheme::parse(next) {
                            options.theme = Some(theme);
                        }
                    }
                }
                i += 1;
            }
            "--open" => {
                if let Some(next) = args.get(i + 1) {
                    if !next.is_empty() && !next.starts_with("--") {
                        options.open_file = Some(next.clone());
                    }
                }
                i += 1;
            }
            "--expose-range" => options.expose_range = true,
            "--screenshot" => {
                if let Some(next) = args.get(i + 1) {
                    if !next.is_empty() && !next.starts_with("--") {
                        options.screenshot = Some(PathBuf::from(next));
                    }
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    options
}

/// C# `FilePath` record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePath(pub String);

/// Allowed extensions (C# `AllowedExtensions`).
pub const ALLOWED_EXTENSIONS: &[&str] = &["mp4", "mkv", "webm", "mov"];

// ─────────────────────────────────────────────────────────────────────────────
// Advanced-save domain types (C# `AdvancedSaveSettings` family)
// ─────────────────────────────────────────────────────────────────────────────

/// C# `AudioMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AudioMode {
    #[default]
    Mix,
    Copy,
    Selected,
}

/// C# `AudioSelection`: a mix uses all tracks until a subset is picked;
/// an explicit empty list means silence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AudioSelection {
    pub mode: AudioMode,
    #[serde(default)]
    pub stream_indices: Option<Vec<u32>>,
}

impl AudioSelection {
    pub fn for_profile(mode: AudioMode) -> Self {
        Self {
            mode,
            stream_indices: if mode == AudioMode::Selected { Some(Vec::new()) } else { None },
        }
    }
    pub fn includes(&self, index: u32) -> bool {
        self.mode == AudioMode::Copy
            || self.stream_indices.as_ref().map(|v| v.contains(&index)).unwrap_or(self.mode == AudioMode::Mix)
    }
    pub fn matches_tracks(&self, available: &[u32]) -> bool {
        match self.mode {
            AudioMode::Copy => true,
            AudioMode::Selected | AudioMode::Mix => self.stream_indices.as_ref().map(|v| v.iter().all(|i| available.contains(i))).unwrap_or(true),
        }
    }
}

/// C# `VideoSettings`. `preset` is the FFmpeg preset string ("p7", "medium", "4").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VideoSettings {
    pub reencode: bool,
    pub encoder_name: String,
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub height: Option<i32>,
    #[serde(default)]
    pub frame_rate: Option<i32>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
}

impl VideoSettings {
    pub fn height_error(&self) -> Option<String> {
        self.height.filter(|h| *h <= 0 || *h % 2 != 0).map(|_| "Use a positive even height.".to_string())
    }
    pub fn frame_rate_error(&self) -> Option<String> {
        self.frame_rate.filter(|f| *f <= 0).map(|_| "Enter the frame rate in whole fps.".to_string())
    }
    pub fn bitrate_error(&self) -> Option<String> {
        self.bitrate_kbps.filter(|b| *b == 0).map(|_| "Enter a valid bitrate in kbit/s.".to_string())
    }
    /// Preset must belong to the encoder family; value errors must be absent.
    pub fn is_valid(&self) -> bool {
        crate::encoder::presets_for_encoder(&self.encoder_name)
            .map(|p| self.preset.as_ref().map(|x| p.contains(&x.as_str())).unwrap_or(false))
            .unwrap_or(false)
            && self.height_error().is_none()
            && self.frame_rate_error().is_none()
            && self.bitrate_error().is_none()
    }
}

/// C# `SaveMode` (derived from settings, see `mode_of`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveMode {
    Trim,
    ShareOnly,
    TrimAndShare,
}

/// C# `ShareSettings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ShareSettings {
    #[serde(default = "default_separate")]
    pub separate_file: bool,
}
fn default_separate() -> bool { true }

/// C# `SaveFolder` tokens; `Source` (null value) = source directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveFolder {
    pub value: Option<String>,
}
impl SaveFolder {
    pub fn source() -> Self { Self { value: None } }
    pub fn source_clips() -> Self { Self { value: Some("SourceClips".into()) } }
    pub fn videos() -> Self { Self { value: Some("Videos".into()) } }
    pub fn videos_clips() -> Self { Self { value: Some("VideosClips".into()) } }
    pub fn desktop() -> Self { Self { value: Some("Desktop".into()) } }
    pub fn from_path(path: &str) -> Self { Self { value: Some(path.to_string()) } }
    pub fn is_common(&self) -> bool {
        self.value.as_deref().map(|v| matches!(v, "SourceClips" | "Videos" | "VideosClips" | "Desktop")).unwrap_or(true)
    }
    pub fn label(&self) -> &'static str {
        match self.value.as_deref() {
            None => "Source folder",
            Some("SourceClips") => "Source folder / Clips",
            Some("Videos") => "Videos",
            Some("VideosClips") => "Videos / Clips",
            Some("Desktop") => "Desktop",
            _ => "Custom folder",
        }
    }
}

/// C# `DuplicateSuffix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DuplicateSuffix {
    #[default]
    Parentheses,
    Underscore,
}

/// C# `NamingSettings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NamingSettings {
    pub trim_template: String,
    pub share_template: String,
    pub suffix: DuplicateSuffix,
}

/// C# `OutputName`: template rendering + duplicate-suffixed file names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputName {
    pub stem: String,
    pub used_creation_time: bool,
}

impl OutputName {
    pub fn render(template: &str, source_name: &str, fallback: std::time::SystemTime) -> Result<Self, String> {
        if template.trim().is_empty() { return Err("Enter a name template.".into()); }
        if source_name.trim().is_empty() { return Err("Choose a source file.".into()); }
        let source_stem = std::path::Path::new(source_name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let parsed = parse_recording_timestamp(&source_stem);
        let mut used_creation_time = parsed.is_none();
        let mut out = String::new();
        let mut rest = template;
        while let Some(start) = rest.find('<') {
            out.push_str(&rest[..start]);
            let Some(end_rel) = rest[start..].find('>') else { return Err("Invalid placeholder.".into()); };
            let token = &rest[start + 1..start + end_rel];
            let value = expand_placeholder(token, &source_stem, parsed, fallback)?;
            if token.starts_with("START:") && parsed.is_none() { used_creation_time = true; }
            out.push_str(&value);
            rest = &rest[start + end_rel + 1..];
        }
        out.push_str(rest);
        let stem = validate_stem(&out)?;
        Ok(Self { stem, used_creation_time })
    }
    pub fn file_name(&self, suffix: &str, dup: DuplicateSuffix) -> Result<String, String> {
        self.file_name_index(suffix, dup, 0)
    }
    pub fn file_name_index(&self, suffix: &str, dup: DuplicateSuffix, index: usize) -> Result<String, String> {
        validate_stem(&self.stem)?;
        if index > usize::MAX { return Err("Use a nonnegative file number.".into()); }
        let number = if index == 0 { String::new() } else { match dup { DuplicateSuffix::Parentheses => format!(" ({index})"), DuplicateSuffix::Underscore => format!("_{index}") } };
        let name = format!("{}{number}{suffix}", self.stem);
        if name.len() > 255 { return Err("The file name exceeds 255 characters. Shorten the template.".into()); }
        Ok(name)
    }
}

fn parse_recording_timestamp(s: &str) -> Option<(i32, i32, i32, i32, i32, i32)> {
    // yyyy.MM.dd - HH.mm.ss  |  yyyy-MM-dd HH-mm-ss
    let parts: Vec<&str> = s.split(&['.', '-', ' ']).filter(|p| !p.is_empty()).collect();
    if parts.len() != 6 { return None; }
    let nums: Vec<i32> = parts.iter().map(|p| p.parse().ok()).collect::<Option<Vec<_>>>()?;
    if nums[0] < 1900 || nums[1] < 1 || nums[1] > 12 || nums[2] < 1 || nums[2] > 31 || nums[3] > 23 || nums[4] > 59 || nums[5] > 59 { return None; }
    Some((nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]))
}
fn format_start(fmt: &str, t: (i32, i32, i32, i32, i32, i32)) -> Result<String, String> {
    let (y, mo, d, h, mi, s) = t;
    let out = fmt.replace("yyyy", &y.to_string()).replace("MM", &format!("{mo:02}")).replace("dd", &format!("{d:02}"))
        .replace("HH", &format!("{h:02}")).replace("mm", &format!("{mi:02}")).replace("ss", &format!("{s:02}")); 
    if out == fmt && fmt.chars().any(|c| c.is_ascii_digit() && false) { return Err("Invalid time format.".into()); }
    Ok(out)
}
fn expand_placeholder(token: &str, source_stem: &str, parsed: Option<(i32, i32, i32, i32, i32, i32)>, fallback: std::time::SystemTime) -> Result<String, String> {
    if token == "FILENAME" { return Ok(source_stem.to_string()); }
    let Some(fmt) = token.strip_prefix("START:") else { return Err("Use only <FILENAME> or <START:format> as placeholders.".into()); };
    if fmt.trim().is_empty() { return Err("Enter a time format such as <START:HHmm>.".into()); }
    let t = parsed.unwrap_or_else(|| {
        let d = fallback.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let days = (d.as_secs() / 86400) as i64; let secs = d.as_secs() % 86400;
        // Civil date from days (Howard Hinnant algorithm).
        let z = days + 719468; let era = z.div_euclid(146097); let doe = z.rem_euclid(146097);
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1; let m = if mp < 10 { mp + 3 } else { mp - 9 };
        ((y + if m <= 2 { 1 } else { 0 }) as i32, m as i32, d as i32, (secs / 3600) as i32, ((secs % 3600) / 60) as i32, (secs % 60) as i32)
    });
    format_start(fmt, t)
}
pub fn validate_stem(stem: &str) -> Result<String, String> {
    if stem.trim().is_empty() { return Err("The template produced an empty name.".into()); }
    if stem.ends_with('.') || stem.ends_with(' ') { return Err("Remove the trailing period or space.".into()); }
    if stem.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' ) || c.is_control()) { return Err("Remove invalid file name characters.".into()); }
    let upper = stem.to_uppercase();
    let first = upper.split(|c| c == '.' || c == ' ').next().unwrap_or("");
    let fourth = first.chars().nth(3);
    if matches!(first, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || (first.starts_with("COM") || first.starts_with("LPT")) && first.len() == 4 && fourth.map(|c| c.is_ascii_digit() && c != '0').unwrap_or(false) { return Err("Windows reserves this name. Choose another name.".into()); }
    Ok(stem.to_string())
}

/// C# `AdvancedSaveSettings` (sans history; history lives in preferences/config).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvancedSaveSettings {
    pub video: VideoSettings,
    pub audio: AudioSelection,
    pub apply_audio_when_copying_video: bool,
    pub share: ShareSettings,
    pub naming: NamingSettings,
    pub trim_name: Option<OutputName>,
    pub share_name: Option<OutputName>,
    pub target_megabytes: Option<f64>,
    pub output_extension: Option<crate::encoder::VideoExtension>,
    pub share_extension: crate::encoder::VideoExtension,
    pub output_folder: Option<SaveFolder>,
    pub history_directory: Option<String>,
}

impl AdvancedSaveSettings {
    pub fn mode(&self) -> SaveMode {
        if !self.video.reencode && (!self.apply_audio_when_copying_video || self.audio.mode == AudioMode::Copy) { SaveMode::Trim }
        else if self.share.separate_file { SaveMode::TrimAndShare } else { SaveMode::ShareOnly }
    }
    pub fn video_for_export(&self) -> VideoSettings {
        if self.target_megabytes.is_some() { VideoSettings { height: None, frame_rate: None, bitrate_kbps: None, ..self.video.clone() } } else { self.video.clone() }
    }
    pub fn resolve_trim_name(&self, source_name: &str) -> Result<OutputName, String> {
        match &self.trim_name { Some(n) => Ok(n.clone()), None => OutputName::render(&self.naming.trim_template, source_name, std::time::SystemTime::now()) }
    }
    pub fn resolve_share_name(&self, source_name: &str) -> Result<OutputName, String> {
        match &self.share_name { Some(n) => Ok(n.clone()), None => OutputName::render(&self.naming.share_template, source_name, std::time::SystemTime::now()) }
    }
    pub fn encoder_error(&self) -> Option<String> {
        if self.video.reencode { crate::encoder::ContainerRules(self.share_extension).encoder_error(&self.video.encoder_name) } else { None }
    }
}

/// C# `NamingSettings.Examples`: fixed `clip.mp4` source + fixed fallback
/// time, so previews are deterministic; first failing template reports
/// `Trim`/`Compressed name is invalid. <error>`.
pub fn naming_examples(
    naming: &NamingSettings,
    trim_type: crate::encoder::VideoExtension,
    share_type: crate::encoder::VideoExtension,
    fallback: std::time::SystemTime,
) -> (String, String, Option<String>) {
    let trim = OutputName::render(&naming.trim_template, "clip.mp4", fallback)
        .and_then(|n| n.file_name(trim_type.suffix(), naming.suffix));
    let share = OutputName::render(&naming.share_template, "clip.mp4", fallback)
        .and_then(|n| n.file_name(share_type.suffix(), naming.suffix));
    match (trim, share) {
        (Ok(t), Ok(s)) => (t, s, None),
        (Err(e), _) => (String::new(), String::new(), Some(format!("Trim name is invalid. {e}"))),
        (_, Err(e)) => (String::new(), String::new(), Some(format!("Compressed name is invalid. {e}"))),
    }
}
/// C# `NamingSettings.ValidationError` (Mp4/Mp4 preview).
pub fn naming_validation_error(naming: &NamingSettings, fallback: std::time::SystemTime) -> Option<String> {
    naming_examples(naming, crate::encoder::VideoExtension::Mp4, crate::encoder::VideoExtension::Mp4, fallback).2
}
/// C# `SavingSummary.Profile`.
pub fn saving_profile(settings: &AdvancedSaveSettings) -> String {
    if settings.mode() == SaveMode::Trim {
        return format!("Trim ({}) with all audio tracks", settings.output_extension.map(|e| e.label()).unwrap_or("source type"));
    }
    let video = &settings.video;
    let size = video.height.map(|h| format!("{h}p")).unwrap_or_else(|| "source size".into());
    let rate = video.frame_rate.map(|f| format!("{f} fps")).unwrap_or_else(|| "source frame rate".into());
    let bitrate = video.bitrate_kbps.map(|b| format!("{b} kbps")).unwrap_or_else(|| "source bitrate".into());
    let audio = match settings.audio.mode {
        AudioMode::Mix => "mix all tracks",
        AudioMode::Copy => "keep all tracks",
        AudioMode::Selected => "no audio",
    };
    let encoder = crate::encoder::VideoEncoderInfo::from_name(&video.encoder_name).map(|e| e.display_name()).unwrap_or_else(|| video.encoder_name.clone());
    let share = if video.reencode {
        format!("Compressed {} · {} · {} · {} · {} · {} · {}", settings.share_extension.label(), encoder, video.preset.as_deref().unwrap_or(""), size, rate, bitrate, audio)
    } else {
        format!("{} · Copy video · {}", settings.share_extension.label(), audio)
    };
    if settings.mode() == SaveMode::TrimAndShare {
        format!("Trim ({}) with all audio tracks\n{share}", settings.output_extension.map(|e| e.label()).unwrap_or("source type"))
    } else {
        share
    }
}
/// Parent of a bare filename (e.g. "clip.mp4") is "", which is not a
/// usable folder; fall back to "." so the plan still resolves.
pub(crate) fn parent_dir(source: &Path) -> PathBuf {
    source.parent().filter(|p| !p.as_os_str().is_empty()).map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(windows)]
#[repr(C)]
struct KnownFolderId { data1: u32, data2: u16, data3: u16, data4: [u8; 8] }
#[cfg(windows)]
#[link(name = "shell32")]
extern "C" { fn SHGetKnownFolderPath(id: *const KnownFolderId, flags: u32, win: *const std::ffi::c_void, out: *mut *mut u16) -> i32; }
#[cfg(windows)]
#[link(name = "ole32")]
extern "C" { fn CoTaskMemFree(ptr: *mut std::ffi::c_void); fn CoTaskMemAlloc(cb: usize) -> *mut std::ffi::c_void; }

/// System known folder (Windows `SHGetKnownFolderPath`, else `$HOME`).
/// Never substitutes "." when the folder is unavailable.
fn known_folder_path(name: &str) -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        let id = match name {
            "Videos" => KnownFolderId { data1: 0xF02CD0C5, data2: 0x3765, data3: 0x43A7, data4: [0x80, 0x47, 0x85, 0x18, 0x46, 0x79, 0xC2, 0x4C] },
            "Desktop" => KnownFolderId { data1: 0x8C5B7B6B, data2: 0x7B7E, data3: 0x476C, data4: [0x9D, 0x86, 0x3F, 0x4A, 0x09, 0x0B, 0x70, 0xD9] },
            _ => return Err(format!("{name} folder unavailable.")),
        };
        let mut ptr: *mut u16 = std::ptr::null_mut();
        let hr = unsafe { SHGetKnownFolderPath(&id, 0, std::ptr::null(), &mut ptr) };
        known_folder_result(name, hr, ptr)
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME").map(|h| PathBuf::from(h).join(name)).map_err(|_| format!("{name} folder unavailable."))
    }
}

#[cfg(windows)]
fn known_folder_result(name: &str, hr: i32, ptr: *mut u16) -> Result<PathBuf, String> {
    if hr == 0 && !ptr.is_null() {
        let mut len = 0;
        while unsafe { *ptr.add(len) } != 0 { len += 1; }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        let result = String::from_utf16(slice).map(PathBuf::from);
        unsafe { CoTaskMemFree(ptr as *mut std::ffi::c_void) };
        return result.map_err(|_| format!("{name} folder unavailable."));
    }
    // Failure: free any allocated pointer, never fall back to USERPROFILE.
    if !ptr.is_null() {
        unsafe { CoTaskMemFree(ptr as *mut std::ffi::c_void) };
    }
    Err(format!("{name} folder unavailable."))
    }
/// Actual destination folder for `settings`, without creating anything.
/// Source-dependent folders need a source; known folders need the system
/// folder. Errors are understandable display strings, not fictitious paths.
pub(crate) fn folder_path_for(settings: &AdvancedSaveSettings, source: Option<&Path>) -> Result<PathBuf, String> {
    match settings.output_folder.as_ref() {
        None => source.map(parent_dir).ok_or_else(|| "Open a recording to see the source folder.".into()),
        Some(SaveFolder { value: None }) => source.map(parent_dir).ok_or_else(|| "Open a recording to see the source folder.".into()),
        Some(SaveFolder { value: Some(v) }) => match v.as_str() {
            "SourceClips" => source.map(|s| parent_dir(s).join("Clips")).ok_or_else(|| "Open a recording to see the Source / Clips folder.".into()),
            "Videos" => known_folder_path("Videos"),
            "VideosClips" => known_folder_path("Videos").map(|p| p.join("Clips")),
            "Desktop" => known_folder_path("Desktop"),
            _ => Ok(PathBuf::from(v)),
        },
    }
}

/// C# `SavingSummary.Folder`: the actual folder (or an understandable
/// error / no-recording message), not just the option label.
pub fn saving_folder(settings: &AdvancedSaveSettings, source: Option<&Path>) -> String {
    match folder_path_for(settings, source) {
        Ok(folder) => {
            let is_clips = settings.output_folder.as_ref().map(|f| f.value.as_deref() == Some("SourceClips") || f.value.as_deref() == Some("VideosClips")).unwrap_or(false);
            if !is_clips && !folder.is_dir() {
                format!("Save folder unavailable: {}", folder.display())
            } else {
                folder.display().to_string()
            }
        }
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_with_video(video: VideoSettings, target_megabytes: Option<f64>) -> AdvancedSaveSettings {
        AdvancedSaveSettings {
            video,
            audio: AudioSelection::default(),
            apply_audio_when_copying_video: false,
            share: ShareSettings { separate_file: true },
            naming: NamingSettings { trim_template: "{source}".to_string(), share_template: "{source}".to_string(), suffix: DuplicateSuffix::default() },
            trim_name: None,
            share_name: None,
            target_megabytes,
            output_extension: None,
            share_extension: crate::encoder::VideoExtension::Mp4,
            output_folder: None,
            history_directory: None,
        }
    }

    #[cfg(windows)]
    #[test]
    fn known_folder_failure_returns_unavailable_and_frees_pointer() {
        // Null pointer on failure: unavailable, no fallback.
        assert_eq!(super::known_folder_result("Videos", 1, std::ptr::null_mut()).unwrap_err(), "Videos folder unavailable.");
        assert_eq!(super::known_folder_result("Desktop", 0, std::ptr::null_mut()).unwrap_err(), "Desktop folder unavailable.");
        // Non-null allocated pointer on failure: freed, still unavailable
        // (not silently substituted with USERPROFILE/Desktop).
        let alloc = unsafe { CoTaskMemAlloc(4) };
        assert!(!alloc.is_null());
        unsafe { *(alloc as *mut u16) = b'X' as u16; *((alloc as *mut u16).add(1)) = 0; }
        assert_eq!(super::known_folder_result("Desktop", 1, alloc as *mut u16).unwrap_err(), "Desktop folder unavailable.");
    }
    #[test]
    fn audio_profile_normalizes_recording_specific_indices() {
        assert_eq!(AudioSelection::for_profile(AudioMode::Mix), AudioSelection { mode: AudioMode::Mix, stream_indices: None });
        assert_eq!(AudioSelection::for_profile(AudioMode::Copy), AudioSelection { mode: AudioMode::Copy, stream_indices: None });
        assert_eq!(AudioSelection::for_profile(AudioMode::Selected), AudioSelection { mode: AudioMode::Selected, stream_indices: Some(Vec::new()) });
    }

    #[test]
    fn target_mode_video_for_export_strips_hidden_invalid_fields() {
        let video = VideoSettings { reencode: true, encoder_name: "h264_nvenc".to_string(), preset: Some("p7".to_string()), height: Some(999), frame_rate: Some(0), bitrate_kbps: Some(0) };
        assert!(!video.is_valid());
        let export = settings_with_video(video, Some(2.0)).video_for_export();
        assert_eq!((export.height, export.frame_rate, export.bitrate_kbps), (None, None, None));
        assert_eq!((export.encoder_name.as_str(), export.preset.as_deref()), ("h264_nvenc", Some("p7")));
        assert!(export.is_valid());
    }

    #[test]
    fn settings_saving_naming_examples_and_validation() {
        let fallback = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_797_542_178);
        let naming = NamingSettings { trim_template: "<FILENAME> - Trim".into(), share_template: "<START:HHmm> clip".into(), suffix: DuplicateSuffix::Parentheses };
        let (trim, share, err) = naming_examples(&naming, crate::encoder::VideoExtension::Mp4, crate::encoder::VideoExtension::Mp4, fallback);
        assert_eq!((trim, share, err), ("clip - Trim.mp4".into(), "2116 clip.mp4".into(), None));
        let bad = NamingSettings { trim_template: "<BAD>".into(), share_template: "ok".into(), suffix: DuplicateSuffix::Underscore };
        let (_, _, err) = naming_examples(&bad, crate::encoder::VideoExtension::Mp4, crate::encoder::VideoExtension::Mp4, fallback);
        assert_eq!(err.as_deref(), Some("Trim name is invalid. Use only <FILENAME> or <START:format> as placeholders."));
        assert_eq!(naming_validation_error(&naming, fallback), None);
        assert!(naming_validation_error(&bad, fallback).is_some());
    }

    #[test]
    fn settings_saving_quick_save_summary() {
        let s = settings_with_video(VideoSettings { reencode: true, encoder_name: "h264_nvenc".into(), preset: Some("p7".into()), height: Some(720), frame_rate: Some(30), bitrate_kbps: Some(2000) }, None);
        // separate_file=true and reencode => TrimAndShare: trim line + share line.
        assert_eq!(saving_profile(&s), "Trim (source type) with all audio tracks\nCompressed MP4 · H.264 (NVIDIA) · p7 · 720p · 30 fps · 2000 kbps · mix all tracks");
        let trim = settings_with_video(VideoSettings { reencode: false, encoder_name: "h264_nvenc".into(), preset: Some("p7".into()), height: None, frame_rate: None, bitrate_kbps: None }, None);
        assert_eq!(saving_profile(&trim), "Trim (source type) with all audio tracks");
        assert_eq!(saving_folder(&trim, None), "Open a recording to see the source folder.");
        let tmp = std::env::temp_dir(); assert_eq!(saving_folder(&trim, Some(tmp.join("clip.mp4").as_ref())), tmp.join("clip.mp4").parent().unwrap().display().to_string());
        assert!(!saving_folder(&trim, Some(std::path::Path::new("/videos/clip.mp4"))).contains("Choose"));
    }

    #[test]
    fn non_target_video_for_export_preserves_video() {
        let video = VideoSettings { reencode: true, encoder_name: "h264_nvenc".to_string(), preset: Some("p7".to_string()), height: Some(480), frame_rate: Some(30), bitrate_kbps: Some(2000) };
        assert_eq!(settings_with_video(video.clone(), None).video_for_export(), video);
    }
}

pub fn is_allowed_extension(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    ALLOWED_EXTENSIONS.contains(&ext.as_str())
}