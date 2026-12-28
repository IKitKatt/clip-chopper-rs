//! FFmpeg encoding — Rust port of the C# save path (FFMpegCore 5.5.0 usage).
//!
//! The C# app builds (FFMpegCore 5.5.0 semantics, verified from source):
//!
//!   -ss {start} -to {stop} -hwaccel auto
//!   -init_hw_device opencl=ocl -filter_hw_device ocl -extra_hw_frames 3
//!   -i <file>
//!   -map_metadata 0
//!   -c:v copy | h264_nvenc -preset p7 -b:v 20000k
//!     [-vf crop=w:h:x:y[,format=p010,hwupload,tonemap_opencl=...,hwdownload,format=nv12]]
//!   -c:a copy
//!   -map 0:<stream index> (per selected stream)
//!
//! Linux adaptation: NVIDIA NVENC + OpenCL hw filtering is tried first and
//! falls back to libx264 when unavailable (h264_nvenc/opencl are NVIDIA-only;
//! C# assumes Windows + NVIDIA).

use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::domain::SelectionRectangle;

pub mod crop;
pub mod container;
pub mod target_size;
pub mod planning;
pub mod execution;

pub use crop::CropRegion;
pub use container::{
    ContainerRules, VideoCodec, VideoEncoderInfo, VideoExtension, VideoPresets, codec_from_name, presets_for_encoder,
};
pub use target_size::{FileSizeEstimate, TargetSizeBudget, TargetSizePass, TargetSizeResult, MAX_ATTEMPTS, next_pass};
pub use planning::{
    AdvancedSaveDraft, AudioTrackInfo, ExportPreview, MediaFacts, OutputPlan, OutputSummary, PlannedFile, RecordingOutputs, ShareInput, TargetSizePreview, append_history, estimate_main_file, preview_export, preview_target_size, publish_temp,
};
pub use execution::{
    ExportKind, TargetSizeAttempt, TargetSizeRetry, audio_selection_indices, build_export_command, build_share_request, build_trim_request, publish_winner, report_published, run_export, share_audio_arg, trim_mapping,
};

/// C# `CropArgument` → `crop=w:h:x:y`.
fn crop_argument(rect: &SelectionRectangle) -> String {
    let (x, y) = rect.top_left();
    format!(
        "crop={}:{}:{}:{}",
        rect.width().round() as i64,
        rect.height().round() as i64,
        x.round() as i64,
        y.round() as i64
    )
}

/// C# `ToneMapOpenCLArgument` with tonemap=hable, desat=0, range=pc, format=nv12
/// and defaults threshold=0.2, primaries/transfer/matrix=bt709.
fn tonemap_opencl_argument() -> String {
    "tonemap_opencl=tonemap=hable:desat=0:threshold=0.2:format=nv12:range=pc:primaries=bt709:transfer=bt709:matrix=bt709".to_string()
}

/// FFMpegCore `TimeSpanExtensions.ToLongString`: "hh\\:mm\\:ss\\.fffffff" style.
/// ffmpeg accepts "HH:MM:SS.mmmmmm"; we emit that format for parity.
fn time_arg(ticks: i64) -> String {
    let total_micros = ticks / 10; // ticks (100ns) → microseconds
    let h = total_micros / 3_600_000_000;
    let m = (total_micros / 60_000_000) % 60;
    let s = (total_micros / 1_000_000) % 60;
    let us = total_micros % 1_000_000;
    format!("{h:02}:{m:02}:{s:02}.{us:06}")
}

/// Encoder preference chosen in the (future) Advanced Save dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VideoEncoderChoice {
    /// C# "Keep as is (faster)" — video/audio codec copy.
    #[default]
    KeepAsIs,
    /// C# "Re-encode (slower)" with explicit encoder + preset + bitrate.
    ReEncode,
}

#[derive(Debug, Clone)]
pub struct EncodeRequest {
    pub input: String,
    pub output: String,
    pub start_ticks: i64,
    pub stop_ticks: i64,
    pub map_indices: Vec<u32>,
    pub video_encoder: VideoEncoderChoice,
    pub crop: Option<SelectionRectangle>,
    /// True when the source video stream color space is bt2020 (tonemap path).
    pub hdr: bool,
    /// Advanced-save overrides (ReEncode).
    pub reencode_codec: String,
    pub reencode_preset: u32,
    pub reencode_bitrate_kbps: u32,
}

