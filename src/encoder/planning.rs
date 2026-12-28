//! Advanced Save draft, estimates, preview, output plans, history (#320–338).
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use crate::domain::{
    AdvancedSaveSettings, AudioMode, AudioSelection, DuplicateSuffix, OutputName, SaveFolder, SaveMode, ShareSettings, VideoSettings,
};
use crate::encoder::{CropRegion, FileSizeEstimate, TargetSizeBudget, VideoExtension};
use crate::encoder::container::ContainerRules;
use crate::encoder::target_size::TargetSizePass;
use crate::encoder::execution::{ExportKind, build_export_command};

/// Source facts for planning (ffprobe-derived).
#[derive(Debug, Clone, Default)]
pub struct AudioTrackInfo {
    pub index: u32,
    pub bitrate_bps: Option<i64>,
    pub channels: Option<u32>,
    pub codec: String,
}
#[derive(Debug, Clone, Default)]
pub struct MediaFacts {
    pub source_path: String,
    pub duration_ticks: i64,
    pub video_codec: String,
    pub video_bitrate_bps: Option<i64>,
    pub primary_video_index: u32,
    pub video_width: i64,
    pub video_height: i64,
    pub video_rotation: i32,
    pub audio_tracks: Vec<AudioTrackInfo>,
    pub subtitle_codecs: Vec<String>,
}
impl MediaFacts {
    pub fn audio_indices(&self) -> Vec<u32> { self.audio_tracks.iter().map(|t| t.index).collect() }
    pub fn selected_audio(&self, audio: &AudioSelection) -> Vec<&AudioTrackInfo> {
        self.audio_tracks.iter().filter(|t| audio.includes(t.index)).collect()
    }
    pub fn mix_rates(&self, audio: &AudioSelection) -> Vec<Option<i64>> {
        if audio.mode == AudioMode::Mix && !self.selected_audio(audio).is_empty() {
            vec![Some(128_000)]
        } else {
            self.selected_audio(audio).iter().map(|t| t.bitrate_bps).collect()
        }
    }
}

/// C# `AdvancedSaveDraft`: one export's editable state; edits never touch saved
/// preferences. Unedited names resolve from templates at plan time.
#[derive(Debug, Clone)]
pub struct AdvancedSaveDraft {
    draft: AdvancedSaveSettings,
    preferences: crate::config::AdvancedSavePreferences,
    has_output_choice: bool,
}

impl AdvancedSaveDraft {
    pub fn from_preferences(prefs: crate::config::AdvancedSavePreferences) -> Self {
        let draft = prefs.to_settings();
        Self { has_output_choice: false, preferences: prefs, draft }
    }
    pub fn new(settings: AdvancedSaveSettings, prefs: crate::config::AdvancedSavePreferences) -> Self {
        Self { draft: settings, preferences: prefs, has_output_choice: false }
    }
    pub fn settings(&self) -> AdvancedSaveSettings {
        let mut s = self.draft.clone();
        if !s.video.reencode { s.target_megabytes = None; }
        s.naming = self.preferences.naming.clone();
        s.history_directory = self.preferences.history_directory.clone();
        s
    }
    /// Live-propagate saved naming/history into an open draft, preserving
    /// draft video/audio/share and manually edited names (C# `SavingChanged`).
    /// `settings()` reads naming/history from `preferences`, so this is enough.
    pub fn sync_saving(&mut self, prefs: &crate::config::AdvancedSavePreferences) {
        self.preferences.naming = prefs.naming.clone();
        self.preferences.history_directory = prefs.history_directory.clone();
        self.draft.naming = prefs.naming.clone();
        self.draft.history_directory = prefs.history_directory.clone();
    }

    pub fn active_audio_mode(&self) -> AudioMode {
        if self.draft.mode() == SaveMode::Trim { AudioMode::Copy } else { self.draft.audio.mode }
    }
    fn update(&mut self, next: AdvancedSaveSettings) {
        let mut next = next;
        if !next.video.reencode && next.mode() != SaveMode::Trim && !self.has_output_choice {
            next.share = ShareSettings { separate_file: false };
            self.has_output_choice = true;
        }
        self.draft = next;
    }
    pub fn set_encoder(&mut self, encoder_name: &str) {
        let prefs = crate::encoder::VideoPresets::default();
        let info = crate::encoder::VideoEncoderInfo::from_name(encoder_name);
        let preset = info.and_then(|e| {
            if e.presets().contains(&self.draft.video.preset.clone().unwrap_or_default().as_str()) {
                self.draft.video.preset.clone()
            } else { Some(e.default_preset(&prefs).to_string()) }
        });
        let mut v = self.draft.video.clone();
        v.encoder_name = encoder_name.to_string();
        if preset.is_some() { v.preset = preset; }
        self.set_video(v);
    }
    pub fn set_video(&mut self, video: VideoSettings) {
        let mut s = self.draft.clone(); s.video = video; self.update(s);
    }
    /// `None` clears the target; unparseable text → 0 (draft only; preview rejects it).
    pub fn set_target_size(&mut self, text: Option<&str>) {
        let limit = match text {
            None => None,
            Some(t) => Some(t.trim().replace(',', ".").parse::<f64>().unwrap_or(0.0)),
        };
        let mut s = self.draft.clone(); s.target_megabytes = limit; self.update(s);
    }
    pub fn set_target_megabytes(&mut self, value: Option<f64>) {
        let mut s = self.draft.clone(); s.target_megabytes = value; self.update(s);
    }
    fn with_tracks(&self, indices: &[u32]) -> AudioSelection {
        AudioSelection { mode: self.draft.audio.mode, stream_indices: if indices.is_empty() { Some(Vec::new()) } else { Some(indices.to_vec()) } }
    }
    pub fn load_audio_tracks(&mut self, indices: &[u32]) {
        let mut s = self.draft.clone(); s.audio = self.with_tracks(indices); self.update(s);
    }
    pub fn set_audio_mode(&mut self, mode: AudioMode) {
        if mode != self.active_audio_mode() {
            let mut s = self.draft.clone();
            s.audio = AudioSelection { mode, stream_indices: self.draft.audio.stream_indices.clone() };
            s.apply_audio_when_copying_video = mode != AudioMode::Copy;
            self.update(s);
        }
    }
    pub fn select_audio_tracks(&mut self, indices: &[u32]) {
        if self.active_audio_mode() != AudioMode::Copy {
            let mut s = self.draft.clone();
            s.audio = self.with_tracks(indices);
            s.apply_audio_when_copying_video = s.audio.mode != AudioMode::Copy;
            self.update(s);
        }
    }
    pub fn set_share(&mut self, share: ShareSettings) {
        self.has_output_choice = true;
        let mut s = self.draft.clone(); s.share = share; self.update(s);
    }
    pub fn set_output_extension(&mut self, ext: Option<VideoExtension>) {
        let mut s = self.draft.clone(); s.output_extension = ext; self.update(s);
    }
    pub fn set_share_extension(&mut self, ext: VideoExtension) {
        let mut s = self.draft.clone(); s.share_extension = ext; self.update(s);
    }
    fn edited_name(stem: Option<&str>) -> Result<Option<OutputName>, String> {
        match stem {
            None => Ok(None),
            Some(s) => {
                if s.trim().is_empty() { return Err("Enter a file name.".into()); }
                // Route through the same stem validation as template rendering:
                // rejects separators, `..`, reserved names, trailing dot/space.
                let stem = crate::domain::validate_stem(s).map_err(|_| "Remove invalid file name characters.".to_string())?;
                Ok(Some(OutputName { stem, used_creation_time: false }))
            }
        }
    }
    pub fn set_trim_name(&mut self, stem: Option<&str>) -> Result<(), String> {
        let mut s = self.draft.clone(); s.trim_name = Self::edited_name(stem)?; self.update(s); Ok(())
    }
    pub fn set_share_name(&mut self, stem: Option<&str>) -> Result<(), String> {
        let mut s = self.draft.clone(); s.share_name = Self::edited_name(stem)?; self.update(s); Ok(())
    }
    pub fn set_output_folder(&mut self, folder: SaveFolder) {
        let mut s = self.draft.clone(); s.output_folder = Some(folder); self.update(s);
    }
}

