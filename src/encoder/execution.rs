//! Advanced Save execution: shared command builder, stream mapping,
//! target-size retry, and safe publication.
//! Preview and save render the same ffmpeg argument list via
//! `build_export_command`; execution runs it verbatim.
//! See /tmp/cc-command.md for the exact calling signature.

use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use crate::domain::{AdvancedSaveSettings, AudioMode, AudioSelection, DuplicateSuffix, SaveMode, SelectionRectangle};
use crate::encoder::{CropRegion, EncodeOutcome, EncodeRequest, TargetSizePass, TargetSizeResult, VideoEncoderChoice, VideoExtension, encode_to_file};
use crate::encoder::container::{ContainerRules, VideoEncoderInfo};
use crate::encoder::planning::{MediaFacts, OutputPlan, PlannedFile, RecordingOutputs, append_history, preview_target_size, resolve_folder};
use crate::encoder::target_size::next_pass;

/// Which output the shared builder is rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    Trim,
    Share,
}

/// Audio indices selected through `AudioSelection::includes`, independently
/// of video encoding. `Mix` with an explicit empty list selects silence.
pub fn audio_selection_indices(selection: &AudioSelection, all: &[u32]) -> Vec<u32> {
    all.iter().copied().filter(|i| selection.includes(*i)).collect()
}

/// Trim stream mapping is independent of the share audio selection:
/// primary video plus every audio track (copied). Subtitles/data are
/// preserved by the `-map 0` mapping in `build_export_command`.
pub fn trim_mapping(media: &MediaFacts, settings: &AdvancedSaveSettings) -> Vec<u32> {
    let _ = settings;
    let mut out = vec![media.primary_video_index];
    out.extend(media.audio_indices());
    out
}

/// Share audio codec/filter args for the included tracks. Copy/Selected
/// preserve the codec (`-c:a copy`); Mix converts to AAC/Opus at
/// `-b:a 128000`, with an `amix` filter when more than one track mixes.
/// Returns no audio args when nothing is included.
pub fn share_audio_arg(settings: &AdvancedSaveSettings, audio_tracks: &[u32]) -> Vec<String> {
    let included = audio_selection_indices(&settings.audio, audio_tracks);
    if included.is_empty() {
        return Vec::new();
    }
    match settings.audio.mode {
        AudioMode::Copy | AudioMode::Selected => vec!["-c:a".into(), "copy".into()],
        AudioMode::Mix => {
            let mut out = Vec::new();
            if included.len() > 1 {
                let inputs: Vec<String> = included.iter().map(|i| format!("[0:{i}]")).collect();
                out.push("-filter_complex".into());
                out.push(format!("{}{}amix=inputs={}:duration=longest[aout]", inputs.join(""), "", included.len()));
            }
            out.push("-c:a".into());
            out.push(ContainerRules(settings.share_extension).mix_encoder().into());
            out.push("-b:a".into());
            out.push("128000".into());
            out
        }
    }
}

fn time_arg_ticks(ticks: i64) -> String {
    let total_micros = ticks / 10;
    let h = total_micros / 3_600_000_000;
    let m = (total_micros / 60_000_000) % 60;
    let s = (total_micros / 1_000_000) % 60;
    let us = total_micros % 1_000_000;
    format!("{h:02}:{m:02}:{s:02}.{us:06}")
}

/// Preset string valid for the encoder family, else the family default.
fn preset_string(encoder: &str, preset: Option<&str>) -> String {
    let valid = preset.map(|p| VideoEncoderInfo::from_name(encoder).map(|e| e.presets().contains(&p)).unwrap_or(false)).unwrap_or(false);
    if valid { preset.unwrap().to_string() } else {
        VideoEncoderInfo::from_name(encoder).map(|e| e.default_preset(&crate::encoder::VideoPresets::default()).to_string()).unwrap_or_else(|| "medium".to_string())
    }
}

/// Numeric preset value for the legacy `EncodeRequest` (family-aware:
/// NVENC `pN` → N, VP9 numeric → itself, x26x name → 1..=10).
fn preset_value(encoder: &str, preset: Option<&str>) -> u32 {
    let p = preset_string(encoder, preset);
    if let Some(n) = p.strip_prefix('p') { return n.parse().unwrap_or(7); }
    match p.parse::<u32>() { Ok(n) => return n, _ => {} }
    match p.as_str() {
        "ultrafast" => 1, "superfast" => 2, "veryfast" => 3, "faster" => 4,
        "fast" => 5, "medium" => 6, "slow" => 7, "slower" => 8,
        "veryslow" => 9, "placebo" => 10, _ => 7,
    }
}

/// Shared ffmpeg argument builder for preview and save. Returns the full
/// argument list (without the `ffmpeg` binary name) for `temp_path`,
/// which must already have the container suffix so ffmpeg infers the muxer.
/// Pass `pass` for target-size shares; the first pass is what preview shows.
pub fn build_export_command(
    media: &MediaFacts,
    settings: &AdvancedSaveSettings,
    kind: ExportKind,
    start_ticks: i64,
    stop_ticks: i64,
    crop: Option<&CropRegion>,
    extension: VideoExtension,
    temp_path: &Path,
    pass: Option<TargetSizePass>,
) -> Result<Vec<String>> {
    if start_ticks < 0 || stop_ticks <= start_ticks {
        anyhow::bail!("range must be inside the recording");
    }
    if let Some(c) = crop {
        if !c.has_pixels() { anyhow::bail!("crop area must contain at least one complete 2 × 2 pixel block"); }
    }
    let mut args: Vec<String> = Vec::new();
    args.push("-ss".into()); args.push(time_arg_ticks(start_ticks));
    if stop_ticks > 0 { args.push("-to".into()); args.push(time_arg_ticks(stop_ticks)); }
    args.push("-i".into()); args.push(media.source_path.clone());
    args.push("-map_metadata".into()); args.push("0".into());

    // A crop forces re-encode even for a copied-video share, otherwise
    // the crop filter would be dropped and the video exported uncropped.
    let reencode = match kind {
        ExportKind::Trim => crop.is_some(),
        ExportKind::Share => crop.is_some() || settings.video_for_export().reencode,
    };
    let (encoder, kbps) = if reencode {
        let (name, rate) = match kind {
            ExportKind::Trim => ("h264_nvenc".to_string(), 20_000),
            ExportKind::Share => {
                let v = settings.video_for_export();
                let rate = pass.map(|p| p.video_kbps).unwrap_or_else(|| v.bitrate_kbps.map(|k| k as i32).unwrap_or(20_000));
                (v.encoder_name.clone(), rate)
            }
        };
        if let Some(err) = ContainerRules(extension).encoder_error(&name) { anyhow::bail!(err); }
        (name, rate)
    } else { (String::new(), 0) };

    // Video codec + family preset option + filters.
    if !reencode {
        args.push("-c:v".into()); args.push("copy".into());
    } else {
        args.push("-c:v".into()); args.push(encoder.clone());
        let info = VideoEncoderInfo::from_name(&encoder);
        let preset = preset_string(&encoder, settings.video.preset.as_deref());
        args.push(info.map(|e| e.preset_option()).unwrap_or("-preset").into());
        args.push(preset);
        args.push("-b:v".into()); args.push(format!("{kbps}k"));
        let mut vf: Vec<String> = Vec::new();
        if let Some(c) = crop { vf.push(c.crop_argument()); }
        if kind == ExportKind::Share {
            let v = settings.video_for_export();
            if let Some(h) = v.height { vf.push(format!("scale=-2:{h}")); }
            if let Some(f) = v.frame_rate { vf.push(format!("fps={f}")); }
        }
        if crop.map(|c| c.is_bt2020).unwrap_or(false) {
            vf.push("zscale=transfer=linear".into());
            vf.push("tonemap=tonemap=hable".into());
            vf.push("zscale=transfer=bt709:primaries=bt709:matrix=bt709".into());
        }
        if !vf.is_empty() { args.push("-vf".into()); args.push(vf.join(",")); }
    }

    // Audio: trim copies every audio track regardless of the share
    // selection; share converts only for Mix, independently of whether
    // video is copied or re-encoded.
    let audio_args = match kind {
        ExportKind::Trim => {
            if media.audio_indices().is_empty() { Vec::new() } else { vec!["-c:a".into(), "copy".into()] }
        }
        ExportKind::Share => share_audio_arg(settings, &media.audio_indices()),
    };
    // Input seeking may otherwise retain copied packets before the first encoded picture.
    if reencode && kind == ExportKind::Trim {
        args.extend(["-copypriorss".into(), "0".into()]);
    } else if reencode && settings.audio.mode != AudioMode::Mix && !audio_args.is_empty() {
        args.extend(["-copypriorss:a".into(), "0".into()]);
    }
    args.extend(audio_args);
    if kind == ExportKind::Trim {
        // `-map 0` preserves video, every audio track, subtitles and data.
        args.extend(["-map".into(), "0".into(), "-c:s".into(), "copy".into()]);
    } else {
        let included = audio_selection_indices(&settings.audio, &media.audio_indices());
        args.push("-map".into()); args.push(format!("0:{}", media.primary_video_index));
        let is_mix_multi = settings.audio.mode == AudioMode::Mix && included.len() > 1;
        if is_mix_multi {
            args.push("-map".into()); args.push("[aout]".into());
        } else {
            for idx in &included { args.push("-map".into()); args.push(format!("0:{idx}")); }
        }
    }

    args.push("-y".into());
    args.push("-progress".into()); args.push("pipe:2".into());
    args.push("-nostats".into());
    args.push(temp_path.to_string_lossy().into_owned());
    Ok(args)
}

