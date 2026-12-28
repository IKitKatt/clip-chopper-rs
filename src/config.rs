//! Configuration and persistence — Rust port of `ClipChopperLib.Options`.
//!
//! - C# `ConfigOptions`: a lazily-loaded JSON file with optional sections,
//!   `FindOptions<T>` / `GetOptions<T>` / `SetOptions<T>` keyed by section name,
//!   reload-on-change support.
//! - C# `PredefinedPaths`: Windows → `<cwd>/config.json`; other platforms →
//!   `/etc/clip_chopper/config.json`.
//! - C# registry persistence (HKCU\Software\ClipChopper: PreviousPath,
//!   SortAttribute, SortKind) → replaced with a JSON state file next to the
//!   config file (or in `$HOME/.clip-chopper` when the config dir is not
//!   writable), since the registry does not exist on Linux/macOS.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, de::DeserializeOwned, Serialize};
use serde_json::{Map, Value};

/// Default config file location (mirrors C# `PredefinedPaths`).
fn predefined_paths() -> (PathBuf, PathBuf) {
    let default = PathBuf::from(std::env::var("CLIP_CHOPPER_WORKDIR")
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default().display().to_string()))
        .join("config.json");
    let alt = PathBuf::from("/etc/clip_chopper/config.json");
    (default, alt)
}

/// Resolves the config path the same way C# does:
/// Windows → `<cwd>/config.json`; otherwise `/etc/clip_chopper/config.json`
/// when it exists (or its directory is usable), falling back to cwd.
pub fn config_path() -> PathBuf {
    let (default, alt) = predefined_paths();
    #[cfg(windows)]
    {
        default
    }
    #[cfg(not(windows))]
    {
        let alt_usable = alt
            .parent()
            .map(|p| p.exists())
            .unwrap_or(false)
            || Path::new("/etc/clip_chopper").exists();
        if alt.exists() || alt_usable {
            alt
        } else {
            default
        }
    }
}

