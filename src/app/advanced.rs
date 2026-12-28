//! Advanced Save — GPUI port of `AdvancedSaveWindow` + its four pages
//! (Video / Audio / Output / Preview). Child module of `app.rs`.
//!
//! All edits go through `AdvancedSaveDraft` (real planning API); nothing here
//! mutates saved preferences until "Save as default". Save uses the real
//! `OutputPlan` + `execution` helpers (trim, target-size retry, publish).
//!
//! Integration (see /tmp/cc-wire.md): `mod advanced;` in `app.rs`, replace
//! `adv: AdvancedSaveState` with `adv_ui: AdvancedSaveUi`, route
//! `render_dialog`'s AdvancedSave branch to `render_advanced_save`, route
//! `handle_key` to `handle_advanced_key` while the dialog is open, and open
//! via `open_advanced_save`.

use super::*;
use gpui::prelude::*;
use gpui::{Stateful, StatefulInteractiveElement};
use crate::config::AdvancedSavePreferences;
use crate::domain::{AudioMode, AudioSelection, SaveFolder, SaveMode};
use crate::encoder::{
    AdvancedSaveDraft, AudioTrackInfo, CropRegion, ExportPreview, MediaFacts,
    OutputPlan, VideoEncoderInfo, VideoExtension, preview_export, preview_target_size,
};
use crate::encoder::execution::run_export;
use crate::encoder::container::ContainerRules;
use crate::media::audio_track_names;

/// NavigationView tabs (C# `Pages`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvPage {
    Video,
    Audio,
    Output,
    Preview,
}

/// Editable text fields handled by keyboard (mirrors `marks_focus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdvField {
    Height,
    FrameRate,
    Bitrate,
    Target,
    TrimName,
    ShareName,
}

/// UI state for the Advanced Save dialog. The draft is the single source of
/// truth for settings; these strings are the live field texts.
#[derive(Debug, Clone)]
pub struct AdvancedSaveUi {
    pub page: AdvPage,
    /// Bumped on each page switch so the body fade replays (GPUI
    /// animations respect reduced motion).
    pub page_generation: u64,
    pub draft: AdvancedSaveDraft,
    pub focus: Option<AdvField>,
    pub height_text: String,
    pub frame_rate_text: String,
    pub bitrate_text: String,
    pub target_text: String,
    pub trim_name_text: String,
    pub share_name_text: String,
    pub edited_trim: bool,
    pub edited_share: bool,
    pub trim_name_error: Option<String>,
    pub share_name_error: Option<String>,
    pub encoder_status: String,
    pub folder_error: bool,
    pub recent_folders: Vec<SaveFolder>,
    pub preview: Option<ExportPreview>,
    pub preview_plan: Option<OutputPlan>,
    pub preview_status: String,
    pub preview_dirty: bool,
    pub show_commands: bool,
    pub status: Option<String>,
}

impl AdvancedSaveUi {
    pub fn new() -> Self {
        let prefs = AdvancedSavePreferences::load();
        let draft = AdvancedSaveDraft::from_preferences(prefs);
        let s = draft.settings();
        Self {
            page: AdvPage::Video,
            page_generation: 0,
            draft,
            focus: None,
            height_text: source_text(s.video.height.map(|h| h as i64)),
            frame_rate_text: source_text(s.video.frame_rate.map(|h| h as i64)),
            bitrate_text: source_text(s.video.bitrate_kbps.map(|b| b as i64)),
            target_text: s.target_megabytes.map(|v| format!("{v}")).unwrap_or_default(),
            trim_name_text: String::new(),
            share_name_text: String::new(),
            edited_trim: false,
            edited_share: false,
            trim_name_error: None,
            share_name_error: None,
            encoder_status: "Encoders not checked yet. Use Re-check to verify them in the installed FFmpeg.".to_string(),
            folder_error: false,
            recent_folders: Vec::new(),
            preview: None,
            preview_plan: None,
            preview_status: "Refresh to see the current selection.".to_string(),
            preview_dirty: true,
            show_commands: false,
            status: None,
        }
    }
}

impl Default for AdvancedSaveUi {
    fn default() -> Self {
        Self::new()
    }
}

fn source_text(v: Option<i64>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "Source".to_string())
}


/// Encoder names actually listed by `ffmpeg -encoders` (exact token match,
/// so `libx264rgb` does not count as `libx264`).
fn encoder_names_present(output: &str) -> Vec<&'static str> {
    VideoEncoderInfo::all()
        .into_iter()
        .filter(|e| output.lines().any(|line| line.split_whitespace().any(|tok| tok == e.name)))
        .map(|e| e.name)
        .collect()
}

/// Real re-check: run `ffmpeg -hide_banner -encoders` and report only what
/// it actually lists (no hardcoded count, no internal type names).
fn check_encoders(selected: &str) -> String {
    check_encoders_with(crate::media::ffmpeg_bin_path(), selected)
}
fn check_encoders_with(path: &str, selected: &str) -> String {
    let mut cmd = std::process::Command::new(path);
    crate::media::no_window(&mut cmd);
    match cmd.args(["-hide_banner", "-encoders"]).output() {
        Ok(out) if out.status.success() => {
            let available = encoder_names_present(&String::from_utf8_lossy(&out.stdout));
            let total = VideoEncoderInfo::all().len();
            let mut status = format!(
                "Checked: {} of {} encoders available in FFmpeg{}",
                available.len(),
                total,
                if available.is_empty() { String::new() } else { format!(" ({})", available.join(", ")) }
            );
            if !available.iter().any(|n| *n == selected) {
                status.push_str(&format!(" — selected encoder {selected} is not available."));
            }
            status
        }
        _ => "Could not check encoders — FFmpeg was not found or did not run.".to_string(),
    }
}

fn fmt_size(bytes: Option<i64>) -> String {
    match bytes {
        Some(b) if b > 0 => format!("{:.1} MB", b as f64 / 1_000_000.0),
        _ => "unknown size".to_string(),
    }
}

/// Audio presence: no recording, a silent recording, or one with tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPresence {
    Missing,
    Silent,
    WithAudio,
}

pub fn audio_presence(info: Option<&Arc<crate::media::MediaInfo>>) -> AudioPresence {
    match info {
        None => AudioPresence::Missing,
        Some(i) if i.audio_streams.is_empty() => AudioPresence::Silent,
        _ => AudioPresence::WithAudio,
    }
}

/// Share sound hint: missing/silent override the mode wording.
pub fn share_sound_hint(mode: AudioMode, extension: VideoExtension, presence: AudioPresence) -> String {
    match presence {
        AudioPresence::Missing => "No recording".to_string(),
        AudioPresence::Silent => "No audio".to_string(),
        AudioPresence::WithAudio => match mode {
            AudioMode::Copy => "Keep all audio tracks".to_string(),
            AudioMode::Mix => format!("Mix to {}", ContainerRules(extension).mix_format()),
            AudioMode::Selected => "Keep selected audio tracks".to_string(),
        },
    }
}

/// Non-crop trim hint, preserving the crop/video wording separately.
pub fn trim_sound_hint(presence: AudioPresence) -> String {
    match presence {
        AudioPresence::Missing => "Copy video · No recording".to_string(),
        AudioPresence::Silent => "Copy video · No audio".to_string(),
        AudioPresence::WithAudio => "Copy video · Keep all audio tracks".to_string(),
    }
}

/// Source facts for planning/estimates, from the probed `MediaInfo`.
/// Bitrate/channels/rotation come from ffprobe (`parse_probe_json`); absent
/// values stay `None`/`0`, so target-size budgeting rejects unknown rates.
pub fn advanced_media_facts(view: &RootView) -> Option<MediaFacts> {
    let info = view.info.clone()?;
    let path = view.file_path.clone()?;
    Some(MediaFacts {
        source_path: path.to_string_lossy().to_string(),
        duration_ticks: info.duration_ticks,
        video_codec: info.video_stream.as_ref().map(|s| s.codec_name.clone()).unwrap_or_default(),
        video_bitrate_bps: info.video_bitrate_bps,
        primary_video_index: info.video_stream.as_ref().map(|s| s.stream_index).unwrap_or(0),
        video_width: info.video_stream.as_ref().map(|s| s.width as i64).unwrap_or(0),
        video_height: info.video_stream.as_ref().map(|s| s.height as i64).unwrap_or(0),
        video_rotation: info.video_rotation,
        audio_tracks: info
            .audio_streams
            .iter()
            .map(|s| {
                let probe = info.audio_probe.iter().find(|p| p.stream_index == s.stream_index);
                AudioTrackInfo {
                    index: s.stream_index,
                    bitrate_bps: probe.map(|p| p.bitrate_bps).unwrap_or(None),
                    channels: probe.map(|p| p.channels).unwrap_or(None),
                    codec: s.codec_name.clone(),
                }
            })
            .collect(),
        subtitle_codecs: info.subtitle_streams.iter().map(|s| s.codec_name.clone()).collect(),
    })
}

/// Crop state for the current selection: absent (no crop selected), valid
/// (fits the rotation-aware display frame), or invalid (selected but empty
/// or out of bounds). Invalid must block Preview/Save instead of silently
/// exporting the full frame as if no crop had been chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvancedCropState {
    Absent,
    Valid(CropRegion),
    Invalid,
}

impl AdvancedCropState {
    pub fn valid_crop(&self) -> Option<&CropRegion> {
        match self {
            Self::Valid(c) => Some(c),
            _ => None,
        }
    }
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid(_))
    }
    pub fn is_invalid(&self) -> bool {
        matches!(self, Self::Invalid)
    }
}

pub fn advanced_crop_state(view: &RootView) -> AdvancedCropState {
    let Some(rect) = view.crop.as_ref() else { return AdvancedCropState::Absent };
    if !view.crop_mode {
        return AdvancedCropState::Absent;
    }
    let Some(info) = view.info.as_ref() else { return AdvancedCropState::Absent };
    let Some(video) = info.video_stream.as_ref() else { return AdvancedCropState::Absent };
    let bt2020 = video.color_space == "bt2020";
    let crop = CropRegion::from_selection(rect, bt2020);
    // FFmpeg rotates first: 90°/270° crops are checked against swapped
    // display dimensions, not the stored frame dimensions.
    let rotation = ((info.video_rotation % 360) + 360) % 360;
    let (display_width, display_height) = if rotation == 90 || rotation == 270 {
        (video.height as i64, video.width as i64)
    } else {
        (video.width as i64, video.height as i64)
    };
    if !crop.fits(display_width, display_height) {
        return AdvancedCropState::Invalid;
    }
    AdvancedCropState::Valid(crop)
}

pub fn advanced_crop_region(view: &RootView) -> Option<CropRegion> {
    match advanced_crop_state(view) {
        AdvancedCropState::Valid(c) => Some(c),
        _ => None,
    }
}

impl RootView {
    // ── lifecycle ──────────────────────────────────────────────────────────

    /// Open the dialog fresh from saved preferences (C# `CreateDraft`).
    /// Reopening an already-open dialog keeps exactly one draft: edits
    /// are preserved instead of being reset.
    pub fn open_advanced_save(&mut self) {
        if self.dialog == Some(DialogKind::AdvancedSave) {
            return;
        }
        self.adv_ui = AdvancedSaveUi::new();
        self.focused_trigger = None;
        if let Some(media) = advanced_media_facts(self) {
            self.adv_ui.draft.load_audio_tracks(&media.audio_indices());
        }
        self.refresh_advanced_name_fields();
        self.adv_ui.preview_dirty = true;
        self.dialog = Some(DialogKind::AdvancedSave);
        self.start_encoder_check();
    }

    /// Discard the draft without saving anything: closes the dialog and
    /// clears temporary focus/preview state. A running export is not
    /// cancelled by this — that is a separate decision.
    pub fn discard_advanced(&mut self) {
        if self.dialog != Some(DialogKind::AdvancedSave) || self.encode_progress.is_some() {
            return;
        }
        if self.advanced_window.is_some() || self.advanced_window_opening {
            self.advanced_close_pending = true;
        }
        self.dialog = None;
        self.popup = None;
        self.focused_trigger = None;
        self.adv_ui = AdvancedSaveUi::new();
    }

