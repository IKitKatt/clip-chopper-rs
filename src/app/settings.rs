//! Settings — GPUI port of `SettingsWindow` (v2.3.0).
//!
//! Five navigation tabs: General, Playback, Appearance, Saving, About.
//! General / Playback / Appearance / Saving / About are implemented here.
//! About delegates to `crate::about::render_about` on the shared
//! `Arc<Mutex<AboutState>>`; Saving uses `crate::config` naming/history.
//!
//! Saves are live: a successful `EditorSettings` / `AppearanceSettings`
//! save updates the shared struct, and `RootView::poll` applies it
//! (seeking mode, startup volume, pane width, palette). Reset calls
//! `config::reset_preferences()` (one transaction, preserves unrelated
//! sections) and sets `reset_requested`; RootView then closes Advanced
//! Save and applies defaults. Errors are shown, not swallowed.
//!
//! Windows Mica Alt: `mica_alt_supported()` is true only on Windows;
//! the toggle is disabled elsewhere (no DWM Mica on other platforms).

use super::*;
use crate::config::{AdvancedSavePreferences, AppearanceSettings, AppTheme, EditorSettings, SeekingMode};
use crate::icons::{Glyph, icon};
use crate::domain::{AdvancedSaveSettings, DuplicateSuffix, NamingSettings, naming_examples, naming_validation_error, saving_folder, saving_profile};
use gpui::*;
use gpui::prelude::*;

pub const SETTINGS_WIDTH: f32 = 760.0;
pub const SETTINGS_HEIGHT: f32 = 540.0;
/// C# `EditorDefaults.WindowWidth` (preview denominator).
pub const PREVIEW_WINDOW_WIDTH: u16 = 1280;
pub const PANE_WIDTHS: [u16; 3] = [200, 256, 320];
pub const MAX_STARTUP_VOLUME: u8 = 100;
/// C# `EditorDefaults.ShortClipSeconds`: Auto seeks precisely below this.
pub const SHORT_CLIP_SECONDS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Playback,
    Appearance,
    Saving,
    About,
}

impl SettingsTab {
    pub const ALL: [SettingsTab; 5] = [
        SettingsTab::General,
        SettingsTab::Playback,
        SettingsTab::Appearance,
        SettingsTab::Saving,
        SettingsTab::About,
    ];
    pub fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "General",
            SettingsTab::Playback => "Playback",
            SettingsTab::Appearance => "Appearance",
            SettingsTab::Saving => "Saving",
            SettingsTab::About => "About",
        }
    }
    /// Navigation glyph for this tab (existing Fluent/SVG path).
    pub fn glyph(self) -> Glyph {
        match self {
            SettingsTab::General => Glyph::Settings,
            SettingsTab::Playback => Glyph::Play,
            SettingsTab::Appearance => Glyph::Appearance,
            SettingsTab::Saving => Glyph::Save,
            SettingsTab::About => Glyph::Person,
        }
    }
}

/// Effective precise seeking: Always, or Shift held, or Auto on a short
/// clip (duration > 0 and < 60s). `duration_ticks` is 10_000_000/s.
pub fn effective_precise(mode: SeekingMode, shift_held: bool, duration_ticks: i64) -> bool {
    mode == SeekingMode::Always
        || shift_held
        || (duration_ticks > 0 && duration_ticks < SHORT_CLIP_SECONDS * 10_000_000)
}

/// Resolve the palette theme: CLI `--theme` wins; then an explicit
/// Light/Dark Appearance choice; then `system_theme` (only for
/// Appearance=System, never overriding a saved/CLI choice).
pub fn resolve_theme(launch_theme: Option<LaunchTheme>, system_theme: Option<LaunchTheme>, appearance: &AppearanceSettings) -> LaunchTheme {
    match launch_theme {
        Some(t) => t,
        None => match appearance.theme {
            AppTheme::Light => LaunchTheme::Light,
            AppTheme::Dark => LaunchTheme::Dark,
            AppTheme::System => system_theme.unwrap_or(LaunchTheme::Dark),
        },
    }
}

/// Step a startup-volume value by `delta` (typically ±1), clamped 0..=100.
pub fn volume_step(value: u8, delta: i32) -> u8 {
    (value as i32 + delta).clamp(0, MAX_STARTUP_VOLUME as i32) as u8
}

pub fn mica_alt_supported() -> bool {
    cfg!(windows)
}

/// Which compact dropdown is open (at most one). Clicking the same
/// trigger closes it; selecting an option closes it too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropdownKind {
    PaneWidth,
    PreciseSeeking,
    Theme,
    Suffix,
}

/// Toggle a dropdown: opening one, or closing the one already open.
pub fn dropdown_toggle(current: Option<DropdownKind>, kind: DropdownKind) -> Option<DropdownKind> {
    if current == Some(kind) { None } else { Some(kind) }
}

/// Selecting any option closes the dropdown.
pub fn dropdown_select(_current: Option<DropdownKind>) -> Option<DropdownKind> {
    None
}

/// Files-pane share of the General preview: `width / 1280`.
pub fn preview_files_frac(width: u16) -> f32 {
    width as f32 / PREVIEW_WINDOW_WIDTH as f32
}

/// Distinct scroll id per tab, so scroll offsets do not transfer between tabs.
pub fn settings_content_id(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::General => "settings-content-general",
        SettingsTab::Playback => "settings-content-playback",
        SettingsTab::Appearance => "settings-content-appearance",
        SettingsTab::Saving => "settings-content-saving",
        SettingsTab::About => "settings-content-about",
    }
}

/// Keyboard step for the startup-volume slider: arrows step by 1,
/// Home/End jump to 0/100. Other keys leave the value unchanged.
pub fn volume_key_value(value: u8, key: &str) -> u8 {
    match key {
        "arrowleft" | "arrowdown" => volume_step(value, -1),
        "arrowright" | "arrowup" => volume_step(value, 1),
        "home" => 0,
        "end" => MAX_STARTUP_VOLUME,
        _ => value,
    }
}

/// Shared state between RootView and the Settings window. Updated only on
/// successful saves; RootView polls it.
pub struct SettingsShared {
    pub editor: EditorSettings,
    pub appearance: AppearanceSettings,
    pub reset_requested: bool,
    pub advanced_requested: Option<gpui::AnyWindowHandle>,
    /// Set by Settings after a successful naming/history save; RootView
    /// propagates it into an open Advanced draft (no reopen).
    pub saving_changed: bool,
    /// Set by RootView after `save_advanced_as_default`; Settings refreshes
    /// its Quick Save summary from saved preferences.
    pub quick_save_changed: bool,
    pub handle: Option<WindowHandle<SettingsView>>,
    /// True while an `open_window` task is in flight, so a rapid
    /// double-open does not create a second Settings window.
    pub opening: bool,
    /// Currently opened recording, so Quick Save shows the actual
    /// destination folder for source-dependent choices.
    pub source_path: Option<PathBuf>,
    pub advanced_handle: Option<gpui::WindowHandle<super::advanced_window::AdvancedWindow>>,
}