pub const MIX_BITS_PER_SECOND: i64 = 128_000;
pub const CROP_BITRATE_KBPS: u32 = 20_000;

/// C# `TargetSizePreview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSizePreview {
    pub video_kbps: Option<i32>,
    pub estimate: Option<FileSizeEstimate>,
    pub error: Option<String>,
}

fn main_file_error(settings: &AdvancedSaveSettings, duration_ticks: i64, media: &MediaFacts, start: i64, stop: i64) -> Option<String> {
    if start < 0 || stop <= start || stop > duration_ticks { return Some("Choose a range inside the recording.".into()); }
    let video = settings.video_for_export();
    // Stream presence, not bitrate: copied video is judged by codec/container,
    // re-encode by encoder/preset validity.
    if media.video_codec.trim().is_empty() { return Some("Check the selected video track.".into()); }
    if video.reencode {
        if !video.is_valid() { return Some("Choose a valid encoder and preset.".into()); }
    } else if let Some(e) = ContainerRules(settings.share_extension).video_copy_error(Some(&media.video_codec)) {
        return Some(e);
    }
    if !settings.audio.matches_tracks(&media.audio_indices()) { return Some("Check the selected video and audio tracks.".into()); }
    if video.reencode {
        if let Some(e) = ContainerRules(settings.share_extension).encoder_error(&video.encoder_name) { return Some(e); }
    }
    // Copy/Selected audio must be container-compatible; Mix transcodes, so
    // copied-audio compatibility does not apply.
    if settings.audio.mode != AudioMode::Mix {
        let tracks = media.selected_audio(&settings.audio);
        if let Some(bad) = tracks.iter().find(|t| ContainerRules(settings.share_extension).audio_copy_error(Some(&t.codec), false).is_some()) {
            return ContainerRules(settings.share_extension).audio_copy_error(Some(&bad.codec), false);
        }
    }
    None
}

pub fn preview_target_size(settings: &AdvancedSaveSettings, start: i64, stop: i64, media: &MediaFacts) -> TargetSizePreview {
    let Some(limit) = settings.target_megabytes else { return TargetSizePreview { video_kbps: None, estimate: None, error: Some("Enter a positive size in MB.".into()) }; };
    if limit <= 0.0 { return TargetSizePreview { video_kbps: None, estimate: None, error: Some("Enter a positive size in MB.".into()) }; }
    if let Some(e) = main_file_error(settings, media.duration_ticks, media, start, stop) {
        return TargetSizePreview { video_kbps: None, estimate: None, error: Some(e) };
    }
    match TargetSizeBudget::calculate(limit, stop - start, settings.share_extension, &media.mix_rates(&settings.audio)) {
        Ok(budget) => {
            let Some(kbps) = budget.video_kbps else { return TargetSizePreview { video_kbps: None, estimate: None, error: Some(format!("Choose a size of at least {} MB.", budget.minimum_bytes as f64 / 1_000_000.0)) }; };
            let bits: i128 = kbps as i128 * 1000 + media.mix_rates(&settings.audio).iter().filter_map(|r| *r).map(|r| r as i128).sum::<i128>();
            let bytes = ((bits * (stop - start) as i128) / (8 * 10_000_000)).clamp(0, i64::MAX as i128) as i64;
            TargetSizePreview { video_kbps: Some(kbps), estimate: Some(FileSizeEstimate { bytes, warning: None }), error: None }
        }
        Err(e) => TargetSizePreview { video_kbps: None, estimate: None, error: Some(e.to_string()) },
    }
}

/// C# `ExportDetails.Estimate` (main file).
pub fn estimate_main_file(settings: &AdvancedSaveSettings, start: i64, stop: i64, media: &MediaFacts) -> Option<FileSizeEstimate> {
    let video = settings.video_for_export();
    let bitrate = if video.reencode { video.bitrate_kbps.map(|k| k as i64 * 1000) } else { media.video_bitrate_bps };
    let bitrate = bitrate.filter(|b| *b > 0)?;
    let tracks = media.selected_audio(&settings.audio);
    let is_mix = settings.audio.mode == AudioMode::Mix;
    let mut rate = bitrate as f64;
    let mut warning: Option<String> = None;
    if !tracks.is_empty() && is_mix {
        if settings.share_extension == VideoExtension::WebM {
            warning = Some(format!("The mix converts audio to {}. The size estimate excludes the mix.", ContainerRules(settings.share_extension).mix_format()));
        } else if tracks[0].channels.map(|c| c == 1 || c == 2).unwrap_or(false)
            && tracks.iter().all(|t| t.channels == tracks[0].channels) {
            rate += if tracks[0].channels == Some(1) { 69_000.0 } else { 128_000.0 };
        } else {
            warning = Some(format!("The size estimate excludes the {} mix for this channel layout.", ContainerRules(settings.share_extension).mix_format()));
        }
    } else {
        if tracks.iter().any(|t| t.bitrate_bps.map(|b| b <= 0).unwrap_or(true)) {
            warning = Some("The size estimate excludes audio tracks with unknown bitrates.".into());
        }
        rate += tracks.iter().filter_map(|t| t.bitrate_bps).filter(|b| *b > 0).map(|b| b as f64).sum::<f64>();
    }
    Some(FileSizeEstimate { bytes: (rate * (stop - start) as f64 / 10_000_000.0 / 8.0).round() as i64, warning })
}