/// Build the trim ffmpeg request. Reencode with a crop when supplied; copy
/// otherwise. Output is the temporary plan path.
pub fn build_trim_request(
    media: &MediaFacts,
    settings: &AdvancedSaveSettings,
    start_ticks: i64,
    stop_ticks: i64,
    crop: Option<&CropRegion>,
    temp_path: &Path,
) -> EncodeRequest {
    EncodeRequest {
        input: media.source_path.clone(),
        output: temp_path.to_string_lossy().into_owned(),
        start_ticks,
        stop_ticks,
        map_indices: trim_mapping(media, settings),
        video_encoder: if crop.is_some() { VideoEncoderChoice::ReEncode } else { VideoEncoderChoice::KeepAsIs },
        crop: crop.map(|c| SelectionRectangle::new((c.x as f64, c.y as f64), ((c.x + c.width) as f64, (c.y + c.height) as f64))),
        hdr: crop.map(|c| c.is_bt2020).unwrap_or(false),
        reencode_codec: "h264_nvenc".into(),
        reencode_preset: 7,
        reencode_bitrate_kbps: 20_000,
    }
}

/// Build the share ffmpeg request for one target-size pass.
pub fn build_share_request(
    media: &MediaFacts,
    settings: &AdvancedSaveSettings,
    pass: TargetSizePass,
    start_ticks: i64,
    stop_ticks: i64,
    temp_path: &Path,
) -> EncodeRequest {
    let video = settings.video_for_export();
    let mut map_indices = vec![media.primary_video_index];
    map_indices.extend(audio_selection_indices(&settings.audio, &media.audio_indices()));
    EncodeRequest {
        input: media.source_path.clone(),
        output: temp_path.to_string_lossy().into_owned(),
        start_ticks,
        stop_ticks,
        map_indices,
        video_encoder: if video.reencode { VideoEncoderChoice::ReEncode } else { VideoEncoderChoice::KeepAsIs },
        crop: None,
        hdr: false,
        reencode_codec: video.encoder_name.clone(),
        reencode_preset: preset_value(&video.encoder_name, video.preset.as_deref()),
        reencode_bitrate_kbps: pass.video_kbps as u32,
    }
}

/// Validate an edited stem before it reaches `folder.join`. Rejects
/// separators, `..`, absolute paths, trailing dot/space, and reserved names.
pub fn validate_export_stem(stem: &str) -> Result<String, String> {
    if stem.trim().is_empty() { return Err("Enter a file name.".into()); }
    if stem.ends_with('.') || stem.ends_with(' ') { return Err("Remove the trailing period or space.".into()); }
    if stem == ".." || stem.starts_with('/') || stem.starts_with('\\')
        || stem.chars().any(|c| matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*' ) || c.is_control()) {
        return Err("Remove invalid file name characters.".into());
    }
    let upper = stem.to_uppercase();
    let first = upper.split(|c| c == '.' || c == ' ').next().unwrap_or("");
    if matches!(first, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((first.starts_with("COM") || first.starts_with("LPT")) && first.len() == 4 && first.chars().nth(3).map(|c| c.is_ascii_digit() && c != '0').unwrap_or(false)) {
        return Err("Windows reserves this name. Choose another name.".into());
    }
    Ok(stem.to_string())
}

/// Publish via hard link: the destination is created atomically and never
/// replaced. Automatic names retry on collisions; picked destinations fail
/// when already present. Temp and final must share a directory.
pub fn publish_no_replace(temp: &Path, final_path: &Path, dup: DuplicateSuffix, picked: bool) -> Result<PathBuf> {
    if final_path.components().any(|c| matches!(c, Component::ParentDir)) {
        anyhow::bail!("destination escapes its folder: {}", final_path.display());
    }
    if temp.parent() != final_path.parent() {
        anyhow::bail!("temporary and final paths must share a directory");
    }
    let stem = final_path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if stem.is_empty() || stem.contains(['/', '\\']) { anyhow::bail!("invalid destination name: {}", final_path.display()); }
    if picked {
        match std::fs::hard_link(temp, final_path) {
            Ok(()) => { let _ = std::fs::remove_file(temp); Ok(final_path.to_path_buf()) }
            Err(e) => { let _ = std::fs::remove_file(temp); anyhow::bail!("destination already exists or cannot be published: {e}") }
        }
    } else {
        let ext = final_path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let mut index = 0;
        loop {
            let number = if index == 0 { String::new() } else { match dup { DuplicateSuffix::Parentheses => format!(" ({index})"), DuplicateSuffix::Underscore => format!("_{index}") } };
            let dest = final_path.parent().unwrap_or(Path::new(".")).join(format!("{stem}{number}{ext}"));
            match std::fs::hard_link(temp, &dest) {
                Ok(()) => { let _ = std::fs::remove_file(temp); return Ok(dest); }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => index += 1,
                Err(e) => { let _ = std::fs::remove_file(temp); return Err(e).with_context(|| format!("publish {}", dest.display())); }
            }
        }
    }
}

/// Result of a target-size attempt.
#[derive(Debug, Clone)]
pub struct TargetSizeAttempt {
    pub pass: TargetSizePass,
    pub temporary_path: PathBuf,
    pub actual_bytes: i64,
    pub result: TargetSizeResult,
}
impl TargetSizeAttempt {
    pub fn within_limit(&self) -> bool { !self.result.exceeds_limit() }
}

/// A target-size retry run (C# `TargetSizeAttempts` + `ClipExport` loop).
pub struct TargetSizeRetry<'a> {
    settings: &'a AdvancedSaveSettings,
    media: &'a MediaFacts,
    start_ticks: i64,
    stop_ticks: i64,
    limit_bytes: i64,
    initial_pass: TargetSizePass,
    encoder: fn(&EncodeRequest) -> Result<EncodeOutcome>,
}