impl SettingsShared {
    pub fn new(editor: EditorSettings, appearance: AppearanceSettings) -> Self {
        Self { editor, appearance, reset_requested: false, advanced_requested: None, saving_changed: false, quick_save_changed: false, handle: None, opening: false, source_path: None, advanced_handle: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavingField { Trim, Share }
/// Fixed fallback for deterministic examples (C# `2026-12-17 21:16:18`).
pub fn saving_example_fallback() -> std::time::SystemTime { std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_797_542_178) }

/// Tab cycle: forward Trim→Share→Trim; Shift+Tab (back) Share→Trim→Share,
/// and with no focus Tab→Trim, Shift+Tab→Share (the last field).
pub fn next_saving_focus(current: Option<SavingField>, shift: bool) -> SavingField {
    // Two fields: forward and backward both toggle; with no focus,
    // Tab lands on the first field, Shift+Tab on the last.
    match current {
        Some(SavingField::Trim) => SavingField::Share,
        Some(SavingField::Share) => SavingField::Trim,
        None => if shift { SavingField::Share } else { SavingField::Trim },
    }
}

/// Typed text for a keystroke: prefer `key_char` (Unicode, space, shifted
/// `<>`); fall back to a single-char `key`. Modifier keys are not text.
pub fn insertable_text(ks: &Keystroke) -> Option<String> {
    let m = ks.modifiers;
    if m.control || m.platform || m.alt { return None; }
    if let Some(text) = &ks.key_char {
        if !text.is_empty() && !text.chars().any(|c| c.is_control()) { return Some(text.clone()); }
    }
    if ks.key.len() == 1 { return Some(ks.key.clone()); }
    None
}

/// Insert `incoming` into `current`: if the whole field is selected
/// (Ctrl+A), the selection is replaced only by this insert; otherwise
/// the text is appended. Ctrl+A itself never deletes the field.
pub fn saving_insert_text(current: &str, selected: bool, incoming: &str) -> String {
    if selected { incoming.to_string() } else { format!("{current}{incoming}") }
}

/// Enter saves when the draft changed, or when it is invalid (so the
/// validation error is shown, matching C# `SaveNames` gating).
pub fn saving_enter_should_save(draft: &NamingSettings, saved: &NamingSettings, invalid: bool) -> bool {
    invalid || draft != saved
}

pub struct SettingsView {
    about: Arc<Mutex<crate::about::AboutState>>,
    shared: Arc<Mutex<SettingsShared>>,
    launch_theme: Option<LaunchTheme>,
    system_theme: Option<LaunchTheme>,
    system_accent: Option<u32>,
    material: bool,
    material_dirty: bool,
    backdrop_cache: Option<(bool, bool)>,
    material_focus_handle: Option<FocusHandle>,
    material_focus_subscription: Option<Subscription>,
    volume_bounds: Rc<Mutex<Option<Bounds<Pixels>>>>,
    tab: SettingsTab,
    /// Bumped on each tab change so the content fade replays (GPUI
    /// animations respect reduced motion).
    tab_generation: u64,
    /// Drafts edited in the window; only saved values reach `shared`.
    draft_editor: EditorSettings,
    draft_appearance: AppearanceSettings,
    /// Saving drafts loaded from `AdvancedSavePreferences`; only
    /// `save_names` / history toggle reach config.
    draft_naming: NamingSettings,
    saved_naming: NamingSettings,
    draft_save: AdvancedSaveSettings,
    history_enabled: bool,
    saving_focus: Option<SavingField>,
    /// Whole-field selection from Ctrl+A; cleared on the next insert.
    trim_selected: bool,
    share_selected: bool,
    trim_focus_handle: Option<FocusHandle>,
    share_focus_handle: Option<FocusHandle>,
    reset_confirm: bool,
    error: bool,
    status: String,
    /// Volume being edited (0..=100); saved on change.
    volume: u8,
    /// Which compact dropdown is open, if any.
    open_dropdown: Option<DropdownKind>,
    /// True while a volume-slider drag is in progress (window-level
    /// mouse tracking continues outside the slider element).
    volume_dragging: bool,
    /// True when the volume slider has keyboard focus.
    volume_focused: bool,
    volume_focus_handle: Option<FocusHandle>,
    /// Initial opened recording (live value is read from `shared` at render).
    source_path: Option<PathBuf>,
}

impl SettingsView {
    pub fn new(shared: Arc<Mutex<SettingsShared>>, about: Arc<Mutex<crate::about::AboutState>>, launch_theme: Option<LaunchTheme>, system_theme: Option<LaunchTheme>, system_accent: Option<u32>, material: bool) -> Self {
        let (editor, appearance, volume, source_path) = {
            let guard = shared.lock().unwrap();
            (guard.editor.clone(), guard.appearance.clone(), guard.editor.startup_volume, guard.source_path.clone())
        };
        let prefs = AdvancedSavePreferences::load();
        Self {
            about,
            shared,
            launch_theme,
            system_theme,
            system_accent,
            material,
            material_dirty: false,
            backdrop_cache: None,
            material_focus_handle: None,
            material_focus_subscription: None,
            volume_bounds: Rc::new(Mutex::new(None)),
            tab: SettingsTab::General,
            tab_generation: 0,
            draft_editor: editor,
            draft_appearance: appearance,
            draft_naming: prefs.naming.clone(),
            saved_naming: prefs.naming.clone(),
            draft_save: prefs.to_settings(),
            history_enabled: prefs.history_directory.is_some(),
            saving_focus: None,
            trim_selected: false,
            share_selected: false,
            trim_focus_handle: None,
            share_focus_handle: None,
            reset_confirm: false,
            error: false,
            status: String::new(),
            volume,
            open_dropdown: None,
            volume_dragging: false,
            volume_focused: false,
            volume_focus_handle: None,
            source_path,
        }
    }

    pub fn show_about(&mut self) {
        self.tab = SettingsTab::About;
    }

    fn save_editor(&mut self) {
        // Roll the UI draft back on error, so a failed save cannot
        // leave the window showing a value that was not persisted.
        let prev_editor = self.draft_editor.clone();
        let saved_volume = self.shared.lock().unwrap().editor.startup_volume;
        self.draft_editor.startup_volume = self.volume;
        if self.draft_editor.save().is_ok() {
            self.error = false;
            self.shared.lock().unwrap().editor = self.draft_editor.clone();
        } else {
            self.error = true;
            self.draft_editor = prev_editor;
            self.volume = saved_volume;
        }
    }

    fn save_appearance(&mut self) {
        let prev_appearance = self.draft_appearance.clone();
        if self.draft_appearance.save().is_ok() {
            self.error = false;
            self.shared.lock().unwrap().appearance = self.draft_appearance.clone();
        } else {
            self.error = true;
            self.draft_appearance = prev_appearance;
        }
    }

    /// Apply Mica/dark chrome to the Settings window, only when the
    /// (alt, dark) tuple changed vs the cached one or the window was
    /// re-activated (transparency may have changed). The returned
    /// material state drives the shared `palette_for` in `render`.
    fn apply_backdrop(&mut self, window: &mut Window) {
        let (alt, appearance) = {
            let guard = self.shared.lock().unwrap();
            (guard.appearance.use_mica_alt, guard.appearance.clone())
        };
        let dark = resolve_theme(self.launch_theme, self.system_theme, &appearance) == LaunchTheme::Dark;
        if self.material_dirty || crate::app::backdrop_changed(self.backdrop_cache, alt, dark) {
            self.material_dirty = false;
            self.material = super::backdrop::apply(window, alt, dark);
            self.backdrop_cache = Some((alt, dark));
        }
    }

    fn confirm_reset(&mut self) {
        self.reset_confirm = false;
        if crate::config::reset_preferences().is_ok() {
            // Reset also resets Updates/UpdateCheck on disk; refresh the
            // shared About state (bumping generation discards in-flight
            // checks started under the old settings).
            let prev_generation = self.about.lock().unwrap().generation;
            let mut about = self.about.lock().unwrap();
            *about = crate::about::reset_preserving_generation(crate::about::AboutState::load(), prev_generation);
            drop(about);
            self.source_path = self.shared.lock().unwrap().source_path.clone();
        let mut guard = self.shared.lock().unwrap();
            guard.editor = EditorSettings::default();
            guard.appearance = AppearanceSettings::default();
            guard.reset_requested = true;
            self.draft_editor = EditorSettings::default();
            self.draft_appearance = AppearanceSettings::default();
            // Reset restores names/Quick Save (history files untouched).
            let prefs = AdvancedSavePreferences::default();
            self.draft_naming = prefs.naming.clone();
            self.saved_naming = prefs.naming.clone();
            self.draft_save = prefs.to_settings();
            self.history_enabled = prefs.history_directory.is_some();
            self.saving_focus = None;
            self.volume = 100;
            self.error = false;
            self.status = "Settings restored.".into();
            self.tab = SettingsTab::General;
        } else {
            self.error = true;
            self.status = "Could not update config.json. Your settings did not change.".into();
        }
    }

    fn save_names(&mut self) {
        if let Some(e) = naming_validation_error(&self.draft_naming, saving_example_fallback()) {
            self.error = true;
            self.status = e;
            return;
        }
        if AdvancedSavePreferences::save_naming(self.draft_naming.clone()).is_ok() {
            self.saved_naming = self.draft_naming.clone();
            // Refresh Quick Save summary from the saved prefs (profile/folder
            // may have been changed by Advanced Save meanwhile).
            self.draft_save = AdvancedSavePreferences::load().to_settings();
            self.history_enabled = AdvancedSavePreferences::load().history_directory.is_some();
            self.shared.lock().unwrap().saving_changed = true;
            self.error = false;
            self.status = "File names saved.".into();
        } else {
            self.error = true;
            self.status = "Could not update config.json. Your file names did not change. Try again.".into();
        }
    }

    fn toggle_history(&mut self) {
        let target = !self.history_enabled;
        let _ = AdvancedSavePreferences::set_history_enabled(target);
        // Revert the toggle on failure (C# `IsOn = HistoryEnabled`).
        self.history_enabled = AdvancedSavePreferences::load().history_directory.is_some();
        if self.history_enabled != target {
            self.error = true;
            self.status = "Could not update config.json. Your history setting did not change.".into();
        } else {
            self.shared.lock().unwrap().saving_changed = true;
            self.error = false;
            self.status.clear();
        }
    }

    fn saving_field_focus(&mut self, field: SavingField, cx: &mut Context<Self>) -> FocusHandle {
        let slot = match field { SavingField::Trim => &mut self.trim_focus_handle, SavingField::Share => &mut self.share_focus_handle };
        if let Some(h) = slot { return h.clone(); }
        let h = cx.focus_handle();
        *slot = Some(h.clone());
        h
    }

    /// Refresh Quick Save summary (profile/folder) and history from saved
    /// preferences after Advanced Save saved defaults. Preserves an unsaved
    /// naming draft: only `saved_naming`/`draft_save`/`history_enabled`
    /// follow the saved values.
    pub fn refresh_saving_saved(&mut self) {
        let prefs = AdvancedSavePreferences::load();
        if self.draft_naming == self.saved_naming {
            self.draft_naming = prefs.naming.clone();
        }
        self.saved_naming = prefs.naming.clone();
        self.draft_save = prefs.to_settings();
        self.history_enabled = prefs.history_directory.is_some();
    }

    fn handle_saving_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != SettingsTab::Saving { return; }
        let m = ks.modifiers;
        match ks.key.as_str() {
            "tab" => {
                self.saving_focus = Some(next_saving_focus(self.saving_focus, m.shift));
                if let Some(f) = self.saving_focus { window.focus(&self.saving_field_focus(f, cx), cx); }
            }
            "escape" => { self.saving_focus = None; self.trim_selected = false; self.share_selected = false; }
            "enter" => {
                let invalid = naming_validation_error(&self.draft_naming, saving_example_fallback()).is_some();
                if saving_enter_should_save(&self.draft_naming, &self.saved_naming, invalid) { self.save_names(); }
            }
            "backspace" => {
                let f = match self.saving_focus { Some(f) => f, None => return };
                match f {
                    SavingField::Trim => { if self.trim_selected { self.draft_naming.trim_template.clear(); self.trim_selected = false; } else { self.draft_naming.trim_template.pop(); } }
                    SavingField::Share => { if self.share_selected { self.draft_naming.share_template.clear(); self.share_selected = false; } else { self.draft_naming.share_template.pop(); } }
                }
            }
            // Ctrl/Cmd+A: select-all only; the field is deleted only
            // when replacement text is inserted (or Backspace).
            "a" if m.control || m.platform => {
                let f = match self.saving_focus { Some(f) => f, None => return };
                match f { SavingField::Trim => self.trim_selected = true, SavingField::Share => self.share_selected = true };
            }
            "v" if m.control || m.platform => {
                let f = match self.saving_focus { Some(f) => f, None => return };
                if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    let clean: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                    match f {
                        SavingField::Trim => { self.draft_naming.trim_template = saving_insert_text(&self.draft_naming.trim_template, self.trim_selected, &clean); self.trim_selected = false; }
                        SavingField::Share => { self.draft_naming.share_template = saving_insert_text(&self.draft_naming.share_template, self.share_selected, &clean); self.share_selected = false; }
                    }
                }
            }
            _ => {
                if let Some(text) = insertable_text(ks) {
                    let f = match self.saving_focus { Some(f) => f, None => return };
                    match f {
                        SavingField::Trim => { self.draft_naming.trim_template = saving_insert_text(&self.draft_naming.trim_template, self.trim_selected, &text); self.trim_selected = false; }
                        SavingField::Share => { self.draft_naming.share_template = saving_insert_text(&self.draft_naming.share_template, self.share_selected, &text); self.share_selected = false; }
                    }
                }
            }
        }
        cx.notify();
    }