    /// Non-blocking encoder check: spawn a thread, poll the result in
    /// `poll_inner`; a generation bump drops stale results from a
    /// previous selection.
    pub fn start_encoder_check(&mut self) {
        self.encoder_check_gen += 1;
        let gen = self.encoder_check_gen;
        let selected = self.adv_ui.draft.settings().video.encoder_name.clone();
        self.adv_ui.encoder_status = "Checking encoders…".to_string();
        let (tx, rx) = mpsc::channel::<(u64, String)>();
        self.encoder_check_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send((gen, check_encoders(&selected)));
        });
    }

    /// Re-resolve unedited name fields from templates (C# `RefreshNames`).
    pub fn refresh_advanced_name_fields(&mut self) {
        let Some(path) = self.file_path.clone() else { return };
        let source = path.to_string_lossy().to_string();
        let s = self.adv_ui.draft.settings();
        if !self.adv_ui.edited_trim {
            self.adv_ui.trim_name_text = s.resolve_trim_name(&source).map(|n| n.stem).unwrap_or_default();
            self.adv_ui.trim_name_error = None;
        }
        if !self.adv_ui.edited_share {
            self.adv_ui.share_name_text = s.resolve_share_name(&source).map(|n| n.stem).unwrap_or_default();
            self.adv_ui.share_name_error = None;
        }
    }

    /// Propagate live naming/history saved in Settings into an open draft
    /// (C# `SavingChanged` → `RefreshNames`): unedited names re-resolve,
    /// manually edited names and draft video/audio are preserved.
    pub fn sync_advanced_saving(&mut self) {
        let prefs = AdvancedSavePreferences::load();
        self.adv_ui.draft.sync_saving(&prefs);
        self.refresh_advanced_name_fields();
        self.invalidate_advanced_preview();
    }

    pub fn invalidate_advanced_preview(&mut self) {
        self.adv_ui.preview_dirty = true;
        self.adv_ui.preview = None;
        self.adv_ui.preview_plan = None;
        self.adv_ui.preview_status = "Refresh to see the current selection.".to_string();
    }

    /// Persist the draft as the quick-save default (C# `SaveDefault`).
    pub fn save_advanced_as_default(&mut self) {
        let s = self.adv_ui.draft.settings();
        if let Some(err) = ContainerRules(s.share_extension).encoder_error(&s.video.encoder_name) {
            self.adv_ui.status = Some(err);
            return;
        }
        if s.target_megabytes.is_some() {
            self.adv_ui.status = Some("Target size cannot be saved as a default. Switch to Bitrate first.".to_string());
            return;
        }
        // C# `TrySaveAsDefault` does not touch Naming/HistoryDirectory:
        // a stale draft (opened before Settings saved newer values) must
        // not overwrite them. Keep the freshly loaded values.
        let mut prefs = AdvancedSavePreferences::load();
        prefs.video = s.video.clone();
        prefs.audio = AudioSelection::for_profile(s.audio.mode);
        prefs.apply_audio_when_copying_video = s.apply_audio_when_copying_video;
        prefs.share = s.share.clone();
        prefs.output_extension = s.output_extension.clone();
        prefs.share_extension = s.share_extension;
        prefs.output_folder = s.output_folder.clone();
        match prefs.save() {
            Ok(()) => {
                self.adv_ui.draft.sync_saving(&prefs);
                self.settings_shared.lock().unwrap().quick_save_changed = true;
                self.adv_ui.status = Some("Quick Save defaults saved.".to_string());
            }
            Err(e) => self.adv_ui.status = Some(format!("Could not update config: {e}")),
        }
        self.invalidate_advanced_preview();
    }

    // ── field edits (draft mutators) ────────────────────────────────────────

    fn adv_set_video_field(&mut self, field: AdvField) {
        let text = match field {
            AdvField::Height => self.adv_ui.height_text.clone(),
            AdvField::FrameRate => self.adv_ui.frame_rate_text.clone(),
            AdvField::Bitrate => self.adv_ui.bitrate_text.clone(),
            _ => return,
        };
        let mut v = self.adv_ui.draft.settings().video;
        let parsed: Option<i64> = if text.trim().eq_ignore_ascii_case("Source") || text.trim().is_empty() {
            None
        } else {
            text.trim().parse().ok()
        };
        match field {
            AdvField::Height => v.height = parsed.map(|x| x as i32),
            AdvField::FrameRate => v.frame_rate = parsed.map(|x| x as i32),
            AdvField::Bitrate => v.bitrate_kbps = parsed.and_then(|x| u32::try_from(x).ok()),
            _ => {}
        }
        self.adv_ui.draft.set_video(v);
        self.invalidate_advanced_preview();
    }

    fn adv_set_name(&mut self, field: AdvField) {
        let (trim, text) = match field {
            AdvField::TrimName => (true, self.adv_ui.trim_name_text.clone()),
            AdvField::ShareName => (false, self.adv_ui.share_name_text.clone()),
            _ => return,
        };
        let result = if trim {
            self.adv_ui.draft.set_trim_name(Some(&text))
        } else {
            self.adv_ui.draft.set_share_name(Some(&text))
        };
        if trim {
            self.adv_ui.edited_trim = true;
            self.adv_ui.trim_name_error = result.err();
        } else {
            self.adv_ui.edited_share = true;
            self.adv_ui.share_name_error = result.err();
        }
        self.invalidate_advanced_preview();
    }

    /// Reset one name to its template (C# `OutputNameEditor.Reset`).
    pub fn reset_advanced_name(&mut self, trim: bool) {
        if trim {
            self.adv_ui.edited_trim = false;
            self.adv_ui.trim_name_error = None;
            let _ = self.adv_ui.draft.set_trim_name(None);
        } else {
            self.adv_ui.edited_share = false;
            self.adv_ui.share_name_error = None;
            let _ = self.adv_ui.draft.set_share_name(None);
        }
        self.refresh_advanced_name_fields();
        self.invalidate_advanced_preview();
    }

    // ── preview ─────────────────────────────────────────────────────────────

    pub fn refresh_advanced_preview(&mut self) {
        let Some(media) = advanced_media_facts(self) else {
            self.adv_ui.preview_status = "Open a recording first.".to_string();
            return;
        };
        let settings = self.adv_ui.draft.settings();
        let crop_state = advanced_crop_state(self);
        if crop_state.is_invalid() {
            self.adv_ui.preview = None;
            self.adv_ui.preview_plan = None;
            self.adv_ui.preview_status = "Select a larger crop area.".to_string();
            self.adv_ui.preview_dirty = false;
            return;
        }
        let crop = crop_state.valid_crop();
        self.adv_ui.preview = Some(preview_export(&settings, &media, self.selection.start, self.selection.stop, crop));
        self.adv_ui.preview_plan = OutputPlan::create(
            &media.source_path,
            &settings,
            None,
            "cc-trim-",
            "cc-share-",
            settings.naming.suffix,
        )
        .ok();
        self.adv_ui.preview_dirty = false;
        self.adv_ui.preview_status = String::new();
    }

    // ── save execution ──────────────────────────────────────────────────────

    /// Quick Save (toolbar Save / Ctrl+S): build the draft from saved
    /// defaults and run the same plan-based save as the Advanced dialog.
    /// Draft from saved preferences, without initializing interactive
    /// track selection (the saved profile is used as-is).
    fn advanced_session_active(&self) -> bool {
        self.dialog == Some(DialogKind::AdvancedSave) || self.advanced_window.is_some() || self.advanced_window_opening
    }

    fn load_advanced_defaults(&mut self) {
        // An active Advanced draft is the source of truth: Quick Save
        // must not replace it.
        if self.advanced_session_active() {
            return;
        }
        self.adv_ui = AdvancedSaveUi::new();
        self.refresh_advanced_name_fields();
        self.adv_ui.preview_dirty = true;
    }

    /// Quick Save (main Save button / Ctrl+S, C# `SaveAsync(false)`):
    /// load configured defaults, then the safe None-path save. No
    /// picker. Guards run before any draft reset, so a busy, media-less,
    /// pending-seek, or active Advanced draft is never overwritten.
    /// Duplicate / never-overwrite handling is inherited from
    /// `start_advanced_encode_inner` via `prepare_export`/`run_export`.
    pub fn quick_save(&mut self, cx: &mut Context<Self>) -> bool {
        if self.encode_progress.is_some()
            || self.advanced_window.is_some()
            || self.advanced_window_opening
            || self.dialog.is_some()
            || self.file_path.is_none()
            || self.info.is_none()
            || self.save_position_error().is_some()
        {
            return false;
        }
        self.load_advanced_defaults();
        self.start_advanced_encode(cx)
    }

    /// Real save: plan, trim, share (target-size retry when targeted),
    /// publish, history. Reuses the existing `encode_rx`/`encode_prog_rx`
    /// polling, so results surface through the existing error/success dialog.
    pub fn start_advanced_encode(&mut self, cx: &mut Context<Self>) -> bool {
        if self.advanced_session_active() && self.advanced_window.is_some() {
            return false;
        }
        self.start_advanced_encode_inner(cx, None)
    }

    /// Unified confirm for the Save button and Enter: only an active
    /// session with a ready draft and no running export may hand work
    /// over. Returns true only when a launch was accepted; a failed
    /// preparation leaves the draft (and dialog) in place.
    pub fn confirm_advanced(&mut self, cx: &mut Context<Self>) -> bool {
        if self.dialog != Some(DialogKind::AdvancedSave)
            || self.encode_progress.is_some()
            || !self.adv_save_enabled()
        {
            return false;
        }
        self.start_advanced_encode_inner(cx, None)
    }

    /// Save As: same plan-based save, with the user-picked output path.
    pub fn start_advanced_encode_picked(&mut self, cx: &mut Context<Self>, picked: PathBuf) {
        // Late callback during an active Advanced session must not
        // modify the draft/source.
        if self.advanced_session_active() {
            return;
        }
        if self.encode_progress.is_some() || self.file_path.is_none() || self.info.is_none() {
            return;
        }
        self.load_advanced_defaults();
        self.dialog = None;
        self.start_advanced_encode_inner(cx, Some(picked));
    }

    fn start_advanced_encode_inner(&mut self, cx: &mut Context<Self>, picked: Option<PathBuf>) -> bool {
        if self.encode_progress.is_some() || self.file_path.is_none() || self.info.is_none() {
            return false;
        }
        let Some(media) = advanced_media_facts(self) else { return false };
        let settings = self.adv_ui.draft.settings();
        let start = self.selection.start;
        let stop = self.selection.stop;
        let crop_state = advanced_crop_state(self);
        let crop = crop_state.valid_crop().cloned();
        let problem = self.save_position_error().map(str::to_owned)
            .or_else(|| self.adv_ui.trim_name_error.clone())
            .or_else(|| self.adv_ui.share_name_error.clone())
            .or_else(|| crop_state.is_invalid().then(|| "Select a larger crop area.".to_string()))
            .or_else(|| (settings.video.reencode && !settings.video_for_export().is_valid())
                .then(|| "Choose a valid encoder and preset.".to_string()));
        let prepared = match problem {
            Some(message) => Err(message),
            None => crate::encoder::execution::prepare_export(
                &media, &settings, start, stop, crop.as_ref(), picked.as_deref()
            ).map_err(|e| format!("{e:#}")),
        };
        let output = match prepared {
            Ok((plan, _, _)) => plan.first.full_path,
            Err(message) => {
                if matches!(self.dialog, Some(DialogKind::AdvancedSave)) {
                    self.adv_ui.status = Some(message);
                } else {
                    self.error_text = message;
                    self.dialog = Some(DialogKind::Error);
                }
                cx.notify();
                return false;
            }
        };
        self.adv_ui.status = None;
        let (prog_tx, prog_rx) = mpsc::channel::<f64>();
        let (res_tx, res_rx) = mpsc::channel::<EncodeResult>();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.encode_cancel = Some(cancel.clone());
        self.encode_prog_rx = Some(prog_rx);
        self.encode_rx = Some(res_rx);
        self.encode_progress = Some(0.0);
        self.encode_started_at = Some(std::time::Instant::now());
        self.pending_save_signature = Some(format!("adv|{}|{}|{:?}", start, stop, settings));
        // A next save clears any retained partial-cancel detail.
        self.cancelled_saved_detail = None;
        // Accepted launch only (failed prep returned above): close
        // the owned child, keep progress/cancel in the editor.
        if self.advanced_window.is_some() {
            self.advanced_close_pending = true;
        }
        // Keep the dialog open so Cancel can flag the running job; the
        // poll loop replaces it with the result dialog on completion.
        std::thread::spawn(move || {
            let result = run_export(
                &media,
                &settings,
                start,
                stop,
                crop.as_ref(),
                picked.as_deref(),
                &cancel,
                {
                    let prog_tx = prog_tx.clone();
                    move |f| {
                        let _ = prog_tx.send(f);
                    }
                },
            );
            let _ = prog_tx.send(1.0);
            let (ok, log, report) = match result {
                Ok(r) => (true, r.clone(), r),
                Err(e) => (false, format!("{e:#}"), String::new()),
            };
            let _ = res_tx.send(EncodeResult {
                ok,
                log,
                report,
                output,
            });
        });
        cx.notify();
        true
    }

    // ── keyboard ────────────────────────────────────────────────────────────

    /// Field keyboard handling while Advanced Save is open (mirrors the
    /// EditMarks pattern): type into the focused field, Backspace pops,
    /// Tab cycles fields, Escape closes, Enter saves.
    pub fn handle_advanced_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        if self.dialog != Some(DialogKind::AdvancedSave) {
            return;
        }
        // Prune stale field focus (page/state changed since the click)
        // so typing cannot modify a hidden field.
        if let Some(field) = self.adv_ui.focus {
            if !self.adv_field_is_visible(field) {
                self.adv_ui.focus = None;
            }
        }
        match ks.key.as_str() {
            "escape" => {
                if self.encode_progress.is_some() {
                    // Cancel the running export, not the draft.
                    if let Some(c) = &self.encode_cancel {
                        c.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                } else {
                    self.discard_advanced();
                }
                cx.notify();
                return;
            }
            "enter" => {
                self.confirm_advanced(cx);
                return;
            }
            "backspace" => {
                if let Some(f) = self.adv_ui.focus {
                    let field = match f {
                        AdvField::Height => &mut self.adv_ui.height_text,
                        AdvField::FrameRate => &mut self.adv_ui.frame_rate_text,
                        AdvField::Bitrate => &mut self.adv_ui.bitrate_text,
                        AdvField::Target => &mut self.adv_ui.target_text,
                        AdvField::TrimName => &mut self.adv_ui.trim_name_text,
                        AdvField::ShareName => &mut self.adv_ui.share_name_text,
                    };
                    field.pop();
                    self.adv_edit_field(f);
                }
            }
            _ => {
                if ks.key.len() == 1 {
                    if let Some(f) = self.adv_ui.focus {
                        let ch = ks.key.chars().next().unwrap();
                        if (f == AdvField::Height || f == AdvField::FrameRate || f == AdvField::Bitrate || f == AdvField::Target) && !ch.is_ascii_digit() && ch != '.' && ch != '-' {
                            return;
                        }
                        match f {
                            AdvField::Height => self.adv_ui.height_text.push(ch),
                            AdvField::FrameRate => self.adv_ui.frame_rate_text.push(ch),
                            AdvField::Bitrate => self.adv_ui.bitrate_text.push(ch),
                            AdvField::Target => self.adv_ui.target_text.push(ch),
                            AdvField::TrimName => self.adv_ui.trim_name_text.push(ch),
                            AdvField::ShareName => self.adv_ui.share_name_text.push(ch),
                        }
                        self.adv_edit_field(f);
                    }
                }
            }
        }
        cx.notify();
    }

    pub fn adv_edit_field(&mut self, field: AdvField) {
        match field {
            AdvField::Height | AdvField::FrameRate | AdvField::Bitrate => self.adv_set_video_field(field),
            AdvField::Target => {
                self.adv_ui.draft.set_target_size(Some(&self.adv_ui.target_text));
                self.invalidate_advanced_preview();
            }
            AdvField::TrimName | AdvField::ShareName => self.adv_set_name(field),
            _ => {}
        }
    }

    /// Save enabled: no name/video error and a range exists. Video validity
    /// is checked on the export settings (hidden height/frame-rate/bitrate
    /// fields are stripped in Target mode), and Target mode requires a
    /// successful `preview_target_size()` — the same predicate gates the
    /// Save button and Enter.
    pub fn adv_save_enabled(&self) -> bool {
        if self.info.is_none() || self.file_path.is_none() {
            return false;
        }
        if let Some(media) = advanced_media_facts(self) {
            if !self.adv_ui.draft.settings().audio.matches_tracks(&media.audio_indices()) {
                return false;
            }
        } else {
            return false;
        }
        if self.adv_ui.trim_name_error.is_some() || self.adv_ui.share_name_error.is_some() {
            return false;
        }
        let s = self.adv_ui.draft.settings();
        if s.video_for_export().reencode && !s.video_for_export().is_valid() {
            return false;
        }
        if self.selection.stop <= self.selection.start {
            return false;
        }
        if s.target_megabytes.is_some() {
            let Some(media) = advanced_media_facts(self) else { return false };
            let preview = preview_target_size(&s, self.selection.start, self.selection.stop, &media);
            if preview.error.is_some() || preview.video_kbps.is_none() || preview.estimate.is_none() {
                return false;
            }
        }
        if advanced_crop_state(self).is_invalid() {
            return false;
        }
        true
    }
}