fn destination_dir(settings: &AdvancedSaveSettings, source_path: &str) -> Result<(PathBuf, Option<PathBuf>)> {
    resolve_folder(Path::new(source_path), settings, None)
}

impl<'a> TargetSizeRetry<'a> {
    pub fn new(settings: &'a AdvancedSaveSettings, media: &'a MediaFacts, start_ticks: i64, stop_ticks: i64, limit_bytes: i64, initial_pass: TargetSizePass) -> Self {
        Self { settings, media, start_ticks, stop_ticks, limit_bytes, initial_pass, encoder: |req| encode_to_file(req, |_| {}) }
    }
    pub fn with_encoder(settings: &'a AdvancedSaveSettings, media: &'a MediaFacts, start_ticks: i64, stop_ticks: i64, limit_bytes: i64, initial_pass: TargetSizePass, encoder: fn(&EncodeRequest) -> Result<EncodeOutcome>) -> Self {
        Self { settings, media, start_ticks, stop_ticks, limit_bytes, initial_pass, encoder }
    }

    /// Runs passes until within limit or 3 attempts; keeps the smallest file.
    /// Failed, zero-byte, and losing attempts are cleaned up.
    pub fn run(&self) -> Result<Vec<TargetSizeAttempt>> {
        let mut attempts = Vec::new();
        let mut pass = Some(self.initial_pass);
        while let Some(p) = pass {
            let temp = self.temp_for(p.number)?;
            let request = build_share_request(self.media, self.settings, p, self.start_ticks, self.stop_ticks, &temp);
            let outcome = (self.encoder)(&request);
            let outcome = match outcome {
                Ok(o) => o,
                Err(e) => { let _ = std::fs::remove_file(&temp); return Err(e).with_context(|| format!("target-size pass {}", p.number)); }
            };
            if !outcome.ok { let _ = std::fs::remove_file(&temp); anyhow::bail!("target-size pass {} failed", p.number); }
            let actual = std::fs::metadata(&temp).with_context(|| format!("measure {}", temp.display()))?.len() as i64;
            if actual == 0 { let _ = std::fs::remove_file(&temp); anyhow::bail!("target-size pass {} produced an empty file", p.number); }
            let result = TargetSizeResult { limit_bytes: self.limit_bytes, actual_bytes: actual, attempt: p.number };
            attempts.push(TargetSizeAttempt { pass: p, temporary_path: temp, actual_bytes: actual, result });
            pass = next_pass(p, actual, self.limit_bytes);
        }
        if let Some(winner) = attempts.iter().min_by_key(|a| a.actual_bytes) {
            for a in &attempts {
                if a.temporary_path != winner.temporary_path { let _ = std::fs::remove_file(&a.temporary_path); }
            }
        }
        Ok(attempts)
    }
    fn temp_for(&self, number: i32) -> Result<PathBuf> {
        let (dir, folder_to_create) = destination_dir(self.settings, &self.media.source_path)?;
        if let Some(folder) = folder_to_create {
            std::fs::create_dir_all(&folder).with_context(|| format!("create folder {}", folder.display()))?;
        }
        let suffix = self.settings.share_extension.suffix();
        for counter in 0..1000 {
            let candidate = dir.join(format!("cc-pass{number}-{}-{counter}{suffix}", std::process::id()));
            if std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate).is_ok() {
                return Ok(candidate);
            }
        }
        anyhow::bail!("could not allocate an exclusive temporary file for pass {}", number)
    }
    pub fn smallest<'b>(&self, attempts: &'b [TargetSizeAttempt]) -> Option<&'b TargetSizeAttempt> {
        attempts.iter().min_by_key(|a| a.actual_bytes)
    }
}

/// Publish the winning temporary file under the final plan path.
pub fn publish_winner(attempt: &TargetSizeAttempt, final_path: &Path, picked: bool) -> Result<PathBuf> {
    publish_no_replace(&attempt.temporary_path, final_path, crate::domain::DuplicateSuffix::Parentheses, picked)
}

/// Report the published file's byte size.
pub fn report_published(path: &Path, attempts: &[TargetSizeAttempt]) -> Result<i64> {
    let _ = attempts;
    Ok(std::fs::metadata(path).with_context(|| format!("measure {}", path.display()))?.len() as i64)
}

/// Allocate a freshly exclusive temp file in `dir` with the container suffix.
fn allocate_temp(dir: &Path, extension: VideoExtension, token: &str) -> Result<PathBuf> {
    for counter in 0..1000 {
        let candidate = dir.join(format!("{}{}-{}{}", token, std::process::id(), counter, extension.suffix()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("allocate temp {}", candidate.display())),
        }
    }
    anyhow::bail!("could not allocate an exclusive temporary file in {}", dir.display())
}

/// Cancellation result: `Cancelled` prefix, carrying any published lines.
fn cancelled_report(lines: &[String]) -> Result<String> {
    Ok(if lines.is_empty() { "Cancelled".into() } else { format!("Cancelled: {}", lines.join("\n")) })
}
fn is_cancelled_error(e: &anyhow::Error) -> bool {
    format!("{e:#}").starts_with("Cancelled")
}