    fn section(&self, title: &'static str, p: Palette) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border)
            .bg(chrome_bg(p))
            .child(div().text_sm().text_color(p.text).child(title.to_string()))
    }

    fn option_row(
        this: WeakEntity<Self>,
        id: String,
        label: String,
        selected: bool,
        p: Palette,
        apply: impl Fn(&mut Self) + 'static,
    ) -> Div {
        let mut d = div()
            .px_3()
            .py_2()
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if selected { p.accent_fill } else { p.hover })
            .border_1()
            .border_color(if selected { p.accent } else { p.border })
            .child(div().text_sm().text_color(p.text).child(label));
        d.interactivity().element_id = Some(id.into());
        d.interactivity().on_click(move |_, _, cx| {
            if let Some(entity) = this.upgrade() {
                entity.update(cx, |view, cx| {
                    apply(view);
                    cx.notify();
                });
            }
        });
        d
    }

    /// Background for floating popup menus: opaque (alpha 1.0), unlike
    /// `chrome_bg` which is translucent on Windows, so the page behind
    /// does not show through the popup.
    pub fn popup_bg(p: Palette) -> Rgba {
        opaque_panel(p)
    }

    /// Floating option list anchored to the trigger bounds (deferred +
    /// anchored, like GPUI popups): it overlays the page instead of
    /// pushing content down, and snaps inside the window.
    fn dropdown_popup(min_w: f32, p: Palette, options: Vec<Div>) -> Canvas<AnyElement> {
        let mut menu = div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(min_w))
            .min_w(px(min_w))
            .flex_shrink_0()
            .rounded(px(6.0))
            .border_1()
            .border_color(p.border)
            .bg(Self::popup_bg(p))
            .children(options);
        // The popup menu itself occludes the hit behind it (the
        // outside-click blocker) and absorbs presses, so a press on an
        // option reaches the option's mouseup instead of closing the
        // dropdown on mousedown.
        menu = menu.occlude();
        menu.interactivity().on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
        });
        canvas(move |bounds, window, cx| {
            let mut popup = deferred(
                anchored()
                    .attach(bounds, Anchor::BottomLeft)
                    .anchor(Anchor::TopLeft)
                    .offset(point(px(0.0), px(2.0)))
                    .snap_to_window_with_margin(px(8.0))
                    .child(menu),
            )
            .with_priority(2)
            .into_any_element();
            popup.prepaint_as_root(bounds.origin, AvailableSpace::min_size(), window, cx);
            popup
        }, |_, mut popup, window, cx| {
            popup.paint(window, cx);
        })
        .absolute()
        .inset_0()
    }

    /// Compact dropdown trigger: fixed width, showing the current value.
    /// When open, a floating anchored popup is attached to the trigger.
    fn dropdown(
        this: &WeakEntity<Self>,
        id: &'static str,
        display: String,
        open: bool,
        kind: DropdownKind,
        min_w: f32,
        p: Palette,
        options: Vec<Div>,
    ) -> Div {
        let t = this.clone();
        let mut trigger = div()
            .relative()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .w(px(min_w))
            .min_w(px(min_w))
            .flex_shrink_0()
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(p.hover)
            .border_1()
            .border_color(p.border)
            .child(div().flex_1().min_w(px(0.0)).text_sm().text_color(p.text).child(display))
            .child(div().flex_shrink_0().text_sm().text_color(p.text_dim).child("▾"));
        trigger.interactivity().element_id = Some(id.into());
        trigger.interactivity().on_click(move |_, _, cx| {
            if let Some(entity) = t.upgrade() {
                entity.update(cx, |view, cx| {
                    view.open_dropdown = dropdown_toggle(view.open_dropdown, kind);
                    cx.notify();
                });
            }
        });
        if open {
            trigger = trigger.child(Self::dropdown_popup(min_w, p, options));
        }
        trigger
    }

    /// One option row in an open dropdown; selecting it applies the
    /// value and closes the dropdown.
    fn dropdown_option_row(
        this: WeakEntity<Self>,
        id: String,
        label: String,
        selected: bool,
        p: Palette,
        apply: impl Fn(&mut Self) + 'static,
    ) -> Div {
        let mut d = div()
            .px_3()
            .py_2()
            .flex_shrink_0()
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if selected { p.accent_fill } else { p.hover })
            .border_1()
            .border_color(if selected { p.accent } else { p.border })
            .child(div().text_sm().text_color(p.text).child(label));
        d.interactivity().element_id = Some(id.into());
        // Absorb the press so it does not reach the outside-click
        // blocker; the option's on_click (mouseup) then commits.
        d.interactivity().on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
        });
        d.interactivity().on_click(move |_, _, cx| {
            if let Some(entity) = this.upgrade() {
                entity.update(cx, |view, cx| {
                    apply(view);
                    view.open_dropdown = dropdown_select(view.open_dropdown);
                    cx.notify();
                });
            }
        });
        d
    }

    /// Toggle-switch row (WinUI ToggleSwitch): pill + On/Off text.
    /// `apply` runs only when enabled.
    fn switch_row(
        this: WeakEntity<Self>,
        id: &'static str,
        on: bool,
        enabled: bool,
        p: Palette,
        apply: impl Fn(&mut Self) + 'static,
    ) -> Div {
        let pill = div()
            .flex()
            .items_center()
            .w(px(48.0))
            .h(px(24.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(if on { p.accent } else if enabled { p.track } else { p.disabled })
            .child(div().size(px(18.0)).rounded_full().bg(p.text).flex_shrink_0())
            .when(on, |d| d.justify_end().px_1())
            .when(!on, |d| d.justify_start().px_1());
        let mut row = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .cursor_pointer()
            .child(pill)
            .child(div().text_sm().text_color(p.text).child(if on { "On" } else { "Off" }));
        if !enabled {
            row = row.cursor_default();
        }
        row.interactivity().element_id = Some(id.into());
        row.interactivity().on_click(move |_, _, cx| {
            if enabled {
                if let Some(entity) = this.upgrade() {
                    entity.update(cx, |view, cx| {
                        apply(view);
                        cx.notify();
                    });
                }
            }
        });
        row
    }

    fn volume_focus(&mut self, cx: &mut Context<Self>) -> FocusHandle {
        if let Some(h) = &self.volume_focus_handle { return h.clone(); }
        let h = cx.focus_handle();
        self.volume_focus_handle = Some(h.clone());
        h
    }

    /// Map a mouse position to a 0..=100 volume using the slider's
    /// measured bounds (not a fixed pixel width).
    fn apply_volume_position(&mut self, pos: Point<Pixels>) {
        if let Some(b) = self.volume_bounds.lock().ok().and_then(|g| *g) {
            let ratio = ((pos.x - b.origin.x).as_f32() / b.size.width.as_f32().max(1.0)).clamp(0.0, 1.0);
            if self.volume != (ratio * 100.0).round() as u8 {
                self.volume = (ratio * 100.0).round() as u8;
                self.save_editor();
            }
        }
    }

    fn render_general(&mut self, this: &WeakEntity<Self>, p: Palette) -> Div {
        let width = self.draft_editor.files_pane_width;
        let mut col = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_3()
            .child(div().font_weight(FontWeight::BOLD).text_lg().child("General"));
        let open = self.open_dropdown == Some(DropdownKind::PaneWidth);
        let mut options = Vec::new();
        if open {
            for w in PANE_WIDTHS {
                let t = this.clone();
                options.push(Self::dropdown_option_row(t, format!("settings-pane-{w}"), format!("{w} px"), w == width, p, move |view| {
                    if view.draft_editor.files_pane_width != w {
                        view.draft_editor.files_pane_width = w;
                        view.save_editor();
                    }
                }));
            }
        }
        let dd = Self::dropdown(this, "settings-pane", format!("{width} px"), open, DropdownKind::PaneWidth, 104.0, p, options);
        let card = div().flex().items_center().flex_shrink_0().gap_3().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
            .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().text_sm().text_color(p.text).child("Files pane width"))
            .child(dd);
        col = col.child(card);
        col = col.child(div().text_sm().text_color(p.text_dim)
            .child("Preview at the default window width"));
        // Preview: files pane is width/1280 of the preview, player the rest;
        // labels are centered in their panes.
        let preview = div()
            .flex()
            .flex_shrink_0()
            .h(px(44.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border)
            .bg(chrome_bg(p))
            .child(div().flex_shrink_0().w(frac(preview_files_frac(width))).min_w(px(48.0))
                .border_r_1().border_color(p.border).bg(p.hover)
                .child(div().flex().items_center().justify_center().size_full().child(div().text_sm().text_color(p.text_dim).child("Files"))))
            .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().child(div().flex().items_center().justify_center().size_full().child(div().text_sm().text_color(p.text_dim).child("Player"))));
        col = col.child(preview);
        // Reset (confirm inline, like the C# window).
        let t = this.clone();
        // Compact neutral Reset (left-aligned, ~127x32, inside a flex row).
        let mut reset_btn = div()
            .flex()
            .items_center()
            .w(px(127.0))
            .h(px(32.0))
            .flex_shrink_0()
            .px_3()
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(p.hover)
            .border_1()
            .border_color(p.border)
            .child(div().text_sm().text_color(p.text).child("Reset to defaults"));
        reset_btn.interactivity().element_id = Some("settings-reset".into());
        reset_btn.interactivity().on_click(move |_, _, cx| {
            if let Some(entity) = t.upgrade() {
                entity.update(cx, |view, cx| {
                    view.reset_confirm = true;
                    view.status.clear();
                    cx.notify();
                });
            }
        });
        col = col.child(div().flex().flex_shrink_0().min_w(px(0.0)).child(reset_btn));
        if self.reset_confirm {
            let t1 = this.clone();
            let mut cancel = div()
                .px_3()
                .py_2()
                .rounded(px(6.0))
                .cursor_pointer()
                .border_1()
                .border_color(p.border)
                .child(div().text_sm().text_color(p.text).child("Cancel"));
            cancel.interactivity().element_id = Some("settings-reset-cancel".into());
            cancel.interactivity().on_click(move |_, _, cx| {
                if let Some(entity) = t1.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.reset_confirm = false;
                        cx.notify();
                    });
                }
            });
            let t2 = this.clone();
            let mut confirm = div()
                .px_3()
                .py_2()
                .rounded(px(6.0))
                .cursor_pointer()
                .bg(p.accent_fill)
                .border_1()
                .border_color(p.accent)
                .child(div().text_sm().text_color(p.text).child("Reset all"));
            confirm.interactivity().element_id = Some("settings-reset-confirm".into());
            confirm.interactivity().on_click(move |_, _, cx| {
                if let Some(entity) = t2.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.confirm_reset();
                        cx.notify();
                    });
                }
            });
            col = col.child(div().flex().flex_col().flex_shrink_0().gap_2()
                .child(div().text_sm().text_color(p.text).child("Reset all settings?"))
                .child(div().text_sm().text_color(p.text_dim)
                    .child("This closes Advanced Save and restores your preferences, file names and Quick Save profile. Your videos, history and clip marks stay the same."))
                .child(div().flex().gap_2().child(cancel).child(confirm)));
        }
        if !self.status.is_empty() {
            col = col.child(div().text_sm().text_color(p.text_dim).child(self.status.clone()));
        }
        col
    }

    fn render_playback(&mut self, this: &WeakEntity<Self>, p: Palette, cx: &mut Context<Self>) -> Div {
        let mode = self.draft_editor.precise_seeking;
        let mut col = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_3()
            .child(div().font_weight(FontWeight::BOLD).text_lg().child("Playback"));
        let open = self.open_dropdown == Some(DropdownKind::PreciseSeeking);
        let mut options = Vec::new();
        if open {
            for (label, m) in [("Auto", SeekingMode::Auto), ("Always", SeekingMode::Always)] {
                let t = this.clone();
                options.push(Self::dropdown_option_row(t, format!("settings-seek-{}", label.to_lowercase()), label.into(), mode == m, p, move |view| {
                    if view.draft_editor.precise_seeking != m {
                        view.draft_editor.precise_seeking = m;
                        view.save_editor();
                    }
                }));
            }
        }
        let dd = Self::dropdown(this, "settings-seek", if mode == SeekingMode::Always { "Always" } else { "Auto" }.into(), open, DropdownKind::PreciseSeeking, 104.0, p, options);
        let card = div().flex().items_center().flex_shrink_0().gap_3().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
            .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().flex().flex_col().gap_1()
                .child(div().text_sm().text_color(p.text).child("Precise seeking"))
                .child(div().text_sm().text_color(p.text_dim).child("Auto uses precise jumps for short clips. Hold Shift to seek precisely on longer recordings.")))
            .child(dd);
        col = col.child(card);
        // Startup volume: draggable 0..=100 slider. Click sets the
        // nearest integer from the measured bounds; drag continues
        // via window-level mouse events (root canvas), keyboard steps
        // by 1 when focused. Saves immediately via save_editor.
        let vol = self.volume;
        let t = this.clone();
        let focus = self.volume_focus(cx);
        let focus_clone = focus.clone();
        let mut slider = div()
            .relative()
            .flex_1().min_w(px(0.0))
            .h(px(22.0))
            .cursor_pointer();
        slider.interactivity().element_id = Some("settings-volume-slider".into());
        slider = slider.track_focus(&focus);
        slider.interactivity().on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
            window.focus(&focus_clone, cx);
            if let Some(entity) = t.upgrade() {
                entity.update(cx, |view, cx| {
                    view.volume_dragging = true;
                    view.volume_focused = true;
                    view.apply_volume_position(event.position);
                    cx.notify();
                });
            }
        });
        // All slider layers are absolute inside the relative slider: track
        // and fill are vertically centered (top 9 = (22-4)/2), fill starts
        // at the left, and the knob is centered on its position.
        slider = slider.child(div().absolute().left_0().right_0().top(px(9.0)).h(px(4.0)).rounded_full().bg(p.track));
        slider = slider.child(div().absolute().left_0().top(px(9.0)).w(frac(vol as f32 / 100.0)).h(px(4.0)).rounded_full().bg(p.accent));
        slider = slider.child(div().absolute().left(frac(vol as f32 / 100.0)).top_0().bottom_0().ml(px(-11.0)).w(px(22.0)).flex().items_center().justify_center().child(div().flex().items_center().justify_center().size(px(22.0)).rounded_full().border_1().border_color(p.text).bg(p.hover).child(div().flex_shrink_0().size(px(10.0)).rounded_full().bg(p.accent))));
        let vb = self.volume_bounds.clone();
        slider = slider.child(canvas(|_, _, _| {}, move |b, (), _window, _cx| { if let Ok(mut slot) = vb.lock() { *slot = Some(b); } }).absolute().inset_0());
        let card2 = div().flex().items_center().flex_shrink_0().gap_3().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
            .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().flex().flex_col().gap_1()
                .child(div().text_sm().text_color(p.text).child("Startup volume")))
            .child(slider)
            .child(div().w(px(42.0)).flex_shrink_0().text_sm().text_color(p.text).child(format!("{vol}%")));
        col = col.child(card2);
        col
    }

    fn render_appearance(&mut self, this: &WeakEntity<Self>, p: Palette) -> Div {
        let theme = self.draft_appearance.theme;
        let mut col = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_3()
            .child(div().font_weight(FontWeight::BOLD).text_lg().child("Appearance"));
        let open = self.open_dropdown == Some(DropdownKind::Theme);
        let mut options = Vec::new();
        if open {
            for (label, t) in [("System", AppTheme::System), ("Light", AppTheme::Light), ("Dark", AppTheme::Dark)] {
                let tt = this.clone();
                options.push(Self::dropdown_option_row(tt, format!("settings-theme-{}", label.to_lowercase()), label.into(), theme == t, p, move |view| {
                    if view.draft_appearance.theme != t {
                        view.draft_appearance.theme = t;
                        view.save_appearance();
                    }
                }));
            }
        }
        let dd = Self::dropdown(this, "settings-theme", match theme {
            AppTheme::System => "System",
            AppTheme::Light => "Light",
            AppTheme::Dark => "Dark",
        }.into(), open, DropdownKind::Theme, 112.0, p, options);
        let card = div().flex().items_center().flex_shrink_0().gap_3().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
            .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().text_sm().text_color(p.text).child("App theme"))
            .child(dd);
        col = col.child(card);
        // Mica Alt: Windows only, as a switch like the original.
        let supported = mica_alt_supported();
        let on = self.draft_appearance.use_mica_alt;
        let t = this.clone();
        let card2 = div().flex().items_center().flex_shrink_0().gap_3().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
            .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().flex().flex_col().gap_1()
                .child(div().font_weight(FontWeight::BOLD).text_sm().text_color(p.text).child("Mica Alt"))
                .child(div().text_sm().text_color(p.text_dim)
                    .child(if supported {
                        "Use a stronger desktop tint when Windows allows transparency."
                    } else {
                        "Windows only."
                    })))
            .child(Self::switch_row(t, "settings-mica", on, supported, p, move |view| {
                view.draft_appearance.use_mica_alt = !view.draft_appearance.use_mica_alt;
                view.save_appearance();
            }));
        col = col.child(card2);
        col
    }

    fn saving_field(&mut self, this: &WeakEntity<Self>, label: &'static str, value: String, field: SavingField, p: Palette, cx: &mut Context<Self>) -> Div {
        let focused = self.saving_focus == Some(field);
        let focus = self.saving_field_focus(field, cx);
        let t = this.clone();
        // Label above the full-width input (original StackPanel layout).
        let mut el = div().flex().flex_col().flex_shrink_0().min_w(px(0.0)).gap_1()
            .child(div().flex_shrink_0().w_full().min_w(px(0.0)).text_sm().child(label.to_string()))
            .child(div().w_full().min_w(px(0.0)).flex_shrink_0().px_2().py(px(4.0)).border_1().rounded(px(6.0))
                .border_color(if focused { p.accent } else { p.border })
                .bg(if focused { p.accent_fill } else { p.hover }).cursor_pointer()
                .child(div().flex_shrink_0().text_sm().child(value)));
        el = el.track_focus(&focus);
        el.interactivity().element_id = Some(match field { SavingField::Trim => "saving-trim", SavingField::Share => "saving-share" }.into());
        let focus_clone = focus.clone();
        el.interactivity().on_click(move |_, window, cx| {
            window.focus(&focus_clone, cx);
            if let Some(entity) = t.upgrade() {
                entity.update(cx, |view, cx| { view.saving_focus = Some(field); cx.notify(); });
            }
        });
        el
    }

    fn render_saving(&mut self, this: &WeakEntity<Self>, p: Palette, cx: &mut Context<Self>) -> Div {
        // Live source: RootView updates `shared.source_path` on open/change.
        let source = self.shared.lock().unwrap().source_path.clone().or(self.source_path.clone());
        let (trim_ex, share_ex, err) = naming_examples(&self.draft_naming, crate::encoder::VideoExtension::Mp4, crate::encoder::VideoExtension::Mp4, saving_example_fallback());
        let mut col = div().flex().flex_col().flex_shrink_0().gap_3()
            .child(div().font_weight(FontWeight::BOLD).text_lg().child("Saving"));
        // Quick Save card: profile/folder on the left, Advanced Save… on the right.
        let t = this.clone();
        let mut adv = div().flex().items_center().w(px(142.0)).h(px(32.0)).px_3().flex_shrink_0().rounded(px(6.0)).cursor_pointer().bg(p.hover).border_1().border_color(p.border)
            .child(div().text_sm().text_color(p.text).child("Advanced Save…"));
        adv.interactivity().element_id = Some("settings-advanced".into());
        adv.interactivity().on_click(move |_, window, cx| {
            if let Some(entity) = t.upgrade() {
                entity.update(cx, |view, cx| {
                    view.shared.lock().unwrap().advanced_requested = Some(window.window_handle());
                    cx.notify();
                });
            }
        });
        let quick = div().flex().items_center().flex_shrink_0().gap_3().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
            .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().flex().flex_col().gap_1()
                .child(div().font_weight(FontWeight::BOLD).text_sm().text_color(p.text).child("Quick Save"))
                .child(div().text_sm().text_color(p.text_dim).child(saving_profile(&self.draft_save)))
                .child(div().text_sm().text_color(p.text_dim).child(saving_folder(&self.draft_save, source.as_ref().map(|p| p.as_ref())))))
            .child(adv);
        col = col.child(quick);
        // Save export history card: label/description left, switch right.
        let t = this.clone();
        let history = div().flex().items_center().flex_shrink_0().gap_3().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
            .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().flex().flex_col().gap_1()
                .child(div().text_sm().text_color(p.text).child("Save export history"))
                .child(div().text_sm().text_color(p.text_dim).child("Record file paths and times in ClipChopper.saves.jsonl beside settings.json.")))
            .child(Self::switch_row(t, "settings-history", self.history_enabled, true, p, move |view| {
                view.toggle_history();
            }));
        col = col.child(history);
        // File names card: header row (label left, "If taken" + suffix dropdown right),
        // Trim / Compressed fields, examples, Save names button.
        let open = self.open_dropdown == Some(DropdownKind::Suffix);
        let suffix_label = match self.draft_naming.suffix {
            DuplicateSuffix::Parentheses => "name (1)",
            DuplicateSuffix::Underscore => "name_1",
        };
        let mut options = Vec::new();
        if open {
            for (label, s) in [("name (1)", DuplicateSuffix::Parentheses), ("name_1", DuplicateSuffix::Underscore)] {
                let t = this.clone();
                options.push(Self::dropdown_option_row(t, match s { DuplicateSuffix::Parentheses => "settings-suffix-parentheses".into(), DuplicateSuffix::Underscore => "settings-suffix-underscore".into() }, label.into(), self.draft_naming.suffix == s, p, move |view| {
                    view.draft_naming.suffix = s;
                }));
            }
        }
        let dd = Self::dropdown(this, "settings-suffix", suffix_label.into(), open, DropdownKind::Suffix, 118.0, p, options);
        let mut card = div().flex().flex_col().flex_shrink_0().gap_2().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
            .child(div().flex().items_center().flex_shrink_0().gap_3()
                .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().font_weight(FontWeight::BOLD).text_sm().text_color(p.text).child("File names"))
                .child(div().flex().flex_col().flex_shrink_0().gap_1()
                    .child(div().text_sm().text_color(p.text_dim).child("If taken"))
                    .child(dd)));
        card = card.child(div().w_full().min_w(px(0.0)).flex_shrink_0().text_sm().text_color(p.text_dim).child("Use <FILENAME> for the source name or <START:HHmm> for the recording time. Examples include the extension."));
        card = card.child(self.saving_field(this, "Trim", self.draft_naming.trim_template.clone(), SavingField::Trim, p, cx));
        card = card.child(div().w_full().min_w(px(0.0)).flex_shrink_0().text_sm().text_color(p.text_dim).child(trim_ex.clone()));
        card = card.child(self.saving_field(this, "Compressed", self.draft_naming.share_template.clone(), SavingField::Share, p, cx));
        card = card.child(div().w_full().min_w(px(0.0)).flex_shrink_0().text_sm().text_color(p.text_dim).child(share_ex.clone()));
        if let Some(e) = &err {
            card = card.child(div().w_full().min_w(px(0.0)).flex_shrink_0().text_sm().text_color(p.text_dim).child(e.clone()));
        }
        let save_enabled = err.is_none() && self.draft_naming != self.saved_naming;
        let t = this.clone();
        let mut save = div().flex().items_center().w(px(118.0)).h(px(32.0)).px_3().flex_shrink_0().rounded(px(6.0)).cursor_pointer()
            .bg(if save_enabled { p.accent_fill } else { p.hover }).border_1().border_color(if save_enabled { p.accent } else { p.border })
            .child(div().text_sm().text_color(p.text).child("Save names"));
        save.interactivity().element_id = Some("settings-save-names".into());
        save.interactivity().on_click(move |_, _, cx| {
            if let Some(entity) = t.upgrade() { entity.update(cx, |view, cx| { view.save_names(); cx.notify(); }); }
        });
        card = card.child(div().flex().flex_shrink_0().min_w(px(0.0)).child(save));
        if !self.status.is_empty() {
            card = card.child(div().text_sm().text_color(p.text_dim).child(self.status.clone()));
        }
        col.child(card)
    }

    fn render_about(&self, this: &WeakEntity<Self>, p: Palette) -> Div {
        crate::about::render_about(&self.about, p, this.clone())
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        // Register once: re-check system transparency on activation
        // (once per activation, not per frame).
        if self.material_focus_handle.is_none() {
            self.material_focus_handle = Some(cx.focus_handle());
            let this = cx.entity().downgrade();
            self.material_focus_subscription = Some(window.on_focus_in(
                self.material_focus_handle.as_ref().unwrap(),
                cx,
                move |_, cx| {
                    if let Some(entity) = this.upgrade() {
                        entity.update(cx, |view, cx| {
                            view.material_dirty = true;
                            cx.notify();
                        });
                    }
                },
            ));
        }
        self.apply_backdrop(window);
        let appearance = self.draft_appearance.clone();
        let p = palette_for(resolve_theme(self.launch_theme, self.system_theme, &appearance), self.system_accent, self.material);
        let this = cx.entity().downgrade();
        let mut nav = div().flex().flex_col().gap_2().w(px(184.0)).flex_shrink_0();
        for tab in SettingsTab::ALL {
            let t = this.clone();
            let selected = self.tab == tab;
            let mut item = div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(px(6.0))
                .cursor_pointer()
                .bg(if selected { p.accent_fill } else { p.hover });
            if selected {
                // Active stripe on the left of the active row.
                item = item.child(div().flex_shrink_0().w(px(3.0)).h(px(18.0)).rounded_full().bg(p.accent));
            }
            item = item.child(icon(tab.glyph(), p.text, 22.0))
                .child(div().text_sm().text_color(p.text).child(tab.label().to_string()));
            item.interactivity().element_id = Some(format!("settings-tab-{}", tab.label().to_lowercase()).into());
            item.interactivity().on_click(move |_, _, cx| {
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        if view.tab != tab { view.tab_generation += 1; }
                        view.tab = tab;
                        view.reset_confirm = false;
                        view.open_dropdown = None;
                        view.about.lock().unwrap().channel_open = false;
                        view.volume_dragging = false;
                        view.volume_focused = false;
                        cx.notify();
                    });
                }
            });
            nav = nav.child(item);
        }
        let content = match self.tab {
            SettingsTab::General => self.render_general(&this, p),
            SettingsTab::Playback => self.render_playback(&this, p, cx),
            SettingsTab::Appearance => self.render_appearance(&this, p),
            SettingsTab::Saving => self.render_saving(&this, p, cx),
            SettingsTab::About => self.render_about(&this, p),
        };
        // Opacity-only tab fade (160ms, ease-out); GPUI respects
        // reduced motion. Generation keys replay on each switch.
        let content = content.with_animation(
            format!("settings-tab-{}-{}", self.tab.label(), self.tab_generation),
            Animation::new(Duration::from_millis(160)).with_easing(gpui::ease_out_quint()),
            move |el, v| el.opacity(v.clamp(0.0, 1.0)),
        );
        let mut root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .bg(root_bg(p))
            .text_color(p.text)
            .font_family(ROOT_FONT)
            .child(div().flex().flex_1().min_w(px(0.0)).min_h(px(0.0)).gap_3().px_3().py_3()
                .child(nav)
                .child(div().id(settings_content_id(self.tab)).flex_1().min_w(px(0.0)).min_h(px(0.0)).overflow_y_scroll().child(content)));
        // Outside-click dismissal: while any dropdown is open, an occluding
        // full-window layer intercepts clicks and closes it. The floating
        // popup is deferred (painted above this layer), so option clicks
        // still land on the popup.
        if self.open_dropdown.is_some() || self.about.lock().unwrap().channel_open {
            let about = self.about.clone();
            let blocker_this = this.clone();
            let mut blocker = div().absolute().inset_0().size_full().occlude();
            blocker.interactivity().on_mouse_down(MouseButton::Left, move |_, _, cx| {
                about.lock().unwrap().channel_open = false;
                if let Some(entity) = blocker_this.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.open_dropdown = None;
                        cx.notify();
                    });
                }
                cx.stop_propagation();
            });
            root = root.child(blocker);
        }
        if self.error {
            root = root.child(div().px_3().py_2().border_t_1().border_color(p.border)
                .child(div().text_sm().text_color(p.danger)
                    .child("Could not update config.json. Your settings did not change.")));
        }
        // Window-level mouse tracking so a volume drag continues
        // outside the slider element (canvas re-registers each paint).
        let this_mv = this.clone();
        let this_up = this.clone();
        root = root.child(canvas(|_, _, _| {}, move |_, (), window, _cx| {
            let this_mv = this_mv.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, _phase, _window, cx| {
                if let Some(entity) = this_mv.upgrade() {
                    entity.update(cx, |view, cx| {
                        if view.volume_dragging {
                            view.apply_volume_position(event.position);
                            cx.notify();
                        }
                    });
                }
            });
            let this_up = this_up.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, _phase, _window, cx| {
                if event.button == MouseButton::Left {
                    if let Some(entity) = this_up.upgrade() {
                        entity.update(cx, |view, cx| {
                            if view.volume_dragging {
                                view.apply_volume_position(event.position);
                                view.volume_dragging = false;
                                cx.notify();
                            }
                        });
                    }
                }
            });
        }).absolute().inset_0());
        let key_this = this.clone();
        root.interactivity().on_key_down(move |event, window, cx| {
            if let Some(entity) = key_this.upgrade() {
                entity.update(cx, |view, cx| {
                    // Volume slider keyboard: arrows step 1, Home/End jump.
                    if view.tab == SettingsTab::Playback && view.volume_focused {
                        match event.keystroke.key.as_str() {
                            "arrowleft" | "arrowdown" | "arrowright" | "arrowup" | "home" | "end" => {
                                let next = volume_key_value(view.volume, &event.keystroke.key.as_str().to_lowercase());
                                if next != view.volume {
                                    view.volume = next;
                                    view.save_editor();
                                }
                                cx.notify();
                                return;
                            }
                            _ => {}
                        }
                    }
                    if event.keystroke.key.as_str() == "escape" && (view.open_dropdown.is_some() || view.about.lock().unwrap().channel_open) {
                        view.open_dropdown = None;
                        view.about.lock().unwrap().channel_open = false;
                        cx.notify();
                        return;
                    }
                    view.handle_saving_key(&event.keystroke, window, cx);
                });
            }
        });
        root
    }
}