/// C# `RecordingOutputs`: shared format checks + counts (#328).
#[derive(Debug, Clone)]
pub struct RecordingOutputs {
    media: MediaFacts,
}
impl RecordingOutputs {
    pub fn new(media: MediaFacts) -> Self { Self { media } }
    pub fn video_bitrate(&self) -> Option<i64> { self.media.video_bitrate_bps }
    pub fn estimate_main_file(&self, settings: &AdvancedSaveSettings, start: i64, stop: i64) -> Option<FileSizeEstimate> {
        if settings.target_megabytes.is_some() { return preview_target_size(settings, start, stop, &self.media).estimate; }
        if main_file_error(settings, self.media.duration_ticks, &self.media, start, stop).is_some() { return None; }
        estimate_main_file(settings, start, stop, &self.media)
    }
    pub fn describe(&self, settings: &AdvancedSaveSettings, crop: bool) -> OutputSummary {
        let source_ext = VideoExtension::from_suffix(Path::new(&self.media.source_path).extension().and_then(|e| e.to_str()).unwrap_or(".mp4")).unwrap_or(VideoExtension::Mp4);
        let trim_type = settings.output_extension.unwrap_or(source_ext);
        if settings.mode() != SaveMode::ShareOnly {
            if trim_format_error(settings, &self.media, trim_type, crop).is_some() {
                let formats: Vec<&str> = VideoExtension::all().into_iter()
                    .filter(|t| trim_format_error(settings, &self.media, *t, crop).is_none()).map(|t| t.label()).collect();
                return incompatible("trim", formats);
            }
            if settings.mode() == SaveMode::Trim || duplicates_main(settings, &self.media, trim_type) {
                return OutputSummary { file_count: Some(1), duplicates_main: settings.mode() == SaveMode::TrimAndShare && duplicates_main(settings, &self.media, trim_type), incompatible_message: None };
            }
        }
        let encoder = if settings.video.reencode { Some(settings.video.encoder_name.clone()) } else if crop { Some(crate::config::AdvancedSavePreferences::default().crop_encoder_name) } else { None };
        if share_format_error(&self.media, encoder.as_deref(), &settings.audio, settings.share_extension).is_some() {
                let formats: Vec<&str> = VideoExtension::all().into_iter()
                    .filter(|t| share_format_error(&self.media, encoder.as_deref(), &settings.audio, *t).is_none()).map(|t| t.label()).collect();
                return incompatible("main file", formats);
        }
        OutputSummary { file_count: Some(if settings.mode() == SaveMode::TrimAndShare { 2 } else { 1 }), duplicates_main: false, incompatible_message: None }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputSummary {
    pub file_count: Option<usize>,
    pub duplicates_main: bool,
    pub incompatible_message: Option<String>,
}
fn incompatible(file: &str, formats: Vec<&str>) -> OutputSummary {
    let message = if formats.is_empty() {
        format!("No supported format can save the {file} with these tracks.")
    } else {
        format!("Supported formats for the {file}: {}.", formats.join(", "))
    };
    OutputSummary { file_count: None, duplicates_main: false, incompatible_message: Some(message) }
}
fn trim_format_error(_settings: &AdvancedSaveSettings, media: &MediaFacts, type_: VideoExtension, crop: bool) -> Option<String> {
    let rules = ContainerRules(type_);
    let video = if crop { rules.encoder_error("h264_nvenc") } else { rules.video_copy_error(Some(&media.video_codec)) };
    video.or_else(|| {
        media.audio_tracks.iter().find_map(|t| rules.audio_copy_error(Some(&t.codec), false))
    }).or_else(|| media.subtitle_codecs.iter().find_map(|c| rules.subtitle_copy_error(Some(c))))
}
fn share_format_error(media: &MediaFacts, encoder: Option<&str>, audio: &AudioSelection, type_: VideoExtension) -> Option<String> {
    let rules = ContainerRules(type_);
    let video = match encoder {
        Some(name) => rules.encoder_error(name),
        None => rules.video_copy_error(Some(&media.video_codec)),
    };
    video.or_else(|| {
        if audio.mode == AudioMode::Mix { return None; }
        media.selected_audio(audio).iter().find_map(|t| rules.audio_copy_error(Some(&t.codec), true))
    })
}
fn duplicates_main(settings: &AdvancedSaveSettings, media: &MediaFacts, trim_type: VideoExtension) -> bool {
    settings.mode() == SaveMode::TrimAndShare && !settings.video.reencode && trim_type == settings.share_extension
        && settings.audio.mode == AudioMode::Selected
        && settings.audio.stream_indices.as_ref().map(|v| v.len() == media.audio_tracks.len() && media.audio_tracks.iter().all(|t| v.contains(&t.index))).unwrap_or(false)
}

/// Planned file with a distinct temporary path (#320, #328).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub full_path: PathBuf,
    pub temporary_path: PathBuf,
    pub extension: VideoExtension,
    pub picked: bool,
}
impl PlannedFile {
    pub fn automatic(folder: &Path, name: OutputName, extension: VideoExtension, dup: DuplicateSuffix, token: &str, other: Option<&Path>) -> Result<Self, String> {
        let file_name = name.file_name_index(extension.suffix(), dup, 0)?;
        name.file_name_index(extension.suffix(), dup, 1)?;
        let mut full = folder.join(file_name);
        if other.map(|o| o == full.as_path()).unwrap_or(false) { full = folder.join(name.file_name_index(extension.suffix(), dup, 1)?); }
        Ok(Self { full_path: full, temporary_path: folder.join(format!("{token}{}", extension.suffix())), extension, picked: false })
    }
    pub fn picked(path: &Path, extension: VideoExtension, token: &str) -> Result<Self, String> {
        let stem = crate::domain::validate_stem(&path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())?;
        let dir = path.parent().unwrap_or(Path::new("."));
        let full = dir.join(format!("{stem}{}", extension.suffix()));
        Ok(Self { full_path: full, temporary_path: dir.join(format!("{token}{}", extension.suffix())), extension, picked: true })
    }
    pub fn candidate(&self, index: usize, dup: DuplicateSuffix) -> PathBuf {
        let stem = self.full_path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let number = if index == 0 { String::new() } else { match dup { DuplicateSuffix::Parentheses => format!(" ({index})"), DuplicateSuffix::Underscore => format!("_{index}") } };
        self.full_path.parent().unwrap_or(Path::new(".")).join(format!("{stem}{number}{}", self.extension.suffix()))
    }
}

#[derive(Debug, Clone)]
pub struct OutputPlan {
    pub first: PlannedFile,
    pub folder: PathBuf,
    pub folder_to_create: Option<PathBuf>,
    pub second_token: String,
    pub duplicate_suffix: DuplicateSuffix,
}
impl OutputPlan {
    pub fn main_file(&self, settings: &AdvancedSaveSettings) -> Result<PlannedFile, String> {
        if settings.mode() == SaveMode::ShareOnly { return Ok(self.first.clone()); }
        let name = settings.resolve_share_name(&self.first.full_path.to_string_lossy())?;
        PlannedFile::automatic(&self.folder, name, settings.share_extension, self.duplicate_suffix, &self.second_token, Some(&self.first.full_path))
    }
    pub fn create(source_path: &str, settings: &AdvancedSaveSettings, picked: Option<&Path>, first_token: &str, second_token: &str, dup: DuplicateSuffix) -> Result<Self> {
        let source = Path::new(source_path);
        let source_ext = VideoExtension::from_suffix(source.extension().and_then(|e| e.to_str()).unwrap_or(".mp4")).unwrap_or(VideoExtension::Mp4);
        let share_only = settings.mode() == SaveMode::ShareOnly;
        let trim_type = settings.output_extension.unwrap_or(source_ext);
        let (folder, folder_to_create) = resolve_folder(source, settings, picked)?;
        let first = match picked {
            None => {
                let name = if share_only { settings.resolve_share_name(source.to_string_lossy().as_ref()).map_err(|e| anyhow::anyhow!(e))? } else { settings.resolve_trim_name(source.to_string_lossy().as_ref()).map_err(|e| anyhow::anyhow!(e))? };
                PlannedFile::automatic(&folder, name, if share_only { settings.share_extension } else { trim_type }, dup, first_token, None).map_err(|e| anyhow::anyhow!(e))?
            }
            Some(p) => {
                let ext = VideoExtension::from_suffix(p.extension().and_then(|e| e.to_str()).unwrap_or("")).ok_or_else(|| anyhow::anyhow!("Choose a supported video file type."))?;
                if p == source { anyhow::bail!("Choose a different file from the source recording."); }
                if p.exists() { anyhow::bail!("Choose an unused output file name."); }
                PlannedFile::picked(p, ext, first_token).map_err(|e| anyhow::anyhow!(e))?
            }
        };
        Ok(Self { first, folder, folder_to_create, second_token: second_token.to_string(), duplicate_suffix: dup })
    }
}

pub(crate) fn resolve_folder(source: &Path, settings: &AdvancedSaveSettings, picked: Option<&Path>) -> Result<(PathBuf, Option<PathBuf>)> {
    if let Some(p) = picked {
        let dir = p.parent().ok_or_else(|| anyhow::anyhow!("Choose a file in an existing folder."))?.to_path_buf();
        if !dir.is_dir() { anyhow::bail!("The save folder is unavailable: {}", dir.display()); }
        return Ok((dir, None));
    }
    let folder = crate::domain::folder_path_for(settings, Some(source)).map_err(|e| anyhow::anyhow!(e))?;
    if folder.is_dir() { return Ok((folder, None)); }
    let parent = folder.parent();
    let creates_clips = settings.output_folder.as_ref().map(|f| f.value.as_deref() == Some("SourceClips") || f.value.as_deref() == Some("VideosClips")).unwrap_or(false);
    if !creates_clips || parent.map(|p| !p.is_dir()).unwrap_or(true) || folder.is_file() {
        anyhow::bail!("The save folder is unavailable: {}", folder.display());
    }
    Ok((folder.clone(), Some(folder)))
}

/// Publish a temporary file without ever overwriting an existing final name.
/// Uses hard_link (fails atomically when the destination exists) instead of
/// an exists-check + rename race. Returns the published path; picked files
/// keep their exact destination.
pub fn publish_temp(temp: &Path, final_path: &Path, dup: DuplicateSuffix, picked: bool) -> Result<PathBuf> {
    if picked {
        match std::fs::hard_link(temp, final_path) {
            Ok(()) => { let _ = std::fs::remove_file(temp); return Ok(final_path.to_path_buf()); }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => anyhow::bail!("Destination already exists: {}", final_path.display()),
            Err(e) => return Err(e).with_context(|| format!("publish {}", final_path.display())),
        }
    }
    let mut index = 0;
    loop {
        let stem = crate::domain::validate_stem(&final_path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()).map_err(|e| anyhow::anyhow!(e))?;
        let ext = final_path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let number = if index == 0 { String::new() } else { match dup { DuplicateSuffix::Parentheses => format!(" ({index})"), DuplicateSuffix::Underscore => format!("_{index}") } };
        let dest = final_path.parent().unwrap_or(Path::new(".")).join(format!("{stem}{number}{ext}"));
        match std::fs::hard_link(temp, &dest) {
            Ok(()) => { let _ = std::fs::remove_file(temp); return Ok(dest); }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => { index += 1; continue; }
            Err(e) => return Err(e).with_context(|| format!("publish {}", dest.display())),
        }
    }
}

/// C# `SaveHistory.Append`: append one JSONL record; returns a warning on failure.
fn open_history<T>(mut open: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    match open() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
            || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))) => {
            std::thread::sleep(std::time::Duration::from_millis(50));
            open()
        }
        result => result,
    }
}