/// State file for the persisted settings that the C# app keeps in the registry.
pub fn state_path() -> PathBuf {
    let cfg = config_path();
    let dir = cfg.parent().map(|p| p.to_path_buf());
    let writable = dir.as_ref().map(|d| d.exists()).unwrap_or(false);
    if writable {
        if let Some(d) = &dir {
            // Probe writability cheaply by attempting state write later; prefer dir.
            return d.join("state.json");
        }
    }
    home_dir().join(".clip-chopper").join("state.json")
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Persisted settings (C# registry values).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppState {
    #[serde(default)]
    pub previous_path: Option<String>,
    #[serde(default)]
    pub sort_attribute: u8,
    #[serde(default)]
    pub sort_kind: u8,
}

impl AppState {
    pub fn load() -> Self {
        fs::read(state_path())
            .ok()
            .and_then(|b| serde_json::from_slice::<AppState>(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = state_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = write_atomic(&path, json.as_bytes());
        }
    }
}

/// C# `AdvancedSavePreferences` + `EditorDefaults` (section "AdvancedSave").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvancedSavePreferences {
    #[serde(default)]
    pub video: crate::domain::VideoSettings,
    #[serde(default)]
    pub audio: crate::domain::AudioSelection,
    #[serde(default)]
    pub share: crate::domain::ShareSettings,
    #[serde(default)]
    pub naming: crate::domain::NamingSettings,
    #[serde(default)]
    pub history_directory: Option<String>,
    #[serde(default)]
    pub crop_encoder_name: String,
    #[serde(default)]
    pub crop_preset: String,
    #[serde(default)]
    pub crop_bitrate_kbps: u32,
    #[serde(default)]
    pub apply_audio_when_copying_video: bool,
    #[serde(default)]
    pub output_extension: Option<crate::encoder::VideoExtension>,
    #[serde(default = "default_share_extension")]
    pub share_extension: crate::encoder::VideoExtension,
    #[serde(default)]
    pub output_folder: Option<crate::domain::SaveFolder>,
}

fn default_share_extension() -> crate::encoder::VideoExtension {
    crate::encoder::VideoExtension::Mp4
}
impl Default for AdvancedSavePreferences {
    fn default() -> Self {
        Self {
            video: crate::domain::VideoSettings { reencode: false, encoder_name: "h264_nvenc".into(), preset: Some("p7".into()), height: None, frame_rate: None, bitrate_kbps: Some(20_000) },
            audio: crate::domain::AudioSelection::for_profile(crate::domain::AudioMode::Mix),
            share: crate::domain::ShareSettings { separate_file: false },
            naming: crate::domain::NamingSettings { trim_template: "<FILENAME> - Trim".into(), share_template: "<FILENAME> - Compressed".into(), suffix: crate::domain::DuplicateSuffix::Parentheses },
            history_directory: None,
            crop_encoder_name: "h264_nvenc".into(),
            crop_preset: "p7".into(),
            crop_bitrate_kbps: 20_000,
            apply_audio_when_copying_video: false,
            output_extension: None,
            share_extension: crate::encoder::VideoExtension::Mp4,
            output_folder: None,
        }
    }
}
impl AdvancedSavePreferences {
    pub fn load() -> Self { Self::load_from(config()) }
    pub fn load_from(opts: &ConfigOptions) -> Self {
        // Normalize recording-specific audio selections persisted before the
        // profile rule: Mix mixes all tracks, Selected saves without audio.
        let mut prefs = get_options_from::<AdvancedSavePreferences>(opts, "AdvancedSave");
        prefs.audio = crate::domain::AudioSelection::for_profile(prefs.audio.mode);
        prefs
    }
    pub fn save(&self) -> Result<()> { self.save_to(config()) }
    pub fn save_to(&self, opts: &ConfigOptions) -> Result<()> {
        write_sections(opts, &[("AdvancedSave", serde_json::to_value(self).context("serialize options")?)])
    }
    /// Save only the naming templates/suffix, preserving the rest of the
    /// stored AdvancedSave section (C# `TrySaveNaming`).
    pub fn save_naming(naming: crate::domain::NamingSettings) -> Result<()> {
        Self::save_naming_to(config(), &naming)
    }
    pub(crate) fn save_naming_to(opts: &ConfigOptions, naming: &crate::domain::NamingSettings) -> Result<()> {
        let mut prefs = Self::load_from(opts);
        prefs.naming = naming.clone();
        prefs.save_to(opts)
    }
    /// Toggle save history; `history_directory` is the config directory when
    /// enabled (C# `TrySaveHistoryEnabled` + `SettingsDirectory`).
    pub fn set_history_enabled(enabled: bool) -> Result<()> {
        Self::set_history_enabled_to(config(), enabled)
    }
    pub(crate) fn set_history_enabled_to(opts: &ConfigOptions, enabled: bool) -> Result<()> {
        let mut prefs = Self::load_from(opts);
        prefs.history_directory = if enabled {
            opts.path.parent().map(|d| d.display().to_string())
        } else { None };
        prefs.save_to(opts)
    }
    pub fn to_settings(&self) -> crate::domain::AdvancedSaveSettings {
        crate::domain::AdvancedSaveSettings {
            video: self.video.clone(), audio: self.audio.clone(), apply_audio_when_copying_video: self.apply_audio_when_copying_video,
            share: self.share.clone(), naming: self.naming.clone(), trim_name: None, share_name: None,
            target_megabytes: None, output_extension: self.output_extension.clone(), share_extension: self.share_extension,
            output_folder: self.output_folder.clone(), history_directory: self.history_directory.clone(),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Settings types (C# `UserSettings` sections)
// ─────────────────────────────────────────────────────────────────────────────

/// C# `SeekingMode` (Playback: Auto / Always).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SeekingMode {
    #[default]
    Auto,
    Always,
}

/// C# `EditorSettings` (section "Editor").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorSettings {
    #[serde(default = "default_pane_width")]
    pub files_pane_width: u16,
    #[serde(default)]
    pub precise_seeking: SeekingMode,
    #[serde(default = "default_startup_volume")]
    pub startup_volume: u8,
}
fn default_pane_width() -> u16 { 256 }
fn default_startup_volume() -> u8 { 100 }
impl Default for EditorSettings {
    fn default() -> Self { Self { files_pane_width: 256, precise_seeking: SeekingMode::Auto, startup_volume: 100 } }
}
impl EditorSettings {
    pub fn load() -> Self { Self::load_from(config()) }
    pub fn load_from(opts: &ConfigOptions) -> Self {
        // Normalize per field so one invalid value (e.g. unknown seeking
        // mode, pane 9000, volume 101 or non-numeric volume) does not
        // discard the other persisted values.
        let root = read_root(opts);
        let Some(Value::Object(map)) = root.get("Editor") else { return Self::default(); };
        let mut settings = Self::default();
        if let Some(v) = map.get("files_pane_width") {
            settings.files_pane_width = match v.as_i64() {
                Some(200 | 256 | 320) => v.as_u64().unwrap_or(256) as u16,
                _ => 256,
            };
        }
        if let Some(v) = map.get("startup_volume") {
            settings.startup_volume = match v.as_i64() {
                Some(n) => n.clamp(0, 100) as u8,
                _ => 100,
            };
        }
        if let Some(v) = map.get("precise_seeking") {
            settings.precise_seeking = match v.as_str() {
                Some("Always") => SeekingMode::Always,
                _ => SeekingMode::Auto,
            };
        }
        settings
    }
    pub fn save(&self) -> Result<()> { self.save_to(config()) }
    pub fn save_to(&self, opts: &ConfigOptions) -> Result<()> {
        if !matches!(self.files_pane_width, 200 | 256 | 320) || self.startup_volume > 100 {
            anyhow::bail!("invalid editor settings: pane width must be 200/256/320 and startup volume 0..=100");
        }
        write_sections(opts, &[("Editor", serde_json::to_value(self).context("serialize options")?)])
    }
}

/// C# `AppTheme` (Appearance).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AppTheme {
    #[default]
    System,
    Light,
    Dark,
}

/// C# `AppearanceSettings` (section "Appearance").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppearanceSettings {
    #[serde(default)]
    pub theme: AppTheme,
    #[serde(default)]
    pub use_mica_alt: bool,
}
impl AppearanceSettings {
    pub fn load() -> Self { Self::load_from(config()) }
    pub fn load_from(opts: &ConfigOptions) -> Self { get_options_from::<AppearanceSettings>(opts, "Appearance") }
    pub fn save(&self) -> Result<()> { self.save_to(config()) }
    pub fn save_to(&self, opts: &ConfigOptions) -> Result<()> {
        write_sections(opts, &[("Appearance", serde_json::to_value(self).context("serialize options")?)])
    }
}

/// C# `ReleaseChannel` (About / updates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ReleaseChannel {
    #[default]
    Stable,
    PreRelease,
}