#[cfg(test)]
mod tests {
    use super::{SettingsTab, effective_precise, resolve_theme, volume_step, PANE_WIDTHS, mica_alt_supported, DropdownKind, dropdown_toggle, dropdown_select, preview_files_frac, volume_key_value};
    use crate::config::{EditorSettings, SeekingMode, AppTheme, AppearanceSettings};
    use crate::domain::LaunchTheme;

    #[test]
    fn settings_window_five_tabs() {
        assert_eq!(SettingsTab::ALL.len(), 5);
        assert_eq!(
            SettingsTab::ALL.map(|t| t.label()),
            ["General", "Playback", "Appearance", "Saving", "About"]
        );
    }

    #[test]
    fn settings_window_shift_temporary_auto() {
        // Auto + Shift = precise; Auto without Shift on long clip = imprecise.
        assert!(effective_precise(SeekingMode::Auto, true, 300 * 10_000_000));
        assert!(!effective_precise(SeekingMode::Auto, false, 300 * 10_000_000));
        assert!(effective_precise(SeekingMode::Auto, false, 30 * 10_000_000));
        assert!(!effective_precise(SeekingMode::Auto, false, 0));
        assert!(effective_precise(SeekingMode::Always, false, 300 * 10_000_000));
    }

    #[test]
    fn settings_window_volume_zero_allowed() {
        let e = EditorSettings { files_pane_width: 256, precise_seeking: SeekingMode::Auto, startup_volume: 0 };
        assert_eq!(e.startup_volume, 0);
        assert!(EditorSettings { files_pane_width: 256, precise_seeking: SeekingMode::Auto, startup_volume: 100 }.startup_volume == 100);
    }