/// Poll `try_wait` until the child exits, killing it when `cancel` is set.
/// The caller sets `done` only after this returns, so the watcher stays
/// alive while polling instead of blocking on a plain `wait`.
fn wait_child_cancellable(child: &Arc<Mutex<Child>>, cancel: &AtomicBool) -> Result<std::process::ExitStatus> {
    loop {
        let mut c = child.lock().map_err(|e| anyhow::anyhow!("lock ffmpeg: {e}"))?;
        if cancel.load(Ordering::Relaxed) {
            let _ = c.kill();
        }
        let waited = c.try_wait().context("wait ffmpeg")?;
        drop(c);
        if let Some(status) = waited {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Run one built ffmpeg command verbatim, reporting `out_time_ms` progress.
/// A watcher polls `cancel` independently of stderr consumption, so a
/// stalled ffmpeg is killed and reaped promptly instead of waiting for
/// another stderr line.
fn run_built_command(args: &[String], cancel: &AtomicBool, progress: &impl Fn(f64), start: i64, stop: i64) -> Result<String> {
    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("Cancelled");
    }
    let mut child = Command::new(crate::media::ffmpeg_bin_path());
    crate::media::no_window(&mut child);
    let mut child = child.args(args).stderr(Stdio::piped()).stdout(Stdio::null()).spawn().context("spawn ffmpeg")?;
    let total = (stop - start).max(1);
    let stderr = child.stderr.take().context("ffmpeg stderr")?;
    let child = Arc::new(Mutex::new(child));
    let done = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            loop {
                if done.load(Ordering::Relaxed) { break; }
                if cancel.load(Ordering::Relaxed) {
                    // Never block on the child mutex: the main thread may
                    // hold it while waiting, so retry instead of killing
                    // only after stderr has already closed.
                    if let Ok(mut c) = child.try_lock() { let _ = c.kill(); break; }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let mut log = String::new();
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            log.push_str(&line);
            log.push('\n');
            if let Some(v) = line.strip_prefix("out_time_ms=") {
                if let Ok(us) = v.trim().parse::<i64>() {
                    progress((us as f64 * 10.0 / total as f64).clamp(0.0, 1.0));
                }
            }
            if cancel.load(Ordering::Relaxed) {
                if let Ok(mut c) = child.lock() { let _ = c.kill(); }
                break;
            }
        }
        let status_result = wait_child_cancellable(&child, cancel);
        done.store(true, Ordering::Relaxed);
        let status = status_result?;
        if cancel.load(Ordering::Relaxed) {
            anyhow::bail!("Cancelled");
        }
        if !status.success() {
            anyhow::bail!("ffmpeg failed:\n{log}");
        }
        Ok(log)
    })
}

fn record_history(settings: &AdvancedSaveSettings, media: &MediaFacts, start: i64, stop: i64, published: &Path, share: bool, lines: &mut Vec<String>) {
    if let Some(dir) = &settings.history_directory {
        lines.extend(append_history(dir, &media.source_path, start, stop, &published.to_string_lossy(), share));
    }
}

/// Run one non-target output through `build_export_command`, publish it
/// without clobbering, and record history.
fn run_single_output(
    media: &MediaFacts,
    settings: &AdvancedSaveSettings,
    kind: ExportKind,
    start: i64,
    stop: i64,
    crop: Option<&CropRegion>,
    final_path: &Path,
    picked: bool,
    dup: DuplicateSuffix,
    extension: VideoExtension,
    token: &str,
    cancel: &AtomicBool,
    progress: &impl Fn(f64),
) -> Result<(PathBuf, i64)> {
    let parent = final_path.parent().unwrap_or(Path::new("."));
    let temp = allocate_temp(parent, extension, token)?;
    let result = (|| -> Result<()> {
        let args = build_export_command(media, settings, kind, start, stop, crop, extension, &temp, None)?;
        run_built_command(&args, cancel, progress, start, stop)?;
        let bytes = std::fs::metadata(&temp).with_context(|| format!("measure {}", temp.display()))?.len();
        if bytes == 0 {
            anyhow::bail!("export produced an empty file: {}", temp.display());
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    let published = publish_no_replace(&temp, final_path, dup, picked)?;
    let bytes = std::fs::metadata(&published).with_context(|| format!("measure {}", published.display()))?.len() as i64;
    Ok((published, bytes))
}

/// Run a target-size share through successive `build_export_command` passes,
/// keeping the smallest attempt and publishing it without clobbering.
fn run_target_share(
    media: &MediaFacts,
    settings: &AdvancedSaveSettings,
    start: i64,
    stop: i64,
    crop: Option<&CropRegion>,
    final_path: &Path,
    picked: bool,
    cancel: &AtomicBool,
    progress: &impl Fn(f64),
) -> Result<(PathBuf, i64, i64, i32)> {
    let preview = preview_target_size(settings, start, stop, media);
    if let Some(err) = preview.error {
        anyhow::bail!("{err}");
    }
    let initial = preview.video_kbps.ok_or_else(|| anyhow::anyhow!("target size has no initial video bitrate"))?;
    let limit_bytes = (settings.target_megabytes.ok_or_else(|| anyhow::anyhow!("target size not set"))? * 1_000_000.0) as i64;
    let parent = final_path.parent().unwrap_or(Path::new("."));
    let mut attempts: Vec<TargetSizeAttempt> = Vec::new();
    let mut pass = Some(TargetSizePass { number: 1, video_kbps: initial });
    while let Some(p) = pass {
        if cancel.load(Ordering::Relaxed) {
            for a in &attempts {
                let _ = std::fs::remove_file(&a.temporary_path);
            }
            anyhow::bail!("Cancelled");
        }
        let temp = allocate_temp(parent, settings.share_extension, &format!("cc-pass{}", p.number))?;
        let result = (|| -> Result<i64> {
            let args = build_export_command(media, settings, ExportKind::Share, start, stop, crop, settings.share_extension, &temp, Some(p))?;
            run_built_command(&args, cancel, progress, start, stop)?;
            let bytes = std::fs::metadata(&temp).with_context(|| format!("measure {}", temp.display()))?.len() as i64;
            if bytes == 0 {
                anyhow::bail!("target-size pass {} produced an empty file", p.number);
            }
            Ok(bytes)
        })();
        match result {
            Ok(actual) => {
                attempts.push(TargetSizeAttempt { pass: p, temporary_path: temp, actual_bytes: actual, result: TargetSizeResult { limit_bytes, actual_bytes: actual, attempt: p.number } });
                pass = next_pass(p, actual, limit_bytes);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&temp);
                for a in &attempts {
                    let _ = std::fs::remove_file(&a.temporary_path);
                }
                return Err(e).with_context(|| format!("target-size pass {}", p.number));
            }
        }
    }
    let winner = attempts.iter().min_by_key(|a| a.actual_bytes).ok_or_else(|| anyhow::anyhow!("no target-size attempts"))?;
    for a in &attempts {
        if a.temporary_path != winner.temporary_path {
            let _ = std::fs::remove_file(&a.temporary_path);
        }
    }
    let published = publish_winner(winner, final_path, picked)?;
    let actual = report_published(&published, &attempts)?;
    Ok((published, actual, limit_bytes, winner.pass.number))
}

pub fn prepare_export(
    media: &MediaFacts,
    settings: &AdvancedSaveSettings,
    start: i64,
    stop: i64,
    crop: Option<&CropRegion>,
    picked: Option<&Path>,
) -> Result<(OutputPlan, Option<PlannedFile>, AdvancedSaveSettings)> {
    if start < 0 || stop <= start || stop > media.duration_ticks {
        anyhow::bail!("range must be inside the recording");
    }
    if let Some(c) = crop {
        c.ensure_usable()?;
    }
    let plan = OutputPlan::create(&media.source_path, settings, picked, "cc-trim-", "cc-share-", settings.naming.suffix)?;
    let mut resolved = settings.clone();
    let mode = settings.mode();
    if mode == SaveMode::ShareOnly {
        resolved.share_extension = plan.first.extension;
    } else {
        resolved.output_extension = Some(plan.first.extension);
    }
    let settings = &resolved;
    let summary = RecordingOutputs::new(media.clone()).describe(settings, crop.is_some());
    if let Some(reason) = summary.incompatible_message { anyhow::bail!(reason); }
    let duplicates = summary.duplicates_main;
    let want_trim = mode != SaveMode::ShareOnly;
    let want_share = mode != SaveMode::Trim && !duplicates;

    // Validate the share (and resolve its plan) BEFORE any trim runs.
    let second: Option<PlannedFile> = if want_share {
        let second = plan.main_file(settings).map_err(|e| anyhow::anyhow!(e))?;
        let dummy = second.full_path.parent().unwrap_or(Path::new(".")).join(format!("cc-validate{}", second.extension.suffix()));
        if settings.target_megabytes.is_some() {
            if !settings.video.reencode {
                anyhow::bail!("target size requires re-encoding");
            }
            let preview = preview_target_size(settings, start, stop, media);
            if let Some(err) = preview.error {
                anyhow::bail!("{err}");
            }
            let initial = preview.video_kbps.ok_or_else(|| anyhow::anyhow!("target size has no initial video bitrate"))?;
            build_export_command(media, settings, ExportKind::Share, start, stop, crop, second.extension, &dummy, Some(TargetSizePass { number: 1, video_kbps: initial }))?;
        } else {
            build_export_command(media, settings, ExportKind::Share, start, stop, crop, second.extension, &dummy, None)?;
        }
        Some(second)
    } else {
        None
    };
    if want_trim {
        let dummy = plan.first.full_path.parent().unwrap_or(Path::new(".")).join(format!("cc-validate{}", plan.first.extension.suffix()));
        build_export_command(media, settings, ExportKind::Trim, start, stop, crop, plan.first.extension, &dummy, None)?;
    }

    Ok((plan, second, resolved))
}

/// Real export entrypoint: plan and validate (share before trim), then run
/// trim and/or share through `build_export_command` directly. Publishing
/// never clobbers; failed/cancelled temps are cleaned up, and a published
/// trim is preserved if the share then fails. Returns a report naming each
/// published path (and, for target-size shares, the actual size and limit).
pub fn run_export(
    media: &MediaFacts,
    settings: &AdvancedSaveSettings,
    start: i64,
    stop: i64,
    crop: Option<&CropRegion>,
    picked: Option<&Path>,
    cancel: &AtomicBool,
    progress: impl Fn(f64),
) -> Result<String> {
    if cancel.load(Ordering::Relaxed) {
        return cancelled_report(&[]);
    }
    let (plan, second, resolved) = prepare_export(media, settings, start, stop, crop, picked)?;
    let settings = &resolved;
    if let Some(folder) = &plan.folder_to_create {
        std::fs::create_dir_all(folder).with_context(|| format!("create folder {}", folder.display()))?;
    }
    let mut lines: Vec<String> = Vec::new();
    if settings.mode() != SaveMode::ShareOnly {
        if cancel.load(Ordering::Relaxed) {
            return cancelled_report(&lines);
        }
        match run_single_output(media, settings, ExportKind::Trim, start, stop, crop, &plan.first.full_path, plan.first.picked, plan.duplicate_suffix, plan.first.extension, "cc-trim-", cancel, &progress) {
            Ok((published, bytes)) => {
                lines.push(format!("Trim: {} ({bytes} bytes)", published.display()));
                record_history(settings, media, start, stop, &published, false, &mut lines);
            }
            Err(e) if cancel.load(Ordering::Relaxed) || is_cancelled_error(&e) => return cancelled_report(&lines),
            Err(e) => return Err(e),
        }
    }
    if let Some(second) = second {
        if cancel.load(Ordering::Relaxed) {
            return cancelled_report(&lines);
        }
        let result = if settings.target_megabytes.is_some() {
            run_target_share(media, settings, start, stop, crop, &second.full_path, second.picked, cancel, &progress).map(|(published, actual, limit, pass_number)| (format!("Share: {} (actual {actual} bytes, limit {limit} bytes, pass {pass_number})", published.display()), published))
        } else {
            run_single_output(media, settings, ExportKind::Share, start, stop, crop, &second.full_path, second.picked, plan.duplicate_suffix, second.extension, "cc-share-", cancel, &progress).map(|(published, bytes)| (format!("Share: {} ({bytes} bytes)", published.display()), published))
        };
        match result {
            Ok((line, published)) => {
                lines.push(line);
                record_history(settings, media, start, stop, &published, true, &mut lines);
            }
            Err(e) if cancel.load(Ordering::Relaxed) || is_cancelled_error(&e) => return cancelled_report(&lines),
            Err(e) => return Err(e),
        }
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{AdvancedSaveSettings, AudioMode, AudioSelection, NamingSettings, ShareSettings, VideoSettings};
    use crate::encoder::planning::MediaFacts;

    fn settings() -> AdvancedSaveSettings {
        AdvancedSaveSettings {
            video: VideoSettings { reencode: true, encoder_name: "libx264".into(), preset: Some("medium".into()), height: None, frame_rate: None, bitrate_kbps: Some(1000) },
            audio: AudioSelection::for_profile(AudioMode::Mix),
            apply_audio_when_copying_video: false,
            share: ShareSettings { separate_file: true },
            naming: NamingSettings { trim_template: "<FILENAME> - Trim".into(), share_template: "<FILENAME> - Compressed".into(), suffix: crate::domain::DuplicateSuffix::Parentheses },
            trim_name: None, share_name: None, target_megabytes: Some(10.0), output_extension: None,
            share_extension: VideoExtension::Mp4, output_folder: None, history_directory: None,
        }
    }
    fn media() -> MediaFacts {
        MediaFacts {
            source_path: "/tmp/test.mp4".into(), duration_ticks: 100_000_000, video_codec: "h264".into(),
            video_bitrate_bps: Some(20_000_000), primary_video_index: 0, video_width: 1920, video_height: 1080, video_rotation: 0,
            audio_tracks: vec![
                crate::encoder::planning::AudioTrackInfo { index: 1, bitrate_bps: Some(128_000), channels: Some(2), codec: "aac".into() },
                crate::encoder::planning::AudioTrackInfo { index: 2, bitrate_bps: Some(128_000), channels: Some(2), codec: "aac".into() },
            ],
            subtitle_codecs: vec![],
        }
    }
    #[test]
    fn audio_selection_uses_includes() {
        let mix_all = AudioSelection::for_profile(AudioMode::Mix);
        assert_eq!(audio_selection_indices(&mix_all, &[1, 2]), vec![1, 2]);
        let mix_silent = AudioSelection { mode: AudioMode::Mix, stream_indices: Some(Vec::new()) };
        assert_eq!(audio_selection_indices(&mix_silent, &[1, 2]), Vec::<u32>::new());
        let sel = AudioSelection { mode: AudioMode::Selected, stream_indices: Some(vec![2]) };
        assert_eq!(audio_selection_indices(&sel, &[1, 2]), vec![2]);
    }
    #[test]
    fn share_request_uses_pass_bitrate_and_all_audio_when_copying() {
        let mut s = settings();
        s.video.reencode = false;
        let req = build_share_request(&media(), &s, TargetSizePass { number: 1, video_kbps: 500 }, 0, 10_000_000, Path::new("/tmp/p1.mp4"));
        assert_eq!(req.map_indices, vec![0, 1, 2]);
        assert_eq!(req.video_encoder, VideoEncoderChoice::KeepAsIs);
        let req2 = build_share_request(&media(), &settings(), TargetSizePass { number: 1, video_kbps: 500 }, 0, 10_000_000, Path::new("/tmp/p1.mp4"));
        assert_eq!(req2.reencode_bitrate_kbps, 500);
        assert_eq!(req2.reencode_preset, 6);
        assert_eq!(req2.output, "/tmp/p1.mp4");
    }
    #[test]
    fn copied_tracks_start_at_mark() {
        let crop = CropRegion { width: 80, height: 80, x: 10, y: 10, is_bt2020: false };
        let mut s = settings();
        s.audio = AudioSelection::for_profile(AudioMode::Copy);
        let build = |kind, crop| build_export_command(&media(), &s, kind, 100, 10_000_000, crop, VideoExtension::Mp4, Path::new("out.mp4"), None).unwrap();
        assert!(build(ExportKind::Share, None).windows(2).any(|w| w == ["-copypriorss:a", "0"]));
        assert!(build(ExportKind::Trim, Some(&crop)).windows(2).any(|w| w == ["-copypriorss", "0"]));
        assert!(!build(ExportKind::Trim, None).iter().any(|a| a.starts_with("-copypriorss")));
    }

    #[test]
    fn builder_crop_forces_reencode_for_copied_share() {
        let mut s = settings();
        s.video.reencode = false; // copied-video share, but crop must apply
        let crop = CropRegion { width: 80, height: 80, x: 10, y: 10, is_bt2020: false };
        let args = build_export_command(&media(), &s, ExportKind::Share, 0, 10_000_000, Some(&crop), VideoExtension::Mp4, Path::new("/tmp/out.mp4"), None).unwrap();
        assert!(args.iter().any(|a| a == "-c:v" && args[args.iter().position(|x| x == "-c:v").unwrap() + 1] == "libx264"), "args: {args:?}");
        assert!(args.iter().any(|a| a.contains("crop=80:80:10:10")), "args: {args:?}");
        assert!(args.iter().any(|a| a == "-vf"), "args: {args:?}");
    }
    #[test]
    fn trim_maps_all_streams_independently_of_share_selection() {
        let mut s = settings();
        s.audio = AudioSelection { mode: AudioMode::Selected, stream_indices: Some(vec![2]) }; // share picks only track 2
        let req = build_trim_request(&media(), &s, 0, 10_000_000, None, Path::new("/tmp/t.mp4"));
        assert_eq!(req.map_indices, vec![0, 1, 2], "trim keeps every audio track");
        let args = build_export_command(&media(), &s, ExportKind::Trim, 0, 10_000_000, None, VideoExtension::Mp4, Path::new("/tmp/t.mp4"), None).unwrap();
        assert!(args.iter().any(|a| a == "-map" && args[args.iter().position(|x| x == "-map").unwrap() + 1] == "0"), "trim must map all streams: {args:?}");
        assert!(args.iter().any(|a| a == "-c:a"), "trim copies audio: {args:?}");
    }
    #[test]
    fn trim_request_copies_when_no_crop() {
        let req = build_trim_request(&media(), &settings(), 0, 10_000_000, None, Path::new("/tmp/t.mp4"));
        assert_eq!(req.video_encoder, VideoEncoderChoice::KeepAsIs);
        assert_eq!(req.map_indices, vec![0, 1, 2]);
    }
    #[test]
    fn builder_preserves_family_preset_and_mix() {
        let mut s = settings();
        s.video.encoder_name = "libvpx-vp9".into(); s.video.preset = Some("4".into()); s.share_extension = VideoExtension::WebM;
        let args = build_export_command(&media(), &s, ExportKind::Share, 0, 10_000_000, None, VideoExtension::WebM, Path::new("/tmp/out.webm"), Some(TargetSizePass { number: 1, video_kbps: 500 })).unwrap();
        assert!(args.iter().any(|a| a.as_str() == "-cpu-used") && args.iter().any(|a| a.as_str() == "4"));
        assert!(args.iter().any(|a| a.as_str() == "libopus"));
        assert!(args.iter().any(|a| a.as_str() == "128000"));
        assert!(args.iter().any(|a| a.contains("amix=inputs=2")));
        let mut s2 = settings(); s2.target_megabytes = None; s2.video.height = Some(720); s2.video.frame_rate = Some(30);
        let args2 = build_export_command(&media(), &s2, ExportKind::Share, 0, 10_000_000, None, VideoExtension::Mp4, Path::new("/tmp/out.mp4"), None).unwrap();
        assert!(args2.iter().any(|a| a.as_str() == "scale=-2:720,fps=30"));
    }
    #[test]
    fn builder_mix_silence_has_no_audio() {
        let mut s = settings();
        s.audio = AudioSelection { mode: AudioMode::Mix, stream_indices: Some(Vec::new()) };
        let args = build_export_command(&media(), &s, ExportKind::Share, 0, 10_000_000, None, VideoExtension::Mp4, Path::new("/tmp/out.mp4"), None).unwrap();
        assert!(!args.iter().any(|a| a.as_str() == "-c:a"));
        assert_eq!(args.iter().filter(|a| a.as_str() == "-map").count(), 1);
    }
    #[test]
    fn validate_stem_rejects_escape() {
        assert!(validate_export_stem("../outside").is_err());
        assert!(validate_export_stem("a/b").is_err());
        assert!(validate_export_stem("good name").is_ok());
    }
    fn fresh_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{tag}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    #[test]
    fn publish_no_replace_retries_and_never_overwrites() {
        let dir = fresh_dir("cc-pub-noreplace");
        std::fs::write(dir.join("x.mp4"), b"old").unwrap();
        std::fs::write(dir.join("tmp.mp4"), b"new").unwrap();
        let p = publish_no_replace(&dir.join("tmp.mp4"), &dir.join("x.mp4"), DuplicateSuffix::Parentheses, false).unwrap();
        assert_eq!(p.file_name().unwrap(), "x (1).mp4");
        assert_eq!(std::fs::read(dir.join("x.mp4")).unwrap(), b"old");
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert!(!dir.join("tmp.mp4").exists());
        std::fs::write(dir.join("picked.mp4"), b"old").unwrap();
        std::fs::write(dir.join("tmp2.mp4"), b"new").unwrap();
        assert!(publish_no_replace(&dir.join("tmp2.mp4"), &dir.join("picked.mp4"), DuplicateSuffix::Parentheses, true).is_err());
        assert_eq!(std::fs::read(dir.join("picked.mp4")).unwrap(), b"old");
    }
    #[test]
    fn retry_keeps_smallest_and_retries_when_over() {
        let settings = settings();
        let src = std::env::temp_dir().join("cc-retry-src.mp4");
        let mut m = media();
        m.source_path = src.to_string_lossy().into_owned();
        let retry = TargetSizeRetry::with_encoder(&settings, &m, 0, 10_000_000, 10_000_000, TargetSizePass { number: 1, video_kbps: 1000 }, |req| {
            let p = req.output.clone();
            let size = if p.contains("pass1") { 20_000_000 } else { 9_000_000 };
            std::fs::write(&p, vec![0u8; size])?;
            Ok(EncodeOutcome { ok: true, log: String::new() })
        });
        let attempts = retry.run().unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[1].pass.video_kbps, 500);
        assert_eq!(retry.smallest(&attempts).unwrap().actual_bytes, 9_000_000);
        assert!(std::fs::metadata(&attempts[1].temporary_path).is_ok());
    }
    #[test]
    fn retry_rejects_zero_byte_and_cleans_up() {
        let settings = settings();
        let mut m = media();
        m.source_path = std::env::temp_dir().join("cc-retry0-src.mp4").to_string_lossy().into_owned();
        let retry = TargetSizeRetry::with_encoder(&settings, &m, 0, 10_000_000, 10_000_000, TargetSizePass { number: 1, video_kbps: 1000 }, |req| {
            std::fs::write(&req.output, vec![])?;
            Ok(EncodeOutcome { ok: true, log: String::new() })
        });
        assert!(retry.run().is_err());
    }
    #[test]
    fn retry_stops_after_three_passes() {
        let settings = settings();
        let mut m = media();
        m.source_path = std::env::temp_dir().join("cc-retry3-src.mp4").to_string_lossy().into_owned();
        let retry = TargetSizeRetry::with_encoder(&settings, &m, 0, 10_000_000, 10_000_000, TargetSizePass { number: 1, video_kbps: 1000 }, |req| {
            std::fs::write(&req.output, vec![0u8; 20_000_000])?;
            Ok(EncodeOutcome { ok: true, log: String::new() })
        });
        let attempts = retry.run().unwrap();
        assert_eq!(attempts.iter().map(|a| a.pass.number).collect::<Vec<_>>(), vec![1, 2, 3]);
    }

    // ── Real FFmpeg tests: explicit CLIP_CHOPPER_FFMPEG/CLIP_CHOPPER_FFPROBE
    // override; fixture generation failure panics instead of silently skipping.
    fn make_silent_source(dir: &Path, name: &str, audio_tracks: u32) -> PathBuf {
        make_silent_source_sized(dir, name, audio_tracks, 1, 320, 240)
    }
    // Sized variant: a short/small source finishes before ffmpeg flushes
    // intermediate `-progress` lines, so progress-driven cancellation
    // triggers only on the final line of each run. Long/large sources
    // emit `out_time_ms` values below and above 0.5 within each run.
    fn make_silent_source_sized(dir: &Path, name: &str, audio_tracks: u32, duration_secs: u32, width: u32, height: u32) -> PathBuf {
        let src = dir.join(name);
        let mut cmd = std::process::Command::new(crate::media::ffmpeg_bin_path());
        cmd.args(["-hide_banner", "-y", "-f", "lavfi", "-i", &format!("testsrc=duration={duration_secs}:size={width}x{height}:rate=30")]);
        for _ in 0..audio_tracks {
            cmd.args(["-f", "lavfi", "-i", "anullsrc=channel_layout=stereo:sample_rate=44100"]);
        }
        cmd.args(["-map", "0:v"]);
        for i in 1..=audio_tracks { cmd.args(["-map", &format!("{i}:a")]); }
        cmd.args(["-c:v", "libx264"]);
        for _ in 0..audio_tracks { cmd.args(["-c:a", "aac"]); }
        cmd.args(["-shortest", &src.to_string_lossy()]);
        let out = cmd.output().expect("ffmpeg fixture generation must run");
        assert!(out.status.success() && src.exists(), "ffmpeg fixture generation failed: {}", String::from_utf8_lossy(&out.stderr));
        src
    }
    fn run_ffmpeg(args: &[String]) -> bool {
        std::process::Command::new(crate::media::ffmpeg_bin_path()).args(args).output().map(|o| o.status.success()).unwrap_or(false)
    }
    fn probe_stream_count(path: &Path, codec_type: &str) -> Option<(usize, String)> {
        let p = path.to_string_lossy().into_owned();
        // `stream=audio,codec_name` lists every stream's codec; filter on the
        // codec_type field (`stream=codec_type,codec_name`) so video streams
        // are not counted as audio.
        let out = std::process::Command::new(crate::media::ffprobe_path())
            .args(["-v", "error", "-show_entries", "stream=codec_type,codec_name", "-of", "csv=p=0", p.as_str()])
            .output().ok()?;
        // ffprobe emits the two fields in codec_name,codec_type order;
        // accept either order and take the non-type field as the codec.
        let codecs: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let fields: Vec<&str> = l.trim().split(',').map(|f| f.trim()).collect();
                if !fields.iter().any(|f| *f == codec_type) { return None; }
                fields.into_iter().find(|f| *f != codec_type).map(|c| c.to_string())
            })
            .collect();
        Some((codecs.len(), codecs.join(",")))
    }
    #[test]
    fn real_ffmpeg_webm_opus_mix_two_silent_tracks() {
        let dir = fresh_dir("cc-real-webm-mix");
        let src = make_silent_source(&dir, "silent.mp4", 2);
        let mut m = media(); m.source_path = src.to_string_lossy().into_owned();
        let mut s = settings();
        s.video.encoder_name = "libvpx-vp9".into(); s.video.preset = Some("4".into());
        s.share_extension = VideoExtension::WebM;
        s.audio = AudioSelection::for_profile(AudioMode::Mix);
        let out = dir.join("share.webm");
        let args = build_export_command(&m, &s, ExportKind::Share, 0, 10_000_000, None, VideoExtension::WebM, &out, Some(TargetSizePass { number: 1, video_kbps: 500 })).unwrap();
        assert!(run_ffmpeg(&args), "ffmpeg args: {args:?}");
        assert!(out.exists() && std::fs::metadata(&out).unwrap().len() > 0);
        assert_eq!(probe_stream_count(&out, "audio").unwrap().0, 1);
        assert!(probe_stream_count(&out, "audio").unwrap().1.contains("opus"));
        assert!(probe_stream_count(&out, "video").unwrap().1.contains("vp9"));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn real_ffmpeg_copied_video_selected_audio() {
        let dir = fresh_dir("cc-real-copied-selected");
        let src = make_silent_source(&dir, "silent.mp4", 2);
        let mut m = media(); m.source_path = src.to_string_lossy().into_owned();
        let mut s = settings();
        s.video.reencode = false;
        s.audio = AudioSelection { mode: AudioMode::Selected, stream_indices: Some(vec![2]) };
        let out = dir.join("share.mp4");
        let args = build_export_command(&m, &s, ExportKind::Share, 0, 10_000_000, None, VideoExtension::Mp4, &out, None).unwrap();
        assert!(run_ffmpeg(&args), "ffmpeg args: {args:?}");
        assert_eq!(probe_stream_count(&out, "audio").unwrap().0, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn real_ffmpeg_cropped_share_reencode() {
        let dir = fresh_dir("cc-real-cropped");
        let src = make_silent_source(&dir, "silent.mp4", 1);
        let mut m = media(); m.source_path = src.to_string_lossy().into_owned();
        m.audio_tracks = vec![crate::encoder::planning::AudioTrackInfo { index: 1, bitrate_bps: Some(128_000), channels: Some(2), codec: "aac".into() }];
        let s = settings();
        let crop = CropRegion { width: 80, height: 80, x: 10, y: 10, is_bt2020: false };
        let out = dir.join("cropped.mp4");
        let args = build_export_command(&m, &s, ExportKind::Share, 0, 10_000_000, Some(&crop), VideoExtension::Mp4, &out, None).unwrap();
        assert!(run_ffmpeg(&args), "ffmpeg args: {args:?}");
        let dims = std::process::Command::new(crate::media::ffprobe_path())
            .args(["-v", "error", "-show_entries", "stream=width,height", "-of", "csv=p=0", &out.to_string_lossy()]).output().unwrap();
        assert!(String::from_utf8_lossy(&dims.stdout).contains("80,80"), "dims: {}", String::from_utf8_lossy(&dims.stdout));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn real_ffmpeg_cropped_share_with_copied_video_setting() {
        let dir = fresh_dir("cc-real-cropped-copy-share");
        let src = make_silent_source(&dir, "silent.mp4", 1);
        let mut m = media(); m.source_path = src.to_string_lossy().into_owned();
        m.audio_tracks = vec![crate::encoder::planning::AudioTrackInfo { index: 1, bitrate_bps: Some(128_000), channels: Some(2), codec: "aac".into() }];
        let mut s = settings();
        s.video.reencode = false; // crop must still force re-encode
        let crop = CropRegion { width: 80, height: 80, x: 10, y: 10, is_bt2020: false };
        let out = dir.join("cropped.mp4");
        let args = build_export_command(&m, &s, ExportKind::Share, 0, 10_000_000, Some(&crop), VideoExtension::Mp4, &out, None).unwrap();
        assert!(run_ffmpeg(&args), "ffmpeg args: {args:?}");
        let dims = std::process::Command::new(crate::media::ffprobe_path())
            .args(["-v", "error", "-show_entries", "stream=width,height", "-of", "csv=p=0", &out.to_string_lossy()]).output().unwrap();
        assert!(String::from_utf8_lossy(&dims.stdout).contains("80,80"), "dims: {}", String::from_utf8_lossy(&dims.stdout));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn real_ffmpeg_trim_preserves_all_audio() {
        let dir = fresh_dir("cc-real-trim-audio");
        let src = make_silent_source(&dir, "silent.mp4", 2);
        let mut m = media(); m.source_path = src.to_string_lossy().into_owned();
        let args = build_export_command(&m, &settings(), ExportKind::Trim, 0, 10_000_000, None, VideoExtension::Mp4, &dir.join("trim.mp4"), None).unwrap();
        assert!(run_ffmpeg(&args), "ffmpeg args: {args:?}");
        assert_eq!(probe_stream_count(&dir.join("trim.mp4"), "audio").unwrap().0, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run_export_media(src: &Path) -> MediaFacts {
        let mut m = media();
        m.source_path = src.to_string_lossy().into_owned();
        m.duration_ticks = 10_000_000;
        m.video_codec = "h264".into();
        m.video_bitrate_bps = Some(20_000_000);
        m.audio_tracks = vec![crate::encoder::planning::AudioTrackInfo { index: 1, bitrate_bps: Some(128_000), channels: Some(2), codec: "aac".into() }];
        m
    }

    #[test]
    fn real_run_export_trim_and_share_silent_video() {
        let dir = fresh_dir("cc-run-export-trim-share");
        let src = make_silent_source(&dir, "silent.mp4", 1);
        let m = run_export_media(&src);
        let mut s = settings();
        s.history_directory = Some(dir.join("history").to_string_lossy().into_owned());
        let report = run_export(&m, &s, 0, 10_000_000, None, None, &std::sync::atomic::AtomicBool::new(false), |_| {}).unwrap();
        assert!(report.contains("Trim:"), "report: {report}");
        assert!(report.contains("Share:"), "report: {report}");
        let plan = OutputPlan::create(&m.source_path, &s, None, "cc-trim-", "cc-share-", s.naming.suffix).unwrap();
        assert!(plan.first.full_path.exists(), "trim missing: {}", plan.first.full_path.display());
        let main = plan.main_file(&s).unwrap();
        assert!(main.full_path.exists(), "share missing: {}", main.full_path.display());
        assert_eq!(probe_stream_count(&plan.first.full_path, "audio").unwrap().0, 1);
        assert_eq!(probe_stream_count(&main.full_path, "audio").unwrap().0, 1);
        let history = std::fs::read_to_string(dir.join("history").join("history.json")).unwrap();
        assert_eq!(history.lines().count(), 2, "history: {history}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_run_export_target_size_reports_actual() {
        let dir = fresh_dir("cc-run-export-target");
        let src = make_silent_source(&dir, "silent.mp4", 1);
        let m = run_export_media(&src);
        let mut s = settings();
        s.target_megabytes = Some(10.0);
        let report = run_export(&m, &s, 0, 10_000_000, None, None, &std::sync::atomic::AtomicBool::new(false), |_| {}).unwrap();
        assert!(report.contains("actual"), "report: {report}");
        assert!(report.contains("limit 10000000"), "report: {report}");
        let plan = OutputPlan::create(&m.source_path, &s, None, "cc-trim-", "cc-share-", s.naming.suffix).unwrap();
        assert!(plan.first.full_path.exists());
        assert!(plan.main_file(&s).unwrap().full_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_export_validates_share_before_trim() {
        let dir = fresh_dir("cc-run-export-validate");
        let m = run_export_media(&dir.join("silent.mp4"));
        let mut s = settings();
        s.video.encoder_name = "libx264".into();
        s.share_extension = VideoExtension::WebM; // H.264 is incompatible with WebM
        assert!(run_export(&m, &s, 0, 10_000_000, None, None, &std::sync::atomic::AtomicBool::new(false), |_| {}).is_err());
        let plan = OutputPlan::create(&m.source_path, &s, None, "cc-trim-", "cc-share-", s.naming.suffix).unwrap();
        assert!(!plan.first.full_path.exists(), "trim must not run when share is invalid");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_export_cancelled_before_run_creates_nothing() {
        let dir = fresh_dir("cc-run-export-cancel");
        let m = run_export_media(&dir.join("silent.mp4"));
        let s = settings();
        assert_eq!(run_export(&m, &s, 0, 10_000_000, None, None, &std::sync::atomic::AtomicBool::new(true), |_| {}).unwrap(), "Cancelled");
        let plan = OutputPlan::create(&m.source_path, &s, None, "cc-trim-", "cc-share-", s.naming.suffix).unwrap();
        assert!(!plan.first.full_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_built_command_cancel_kills_stalled_ffmpeg_promptly() {
        let dir = fresh_dir("cc-cancel-stalled");
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_thread = cancel.clone();
        std::thread::spawn(move || { std::thread::sleep(std::time::Duration::from_millis(200)); cancel_thread.store(true, Ordering::Relaxed); });
        let started = std::time::Instant::now();
        let args = vec!["-hide_banner".into(), "-y".into(), "-f".into(), "lavfi".into(), "-i".into(), "testsrc=duration=60:size=320x240:rate=30".into(), "-c:v".into(), "libx264".into(), "-progress".into(), "pipe:2".into(), "-nostats".into(), dir.join("stalled.mp4").to_string_lossy().into_owned()];
        let err = run_built_command(&args, &*cancel, &|_| {}, 0, 10_000_000).unwrap_err();
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "cancel must kill ffmpeg without waiting for stderr: {:?}", started.elapsed());
        assert!(format!("{err:#}").starts_with("Cancelled"), "err: {err:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wait_child_cancellable_kills_child_whose_stderr_closed_early() {
        // `exec 2>&-` closes stderr immediately, but `sleep 5` keeps the
        // child alive: a blocking wait here would hang until cancel, and
        // a watcher stopped at stderr EOF would never kill it.
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exec 2>&-; exec sleep 5"])
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let _ = BufReader::new(stderr).lines().count(); // EOF, child still running
        let child = Arc::new(Mutex::new(child));
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_thread = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel_thread.store(true, Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let status = wait_child_cancellable(&child, &cancel).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "cancel must kill and reap early-stderr child promptly: {:?}", started.elapsed());
        assert!(!status.success(), "killed child must not report success");
    }

    #[test]
    fn real_run_export_cancelled_during_share_preserves_trim() {
        let dir = fresh_dir("cc-cancel-during-share");
        // 30s/1280x720 + veryslow share: ffmpeg flushes several progress
        // lines per run (p < 0.5, then >= 0.5), so the crossing below
        // fires during the share, not only on each run's final line.
        let src = make_silent_source_sized(&dir, "silent.mp4", 1, 30, 1280, 720);
        let mut m = run_export_media(&src);
        m.duration_ticks = 300_000_000;
        let mut s = settings();
        s.video.preset = Some("veryslow".into());
        s.target_megabytes = None;
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let seen = std::sync::atomic::AtomicBool::new(false);
        let crossings = std::sync::atomic::AtomicUsize::new(0);
        let report = run_export(&m, &s, 0, 300_000_000, None, None, &cancel, |p| {
            if p < 0.5 { seen.store(false, Ordering::Relaxed); }
            else if !seen.swap(true, Ordering::Relaxed) && crossings.fetch_add(1, Ordering::Relaxed) == 1 { cancel.store(true, Ordering::Relaxed); }
        }).unwrap();
        assert!(report.starts_with("Cancelled:"), "report: {report}");
        assert!(report.contains("Trim:"), "report: {report}");
        let plan = OutputPlan::create(&m.source_path, &s, None, "cc-trim-", "cc-share-", s.naming.suffix).unwrap();
        assert!(plan.first.full_path.exists(), "trim must be preserved: {}", plan.first.full_path.display());
        assert!(!plan.main_file(&s).unwrap().full_path.exists(), "share must not publish");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