// ── rendering helpers ─────────────────────────────────────────────────────

fn text_field(p: Palette, label: &str, value: String, focused: bool, id: &'static str, focus: FocusHandle, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Div {
    let mut el = div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().text_sm().child(label.to_string()))
        .child(
            div()
                .flex_1()
                .px_2()
                .py(px(4.0))
                .border_1()
                .rounded(px(FIELD_RADIUS))
                .border_color(if focused { p.accent } else { p.border })
                .bg(if focused { p.accent_fill } else { p.hover })
                .cursor_pointer()
                .child(div().text_sm().child(value)),
        );
    el = el.track_focus(&focus);
    el.interactivity().element_id = Some(id.into());
    let focus_clone = focus.clone();
    el.interactivity().on_click(move |ev, window, cx| {
        // Real focus first, so Enter/typing target this field and no
        // stale trigger state can reopen a popup.
        window.focus(&focus_clone, cx);
        on_click(ev, window, cx);
    });
    el
}

fn card(p: Palette, children: Vec<Div>) -> Div {
    let mut c = div().flex().flex_col().gap_2().p_3().bg(opaque_panel(p)).border_1().border_color(p.border).rounded_md();
    for child in children {
        c = c.child(child);
    }
    c
}

fn heading(p: Palette, text: &str) -> Div {
    div().font_weight(FontWeight::BOLD).child(text.to_string())
}

fn hint(p: Palette, text: String) -> Div {
    div().text_sm().text_color(p.text_dim).child(text)
}

fn error_text(p: Palette, text: Option<String>) -> Div {
    match text {
        Some(t) => div().text_sm().text_color(p.danger).child(t),
        None => div().child(""),
    }
}

impl RootView {
    /// Combo row: label, current value, and a CaretDown trigger opening
    /// the shared popup. The popup overlay renders above the dialog, so
    /// it is never mounted inside `adv-scroll`.
    fn adv_combo(&self, p: Palette, label: &str, kind: PopupKind, current: String, this: WeakEntity<RootView>, key: &'static str, focus: FocusHandle) -> Div {
        let t = this.clone();
        // Non-editable value area opens the same popup as the caret.
        let mut value = div().flex_1().px_2().py(px(4.0)).border_1().rounded(px(FIELD_RADIUS)).border_color(p.border).bg(p.hover).text_sm().cursor_pointer().child(current);
        // Own stable ID, distinct from the caret, so GPUI registers
        // the value area's click (a child without an ID is not wired).
        value.interactivity().element_id = Some(format!("{key}-value").into());
        value = value.track_focus(&focus);
        let focus_clone = focus.clone();
        let t_value = t.clone();
        value.interactivity().on_click(move |_, window, cx| {
            // Real focus + trigger state before opening, so Enter
            // afterwards targets this trigger, not a stale field.
            window.focus(&focus_clone, cx);
            if let Some(entity) = t_value.upgrade() {
                entity.update(cx, |view, cx| {
                    view.focused_trigger = Some(key.to_string());
                    view.adv_ui.focus = None;
                    if view.open_popup_from_key(kind, key) {
                        cx.notify();
                    }
                });
            }
        });
        let t_click = t.clone();
        let caret = icon_button_sized(p, false, self.hover_t(key), Glyph::CaretDown, &t, key, false, self.is_pressed(key), Some(focus), 30.0, 30.0, 14.0, false, move |_, _, cx| {
            if let Some(entity) = t_click.upgrade() {
                entity.update(cx, |view, cx| {
                    if view.open_popup_from_key(kind, key) {
                        cx.notify();
                    }
                });
            }
        });
        div().flex().flex_col().gap_1()
            .child(div().text_sm().text_color(p.text_dim).child(label.to_string()))
            .child(div().flex().items_center().gap_1().child(value).child(caret))
    }

    /// Editable numeric field with an adjacent CaretDown trigger opening
    /// the shared popup for common values. Clicking the field focuses it
    /// for typed entry, exactly like `text_field`.
    fn adv_numeric_field(&mut self, p: Palette, label: &str, value: String, focused: bool, field: AdvField, kind: PopupKind, this: WeakEntity<RootView>, id: &'static str, key: &'static str, cx: &mut Context<Self>) -> Div {
        let t = this.clone();
        let field_focus = self.field_focus_handle(field, cx);
        let field_el = div().flex_1().px_2().py(px(4.0)).border_1().rounded(px(FIELD_RADIUS)).border_color(if focused { p.accent } else { p.border }).bg(if focused { p.accent_fill } else { p.hover }).cursor_pointer().child(div().text_sm().child(value));
        let field_el = field_el.track_focus(&field_focus);
        let mut el = div().flex().items_center().gap_1().child(div().text_sm().child(label.to_string())).child(field_el);
        el.interactivity().element_id = Some(id.into());
        let field_focus_clone = field_focus.clone();
        el.interactivity().on_click(move |_, window, cx| {
            // Real focus + field state before typing, clearing any
            // stale trigger focus.
            window.focus(&field_focus_clone, cx);
            if let Some(entity) = t.upgrade() {
                entity.update(cx, |view, cx| {
                    view.adv_ui.focus = Some(field);
                    view.focused_trigger = None;
                    cx.notify();
                });
            }
        });
        let t2 = this.clone();
        let t2_click = t2.clone();
        let caret = icon_button_sized(p, false, self.hover_t(key), Glyph::CaretDown, &t2, key, false, self.is_pressed(key), Some(self.trigger_focus_handle(key, cx)), 30.0, 30.0, 14.0, false, move |_, _, cx| {
            if let Some(entity) = t2_click.upgrade() {
                entity.update(cx, |view, cx| {
                    if view.open_popup_from_key(kind, key) {
                        cx.notify();
                    }
                });
            }
        });
        el.child(caret)
    }

    /// Navigation tab: page icon plus label, selected state highlighted.
    fn adv_nav_tab(&self, p: Palette, glyph: Glyph, label: &'static str, selected: bool, this: WeakEntity<RootView>, key: &'static str, page: AdvPage) -> Div {
        let t = this.clone();
        let t_click = t.clone();
        let mut d = div().flex().items_center().gap_2().px_2().py(px(2.0)).rounded_md().border_1().border_color(if selected { p.accent } else { p.border }).bg(if selected { p.accent_fill } else { p.hover }).cursor_pointer()
            .child(icon(glyph, if selected { p.accent } else { p.text }, 16.0))
            .child(div().text_sm().child(label.to_string()));
        d.interactivity().element_id = Some(key.into());
        let root_focus = self.focus_handle.clone();
        d.interactivity().on_click(move |_, window, cx| {
            // Page switch drops field/trigger focus: the previous page's
            // targets are hidden, so stale state must not reopen them.
            if let Some(handle) = &root_focus {
                window.focus(handle, cx);
            }
            if let Some(entity) = t_click.upgrade() {
                entity.update(cx, |view, cx| {
                    if view.adv_ui.page != page { view.adv_ui.page_generation += 1; }
                    view.adv_ui.page = page;
                    view.adv_ui.focus = None;
                    view.focused_trigger = None;
                    if page == AdvPage::Preview && view.adv_ui.preview_dirty {
                        view.refresh_advanced_preview();
                    }
                    cx.notify();
                });
            }
        });
        d
    }