pub fn append_history(history_dir: &str, source: &str, start_ticks: i64, stop_ticks: i64, path: &str, share: bool) -> Option<String> {
    let dir = Path::new(history_dir);
    if let Err(e) = std::fs::create_dir_all(dir) { return Some(format!("History not saved: {e}")); }
    let file = dir.join("history.json");
    let record = serde_json::json!({"source": source, "start": start_ticks, "stop": stop_ticks, "path": path, "share": share});
    let line = serde_json::to_string(&record).unwrap_or_default();
    match open_history(|| std::fs::OpenOptions::new().create(true).append(true).open(&file)) {
        Ok(mut f) => { use std::io::Write; match writeln!(f, "{line}") { Ok(_) => None, Err(e) => Some(format!("History not saved: {e}")) } }
        Err(e) => Some(format!("History not saved: {e}")),
    }
}

/// C# `ExportDetails.Describe` preview (no ffmpeg run).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPreview {
    pub mode: SaveMode,
    pub main_estimate: Option<FileSizeEstimate>,
    pub trim_estimate: Option<FileSizeEstimate>,
    pub warnings: Vec<String>,
    pub commands: Vec<String>,
    pub trim_tracks: Vec<u32>,
    pub share_tracks: Vec<u32>,
    pub main_format: Option<String>,
    pub share_input: Option<ShareInput>,
    pub target_pass: Option<TargetSizePass>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareInput {
    pub container: VideoExtension,
    pub video_index: u32,
    pub video_bitrate_bps: Option<i64>,
    pub audio_options: String,
}

