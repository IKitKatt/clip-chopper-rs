//! About tab: `SettingsView::render_about` calls `render_about` on the
//! shared `Arc<Mutex<AboutState>>` (declared from `src/main.rs` with
//! `#[path = "app/settings/about.rs"]` because `src/app/settings.rs` is a
//! file module). Daily checks are nonblocking: a worker thread calls
//! `crate::updates::check` (curl, 10s timeout, no token) and writes the
//! result back into the shared state; the editor polls `poll_about` to show
//! a notification. Manual checks use the same path, ignoring the daily due
//! rule. Shown-release persistence is deferred to `poll_about` (UI thread);
//! worker threads never write config.
//!
//! Links: project/issues point at the Rust fork `IKitKatt/clip-chopper-rs`
//! (the empty repo has no releases, so `updates::check` returns `Ok(None)`).
//! License attribution points at the original `StableForge/clip-chopper`,
//! because that repo owns the MIT license and third-party license list.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{ReleaseChannel, UpdateCheckState, UpdateSettings};
use crate::updates::Release;
use crate::app::{Palette, chrome_bg, opaque_panel};
use gpui::*;
use gpui::prelude::*;

pub const PRODUCT_NAME: &str = "Clip Chopper";
pub const AUTHORS: &str = "Valery Kirichenko and Vasily Vasilyev";
/// Original upstream repository (license attribution).
pub const ORIGINAL_REPO_URL: &str = "https://github.com/StableForge/clip-chopper";
pub const LICENSE_URL: &str = "https://github.com/StableForge/clip-chopper/blob/master/LICENSE";
pub const THIRD_PARTY_URL: &str = "https://github.com/StableForge/clip-chopper/blob/master/Docs/Clip%20Chopper%20-%20Build%20and%20Test.md#licenses";
/// Rust fork repository (project, issues, releases).
pub const REPO_URL: &str = "https://github.com/IKitKatt/clip-chopper-rs";
pub const ISSUES_URL: &str = "https://github.com/IKitKatt/clip-chopper-rs/issues";

/// Only `https://github.com/...` links with no whitespace, controls, or
/// user-info are considered safe to display/open.
pub fn safe_link(url: &str) -> Option<&str> {
    if !url.starts_with("https://github.com/") {
        return None;
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') || url.contains('@') {
        return None;
    }
    Some(url)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum UpdateErrorKind {
    Offline,
    InvalidRelease,
    UnknownVersion,
    Storage,
}

/// Map a `updates::check` error string to a display kind. Network failures
/// (curl exit, timeout) are `Offline`; malformed payloads are
/// `InvalidRelease`; a bad installed version is `UnknownVersion`.
pub fn classify_check_error(message: &str) -> UpdateErrorKind {
    if message.contains("current version") {
        UpdateErrorKind::UnknownVersion
    } else if message.contains("invalid release") || message.contains("release list incomplete") || message.contains("too large") {
        UpdateErrorKind::InvalidRelease
    } else {
        UpdateErrorKind::Offline
    }
}

fn error_text(kind: &UpdateErrorKind) -> &'static str {
    match kind {
        UpdateErrorKind::Offline => "Could not reach GitHub. Try again later.",
        UpdateErrorKind::InvalidRelease => "Could not read the latest release.",
        UpdateErrorKind::UnknownVersion => "Could not identify the installed version.",
        UpdateErrorKind::Storage => "Could not save the update status. Check manually.",
    }
}

/// Shared About state between the editor and the Settings window.
/// `pub(super)`: visible to the crate root and its child modules (the
/// integrator wires it from `src/app.rs` / `src/app/settings.rs`).
pub(super) struct AboutState {
    pub settings: UpdateSettings,
    pub check_state: UpdateCheckState,
    pub checking: bool,
    pub checked: bool,
    pub available: Option<Release>,
    pub error: Option<UpdateErrorKind>,
    /// Bumped whenever settings change, so a check started under the old
    /// channel/daily setting discards its result instead of applying it.
    pub generation: u64,
    /// Daily result shown but not yet persisted; `poll_about` persists it
    /// on the UI thread exactly once.
    pub shown_pending: bool,
    /// Release-channel dropdown is open.
    pub channel_open: bool,
}

impl Default for AboutState {
    fn default() -> Self {
        Self {
            settings: UpdateSettings::default(),
            check_state: UpdateCheckState::default(),
            checking: false,
            checked: false,
            available: None,
            error: None,
            generation: 0,
            shown_pending: false,
            channel_open: false,
        }
    }
}

impl AboutState {
    /// Load persisted update settings and check state from config.
    pub fn load() -> Self {
        Self {
            settings: UpdateSettings::load(),
            check_state: UpdateCheckState::load(),
            ..Default::default()
        }
    }