    /// Human-readable accessible name for a reset button (distinct per
    /// target, not just the element id).
    fn adv_reset_button_label(trim: bool) -> &'static str {
        if trim { "Reset trim name" } else { "Reset share name" }
    }

    /// Undo-glyph reset button with a distinct human-readable accessible
    /// name (not just the element id).
    fn adv_reset_button(&self, p: Palette, this: WeakEntity<RootView>, key: &'static str, trim: bool, _cx: &mut Context<Self>) -> Stateful<Div> {
        let t = this.clone();
        let t_click = t.clone();
        let d = icon_button_sized(p, false, self.hover_t(key), Glyph::Undo, &t, key, false, self.is_pressed(key), None, 30.0, 30.0, 16.0, false, move |_, _, cx| {
            if let Some(entity) = t_click.upgrade() {
                entity.update(cx, |view, cx| {
                    view.reset_advanced_name(trim);
                    cx.notify();
                });
            }
        });
        d.id(key).role(Role::Button).aria_label(Self::adv_reset_button_label(trim))
    }

    /// Render the Advanced Save dialog (replaces the inline AdvancedSave
    /// branch in `render_dialog`).
    fn render_advanced_card(&mut self, this: WeakEntity<RootView>, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut card = div()
            .w(px(680.0))
            .h(px(760.0))
            .max_h(frac(0.92))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(opaque_panel(p))
            .border_1()
            .border_color(p.border)
            .rounded_md()
            .child(div().font_weight(FontWeight::BOLD).child("Advanced Save"));

        // NavigationView tabs (WinUI top pane) with page icons.
        let mut tabs = div().flex().gap_2().border_b_1().border_color(p.border).pb_1();
        for (page, glyph, label, key) in [
            (AdvPage::Video, Glyph::Video, "Video", "adv-tab-video"),
            (AdvPage::Audio, Glyph::Audio, "Audio", "adv-tab-audio"),
            (AdvPage::Output, Glyph::Output, "Output", "adv-tab-output"),
            (AdvPage::Preview, Glyph::Preview, "Preview", "adv-tab-preview"),
        ] {
            tabs = tabs.child(self.adv_nav_tab(p, glyph, label, self.adv_ui.page == page, this.clone(), key, page));
        }
        card = card.child(tabs);

        // Scrolling body only: page content scrolls, header/footer do not.
        let mut body = div()
            .id("adv-scroll")
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .bg(opaque_panel(p));
        match self.adv_ui.page {
            AdvPage::Video => body = body.child(self.render_adv_video(this.clone(), p, cx)),
            AdvPage::Audio => body = body.child(self.render_adv_audio(this.clone(), p, cx)),
            AdvPage::Output => body = body.child(self.render_adv_output(this.clone(), p, cx)),
            AdvPage::Preview => body = body.child(self.render_adv_preview(this.clone(), p, cx)),
        }
        // Opacity-only page fade (160ms, ease-out); generation keys
        // replay on each switch, reduced motion is handled by GPUI.
        let body = body.with_animation(
            format!("adv-page-{:?}-{}", self.adv_ui.page, self.adv_ui.page_generation),
            Animation::new(Duration::from_millis(160)).with_easing(gpui::ease_out_quint()),
            move |el, v| el.opacity(v.clamp(0.0, 1.0)),
        );
        card = card.child(body);

        // Footer (WinUI bottom bar): Save as default / Save / Cancel. Pinned
        // outside the scrolling body on an opaque panel, so it stays visible
        // at 1280x800 even when the body overflows.
        let mut footer = div()
            .flex()
            .flex_col()
            .gap_1()
            .bg(opaque_panel(p))
            .border_t_1()
            .border_color(p.border);
        if let Some(status) = &self.adv_ui.status {
            footer = footer.child(div().text_sm().text_color(p.text_dim).child(status.clone()));
        }
        let can_save = self.adv_save_enabled();
        let label = {
            let s = self.adv_ui.draft.settings();
            let desc = advanced_media_facts(self)
                .map(|m| crate::encoder::planning::RecordingOutputs::new(m).describe(&s, advanced_crop_state(self).is_valid()));
            match desc {
                Some(d) if d.duplicates_main => "Save trim",
                Some(d) if d.file_count == Some(2) => "Save 2 files",
                _ => "Save",
            }
        };
        // Pinned footer actions, right-aligned; Save is accented when enabled.
        let mut actions = div().flex().justify_end().gap_2().pt_2();
        {
            let t = this.clone();
            actions = actions.child(toolbar_button(p, false, self.hover_t("adv-default"), "adv-default", "Save as default", move |_, _, cx| {
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.save_advanced_as_default();
                        cx.notify();
                    });
                }
            }));
        }
        {
            let t = this.clone();
            let disabled = !can_save;
            actions = actions.child(toolbar_button(p, can_save, self.hover_t("adv-save"), "adv-save", label, move |_, _, cx| {
                if disabled {
                    return;
                }
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.confirm_advanced(cx);
                    });
                }
            }));
        }
        {
            let t = this.clone();
            actions = actions.child(toolbar_button(p, false, self.hover_t("adv-cancel"), "adv-cancel", "Cancel", move |_, _, cx| {
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        if view.encode_progress.is_some() {
                            // Cancel the running export, not the draft.
                            if let Some(c) = &view.encode_cancel {
                                c.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        } else {
                            view.discard_advanced();
                        }
                        cx.notify();
                    });
                }
            }));
        }
        footer = footer.child(actions);
        card = card.child(footer);
        card
    }

    pub fn render_advanced_save(&mut self, this: WeakEntity<RootView>, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut overlay = div()
            .absolute()
            .inset_0()
            .bg(black().opacity(0.5))
            .flex()
            .items_center()
            .justify_center();
        // Height capped relative to the window (92%) so <760px windows
        // shrink instead of overflowing; header and footer stay pinned
        // while only the body below scrolls.
        let card = self.render_advanced_card(this.clone(), p, cx);
        overlay.child(card)
    }

    /// Child-window surface: the card fills its own window (no dim
    /// overlay), and any Advanced popup is laid out against this
    /// window's bounds.
    pub fn render_advanced_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        self.advance_popup_close(window, cx);
        let this = cx.entity().downgrade();
        let p = self.palette;
        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(root_bg(p))
            .text_color(p.text)
            .font_family(ROOT_FONT);
        root = root.child(self.render_advanced_card(this.clone(), p, cx));
        if let Some(layer) = self.render_popup_overlay(&this, p, window, cx, true) {
            root = root.child(layer);
        }
        root
    }

    /// Key handling inside the child window only: Tab/Shift+Tab move
    /// within Advanced scope, popup keys are handled first, and editor
    /// shortcuts never fire here.
    pub fn handle_advanced_window_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if ks.key == "tab" {
            let delta = if ks.modifiers.shift { -1 } else { 1 };
            self.advance_focus_trigger(window, cx, delta);
            return;
        }
        if self.popup.is_some() && self.handle_popup_key(ks, cx) {
            return;
        }
        if self.popup.is_none() && self.popup_open_from_focus(ks, window, cx) {
            return;
        }
        self.handle_advanced_key(ks, cx);
    }

    fn render_adv_video(&mut self, this: WeakEntity<RootView>, p: Palette, cx: &mut Context<Self>) -> Div {
        let rate_focus = self.trigger_focus_handle("adv-rate", cx);
        let encoder_focus = self.trigger_focus_handle("adv-encoder", cx);
        let preset_focus = self.trigger_focus_handle("adv-preset", cx);
        let s = self.adv_ui.draft.settings();
        let reencode = s.video.reencode;
        let target_mode = s.target_megabytes.is_some();
        let crop_state = advanced_crop_state(self);
        let has_crop = crop_state.is_valid();
        let mut page = div().flex().flex_col().gap_2().child(heading(p, "Video quality"));
        if crop_state.is_invalid() {
            page = page.child(error_text(p, Some("Select a larger crop area.".to_string())));
        }

        {
            let t = this.clone();
            page = page.child(radio(p, if has_crop { "Crop with h264_nvenc" } else { "Keep as is (faster)" }.to_string(), !reencode, move |_, _, cx| {
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        let mut v = view.adv_ui.draft.settings().video;
                        v.reencode = false;
                        view.adv_ui.draft.set_video(v);
                        view.invalidate_advanced_preview();
                        cx.notify();
                    });
                }
            }));
        }
        {
            let t = this.clone();
            page = page.child(radio(p, if has_crop { "Crop with custom settings..." } else { "Re-encode (slower)..." }.to_string(), reencode, move |_, _, cx| {
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        let mut v = view.adv_ui.draft.settings().video;
                        v.reencode = true;
                        view.adv_ui.draft.set_video(v);
                        view.invalidate_advanced_preview();
                        cx.notify();
                    });
                }
            }));
        }

        if reencode {
            // Rate control, encoder, and preset as combos opening the
            // shared popup (commit handled in `commit_popup_item`).
            page = page.child(self.adv_combo(p, "Rate control", PopupKind::RateControl, if target_mode { "Target size".into() } else { "Bitrate".into() }, this.clone(), "adv-rate", rate_focus));
            page = page.child(self.adv_combo(p, "Encoder", PopupKind::Encoder, VideoEncoderInfo::from_name(&s.video.encoder_name).map(|e| e.display_name()).unwrap_or_else(|| s.video.encoder_name.clone()), this.clone(), "adv-encoder", encoder_focus));
            page = page.child(self.adv_combo(p, "Preset", PopupKind::Preset, s.video.preset.as_deref().map(|pr| pr.to_string()).unwrap_or_else(|| "default".into()), this.clone(), "adv-preset", preset_focus));
            if !target_mode {
                page = page.child(self.adv_numeric_field(p, "Height (px)", self.adv_ui.height_text.clone(), self.adv_ui.focus == Some(AdvField::Height), AdvField::Height, PopupKind::HeightChoices, this.clone(), "adv-height", "adv-height-caret", cx));
                page = page.child(self.adv_numeric_field(p, "Frame rate (fps)", self.adv_ui.frame_rate_text.clone(), self.adv_ui.focus == Some(AdvField::FrameRate), AdvField::FrameRate, PopupKind::FrameRateChoices, this.clone(), "adv-framerate", "adv-framerate-caret", cx));
                page = page.child(self.adv_numeric_field(p, "Bitrate (kbit/s)", self.adv_ui.bitrate_text.clone(), self.adv_ui.focus == Some(AdvField::Bitrate), AdvField::Bitrate, PopupKind::BitrateChoices, this.clone(), "adv-bitrate", "adv-bitrate-caret", cx));
                page = page.child(error_text(p, s.video.height_error()));
                page = page.child(error_text(p, s.video.frame_rate_error()));
                page = page.child(error_text(p, s.video.bitrate_error()));
            } else {
                // Target size fields.
                page = page.child({
                    let t = this.clone();
                    text_field(p, "Size (MB)", self.adv_ui.target_text.clone(), self.adv_ui.focus == Some(AdvField::Target), "adv-target", self.field_focus_handle(AdvField::Target, cx), move |_, _, cx| {
                        if let Some(entity) = t.upgrade() {
                            entity.update(cx, |view, cx| {
                                view.adv_ui.focus = Some(AdvField::Target);
                                view.focused_trigger = None;
                                cx.notify();
                            });
                        }
                    })
                });
                let target = advanced_media_facts(self)
                    .map(|m| preview_target_size(&s, self.selection.start, self.selection.stop, &m));
                page = page.child(div().text_sm().child(match &target {
                    Some(t) => t.video_kbps.map(|k| format!("Video · {k} kbit/s")).unwrap_or_default(),
                    None => String::new(),
                }));
                page = page.child(hint(p, "Source height and frame rate".to_string()));
                page = page.child(error_text(p, target.and_then(|t| t.error)));
            }

            // Estimate + options.
            let estimate = advanced_media_facts(self).and_then(|m| {
                if s.target_megabytes.is_some() {
                    preview_target_size(&s, self.selection.start, self.selection.stop, &m).estimate
                } else {
                    crate::encoder::planning::RecordingOutputs::new(m).estimate_main_file(&s, self.selection.start, self.selection.stop)
                }
            });
            page = page.child(div().text_sm().child(format!(
                "Main file · {} {}",
                fmt_size(estimate.as_ref().map(|e| e.bytes)),
                if estimate.as_ref().and_then(|e| e.warning.as_ref()).is_some() { "· Audio estimate incomplete" } else { "" }
            )));
            if let Some(info) = VideoEncoderInfo::from_name(&s.video.encoder_name) {
                let presets = info.presets();
                if let (Some(first), Some(last)) = (presets.first(), presets.last()) {
                    page = page.child(hint(p, format!("Presets run from {first} (fastest) to {last} (slowest).")));
                }
            }
            let video_options = if let Some(err) = ContainerRules(s.share_extension).encoder_error(&s.video.encoder_name) {
                err
            } else if reencode {
                format!(
                    "{} · preset {} · {} · {} · {} kbit/s",
                    s.video.encoder_name,
                    s.video.preset.as_deref().unwrap_or("default"),
                    s.video.height.map(|h| format!("{h}p")).unwrap_or_else(|| "Source height".into()),
                    s.video.frame_rate.map(|f| format!("{f} fps")).unwrap_or_else(|| "Source fps".into()),
                    s.video.bitrate_kbps.map(|b| b.to_string()).unwrap_or_else(|| "Source bitrate".into()),
                )
            } else {
                "Copy video".to_string()
            };
            page = page.child(div().flex().flex_col().gap_1()
                .child(div().font_weight(FontWeight::BOLD).child("FFmpeg video options"))
                .child(div().text_sm().child(video_options)));
            page = page.child(hint(p, "Choose tracks on Audio and files on Output. Crop applies to each file you save.".to_string()));
        }
        // Status wraps on its own row; the button sits right-aligned below
        // it, so neither can be horizontally clipped by the other.
        page = page.child(div().flex().flex_col().gap_1()
            .child(div().text_sm().child(self.adv_ui.encoder_status.clone()))
            .child(div().flex().justify_end().child({
                let t = this.clone();
                toolbar_button(p, false, self.hover_t("adv-recheck"), "adv-recheck", "Re-check encoders", move |_, _, cx| {
                    if let Some(entity) = t.upgrade() {
                        entity.update(cx, |view, cx| {
                            view.start_encoder_check();
                            cx.notify();
                        });
                    }
                })
            })));
        page
    }

    fn render_adv_audio(&mut self, this: WeakEntity<RootView>, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = self.adv_ui.draft.settings();
        let mode = self.adv_ui.draft.active_audio_mode();
        let names: Vec<(u32, String)> = self.info.as_ref().map(|i| audio_track_names(i)).unwrap_or_default();
        let has_audio = !names.is_empty();
        let mut page = div().flex().flex_col().gap_2().child(heading(p, "Audio tracks"));
        let mut card_children = Vec::new();
        let set_mode = |mode: AudioMode| -> Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static> {
            let t = this.clone();
            Box::new(move |_, _, cx| {
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.adv_ui.draft.set_audio_mode(mode);
                        if mode == AudioMode::Selected {
                            let indices: Vec<u32> = view.info.as_ref().map(|i| i.audio_streams.iter().map(|st| st.stream_index).collect()).unwrap_or_default();
                            view.adv_ui.draft.load_audio_tracks(&indices);
                        }
                        view.invalidate_advanced_preview();
                        cx.notify();
                    });
                }
            })
        };
        card_children.push(radio(p, "Keep as is".to_string(), mode == AudioMode::Copy, set_mode(AudioMode::Copy)));
        card_children.push(radio(p, "Mix selected tracks into one".to_string(), mode == AudioMode::Mix, set_mode(AudioMode::Mix)));
        card_children.push(radio(p, "Keep only selected tracks...".to_string(), mode == AudioMode::Selected, set_mode(AudioMode::Selected)));

        if has_audio && mode != AudioMode::Copy {
            let selected_indices: Vec<u32> = names.iter().filter(|(idx, _)| s.audio.includes(*idx)).map(|(idx, _)| *idx).collect();
            let all_selected = selected_indices.len() == names.len();
            {
                let t = this.clone();
                card_children.push(checkbox(p, "Select all".to_string(), all_selected, move |_, _, cx| {
                    if let Some(entity) = t.upgrade() {
                        entity.update(cx, |view, cx| {
                            let all: Vec<u32> = view.info.as_ref().map(|i| i.audio_streams.iter().map(|st| st.stream_index).collect()).unwrap_or_default();
                            let current: Vec<u32> = view.adv_ui.draft.settings().audio.stream_indices.clone().unwrap_or_default();
                            let next = if current.len() == all.len() { Vec::new() } else { all };
                            view.adv_ui.draft.select_audio_tracks(&next);
                            view.invalidate_advanced_preview();
                            cx.notify();
                        });
                    }
                }));
            }
            for (idx, name) in &names {
                let checked = s.audio.includes(*idx);
                let t = this.clone();
                let stream = *idx;
                card_children.push(checkbox(p, name.clone(), checked, move |_, _, cx| {
                    if let Some(entity) = t.upgrade() {
                        entity.update(cx, |view, cx| {
                            let mut current: Vec<u32> = view.adv_ui.draft.settings().audio.stream_indices.clone().unwrap_or_default();
                            if current.contains(&stream) {
                                current.retain(|x| *x != stream);
                            } else {
                                current.push(stream);
                            }
                            view.adv_ui.draft.select_audio_tracks(&current);
                            view.invalidate_advanced_preview();
                            cx.notify();
                        });
                    }
                }));
            }
            let hint_text = match mode {
                AudioMode::Mix => format!("Mix to {}. Clear all for silence. As a default, mix all tracks.", ContainerRules(s.share_extension).mix_format()),
                AudioMode::Selected => "Clear all for silence. As a default, save without audio.".to_string(),
                _ => String::new(),
            };
            card_children.push(hint(p, hint_text));
        }
        page = page.child(card(p, card_children));
        page = page.child(hint(p, if self.info.is_none() { "Open a recording first.".to_string() } else if has_audio { "An extra trim keeps all audio tracks.".to_string() } else { "This recording has no audio tracks.".to_string() }));
        page
    }

    fn render_adv_output(&mut self, this: WeakEntity<RootView>, p: Palette, cx: &mut Context<Self>) -> Div {
        // Focus handles computed before `name_field` borrows `self`.
        let main_type_focus = self.trigger_focus_handle("adv-main-type", cx);
        let trim_type_focus = self.trigger_focus_handle("adv-trim-type", cx);
        let folder_focus = self.trigger_focus_handle("adv-folder", cx);
        let trim_name_focus = self.field_focus_handle(AdvField::TrimName, cx);
        let share_name_focus = self.field_focus_handle(AdvField::ShareName, cx);
        let s = self.adv_ui.draft.settings();
        let mode = s.mode();
        let crop_state = advanced_crop_state(self);
        let mut page = div().flex().flex_col().gap_2().child(heading(p, "Output files"));

        let name_field = |trim: bool, t: WeakEntity<RootView>| -> Div {
            let (text, focused, id) = if trim {
                (self.adv_ui.trim_name_text.clone(), self.adv_ui.focus == Some(AdvField::TrimName), "adv-trim-name")
            } else {
                (self.adv_ui.share_name_text.clone(), self.adv_ui.focus == Some(AdvField::ShareName), "adv-share-name")
            };
            let tt = t.clone();
            let focus = if trim { trim_name_focus.clone() } else { share_name_focus.clone() };
            text_field(p, if trim { "Trim name" } else { "Main file name" }, text, focused, id, focus, move |_, _, cx| {
                if let Some(entity) = tt.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.adv_ui.focus = Some(if trim { AdvField::TrimName } else { AdvField::ShareName });
                        view.focused_trigger = None;
                        cx.notify();
                    });
                }
            })
        };

        if mode != SaveMode::Trim {
            let mut children = vec![heading(p, "Main file"), name_field(false, this.clone())];
            if self.adv_ui.edited_share {
                children.push(div().child(self.adv_reset_button(p, this.clone(), "adv-reset-share", false, cx)));
            }
            children.push(self.adv_combo(p, "Main file type", PopupKind::MainFileType, s.share_extension.label().to_string(), this.clone(), "adv-main-type", main_type_focus));
            children.push(error_text(p, self.adv_ui.share_name_error.clone()));
            let video_hint = if s.video.reencode {
                "Encode".to_string()
            } else {
                "Copy video · May start at an earlier keyframe".to_string()
            };
            let sound_hint = share_sound_hint(s.audio.mode, s.share_extension, audio_presence(self.info.as_ref()));
            children.push(hint(p, format!("{video_hint} · {sound_hint}")));
            {
                let t = this.clone();
                children.push(checkbox(p, "Also save a trim".to_string(), mode == SaveMode::TrimAndShare, move |_, _, cx| {
                    if let Some(entity) = t.upgrade() {
                        entity.update(cx, |view, cx| {
                            let next = view.adv_ui.draft.settings().share.separate_file != true || view.adv_ui.draft.settings().share.separate_file == false;
                            let _ = next;
                            let mut share = view.adv_ui.draft.settings().share;
                            share.separate_file = !share.separate_file;
                            view.adv_ui.draft.set_share(share);
                            view.invalidate_advanced_preview();
                            cx.notify();
                        });
                    }
                }));
            }
            page = page.child(card(p, children));
        }

        if mode != SaveMode::ShareOnly {
            let mut children = vec![heading(p, "Trim"), name_field(true, this.clone())];
            if self.adv_ui.edited_trim {
                children.push(div().child(self.adv_reset_button(p, this.clone(), "adv-reset-trim", true, cx)));
            }
            children.push(self.adv_combo(p, "Trim type", PopupKind::TrimType, s.output_extension.map(|e| e.label().to_string()).unwrap_or_else(|| "Same as source".to_string()), this.clone(), "adv-trim-type", trim_type_focus));
            children.push(error_text(p, self.adv_ui.trim_name_error.clone()));
            let trim_hint = match crop_state.valid_crop() {
                Some(c) if c.has_pixels() => format!("Crop and encode with h264_nvenc · {} × {}", c.width, c.height),
                _ => trim_sound_hint(audio_presence(self.info.as_ref())),
            };
            children.push(hint(p, trim_hint));
            page = page.child(card(p, children));
        }

        // Summary notice (duplicate / incompatible formats).
        if let Some(media) = advanced_media_facts(self) {
            let desc = crate::encoder::planning::RecordingOutputs::new(media).describe(&s, crop_state.is_valid());
            if desc.duplicates_main {
                page = page.child(div().text_sm().text_color(p.danger).child("Only the trim will be saved. Both files have the same tracks and format."));
            } else if let Some(msg) = desc.incompatible_message {
                page = page.child(div().text_sm().text_color(p.danger).child(msg));
            } else {
                page = page.child(hint(p, "File names apply to this save only.".to_string()));
            }
        }

        // Save folder.
        let mut folder_children = vec![heading(p, "Save folder"), hint(p, crate::domain::saving_folder(&s, self.file_path.as_ref().map(|p| p.as_ref())))];
        folder_children.push(self.adv_combo(p, "Save folder", PopupKind::SaveFolder, self.adv_ui.recent_folders.iter().find(|f| s.output_folder.as_ref().map(|c| c.value == f.value).unwrap_or(false)).map(|f| format!("Recent · {}", f.label())).unwrap_or_else(|| s.output_folder.as_ref().map(|f| f.label().to_string()).unwrap_or_else(|| "Source folder".to_string())), this.clone(), "adv-folder", folder_focus));
        {
            let t = this.clone();
            folder_children.push(toolbar_button(p, false, self.hover_t("adv-browse"), "adv-browse", "Browse…", move |_, _, cx| {
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        let picked = rfd::FileDialog::new().pick_folder();
                        match picked {
                            Some(path) => {
                                let folder = SaveFolder::from_path(&path.to_string_lossy());
                                if !view.adv_ui.recent_folders.iter().any(|f| f.value == folder.value) {
                                    view.adv_ui.recent_folders.push(folder.clone());
                                }
                                view.adv_ui.folder_error = false;
                                view.adv_ui.draft.set_output_folder(folder);
                                view.invalidate_advanced_preview();
                            }
                            None => view.adv_ui.folder_error = true,
                        }
                        cx.notify();
                    });
                }
            }));
        }
        if self.adv_ui.folder_error {
            folder_children.push(hint(p, "Could not open the folder picker. Try again.".to_string()));
        }
        page = page.child(card(p, folder_children));
        page
    }

    fn render_adv_preview(&mut self, this: WeakEntity<RootView>, p: Palette, cx: &mut Context<Self>) -> Div {
        if self.adv_ui.preview_dirty {
            self.refresh_advanced_preview();
        }
        let mut page = div().flex().flex_col().gap_2().child(heading(p, "Save preview"));
        page = page.child({
            let t = this.clone();
            toolbar_button(p, false, self.hover_t("adv-refresh"), "adv-refresh", "Refresh", move |_, _, cx| {
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.refresh_advanced_preview();
                        cx.notify();
                    });
                }
            })
        });
        if !self.adv_ui.preview_status.is_empty() {
            page = page.child(div().text_sm().child(self.adv_ui.preview_status.clone()));
        }
        if let Some(preview) = &self.adv_ui.preview {
            let range_text = format!(
                "{} – {} · {:.1} s",
                format_ticks(self.selection.start, self.duration),
                format_ticks(self.selection.stop, self.duration),
                (self.selection.stop - self.selection.start) as f64 / 10_000_000.0
            );
            page = page.child(div().text_sm().child(range_text));
            if let Some(plan) = &self.adv_ui.preview_plan {
                page = page.child(hint(p, format!("Folder: {}", plan.folder.display())));
            } else {
                // Plan failed: show the attempted destination / error, not just the option name.
                page = page.child(hint(p, crate::domain::saving_folder(&self.adv_ui.draft.settings(), self.file_path.as_ref().map(|p| p.as_ref()))));
            }
            if preview.mode != SaveMode::ShareOnly {
                let mut children = vec![heading(p, "Trim"), div().text_sm().child(fmt_size(preview.trim_estimate.as_ref().map(|e| e.bytes)))];
                if let Some(plan) = &self.adv_ui.preview_plan {
                    children.push(div().text_sm().child(plan.first.full_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                }
                children.push(hint(p, format!("Tracks: {}", if preview.trim_tracks.is_empty() { "no audio".into() } else { preview.trim_tracks.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(", ") })));
                page = page.child(card(p, children));
            }
            if preview.mode != SaveMode::Trim {
                let mut children = vec![heading(p, "Main file"), div().text_sm().child(fmt_size(preview.main_estimate.as_ref().map(|e| e.bytes)))];
                if let Some(plan) = &self.adv_ui.preview_plan {
                    if let Ok(main) = plan.main_file(&self.adv_ui.draft.settings()) {
                        children.push(div().text_sm().child(main.full_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                    }
                }
                children.push(hint(p, format!(
                    "Tracks: {} · {}",
                    if preview.share_tracks.is_empty() { "no audio".into() } else { preview.share_tracks.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(", ") },
                    preview.main_format.as_deref().unwrap_or("")
                )));
                page = page.child(card(p, children));
            }
            if !preview.warnings.is_empty() {
                page = page.child(div().text_sm().text_color(p.text_dim).child(preview.warnings.join("\n")));
            }
            if !preview.commands.is_empty() {
                page = page.child({
                    let t = this.clone();
                    toolbar_button(p, false, self.hover_t("adv-commands"), "adv-commands", if self.adv_ui.show_commands { "Hide FFmpeg options" } else { "FFmpeg options" }, move |_, _, cx| {
                        if let Some(entity) = t.upgrade() {
                            entity.update(cx, |view, cx| {
                                view.adv_ui.show_commands = !view.adv_ui.show_commands;
                                cx.notify();
                            });
                        }
                    })
                });
                if self.adv_ui.show_commands {
                    page = page.child(div().text_sm().child("FFmpeg writes temporary files. Save renames each one on success."));
                    page = page.child(div().text_sm().child(preview.commands.join("\n")));
                }
            }
        }
        page
    }
}

#[cfg(test)]
mod tests {
    // Headless UI regression for Advanced Save, mirroring `screenshot_mode`
    // in `main.rs` (wgpu headless renderer). Opt-in only: needs a GPU/
    // headless renderer and a real fixture (default `/tmp/cc-sample.mp4`).
    use crate::domain::LaunchOptions;
    use super::{AdvField, AdvPage, AdvancedCropState, AdvancedSaveUi, DialogKind, RootView, advanced_crop_state, audio_presence, check_encoders, check_encoders_with, encoder_names_present, opaque_panel, share_sound_hint, trim_sound_hint};
    use super::AudioPresence;
    use super::super::{palette, Palette};
    use crate::domain::LaunchTheme;
    use crate::domain::{MediaStreamOptions, SelectionRectangle, StreamTags};
    use super::super::{FileInfo, PopupKind};
    use crate::media::MediaInfo;
    use crate::domain::{AdvancedSaveSettings, AudioMode, AudioSelection, DuplicateSuffix, FragmentSelection, NamingSettings, ShareSettings, VideoSettings};
    use crate::encoder::{AdvancedSaveDraft, AudioTrackInfo, MediaFacts, VideoExtension, preview_export};
    use crate::encoder::execution::{ExportKind, build_export_command};
    use crate::config::AdvancedSavePreferences;
    use gpui::prelude::*;
    use gpui::{AnyWindowHandle, Context, HeadlessAppContext, Keystroke, Pixels, Point, TestAppContext, WindowHandle, point, px, size};
    use super::advanced_window::AdvancedWindow;
    use std::path::{Path, PathBuf};
    use gpui_platform::current_headless_renderer;
    use gpui_renderer_wgpu::CosmicTextSystem;
    use std::sync::Arc;

    fn crop_view(rect: Option<SelectionRectangle>, rotation: i32) -> RootView {
        let mut view = RootView::new(LaunchOptions::default());
        view.crop_mode = true;
        view.crop = rect;
        view.info = Some(Arc::new(MediaInfo {
            video_stream: Some(MediaStreamOptions { width: 640, height: 480, ..Default::default() }),
            video_rotation: rotation,
            ..Default::default()
        }));
        view
    }

    #[test]
    fn crop_state_absent_without_selection_or_crop_mode() {
        assert_eq!(advanced_crop_state(&crop_view(None, 0)), AdvancedCropState::Absent);
        let mut view = crop_view(Some(SelectionRectangle::new((0.0, 0.0), (10.0, 10.0))), 0);
        view.crop_mode = false;
        assert_eq!(advanced_crop_state(&view), AdvancedCropState::Absent);
    }

    #[test]
    fn crop_state_invalid_for_empty_or_out_of_bounds() {
        assert_eq!(advanced_crop_state(&crop_view(Some(SelectionRectangle::new((0.0, 0.0), (1.0, 1.0))), 0)), AdvancedCropState::Invalid);
        assert_eq!(advanced_crop_state(&crop_view(Some(SelectionRectangle::new((0.0, 0.0), (1000.0, 1000.0))), 0)), AdvancedCropState::Invalid);
    }

    #[test]
    fn crop_state_valid_and_rotation_aware() {
        let state = advanced_crop_state(&crop_view(Some(SelectionRectangle::new((0.0, 0.0), (10.0, 10.0))), 0));
        assert!(matches!(state, AdvancedCropState::Valid(c) if c.width == 10 && c.height == 10 && c.x == 0 && c.y == 0));
        // Stored 640×480, rotation 90° → display 480×640: height 500 fits display, not stored.
        let rotated = advanced_crop_state(&crop_view(Some(SelectionRectangle::new((0.0, 0.0), (10.0, 500.0))), 90));
        assert!(rotated.is_valid());
        assert!(advanced_crop_state(&crop_view(Some(SelectionRectangle::new((0.0, 0.0), (10.0, 500.0))), 0)).is_invalid());
    }

    #[test]
    fn encoder_names_present_uses_exact_tokens() {
        let sample = " V....D libx264              libx264 H.264\n V....D libx264rgb           libx264 RGB\n V....D libx265              libx265 H.265\n V....D h264_nvenc          NVIDIA NVENC H.264\n";
        assert_eq!(encoder_names_present(sample), vec!["libx264", "libx265", "h264_nvenc"]);
        assert!(encoder_names_present(" V....D libx264rgb only\n").is_empty());
    }

    #[test]
    fn opaque_panel_has_full_alpha() {
        // Surface check by RGB and alpha, not alpha alone: RGB preserved,
        // alpha forced to 1.0 in both themes (Light panel is translucent;
        // Dark panel is already opaque purple chrome).
        for theme in [LaunchTheme::Dark, LaunchTheme::Light] {
            let p: Palette = palette(theme);
            let o = opaque_panel(p);
            assert_eq!(o.a, 1.0);
            assert_eq!((o.r, o.g, o.b), (p.panel.r, p.panel.g, p.panel.b));
        }
        let light: Palette = palette(LaunchTheme::Light);
        assert_ne!(light.panel, opaque_panel(light), "light panel must differ only by alpha");
    }

    fn parity_5_settings() -> AdvancedSaveSettings {
        AdvancedSaveSettings {
            video: VideoSettings { reencode: false, encoder_name: "libx264".into(), preset: Some("medium".into()), height: None, frame_rate: None, bitrate_kbps: Some(4000) },
            audio: AudioSelection { mode: AudioMode::Selected, stream_indices: Some(vec![5]) },
            apply_audio_when_copying_video: true, share: ShareSettings { separate_file: true },
            naming: NamingSettings { trim_template: "<FILENAME> - Trim".into(), share_template: "<FILENAME> - Compressed".into(), suffix: DuplicateSuffix::Parentheses },
            trim_name: None, share_name: None, target_megabytes: None, output_extension: None,
            share_extension: VideoExtension::Mp4, output_folder: None, history_directory: None,
        }
    }
    fn parity_5_facts() -> MediaFacts {
        MediaFacts {
            source_path: "clip.mp4".into(), duration_ticks: 100_000_000, video_codec: "h264".into(),
            video_bitrate_bps: Some(20_000_000), primary_video_index: 0, video_width: 1920, video_height: 1080, video_rotation: 0,
            audio_tracks: vec![
                AudioTrackInfo { index: 2, bitrate_bps: Some(128_000), channels: Some(2), codec: "aac".into() },
                AudioTrackInfo { index: 5, bitrate_bps: Some(128_000), channels: Some(2), codec: "aac".into() },
            ],
            subtitle_codecs: vec![],
        }
    }

    #[test]
    fn parity_5_media() {
        // No file, even with a non-zero selection: export stays disabled.
        let mut v = RootView::new(LaunchOptions::default());
        v.selection = FragmentSelection::new(10_000_000);
        assert!(!v.adv_save_enabled(), "no file must not enable save");
        // Silent file (video, no audio): save is enabled, no audio choice required.
        v.file_path = Some(PathBuf::from("silent.mp4"));
        v.duration = 10_000_000;
        v.info = Some(Arc::new(MediaInfo { duration_ticks: 10_000_000, video_stream: Some(MediaStreamOptions { width: 640, height: 480, ..Default::default() }), ..Default::default() }));
        let mut silent_settings = parity_5_settings();
        silent_settings.audio = AudioSelection::for_profile(AudioMode::Mix);
        v.adv_ui.draft = AdvancedSaveDraft::new(silent_settings, AdvancedSavePreferences::default());
        assert!(v.adv_save_enabled(), "silent file must be saveable");
        // Stale Selected index 5 on a silent file must disable save.
        v.adv_ui.draft = AdvancedSaveDraft::new(parity_5_settings(), AdvancedSavePreferences::default());
        assert!(!v.adv_save_enabled(), "stale audio index must not enable save");
        // Video 0 + AAC 2,5: only 5 is mapped.
        let args = build_export_command(&parity_5_facts(), &parity_5_settings(), ExportKind::Share, 0, 10_000_000, None, VideoExtension::Mp4, Path::new("/tmp/out.mp4"), None).unwrap();
        assert!(args.windows(2).any(|p| p == ["-map", "0:5"]), "args: {args:?}");
        assert!(!args.contains(&"0:2".to_string()), "args: {args:?}");
        assert!(args.windows(2).any(|p| p == ["-map", "0:0"]), "args: {args:?}");
        // After switching to silent, the stale 0:5 mapping disappears.
        let mut silent = parity_5_facts(); silent.audio_tracks = vec![];
        let silent_args = build_export_command(&silent, &parity_5_settings(), ExportKind::Share, 0, 10_000_000, None, VideoExtension::Mp4, Path::new("/tmp/out.mp4"), None).unwrap();
        assert!(!silent_args.contains(&"0:5".to_string()), "silent args: {silent_args:?}");
        // Trim keeps every stream via -map 0.
        let trim_args = build_export_command(&parity_5_facts(), &parity_5_settings(), ExportKind::Trim, 0, 10_000_000, None, VideoExtension::Mp4, Path::new("/tmp/trim.mp4"), None).unwrap();
        assert!(trim_args.windows(2).any(|p| p == ["-map", "0"]), "trim args: {trim_args:?}");
        // Share with libx264/medium/4000k, matched by preview.
        let mut share_settings = parity_5_settings();
        share_settings.video.reencode = true;
        let share_args = build_export_command(&parity_5_facts(), &share_settings, ExportKind::Share, 0, 10_000_000, None, VideoExtension::Mp4, Path::new("/tmp/out.mp4"), None).unwrap();
        assert!(share_args.windows(2).any(|p| p == ["-c:v", "libx264"]), "args: {share_args:?}");
        assert!(share_args.windows(2).any(|p| p == ["-preset", "medium"]), "args: {share_args:?}");
        assert!(share_args.windows(2).any(|p| p == ["-b:v", "4000k"]), "args: {share_args:?}");
        let preview = preview_export(&share_settings, &parity_5_facts(), 0, 10_000_000, None);
        assert!(preview.commands.iter().any(|c| c.contains("-c:v libx264") && c.contains("-preset medium") && c.contains("-b:v 4000k")), "preview: {:?}", preview.commands);
        // Absent encoder and process failure are distinct statuses.
        let absent = check_encoders("libx999");
        assert!(absent.starts_with("Checked:") && absent.contains("is not available") || absent.starts_with("Could not check"), "absent: {absent}");
        let failed = check_encoders_with("/definitely-not-ffmpeg.exe", "libx264");
        assert_eq!(failed, "Could not check encoders — FFmpeg was not found or did not run.");
    }

    #[test]
    fn parity_5_stale_encoder_check_dropped() {
        let mut v = RootView::new(LaunchOptions::default());
        v.encoder_check_gen = 1;
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| v);
        entity.update(&mut cx, |v, cx| {
            let initial = v.adv_ui.encoder_status.clone();
            let (tx, rx) = std::sync::mpsc::channel::<(u64, String)>();
            v.encoder_check_rx = Some(rx);
            tx.send((0, "stale".into())).unwrap();
            v.poll_inner(cx);
            assert_eq!(v.adv_ui.encoder_status, initial, "stale check must be dropped");
            let (tx, rx) = std::sync::mpsc::channel::<(u64, String)>();
            v.encoder_check_rx = Some(rx);
            tx.send((1, "Checked: current".into())).unwrap();
            v.poll_inner(cx);
            assert_eq!(v.adv_ui.encoder_status, "Checked: current");
        });
    }

    #[test]
    fn parity_5_open_starts_encoder_check() {
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| RootView::new(LaunchOptions::default()));
        entity.update(&mut cx, |v, _cx| {
            v.open_advanced_save();
            assert!(v.encoder_check_rx.is_some(), "opening must start a non-blocking check");
        });
        let mut done = false;
        for _ in 0..40 {
            entity.update(&mut cx, |v, cx| v.poll_inner(cx));
            std::thread::sleep(std::time::Duration::from_millis(50));
            if entity.update(&mut cx, |v, _| v.adv_ui.encoder_status.starts_with("Checked:") || v.adv_ui.encoder_status.starts_with("Could not check")) { done = true; break; }
        }
        assert!(done, "encoder check must complete via polling");
    }

    #[test]
    fn parity_6_draft() {
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| RootView::new(LaunchOptions::default()));
        entity.update(&mut cx, |v, cx| {
            let before = std::fs::read(crate::config::config_path()).ok();
            v.open_advanced_save();
            let original = v.adv_ui.draft.settings();
            v.adv_ui.trim_name_text = "edited-trim".into();
            v.adv_set_name(AdvField::TrimName);
            let edited = v.adv_ui.draft.settings();
            assert_ne!(edited, original);
            // Reopening must keep exactly one draft, not reset it.
            v.open_advanced_save();
            assert_eq!(v.adv_ui.draft.settings(), edited);
            assert_eq!(v.dialog, Some(DialogKind::AdvancedSave));
            // Discard saves nothing and starts no export.
            v.discard_advanced();
            assert_eq!(v.dialog, None);
            assert_eq!(std::fs::read(crate::config::config_path()).ok(), before);
            assert!(v.encode_progress.is_none());
            // Reopen after discard returns the original state.
            v.open_advanced_save();
            assert_eq!(v.adv_ui.draft.settings(), original);
            // Quick Save defaults must not replace an active draft.
            v.adv_ui.trim_name_text = "edited-again".into();
            v.adv_set_name(AdvField::TrimName);
            let edited2 = v.adv_ui.draft.settings();
            v.load_advanced_defaults();
            assert_eq!(v.adv_ui.draft.settings(), edited2);
            // Fixture for confirm: valid media/selection, then an
            // erroneous plan must leave the draft untouched.
            v.info = Some(Arc::new(MediaInfo {
                duration_ticks: 100,
                video_stream: Some(crate::domain::MediaStreamOptions { codec_name: "h264".into(), ..Default::default() }),
                ..Default::default()
            }));
            v.file_path = Some(std::env::temp_dir().join("cc-draft.mp4"));
            v.selection = crate::domain::FragmentSelection::new(100);
            let mut video = v.adv_ui.draft.settings().video;
            video.reencode = true;
            video.encoder_name = "libx264".into();
            video.preset = Some("medium".into());
            video.bitrate_kbps = Some(1000);
            v.adv_ui.draft.set_video(video);
            v.adv_ui.draft.set_share(crate::domain::ShareSettings { separate_file: true });
            v.adv_ui.draft.set_share_extension(crate::encoder::VideoExtension::Mp4);
            v.adv_ui.draft.set_output_folder(crate::domain::SaveFolder::from_path(std::env::temp_dir().to_str().unwrap()));
            v.adv_ui.draft.set_share_name(Some(&"a".repeat(250))).unwrap();
            let erroneous = v.adv_ui.draft.settings();
            assert!(!v.confirm_advanced(cx), "erroneous plan must not launch");
            assert!(v.encode_progress.is_none());
            assert_eq!(v.dialog, Some(DialogKind::AdvancedSave));
            assert_eq!(v.adv_ui.draft.settings(), erroneous);
            // Valid fixture: first confirm launches exactly one job.
            v.adv_ui.draft.set_share_name(Some("corrected")).unwrap();
            assert!(v.confirm_advanced(cx), "valid draft must launch");
            assert!(v.encode_progress.is_some());
            assert!(!v.confirm_advanced(cx), "second confirm must not launch again");
            // Discarding a draft must not cancel a running export.
            v.discard_advanced();
            assert!(v.encode_progress.is_some());
            assert_eq!(v.dialog, Some(DialogKind::AdvancedSave));
        });
    }

    #[test]
    fn audio_hints_distinguish_missing_silent_and_audio() {
        let silent = Arc::new(MediaInfo { audio_streams: vec![], ..Default::default() });
        let with_audio = Arc::new(MediaInfo { audio_streams: vec![MediaStreamOptions { stream_index: 2, ..Default::default() }], ..Default::default() });
        assert_eq!(audio_presence(None), AudioPresence::Missing);
        assert_eq!(audio_presence(Some(&silent)), AudioPresence::Silent);
        assert_eq!(audio_presence(Some(&with_audio)), AudioPresence::WithAudio);
        assert_eq!(share_sound_hint(AudioMode::Copy, VideoExtension::Mp4, AudioPresence::Missing), "No recording");
        assert_eq!(share_sound_hint(AudioMode::Copy, VideoExtension::Mp4, AudioPresence::Silent), "No audio");
        assert_eq!(share_sound_hint(AudioMode::Selected, VideoExtension::Mp4, AudioPresence::Silent), "No audio");
        assert_eq!(share_sound_hint(AudioMode::Copy, VideoExtension::Mp4, AudioPresence::WithAudio), "Keep all audio tracks");
        assert_eq!(share_sound_hint(AudioMode::Mix, VideoExtension::Mp4, AudioPresence::WithAudio), "Mix to AAC");
        assert_eq!(share_sound_hint(AudioMode::Selected, VideoExtension::Mp4, AudioPresence::WithAudio), "Keep selected audio tracks");
        assert_eq!(trim_sound_hint(AudioPresence::Missing), "Copy video · No recording");
        assert_eq!(trim_sound_hint(AudioPresence::Silent), "Copy video · No audio");
        assert_eq!(trim_sound_hint(AudioPresence::WithAudio), "Copy video · Keep all audio tracks");
    }

    #[test]
    fn encoder_recheck_is_real_not_placeholder() {
        let status = check_encoders("libx264");
        assert!(!status.contains("VideoEncoderInfo"), "status leaked internal type: {status}");
        assert!(!status.contains("6 encoders listed"), "placeholder re-check: {status}");
        assert!(status.starts_with("Checked:") || status.starts_with("Could not check"), "unexpected re-check status: {status}");
    }

    fn keystroke(key: &str) -> Keystroke {
        Keystroke {
            modifiers: Default::default(),
            key: key.to_string(),
            key_char: None,
        }
    }

    fn update_root<F>(hcx: &mut HeadlessAppContext, handle: &WindowHandle<RootView>, f: F)
    where
        F: FnOnce(&mut RootView, &mut Context<RootView>),
    {
        hcx.update(|app| {
            let root = handle.entity(app).expect("root entity");
            root.update(app, f);
        });
    }

    fn advanced_window_handle(hcx: &mut HeadlessAppContext, handle: &WindowHandle<RootView>) -> WindowHandle<AdvancedWindow> {
        hcx.update(|app| {
            let root = handle.entity(app).expect("root entity");
            root.update(app, |view, _cx| view.advanced_window.clone().expect("advanced window missing"))
        })
    }

    fn capture_popup_settled_child(
        hcx: &mut HeadlessAppContext,
        root_handle: &WindowHandle<RootView>,
        child_handle: AnyWindowHandle,
        kind: PopupKind,
        key: &'static str,
        path: &Path,
        idle_path: &Path,
    ) {
        update_root(hcx, root_handle, |view, cx| {
            view.dismiss_popup();
            assert!(view.open_popup_from_key(kind, key), "popup needs measured bounds for {key}");
            assert!(view.popup.is_some(), "popup state missing after open");
            cx.notify();
        });
        hcx.advance_clock(std::time::Duration::from_millis(200));
        hcx.run_until_parked();
        capture_png(hcx, child_handle, path);
        assert_ne!(std::fs::read(path).unwrap(), std::fs::read(idle_path).unwrap(), "settled popup must differ from the idle render");
    }

    fn poll_until_media(hcx: &mut HeadlessAppContext, handle: &WindowHandle<RootView>) -> bool {
        for _ in 0..40 {
            update_root(hcx, handle, |view, cx| view.poll(cx));
            hcx.run_until_parked();
            let ready = hcx.update(|app| {
                let root = handle.entity(app).expect("root entity");
                root.update(app, |view, _cx| view.info.is_some())
            });
            if ready {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        false
    }

    fn capture_png_no_park(hcx: &mut HeadlessAppContext, handle: AnyWindowHandle, path: &Path) {
        // No run_until_parked: it advances the clock to the next
        // timer, which would complete a 160ms animation before the
        // intermediate frame is captured.
        let img = hcx.capture_screenshot(handle).expect("capture headless screenshot");
        img.save(path).expect("save screenshot");
        assert!(std::fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false), "screenshot missing or empty: {}", path.display());
    }

    fn capture_png(hcx: &mut HeadlessAppContext, handle: AnyWindowHandle, path: &Path) {
        hcx.run_until_parked();
        let img = hcx.capture_screenshot(handle).expect("capture headless screenshot");
        img.save(path).expect("save screenshot");
        assert!(
            std::fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false),
            "screenshot missing or empty: {}",
            path.display()
        );
    }

    /// Deliver the next frame the way a platform loop would: run the
    /// window's queued `on_next_frame` callbacks (the GPUI animation
    /// path), then park to redraw at the current simulated clock.
    fn simulate_next_frame(hcx: &mut HeadlessAppContext, handle: &WindowHandle<RootView>) -> usize {
        let count = hcx
            .update_window(handle.clone().into(), |_, window, cx| window.simulate_next_frame(cx))
            .unwrap_or(0);
        hcx.run_until_parked();
        count
    }

    /// Real pointer move through the window's event path, so the
    /// element's `on_hover` handler sets `hover_key` — no numeric
    /// `hover_anims` injection.
    fn simulate_mouse_move(hcx: &mut HeadlessAppContext, handle: &WindowHandle<RootView>, position: Point<Pixels>) {
        hcx.update_window(handle.clone().into(), |_, window, cx| window.simulate_mouse_move(position, cx)).expect("simulate mouse move");
        hcx.run_until_parked();
    }

    fn hover_progress(hcx: &mut HeadlessAppContext, handle: &WindowHandle<RootView>, key: &str) -> f32 {
        hcx.update(|app| {
            let root = handle.entity(app).expect("root entity");
            root.update(app, |view, _cx| view.hover_t(key))
        })
    }

    /// Centre of a trigger's captured bounds (painted by its canvas
    /// child), so a simulated move lands on the real element.
    fn trigger_center(hcx: &mut HeadlessAppContext, handle: &WindowHandle<RootView>, key: &str) -> Point<Pixels> {
        hcx.update(|app| {
            let root = handle.entity(app).expect("root entity");
            root.update(app, |view, _cx| {
                let bounds = view.trigger_bounds.lock().ok().and_then(|map| map.get(key).copied()).expect("trigger bounds not captured for hover target");
                point(px(bounds.origin.x.as_f32() + bounds.size.width.as_f32() / 2.0), px(bounds.origin.y.as_f32() + bounds.size.height.as_f32() / 2.0))
            })
        })
    }

    /// Frame-driven hover advance: advance the executor clock by
    /// `step_ms`, then deliver a frame with `simulate_next_frame`
    /// (render_inner advances the fade from the executor clock),
    /// until `accept` holds for the key's progress.
    fn frame_hover_until(hcx: &mut HeadlessAppContext, handle: &WindowHandle<RootView>, key: &str, step_ms: u64, accept: impl Fn(f32) -> bool) -> f32 {
        for _ in 0..24 {
            hcx.advance_clock(std::time::Duration::from_millis(step_ms));
            simulate_next_frame(hcx, handle);
            let t = hover_progress(hcx, handle, key);
            if accept(t) {
                return t;
            }
        }
        hover_progress(hcx, handle, key)
    }

    fn assert_screenshots_distinct(dir: &Path) {
        let paths = [
            "cc-adv-video.png",
            "cc-adv-audio.png",
            "cc-adv-output.png",
            "cc-adv-preview.png",
            "cc-adv-cancel.png",
        ]
        .iter()
        .map(|name| dir.join(name))
        .collect::<Vec<_>>();
        let bytes: Vec<Vec<u8>> = paths
            .iter()
            .map(|path| std::fs::read(path).unwrap_or_else(|e| panic!("read screenshot {}: {e}", path.display())))
            .collect();
        for i in 0..bytes.len() {
            for j in (i + 1)..bytes.len() {
                assert_ne!(bytes[i], bytes[j], "screenshots must be distinct: {} vs {}", paths[i].display(), paths[j].display());
            }
        }
    }

    #[test]
    #[ignore]
    fn advanced_save_headless_pages_target_preview_cancel() {
        let fixture = PathBuf::from(
            std::env::var("CLIP_CHOPPER_TEST_MEDIA").unwrap_or_else(|_| "/tmp/cc-sample.mp4".to_string()),
        );
        assert!(
            fixture.is_file(),
            "fixture missing: {} (set CLIP_CHOPPER_TEST_MEDIA)",
            fixture.display()
        );
        let dir = PathBuf::from(
            std::env::var("CLIP_CHOPPER_ADV_SCREENSHOT_DIR").unwrap_or_else(|_| "/tmp".to_string()),
        );

        let text_system: Arc<dyn gpui::PlatformTextSystem> = Arc::new(CosmicTextSystem::new("fallback"));
        let mut hcx = HeadlessAppContext::with_platform(text_system, Arc::new(()), current_headless_renderer);
        let handle = hcx
            .open_window(size(px(1280.0), px(800.0)), move |_, cx| {
                cx.new(|_| RootView::new(LaunchOptions::default()))
            })
            .expect("open headless window");
        hcx.run_until_parked();

        // Real media: probe the fixture, then open Advanced Save.
        update_root(&mut hcx, &handle, |view, cx| {
            view.open_file(fixture.clone());
            cx.notify();
        });
        assert!(poll_until_media(&mut hcx, &handle), "probe did not finish for {}", fixture.display());
        let adv_owner: AnyWindowHandle = handle.clone().into();
        update_root(&mut hcx, &handle, |view, cx| {
            view.show_advanced(adv_owner, cx);
            cx.notify();
        });
        hcx.run_until_parked();
        let adv_handle: AnyWindowHandle = advanced_window_handle(&mut hcx, &handle).into();
        update_root(&mut hcx, &handle, |view, _cx| {
            assert_eq!(view.dialog, Some(DialogKind::AdvancedSave));
            assert_eq!(view.adv_ui.page, AdvPage::Video);
            assert!(view.info.is_some(), "dialog opened without probed media");
        });
        capture_png(&mut hcx, adv_handle.clone(), &dir.join("cc-adv-video.png"));

        // All four pages render without panicking.
        update_root(&mut hcx, &handle, |view, cx| {
            view.adv_ui.page = AdvPage::Audio;
            cx.notify();
        });
        capture_png(&mut hcx, adv_handle.clone(), &dir.join("cc-adv-audio.png"));
        update_root(&mut hcx, &handle, |view, cx| {
            view.adv_ui.page = AdvPage::Output;
            cx.notify();
        });
        capture_png(&mut hcx, adv_handle.clone(), &dir.join("cc-adv-output.png"));
        update_root(&mut hcx, &handle, |view, cx| {
            view.adv_ui.page = AdvPage::Video;
            cx.notify();
        });

        // Target-size editing through the real key handler. The Target
        // field is only visible/rendered in target mode, so re-encode
        // alone does not make it focusable: enter target mode first,
        // as the RateControl popup does (`set_target_size` on the
        // current text, seeding Some(0.0)), then Tab-traverse to it
        // and type `2`. Directly focusing Target beforehand assumed
        // the old order and is pruned by handle_advanced_key.
        update_root(&mut hcx, &handle, |view, cx| {
            let mut v = view.adv_ui.draft.settings().video;
            v.reencode = true;
            view.adv_ui.draft.set_video(v);
            view.adv_ui.target_text.clear();
            view.adv_ui.draft.set_target_size(Some(&view.adv_ui.target_text.clone()));
            view.adv_ui.focus = None;
            view.focused_trigger = None;
            cx.notify();
        });
        capture_png(&mut hcx, adv_handle.clone(), &dir.join("cc-adv-target.png"));
        update_root(&mut hcx, &handle, |view, cx| {
            for _ in 0..10 {
                if view.adv_ui.focus == Some(AdvField::Target) {
                    break;
                }
                view.advance_advanced_focus_state(1);
            }
            assert_eq!(view.adv_ui.focus, Some(AdvField::Target), "Tab traversal must reach the Target field");
            cx.notify();
            view.handle_advanced_key(&keystroke("2"), cx);
        });
        update_root(&mut hcx, &handle, |view, _cx| {
            assert_eq!(view.adv_ui.target_text, "2");
            assert_eq!(view.adv_ui.draft.settings().target_megabytes, Some(2.0));
            assert!(view.adv_save_enabled(), "target-size draft should be saveable");
        });

        // Preview refreshes from the edited target, then renders.
        update_root(&mut hcx, &handle, |view, cx| {
            view.adv_ui.page = AdvPage::Preview;
            view.refresh_advanced_preview();
            cx.notify();
        });
        update_root(&mut hcx, &handle, |view, _cx| {
            assert!(view.adv_ui.preview.is_some(), "preview missing after refresh");
            assert!(!view.adv_ui.preview_dirty);
        });
        capture_png(&mut hcx, adv_handle.clone(), &dir.join("cc-adv-preview.png"));

        // Cancel via Escape closes the dialog (no encode running).
        update_root(&mut hcx, &handle, |view, cx| view.handle_advanced_key(&keystroke("escape"), cx));
        update_root(&mut hcx, &handle, |view, cx| view.poll(cx));
        update_root(&mut hcx, &handle, |view, _cx| {
            assert_eq!(view.dialog, None, "Escape must close Advanced Save");
            assert!(view.advanced_window.is_none(), "Escape must remove the child window");
        });
        capture_png(&mut hcx, handle.clone().into(), &dir.join("cc-adv-cancel.png"));
        assert_screenshots_distinct(&dir);
    }

    // Synthetic main-view layout regression: no fixture/probe. Files,
    // audio streams and prepared state are injected, then the real
    // render is captured at the checkpoint sizes (original, narrow,
    // popup). Reuses the headless helpers above.
    fn prepare_synthetic_layout(view: &mut RootView, sidebar_width: f32) {
        let now = std::time::SystemTime::now();
        view.files = [
            ("Desktop 2026.09.13 - 19.01.10.mp4", 12_000_000),
            ("Averylongunbrokenfilenamewithoutspacesnorhyphensforwrappingtests.mp4", 8_000_000),
            ("short.mp4", 1_000_000),
            ("Desktop 2026.09.13 - 19.01.10 (2).mp4", 12_000_000),
        ]
            .iter()
            .map(|(name, size)| FileInfo {
                name: name.to_string(),
                path: PathBuf::from(format!("/tmp/{name}")),
                size: *size,
                modified: now,
            })
            .collect();
        view.selected = Some(1);
        view.sidebar = true;
        view.sidebar_width = sidebar_width;
        view.duration = 150 * 10_000_000;
        view.position = 40 * 10_000_000;
        view.volume = 100;
        // Keep the paired volume label visible in the captures.
        view.vol_label_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(60));
        view.audio_stream = 3;
        view.info = Some(Arc::new(MediaInfo {
            duration_ticks: 150 * 10_000_000,
            video_stream: Some(MediaStreamOptions { width: 1920, height: 1080, ..Default::default() }),
            audio_streams: vec![
                MediaStreamOptions { stream_index: 1, ..Default::default() },
                MediaStreamOptions { stream_index: 2, ..Default::default() },
                MediaStreamOptions {
                    stream_index: 3,
                    tags: StreamTags {
                        title: Some("A very long descriptive audio track title for layout testing".to_string()),
                        language: Some("en".to_string()),
                    },
                    ..Default::default()
                },
            ],
            ..Default::default()
        }));
        view.encode_progress = Some(0.42);
    }

    fn set_reduce_motion(hcx: &mut HeadlessAppContext, on: bool) {
        hcx.update(|app| app.set_reduce_motion(on));
    }

    /// Open a popup and capture it settled: GPUI animations use the
    /// background executor clock, so drive it with `advance_clock`
    /// (not wall-time sleeps) and redraw explicitly.
    fn capture_popup_settled(
        hcx: &mut HeadlessAppContext,
        handle: &WindowHandle<RootView>,
        kind: PopupKind,
        key: &'static str,
        path: &Path,
        idle_path: &Path,
    ) {
        update_root(hcx, handle, |view, cx| {
            view.dismiss_popup();
            assert!(view.open_popup_from_key(kind, key), "popup needs measured bounds for {key}");
            assert!(view.popup.is_some(), "popup state missing after open");
            cx.notify();
        });
        hcx.advance_clock(std::time::Duration::from_millis(200));
        hcx.run_until_parked();
        capture_png(hcx, handle.clone().into(), path);
        assert_ne!(
            std::fs::read(path).unwrap(),
            std::fs::read(idle_path).unwrap(),
            "settled popup must differ from the idle render at the same window"
        );
    }

    fn synthetic_layout_headless_render_regression() {
        let dir = PathBuf::from(
            std::env::var("CLIP_CHOPPER_ADV_SCREENSHOT_DIR").unwrap_or_else(|_| "/tmp".to_string()),
        );
        std::fs::create_dir_all(&dir).expect("create screenshot dir");
        let text_system: Arc<dyn gpui::PlatformTextSystem> = Arc::new(CosmicTextSystem::new("fallback"));
        let mut hcx = HeadlessAppContext::with_platform(text_system, Arc::new(()), current_headless_renderer);
        let open = |hcx: &mut HeadlessAppContext, w: f32, h: f32, sidebar: f32| -> WindowHandle<RootView> {
            let handle = hcx
                .open_window(size(px(w), px(h)), move |_, cx| {
                    cx.new(|_| RootView::new(LaunchOptions::default()))
                })
                .expect("open headless window");
            update_root(&mut *hcx, &handle, |view, cx| {
                prepare_synthetic_layout(view, sidebar);
                cx.notify();
            });
            hcx.run_until_parked();
            handle
        };
        set_reduce_motion(&mut hcx, true);
        let original = open(&mut hcx, 1424.0, 744.0, 268.0);
        capture_png(&mut hcx, original.clone().into(), &dir.join("cc4-original.png"));
        for width in [140.0, 200.0, 240.0, 300.0] {
            update_root(&mut hcx, &original, |view, cx| {
                view.sidebar_width = width;
                cx.notify();
            });
            capture_png(&mut hcx, original.clone().into(), &dir.join(format!("cc4-narrow-{width:.0}.png")));
        }
        let mid = open(&mut hcx, 800.0, 600.0, 300.0);
        capture_png(&mut hcx, mid.clone().into(), &dir.join("cc4-800x600.png"));
        let small = open(&mut hcx, 640.0, 480.0, 300.0);
        capture_png(&mut hcx, small.clone().into(), &dir.join("cc4-640x480.png"));
        // Narrow blocker: the measured volume slider must lie fully
        // inside the 640px viewport (knob not cut off), with the
        // paired volume label rendered (prepare keeps it visible).
        update_root(&mut hcx, &small, |view, _cx| {
            let b = view.vol_bounds.lock().ok().and_then(|g| *g).expect("vol_bounds not captured at 640x480");
            assert!(b.origin.x.as_f32() >= 0.0, "volume slider starts offscreen");
            assert!(
                b.origin.x.as_f32() + b.size.width.as_f32() <= 640.0,
                "volume slider cut off at right edge: right={} > 640",
                b.origin.x.as_f32() + b.size.width.as_f32()
            );
        });
        // Hover motion, frame-driven (no poll): move the pointer onto
        // the real tr-play button (its captured bounds) so on_hover
        // sets hover_key, then advance the fade only via
        // advance_clock + simulate_next_frame — render_inner advances
        // it from the executor clock. A baseline frame first primes
        // hover_last, so the first advance does not jump straight to
        // 1.0.
        set_reduce_motion(&mut hcx, false);
        simulate_next_frame(&mut hcx, &original);
        let play_center = trigger_center(&mut hcx, &original, "tr-play");
        simulate_mouse_move(&mut hcx, &original, play_center);
        update_root(&mut hcx, &original, |view, _cx| assert_eq!(view.hover_key.as_deref(), Some("tr-play"), "real hover must set hover_key"));
        let hover_mid = frame_hover_until(&mut hcx, &original, "tr-play", 60, |t| (0.05..1.0).contains(&t));
        assert!((0.0..1.0).contains(&hover_mid), "hover intermediate progress must be partial: {hover_mid}");
        capture_png(&mut hcx, original.clone().into(), &dir.join("cc4-hover-mid.png"));
        let hover_in = frame_hover_until(&mut hcx, &original, "tr-play", 60, |t| t >= 1.0);
        assert_eq!(hover_in, 1.0, "hover must settle at 1.0");
        capture_png(&mut hcx, original.clone().into(), &dir.join("cc4-hover-in.png"));
        // Move off the button (video-host area): on_hover(false)
        // clears hover_key, then frame-advance the reversal to a
        // partial value and finally to 0.
        simulate_mouse_move(&mut hcx, &original, point(px(700.0), px(200.0)));
        update_root(&mut hcx, &original, |view, _cx| assert_ne!(view.hover_key.as_deref(), Some("tr-play"), "leaving must clear hover_key"));
        let hover_out = frame_hover_until(&mut hcx, &original, "tr-play", 60, |t| (0.0..1.0).contains(&t));
        assert!((0.0..1.0).contains(&hover_out), "reversal intermediate must be partial: {hover_out}");
        capture_png(&mut hcx, original.clone().into(), &dir.join("cc4-hover-out.png"));
        let hover_off = frame_hover_until(&mut hcx, &original, "tr-play", 60, |t| t <= 0.001);
        assert_eq!(hover_off, 0.0, "hover must settle back at 0.0");
        // Idle regression: 200ms (> the 120ms fade) of inactivity
        // must not count toward a fade starting on mouse-in/out.
        // The target change resets hover_last on the GPUI clock, so
        // a first 30ms frame is partial (0.25 in / 0.75 out),
        // not a snap to the target.
        hcx.advance_clock(std::time::Duration::from_millis(200));
        simulate_mouse_move(&mut hcx, &original, play_center);
        update_root(&mut hcx, &original, |view, _cx| assert_eq!(view.hover_key.as_deref(), Some("tr-play"), "idle mouse-in must set hover_key"));
        hcx.advance_clock(std::time::Duration::from_millis(30));
        simulate_next_frame(&mut hcx, &original);
        let idle_in = hover_progress(&mut hcx, &original, "tr-play");
        assert!((0.2..0.3).contains(&idle_in), "idle mouse-in must start partial, not snap: {idle_in}");
        let idle_in_settled = frame_hover_until(&mut hcx, &original, "tr-play", 60, |t| t >= 1.0);
        assert_eq!(idle_in_settled, 1.0, "idle mouse-in must settle at 1.0");
        hcx.advance_clock(std::time::Duration::from_millis(200));
        simulate_mouse_move(&mut hcx, &original, point(px(700.0), px(200.0)));
        update_root(&mut hcx, &original, |view, _cx| assert_ne!(view.hover_key.as_deref(), Some("tr-play"), "idle mouse-out must clear hover_key"));
        hcx.advance_clock(std::time::Duration::from_millis(30));
        simulate_next_frame(&mut hcx, &original);
        let idle_out = hover_progress(&mut hcx, &original, "tr-play");
        assert!((0.7..0.8).contains(&idle_out), "idle mouse-out must start partial, not snap: {idle_out}");
        let idle_off = frame_hover_until(&mut hcx, &original, "tr-play", 60, |t| t <= 0.001);
        assert_eq!(idle_off, 0.0, "idle mouse-out must settle back at 0.0");
        assert_ne!(std::fs::read(dir.join("cc4-hover-mid.png")).unwrap(), std::fs::read(dir.join("cc4-hover-in.png")).unwrap(), "intermediate hover fill must differ from settled");
        assert_ne!(std::fs::read(dir.join("cc4-hover-out.png")).unwrap(), std::fs::read(dir.join("cc4-hover-in.png")).unwrap(), "reversal intermediate must differ from settled");
        // Popup motion: intermediate (40ms of the 160ms opening) then
        // settled, then reopened (generation bump replays it).
        // Popup settled: reduce_motion on BEFORE opening, so the first
        // layout renders the end state (asserted != idle inside helper).
        set_reduce_motion(&mut hcx, true);
        capture_popup_settled(&mut hcx, &original, PopupKind::Sort, "sb-sort", &dir.join("cc4-popup-settled.png"), &dir.join("cc4-narrow-300.png"));
        // Popup intermediate: mount first (first layout sets
        // AnimationState.start at the current clock), then advance
        // 40 ms and deliver a frame with simulate_next_frame, so the
        // draw computes a partial delta; advance past 160 ms and
        // deliver another frame for the settled animated frame.
        set_reduce_motion(&mut hcx, false);
        update_root(&mut hcx, &original, |view, cx| {
            view.dismiss_popup();
            assert!(view.open_popup_from_key(PopupKind::Sort, "sb-sort"), "intermediate needs bounds");
            cx.notify();
        });
        hcx.run_until_parked(); // mount: start = now, delta 0
        hcx.advance_clock(std::time::Duration::from_millis(40));
        simulate_next_frame(&mut hcx, &original); // draw at elapsed 40 ms
        capture_png_no_park(&mut hcx, original.clone().into(), &dir.join("cc4-popup-intermediate.png"));
        hcx.advance_clock(std::time::Duration::from_millis(200));
        simulate_next_frame(&mut hcx, &original); // draw past 160 ms: done
        capture_png_no_park(&mut hcx, original.clone().into(), &dir.join("cc4-popup-settled-anim.png"));
        assert_ne!(std::fs::read(dir.join("cc4-popup-intermediate.png")).unwrap(), std::fs::read(dir.join("cc4-popup-settled-anim.png")).unwrap(), "animated intermediate must differ from animated settled");
        assert_ne!(std::fs::read(dir.join("cc4-popup-intermediate.png")).unwrap(), std::fs::read(dir.join("cc4-narrow-300.png")).unwrap(), "animated intermediate must differ from idle");
        assert_eq!(std::fs::read(dir.join("cc4-popup-settled-anim.png")).unwrap(), std::fs::read(dir.join("cc4-popup-settled.png")).unwrap(), "animated settled must equal reduce_motion settled");
        // Reopen with reduce_motion OFF: generation bump replays the
        // opening, so capture a genuine intermediate then the settled
        // reopened frame the same way.
        set_reduce_motion(&mut hcx, false);
        update_root(&mut hcx, &original, |view, cx| {
            view.dismiss_popup();
            assert!(view.open_popup_from_key(PopupKind::Sort, "sb-sort"), "reopen needs bounds");
            cx.notify();
        });
        hcx.run_until_parked(); // mount: start = now
        hcx.advance_clock(std::time::Duration::from_millis(40));
        simulate_next_frame(&mut hcx, &original);
        capture_png_no_park(&mut hcx, original.clone().into(), &dir.join("cc4-popup-reopen-intermediate.png"));
        hcx.advance_clock(std::time::Duration::from_millis(200));
        simulate_next_frame(&mut hcx, &original);
        capture_png_no_park(&mut hcx, original.clone().into(), &dir.join("cc4-popup-reopen.png"));
        assert_ne!(std::fs::read(dir.join("cc4-popup-reopen-intermediate.png")).unwrap(), std::fs::read(dir.join("cc4-popup-reopen.png")).unwrap(), "reopened intermediate must differ from reopened settled");
        assert_eq!(std::fs::read(dir.join("cc4-popup-reopen.png")).unwrap(), std::fs::read(dir.join("cc4-popup-settled.png")).unwrap(), "reopened settled must equal reduce_motion settled");
        assert_ne!(std::fs::read(dir.join("cc4-popup-reopen.png")).unwrap(), std::fs::read(dir.join("cc4-narrow-300.png")).unwrap(), "reopened popup must differ from idle");
        // Deterministic settled popups, dark then light: Sort, long
        // Audio label, and an Advanced dropdown.
        set_reduce_motion(&mut hcx, true);
        let idle_dark = dir.join("cc4-narrow-300.png");
        capture_popup_settled(&mut hcx, &original, PopupKind::Sort, "sb-sort", &dir.join("cc4-popup-dark-sort.png"), &idle_dark);
        capture_popup_settled(&mut hcx, &original, PopupKind::AudioTracks, "audio-select", &dir.join("cc4-popup-dark-audio.png"), &idle_dark);
        update_root(&mut hcx, &original, |view, cx| {
            view.dismiss_popup();
            view.open_advanced_save();
            // Preset combo only renders in re-encode mode.
            let mut v = view.adv_ui.draft.settings().video;
            v.reencode = true;
            view.adv_ui.draft.set_video(v);
            view.show_advanced(original.clone().into(), cx);
            cx.notify();
        });
        hcx.run_until_parked();
        let adv_dark: AnyWindowHandle = advanced_window_handle(&mut hcx, &original).into();
        capture_popup_settled_child(&mut hcx, &original, adv_dark, PopupKind::Preset, "adv-preset", &dir.join("cc4-popup-dark-advanced.png"), &dir.join("cc4-popup-dark-audio.png"));
        update_root(&mut hcx, &original, |view, cx| {
            view.dismiss_popup();
            view.dialog = None;
            view.palette = palette(LaunchTheme::Light);
            cx.notify();
        });
        capture_png(&mut hcx, original.clone().into(), &dir.join("cc4-light-idle.png"));
        let idle_light = dir.join("cc4-light-idle.png");
        capture_popup_settled(&mut hcx, &original, PopupKind::Sort, "sb-sort", &dir.join("cc4-popup-light-sort.png"), &idle_light);
        capture_popup_settled(&mut hcx, &original, PopupKind::AudioTracks, "audio-select", &dir.join("cc4-popup-light-audio.png"), &idle_light);
        update_root(&mut hcx, &original, |view, cx| {
            view.dismiss_popup();
            view.open_advanced_save();
            let mut v = view.adv_ui.draft.settings().video;
            v.reencode = true;
            view.adv_ui.draft.set_video(v);
            view.show_advanced(original.clone().into(), cx);
            cx.notify();
        });
        hcx.run_until_parked();
        let adv_light: AnyWindowHandle = advanced_window_handle(&mut hcx, &original).into();
        capture_popup_settled_child(&mut hcx, &original, adv_light, PopupKind::Preset, "adv-preset", &dir.join("cc4-popup-light-advanced.png"), &dir.join("cc4-popup-light-audio.png"));
    }

    #[test]
    #[ignore]
    fn synthetic_layout_headless_render_regression_test() {
        synthetic_layout_headless_render_regression();
    }

    #[test]
    fn reset_buttons_have_distinct_accessible_names() {
        assert_eq!(RootView::adv_reset_button_label(false), "Reset share name");
        assert_eq!(RootView::adv_reset_button_label(true), "Reset trim name");
        assert_ne!(RootView::adv_reset_button_label(false), RootView::adv_reset_button_label(true));
        let view = RootView::new(LaunchOptions::default());
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            let share = view.adv_reset_button(crate::app::palette(LaunchTheme::Light), entity.downgrade(), "adv-reset-share", false, cx);
            let trim = view.adv_reset_button(crate::app::palette(LaunchTheme::Light), entity.downgrade(), "adv-reset-trim", true, cx);
            // Both buttons build; distinct names come from the helper
            // asserted above, and each sets .role(Role::Button) +
            // aria_label inside adv_reset_button so GPUI exposes it.
            let _ = share; let _ = trim;
        });
    }
}
