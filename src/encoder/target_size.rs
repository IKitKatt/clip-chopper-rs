//! C# `TargetSizeBudget` / `TargetSizeAttempts` (#310, #313, #337, #338).
use crate::encoder::VideoExtension;

/// Predicted file size (C# `FileSizeEstimate`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSizeEstimate {
    pub bytes: i64,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetSizePass {
    pub number: i32,
    pub video_kbps: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetSizeResult {
    pub limit_bytes: i64,
    pub actual_bytes: i64,
    pub attempt: i32,
}
impl TargetSizeResult {
    pub fn exceeds_limit(&self) -> bool { self.actual_bytes > self.limit_bytes }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSizeBudget {
    pub limit_bytes: i64,
    pub minimum_bytes: i64,
    pub video_kbps: Option<i32>,
}

impl TargetSizeBudget {
    pub const BYTES_PER_MEGABYTE: i64 = 1_000_000;

    pub fn require_video_kbps(&self) -> anyhow::Result<i32> {
        if self.video_kbps.filter(|k| *k > 0).is_none() || self.limit_bytes <= 0 {
            anyhow::bail!("Choose a size of at least {} MB.", format_minimum(self.minimum_bytes));
        }
        Ok(self.video_kbps.unwrap())
    }

    /// Reserves audio + a container margin (2% Mp4/Mov, 3% Mkv/WebM), then
    /// solves the video rate. `None` audio rate = unknown bitrate (error).
    pub fn calculate(
        megabytes: f64,
        duration_ticks: i64,
        container: VideoExtension,
        audio_rates_bps: &[Option<i64>],
    ) -> anyhow::Result<Self> {
        if !(megabytes >= 1.0 / Self::BYTES_PER_MEGABYTE as f64 && megabytes <= i64::MAX as f64 / Self::BYTES_PER_MEGABYTE as f64) {
            anyhow::bail!("Choose a size between 1 byte and the maximum file size.");
        }
        if duration_ticks <= 0 {
            anyhow::bail!("Duration must be positive.");
        }
        let mut audio: i128 = 0;
        for rate in audio_rates_bps {
            let Some(r) = rate.filter(|r| *r > 0) else {
                anyhow::bail!("Choose a known bitrate for each audio track.");
            };
            audio += r as i128;
        }
        let margin_percent: i128 = if matches!(container, VideoExtension::Mkv | VideoExtension::WebM) { 3 } else { 2 };
        let payload_per_byte: i128 = 8 * (100 - margin_percent) * 10_000_000; // ticks/sec
        let scaled_duration: i128 = duration_ticks as i128 * 100;
        let minimum_i128 = ((audio + 1000) * scaled_duration + payload_per_byte - 1) / payload_per_byte;
        if minimum_i128 > i64::MAX as i128 {
            anyhow::bail!("The audio exceeds the file size range.");
        }
        let minimum = minimum_i128 as i64;
        let limit = (megabytes * Self::BYTES_PER_MEGABYTE as f64) as i64;
        if limit < minimum {
            return Ok(Self { limit_bytes: limit, minimum_bytes: minimum, video_kbps: None });
        }
        let total_rate = (limit as i128) * payload_per_byte / scaled_duration;
        let video_kbps_i128 = (total_rate - audio) / 1000;
        if video_kbps_i128 > i32::MAX as i128 {
            anyhow::bail!("Choose a smaller size for this duration.");
        }
        Ok(Self { limit_bytes: limit, minimum_bytes: minimum, video_kbps: Some(video_kbps_i128 as i32) })
    }
}

pub const MAX_ATTEMPTS: i32 = 3;

/// Next retry pass (C# `TargetSizeAttempts.NextPass`): scale by limit/actual.
pub fn next_pass(pass: TargetSizePass, actual_bytes: i64, limit_bytes: i64) -> Option<TargetSizePass> {
    if actual_bytes <= limit_bytes || pass.number >= MAX_ATTEMPTS || pass.video_kbps <= 1 {
        return None;
    }
    let rate = ((pass.video_kbps as i128 * limit_bytes as i128) / actual_bytes as i128).max(1) as i32;
    Some(TargetSizePass { number: pass.number + 1, video_kbps: rate })
}

fn format_minimum(minimum_bytes: i64) -> String {
    let v = minimum_bytes as f64 / TargetSizeBudget::BYTES_PER_MEGABYTE as f64;
    if (v.fract() * 1_000_000.0).round() == 0.0 { format!("{}", v as i64) } else { format!("{:.6}", v).trim_end_matches('0').trim_end_matches('.').to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_reserves_audio_and_margin() {
        let b = TargetSizeBudget::calculate(10.0, 10_000_000, VideoExtension::Mp4, &[Some(128_000)]).unwrap();
        assert_eq!(b.limit_bytes, 10_000_000);
        assert!(b.minimum_bytes > 0 && b.minimum_bytes < b.limit_bytes);
        assert!(b.require_video_kbps().unwrap() > 0);
    }
    #[test]
    fn impossible_limit_has_no_video_rate_and_minimum_message() {
        let b = TargetSizeBudget::calculate(0.01, 10_000_000, VideoExtension::Mp4, &[Some(128_000)]).unwrap();
        assert_eq!(b.video_kbps, None);
        let err = b.require_video_kbps().unwrap_err().to_string();
        assert!(err.contains("at least") && err.contains("MB"), "{err}");
    }
    #[test]
    fn unknown_audio_rate_rejected() {
        assert!(TargetSizeBudget::calculate(10.0, 10_000_000, VideoExtension::Mp4, &[None]).is_err());
        assert!(TargetSizeBudget::calculate(10.0, 0, VideoExtension::Mp4, &[]).is_err());
        assert!(TargetSizeBudget::calculate(0.0, 10_000_000, VideoExtension::Mp4, &[]).is_err());
    }
    #[test]
    fn retries_scale_down_and_stop_at_three() {
        let p1 = TargetSizePass { number: 1, video_kbps: 1000 };
        let p2 = next_pass(p1, 20_000_000, 10_000_000).unwrap();
        assert_eq!(p2, TargetSizePass { number: 2, video_kbps: 500 });
        assert!(next_pass(TargetSizePass { number: 3, video_kbps: 500 }, 20_000_000, 10_000_000).is_none());
        assert!(next_pass(p1, 10_000_000, 10_000_000).is_none());
        assert!(next_pass(TargetSizePass { number: 1, video_kbps: 1 }, 20_000_000, 10_000_000).is_none());
        assert!(TargetSizeResult { limit_bytes: 10, actual_bytes: 11, attempt: 1 }.exceeds_limit());
    }
    #[test]
    fn mkv_uses_larger_margin_than_mp4() {
        let mp4 = TargetSizeBudget::calculate(10.0, 10_000_000, VideoExtension::Mp4, &[Some(128_000)]).unwrap();
        let mkv = TargetSizeBudget::calculate(10.0, 10_000_000, VideoExtension::Mkv, &[Some(128_000)]).unwrap();
        assert!(mkv.minimum_bytes > mp4.minimum_bytes);
    }
}