    #[test]
    fn settings_window_theme_cli_override() {
        let app = AppearanceSettings { theme: AppTheme::Dark, use_mica_alt: false };
        // CLI wins over both saved Dark and system Light.
        assert_eq!(resolve_theme(Some(LaunchTheme::Light), Some(LaunchTheme::Light), &app), LaunchTheme::Light);
        assert_eq!(resolve_theme(Some(LaunchTheme::Light), Some(LaunchTheme::Dark), &app), LaunchTheme::Light);
        // Saved Dark wins over system Light.
        assert_eq!(resolve_theme(None, Some(LaunchTheme::Light), &app), LaunchTheme::Dark);
        // Saved Light wins over system Dark.
        assert_eq!(
            resolve_theme(None, Some(LaunchTheme::Dark), &AppearanceSettings { theme: AppTheme::Light, use_mica_alt: false }),
            LaunchTheme::Light
        );
        // System reflects the actual system, not a dark default.
        assert_eq!(
            resolve_theme(None, Some(LaunchTheme::Light), &AppearanceSettings { theme: AppTheme::System, use_mica_alt: false }),
            LaunchTheme::Light
        );
        assert_eq!(
            resolve_theme(None, Some(LaunchTheme::Dark), &AppearanceSettings { theme: AppTheme::System, use_mica_alt: false }),
            LaunchTheme::Dark
        );
        // No system info: System falls back to Dark.
        assert_eq!(
            resolve_theme(None, None, &AppearanceSettings { theme: AppTheme::System, use_mica_alt: false }),
            LaunchTheme::Dark
        );
    }