/// Result of an encode: either success or an error carrying the FFmpeg log
/// (C# `FFMpegException.FFMpegErrorOutput`).
pub struct EncodeOutcome {
    pub ok: bool,
    pub log: String,
}

/// Detect whether NVIDIA NVENC + OpenCL hw devices are usable.
fn nvenc_available() -> bool {
    let mut cmd = Command::new(crate::media::ffmpeg_bin_path());
    crate::media::no_window(&mut cmd);
    let out = cmd.args(["-hide_banner", "-encoders"]).output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains("h264_nvenc"),
        Err(_) => false,
    }
}

/// Build the full argument list for an encode request.
/// `use_hw` adds the NVIDIA/OpenCL hardware pipeline (C# WithHardwareAcceleration
/// + custom -init_hw_device/-filter_hw_device/-extra_hw_frames args).
pub fn build_args(req: &EncodeRequest, use_hw: bool) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    // Input seeking (C# Seek/EndSeek on FFMpegArguments → -ss/-to before -i).
    args.push("-ss".into());
    args.push(time_arg(req.start_ticks));
    if req.stop_ticks > 0 {
        args.push("-to".into());
        args.push(time_arg(req.stop_ticks));
    }
    let use_nvenc =
        req.video_encoder == VideoEncoderChoice::ReEncode
            && req.reencode_codec.contains("nvenc")
            && nvenc_available();
    if use_hw {
        args.push("-hwaccel".into());
        args.push("auto".into());
        args.push("-init_hw_device".into());
        args.push("opencl=ocl".into());
        args.push("-filter_hw_device".into());
        args.push("ocl".into());
        args.push("-extra_hw_frames".into());
        args.push("3".into());
    }
    args.push("-i".into());
    args.push(req.input.clone());
    // -map_metadata is an OUTPUT option: left in the input group ffmpeg
    // aborts the whole encode ("Option map_metadata ... cannot be applied to
    // input url"), so it must follow -i.
    args.push("-map_metadata".into());
    args.push("0".into());

    // Video codec.
    if req.video_encoder == VideoEncoderChoice::KeepAsIs {
        args.push("-c:v".into());
        args.push("copy".into());
    } else if use_nvenc && use_hw {
        args.push("-c:v".into());
        args.push(req.reencode_codec.clone());
        args.push("-preset".into());
        args.push(format!("p{}", req.reencode_preset));
        args.push("-b:v".into());
        args.push(format!("{}k", req.reencode_bitrate_kbps));
        if let Some(rect) = &req.crop {
            let mut vf = vec![crop_argument(rect)];
            if req.hdr {
                // C#: format=p010, hwupload, tonemap_opencl, hwdownload, format=nv12.
                vf.push("format=p010".into());
                vf.push("hwupload".into());
                vf.push(tonemap_opencl_argument());
                vf.push("hwdownload".into());
                vf.push("format=nv12".into());
            }
            args.push("-vf".into());
            args.push(vf.join(","));
        }
    } else {
        // Fallback: libx264 (Linux without NVIDIA).
        args.push("-c:v".into());
        args.push("libx264".into());
        args.push("-preset".into());
        args.push(x264_preset_name(req.reencode_preset).into());
        args.push("-b:v".into());
        args.push(format!("{}k", req.reencode_bitrate_kbps));
        if let Some(rect) = &req.crop {
            let mut vf = vec![crop_argument(rect)];
            if req.hdr {
                vf.push("zscale=transfer=linear".into());
                vf.push("tonemap=tonemap=hable".into());
                vf.push("zscale=transfer=bt709:primaries=bt709:matrix=bt709".into());
            }
            args.push("-vf".into());
            args.push(vf.join(","));
        }
    }

    if req.video_encoder == VideoEncoderChoice::ReEncode {
        args.extend(["-copypriorss:a".into(), "0".into()]);
    }
    // Audio codec.
    args.push("-c:a".into());
    args.push("copy".into());

    // Stream mapping (C# SelectStreams per index). Indices are stream numbers
    // of the single input file, so they must be addressed as "0:{index}"; a
    // bare "1" is parsed as input-file index 1 and fails with "Invalid input
    // file index: 1".
    for idx in &req.map_indices {
        args.push("-map".into());
        args.push(format!("0:{idx}"));
    }

    args.push("-y".into());
    args.push("-progress".into());
    args.push("pipe:2".into());
    args.push("-nostats".into());
    args.push(req.output.clone());
    args
}