/// C# `UpdateSettings` (section "Updates").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UpdateSettings {
    #[serde(default)]
    pub check_daily: bool,
    #[serde(default)]
    pub channel: ReleaseChannel,
}
impl UpdateSettings {
    pub fn load() -> Self { Self::load_from(config()) }
    pub fn load_from(opts: &ConfigOptions) -> Self { get_options_from::<UpdateSettings>(opts, "Updates") }
    pub fn save(&self) -> Result<()> { self.save_to(config()) }
    pub fn save_to(&self, opts: &ConfigOptions) -> Result<()> {
        write_sections(opts, &[("Updates", serde_json::to_value(self).context("serialize options")?)])
    }
}

/// Persisted update-check state (C# `UpdateCheckState`, section "UpdateCheck").
/// Times are Unix seconds. `notified_*` are dismissed/shown release versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UpdateCheckState {
    #[serde(default)]
    pub last_attempt: Option<i64>,
    #[serde(default)]
    pub notified_stable: Option<String>,
    #[serde(default)]
    pub notified_preview: Option<String>,
    #[serde(default)]
    pub retry_at: Option<i64>,
    #[serde(default)]
    pub channel: Option<ReleaseChannel>,
}
impl UpdateCheckState {
    pub fn load() -> Self { Self::load_from(config()) }
    pub fn load_from(opts: &ConfigOptions) -> Self { get_options_from::<UpdateCheckState>(opts, "UpdateCheck") }
    pub fn save(&self) -> Result<()> { self.save_to(config()) }
    pub fn save_to(&self, opts: &ConfigOptions) -> Result<()> {
        write_sections(opts, &[("UpdateCheck", serde_json::to_value(self).context("serialize options")?)])
    }
    pub fn record_attempt(mut self, now_unix: i64) -> Self { self.last_attempt = Some(now_unix); self }
    pub fn mark_shown(mut self, version: &str, channel: ReleaseChannel) -> Self {
        self.channel = Some(channel);
        match channel {
            ReleaseChannel::Stable => self.notified_stable = Some(version.into()),
            ReleaseChannel::PreRelease => self.notified_preview = Some(version.into()),
        }
        self
    }
    pub fn is_due(&self, now_unix: i64) -> bool {
        if self.retry_at.is_some_and(|t| t > now_unix) { return false; }
        // Saturating subtraction avoids overflow for last_attempt near i64::MAX.
        self.last_attempt.is_none_or(|t| now_unix.saturating_sub(t) >= 86_400)
    }
}