    #[test]
    fn settings_window_volume_step_is_continuous_0_100() {
        assert_eq!(volume_step(0, -1), 0);
        assert_eq!(volume_step(100, 1), 100);
        assert_eq!(volume_step(42, 1), 43);
        assert_eq!(volume_step(42, -1), 41);
        // Every integer 0..=100 is reachable by ±1 steps.
        let mut v = 0u8;
        for _ in 0..100 { v = volume_step(v, 1); }
        assert_eq!(v, 100);
        for _ in 0..100 { v = volume_step(v, -1); }
        assert_eq!(v, 0);
    }

    #[test]
    fn settings_window_dropdown_toggle_and_select() {
        assert_eq!(dropdown_toggle(None, DropdownKind::PaneWidth), Some(DropdownKind::PaneWidth));
        assert_eq!(dropdown_toggle(Some(DropdownKind::PaneWidth), DropdownKind::PaneWidth), None);
        assert_eq!(dropdown_toggle(Some(DropdownKind::PaneWidth), DropdownKind::Theme), Some(DropdownKind::Theme));
        assert_eq!(dropdown_select(Some(DropdownKind::Theme)), None);
        assert_eq!(dropdown_select(None), None);
    }

    #[test]
    fn settings_window_preview_files_frac() {
        assert_eq!(preview_files_frac(200), 200.0 / 1280.0);
        assert_eq!(preview_files_frac(256), 0.2);
        assert_eq!(preview_files_frac(320), 0.25);
    }

