//! Media probing — Rust port of the FFMpegCore/MediaInfoWrapper usage in the
//! C# app. Runs `ffprobe` once and parses JSON output.

use std::process::Command;

use anyhow::{Context as _, Result};
use serde::Deserialize;

use crate::domain::{MediaStreamOptions, StreamTags};

#[derive(Debug, Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    #[serde(default)]
    format: ProbeFormat,
}

#[derive(Debug, Deserialize)]
struct ProbeStream {
    index: u32,
    #[serde(default)]
    codec_type: String,
    #[serde(default)]
    codec_name: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    avg_frame_rate: Option<String>,
    #[serde(default)]
    color_space: Option<String>,
    #[serde(default)]
    bit_rate: Option<String>,
    #[serde(default)]
    channels: Option<u32>,
    #[serde(default)]
    rotation: Option<i32>,
    #[serde(default)]
    side_data_list: Option<Vec<ProbeSideData>>,
    #[serde(default)]
    tags: Option<HashMapTags>,
}

#[derive(Debug, Deserialize)]
struct ProbeSideData {
    #[serde(default)]
    side_data_type: Option<String>,
    #[serde(default)]
    displaymatrix: Option<Vec<i32>>,
    #[serde(default)]
    rotation: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct HashMapTags {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    rotate: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ProbeFormat {
    #[serde(default)]
    duration: Option<String>,
}

/// Per-audio-stream probe facts needed for target-size budgeting.
#[derive(Debug, Clone, Default)]
pub struct AudioProbeInfo {
    pub stream_index: u32,
    pub bitrate_bps: Option<i64>,
    pub channels: Option<u32>,
}

/// Parsed media information for a file (C# `MediaInfoWrapper`).
#[derive(Debug, Clone, Default)]
pub struct MediaInfo {
    /// Duration in ticks (1 tick = 100 ns), matching Flyleaf `Player.Duration`.
    pub duration_ticks: i64,
    pub video_stream: Option<MediaStreamOptions>,
    pub audio_streams: Vec<MediaStreamOptions>,
    pub subtitle_streams: Vec<MediaStreamOptions>,
    /// First video stream's `bit_rate` (ffprobe prints it as a string).
    pub video_bitrate_bps: Option<i64>,
    /// First video stream's rotation, normalized to 0/90/180/270.
    pub video_rotation: i32,
    /// Bitrate/channels per audio stream, keyed by `stream_index`.
    pub audio_probe: Vec<AudioProbeInfo>,
}

impl MediaInfo {
    pub fn duration_ms(&self) -> i64 {
        self.duration_ticks / 10_000
    }
}

fn ffprobe_bin() -> &'static str {
    // Allow overriding for tests/non-standard installs.
    if let Ok(p) = std::env::var("CLIP_CHOPPER_FFPROBE") {
        // SAFETY-free: leak is fine for a process-lifetime constant.
        return Box::leak(p.into_boxed_str());
    }
    if let Some(p) = exe_dir_bin("ffprobe") {
        return p;
    }
    "ffprobe"
}

/// Public accessor used by encoder.rs.
pub fn ffprobe_path() -> &'static str {
    ffprobe_bin()
}

fn ffmpeg_bin() -> &'static str {
    if let Ok(p) = std::env::var("CLIP_CHOPPER_FFMPEG") {
        return Box::leak(p.into_boxed_str());
    }
    if let Some(p) = exe_dir_bin("ffmpeg") {
        return p;
    }
    "ffmpeg"
}

/// Returns `ffmpeg.exe`/`ffprobe.exe` shipped next to the application binary,
/// so a portable Windows package works without touching PATH.
fn exe_dir_bin(name: &str) -> Option<&'static str> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join(format!("{}.exe", name));
    if candidate.is_file() {
        Some(Box::leak(
            candidate.to_string_lossy().into_owned().into_boxed_str(),
        ))
    } else {
        None
    }
}

pub fn ffmpeg_bin_path() -> &'static str {
    ffmpeg_bin()
}

/// Parses the average frame rate string ("24000/1001" or "30/1") into fps.
pub fn parse_fps(avg_frame_rate: &str) -> f64 {
    if let Some((num, den)) = avg_frame_rate.split_once('/') {
        let n: f64 = num.trim().parse().unwrap_or(0.0);
        let d: f64 = den.trim().parse().unwrap_or(1.0);
        if d > 0.0 {
            return n / d;
        }
    }
    avg_frame_rate.trim().parse().unwrap_or(0.0)
}

/// Runs ffprobe on `path` and returns parsed media info.
pub fn probe(path: &str) -> Result<MediaInfo> {
    let mut cmd = Command::new(ffprobe_bin());
    no_window(&mut cmd);
    let out = cmd
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
            path,
        ])
        .output()
        .with_context(|| format!("spawn ffprobe for {path}"))?;
    if !out.status.success() {
        anyhow::bail!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse_probe_json(&out.stdout)
}