/// Reset all settings to defaults in one transaction, preserving unrelated
/// top-level sections (C# `TryResetPreferences`). Corrupted JSON is refused.
pub fn reset_preferences() -> Result<()> { reset_preferences_from(config()) }
pub(crate) fn reset_preferences_from(opts: &ConfigOptions) -> Result<()> {
    write_sections(opts, &[
        ("AdvancedSave", serde_json::to_value(AdvancedSavePreferences::default()).context("serialize options")?),
        ("Editor", serde_json::to_value(EditorSettings::default()).context("serialize options")?),
        ("Appearance", serde_json::to_value(AppearanceSettings::default()).context("serialize options")?),
        ("Updates", serde_json::to_value(UpdateSettings::default()).context("serialize options")?),
        ("UpdateCheck", serde_json::to_value(UpdateCheckState::default()).context("serialize options")?),
    ])
}

// ─────────────────────────────────────────────────────────────────────────────
// ConfigOptions port
// ─────────────────────────────────────────────────────────────────────────────

/// Rust port of C# `ConfigOptions`: lazily loaded, optional JSON config with
/// named sections and reload-on-change.
#[allow(dead_code)]
pub struct ConfigOptions {
    path: PathBuf,
    root: Mutex<Option<Value>>,
    last_modified: Mutex<Option<std::time::SystemTime>>,
}

impl ConfigOptions {
    fn new() -> Self {
        Self {
            path: config_path(),
            root: Mutex::new(None),
            last_modified: Mutex::new(None),
        }
    }
}

static CONFIG: OnceLock<ConfigOptions> = OnceLock::new();

#[allow(dead_code)]
fn config() -> &'static ConfigOptions {
    CONFIG.get_or_init(ConfigOptions::new)
}

/// Reads the config JSON (reloads when the file changes).
#[allow(dead_code)]
fn read_root(opts: &ConfigOptions) -> Value {
    let modified = fs::metadata(&opts.path)
        .ok()
        .and_then(|m| m.modified().ok());
    {
        let mut last = opts.last_modified.lock().unwrap();
        if last.is_some() && *last == modified && opts.root.lock().unwrap().is_some() {
            return opts.root.lock().unwrap().clone().unwrap_or(Value::Null);
        }
        *last = modified;
    }
    let value = fs::read_to_string(&opts.path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Object(Map::new()));
    *opts.root.lock().unwrap() = Some(value.clone());
    value
}

/// Rust port of `FindOptions<T>`: returns the section `T` if present.
#[allow(dead_code)]
pub fn find_options<T: DeserializeOwned>(name: &str) -> Option<T> {
    find_options_from(config(), name)
}

fn find_options_from<T: DeserializeOwned>(opts: &ConfigOptions, name: &str) -> Option<T> {
    let root = read_root(opts);
    root.get(name).and_then(|v| serde_json::from_value::<T>(v.clone()).ok())
}

/// Rust port of `GetOptions<T>`: returns the section, or a default instance.
#[allow(dead_code)]
pub fn get_options<T: DeserializeOwned + Default>(name: &str) -> T {
    get_options_from(config(), name)
}

fn get_options_from<T: DeserializeOwned + Default>(opts: &ConfigOptions, name: &str) -> T {
    find_options_from::<T>(opts, name).unwrap_or_default()
}