/// Fallback map indices when none supplied: all streams of the file (C# maps
/// video + audio + subtitle + data streams).
pub fn all_stream_indices(input: &str) -> Vec<u32> {
    let mut cmd = Command::new(crate::media::ffprobe_path());
    crate::media::no_window(&mut cmd);
    let out = cmd
        .args(["-v", "error", "-show_entries", "stream=index", "-of", "csv=p=0", input])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| l.trim().parse::<u32>().ok())
            .collect(),
        _ => vec![0, 1, 2],
    }
}

/// Runs the encode, reporting progress 0..=1 via `on_progress` (C#
/// NotifyOnProgress). Returns the FFmpeg log text.
pub fn encode(req: &EncodeRequest, on_progress: impl Fn(f64)) -> Result<EncodeOutcome> {
    // Try the hardware (OpenCL/NVENC) path first, then fall back to a plain
    // software encode (C# assumes Windows + NVIDIA; Linux machines may not have it).
    let want_hw = req.video_encoder == VideoEncoderChoice::ReEncode
        && (req.crop.is_some() || req.reencode_codec.contains("nvenc"));
    let attempts: Vec<bool> = if want_hw { vec![true, false] } else { vec![false] };

    let attempt = |use_hw: bool| -> Result<EncodeOutcome> {
        let args = build_args(req, use_hw);
        let mut child = Command::new(crate::media::ffmpeg_bin_path());
        crate::media::no_window(&mut child);
        let mut child = child
            .args(&args)
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .context("spawn ffmpeg")?;

        let total = (req.stop_ticks - req.start_ticks).max(1);
        let stderr = child.stderr.take().unwrap();
        let mut log = String::new();
        let reader = BufReader::new(stderr);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            log.push_str(&line);
            log.push('\n');
            if let Some(v) = line.strip_prefix("out_time_ms=") {
                if let Ok(us) = v.trim().parse::<i64>() {
                    // out_time_ms is microseconds; total is in ticks (0.1µs).
                    let frac = (us as f64) * 10.0 / (total as f64);
                    on_progress(frac.clamp(0.0, 1.0));
                }
            }
        }
        let status = child.wait()?;
        Ok(EncodeOutcome { ok: status.success(), log })
    };

    let mut last = attempt(attempts[0])?;
    for &use_hw in attempts.iter().skip(1) {
        if last.ok {
            break;
        }
        last = attempt(use_hw)?;
    }
    Ok(last)
}

/// C#: on failure the output file is deleted.
pub fn encode_to_file(req: &EncodeRequest, on_progress: impl Fn(f64)) -> Result<EncodeOutcome> {
    let outcome = encode(req, on_progress)?;
    if !outcome.ok {
        let _ = std::fs::remove_file(&req.output);
    }
    Ok(outcome)
}

/// C# FFMpegCore `WithVideoBitrate(20000)` → "-b:v 20000k" (kbps).
pub fn default_bitrate_kbps() -> u32 {
    20000
}

/// Map a numeric preset (1..=10, C# NVENC `-preset pN`) to an x264 preset name
/// for the software fallback path.
pub fn x264_preset_name(n: u32) -> &'static str {
    match n.clamp(1, 10) {
        1 => "ultrafast",
        2 => "superfast",
        3 => "veryfast",
        4 => "faster",
        5 => "fast",
        6 => "medium",
        7 => "slow",
        8 => "slower",
        9 => "veryslow",
        _ => "placebo",
    }
}