/// Parses ffprobe JSON into `MediaInfo`, preserving bitrate/channels/rotation.
/// Extracted from `probe` so tests can feed synthetic JSON without ffprobe.
pub fn parse_probe_json(bytes: &[u8]) -> Result<MediaInfo> {
    let parsed: ProbeOutput = serde_json::from_slice(bytes).context("parse ffprobe json")?;
    let duration_ticks = parsed.format.duration.as_deref().and_then(|d| d.parse::<f64>().ok()).map(|secs| (secs * 10_000_000.0) as i64).unwrap_or(0);
    let mut info = MediaInfo { duration_ticks, ..Default::default() };
    for s in parsed.streams {
        // Compute probe-only facts before `opts` moves fields out of `s`.
        let bitrate_bps = parse_bit_rate(s.bit_rate.as_deref());
        let rotation = stream_rotation(&s);
        let tags = s.tags.as_ref().map(|t| StreamTags { title: t.title.clone(), language: t.language.clone() });
        let opts = MediaStreamOptions {
            stream_index: s.index,
            codec_name: s.codec_name.unwrap_or_default(),
            width: s.width.unwrap_or(0),
            height: s.height.unwrap_or(0),
            average_fps: s.avg_frame_rate.unwrap_or_default(),
            color_space: s.color_space.unwrap_or_default(),
            tags: tags.unwrap_or_default(),
        };
        match s.codec_type.as_str() {
            "video" => {
                if info.video_stream.is_none() {
                    info.video_stream = Some(opts);
                    info.video_bitrate_bps = bitrate_bps;
                    info.video_rotation = rotation;
                }
            }
            "audio" => {
                info.audio_probe.push(AudioProbeInfo { stream_index: s.index, bitrate_bps, channels: s.channels });
                info.audio_streams.push(opts);
            }
            "subtitle" => info.subtitle_streams.push(opts),
            _ => {}
        }
    }
    Ok(info)
}

fn parse_bit_rate(v: Option<&str>) -> Option<i64> {
    v.and_then(|s| s.trim().parse::<i64>().ok()).filter(|b| *b > 0)
}

/// Rotation normalized to 0/90/180/270. Sources, in order: stream `rotation`,
/// `tags.rotate`, side-data `rotation`, then a `Display Matrix` (only the
/// 90/270 distinction matters for swapping dimensions).
fn stream_rotation(s: &ProbeStream) -> i32 {
    let raw = s.rotation.or_else(|| s.tags.as_ref().and_then(|t| t.rotate.as_deref()).and_then(|r| r.trim().parse::<i32>().ok())).or_else(|| s.side_data_list.as_ref().and_then(|d| d.iter().find_map(|e| e.rotation)));
    if let Some(r) = raw {
        let n = ((r % 360) + 360) % 360;
        return if matches!(n, 90 | 180 | 270) { n } else { 0 };
    }
    if let Some(d) = s.side_data_list.as_ref().and_then(|list| list.iter().find(|e| e.side_data_type.as_deref() == Some("Display Matrix"))) {
        if let Some(m) = &d.displaymatrix {
            // Row-major 3x3; 90/270 matrices swap dimensions.
            if m.as_slice() == [0, -1, 0, 1, 0, 0, 0, 0, 1] || m.as_slice() == [0, 1, 0, -1, 0, 0, 0, 0, 1] { return 90; }
            if m.as_slice() == [-1, 0, 0, 0, -1, 0, 0, 0, 1] { return 180; }
        }
    }
    0
}

/// Child processes must never flash a console window (GUI subsystem app).
#[cfg(windows)]
pub fn no_window(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}

#[cfg(not(windows))]
pub fn no_window(_cmd: &mut std::process::Command) {}

/// Audio-track display names in enumeration order (not stream-index
/// order): the first track is `System Sounds` and the second is
/// `Microphone`, with no suffix. Subsequent tracks use the first
/// non-blank `Tags.Title`, else `"Audio Track N"` (N = enumeration
/// position), strip a `"SoundHandle / "` prefix, and append a
/// meaningful language — trimmed, case-insensitive `und` is skipped.
/// The returned index is always the original `stream_index`.
pub fn audio_track_names(info: &MediaInfo) -> Vec<(u32, String)> {
    info.audio_streams
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let name = match i {
                0 => "System Sounds".to_string(),
                1 => "Microphone".to_string(),
                _ => {
                    let mut name = String::new();
                    if let Some(t) = &s.tags.title {
                        if !t.trim().is_empty() {
                            name = t.clone();
                        }
                    }
                    if name.trim().is_empty() {
                        name = format!("Audio Track {}", i + 1);
                    }
                    name = strip_sound_handle(name);
                    if let Some(lang) = &s.tags.language {
                        let lang = lang.trim();
                        if !lang.is_empty() && !lang.eq_ignore_ascii_case("und") {
                            name = format!("{name} ({lang})");
                        }
                    }
                    name
                }
            };
            (s.stream_index, name)
        })
        .collect()
}