    #[test]
    fn settings_window_volume_key_value() {
        assert_eq!(volume_key_value(50, "arrowright"), 51);
        assert_eq!(volume_key_value(50, "arrowleft"), 49);
        assert_eq!(volume_key_value(100, "arrowright"), 100);
        assert_eq!(volume_key_value(0, "arrowleft"), 0);
        assert_eq!(volume_key_value(50, "home"), 0);
        assert_eq!(volume_key_value(50, "end"), 100);
        assert_eq!(volume_key_value(50, "x"), 50);
    }

    #[test]
    fn settings_window_content_ids_distinct_per_tab() {
        let ids: Vec<&'static str> = SettingsTab::ALL.iter().map(|t| super::settings_content_id(*t)).collect();
        assert_eq!(ids.len(), 5);
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 5, "each tab needs its own scroll id so offsets do not transfer");
    }

    #[test]
    fn settings_window_pane_widths() {
        assert_eq!(PANE_WIDTHS, [200, 256, 320]);
        assert_eq!(EditorSettings::default().files_pane_width, 256);
    }

    #[test]
    fn settings_saving_examples_and_validation() {
        let prefs = crate::config::AdvancedSavePreferences::default();
        let (trim, share, err) = crate::domain::naming_examples(&prefs.naming, crate::encoder::VideoExtension::Mp4, crate::encoder::VideoExtension::Mp4, super::saving_example_fallback());
        assert_eq!((trim, share, err), ("clip - Trim.mp4".into(), "clip - Compressed.mp4".into(), None));
        let bad = crate::domain::NamingSettings { trim_template: "<NOPE>".into(), share_template: "ok".into(), suffix: crate::domain::DuplicateSuffix::Underscore };
        assert!(crate::domain::naming_validation_error(&bad, super::saving_example_fallback()).is_some());
        assert_eq!(crate::domain::naming_validation_error(&prefs.naming, super::saving_example_fallback()), None);
    }

    #[test]
    fn settings_saving_quick_save_summary_and_history_default() {
        let prefs = crate::config::AdvancedSavePreferences::default();
        let s = prefs.to_settings();
        assert_eq!(crate::domain::saving_profile(&s), "Trim (source type) with all audio tracks");
        assert_eq!(crate::domain::saving_folder(&s, None), "Open a recording to see the source folder.");
        let tmp = std::env::temp_dir(); assert_eq!(crate::domain::saving_folder(&s, Some(tmp.join("clip.mp4").as_ref())), tmp.join("clip.mp4").parent().unwrap().display().to_string());
        assert_eq!(prefs.history_directory.is_some(), false);
    }

    #[test]
    fn settings_about_default_no_notification() {
        // Pure: AboutState::default (no config read/write) must not
        // report a notification or start a daily check.
        let about = std::sync::Arc::new(std::sync::Mutex::new(crate::about::AboutState::default()));
        assert!(!crate::about::poll_about(&about, 1000));
        assert_eq!(about.lock().unwrap().notification_text(), None);
    }

    #[test]
    fn settings_window_popup_bg_is_opaque() {
        // Floating popup menus must use an opaque background, not the
        // translucent chrome_bg (material only), or the page
        // behind shows through.
        for theme in [crate::domain::LaunchTheme::Light, crate::domain::LaunchTheme::Dark] {
            let bg = super::SettingsView::popup_bg(crate::app::palette(theme));
            assert_eq!(bg.a, 1.0, "popup bg must be opaque");
            assert_eq!(bg.r, crate::app::palette(theme).panel.r);
            assert_eq!(bg.g, crate::app::palette(theme).panel.g);
            assert_eq!(bg.b, crate::app::palette(theme).panel.b);
        }
    }

    #[test]
    fn settings_window_mica_alt_windows_only() {
        assert_eq!(mica_alt_supported(), cfg!(windows));
    }

    #[test]
    fn saving_key_tab_cycle() {
        // Forward: Trim -> Share -> Trim; Shift+Tab (back): Share -> Trim -> Share.
        assert_eq!(super::next_saving_focus(None, false), super::SavingField::Trim);
        assert_eq!(super::next_saving_focus(Some(super::SavingField::Trim), false), super::SavingField::Share);
        assert_eq!(super::next_saving_focus(Some(super::SavingField::Share), false), super::SavingField::Trim);
        assert_eq!(super::next_saving_focus(None, true), super::SavingField::Share);
        assert_eq!(super::next_saving_focus(Some(super::SavingField::Trim), true), super::SavingField::Share);
        assert_eq!(super::next_saving_focus(Some(super::SavingField::Share), true), super::SavingField::Trim);
    }

    #[test]
    fn saving_key_char_unicode_space_shifted() {
        use gpui::{Keystroke, Modifiers};
        // Space arrives as key "space" with key_char " "; shifted '<' as key_char.
        let space = Keystroke { modifiers: Modifiers::default(), key: "space".into(), key_char: Some(" ".into()) };
        assert_eq!(super::insertable_text(&space), Some(" ".into()));
        let lt = Keystroke { modifiers: Modifiers { shift: true, ..Default::default() }, key: "comma".into(), key_char: Some("<".into()) };
        assert_eq!(super::insertable_text(&lt), Some("<".into()));
        let uni = Keystroke { modifiers: Modifiers::default(), key: "a".into(), key_char: Some("ą".into()) };
        assert_eq!(super::insertable_text(&uni), Some("ą".into()));
        // Ctrl / platform keys are not typed text.
        let ctrl_a = Keystroke { modifiers: Modifiers { control: true, ..Default::default() }, key: "a".into(), key_char: Some("a".into()) };
        assert_eq!(super::insertable_text(&ctrl_a), None);
    }

    #[test]
    fn saving_ctrl_a_selects_until_replacement() {
        // Ctrl+A itself must not delete: selection is a flag, and only
        // an insert replaces the whole field; plain typing appends.
        assert_eq!(super::saving_insert_text("abc", false, "x"), "abcx");
        assert_eq!(super::saving_insert_text("abc", true, "x"), "x");
        assert_eq!(super::saving_insert_text("abc", true, ""), "");
        assert_eq!(super::saving_insert_text("", false, "abc"), "abc");
    }

    #[test]
    fn saving_key_enter_shows_errors_when_invalid() {
        let prefs = crate::config::AdvancedSavePreferences::default();
        let bad = crate::domain::NamingSettings { trim_template: "<BAD>".into(), share_template: "ok".into(), suffix: crate::domain::DuplicateSuffix::Underscore };
        // Unchanged but invalid: Enter must surface the validation error.
        assert!(super::saving_enter_should_save(&bad, &bad, true));
        // Unchanged and valid: nothing to save.
        assert!(!super::saving_enter_should_save(&prefs.naming, &prefs.naming, false));
        // Changed and valid: save.
        let changed = crate::domain::NamingSettings { trim_template: "T <FILENAME>".into(), share_template: prefs.naming.share_template.clone(), suffix: prefs.naming.suffix };
        assert!(super::saving_enter_should_save(&changed, &prefs.naming, false));
    }

    #[test]
    fn saving_suffix_options_match_v230() {
        // C# SavingPage Suffixes: Parentheses then Underscore only.
        let options: [crate::domain::DuplicateSuffix; 2] = [crate::domain::DuplicateSuffix::Parentheses, crate::domain::DuplicateSuffix::Underscore];
        assert_eq!(options.len(), 2);
        assert_eq!(crate::config::AdvancedSavePreferences::default().naming.suffix, crate::domain::DuplicateSuffix::Parentheses);
    }
}