    pub fn channel_label(&self) -> &'static str {
        match self.settings.channel {
            ReleaseChannel::Stable => "Stable",
            ReleaseChannel::PreRelease => "Pre-release",
        }
    }

    /// `Some` when a newer release was found and not yet dismissed.
    pub fn notification_text(&self) -> Option<String> {
        self.available.as_ref().map(|r| format!("Version {} is available.", r.tag))
    }

    pub fn status_text(&self) -> String {
        if self.checking {
            return "Checking GitHub…".into();
        }
        if let Some(kind) = &self.error {
            return error_text(kind).into();
        }
        if self.available.is_some() {
            return format!("Version {} is available.", self.available.as_ref().unwrap().tag);
        }
        if self.checked {
            return "You have the latest version in this channel.".into();
        }
        String::new()
    }

    /// Persist a channel change. On success the old result is cleared and
    /// the generation is bumped (in-flight checks discard their results).
    pub fn set_channel(&mut self, channel: ReleaseChannel) -> bool {
        let next = UpdateSettings { check_daily: self.settings.check_daily, channel };
        if next.save().is_ok() {
            self.settings = next;
            self.generation += 1;
            self.checking = false;
            self.shown_pending = false;
            self.available = None;
            self.error = None;
            self.checked = false;
            true
        } else {
            self.error = Some(UpdateErrorKind::Storage);
            false
        }
    }

    /// Persist a daily-check change. Disabling clears the shown result
    /// (an in-flight check discards its result via the generation bump).
    pub fn set_daily(&mut self, enabled: bool) -> bool {
        let next = UpdateSettings { check_daily: enabled, channel: self.settings.channel };
        if next.save().is_ok() {
            self.settings = next;
            self.generation += 1;
            self.checking = false;
            self.shown_pending = false;
            self.available = None;
            self.error = None;
            self.checked = false;
            true
        } else {
            self.error = Some(UpdateErrorKind::Storage);
            false
        }
    }

    /// Dismiss the shown release (C# `UpdateSession.Dismiss` clears `Result`).
    pub fn dismiss(&mut self) {
        self.available = None;
        self.error = None;
        self.checked = false;
    }

    fn apply_result(&mut self, generation: u64, daily: bool, result: Result<Option<Release>, String>) {
        if generation != self.generation {
            // Stale result: do not touch `checking` — a newer check may
            // be in progress under the current generation.
            return;
        }
        self.checking = false;
        self.checked = true;
        match result {
            Ok(Some(release)) => {
                // Daily checks suppress releases already notified for this
                // channel and record the shown release (persisted). Manual
                // checks always show the release.
                let notified = match self.settings.channel {
                    ReleaseChannel::Stable => self.check_state.notified_stable.as_deref(),
                    ReleaseChannel::PreRelease => self.check_state.notified_preview.as_deref(),
                };
                if daily && notified == Some(release.tag.as_str()) {
                    self.available = None;
                    self.shown_pending = false;
                } else {
                    if daily {
                        self.check_state = self.check_state.clone().mark_shown(&release.tag, self.settings.channel);
                        // Persist on the UI thread via poll_about, not here.
                        self.shown_pending = true;
                    }
                    self.available = Some(release);
                }
                self.error = None;
            }
            Ok(None) => {
                self.available = None;
                self.shown_pending = false;
                self.error = None;
            }
            Err(message) => {
                self.available = None;
                self.shown_pending = false;
                self.error = Some(classify_check_error(&message));
            }
        }
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn spawn_check<F>(state: &Arc<Mutex<AboutState>>, daily: bool, check: F) -> bool
where
    F: FnOnce(bool) -> Result<Option<Release>, String> + Send + 'static,
{
    let (generation, include_prerelease) = {
        let mut guard = state.lock().unwrap();
        if guard.checking {
            return false;
        }
        guard.checking = true;
        (guard.generation, guard.settings.channel == ReleaseChannel::PreRelease)
    };
    let state = state.clone();
    thread::spawn(move || {
        let result = check(include_prerelease);
        let mut guard = state.lock().unwrap();
        guard.apply_result(generation, daily, result);
    });
    true
}

/// Persist the in-memory check state to config. Injected into the daily
/// functions so tests can use a fake and never touch the user's config.
pub fn save_check_state(state: &UpdateCheckState) -> Result<(), String> {
    state.save().map_err(|e| format!("{e:#}"))
}

/// Reset a loaded state, preserving (incrementing) the old generation so
/// stale in-flight results from before the reset are discarded.
pub fn reset_preserving_generation(loaded: AboutState, previous_generation: u64) -> AboutState {
    let mut loaded = loaded;
    loaded.generation = previous_generation.saturating_add(1);
    loaded
}

/// Daily check: the single production path. One due check, one attempt
/// record + persistence, then one fetch. Persistence failure never starts
/// a fetch. `persist` is injected so tests use a fake.
pub fn start_daily(state: &Arc<Mutex<AboutState>>, now_unix: i64) -> bool {
    start_daily_with(state, now_unix, crate::updates::check, save_check_state)
}

pub fn start_daily_with<F, P>(state: &Arc<Mutex<AboutState>>, now_unix: i64, check: F, persist: P) -> bool
where
    F: FnOnce(bool) -> Result<Option<Release>, String> + Send + 'static,
    P: FnOnce(&UpdateCheckState) -> Result<(), String>,
{
    let mut guard = state.lock().unwrap();
    if !guard.settings.check_daily || guard.checking || !guard.check_state.is_due(now_unix) {
        return false;
    }
    guard.check_state = guard.check_state.clone().record_attempt(now_unix);
    if persist(&guard.check_state).is_err() {
        guard.error = Some(UpdateErrorKind::Storage);
        return false;
    }
    drop(guard);
    spawn_check(state, true, check)
}

/// Manual check: ignores the daily due rule. Best-effort attempt record.
pub fn check_now(state: &Arc<Mutex<AboutState>>) -> bool {
    let now = now_unix();
    {
        let mut guard = state.lock().unwrap();
        guard.check_state = guard.check_state.clone().record_attempt(now);
        let _ = guard.check_state.save();
    }
    check_now_with(state, crate::updates::check)
}

pub fn check_now_with<F>(state: &Arc<Mutex<AboutState>>, check: F) -> bool
where
    F: FnOnce(bool) -> Result<Option<Release>, String> + Send + 'static,
{
    spawn_check(state, false, check)
}

/// Editor poll hook (called from the 25ms poll loop, i.e. UI thread):
/// persists a shown release exactly once after its result landed, returns
/// `true` when a notification should be shown; otherwise starts a daily
/// check if due. Nonblocking — never waits for the fetch.
pub fn poll_about(state: &Arc<Mutex<AboutState>>, now_unix: i64) -> bool {
    poll_about_with(state, now_unix, crate::updates::check, save_check_state, save_check_state)
}

pub fn poll_about_with<F, P, S>(state: &Arc<Mutex<AboutState>>, now_unix: i64, check: F, persist_daily: P, persist_shown: S) -> bool
where
    F: FnOnce(bool) -> Result<Option<Release>, String> + Send + 'static,
    P: FnOnce(&UpdateCheckState) -> Result<(), String>,
    S: FnOnce(&UpdateCheckState) -> Result<(), String>,
{
    {
        let mut guard = state.lock().unwrap();
        if guard.shown_pending {
            // Consume the pending save either way: a failed disk write must
            // not be retried every 25ms poll. The in-memory shown state
            // remains until the next check.
            guard.shown_pending = false;
            if persist_shown(&guard.check_state).is_err() {
                guard.error = Some(UpdateErrorKind::Storage);
            }
        }
    }
    if state.lock().unwrap().available.is_some() {
        return true;
    }
    start_daily_with(state, now_unix, check, persist_daily);
    false
}

/// State-changing row: mutates the shared `AboutState`, then notifies the
/// owning entity (generic `WeakEntity<T>`, so this module need not name
/// `SettingsView`, which lives in the private `app::settings` module).
fn state_row<T: 'static>(
    state: Arc<Mutex<AboutState>>,
    this: WeakEntity<T>,
    id: String,
    label: String,
    selected: bool,
    p: Palette,
    apply: impl Fn(&mut AboutState) + Send + 'static,
) -> Div {
    // Compact button (auto width), wrapped by the caller in a flex row.
    let mut d = div()
        .flex()
        .items_center()
        .w(px(96.0))
        .h(px(32.0))
        .px_3()
        .flex_shrink_0()
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(if selected { p.accent_fill } else { p.hover })
        .border_1()
        .border_color(if selected { p.accent } else { p.border })
        .child(div().text_sm().text_color(p.text).child(label));
    d.interactivity().element_id = Some(id.into());
    d.interactivity().on_click(move |_, _, cx| {
        let mut guard = state.lock().unwrap();
        apply(&mut *guard);
        if let Some(entity) = this.upgrade() {
            entity.update(cx, |_, cx| cx.notify());
        }
    });
    d
}