/// C#: strip leading `"SoundHandle / "` (14 chars) when present.
pub fn strip_sound_handle(name: String) -> String {
    if let Some(rest) = name.strip_prefix("SoundHandle / ") {
        rest.to_string()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_json_propagates_bitrate_channels_and_rotation() {
        let json = r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"h264","width":1080,"height":1920,"bit_rate":"2000000","rotation":90},{"index":1,"codec_type":"audio","codec_name":"aac","bit_rate":"128000","channels":2}],"format":{"duration":"10.0"}}"#;
        let info = parse_probe_json(json.as_bytes()).unwrap();
        assert_eq!(info.video_bitrate_bps, Some(2_000_000));
        assert_eq!(info.video_rotation, 90);
        assert_eq!(info.audio_probe.len(), 1);
        assert_eq!(info.audio_probe[0].bitrate_bps, Some(128_000));
        assert_eq!(info.audio_probe[0].channels, Some(2));
    }

    #[test]
    fn probe_json_unknown_bitrates_stay_none() {
        let json = r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"h264","width":640,"height":360},{"index":1,"codec_type":"audio","codec_name":"aac"}],"format":{} }"#;
        let info = parse_probe_json(json.as_bytes()).unwrap();
        assert_eq!(info.video_bitrate_bps, None);
        assert_eq!(info.video_rotation, 0);
        assert_eq!(info.audio_probe[0].bitrate_bps, None);
        assert_eq!(info.audio_probe[0].channels, None);
    }

    #[test]
    fn probe_json_rotation_from_tags_and_display_matrix() {
        let tags = r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"h264","width":1080,"height":1920,"tags":{"rotate":"270"}}],"format":{} }"#;
        assert_eq!(parse_probe_json(tags.as_bytes()).unwrap().video_rotation, 270);
        let matrix = r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"h264","width":1080,"height":1920,"side_data_list":[{"side_data_type":"Display Matrix","displaymatrix":[0,-1,0,1,0,0,0,0,1]}]}],"format":{} }"#;
        assert_eq!(parse_probe_json(matrix.as_bytes()).unwrap().video_rotation, 90);
    }

    #[test]
    fn audio_track_names_first_two_fixed_regardless_of_title_or_language() {
        let json = r#"{"streams":[{"index":2,"codec_type":"audio","tags":{"title":"Foo","language":"und"}},{"index":5,"codec_type":"audio","tags":{"title":"Bar","language":"en"}}],"format":{} }"#;
        let info = parse_probe_json(json.as_bytes()).unwrap();
        assert_eq!(audio_track_names(&info), vec![(2, "System Sounds".to_string()), (5, "Microphone".to_string())]);
    }

    #[test]
    fn audio_track_names_noncontiguous_ids_keep_original_stream_index() {
        let json = r#"{"streams":[{"index":2,"codec_type":"audio"},{"index":5,"codec_type":"audio"},{"index":9,"codec_type":"audio","tags":{"title":"Director Cut","language":"en"}}],"format":{} }"#;
        let info = parse_probe_json(json.as_bytes()).unwrap();
        assert_eq!(audio_track_names(&info), vec![(2, "System Sounds".to_string()), (5, "Microphone".to_string()), (9, "Director Cut (en)".to_string())]);
    }

    #[test]
    fn audio_track_names_skips_und_and_keeps_real_languages() {
        let json = r#"{"streams":[{"index":0,"codec_type":"audio"},{"index":1,"codec_type":"audio"},{"index":3,"codec_type":"audio","tags":{"title":"Narration","language":"UND"}},{"index":4,"codec_type":"audio","tags":{"title":"Narration","language":"fr"}},{"index":6,"codec_type":"audio","tags":{"title":"Narration","language":" und "}}],"format":{} }"#;
        let info = parse_probe_json(json.as_bytes()).unwrap();
        assert_eq!(audio_track_names(&info), vec![(0, "System Sounds".to_string()), (1, "Microphone".to_string()), (3, "Narration".to_string()), (4, "Narration (fr)".to_string()), (6, "Narration".to_string())]);
    }

    #[test]
    fn audio_track_names_fallback_uses_enumeration_and_strips_prefix() {
        let json = r#"{"streams":[{"index":0,"codec_type":"audio"},{"index":1,"codec_type":"audio"},{"index":2,"codec_type":"audio","tags":{"title":"SoundHandle / Commentary","language":"en"}},{"index":3,"codec_type":"audio","tags":{"language":"es"}},{"index":4,"codec_type":"audio"}],"format":{} }"#;
        let info = parse_probe_json(json.as_bytes()).unwrap();
        assert_eq!(audio_track_names(&info), vec![(0, "System Sounds".to_string()), (1, "Microphone".to_string()), (2, "Commentary (en)".to_string()), (3, "Audio Track 4 (es)".to_string()), (4, "Audio Track 5".to_string())]);
    }

    #[test]
    fn audio_track_names_zero_and_one_track() {
        let zero = r#"{"streams":[{"index":0,"codec_type":"video"}],"format":{} }"#;
        assert_eq!(audio_track_names(&parse_probe_json(zero.as_bytes()).unwrap()), Vec::<(u32, String)>::new());
        let one = r#"{"streams":[{"index":7,"codec_type":"audio","tags":{"title":"Foo","language":"en"}}],"format":{} }"#;
        assert_eq!(audio_track_names(&parse_probe_json(one.as_bytes()).unwrap()), vec![(7, "System Sounds".to_string())]);
    }
}