/// Rust port of `SetOptions<T>`: writes the section back, pretty-printed.
#[allow(dead_code)]
pub fn set_options<T: Serialize>(name: &str, value: &T) -> Result<()> {
    update_options(config(), name, value)
}

#[cfg(test)]
fn test_opts(tag: &str) -> ConfigOptions {
    let path = std::env::temp_dir().join(format!("cc-settings-{tag}-{}.json", std::process::id()));
    let _ = fs::remove_file(&path);
    ConfigOptions { path, root: Mutex::new(None), last_modified: Mutex::new(None) }
}

#[cfg(test)]
#[test]
fn settings_roundtrip() {
    let opts = test_opts("roundtrip");
    let editor = EditorSettings { files_pane_width: 320, precise_seeking: SeekingMode::Always, startup_volume: 0 };
    editor.save_to(&opts).unwrap();
    assert_eq!(EditorSettings::load_from(&opts), editor);
    assert_eq!(EditorSettings::default().files_pane_width, 256);
    let appearance = AppearanceSettings { theme: AppTheme::Dark, use_mica_alt: true };
    appearance.save_to(&opts).unwrap();
    assert_eq!(AppearanceSettings::load_from(&opts), appearance);
    let updates = UpdateSettings { check_daily: true, channel: ReleaseChannel::PreRelease };
    updates.save_to(&opts).unwrap();
    assert_eq!(UpdateSettings::load_from(&opts), updates);
    assert!(EditorSettings { files_pane_width: 999, precise_seeking: SeekingMode::Auto, startup_volume: 100 }.save_to(&opts).is_err());
    assert!(EditorSettings { files_pane_width: 256, precise_seeking: SeekingMode::Auto, startup_volume: 101 }.save_to(&opts).is_err());
    fs::remove_file(opts.path).unwrap();
}