/// Link row: opens a validated `https://github.com/...` URL via `cx.open_url`
/// (the `&mut App` passed to `on_click`).
fn link_row(label: &'static str, url: &'static str, p: Palette) -> Option<Div> {
    let id = format!("about-link-{}", label.to_lowercase().replace(' ', "-"));
    let url = safe_link(url)?;
    // Plain link text (HyperlinkButton style), not a full-width button box.
    let mut d = div()
        .flex_shrink_0()
        .cursor_pointer()
        .child(div().text_sm().text_color(p.link).child(label.to_string()));
    d.interactivity().element_id = Some(id.into());
    d.interactivity().on_click(move |_, _, cx| {
        cx.open_url(url);
    });
    Some(d)
}

/// Floating channel option list anchored to the trigger (deferred +
/// anchored), overlaying the page instead of pushing content down.
fn channel_popup(p: Palette, options: Vec<Div>) -> Canvas<AnyElement> {
    let mut menu = div()
        .flex()
        .flex_col()
        .gap_1()
        .w(px(130.0))
        .min_w(px(130.0))
        .flex_shrink_0()
        .rounded(px(6.0))
        .border_1()
        .border_color(p.border)
        .bg(opaque_panel(p))
        .children(options);
    // Same as `dropdown_popup`: the popup itself occludes the
    // outside-click blocker and absorbs presses, so an option's
    // mouseup commits instead of being dismissed on mousedown.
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

/// Render the About tab from the shared state. The integrator calls this
/// from `SettingsView::render` with `cx.entity().downgrade()` as `this`:
/// `about::render_about(&self.about, p, this)`. Channel/daily rows call
/// `AboutState::set_channel` / `set_daily`; "Check for updates" calls
/// `check_now`; "View release" / links call `cx.open_url` (validated by
/// `safe_link`); "Dismiss" calls `AboutState::dismiss`.
pub fn render_about<T: 'static>(state: &Arc<Mutex<AboutState>>, p: Palette, this: WeakEntity<T>) -> Div {
    let (settings, available, error, channel_open) = {
        let guard = state.lock().unwrap();
        (guard.settings.clone(), guard.available.clone(), guard.error.clone(), guard.channel_open)
    };
    let mut col = div().flex().flex_col().flex_shrink_0().gap_3()
        .child(div().font_weight(FontWeight::BOLD).text_lg().child("About"))
        .child(div().flex().items_center().flex_shrink_0().gap_3()
            .child(div().text_lg().text_color(p.text).child("✂"))
            .child(div().flex().flex_col().flex_shrink_0().gap_1()
                .child(div().font_weight(FontWeight::BOLD).text_sm().text_color(p.text).child(PRODUCT_NAME.to_string()))
                .child(div().text_sm().text_color(p.text_dim)
                    .child(format!("Version {}", env!("CARGO_PKG_VERSION"))))));
    // Release channel card: label left, compact dropdown (130px) right.
    let mut trigger = div().relative().flex().items_center().flex_shrink_0().gap_2().px_3().py_2().w(px(130.0)).min_w(px(130.0)).rounded(px(6.0)).cursor_pointer().bg(p.hover).border_1().border_color(p.border)
        .child(div().flex_1().min_w(px(0.0)).text_sm().text_color(p.text).child(match settings.channel { ReleaseChannel::Stable => "Stable", ReleaseChannel::PreRelease => "Pre-release" }.to_string()))
        .child(div().flex_shrink_0().text_sm().text_color(p.text_dim).child("▾"));
    trigger.interactivity().element_id = Some("about-channel".into());
    {
        let state = state.clone();
        let this = this.clone();
        trigger.interactivity().on_click(move |_, _, cx| {
            state.lock().unwrap().channel_open = !state.lock().unwrap().channel_open;
            if let Some(entity) = this.upgrade() { entity.update(cx, |_, cx| cx.notify()); }
        });
    }
    if channel_open {
        let mut options = Vec::new();
        for (label, channel) in [("Stable", ReleaseChannel::Stable), ("Pre-release", ReleaseChannel::PreRelease)] {
            let state = state.clone();
            let this = this.clone();
            let selected = settings.channel == channel;
            let mut row = div().px_3().py_2().flex_shrink_0().rounded(px(6.0)).cursor_pointer()
                .bg(if selected { p.accent_fill } else { p.hover }).border_1().border_color(if selected { p.accent } else { p.border })
                .child(div().text_sm().text_color(p.text).child(label.to_string()));
            row.interactivity().element_id = Some(format!("about-channel-{}", label.to_lowercase()).into());
            // Absorb the press so it does not reach the outside-click
            // blocker; the option's on_click (mouseup) then commits.
            row.interactivity().on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
            });
            row.interactivity().on_click(move |_, _, cx| {
                let mut guard = state.lock().unwrap();
                guard.set_channel(channel);
                guard.channel_open = false;
                if let Some(entity) = this.upgrade() { entity.update(cx, |_, cx| cx.notify()); }
            });
            options.push(row);
        }
        trigger = trigger.child(channel_popup(p, options));
    }
    let dd = trigger;
    let mut card = div().flex().flex_col().flex_shrink_0().gap_2().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
        .child(div().flex().items_center().flex_shrink_0().gap_3()
            .child(div().flex_1().min_w(px(0.0)).flex_shrink_1().text_sm().text_color(p.text).child("Release channel"))
            .child(dd));
    // Manual check button, compact and left-aligned.
    {
        let state = state.clone();
        let mut check_btn = div().flex().items_center().w(px(168.0)).h(px(32.0)).px_3().flex_shrink_0().rounded(px(6.0)).cursor_pointer().bg(p.hover).border_1().border_color(p.border)
            .child(div().text_sm().text_color(p.text).child("Check for updates"));
        check_btn.interactivity().element_id = Some("about-check".into());
        let this_clone = this.clone();
        check_btn.interactivity().on_click(move |_, _, cx| {
            check_now(&state);
            if let Some(entity) = this_clone.upgrade() { entity.update(cx, |_, cx| cx.notify()); }
        });
        card = card.child(div().flex().flex_shrink_0().min_w(px(0.0)).child(check_btn));
    }
    // Daily check: a checkbox (not a switch), like the original.
    {
        let state = state.clone();
        let this = this.clone();
        let checked = settings.check_daily;
        let mut row = div().flex().items_center().flex_shrink_0().gap_2().cursor_pointer()
            .child(div().size(px(16.0)).flex_shrink_0().rounded(px(4.0)).border_1().border_color(if checked { p.accent } else { p.border }).bg(if checked { p.accent_fill } else { p.hover })
                .child(div().flex().items_center().justify_center().size_full().child(div().text_sm().text_color(p.text).child(if checked { "✓" } else { "" }))))
            .child(div().text_sm().text_color(p.text).child("Check GitHub daily"));
        row.interactivity().element_id = Some("about-daily".into());
        row.interactivity().on_click(move |_, _, cx| {
            let mut guard = state.lock().unwrap();
            let enabled = !guard.settings.check_daily;
            guard.set_daily(enabled);
            if let Some(entity) = this.upgrade() { entity.update(cx, |_, cx| cx.notify()); }
        });
        card = card.child(row);
    }
    let status = state.lock().unwrap().status_text();
    if !status.is_empty() {
        card = card.child(div().text_sm().text_color(if error.is_some() { p.danger } else { p.text_dim }).child(status));
    }
    if let Some(release) = &available {
        if let Some(url) = safe_link(&release.url) {
            let owned = url.to_string();
            let mut view = div().flex().items_center().w(px(132.0)).h(px(32.0)).px_3().flex_shrink_0().rounded(px(6.0)).cursor_pointer().bg(p.hover).border_1().border_color(p.border)
                .child(div().text_sm().text_color(p.link).child("View release"));
            view.interactivity().element_id = Some("about-view-release".into());
            view.interactivity().on_click(move |_, _, cx| cx.open_url(&owned));
            // View release + Dismiss in one horizontal row (original ReleaseActions).
            let dismiss = state_row(state.clone(), this.clone(), "about-dismiss".into(), "Dismiss".into(), false, p, move |s| {
                s.dismiss();
            });
            card = card.child(div().flex().flex_shrink_0().min_w(px(0.0)).gap_2().child(view).child(dismiss));
        }
        // Dismiss alone when no release URL (state_row is a compact button, not full-width).
        if available.is_some() && safe_link(available.as_ref().unwrap().url.as_str()).is_none() {
            card = card.child(div().flex().flex_shrink_0().min_w(px(0.0)).child(state_row(state.clone(), this.clone(), "about-dismiss".into(), "Dismiss".into(), false, p, move |s| {
                s.dismiss();
            })));
        }
    }
    col = col.child(card);
    col = col.child(div().flex().flex_col().flex_shrink_0().gap_2().px_3().py_2().rounded(px(8.0)).border_1().border_color(p.border).bg(chrome_bg(p))
        .child(div().font_weight(FontWeight::BOLD).text_sm().text_color(p.text).child("Authors"))
        .child(div().text_sm().text_color(p.text_dim).child(AUTHORS.to_string())));
    col = col.child(div().font_weight(FontWeight::BOLD).text_sm().text_color(p.text).child("Project and support"));
    for (label, url) in [
        ("GitHub repository", REPO_URL),
        ("Report an issue", ISSUES_URL),
    ] {
        if let Some(row) = link_row(label, url, p) {
            col = col.child(row);
        }
    }
    col = col.child(div().font_weight(FontWeight::BOLD).text_sm().text_color(p.text).child("Licenses"));
    for (label, url) in [
        ("MIT license", LICENSE_URL),
        ("Third-party licenses", THIRD_PARTY_URL),
    ] {
        if let Some(row) = link_row(label, url, p) {
            col = col.child(row);
        }
    }
    col
}

