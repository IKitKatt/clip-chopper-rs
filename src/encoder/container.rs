//! C# `VideoExtension`, `ContainerRules`, `VideoEncoder` (#324, #328).
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoExtension {
    Mp4,
    Mkv,
    WebM,
    Mov,
}
impl VideoExtension {
    pub fn all() -> [VideoExtension; 4] { [Self::Mp4, Self::Mkv, Self::WebM, Self::Mov] }
    pub fn suffix(&self) -> &'static str {
        match self { Self::Mp4 => ".mp4", Self::Mkv => ".mkv", Self::WebM => ".webm", Self::Mov => ".mov" }
    }
    pub fn label(&self) -> &'static str {
        match self { Self::Mp4 => "MP4", Self::Mkv => "MKV", Self::WebM => "WebM", Self::Mov => "MOV" }
    }
    pub fn from_suffix(s: &str) -> Option<Self> {
        let bare = s.strip_prefix('.').unwrap_or(s);
        Self::all().into_iter().find(|e| e.suffix().strip_prefix('.').unwrap_or("").eq_ignore_ascii_case(bare))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264, Hevc, Mpeg4, Mpeg2Video, Mjpeg, Vp9, Av1, Vp8, ProRes, DnxHd, DvVideo, Ffv1, Theora, Wmv3, Unknown,
}
pub fn codec_from_name(name: &str) -> VideoCodec {
    match name {
        "h264" => VideoCodec::H264, "hevc" => VideoCodec::Hevc, "mpeg4" => VideoCodec::Mpeg4,
        "mpeg2video" => VideoCodec::Mpeg2Video, "mjpeg" => VideoCodec::Mjpeg, "vp9" => VideoCodec::Vp9,
        "av1" => VideoCodec::Av1, "vp8" => VideoCodec::Vp8, "prores" => VideoCodec::ProRes,
        "dnxhd" => VideoCodec::DnxHd, "dvvideo" => VideoCodec::DvVideo, "ffv1" => VideoCodec::Ffv1,
        "theora" => VideoCodec::Theora, "wmv3" => VideoCodec::Wmv3, _ => VideoCodec::Unknown,
    }
}

/// One FFmpeg encoder the app can configure (C# `VideoEncoder`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoEncoderInfo {
    pub name: &'static str,
    pub codec: VideoCodec,
    pub family: &'static str, // "x26x" | "vpx" | "nvenc"
}
impl VideoEncoderInfo {
    pub fn all() -> Vec<Self> {
        vec![
            Self { name: "libx264", codec: VideoCodec::H264, family: "x26x" },
            Self { name: "libx265", codec: VideoCodec::Hevc, family: "x26x" },
            Self { name: "libvpx-vp9", codec: VideoCodec::Vp9, family: "vpx" },
            Self { name: "h264_nvenc", codec: VideoCodec::H264, family: "nvenc" },
            Self { name: "hevc_nvenc", codec: VideoCodec::Hevc, family: "nvenc" },
            Self { name: "av1_nvenc", codec: VideoCodec::Av1, family: "nvenc" },
        ]
    }
    pub fn from_name(name: &str) -> Option<Self> { Self::all().into_iter().find(|e| e.name == name) }
    pub fn codec_display_name(&self) -> Option<&'static str> {
        match self.codec { VideoCodec::H264 => Some("H.264"), VideoCodec::Hevc => Some("H.265 / HEVC"), VideoCodec::Vp9 => Some("VP9"), VideoCodec::Av1 => Some("AV1"), _ => None }
    }
    pub fn display_name(&self) -> String {
        format!("{} ({})", self.codec_display_name().unwrap_or("Unknown"), if self.is_software() { "CPU" } else { "NVIDIA" })
    }
    pub fn is_software(&self) -> bool { self.family != "nvenc" }
    pub fn preset_option(&self) -> &'static str { if self.family == "vpx" { "-cpu-used" } else { "-preset" } }
    pub fn presets(&self) -> Vec<&'static str> {
        match self.family {
            "x26x" => vec!["ultrafast", "superfast", "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow", "placebo"],
            "vpx" => vec!["5", "4", "3", "2", "1", "0"],
            "nvenc" => vec!["p1", "p2", "p3", "p4", "p5", "p6", "p7"],
            _ => vec![],
        }
    }
    pub fn default_preset(&self, presets: &VideoPresets) -> &'static str {
        match self.family { "x26x" => presets.cpu, "vpx" => "4", "nvenc" => presets.nvenc, _ => "" }
    }
}

/// Preset defaults (C# `VideoPresets`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoPresets {
    pub cpu: &'static str,
    pub nvenc: &'static str,
}
impl Default for VideoPresets {
    fn default() -> Self { Self { cpu: "medium", nvenc: "p7" } }
}

/// Presets for an encoder name (used by domain `VideoSettings::is_valid`).
pub fn presets_for_encoder(name: &str) -> Option<Vec<&'static str>> {
    VideoEncoderInfo::from_name(name).map(|e| e.presets())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerRules(pub VideoExtension);

impl ContainerRules {
    pub fn mix_encoder(&self) -> &'static str { if self.0 == VideoExtension::WebM { "libopus" } else { "aac" } }
    pub fn mix_format(&self) -> &'static str { if self.0 == VideoExtension::WebM { "Opus" } else { "AAC" } }