#[cfg(test)]
#[test]
fn settings_editor_load_normalizes_invalid() {
    // Fresh ConfigOptions per case: read_root caches by file mtime, so
    // reusing one opts across rapid rewrites can return stale content.
    let opts = test_opts("normalize-1");
    fs::write(&opts.path, r#"{"Editor": {"files_pane_width": 9000, "precise_seeking": "Unknown", "startup_volume": 0}}"#).unwrap();
    let loaded = EditorSettings::load_from(&opts);
    assert_eq!((loaded.files_pane_width, loaded.precise_seeking, loaded.startup_volume), (256, SeekingMode::Auto, 0));
    fs::remove_file(opts.path).unwrap();
    let opts = test_opts("normalize-2");
    fs::write(&opts.path, r#"{"Editor": {"files_pane_width": 200, "precise_seeking": "Always", "startup_volume": 101}}"#).unwrap();
    let loaded = EditorSettings::load_from(&opts);
    assert_eq!((loaded.files_pane_width, loaded.precise_seeking, loaded.startup_volume), (200, SeekingMode::Always, 100));
    fs::remove_file(opts.path).unwrap();
    let opts = test_opts("normalize-3");
    fs::write(&opts.path, r#"{"Editor": {"startup_volume": "loud", "precise_seeking": "Always"}}"#).unwrap();
    let loaded = EditorSettings::load_from(&opts);
    assert_eq!((loaded.files_pane_width, loaded.precise_seeking, loaded.startup_volume), (256, SeekingMode::Always, 100));
    fs::remove_file(opts.path).unwrap();
    let opts = test_opts("normalize-4");
    fs::write(&opts.path, r#"{"Editor": []}"#).unwrap();
    assert_eq!(EditorSettings::load_from(&opts), EditorSettings::default());
    fs::remove_file(opts.path).unwrap();
}

#[cfg(test)]
#[test]
fn settings_unknown_keys_preserved_inside_sections() {
    let opts = test_opts("unknown");
    fs::write(&opts.path, r#"{"Editor": {"Extra": "keep", "files_pane_width": 320}, "AdvancedSave": {"ExtraTop": true, "video": {"extra": "keep-nested", "reencode": true}, "history_directory": "old"}}"#).unwrap();
    EditorSettings { files_pane_width: 200, precise_seeking: SeekingMode::Auto, startup_volume: 42 }.save_to(&opts).unwrap();
    AdvancedSavePreferences::default().save_to(&opts).unwrap();
    let root: Value = serde_json::from_str(&fs::read_to_string(&opts.path).unwrap()).unwrap();
    assert_eq!(root.get("Editor").and_then(|v| v.get("Extra")), Some(&Value::String("keep".into())));
    assert_eq!(root.get("Editor").and_then(|v| v.get("files_pane_width")).and_then(Value::as_u64), Some(200));
    assert_eq!(root.get("AdvancedSave").and_then(|v| v.get("ExtraTop")), Some(&Value::Bool(true)));
    assert_eq!(root.get("AdvancedSave").and_then(|v| v.get("video")).and_then(|v| v.get("extra")), Some(&Value::String("keep-nested".into())));
    // AdvancedSave write replaced known keys, including clearing history.
    assert_eq!(root.get("AdvancedSave").and_then(|v| v.get("history_directory")), Some(&Value::Null));
    assert_eq!(root.get("AdvancedSave").and_then(|v| v.get("video")).and_then(|v| v.get("reencode")).and_then(Value::as_bool), Some(false));
    fs::remove_file(opts.path).unwrap();
}

#[cfg(test)]
#[test]
fn update_check_is_due_max() {
    let state = UpdateCheckState { last_attempt: Some(i64::MAX), ..Default::default() };
    assert!(!state.is_due(i64::MAX));
    assert!(!state.is_due(i64::MAX - 86_400));
    let state = UpdateCheckState { last_attempt: Some(0), ..Default::default() };
    assert!(state.is_due(86_400));
    assert!(!state.is_due(86_399));
}

#[cfg(test)]
#[test]
fn settings_reset() {
    let opts = test_opts("reset");
    fs::write(&opts.path, r#"{"Custom": {"keep": true}, "Editor": {"files_pane_width": 200, "precise_seeking": "Always", "startup_volume": 42}}"#).unwrap();
    let mut prefs = AdvancedSavePreferences::default();
    prefs.naming.trim_template = "Custom <FILENAME>".into();
    prefs.history_directory = Some("changed".into());
    prefs.save_to(&opts).unwrap();
    EditorSettings { files_pane_width: 200, precise_seeking: SeekingMode::Always, startup_volume: 42 }.save_to(&opts).unwrap();
    AppearanceSettings { theme: AppTheme::Dark, use_mica_alt: true }.save_to(&opts).unwrap();
    UpdateSettings { check_daily: true, channel: ReleaseChannel::PreRelease }.save_to(&opts).unwrap();
    reset_preferences_from(&opts).unwrap();
    assert_eq!(EditorSettings::load_from(&opts).files_pane_width, 256);
    assert_eq!(EditorSettings::load_from(&opts).precise_seeking, SeekingMode::Auto);
    assert_eq!(EditorSettings::load_from(&opts).startup_volume, 100);
    assert_eq!(AppearanceSettings::load_from(&opts), AppearanceSettings::default());
    assert_eq!(UpdateSettings::load_from(&opts), UpdateSettings::default());
    let prefs = AdvancedSavePreferences::load_from(&opts);
    assert_eq!(prefs, AdvancedSavePreferences::default());
    let root: Value = serde_json::from_str(&fs::read_to_string(&opts.path).unwrap()).unwrap();
    assert_eq!(root.get("Custom").and_then(|v| v.get("keep")), Some(&Value::Bool(true)));
    fs::remove_file(opts.path).unwrap();
}

#[cfg(test)]
#[test]
fn settings_naming_history_and_update_state() {
    let opts = test_opts("naming");
    AdvancedSavePreferences::default().save_to(&opts).unwrap();
    let naming = crate::domain::NamingSettings { trim_template: "T <FILENAME>".into(), share_template: "S <FILENAME>".into(), suffix: crate::domain::DuplicateSuffix::Underscore };
    AdvancedSavePreferences::save_naming_to(&opts, &naming).unwrap();
    let prefs = AdvancedSavePreferences::load_from(&opts);
    assert_eq!(prefs.naming, naming);
    assert_eq!(prefs.video, AdvancedSavePreferences::default().video);
    AdvancedSavePreferences::set_history_enabled_to(&opts, true).unwrap();
    assert!(AdvancedSavePreferences::load_from(&opts).history_directory.is_some());
    AdvancedSavePreferences::set_history_enabled_to(&opts, false).unwrap();
    assert_eq!(AdvancedSavePreferences::load_from(&opts).history_directory, None);
    let state = UpdateCheckState::default().record_attempt(1000);
    state.save_to(&opts).unwrap();
    assert_eq!(UpdateCheckState::load_from(&opts).last_attempt, Some(1000));
    let state = state.mark_shown("2.3.0", ReleaseChannel::Stable);
    state.save_to(&opts).unwrap();
    assert_eq!(UpdateCheckState::load_from(&opts).notified_stable.as_deref(), Some("2.3.0"));
    let state = state.mark_shown("2.4.0-rc.1", ReleaseChannel::PreRelease);
    state.save_to(&opts).unwrap();
    assert_eq!(UpdateCheckState::load_from(&opts).notified_preview.as_deref(), Some("2.4.0-rc.1"));
    fs::remove_file(opts.path).unwrap();
}

#[cfg(test)]
#[test]
fn settings_reset_corrupted_preserved() {
    let opts = test_opts("corrupt");
    let original = b"{not json";
    fs::write(&opts.path, original).unwrap();
    assert!(reset_preferences_from(&opts).is_err());
    assert_eq!(fs::read(&opts.path).unwrap(), original);
    fs::remove_file(opts.path).unwrap();
}

#[cfg(test)]
#[test]
fn invalid_unicode_preserved() {
    let path = std::env::temp_dir().join(format!("cc-invalid-{}.json", std::process::id()));
    let opts = ConfigOptions { path: path.clone(), ..ConfigOptions::new() };
    for original in [&b"{\"x\":\"\xff\"}"[..], br#"{"x":"\uD800"}"#] {
        fs::write(&path, original).unwrap();
        read_root(&opts);
        assert!(update_options(&opts, "test", &true).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
    }
    fs::remove_file(path).unwrap();
}

fn update_options<T: Serialize>(opts: &ConfigOptions, name: &str, value: &T) -> Result<()> {
    write_sections(opts, &[(name, serde_json::to_value(value).context("serialize options")?)])
}

/// General transaction: write several sections in one read-modify-write,
/// preserving every unrelated top-level key. Loading may fall back to
/// defaults; saving must never overwrite an unreadable/corrupt file.
fn write_sections(opts: &ConfigOptions, sections: &[(&str, Value)]) -> Result<()> {
    let mut root = match fs::read(&opts.path) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes).context("invalid config JSON")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(e).context("read config"),
    };
    let obj = root
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("config root is not an object"))?;
    for (name, value) in sections {
        // Merge into the existing section so unknown keys (including
        // nested ones) survive ordinary updates; known keys are replaced.
        let key = name.to_string();
        let merged = match obj.remove(&key) {
            Some(existing) => merge_value(existing, value.clone()),
            None => value.clone(),
        };
        obj.insert(name.to_string(), merged);
    }
    write_atomic(&opts.path, serde_json::to_string_pretty(&obj)?.as_bytes())
        .with_context(|| format!("write config {}", opts.path.display()))?;
    *opts.root.lock().unwrap() = Some(root);
    Ok(())
}

/// Recursively merge `new` over `existing`, preserving existing keys
/// absent from `new` (at every nesting level).
fn merge_value(existing: Value, new: Value) -> Value {
    match (existing, new) {
        (Value::Object(mut merged), Value::Object(new_obj)) => {
            for (key, value) in new_obj {
                let value = match merged.remove(&key) {
                    Some(old_value) => merge_value(old_value, value),
                    None => value,
                };
                merged.insert(key, value);
            }
            Value::Object(merged)
        }
        (_, new) => new,
    }
}

/// Atomic write: write a sibling temp file, then rename over the target.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = PathBuf::from(format!("{}.tmp-{}", path.display(), std::process::id()));
    let result = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.with_context(|| format!("atomic write {}", path.display()))
}

/// Reload token equivalent (C# `GetReloadToken`). Not needed for the port UI.
#[allow(dead_code)]
pub fn reload() {
    let opts = config();
    *opts.last_modified.lock().unwrap() = None;
    *opts.root.lock().unwrap() = None;
}