/// C# `-preset p7` default for NVENC re-encode.
pub fn default_preset() -> u32 {
    7
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_req() -> EncodeRequest {
        EncodeRequest {
            input: "in.mp4".to_string(),
            output: "out.mp4".to_string(),
            start_ticks: 10_000_000, // 1 s in 100 ns ticks
            stop_ticks: 30_000_000,  // 3 s
            map_indices: vec![0, 1],
            video_encoder: VideoEncoderChoice::KeepAsIs,
            crop: None,
            hdr: false,
            reencode_codec: String::new(),
            reencode_preset: 7,
            reencode_bitrate_kbps: 20_000,
        }
    }

    /// Regression: -map_metadata in the input group makes ffmpeg abort with
    /// "Option map_metadata ... cannot be applied to input url" — no output
    /// at all. It must follow -i.
    #[test]
    fn map_metadata_is_an_output_option_after_input() {
        let args = build_args(&test_req(), false);
        let i = args.iter().position(|a| a == "-i").expect("-i present");
        let m = args
            .iter()
            .position(|a| a == "-map_metadata")
            .expect("-map_metadata present");
        assert!(m > i, "-map_metadata must follow -i: {args:?}");
        assert_eq!(args[m + 1], "0");
    }

    /// Regression: bare stream indices are parsed as input-file indices;
    /// "-map 1" fails with "Invalid input file index: 1" on a single input.
    #[test]
    fn stream_maps_address_streams_of_input_zero() {
        let args = build_args(&test_req(), false);
        let mut i = 0;
        let mut seen = 0;
        while let Some(pos) = args[i..].iter().position(|a| a == "-map") {
            let pos = i + pos;
            assert_eq!(args[pos + 1], format!("0:{}", seen));
            seen += 1;
            i = pos + 2;
        }
        assert_eq!(seen, 2);
    }

    /// Seeking options belong to the input group (before -i).
    #[test]
    fn trim_options_precede_input() {
        let args = build_args(&test_req(), false);
        let i = args.iter().position(|a| a == "-i").unwrap();
        let ss = args.iter().position(|a| a == "-ss").unwrap();
        let to = args.iter().position(|a| a == "-to").unwrap();
        assert!(ss < i && to < i);
        assert_eq!(args[ss + 1], "00:00:01.000000");
        assert_eq!(args[to + 1], "00:00:03.000000");
    }

    /// "Keep as is" copies both streams (lossless trim, the C# default).
    #[test]
    fn keep_as_is_copies_streams() {
        let args = build_args(&test_req(), false);
        let cv = args.iter().position(|a| a == "-c:v").unwrap();
        let ca = args.iter().position(|a| a == "-c:a").unwrap();
        assert_eq!(args[cv + 1], "copy");
        assert_eq!(args[ca + 1], "copy");
    }

    /// Real FFmpeg synthetic silent-video trim (gated: skips when the binary fails).
    #[test]
    fn real_ffmpeg_synthetic_silent_video_trim() {
        let dir = std::env::temp_dir().join("cc-real-ffmpeg-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("silent.mp4");
        let gen = std::process::Command::new(crate::media::ffmpeg_bin_path())
            .args(["-hide_banner", "-y", "-f", "lavfi", "-i", "testsrc=duration=1:size=320x240:rate=30", "-f", "lavfi", "-i", "anullsrc=channel_layout=stereo:sample_rate=44100", "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-c:a", "aac", "-shortest", &src.to_string_lossy()])
            .output();
        let Ok(gen) = gen else { return }; // ffmpeg unavailable in this environment
        if !gen.status.success() || !src.exists() { return; }
        let out = dir.join("trim.mp4");
        let req = EncodeRequest {
            input: src.to_string_lossy().into_owned(),
            output: out.to_string_lossy().into_owned(),
            start_ticks: 0, stop_ticks: 10_000_000, map_indices: vec![0, 1],
            video_encoder: VideoEncoderChoice::KeepAsIs, crop: None, hdr: false,
            reencode_codec: String::new(), reencode_preset: 7, reencode_bitrate_kbps: 20000,
        };
        let outcome = encode_to_file(&req, |_| {}).unwrap();
        assert!(outcome.ok, "ffmpeg log: {}", outcome.log);
        assert!(out.exists() && std::fs::metadata(&out).unwrap().len() > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn time_arg_formats_100ns_ticks() {
        assert_eq!(time_arg(10_000_000), "00:00:01.000000");
        assert_eq!(time_arg(30_000_000), "00:00:03.000000");
        assert_eq!(time_arg(0), "00:00:00.000000");
    }
}