#[cfg(test)]
mod tests {
    use std::prelude::v1::test;
    use super::*;
    use std::sync::Arc;

    fn release(tag: &str) -> Release {
        Release { tag: tag.into(), url: format!("https://github.com/IKitKatt/clip-chopper-rs/releases/tag/{tag}") }
    }

    fn wait_until<F: Fn(&AboutState) -> bool>(state: &Arc<Mutex<AboutState>>, pred: F) {
        for _ in 0..200 {
            if pred(&state.lock().unwrap()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("condition not met within 2s");
    }

    #[test]
    fn about_default_has_no_notification_or_status() {
        let s = AboutState::default();
        assert_eq!(s.settings, UpdateSettings::default());
        assert!(!s.checking && !s.checked && s.available.is_none() && s.error.is_none());
        assert_eq!(s.notification_text(), None);
        assert_eq!(s.status_text(), "");
        assert_eq!(s.channel_label(), "Stable");
    }

    #[test]
    fn about_popup_bg_is_opaque() {
        // `channel_popup` uses opaque_panel (not translucent chrome_bg),
        // so the page behind does not show through the floating list.
        for theme in [crate::domain::LaunchTheme::Light, crate::domain::LaunchTheme::Dark] {
            let bg = crate::app::opaque_panel(crate::app::palette(theme));
            assert_eq!(bg.a, 1.0);
            assert_eq!(bg.r, crate::app::palette(theme).panel.r);
            assert_eq!(bg.g, crate::app::palette(theme).panel.g);
            assert_eq!(bg.b, crate::app::palette(theme).panel.b);
        }
    }

    #[test]
    fn about_channel_dropdown_closed_by_default() {
        assert!(!AboutState::default().channel_open);
    }

    #[test]
    fn about_safe_links_only_https_github() {
        assert_eq!(safe_link(REPO_URL), Some(REPO_URL));
        assert_eq!(safe_link(LICENSE_URL), Some(LICENSE_URL));
        assert_eq!(safe_link("http://github.com/x"), None);
        assert_eq!(safe_link("https://evil.example/x"), None);
        assert_eq!(safe_link("https://github.com/user@evil"), None);
        assert_eq!(safe_link("https://github.com/a b"), None);
    }

    #[test]
    fn about_daily_start_requires_daily_and_due() {
        let state = Arc::new(Mutex::new(AboutState::default()));
        // check_daily off by default: no thread started.
        assert!(!start_daily_with(&state, 1000, |_| Ok(Some(release("v9.9.9"))), |_| Ok(()) ));
        assert!(!state.lock().unwrap().checking);
        // Enable daily in memory.
        state.lock().unwrap().settings.check_daily = true;
        assert!(start_daily_with(&state, 1000, |_| Ok(Some(release("v9.9.9"))), |_| Ok(()) ));
        wait_until(&state, |s| !s.checking && s.available.is_some());
        assert_eq!(state.lock().unwrap().notification_text(), Some("Version v9.9.9 is available.".into()));
        // Second attempt within a day is not due.
        assert!(!start_daily_with(&state, 1000 + 3600, |_| Ok(None), |_| Ok(()) ));
        // After 24h it is due again.
        state.lock().unwrap().available = None;
        assert!(start_daily_with(&state, 1000 + 86_400, |_| Ok(None), |_| Ok(()) ));
        wait_until(&state, |s| !s.checking && s.checked && s.available.is_none());
        assert_eq!(state.lock().unwrap().status_text(), "You have the latest version in this channel.");
    }

    #[test]
    fn about_manual_check_ignores_due_and_classifies_errors() {
        let state = Arc::new(Mutex::new(AboutState::default()));
        assert!(check_now_with(&state, |_| Err("update check request failed (curl exit 6)".into())));
        wait_until(&state, |s| !s.checking && s.error.is_some());
        assert_eq!(state.lock().unwrap().error, Some(UpdateErrorKind::Offline));
        assert_eq!(state.lock().unwrap().status_text(), "Could not reach GitHub. Try again later.");
        assert!(check_now_with(&state, |_| Err("invalid release list: bad json".into())));
        wait_until(&state, |s| !s.checking && s.error == Some(UpdateErrorKind::InvalidRelease));
        assert!(check_now_with(&state, |_| Err("current version 2.3 is not a valid version".into())));
        wait_until(&state, |s| !s.checking && s.error == Some(UpdateErrorKind::UnknownVersion));
        assert!(check_now_with(&state, |_| Ok(None)));
        wait_until(&state, |s| !s.checking && s.error.is_none() && s.checked);
        assert_eq!(state.lock().unwrap().status_text(), "You have the latest version in this channel.");
    }

    #[test]
    fn about_poll_shows_notification_and_dismiss_clears_it() {
        let state = Arc::new(Mutex::new(AboutState::default()));
        assert!(!poll_about(&state, 1000)); // no check_daily: no notification, no start
        state.lock().unwrap().available = Some(release("v2.4.0"));
        assert!(poll_about(&state, 1000));
        state.lock().unwrap().dismiss();
        assert_eq!(state.lock().unwrap().notification_text(), None);
        assert_eq!(state.lock().unwrap().status_text(), "");
        assert!(!poll_about(&state, 1000));
    }

    #[test]
    fn about_manual_check_shows_already_notified_release() {
        let state = Arc::new(Mutex::new(AboutState::default()));
        {
            let mut guard = state.lock().unwrap();
            guard.check_state = guard.check_state.clone().mark_shown("v2.4.0", ReleaseChannel::Stable);
        }
        assert!(check_now_with(&state, |_| Ok(Some(release("v2.4.0")))));
        wait_until(&state, |s| !s.checking && s.available.is_some());
        assert_eq!(state.lock().unwrap().notification_text(), Some("Version v2.4.0 is available.".into()));
    }

    #[test]
    fn about_daily_check_marks_shown() {
        let state = Arc::new(Mutex::new(AboutState::default()));
        state.lock().unwrap().settings.check_daily = true;
        assert!(start_daily_with(&state, 1000, |_| Ok(Some(release("v2.4.0"))), |_| Ok(()) ));
        wait_until(&state, |s| !s.checking && s.available.is_some());
        assert_eq!(state.lock().unwrap().check_state.notified_stable.as_deref(), Some("v2.4.0"));
        state.lock().unwrap().available = None;
        assert!(start_daily_with(&state, 1000 + 86_400, |_| Ok(Some(release("v2.4.0"))), |_| Ok(()) ));
        wait_until(&state, |s| !s.checking && s.checked && s.available.is_none());
    }

    #[test]
    fn about_production_daily_starts_exactly_once_with_fake_persistence() {
        // Exact production flow: one due check, one attempt persistence,
        // one fetch. Shown persistence is deferred to poll (UI thread).
        let state = Arc::new(Mutex::new(AboutState::default()));
        state.lock().unwrap().settings.check_daily = true;
        let persist_calls = Arc::new(Mutex::new(Vec::<Option<i64>>::new()));
        let check_calls = Arc::new(Mutex::new(0u32));
        let pc = persist_calls.clone();
        let cc = check_calls.clone();
        assert!(start_daily_with(&state, 1000, move |_| { *cc.lock().unwrap() += 1; Ok(Some(release("v2.4.0"))) }, move |s| { pc.lock().unwrap().push(s.last_attempt); Ok(()) }));
        wait_until(&state, |s| !s.checking && s.available.is_some());
        assert_eq!(*check_calls.lock().unwrap(), 1);
        assert_eq!(*persist_calls.lock().unwrap(), vec![Some(1000)]);
        assert!(state.lock().unwrap().shown_pending);
        assert_eq!(state.lock().unwrap().check_state.notified_stable.as_deref(), Some("v2.4.0"));
        // Second call within a day: no persistence, no fetch.
        assert!(!start_daily_with(&state, 1000 + 3600, |_| Ok(Some(release("v2.4.0"))), |_| Ok(())));
        assert_eq!(*check_calls.lock().unwrap(), 1);
        assert_eq!(*persist_calls.lock().unwrap(), vec![Some(1000)]);
        // Poll persists the shown release exactly once, on the UI thread.
        let shown_calls = Arc::new(Mutex::new(0u32));
        let sc = shown_calls.clone();
        assert!(poll_about_with(&state, 1000 + 3600, |_| Ok(None), |_| Ok(()), move |s| { *sc.lock().unwrap() += 1; assert_eq!(s.notified_stable.as_deref(), Some("v2.4.0")); Ok(()) }));
        assert_eq!(*shown_calls.lock().unwrap(), 1);
        assert!(!state.lock().unwrap().shown_pending);
    }

    #[test]
    fn about_daily_persist_failure_never_starts_check() {
        let state = Arc::new(Mutex::new(AboutState::default()));
        state.lock().unwrap().settings.check_daily = true;
        let calls = Arc::new(Mutex::new(0u32));
        let c = calls.clone();
        assert!(!start_daily_with(&state, 1000, move |_| { *c.lock().unwrap() += 1; Ok(Some(release("v2.4.0"))) }, |_| Err("fake persist failed".into())));
        assert_eq!(*calls.lock().unwrap(), 0);
        assert!(!state.lock().unwrap().checking);
        assert_eq!(state.lock().unwrap().error, Some(UpdateErrorKind::Storage));
    }

    #[test]
    fn about_reset_preserves_old_generation() {
        // Old generation 5 -> reset must become 6, not default+1=1, so a
        // stale check with generation 5 (or a newer check with 6) is safe.
        let loaded = AboutState::default();
        let reset = reset_preserving_generation(loaded, 5);
        assert_eq!(reset.generation, 6);
        assert!(!reset.shown_pending && reset.available.is_none() && !reset.checking);
        let state = Arc::new(Mutex::new(reset));
        // Stale result (generation 5) discards and must not clear a newer
        // checking flag set under generation 6.
        state.lock().unwrap().checking = true;
        state.lock().unwrap().apply_result(5, true, Ok(Some(release("v9.9.9"))));
        assert!(state.lock().unwrap().checking); // stale discard must not clear newer checking
        assert!(state.lock().unwrap().available.is_none());
    }

    // Real setters write config, so this test must only run in an isolated
    // subprocess (unique CLIP_CHOPPER_WORKDIR + marker) whose config_path
    // is verified to be inside that dir before any setter runs.
    fn about_set_channel_and_daily_clear_active_check_inner() {
        // An in-flight check must not leave `checking` stuck after a
        // successful setter bumps the generation: its stale result is
        // discarded, so the setters themselves must clear the flag.
        let state = Arc::new(Mutex::new(AboutState::default()));
        let old_generation = state.lock().unwrap().generation;
        {
            let mut guard = state.lock().unwrap();
            guard.checking = true;
            guard.shown_pending = true;
            guard.available = Some(release("v9.9.9"));
        }
        assert!(state.lock().unwrap().set_channel(ReleaseChannel::PreRelease));
        {
            let guard = state.lock().unwrap();
            assert!(!guard.checking && !guard.shown_pending && guard.available.is_none());
            assert_eq!(guard.generation, old_generation + 1);
        }
        // Stale result for the old generation must not resurrect checking.
        state.lock().unwrap().apply_result(old_generation, true, Ok(Some(release("v9.9.9"))));
        assert!(!state.lock().unwrap().checking);
        assert!(state.lock().unwrap().available.is_none());
        // Same for the daily setter.
        {
            let mut guard = state.lock().unwrap();
            guard.checking = true;
            guard.shown_pending = true;
        }
        assert!(state.lock().unwrap().set_daily(true));
        let guard = state.lock().unwrap();
        assert!(!guard.checking && !guard.shown_pending);
        assert_eq!(guard.generation, old_generation + 2);
    }

    #[test]
    fn about_set_channel_and_daily_clear_active_check() {
        const MARKER: &str = "CLIP_CHOPPER_ABOUT_TEST_ISOLATED";
        const FULL_PATH: &str =
            "about::tests::about_set_channel_and_daily_clear_active_check";
        if std::env::var(MARKER).as_deref() == Ok("1") {
            let isolated_dir = std::path::PathBuf::from(
                std::env::var("CLIP_CHOPPER_WORKDIR").expect("isolated workdir"),
            );
            assert_eq!(
                crate::config::config_path().parent(),
                Some(isolated_dir.as_path()),
                "refusing to write outside the isolated workdir"
            );
            about_set_channel_and_daily_clear_active_check_inner();
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "clip-chopper-about-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create isolated workdir");
        let status = std::process::Command::new(std::env::current_exe().expect("test exe"))
            .args(["--exact", FULL_PATH, "--test-threads=1"])
            .env("CLIP_CHOPPER_WORKDIR", &dir)
            .env(MARKER, "1")
            .status()
            .expect("spawn isolated test subprocess");
        assert!(status.success(), "isolated about test failed: {status}");
        assert!(dir.join("config.json").exists(), "isolated config was not written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn about_poll_shown_persist_failure_is_attempted_once() {
        let state = Arc::new(Mutex::new(AboutState::default()));
        {
            let mut guard = state.lock().unwrap();
            guard.check_state = guard.check_state.clone().mark_shown("v2.4.0", ReleaseChannel::Stable);
            guard.shown_pending = true;
        }
        let attempts = Arc::new(Mutex::new(0u32));
        let a = attempts.clone();
        poll_about_with(&state, 1000, |_| Ok(None), |_| Ok(()), move |_| { *a.lock().unwrap() += 1; Err("fake persist failed".into()) });
        assert_eq!(*attempts.lock().unwrap(), 1);
        assert!(!state.lock().unwrap().shown_pending);
        assert_eq!(state.lock().unwrap().error, Some(UpdateErrorKind::Storage));
        // Second poll must not retry the failed disk write every 25ms.
        let a2 = attempts.clone();
        poll_about_with(&state, 1000, |_| Ok(None), |_| Ok(()), move |_| { *a2.lock().unwrap() += 1; Ok(()) });
        assert_eq!(*attempts.lock().unwrap(), 1);
    }

    #[test]
    fn about_already_notified_release_is_suppressed() {
        let state = Arc::new(Mutex::new(AboutState::default()));
        state.lock().unwrap().settings.check_daily = true;
        let mut guard = state.lock().unwrap();
        guard.check_state = guard.check_state.clone().mark_shown("v2.4.0", ReleaseChannel::Stable);
        drop(guard);
        assert!(start_daily_with(&state, 1000, |_| Ok(Some(release("v2.4.0"))), |_| Ok(()) ));
        wait_until(&state, |s| !s.checking && s.checked && s.available.is_none());
        assert_eq!(state.lock().unwrap().status_text(), "You have the latest version in this channel.");
    }
}