pub fn preview_export(settings: &AdvancedSaveSettings, media: &MediaFacts, start: i64, stop: i64, crop: Option<&CropRegion>) -> ExportPreview {
    let mut warnings = Vec::new();
    let mut commands = Vec::new();
    let mode = settings.mode();
    let duration = stop - start;
    let mut trim_estimate = None;
    let mut share_estimate = None;
    let mut share_input = None;
    let mut target_pass = None;
    if start > 0 && crop.is_none() {
        if mode != SaveMode::Trim { warnings.push("Copied video can start at the preceding keyframe.".into()); }
        else if mode == SaveMode::Trim { warnings.push("The trim can start at the preceding keyframe.".into()); }
    }
    // Actual planned names/paths (same tokens as the real save); planning
    // only computes paths and writes nothing.
    let selected: Vec<u32> = media.audio_tracks.iter().filter(|t| settings.audio.includes(t.index)).map(|t| t.index).collect();
    // Trim keeps every audio track; only the share applies the audio subset.
    let trim_tracks = if mode != SaveMode::ShareOnly { media.audio_tracks.iter().map(|t| t.index).collect() } else { Vec::new() };
    // Same duplicate decision as `run_export`: a share identical to the trim
    // is suppressed, so preview must not advertise it.
    let duplicates = RecordingOutputs::new(media.clone()).describe(settings, crop.is_some()).duplicates_main;
    let want_share = mode != SaveMode::Trim && !duplicates;
    let share_tracks = if want_share { selected.clone() } else { Vec::new() };
    match OutputPlan::create(&media.source_path, settings, None, "cc-trim-", "cc-share-", settings.naming.suffix) {
        Err(e) => warnings.push(format!("{e:#}")),
        Ok(plan) => {
            if mode != SaveMode::ShareOnly {
                match build_export_command(media, settings, ExportKind::Trim, start, stop, crop, plan.first.extension, &plan.first.temporary_path, None) {
                    Err(e) => warnings.push(format!("{e:#}")),
                    Ok(args) => {
                        commands.push(format!("ffmpeg {}", args.join(" ")));
                        if crop.is_some() {
                            let tracks: Vec<&AudioTrackInfo> = media.audio_tracks.iter().collect();
                            let mut e = estimate_crop_trim(duration, &tracks);
                            if let Some(w) = e.warning.take() { warnings.push(w); }
                            trim_estimate = Some(e);
                        } else if let Ok(meta) = std::fs::metadata(&media.source_path) {
                            trim_estimate = Some(FileSizeEstimate { bytes: (meta.len() as f64 * (duration as f64 / media.duration_ticks as f64)).round() as i64, warning: None });
                        }
                    }
                }
            }
            if want_share {
                match plan.main_file(settings) {
                    Err(e) => warnings.push(e),
                    Ok(main) => {
                        let target = if settings.target_megabytes.is_some() { preview_target_size(settings, start, stop, media) } else { TargetSizePreview { video_kbps: None, estimate: None, error: None } };
                        if let Some(error) = &target.error {
                            warnings.push(error.clone());
                        } else {
                            let candidate = target.video_kbps.map(|k| TargetSizePass { number: 1, video_kbps: k });
                            let est = if target.video_kbps.is_some() { target.estimate } else { estimate_main_file(settings, start, stop, media) };
                            match build_export_command(media, settings, ExportKind::Share, start, stop, crop, main.extension, &main.temporary_path, candidate) {
                                Err(e) => warnings.push(format!("{e:#}")),
                                Ok(args) => {
                                    commands.push(format!("ffmpeg {}", args.join(" ")));
                                    if let Some(e) = &est { if let Some(w) = &e.warning { warnings.push(w.clone()); } }
                                    share_estimate = est;
                                    target_pass = candidate;
                                    share_input = Some(ShareInput {
                                        container: main.extension,
                                        video_index: media.primary_video_index,
                                        video_bitrate_bps: media.video_bitrate_bps,
                                        audio_options: if settings.audio.mode == AudioMode::Mix { format!("-c:a {} -b:a {}", ContainerRules(settings.share_extension).mix_encoder(), MIX_BITS_PER_SECOND) } else { "-c:a copy".into() },
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    ExportPreview {
        mode,
        main_estimate: share_estimate,
        trim_estimate,
        warnings,
        commands,
        trim_tracks,
        share_tracks,
        main_format: if mode != SaveMode::Trim && share_input.is_some() { Some(ContainerRules(settings.share_extension).mix_format().to_string()) } else { None },
        share_input,
        target_pass,
    }
}
fn estimate_crop_trim(duration: i64, tracks: &[&AudioTrackInfo]) -> FileSizeEstimate {
    let mut rate = CROP_BITRATE_KBPS as f64 * 1000.0;
    let mut warning = None;
    if tracks.iter().any(|t| t.bitrate_bps.map(|b| b <= 0).unwrap_or(true)) {
        warning = Some("The size estimate excludes audio tracks with unknown bitrates.".into());
    }
    rate += tracks.iter().filter_map(|t| t.bitrate_bps).filter(|b| *b > 0).map(|b| b as f64).sum::<f64>();
    FileSizeEstimate { bytes: (rate * duration as f64 / 10_000_000.0 / 8.0).round() as i64, warning }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{NamingSettings, ShareSettings, VideoSettings};

    fn settings() -> AdvancedSaveSettings {
        AdvancedSaveSettings {
            video: VideoSettings { reencode: true, encoder_name: "h264_nvenc".into(), preset: Some("p7".into()), height: None, frame_rate: None, bitrate_kbps: Some(20_000) },
            audio: AudioSelection::for_profile(AudioMode::Mix),
            apply_audio_when_copying_video: false, share: ShareSettings { separate_file: true },
            naming: NamingSettings { trim_template: "<FILENAME> - Trim".into(), share_template: "<FILENAME> - Compressed".into(), suffix: DuplicateSuffix::Parentheses },
            trim_name: None, share_name: None, target_megabytes: None, output_extension: None,
            share_extension: VideoExtension::Mp4, output_folder: None, history_directory: None,
        }
    }
    fn media() -> MediaFacts {
        MediaFacts {
            source_path: "clip.mp4".into(), duration_ticks: 100_000_000, video_codec: "h264".into(),
            video_bitrate_bps: Some(20_000_000), primary_video_index: 0, video_width: 1920, video_height: 1080, video_rotation: 0,
            audio_tracks: vec![AudioTrackInfo { index: 1, bitrate_bps: Some(128_000), channels: Some(2), codec: "aac".into() }],
            subtitle_codecs: vec![],
        }
    }
    #[test]
    fn draft_target_only_when_reencode_and_mix_estimate() {
        let mut d = AdvancedSaveDraft::new(settings(), crate::config::AdvancedSavePreferences::default());
        d.set_target_size(Some("10"));
        assert_eq!(d.settings().target_megabytes, Some(10.0));
        let p = preview_target_size(&d.settings(), 0, 10_000_000, &media());
        assert!(p.video_kbps.is_some() && p.error.is_none() && p.estimate.is_some());
        d.set_target_size(Some("bad"));
        assert_eq!(d.settings().target_megabytes, Some(0.0));
        assert!(preview_target_size(&d.settings(), 0, 10_000_000, &media()).error.is_some());
        d.set_target_size(None);
        assert_eq!(d.settings().target_megabytes, None);
    }
    #[test]
    fn draft_audio_edits_and_name_validation() {
        let mut d = AdvancedSaveDraft::new(settings(), crate::config::AdvancedSavePreferences::default());
        d.load_audio_tracks(&[1]);
        d.set_audio_mode(AudioMode::Selected);
        d.select_audio_tracks(&[1]);
        assert_eq!(d.settings().audio.mode, AudioMode::Selected);
        assert!(d.set_trim_name(Some("  ")).is_err());
        assert!(d.set_trim_name(Some("bad." )).is_err());
        assert!(d.set_trim_name(Some("My Clip")).is_ok());
        assert!(d.set_trim_name(None).is_ok());
        assert_eq!(d.settings().trim_name, None);
    }
    #[test]
    fn estimate_main_uses_mix_aac_rate() {
        let e = estimate_main_file(&settings(), 0, 10_000_000, &media()).unwrap();
        assert_eq!(e.bytes, ((20_000_000.0f64 + 128_000.0) / 8.0).round() as i64);
        assert!(e.warning.is_none());
    }
    #[test]
    fn recording_outputs_counts_and_incompatible_formats() {
        let ro = RecordingOutputs::new(media());
        let s = OutputSummary { file_count: Some(2), duplicates_main: false, incompatible_message: None };
        let _ = s;
        let desc = ro.describe(&settings(), false);
        assert_eq!(desc.file_count, Some(2));
        let mut bad = settings();
        bad.video.encoder_name = "libx264".into();
        bad.share_extension = VideoExtension::WebM; // H.264 encoder is incompatible with WebM
        let desc2 = ro.describe(&bad, false);
        assert!(desc2.file_count.is_none());
        assert!(desc2.incompatible_message.as_ref().map(|m| m.contains("MP4")).unwrap_or(false));
    }
    #[test]
    fn preview_export_tracks_and_commands() {
        let p = preview_export(&settings(), &media(), 10_000_000, 20_000_000, None);
        assert_eq!(p.share_tracks, vec![1]);
        assert_eq!(p.trim_tracks, vec![1]);
        assert!(p.commands.len() == 2);
        assert!(p.warnings.iter().any(|w| w.contains("keyframe")));
        assert_eq!(p.main_format.as_deref(), Some("AAC"));
    }
    #[test]
    fn preview_uses_shared_build_export_command() {
        let p = preview_export(&settings(), &media(), 10_000_000, 20_000_000, None);
        // Shared builder shape: -map_metadata after -i, -progress/-nostats, actual OutputPlan temp paths.
        assert!(p.commands.iter().any(|c| c.contains("-map_metadata 0") && c.contains("-progress pipe:2") && c.contains("-nostats") && c.ends_with("cc-trim-.mp4")), "{:?}", p.commands);
        assert!(p.commands.iter().any(|c| c.ends_with("cc-share-.mp4")), "{:?}", p.commands);
        // Trim without crop copies; share re-encodes with the configured encoder.
        assert!(p.commands.iter().any(|c| c.contains("-c:v copy")));
        assert!(p.commands.iter().any(|c| c.contains("-c:v h264_nvenc")));
        // Crop forces re-encode with a crop filter, on both trim and share.
        let crop = CropRegion { x: 0, y: 0, width: 100, height: 100, is_bt2020: false };
        let p2 = preview_export(&settings(), &media(), 10_000_000, 20_000_000, Some(&crop));
        assert!(p2.commands.iter().filter(|c| c.contains("crop=100:100:0:0") && c.contains("-c:v h264_nvenc")).count() == 2, "{:?}", p2.commands);
    }
    #[test]
    fn preview_share_uses_crop_and_actual_track_index() {
        let mut m = media();
        m.audio_tracks[0].index = 3;
        let crop = CropRegion { x: 0, y: 0, width: 100, height: 100, is_bt2020: false };
        let p = preview_export(&settings(), &m, 10_000_000, 20_000_000, Some(&crop));
        assert_eq!(p.trim_tracks, vec![3]);
        assert_eq!(p.share_tracks, vec![3]);
        // Share command (cc-share-) must carry the crop, not drop it.
        assert!(p.commands.iter().any(|c| c.ends_with("cc-share-.mp4") && c.contains("crop=100:100:0:0")), "{:?}", p.commands);
        assert!(p.share_input.is_some());
    }
    #[test]
    fn preview_surfaces_build_and_target_errors() {
        // Invalid encoder for the container: share build fails visibly, no share claim.
        let mut bad = settings();
        bad.share_extension = VideoExtension::WebM;
        let p = preview_export(&bad, &media(), 10_000_000, 20_000_000, None);
        assert!(p.warnings.iter().any(|w| w.contains("Choose libvpx-vp9")), "{:?}", p.warnings);
        assert_eq!(p.commands.len(), 1); // trim only
        assert!(p.share_input.is_none() && p.main_format.is_none() && p.main_estimate.is_none());
        // Invalid target size: visible error, no share command/estimate.
        let mut targeted = settings();
        targeted.target_megabytes = Some(0.0);
        let p2 = preview_export(&targeted, &media(), 10_000_000, 20_000_000, None);
        assert!(p2.warnings.iter().any(|w| w.contains("positive size")), "{:?}", p2.warnings);
        assert_eq!(p2.commands.len(), 1);
        assert!(p2.share_input.is_none() && p2.main_estimate.is_none() && p2.target_pass.is_none());
        // Inverted range: both builds fail visibly, no commands.
        let p3 = preview_export(&settings(), &media(), 20_000_000, 10_000_000, None);
        assert!(p3.commands.is_empty());
        assert!(p3.warnings.iter().any(|w| w.contains("range must be inside")), "{:?}", p3.warnings);
    }
    #[test]
    fn preview_trim_lists_all_tracks_even_when_share_subset_selected() {
        let mut m = media();
        m.audio_tracks.push(AudioTrackInfo { index: 2, bitrate_bps: Some(128_000), channels: Some(2), codec: "aac".into() });
        let mut s = settings();
        s.audio = AudioSelection { mode: AudioMode::Selected, stream_indices: Some(vec![1]) };
        let p = preview_export(&s, &m, 10_000_000, 20_000_000, None);
        assert_eq!(p.trim_tracks, vec![1, 2]); // trim: all tracks
        assert_eq!(p.share_tracks, vec![1]); // share: selected subset only
    }
    #[test]
    fn preview_suppresses_duplicate_share() {
        // Copied video, all tracks selected, same container: share == trim.
        let mut s = settings();
        s.video.reencode = false;
        s.apply_audio_when_copying_video = true;
        s.audio = AudioSelection { mode: AudioMode::Selected, stream_indices: Some(vec![1]) };
        let p = preview_export(&s, &media(), 10_000_000, 20_000_000, None);
        assert_eq!(p.mode, SaveMode::TrimAndShare);
        assert_eq!(p.commands.len(), 1); // trim only, no duplicate share
        assert!(p.commands[0].ends_with("cc-trim-.mp4"));
        assert!(p.share_input.is_none() && p.main_estimate.is_none() && p.main_format.is_none() && p.share_tracks.is_empty());
        assert_eq!(p.trim_tracks, vec![1]);
    }
    #[test]
    fn output_plan_resolves_templates_and_collision() {
        let dir = std::env::temp_dir().join(format!("cc-plan-test-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        std::fs::write(&src, b"x").unwrap();
        let plan = OutputPlan::create(src.to_str().unwrap(), &settings(), None, "tok1", "tok2", DuplicateSuffix::Parentheses).unwrap();
        assert_eq!(plan.first.full_path.file_name().unwrap(), "clip - Trim.mp4");
        assert!(plan.folder_to_create.is_none());
        let tmp = dir.join("cc-pub-test").join("x.mp4");
        std::fs::create_dir_all(tmp.parent().unwrap()).unwrap();
        std::fs::write(&tmp, b"data").unwrap();
        std::fs::write(&dir.join("x.mp4"), b"old").unwrap();
        let published = publish_temp(&tmp, &dir.join("x.mp4"), DuplicateSuffix::Parentheses, false).unwrap();
        assert_eq!(published.file_name().unwrap(), "x (1).mp4");
        assert_eq!(std::fs::read(&published).unwrap(), b"data");
    }
    #[test]
    fn parity_4_destination() {
        use crate::domain::{SaveFolder, saving_folder};
        let dir = std::env::temp_dir().join(format!("cc-parity4-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        std::fs::write(&src, b"x").unwrap();
        let custom = dir.join("custom");
        std::fs::create_dir_all(&custom).unwrap();
        let check = |folder: Option<SaveFolder>| {
            let mut s = settings();
            s.output_folder = folder;
            let plan = OutputPlan::create(src.to_str().unwrap(), &s, None, "tok1", "tok2", DuplicateSuffix::Parentheses).unwrap();
            assert_eq!(saving_folder(&s, Some(&src)), plan.folder.display().to_string());
            assert_eq!(plan.first.full_path.parent(), Some(plan.folder.as_path()));
            plan
        };
        assert_eq!(check(None).folder, dir);
        assert_eq!(check(Some(SaveFolder::source())).folder, dir);
        let clips = check(Some(SaveFolder::source_clips()));
        assert_eq!(clips.folder, dir.join("Clips"));
        assert!(!clips.folder.exists(), "new Clips must not be created before export");
        assert_eq!(check(Some(SaveFolder::from_path(custom.to_str().unwrap()))).folder, custom);
        // Missing custom folder: plan fails and no folder is created.
        let missing = dir.join("missing");
        let mut bad = settings();
        bad.output_folder = Some(SaveFolder::from_path(missing.to_str().unwrap()));
        assert!(OutputPlan::create(src.to_str().unwrap(), &bad, None, "tok1", "tok2", DuplicateSuffix::Parentheses).is_err());
        assert!(!missing.exists());
        assert!(saving_folder(&bad, Some(&src)).contains("unavailable"));
        // Picked source and picked occupied file are rejected, sentinel unchanged.
        let s = settings();
        assert!(OutputPlan::create(src.to_str().unwrap(), &s, Some(&src), "tok1", "tok2", DuplicateSuffix::Parentheses).is_err());
        let occupied = dir.join("occupied.mp4");
        std::fs::write(&occupied, b"sentinel").unwrap();
        assert!(OutputPlan::create(src.to_str().unwrap(), &s, Some(&occupied), "tok1", "tok2", DuplicateSuffix::Parentheses).is_err());
        assert_eq!(std::fs::read(&occupied).unwrap(), b"sentinel");
        // Picked in another parent: plan lives in that parent, sentinel untouched.
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let sentinel = other.join("keep.txt");
        std::fs::write(&sentinel, b"keep").unwrap();
        let picked = other.join("out.mp4");
        let plan = OutputPlan::create(src.to_str().unwrap(), &s, Some(&picked), "tok1", "tok2", DuplicateSuffix::Parentheses).unwrap();
        assert_eq!(plan.folder, other);
        assert_eq!(plan.first.full_path.parent(), Some(other.as_path()));
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
        assert!(!picked.exists());
    }
    #[test]
    fn parity_4_known_folders() {
        use crate::domain::{SaveFolder, saving_folder};
        let dir = std::env::temp_dir().join(format!("cc-parity4-known-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        std::fs::write(&src, b"x").unwrap();
        for folder in [SaveFolder::videos(), SaveFolder::desktop()] {
            let mut s = settings();
            s.output_folder = Some(folder.clone());
            let display = saving_folder(&s, Some(&src));
            assert!(!display.is_empty() && display != ".", "known folder must not be '.': {display}");
            if display.contains("unavailable") {
                assert!(OutputPlan::create(src.to_str().unwrap(), &s, None, "tok1", "tok2", DuplicateSuffix::Parentheses).is_err());
            } else {
                let plan = OutputPlan::create(src.to_str().unwrap(), &s, None, "tok1", "tok2", DuplicateSuffix::Parentheses).unwrap();
                assert_eq!(display, plan.folder.display().to_string());
            }
        }
    }
    #[test]
    fn edited_names_reject_path_traversal() {
        let mut d = AdvancedSaveDraft::new(settings(), crate::config::AdvancedSavePreferences::default());
        assert!(d.set_trim_name(Some("../outside")).is_err());
        assert!(d.set_share_name(Some("\\absolute")).is_err());
        assert!(d.set_trim_name(Some("CON")).is_err());
        assert!(d.set_trim_name(Some("clip")).is_ok());
        // OutputName construction also validates the stem.
        let name = crate::domain::OutputName { stem: "../bad".into(), used_creation_time: false };
        assert!(name.file_name(".mp4", crate::domain::DuplicateSuffix::Parentheses).is_err());
    }
    #[test]
    fn publish_temp_never_overwrites_existing() {
        let dir = std::env::temp_dir().join(format!("cc-publish-test-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let temp = dir.join("tok.mp4");
        std::fs::write(&temp, b"new").unwrap();
        std::fs::write(&dir.join("x.mp4"), b"old").unwrap();
        let published = publish_temp(&temp, &dir.join("x.mp4"), crate::domain::DuplicateSuffix::Parentheses, false).unwrap();
        assert_eq!(published.file_name().unwrap(), "x (1).mp4");
        assert_eq!(std::fs::read(&dir.join("x.mp4")).unwrap(), b"old");
        assert_eq!(std::fs::read(&published).unwrap(), b"new");
        // Picked destination already exists: hard_link fails, no overwrite.
        let temp2 = dir.join("tok2.mp4");
        std::fs::write(&temp2, b"new2").unwrap();
        assert!(publish_temp(&temp2, &dir.join("x.mp4"), crate::domain::DuplicateSuffix::Parentheses, true).is_err());
        assert_eq!(std::fs::read(&dir.join("x.mp4")).unwrap(), b"old");
    }
    #[test]
    fn from_suffix_accepts_undotted_and_copied_video_preview_without_bitrate() {
        assert_eq!(crate::encoder::VideoExtension::from_suffix("mkv"), Some(crate::encoder::VideoExtension::Mkv));
        assert_eq!(crate::encoder::VideoExtension::from_suffix(".webm"), Some(crate::encoder::VideoExtension::WebM));
        let mut m = media();
        m.video_bitrate_bps = None;
        let mut s = settings();
        s.video.reencode = false; // copied video: judged by codec/container, not bitrate
        s.target_megabytes = Some(10.0);
        let p = preview_target_size(&s, 0, 10_000_000, &m);
        assert!(p.error.is_none() && p.video_kbps.is_some(), "{:?}", p);
        let mut bad = settings();
        bad.video.reencode = false;
        bad.video.encoder_name = "libx264".into();
        bad.share_extension = crate::encoder::VideoExtension::WebM;
        bad.target_megabytes = Some(10.0);
        let p2 = preview_target_size(&bad, 0, 10_000_000, &m);
        assert!(p2.error.is_some(), "copied H.264 to WebM must be rejected");
        // Mix transcodes audio: copy-incompatible opus track is accepted.
        let mut m2 = media();
        m2.audio_tracks[0].codec = "opus".into();
        let mut s3 = settings();
        s3.target_megabytes = Some(10.0);
        let p3 = preview_target_size(&s3, 0, 10_000_000, &m2);
        assert!(p3.error.is_none() && p3.video_kbps.is_some(), "{:?}", p3);
    }
    #[test]
    fn history_retry() {
        for (code, expected) in [(std::io::ErrorKind::WouldBlock, 2), (std::io::ErrorKind::PermissionDenied, 1)] {
            let mut attempts = 0;
            let result = open_history(|| {
                attempts += 1;
                if attempts == 1 { Err(std::io::Error::from(code)) } else { Ok(()) }
            });
            assert_eq!(attempts, expected);
            assert_eq!(result.is_ok(), expected == 2);
        }
    }

    #[test]
    fn history_append_writes_jsonl() {
        let dir = std::env::temp_dir().join("cc-history-test");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(append_history(dir.to_str().unwrap(), "clip.mp4", 0, 10_000_000, "out.mp4", true).is_none());
        let text = std::fs::read_to_string(dir.join("history.json")).unwrap();
        assert!(text.contains("\"share\":true"));
    }
}