    pub fn encoder_error(&self, encoder_name: &str) -> Option<String> {
        let required = if self.0 == VideoExtension::WebM { "libvpx-vp9" } else { "libx264" };
        let codec = VideoEncoderInfo::from_name(encoder_name).map(|e| e.codec).unwrap_or(VideoCodec::Unknown);
        if self.supports_video(codec) { None } else {
            Some(format!("Choose {} for {} or select another file type.", required, self.0.label()))
        }
    }
    pub fn video_copy_error(&self, codec_name: Option<&str>) -> Option<String> {
        let codec = codec_name.map(codec_from_name).unwrap_or(VideoCodec::Unknown);
        if self.supports_video(codec) { None } else {
            Some(format!("Cannot copy {} video to {}.", codec_name.unwrap_or("unknown"), self.0.label()))
        }
    }
    pub fn audio_copy_error(&self, codec: Option<&str>, can_mix: bool) -> Option<String> {
        let supported = match codec {
            Some("opus") => self.0 != VideoExtension::Mov,
            Some("vorbis") => matches!(self.0, VideoExtension::WebM | VideoExtension::Mkv),
            Some("aac" | "mp3" | "ac3" | "eac3" | "alac") => self.0 != VideoExtension::WebM,
            Some("flac" | "dts") => matches!(self.0, VideoExtension::Mkv | VideoExtension::Mp4),
            Some("pcm_s16le" | "pcm_s24le" | "pcm_s32le" | "pcm_f32le") => self.0 != VideoExtension::WebM,
            Some("pcm_s16be" | "pcm_s24be" | "pcm_s32be") => matches!(self.0, VideoExtension::Mov | VideoExtension::Mkv),
            Some("wmav2" | "wmav1" | "truehd") => self.0 == VideoExtension::Mkv,
            _ => false,
        };
        if supported { return None; }
        let action = if can_mix {
            format!("Choose another file type or select Mix to convert the audio to {}.", self.mix_format())
        } else { "Choose another trim file type.".into() };
        Some(format!("Cannot copy {} audio to {}. {}", codec.unwrap_or("unknown"), self.0.label(), action))
    }
    pub fn subtitle_copy_error(&self, codec: Option<&str>) -> Option<String> {
        let supported = match codec {
            Some("mov_text") => matches!(self.0, VideoExtension::Mp4 | VideoExtension::Mov),
            Some("webvtt") => matches!(self.0, VideoExtension::WebM | VideoExtension::Mkv),
            Some("ass" | "ssa" | "subrip" | "dvd_subtitle" | "hdmv_pgs_subtitle") => self.0 == VideoExtension::Mkv,
            _ => false,
        };
        if supported { None } else { Some(format!("Cannot copy {} subtitles to {}. Choose another trim file type.", codec.unwrap_or("unknown"), self.0.label())) }
    }
    fn supports_video(&self, codec: VideoCodec) -> bool {
        match codec {
            VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Mpeg4 | VideoCodec::Mpeg2Video | VideoCodec::Mjpeg => self.0 != VideoExtension::WebM,
            VideoCodec::Vp9 | VideoCodec::Av1 => self.0 != VideoExtension::Mov,
            VideoCodec::Vp8 => matches!(self.0, VideoExtension::WebM | VideoExtension::Mkv),
            VideoCodec::ProRes | VideoCodec::DnxHd | VideoCodec::DvVideo => matches!(self.0, VideoExtension::Mov | VideoExtension::Mkv),
            VideoCodec::Ffv1 | VideoCodec::Theora | VideoCodec::Wmv3 => self.0 == VideoExtension::Mkv,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn webm_requires_vp9_and_mix_is_opus() {
        let r = ContainerRules(VideoExtension::WebM);
        assert_eq!(r.mix_encoder(), "libopus");
        assert_eq!(r.mix_format(), "Opus");
        assert!(r.encoder_error("libx264").is_some());
        assert!(r.encoder_error("libvpx-vp9").is_none());
        assert!(r.video_copy_error(Some("h264")).is_some());
        assert!(r.video_copy_error(Some("vp9")).is_none());
    }
    #[test]
    fn mp4_rejects_vp8_and_mov_accepts_pro_res() {
        assert!(ContainerRules(VideoExtension::Mp4).video_copy_error(Some("vp8")).is_some());
        assert!(ContainerRules(VideoExtension::Mov).video_copy_error(Some("prores")).is_none());
        assert!(ContainerRules(VideoExtension::Mp4).audio_copy_error(Some("opus"), false).is_none());
        assert!(ContainerRules(VideoExtension::Mov).audio_copy_error(Some("opus"), true).is_some());
        assert!(ContainerRules(VideoExtension::Mkv).subtitle_copy_error(Some("ass")).is_none());
        assert!(ContainerRules(VideoExtension::Mp4).subtitle_copy_error(Some("ass")).is_some());
    }
    #[test]
    fn encoder_defaults_by_family() {
        let p = VideoPresets::default();
        assert_eq!(VideoEncoderInfo::from_name("libx264").unwrap().default_preset(&p), "medium");
        assert_eq!(VideoEncoderInfo::from_name("libvpx-vp9").unwrap().default_preset(&p), "4");
        assert_eq!(VideoEncoderInfo::from_name("h264_nvenc").unwrap().default_preset(&p), "p7");
        assert_eq!(VideoExtension::from_suffix(".MKV"), Some(VideoExtension::Mkv));
    }
}
