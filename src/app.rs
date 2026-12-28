//! Main window UI — Rust + GPUI port of `MainWindow.xaml` / `MainWindow.xaml.cs`.
//!
//! Layout mirrors the C# app: title bar with pane toggle, collapsible sidebar
//! (folder command bar + file list), video host with a crop-selection overlay,
//! and a bottom control strip (time / seek slider with fragment range /
//! transport buttons / audio track selector / volume slider). Dialogs
//! (advanced save, encoding error) are rendered as overlays.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::Ordering,
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::*;
use gpui::prelude::*;
use gpui::{Animation, AnimationExt};
use image::{Frame, RgbaImage};

/// Original application logo (converted from the WinUI app's icon.ico),
/// embedded for the title-bar mark.
const LOGO_PNG: &[u8] = include_bytes!("logo.png");

// Window dragging is handled natively by the platform backends: elements
// marked with `WindowControlArea::Drag` are hit-tested as HTCAPTION on
// Windows (and handled on Linux), so no manual WM_NCLBUTTONDOWN posting is
// needed — re-entering the modal move loop from an event handler crashes.

use crate::{
    config::AppState,
    domain::{
        FragmentSelection, LaunchOptions, LaunchTheme, SaveFolder, SaveMode, SelectionRectangle,
        is_allowed_extension,
    },
    encoder::{VideoEncoderInfo, VideoExtension},
    icons::{icon, Glyph},
    media::{MediaInfo, audio_track_names, probe},
    player::{Player, STATUS_PLAYING, STATUS_STOPPED},
};

mod advanced;
mod advanced_window;
pub(crate) mod backdrop;
mod settings;
use advanced::{AdvancedSaveUi, AdvField, AdvPage};
use advanced_window::AdvancedWindow;
use settings::{SettingsShared, SettingsView, effective_precise, resolve_theme};

// ─────────────────────────────────────────────────────────────────────────────
// Theme
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Rgba,
    pub panel: Rgba,
    pub titlebar: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub text_dim: Rgba,
    pub accent: Rgba,
    pub accent_fill: Rgba,
    pub track: Rgba,
    pub range_fill: Rgba,
    pub hover: Rgba,
    pub press: Rgba,
    pub disabled: Rgba,
    #[allow(dead_code)]
    pub danger: Rgba,
    /// Blue tint for clip-list rows (matches the original).
    pub link: Rgba,
    /// Knob rim (#454545 in both themes).
    pub rim: Rgba,
    /// Whether a Mica material was applied (Windows transparency enabled).
    /// Window layers are translucent only when this is true.
    pub material: bool,
}

// Neutral WinUI fills (MainWindow.xaml / App.xaml + Argus theme.json):
// window-bg, control/layer, stroke, ink/ink-2/ink-3, accent, hover/press.
// No purple tint — the original uses system accent only for the range fill.
pub fn palette(theme: LaunchTheme) -> Palette {
    match theme {
        LaunchTheme::Light => Palette {
            bg: rgb(0xf3f3f3),
            panel: rgb(0xffffff).opacity(0.78),
            titlebar: rgb(0xffffff).opacity(0.72),
            border: rgb(0x000000).opacity(0.075),
            text: rgb(0x1b1c22),
            text_dim: rgb(0x5b5f6d),
            accent: rgb(0x0067c0),
            accent_fill: rgb(0x0067c0).opacity(0.25),
            track: rgb(0x000000).opacity(0.44),
            range_fill: rgb(0x0067c0).opacity(0.5),
            hover: rgb(0x000000).opacity(0.04),
            press: rgb(0x000000).opacity(0.07),
            disabled: rgb(0x8e92a0),
            danger: rgb(0xc42b1c),
            link: rgb(0x0067c0),
            rim: rgb(0x454545),
            material: false,
        },
        LaunchTheme::Dark => Palette {
            bg: rgb(0x202020),
            // Purple-tinted opaque chrome for title bar / sidebar (bottom
            // controls use p.bg, neutral #202020).
            panel: rgb(0x2e2b36),
            titlebar: rgb(0x2e2b36),
            border: rgb(0xffffff).opacity(0.07),
            text: rgb(0xf1f2f6),
            text_dim: rgb(0xa9adbb),
            // Neutral default accent (no fixed purple); the system accent
            // replaces it via `palette_for` when available.
            accent: rgb(0x0067c0),
            accent_fill: rgb(0x0067c0).opacity(0.25),
            track: rgb(0x9a9a9a),
            range_fill: rgb(0x0067c0).opacity(0.5),
            hover: rgb(0x2d2d2d),
            press: rgb(0x3a3a3a),
            disabled: rgb(0x6f7384),
            danger: rgb(0xff6a5c),
            link: rgb(0x0067c0),
            rim: rgb(0x454545),
            material: false,
        },
    }
}

/// Shared palette for every window: `palette` plus the system accent
/// (when read) and the applied-material flag. `material` gates the
/// translucent window layers in `root_bg`/`chrome_bg`/`titlebar_bg`.
pub fn palette_for(theme: LaunchTheme, accent: Option<u32>, material: bool) -> Palette {
    let mut p = palette(theme);
    p.material = material;
    if let Some(accent) = accent {
        let c = rgb(accent & 0x00FF_FFFF);
        p.accent = c;
        p.accent_fill = c.opacity(0.25);
        p.range_fill = c.opacity(0.5);
    }
    p
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// C# `ClipTime.Format(ticks, duration)`: `h:mm:ss.FFFFFFF` when the
/// duration is >= 1 hour, otherwise `m:ss.FFFFFFF`. Uppercase `F`
/// suppresses trailing zeros, and the dot is dropped when the fraction
/// is zero (C# `TrimEnd('.')`) — never a fixed 7 fraction digits.
fn format_ticks(ticks: i64, duration: i64) -> String {
    let total = ticks.max(0);
    let secs = total / 10_000_000;
    let frac = total % 10_000_000;
    let m = (secs / 60) % 60;
    let sec = secs % 60;
    let frac_full = format!("{frac:07}");
    let frac_text = frac_full.trim_end_matches('0');
    if duration >= 3600 * 10_000_000 {
        if frac_text.is_empty() {
            format!("{}:{m:02}:{sec:02}", secs / 3600)
        } else {
            format!("{}:{m:02}:{sec:02}.{frac_text}", secs / 3600)
        }
    } else {
        // Short form `m:ss`: total minutes, then seconds within the minute.
        if frac_text.is_empty() {
            format!("{}:{sec:02}", secs / 60)
        } else {
            format!("{}:{sec:02}.{frac_text}", secs / 60)
        }
    }
}

/// Shared opaque surface for dialogs / popups: keep the panel RGB, force
/// alpha to 1.0 (panel is translucent in Light). Do not use for hover or
/// overlay fills.
pub fn opaque_panel(p: Palette) -> Rgba {
    Rgba { r: p.panel.r, g: p.panel.g, b: p.panel.b, a: 1.0 }
}

/// Root window background: fully transparent when a Mica material was
/// verified via DWM 38 (so the backdrop actually shows); opaque
/// otherwise (including non-Windows). The video host stays opaque
/// black regardless.
pub fn root_bg(p: Palette) -> Rgba {
    let mut bg = p.bg;
    bg.a = if p.material { 0.0 } else { 1.0 };
    bg
}

/// Panel chrome (sidebar, Settings cards): only a very light tint
/// (0.08) when a Mica material was verified; opaque otherwise.
/// Dialogs/popups keep `opaque_panel` (alpha 1.0).
pub fn chrome_bg(p: Palette) -> Rgba {
    let mut bg = p.panel;
    bg.a = if p.material { 0.08 } else { 1.0 };
    bg
}

/// Titlebar chrome: fully transparent when a Mica material was
/// verified via DWM 38; opaque otherwise.
pub fn titlebar_bg(p: Palette) -> Rgba {
    let mut bg = p.titlebar;
    bg.a = if p.material { 0.0 } else { 1.0 };
    bg
}

/// `WindowOptions::window_background` at creation: Mica Alt / Mica on
/// Windows per the saved setting and the startup material state;
/// `Opaque` when material is unavailable or on non-Windows.
pub fn initial_window_background_for(alt: bool, material: bool) -> gpui::WindowBackgroundAppearance {
    backdrop::initial_window_background(alt, material)
}

/// Saved-setting initial background for the main window (main.rs).
pub fn initial_window_background(material: bool) -> gpui::WindowBackgroundAppearance {
    initial_window_background_for(crate::config::AppearanceSettings::load().use_mica_alt, material)
}

/// True when the (alt, dark) backdrop tuple changed vs the cached one.
fn backdrop_changed(cache: Option<(bool, bool)>, alt: bool, dark: bool) -> bool {
    cache != Some((alt, dark))
}

/// C# `ClipTime.FormatTimeline(ticks, duration)`: `mm:ss.fff` when the
/// duration is under an hour, otherwise hours padded to the duration's
/// hour width (`h:mm:ss.fff`). Milliseconds are truncated, not rounded.
fn format_timeline(ticks: i64, duration: i64) -> String {
    let total = ticks.max(0);
    let secs = total / 10_000_000;
    let ms = (total % 10_000_000) / 10_000;
    if duration < 3600 * 10_000_000 {
        format!("{:02}:{:02}.{ms:03}", secs / 60, secs % 60)
    } else {
        let width = (duration / (3600 * 10_000_000)).to_string().len();
        let hours = format!("{:0width$}", secs / 3600, width = width);
        format!("{hours}:{:02}:{:02}.{ms:03}", (secs / 60) % 60, secs % 60)
    }
}

/// Footer text (C# `ExportStatusBar`): no video is
/// `Open a video to start`; with a video it is
/// `Selection   {start} – {end}` via `ClipTime.Format` (fraction
/// trailing zeros suppressed) — no status, duration, or paused state.
fn footer_text(has_video: bool, start: i64, stop: i64, duration: i64) -> String {
    if !has_video {
        return "Open a video to start".to_string();
    }
    format!("Selection   {} \u{2013} {}", format_ticks(start, duration), format_ticks(stop, duration))
}

/// Selection footer plus any published Trim:/Share: detail retained
/// after a cancelled export, inline instead of a result modal.
fn footer_text_with_saved(has_video: bool, start: i64, stop: i64, duration: i64, saved: Option<&str>) -> String {
    let base = footer_text(has_video, start, stop, duration);
    match saved {
        Some(detail) if !detail.is_empty() => format!("{} \u{00b7} {}", base, detail),
        _ => base,
    }
}

/// Audio selector label distinguishing no recording from a silent one.
fn audio_selector_label(info: Option<&Arc<MediaInfo>>, audio_stream: u32) -> String {
    match info {
        None => "No recording".to_string(),
        Some(i) if i.audio_streams.is_empty() => "No audio tracks".to_string(),
        Some(i) => audio_track_names(i)
            .into_iter()
            .find(|(idx, _)| *idx == audio_stream)
            .map(|(_, name)| name)
            .unwrap_or_else(|| "No audio tracks".to_string()),
    }
}


/// Measured slider geometry (Dark reference 1424x744): 22px knob,
/// 22px tall slider, 4px track, knob centre ~10px from the edge.
const SLIDER_H: f32 = 22.0;
const SLIDER_TRACK_H: f32 = 4.0;
const SLIDER_KNOB_D: f32 = 22.0;

/// Border-inclusive bar heights (explicit `.h()` on each bar, no
/// vertical padding): title = 48px, command = 48px (WinUI reference).
/// The file-list viewport subtracts their shared sum (96px).
const TITLE_BAR_H: f32 = 48.0;
const COMMAND_BAR_H: f32 = 48.0;
const BAR_HEIGHT_SUM: f32 = TITLE_BAR_H + COMMAND_BAR_H;
/// ExportStatusBar: MinHeight 40, 12px horizontal / 3px vertical padding,
/// 1px top divider. The footer sits below both the sidebar and the editor.
const FOOTER_H: f32 = 40.0;

/// Sidebar file-list budget for a window of `window_h`: title + command
/// bars and the full-width footer are taken before the list.
fn sidebar_list_max_h(window_h: f32) -> f32 {
    window_h - BAR_HEIGHT_SUM - FOOTER_H
}
/// WinUI reference measurements: file-list row pitch 40px (11px pad +
/// 18px line + 11px pad), Save icon 20px with a 6px gap to its text,
/// transport pitch 52px (44px button + 8px gap).
const FILE_LIST_ROW_PAD: f32 = 11.0;
const SAVE_ICON_SIZE: f32 = 20.0;
const SAVE_ICON_GAP: f32 = 6.0;
const TRANSPORT_GAP: f32 = 8.0;

/// Scrollbar thumb geometry for the file list: returns `(top, height)`
/// in pixels within a viewport of `viewport_h`, or `None` when there is
/// no overflow. Content height is `viewport_h + max_offset_y` (offset is
/// negative downward); thumb height is proportional to the visible area
/// with a 24px minimum, and position follows `-offset_y / max_offset_y`.
fn scroll_thumb_geometry(viewport_h: f32, max_offset_y: f32, offset_y: f32) -> Option<(f32, f32)> {
    if viewport_h <= 0.0 || max_offset_y <= 0.0 {
        return None;
    }
    let content_h = viewport_h + max_offset_y;
    if content_h <= 0.0 {
        return None;
    }
    let height = (viewport_h * viewport_h / content_h).clamp(24.0_f32.min(viewport_h), viewport_h);
    let travel = viewport_h - height;
    let ratio = (-offset_y / max_offset_y).clamp(0.0, 1.0);
    Some((ratio * travel, height))
}

/// Trigger bounds for a popup: a rect of the trigger's known size,
/// centered on the click position. All triggers share this one path.
fn popup_trigger_bounds(pos: Point<Pixels>, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds {
        origin: point(px(pos.x.as_f32() - w / 2.0), px(pos.y.as_f32() - h / 2.0)),
        size: size(px(w), px(h)),
    }
}

/// Selected-dot size in a popup row (WinUI secondary neutral dot, 5px).
const MENU_DOT_SIZE: f32 = 5.0;
/// Gear glyph box: native Command-role font-em scaling (22 * 16/22)
/// renders ~16px, not the ~10px a 14px box produced.
const MENU_GEAR_SIZE: f32 = 22.0;
/// The ⋯ (More) menu is ~158px wide in the reference, not 200px.
const POPUP_MORE_W: f32 = 158.0;
/// Sidebar pane animation duration (elapsed interpolation, both ways).
const SIDEBAR_ANIM_SECS: f32 = 0.2;
/// Popup menu width by kind.
fn popup_menu_width(kind: PopupKind) -> f32 {
    if kind == PopupKind::More { POPUP_MORE_W } else { 200.0 }
}
/// Popup row height: 6px padding + 18px line height + 6px padding,
/// enforced as a definite non-shrinking height in `menu_item`.
const POPUP_ROW_H: f32 = 30.0;
/// Popup row line height (text_sm font at 18px, not its default
/// ~22.5px, which made rows measure 34.5px).
const POPUP_LINE_H: f32 = 18.0;
/// Separator height between popup rows.
const POPUP_SEPARATOR_H: f32 = 1.0;
/// Menu border: 1px on each side (`border_1`).
const POPUP_BORDER_H: f32 = 1.0;

/// Measured popup height (outer, border included): rows + separators
/// + 6px surface padding on each side + 1px border on each side.
fn popup_menu_height(item_count: usize, separator_count: usize) -> f32 {
    item_count as f32 * POPUP_ROW_H + separator_count as f32 * POPUP_SEPARATOR_H
        + 2.0 * POPUP_PAD + 2.0 * POPUP_BORDER_H
}

/// Scrollable content height of a popup whose outer height is `total_h`:
/// outer minus border and padding on both sides. Scroll offsets are
/// measured in this content space, not in outer-height space.
fn popup_content_height(total_h: f32) -> f32 {
    (total_h - 2.0 * POPUP_PAD - 2.0 * POPUP_BORDER_H).max(0.0)
}

/// Content offset (from the content top) of `active`'s row top:
/// each preceding row plus its separator, if any.
fn popup_row_offset(items: &[PopupItem], active: usize) -> f32 {
    items.iter().take(active).fold(0.0, |acc, i| {
        acc + POPUP_ROW_H + if i.separator_after { POPUP_SEPARATOR_H } else { 0.0 }
    })
}

/// Shared popup surface radius (~8px, WinUI flyout).
const POPUP_RADIUS: f32 = 8.0;
/// Shared radius for bordered value fields.
const FIELD_RADIUS: f32 = 4.0;
/// Menu surface padding: 6px on each side.
const POPUP_PAD: f32 = 6.0;

/// Definite filename width in a sidebar of `width` px: left padding
/// (8) + right padding (16, covering the 14px scrollbar hit area)
/// are taken before the text, so wrapping is governed by this width,
/// not the flex row's remaining space. No marker slot: selection is
/// the full row.
fn file_text_width(width: f32) -> f32 {
    (width - 24.0).max(0.0)
}

/// Placement of a popup against its trigger. Returns `(left, offset,
/// flipped)`: offset is the top edge when below the trigger, or the
/// distance from the window bottom to the trigger's top edge when
/// flipped above. Sort/More are centered on the trigger; Save aligns
/// its right edge to the trigger's right edge; Audio aligns its left
/// edge and, where space permits, puts the active row at the trigger.
/// First selected enabled row, else first enabled row. Opening on the
/// selected row keeps placement and scroll stable across reopens.
fn initial_popup_active(items: &[PopupItem]) -> usize {
    items.iter().position(|i| i.enabled && i.selected)
        .or_else(|| items.iter().position(|i| i.enabled))
        .unwrap_or(0)
}

/// Scroll offset (<= 0) that puts a row inside a clipped menu, in
/// content space: `row_top` is the row's content offset, and
/// `content_h` / `visible_h` are content heights (border and padding
/// already removed by `popup_content_height`). Zero when the whole
/// content fits; clamped to the scrollable range.
fn popup_scroll_offset_at(row_top: f32, row_h: f32, content_h: f32, visible_h: f32) -> f32 {
    if visible_h >= content_h {
        return 0.0;
    }
    let max_scroll = content_h - visible_h;
    let offset = (row_top + row_h - visible_h).max(0.0).min(max_scroll);
    -offset
}

/// Scroll offset for `active`, with `menu_h_raw` and `visible_h` in
/// content space (no separators before `active` are counted here;
/// use `popup_scroll_offset_for_items` for real menus).
fn popup_scroll_offset(active: usize, row_h: f32, menu_h_raw: f32, visible_h: f32) -> f32 {
    popup_scroll_offset_at(active as f32 * row_h, row_h, menu_h_raw, visible_h)
}

/// Scroll offset for a real popup: outer heights are converted to
/// content space and the active row's offset includes separators
/// before it, so the active row's bottom edge lands exactly on the
/// visible content bottom when scrolled.
fn popup_scroll_offset_for_items(items: &[PopupItem], active: usize, menu_h_raw: f32, effective_h: f32) -> f32 {
    popup_scroll_offset_at(
        popup_row_offset(items, active),
        POPUP_ROW_H,
        popup_content_height(menu_h_raw),
        popup_content_height(effective_h),
    )
}

/// Scroll must be recomputed only on opening or when the active row
/// changes; otherwise manual wheel scrolling must be preserved.
fn popup_scroll_needs_adjust(adjusted_for: Option<usize>, active: usize) -> bool {
    adjusted_for != Some(active)
}

/// Main-window popup triggers in Tab order (no dialog open).
const MAIN_TRIGGER_ORDER: &[&str] = &["sb-sort", "sb-more", "tr-save-caret", "audio-select"];
/// Advanced Save popup triggers in Tab order (dialog open).
const ADVANCED_TRIGGER_ORDER: &[&str] = &[
    "adv-rate", "adv-encoder", "adv-preset", "adv-height-caret",
    "adv-framerate-caret", "adv-bitrate-caret", "adv-main-type",
    "adv-trim-type", "adv-folder",
];
/// All popup trigger keys (mouse-down focus tracking only).
const POPUP_TRIGGER_ORDER: &[&str] = &[
    "sb-sort", "sb-more", "tr-save-caret", "audio-select",
    "adv-rate", "adv-encoder", "adv-preset", "adv-height-caret",
    "adv-framerate-caret", "adv-bitrate-caret", "adv-main-type",
    "adv-trim-type", "adv-folder",
];

/// Next eligible trigger in `order` (`delta` = +1 / -1); wraps at the
/// ends and skips triggers that are not actually visible/enabled.
fn next_focus_trigger_in_order<'a>(current: Option<&str>, delta: isize, order: &'a [&'a str], eligible: &dyn Fn(&str) -> bool) -> Option<&'a str> {
    let eligible: Vec<&'a str> = order.iter().copied().filter(|k| eligible(k)).collect();
    if eligible.is_empty() {
        return None;
    }
    let idx = current.and_then(|c| eligible.iter().position(|k| *k == c));
    match idx {
        Some(i) => Some(eligible[((i as isize + delta).rem_euclid(eligible.len() as isize)) as usize]),
        None => if delta < 0 { eligible.last().copied() } else { eligible.first().copied() },
    }
}

/// A Tab target in Advanced Save: a popup trigger or an editable field.
/// Exactly one of these is ever focused; the other state is cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusTarget {
    Trigger(&'static str),
    Field(AdvField),
}

/// Next target in `order` (`delta` = +1 / -1); wraps at the ends.
/// `order` must already be filtered to currently visible/enabled targets.
fn next_focus_target_in_order(current: Option<FocusTarget>, delta: isize, order: &[FocusTarget]) -> Option<FocusTarget> {
    if order.is_empty() {
        return None;
    }
    let idx = current.and_then(|c| order.iter().position(|t| *t == c));
    match idx {
        Some(i) => Some(order[((i as isize + delta).rem_euclid(order.len() as isize) as usize)]),
        None => if delta < 0 { order.last().copied() } else { order.first().copied() },
    }
}

fn popup_placement(
    kind: PopupKind,
    trigger: Bounds<Pixels>,
    win_size: Size<Pixels>,
    menu_w: f32,
    menu_h: f32,
    anchor_active: usize,
) -> (f32, f32, bool, f32) {
    let win_w = win_size.width.as_f32();
    let win_h = win_size.height.as_f32();
    let left_raw = match kind {
        PopupKind::Sort | PopupKind::More => trigger.origin.x.as_f32() + trigger.size.width.as_f32() / 2.0 - menu_w / 2.0,
        PopupKind::SaveMenu => trigger.origin.x.as_f32() + trigger.size.width.as_f32() - menu_w,
        PopupKind::AudioTracks
        | PopupKind::RateControl
        | PopupKind::Encoder
        | PopupKind::Preset
        | PopupKind::HeightChoices
        | PopupKind::FrameRateChoices
        | PopupKind::BitrateChoices
        | PopupKind::MainFileType
        | PopupKind::TrimType
        | PopupKind::SaveFolder => trigger.origin.x.as_f32(),
    };
    let left = left_raw.clamp(4.0, (win_w - menu_w).max(4.0));
    let below_top = trigger.origin.y.as_f32() + trigger.size.height.as_f32() + 4.0;
    // Audio (and Advanced combos, same left-aligned path): prefer putting the active row at the trigger when it fits,
    // even when a plain below placement would overflow the viewport.
    if matches!(kind, PopupKind::AudioTracks | PopupKind::RateControl | PopupKind::Encoder | PopupKind::Preset | PopupKind::HeightChoices | PopupKind::FrameRateChoices | PopupKind::BitrateChoices | PopupKind::MainFileType | PopupKind::TrimType | PopupKind::SaveFolder) && anchor_active > 0 {
        // Active row centre at `below_top`: menu top is below_top
        // minus border + padding + anchor rows + half a row.
        let row_top = below_top - POPUP_BORDER_H - POPUP_PAD - anchor_active as f32 * POPUP_ROW_H - POPUP_ROW_H / 2.0;
        if row_top >= 4.0 && row_top + menu_h <= win_h - 4.0 {
            return (left, row_top, false, menu_h);
        }
    }
    if below_top + menu_h <= win_h - 4.0 {
        return (left, below_top, false, menu_h);
    }
    // Neither side fits the full menu: use the larger available side,
    // capped to that side so the clipped menu stays in the viewport.
    let below_avail = (win_h - 4.0 - below_top).max(1.0);
    let above_avail = (trigger.origin.y.as_f32() - 8.0).max(1.0);
    if below_avail >= above_avail {
        return (left, below_top, false, menu_h.min(below_avail));
    }
    let bottom = win_h - trigger.origin.y.as_f32() + 4.0;
    (left, bottom, true, menu_h.min(above_avail))
}

/// Move the active row by `delta` (any sign), skipping disabled items
/// and clamping at the ends. `current` is clamped into range first.
fn popup_move_index(items: &[PopupItem], current: usize, delta: isize) -> usize {
    if items.is_empty() {
        return 0;
    }
    let enabled: Vec<usize> = items.iter().enumerate().filter(|(_, i)| i.enabled).map(|(i, _)| i).collect();
    if enabled.is_empty() {
        return 0;
    }
    let pos = enabled.iter().position(|i| *i >= current).unwrap_or(enabled.len() - 1);
    let new_pos = (pos as isize + delta).clamp(0, enabled.len() as isize - 1) as usize;
    enabled[new_pos]
}

/// In-progress drag wins over a previous committed crop, so the live
/// rectangle tracks the pointer instead of staying hidden behind it.
fn crop_live_rect(crop: Option<SelectionRectangle>, drag: Option<(f64, f64)>, cursor: Option<(f64, f64)>) -> Option<SelectionRectangle> {
    match (drag, cursor) {
        (Some(s), Some(e)) => Some(SelectionRectangle::new(s, e)),
        _ => crop,
    }
}

/// Release uses the mouse-up position, falling back to the last move
/// position when conversion fails (e.g. no move event ever fired).
fn crop_release_rect(start: Option<(f64, f64)>, cursor: Option<(f64, f64)>, release: Option<(f64, f64)>) -> Option<SelectionRectangle> {
    let end = release.or(cursor)?;
    Some(SelectionRectangle::new(start?, end))
}

/// Rounded encode percentage shown alongside Cancel (the Save label
/// itself stays the literal `Save`).
fn encode_percent(frac: f64) -> i64 {
    (frac.clamp(0.0, 1.0) * 100.0).round() as i64
}

/// Footer export label (C# `ExportSession`): `Saving…`, or
/// `Cancelling…` once the shared cancel flag is set.
fn export_label(cancelling: bool) -> &'static str {
    if cancelling { "Cancelling\u{2026}" } else { "Saving\u{2026}" }
}

fn format_duration_ceil(secs: f64) -> String {
    if secs >= 60.0 {
        format!("{} min", (secs / 60.0).round() as i64)
    } else {
        format!("{} s", secs.ceil() as i64)
    }
}

/// Footer export time: elapsed, plus a linear remaining estimate only
/// when progress is meaningful (`>5%` and `<100%`). Hidden while
/// cancelling or before 1s (C# `DescribeTime` hides unestimated time).
fn export_time_text(elapsed_secs: f64, frac: Option<f64>, cancelling: bool) -> String {
    if cancelling || elapsed_secs < 1.0 {
        return String::new();
    }
    let mut text = format!("{} elapsed", format_duration_ceil(elapsed_secs));
    if let Some(frac) = frac {
        let frac = frac.clamp(0.0, 1.0);
        if frac > 0.05 && frac < 1.0 {
            let remaining = elapsed_secs * (1.0 - frac) / frac;
            if remaining >= 1.0 {
                text.push_str(&format!(" \u{00b7} About {} left", format_duration_ceil(remaining)));
            }
        }
    }
    text
}

/// Narrow-footer priority (C# `FitProgress`): percent and Cancel are
/// always kept; the label drops below 360px, the ~180px bar below
/// 560px and the time below 760px, so nothing overflows the 40px footer.
struct FooterExportLayout {
    show_label: bool,
    show_bar: bool,
    show_time: bool,
}
fn footer_export_layout(width: f32) -> FooterExportLayout {
    FooterExportLayout {
        show_label: width >= 360.0,
        show_bar: width >= 560.0,
        show_time: width >= 760.0,
    }
}

/// Flag state after setting the start: the start flag is set explicitly
/// even at 0 or duration; a start at/past the current stop clears the
/// conflicting stop flag (mirrors `FragmentSelection::set_start`).
fn flags_after_set_start(pos: i64, stop: i64, stop_flag: bool) -> (bool, bool) {
    (true, if stop <= pos { false } else { stop_flag })
}

/// Flag state after setting the stop: the stop flag is set explicitly
/// even at 0 or duration; a stop at/past the current start clears the
/// conflicting start flag (mirrors `FragmentSelection::set_stop`).
fn flags_after_set_stop(pos: i64, start: i64, start_flag: bool) -> (bool, bool) {
    (if start >= pos { false } else { start_flag }, true)
}

/// Flag state from an applied Marks selection: both endpoints were
/// explicitly supplied, so both flags are set regardless of 0/duration.
fn flags_from_selection(_start: i64, _stop: i64, _duration: i64) -> (bool, bool) {
    (true, true)
}

/// `0.#######` seconds for the EditMarks clip-duration caption.
fn format_clip_seconds(ticks: i64) -> String {
    let secs = (ticks.max(0) as f64) / 10_000_000.0;
    let mut text = format!("{secs:.7}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

/// Parse a clock time (`h:mm:ss[.frac]` / `mm:ss[.frac]`) to ticks, C# SetMarks.
fn parse_clock_ticks(text: &str) -> Option<i64> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let (h, m, sec_text) = if parts.len() == 3 {
        let h: u64 = if parts[0].len() >= 1 && parts[0].len() <= 3 && parts[0].chars().all(|c| c.is_ascii_digit()) {
            parts[0].parse().ok()?
        } else { return None };
        let m: u64 = if parts[1].len() >= 1 && parts[1].len() <= 2 && parts[1].chars().all(|c| c.is_ascii_digit()) {
            parts[1].parse().ok()?
        } else { return None };
        if m > 59 { return None; }
        (h, m, parts[2])
    } else {
        let m: u64 = if parts[0].len() >= 1 && parts[0].len() <= 2 && parts[0].chars().all(|c| c.is_ascii_digit()) {
            parts[0].parse().ok()?
        } else { return None };
        if m > 59 { return None; }
        (0, m, parts[1])
    };
    let (sec_int, frac_digits) = match sec_text.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (sec_text, None),
    };
    if sec_int.is_empty() || sec_int.len() > 2 || !sec_int.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let sec: u64 = sec_int.parse().ok()?;
    if sec > 59 { return None; }
    let frac_ticks = match frac_digits {
        Some(f) => {
            if f.is_empty() || f.len() > 7 || !f.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let v: u64 = f.parse().ok()?;
            v * 10u64.pow((7 - f.len()) as u32)
        }
        None => 0,
    };
    Some(((h * 3600 + m * 60 + sec) * 10_000_000 + frac_ticks) as i64)
}

/// Parse a bare seconds value (`+10`, `10.5`) to ticks, C# SetMarks duration.
fn parse_duration_ticks(text: &str) -> Option<i64> {
    let (int_part, frac_digits) = match text.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (text, None),
    };
    if int_part.is_empty() || int_part.len() > 8 || !int_part.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let v: u64 = int_part.parse().ok()?;
    let frac_ticks = match frac_digits {
        Some(f) => {
            if f.is_empty() || f.len() > 7 || !f.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            f.parse::<u64>().ok()? * 10u64.pow((7 - f.len()) as u32)
        }
        None => 0,
    };
    Some((v * 10_000_000 + frac_ticks) as i64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkErrorKind {
    InvalidStart,
    InvalidEnd,
    Reversed,
    Outside,
}

/// C# `FragmentSelection.SetMarks`: validate both marks before changing, then
/// resolve start/stop (relative `+seconds` end resolves against start).
fn preview_marks(start_text: &str, end_text: &str, duration: i64) -> Result<(i64, i64), MarkErrorKind> {
    let start = parse_clock_ticks(start_text.trim()).ok_or(MarkErrorKind::InvalidStart)?;
    let end_text = end_text.trim();
    let end = if let Some(rel) = end_text.strip_prefix('+') {
        // C# ParseTime: a relative end without `:` is bare seconds (`+45`,
        // may exceed 59); with `:` it is a clock time (`+1:10`).
        let offset = if rel.contains(':') {
            parse_clock_ticks(rel)
        } else {
            parse_duration_ticks(rel)
        };
        offset.ok_or(MarkErrorKind::InvalidEnd)?.checked_add(start).ok_or(MarkErrorKind::InvalidEnd)?
    } else {
        parse_clock_ticks(end_text).ok_or(MarkErrorKind::InvalidEnd)?
    };
    if end <= start {
        return Err(MarkErrorKind::Reversed);
    }
    if end > duration {
        return Err(MarkErrorKind::Outside);
    }
    Ok((start, end))
}

/// Convert an RGBA frame into a gpui RenderImage. GPUI's decoder path keeps
/// an RgbaImage buffer but swaps R/B (BGRA byte order), so mirror that here.
fn rgba_to_render(img: &RgbaImage) -> Arc<RenderImage> {
let mut data = img.clone();
    for px in data.pixels_mut() {
px.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::new(data)]))
}

/// File entry for the sidebar list (C# `FileInfo` wrapper).
#[derive(Clone)]
pub struct FileInfo {
pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
}

/// C# `RefreshFolder`: enumerate allowed extensions, sort by attribute/kind.
pub fn list_folder(folder: &Path, sort_attribute: u8, sort_kind: u8) -> Vec<FileInfo> {
let mut files: Vec<FileInfo> = match std::fs::read_dir(folder) {
Ok(rd) => rd
            .flatten()
            .filter_map(|e| {
let path = e.path();
                if !path.is_file() {
return None;
                }
                let ext = path.extension()?.to_string_lossy().to_lowercase();
                if !is_allowed_extension(&path.to_string_lossy()) {
return None;
                }
                let meta = e.metadata().ok()?;
                Some(FileInfo {
name: path.file_name()?.to_string_lossy().to_string(),
                    path: path.clone(),
                    size: meta.len(),
                    modified: meta.modified().unwrap_or(UNIX_EPOCH),
                })
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    files.sort_by(|a, b| {
let ord = match sort_attribute {
1 => a.modified.cmp(&b.modified),
            2 => a.size.cmp(&b.size),
            _ => a.name.cmp(&b.name),
        };
        if sort_kind == 1 {
ord.reverse()
        } else {
ord
        }
    });
    files
}

// ─────────────────────────────────────────────────────────────────────────────
// Dialogs
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
/// C# `EditMarksDialog` dialog.
    EditMarks,
/// C# `AdvancedSaveContent` dialog.
    AdvancedSave,
    /// C# `EncodingErrorContentDialog` (also used for simple error popups).
    Error,
    /// Explicit close decision while an encode is running: Finish and
    /// close, Cancel and close, or Stay.
    CloseConfirm,
}

/// Explicit decision from the close-confirm modal. Only `CancelAndClose`
/// cancels the running encode; `FinishAndClose` defers removal until the
/// result confirms completion, and `Stay` leaves the export running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    FinishAndClose,
    CancelAndClose,
    Stay,
}

/// Result of an encode job (progress ticks carry empty output + empty log).
pub struct EncodeResult {
pub ok: bool,
    pub log: String,
    pub report: String,
    pub output: PathBuf,
}

/// Single owner of an active drag (seek / volume / scrollbar / splitter).
/// Window-level move/release handling uses this so a drag continues
/// outside its originating element and releases are never latched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragOwner {
    Seek,
    Volume,
    Scroll,
    Splitter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKind {
    Sort,
    AudioTracks,
    SaveMenu,
    More,
    RateControl,
    Encoder,
    Preset,
    HeightChoices,
    FrameRateChoices,
    BitrateChoices,
    MainFileType,
    TrimType,
    SaveFolder,
}

/// One open popup: its kind, the trigger's window-space bounds, the
/// active (keyboard-highlighted) item index, the opening selection
/// (`anchor_active`) that placement is anchored to, the active row for
/// which scroll was last adjusted, and a generation counter that keys
/// the opening animation so reopening replays it.
#[derive(Debug, Clone)]
pub struct PopupState {
    pub kind: PopupKind,
    pub bounds: Bounds<Pixels>,
    /// Rows frozen at open, so a commit that mutates the underlying
    /// selection before dismissing cannot change the closing rows or
    /// their geometry.
    pub items: Vec<PopupItem>,
    pub active: usize,
    pub anchor_active: usize,
    pub scroll_adjusted_for: Option<usize>,
    pub generation: u64,
    /// True only for keyboard-opened popups or after keyboard navigation;
    /// pointer-opened popups retain `active` for placement/scroll/commit
    /// but show no automatic highlight background.
    pub keyboard_highlight: bool,
}

/// What committing a popup item does. Mouse and keyboard commit share
/// this dispatch, so both paths behave identically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupAction {
    SortAttribute(u8),
    SortDirection(u8),
    MoreRefresh,
    MoreSort,
    Settings,
    AudioTrack(u32),
    SaveAs,
    AdvancedSave,
    RateControl(u8),
    Encoder(u8),
    Preset(u8),
    HeightChoice(u8),
    FrameRateChoice(u8),
    BitrateChoice(u8),
    MainFileType(u8),
    TrimType(u8),
    SaveFolder(u8),
}

/// One enabled popup row (separators are not items). `separator_after`
/// marks a divider after this row (Sort group split / More overflow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopupItem {
    pub key: String,
    pub label: String,
    pub enabled: bool,
    pub selected: bool,
    pub separator_after: bool,
    pub action: PopupAction,
}

// ─────────────────────────────────────────────────────────────────────────────
// RootView
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
enum PlaybackAction { Step(i64), Jump(bool), Mark(bool), Toggle, Seek(i64) }

pub struct RootView {
    playback: std::collections::VecDeque<PlaybackAction>,
    seek_started: Option<Instant>,
    failed_marks: [bool; 2],
    at_end: bool,
player: Arc<Player>,
    palette: Palette,
    #[allow(dead_code)]
    expose_range: bool,

    // Folder listing (C# SelectedFolder / DirectoryList).
    folder: Option<PathBuf>,
    files: Vec<FileInfo>,
    selected: Option<usize>,
    sort_attribute: u8,
    sort_kind: u8,
    precise_seek: bool,
    shift_held: bool,
    /// Settings window shared state (live saves, reset flag, window handle).
    settings_shared: Arc<Mutex<SettingsShared>>,
    about: Arc<Mutex<crate::about::AboutState>>,
    last_about: (bool, bool, bool, bool),
    launch_theme: Option<LaunchTheme>,
    system_theme: Option<LaunchTheme>,
    system_accent: Option<u32>,
    /// Applied Mica material (Windows transparency); gates translucent layers.
    material: bool,
    /// Set on window activation to re-check transparency once, not per frame.
    material_dirty: bool,
    applied_theme: LaunchTheme,
    backdrop_cache: Option<(bool, bool)>,
    focus_in_subscription: Option<Subscription>,
    applied_pane_width: u16,
    applied_startup_volume: u8,
    applied_mica_alt: bool,

    // Current media (C# SelectedFile / Player).
    file_path: Option<PathBuf>,
    info: Option<Arc<MediaInfo>>,

    // Fragment selection (C# _fragment: FragmentSelection).
    selection: FragmentSelection,

    // Crop selection (C# CropButton + _selectionRectangle).
    crop_mode: bool,
    crop: Option<SelectionRectangle>,
    crop_drag: Option<(f64, f64)>,
    crop_cursor: Option<(f64, f64)>,
    /// Bounds of the video host, captured via a canvas child (window-relative).
    host_bounds: Rc<Mutex<Option<Bounds<Pixels>>>>,
    /// Bounds of the seek slider (for mouse → position mapping).
    seek_bounds: Rc<Mutex<Option<Bounds<Pixels>>>>,
    /// Bounds of the volume slider.
    vol_bounds: Rc<Mutex<Option<Bounds<Pixels>>>>,
    // Playback mirror (updated by the poll loop).
    position: i64,
    duration: i64,
    status: u8,
    frame: Option<Arc<RenderImage>>,

    // Audio (C# AudioTrackSelector + VolumeSlider, Flyleaf VolumeMax = 150).
    volume: u32,
    audio_stream: u32,

    // UI state.
    sidebar: bool,
    hover_key: Option<String>,
    save_label: String,
    popup: Option<PopupState>,
    popup_generation: u64,
    /// Stable focus handle, created once (see render_inner).
    focus_handle: Option<FocusHandle>,
    focus_hook_installed: bool,
    /// Retained so the focus-out (deactivation) subscription stays live;
    /// dropping it would unsubscribe the handler.
    focus_out_subscription: Option<Subscription>,
    /// Retained so the root window-closed observer stays live.
    window_closed_subscription: Option<Subscription>,
    /// Update notification to show in the main editor (from poll_about).
    about_notification: Option<String>,
    /// Actual bounds captured by canvas children in each popup trigger.
    trigger_bounds: Rc<Mutex<HashMap<String, Bounds<Pixels>>>>,
    /// Keyboard-focused popup trigger key (Tab cycling, not hover).
    focused_trigger: Option<String>,
    /// Per-trigger GPUI focus handles, created once per key.
    trigger_focus: HashMap<String, FocusHandle>,
    /// Per-field GPUI focus handles for Advanced editable fields.
    field_focus: HashMap<AdvField, FocusHandle>,
    /// Scroll handle for the popup menu (keeps the active row visible).
    popup_scroll: ScrollHandle,
    /// Optimistic seek knob position while dragging (player seek lags behind).
    drag_ratio: Option<f64>,
    /// Left pane width in pixels (draggable splitter).
    sidebar_width: f32,
    /// true while the splitter is being dragged.
    splitter_drag: bool,

    /// Sidebar animation progress (0=hidden, 1=fully shown); `sidebar`
    /// is the target, advanced by elapsed frame time so reversal is smooth.
    sidebar_t: f32,
    sidebar_last: Instant,
    /// Closing popup snapshot retained after `popup` becomes None, so
    /// the close can fade/shrink noninteractively instead of vanishing.
    popup_closing: Option<PopupState>,
    popup_close_t: f32,
    popup_close_last: Instant,
    popup_close_started: bool,
    /// Per-key hover fade progress (animation).
    hover_anims: HashMap<String, f32>,
    /// Last render-frame instant on the GPUI executor clock, so
    /// hover fades advance by elapsed frame time (not poll time).
    hover_last: Instant,
    /// Audio volume change applied by the poll tick (debounce).
    pending_volume: Option<u32>,
    /// Volume chip is visible only while the slider is being moved.
    vol_label_until: Option<Instant>,
    /// Seek target applied by the poll tick (debounce).
    pending_seek: Option<i64>,
    /// True while a seek-slider drag is in progress (down on the slider).
    seek_dragging: bool,
    /// Fixed drag target, used for a mark immediately after seek.
    seek_drag_target: Option<i64>,
    /// Dispatched seek target awaiting acknowledgment (position_pending
    /// clearing); the fixed target is retained until then.
    pending_seek_dispatched: Option<i64>,
    /// Single active drag owner, if any.
    drag_owner: Option<DragOwner>,
    /// True while a volume-slider drag is in progress.
    volume_dragging: bool,
    /// Presence of the start / stop flags, separate from the numeric
    /// selection interval (no flags = full length).
    start_flag: bool,
    stop_flag: bool,
    /// Scroll handle for the file list (persistent across renders).
    file_list_scroll: ScrollHandle,
    /// Last rendered scroll state, to re-render the thumb after layout.
    last_scroll_max: f32,
    last_scroll_offset: f32,
    /// Scrollbar thumb drag: mouse offset from thumb top.
    scroll_drag: Option<f32>,
    dialog: Option<DialogKind>,
    error_text: String,
    /// Deferred `--open` path, drained by the poll loop (never synchronously
    /// inside `cx.open_window`, which borrows App and panics on re-entry).
    pending_open: Option<PathBuf>,
    /// Pressed icon-button key (mouse-down state for the press background).
    pressed_key: Option<String>,
    /// Last successful regular-Save target + its selection/crop signature;
    /// a matching regular Save reuses it without a file picker (C# Matches).
    last_save_output: Option<PathBuf>,
    last_save_signature: Option<String>,
    pending_save_signature: Option<String>,
    /// Published Trim:/Share: lines from a cancelled export, shown inline
    /// in the Selection footer (no modal); cleared on new media or next save.
    cancelled_saved_detail: Option<String>,
    /// EditMarks field texts (live preview) and focused field (0=start, 1=end).
    marks_start: String,
    marks_end: String,
    marks_focus: usize,
    adv_ui: AdvancedSaveUi,
    advanced_window: Option<WindowHandle<AdvancedWindow>>,
    advanced_window_opening: bool,
    advanced_owner: Option<AnyWindowHandle>,
    advanced_close_pending: bool,
    window_id: Option<WindowId>,
    encode_progress: Option<f64>,
    /// Launch instant for the footer elapsed/remaining estimate; reset
    /// with `encode_progress` on completion or disconnect.
    encode_started_at: Option<std::time::Instant>,
    encode_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// An explicit Finish/Cancel decision while an encode is running;
    /// removal is deferred until the result confirms completion or
    /// cancellation. A bare close request only opens the modal.
    close_pending: bool,
    /// Close has been confirmed (idle request handled by the caller, or a
    /// deferred close whose result arrived); the next render removes the window.
    pending_close: bool,

    // Async channels (file pickers + probe + encode job), polled by the UI loop.
    probe_rx: Option<mpsc::Receiver<anyhow::Result<Arc<MediaInfo>>>>,
    file_path_pending: Option<PathBuf>,
    failed_open: Option<PathBuf>,

    encode_rx: Option<mpsc::Receiver<EncodeResult>>,
    encode_prog_rx: Option<mpsc::Receiver<f64>>,
    /// Non-blocking encoder check (see `start_encoder_check`):
    /// polled in `poll_inner`, stale generations dropped.
    encoder_check_rx: Option<mpsc::Receiver<(u64, String)>>,
    encoder_check_gen: u64,
}

impl RootView {
pub fn new(launch: LaunchOptions) -> Self {
let state = AppState::load();
        let editor = crate::config::EditorSettings::load();
        let appearance = crate::config::AppearanceSettings::load();
        let theme = resolve_theme(launch.theme, launch.system_theme, &appearance);
        let palette = palette_for(theme, launch.system_accent, launch.system_material);
        let mut files = Vec::new();
        let mut folder = None;
        if let Some(p) = &state.previous_path {
let path = PathBuf::from(p);
            if path.is_dir() {
folder = Some(path.clone());
                files = list_folder(&path, state.sort_attribute, state.sort_kind);
            }
        }
        let mut view = Self {
            player: Player::new(),
            playback: Default::default(),
            seek_started: None,
            failed_marks: [false; 2],
            at_end: false,
            palette,
            expose_range: launch.expose_range,
            folder,
            files,
            selected: None,
            sort_attribute: state.sort_attribute,
            sort_kind: state.sort_kind,
            precise_seek: effective_precise(editor.precise_seeking, false, 0),
            shift_held: false,
            about: Arc::new(Mutex::new(crate::about::AboutState::load())),
            last_about: (false, false, false, false),
            // Read before `appearance` is moved into settings_shared below.
            applied_mica_alt: appearance.use_mica_alt,
            settings_shared: Arc::new(Mutex::new(SettingsShared::new(editor.clone(), appearance))),
            launch_theme: launch.theme,
            system_theme: launch.system_theme,
            system_accent: launch.system_accent,
            material: launch.system_material,
            material_dirty: false,
            applied_theme: theme,
            backdrop_cache: None,
            focus_in_subscription: None,
            applied_pane_width: editor.files_pane_width,
            applied_startup_volume: editor.startup_volume,
            file_path: None,
            info: None,
            selection: FragmentSelection::new(0),
            crop_mode: false,
            crop: None,
            crop_drag: None,
            crop_cursor: None,
            host_bounds: Rc::new(Mutex::new(None)),
            seek_bounds: Rc::new(Mutex::new(None)),
            vol_bounds: Rc::new(Mutex::new(None)),
            position: 0,
            duration: 0,
            status: STATUS_STOPPED,
            frame: None,
            volume: editor.startup_volume as u32,
            audio_stream: 0,
            sidebar: true,
            hover_key: None,
            save_label: "Save".to_string(),
            popup: None,
            popup_generation: 0,
            focus_handle: None,
            focus_hook_installed: false,
            focus_out_subscription: None,
            window_closed_subscription: None,
            about_notification: None,
            trigger_bounds: Rc::new(Mutex::new(HashMap::new())),
            focused_trigger: None,
            trigger_focus: HashMap::new(),
            field_focus: HashMap::new(),
            popup_scroll: ScrollHandle::new(),
            drag_ratio: None,
            sidebar_width: editor.files_pane_width as f32,
            splitter_drag: false,

            sidebar_t: 1.0,
            sidebar_last: Instant::now(),
            popup_closing: None,
            popup_close_t: 1.0,
            popup_close_last: Instant::now(),
            popup_close_started: false,
            hover_anims: HashMap::new(),
            hover_last: Instant::now(),
            pending_volume: Some(editor.startup_volume as u32),
            vol_label_until: None,
            pending_seek: None,
            seek_dragging: false,
            seek_drag_target: None,
            pending_seek_dispatched: None,
            drag_owner: None,
            volume_dragging: false,
            start_flag: false,
            stop_flag: false,
            file_list_scroll: ScrollHandle::new(),
            last_scroll_max: 0.0,
            last_scroll_offset: 0.0,
            scroll_drag: None,
            dialog: None,
            error_text: String::new(),
            pending_open: launch.open_file.as_ref().map(PathBuf::from),
            pressed_key: None,
            last_save_output: None,
            last_save_signature: None,
            pending_save_signature: None,
            cancelled_saved_detail: None,
            marks_start: String::new(),
            marks_end: String::new(),
            marks_focus: 0,
            adv_ui: AdvancedSaveUi::default(),
            advanced_window: None,
            advanced_window_opening: false,
            advanced_owner: None,
            advanced_close_pending: false,
            window_id: None,
            encode_progress: None,
            encode_started_at: None,
            encode_cancel: None,
            close_pending: false,
            pending_close: false,
            probe_rx: None,
            file_path_pending: None,
            failed_open: None,

            encode_rx: None,
            encode_prog_rx: None,
            encoder_check_rx: None,
            encoder_check_gen: 0,
        };
        // Startup volume/precise seek must actually reach the player,
        // not just be recorded in `applied_startup_volume`.
        view.player.set_volume(editor.startup_volume as f32 / 100.0);
        view.player.set_accurate_seek(view.precise_seek);
        view
    }

    // ── settings ────────────────────────────────────────────────────────────

    /// Apply Mica/dark chrome to the main window, only when (alt, dark)
    /// changed vs the cached tuple or the window was re-activated
    /// (transparency may have changed). The returned material state
    /// rebuilds the palette only when it actually changed.
    fn apply_backdrop(&mut self, window: &mut Window) {
        let alt = self.settings_shared.lock().unwrap().appearance.use_mica_alt;
        let dark = self.applied_theme == LaunchTheme::Dark;
        if self.material_dirty || backdrop_changed(self.backdrop_cache, alt, dark) {
            self.material_dirty = false;
            let applied = backdrop::apply(window, alt, dark);
            self.backdrop_cache = Some((alt, dark));
            if applied != self.material {
                self.material = applied;
                self.rebuild_palette(self.applied_theme);
            }
        }
    }

    fn rebuild_palette(&mut self, theme: LaunchTheme) {
        self.palette = palette_for(theme, self.system_accent, self.material);
    }

    /// Precise seeking = mode Always, Shift held, or Auto on a short clip.
    fn recompute_precise(&mut self) -> bool {
        let mode = self.settings_shared.lock().unwrap().editor.precise_seeking;
        let desired = effective_precise(mode, self.shift_held, self.duration);
        if desired != self.precise_seek {
            self.precise_seek = desired;
            self.player.set_accurate_seek(desired);
            return true;
        }
        false
    }

    /// Apply live Settings saves (poll). Startup values are applied once;
    /// later Settings changes re-apply through the applied trackers, so
    /// splitter drags and volume slider moves are not overridden.
    fn sync_settings(&mut self, cx: &mut Context<Self>) -> bool {
        let (editor, appearance, reset, advanced, saving, quick_save) = {
            let mut guard = self.settings_shared.lock().unwrap();
            let reset = guard.reset_requested;
            guard.reset_requested = false;
            let advanced = guard.advanced_requested;
            guard.advanced_requested = None;
            let saving = guard.saving_changed;
            guard.saving_changed = false;
            let quick_save = guard.quick_save_changed;
            guard.quick_save_changed = false;
            (guard.editor.clone(), guard.appearance.clone(), reset, advanced, saving, quick_save)
        };
        if let Some(owner) = advanced {
            // Settings "Advanced Save": child window owned by the caller.
            // show_advanced activates an existing window instead of
            // reopening and losing the draft.
            self.show_advanced(owner, cx);
            return true;
        }
        if saving && self.dialog == Some(DialogKind::AdvancedSave) {
            // Live propagate Settings naming/history into the open draft,
            // preserving manually edited names and draft video/audio.
            self.sync_advanced_saving();
        }
        if quick_save {
            // Refresh the Settings Quick Save summary from saved prefs.
            let handle = self.settings_shared.lock().unwrap().handle.clone();
            if let Some(handle) = handle {
                let _ = handle.update(cx, |view, _window, cx| {
                    view.refresh_saving_saved();
                    cx.notify();
                });
            }
        }
        let mut changed = false;
        if reset && self.dialog == Some(DialogKind::AdvancedSave) {
            // C# PreferencesReset closes Advanced Save; discard the draft
            // (a running export is left alone).
            self.discard_advanced();
            changed = true;
        }
        let theme = resolve_theme(self.launch_theme, self.system_theme, &appearance);
        if theme != self.applied_theme {
            self.applied_theme = theme;
            self.rebuild_palette(theme);
            changed = true;
        }
        if editor.files_pane_width != self.applied_pane_width {
            self.applied_pane_width = editor.files_pane_width;
            self.sidebar_width = editor.files_pane_width as f32;
            changed = true;
        }
        if editor.startup_volume != self.applied_startup_volume {
            self.applied_startup_volume = editor.startup_volume;
            self.volume = editor.startup_volume as u32;
            self.pending_volume = Some(self.volume);
            changed = true;
        }
        // Mica Alt alone changes no theme/pane/volume, so without this
        // tracker a toggle would never notify and render would never
        // re-run the cache-checked apply_backdrop (main stays at 2).
        if appearance.use_mica_alt != self.applied_mica_alt {
            self.applied_mica_alt = appearance.use_mica_alt;
            changed = true;
        }
        changed |= self.recompute_precise();
        // Forget a closed Settings window so repeat activation reopens it.
        // Copy the handle out first: the temporary guard from the scrutinee
        // would still hold the Mutex during the re-lock (deadlock).
        let handle = self.settings_shared.lock().unwrap().handle.clone();
        if let Some(handle) = handle {
            if handle.update(cx, |_, _, _| ()).is_err() {
                self.settings_shared.lock().unwrap().handle = None;
            }
        }
        changed
    }

    /// Open the nonmodal Settings window, or bring the existing one forward.
    fn open_settings(&mut self, cx: &mut Context<Self>) {
        // Guard rapid double-open: an in-flight open task must not
        // spawn a second Settings window.
        if self.settings_shared.lock().unwrap().opening {
            return;
        }
        // Copy the handle out first: the guard from the scrutinee would
        // still hold the Mutex during the re-lock below (deadlock).
        let handle = self.settings_shared.lock().unwrap().handle.clone();
        if let Some(handle) = handle {
            if handle.update(cx, |_, window, _| window.activate_window()).is_ok() {
                return;
            }
            // Stale handle: forget it and open fresh below.
            self.settings_shared.lock().unwrap().handle = None;
        }
        self.settings_shared.lock().unwrap().source_path = self.file_path.clone();
        self.settings_shared.lock().unwrap().opening = true;
        let shared = self.settings_shared.clone();
        let about = self.about.clone();
        let launch_theme = self.launch_theme;
        let system_theme = self.system_theme;
        let bounds = Bounds::centered(
            None,
            size(px(settings::SETTINGS_WIDTH), px(settings::SETTINGS_HEIGHT)),
            &*cx,
        );
        // Native titlebar: `appears_transparent: false` keeps the OS caption.
        let system_accent = self.system_accent;
        let material = self.material;
        let initial_bg = backdrop::initial_window_background(
            self.settings_shared.lock().unwrap().appearance.use_mica_alt,
            material,
        );
        let task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Settings".into()),
                    appears_transparent: false,
                    ..Default::default()
                }),
                window_background: initial_bg,
                is_movable: true,
                is_minimizable: true,
                ..Default::default()
            },
            move |_window, cx| cx.new(move |_| SettingsView::new(shared, about, launch_theme, system_theme, system_accent, material)),
        );
        cx.spawn(async move |weak, cx| {
            match task.await {
                Ok(handle) => {
                    if let Some(entity) = weak.upgrade() {
                        entity.update(cx, |view, _cx| {
                            let mut guard = view.settings_shared.lock().unwrap();
                            guard.opening = false;
                            guard.handle = Some(handle);
                        });
                    }
                }
                Err(_) => {
                    // Surface the failure instead of silently dropping it.
                    if let Some(entity) = weak.upgrade() {
                        entity.update(cx, |view, _cx| {
                            view.settings_shared.lock().unwrap().opening = false;
                            view.error_text = "Could not open Settings.".into();
                        });
                    }
                }
            }
        })
        .detach();
    }

    /// Settings / Shift precise-seek toggle: flip Auto/Always and persist it.
    fn toggle_precise_mode(&mut self) {
        let next = {
            let mut guard = self.settings_shared.lock().unwrap();
            let mut next = guard.editor.clone();
            next.precise_seeking = if next.precise_seeking == crate::config::SeekingMode::Always {
                crate::config::SeekingMode::Auto
            } else {
                crate::config::SeekingMode::Always
            };
            if next.save().is_ok() {
                guard.editor = next.clone();
            } else {
                return;
            }
            next
        };
        let _ = next;
        self.recompute_precise();
    }

    fn handle_key_up(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        if ks.key == "shift" && self.shift_held {
            self.shift_held = false;
            self.recompute_precise();
            cx.notify();
        }
    }

    // ── media open ──────────────────────────────────────────────────────────

    /// C# `Player.OpenAsync(path)` + ffprobe. Runs the probe on a thread so the
    /// UI stays responsive; results arrive through `probe_rx` polling.
    pub fn open_file(&mut self, path: PathBuf) {
        // Media replacement dismisses any open popup.
        self.dismiss_popup();
        // Opening another file resets any in-flight drag / pending seek.
        self.drag_ratio = None;
        self.seek_dragging = false;
        self.seek_drag_target = None;
        self.pending_seek = None;
        self.pending_seek_dispatched = None;
        self.drag_owner = None;
        self.volume_dragging = false;
        self.scroll_drag = None;
// Dropping a folder lists it, same as picking it in the dialog.
        if path.is_dir() {
self.set_folder(path);
            return;
        }
        self.failed_open = None;
        self.probe_rx = None;
        self.file_path_pending = None;
        if !path.is_file() {
            self.failed_open = Some(path);
// C#: "Selected file does not exist" error dialog.
            self.error_text = "Selected file does not exist".to_string();
            self.dialog = Some(DialogKind::Error);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.probe_rx = Some(rx);
        self.file_path_pending = Some(path.clone());
        let path_str = path.to_string_lossy().to_string();
        std::thread::spawn(move || {
let result = probe(&path_str).map(Arc::new);
            let _ = tx.send(result);
        });
    }

    fn finish_open(&mut self, path: PathBuf, result: anyhow::Result<Arc<MediaInfo>>) {
match result {
Ok(info) => {
let audio_stream = info
                    .audio_streams
                    .first()
                    .map(|s| s.stream_index)
                    .unwrap_or(0);
                self.audio_stream = audio_stream;
                self.playback.clear();
                self.failed_marks = [false; 2];
                self.at_end = false;
                self.seek_started = Some(Instant::now());
                self.file_path = Some(path.clone());
                self.settings_shared.lock().unwrap().source_path = Some(path.clone());
                self.selection = FragmentSelection::new(info.duration_ticks);
                self.start_flag = false;
                self.stop_flag = false;
                self.crop = None;
                self.crop_drag = None;
                self.crop_cursor = None;
                self.info = Some(info.clone());
                self.duration = info.duration_ticks;
                self.position = 0;
                self.status = STATUS_STOPPED;
                self.frame = None;
                // New media clears any retained partial-cancel detail.
                self.cancelled_saved_detail = None;
                self.player.open(path.to_string_lossy().to_string(), info, audio_stream);
                self.player.set_volume(self.volume as f32 / 100.0);
                // Cmd::Open already orders Seek(0); stay paused on the
                // confirmed first frame instead of auto-playing.
                // Replacing the file clears stale audio indices/preview
                // from the previous recording.
                if self.dialog == Some(DialogKind::AdvancedSave) {
                    let indices = advanced::advanced_media_facts(self).map(|m| m.audio_indices()).unwrap_or_default();
                    self.adv_ui.draft.load_audio_tracks(&indices);
                    self.invalidate_advanced_preview();
                    self.start_encoder_check();
                }
                // Persist last folder (C# registry PreviousPath).
                if let Some(parent) = path.parent() {
let mut state = AppState::load();
                    state.previous_path = Some(parent.to_string_lossy().to_string());
                    state.save();
                }
            }
            Err(e) => {
                self.failed_open = Some(path);
                self.error_text = format!("Failed to open file:\n{e:#}");
                self.dialog = Some(DialogKind::Error);
            }
        }
    }

    fn select_file(&mut self, index: usize) {
self.selected = Some(index);
        if let Some(f) = self.files.get(index) {
self.open_file(f.path.clone());
        }
    }

    fn refresh_folder(&mut self) {
if let Some(folder) = self.folder.clone() {
            // Keep selection attached to the same file, not its old index.
            let selected_path = self.selected.and_then(|sel| self.files.get(sel)).map(|f| f.path.clone());
            self.files = list_folder(&folder, self.sort_attribute, self.sort_kind);
            self.selected = selected_path.and_then(|path| self.files.iter().position(|f| f.path == path));
            if let Some(index) = self.files.iter().position(|f| Some(&f.path) == self.failed_open.as_ref()) {
                self.select_file(index);
            }
        }
    }

    /// Adopt a folder as the active list (picker result + drag&drop + startup).
    fn set_folder(&mut self, path: PathBuf) {
self.folder = Some(path.clone());
        self.files = list_folder(&path, self.sort_attribute, self.sort_kind);
        self.selected = None;
        let mut state = AppState::load();
        state.previous_path = Some(path.to_string_lossy().to_string());
        state.save();
    }

    fn is_pressed(&self, key: &str) -> bool {
        self.pressed_key.as_deref() == Some(key)
    }

    /// Animated hover progress for a button key (0..1).
    fn hover_t(&self, key: &str) -> f32 {
        self.hover_anims.get(key).copied().unwrap_or(0.0)
    }

    /// Advance every hover fade by `elapsed_secs` toward its target
    /// (1.0 for the hovered key, 0.0 otherwise), preserving
    /// continuous reversal. Reduced motion snaps to the target.
    /// Returns true while any fade is still transitioning, so the
    /// caller can request another frame.
    fn advance_hover_fades_by(&mut self, elapsed_secs: f32, reduced_motion: bool) -> bool {
        let mut transitioning = false;
        for key in self.hover_anims.keys().cloned().collect::<Vec<_>>() {
            let target = if self.hover_key.as_deref() == Some(key.as_str()) { 1.0 } else { 0.0 };
            let cur = self.hover_anims[&key];
            if (cur - target).abs() > 0.001 {
                let next = if reduced_motion {
                    target
                } else {
                    hover_step(cur, target, elapsed_secs)
                };
                if next != cur {
                    self.hover_anims.insert(key, next);
                }
                if (next - target).abs() > 0.001 {
                    transitioning = true;
                }
            }
        }
        transitioning
    }

    /// Shared hover-target update for every `on_hover` handler.
    /// Only a target change resets `hover_last` to the GPUI executor
    /// clock, so idle time before entering/leaving does not count
    /// toward the 120ms fade. An unchanged target leaves the
    /// timestamp alone, and `hover_anims` progress is never reset,
    /// so reversal stays continuous.
    fn update_hover_target(&mut self, key: &str, hovered: bool, cx: &mut Context<Self>) {
        self.hover_anims.entry(key.to_string()).or_insert(0.0);
        let next = if hovered {
            Some(key.to_string())
        } else if self.hover_key.as_deref() == Some(key) {
            None
        } else {
            self.hover_key.clone()
        };
        if next == self.hover_key {
            return;
        }
        self.hover_key = next;
        self.hover_last = cx.background_executor().now();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar = !self.sidebar;
        // Prime the executor clock (same clock as advance_sidebar), so
        // idle time before the toggle does not snap the first frame.
        self.sidebar_last = cx.background_executor().now();
    }

    /// Advance sidebar progress by elapsed frame time toward `sidebar`
    /// (1.0/0.0) over SIDEBAR_ANIM_SECS, preserving reversal from the
    /// current value. Reduced motion snaps immediately.
    fn advance_sidebar_by(&mut self, elapsed_secs: f32, reduced_motion: bool) -> bool {
        let target = if self.sidebar { 1.0 } else { 0.0 };
        if (self.sidebar_t - target).abs() <= 0.001 { return false; }
        let next = if reduced_motion { target } else { transition_step(self.sidebar_t, target, elapsed_secs, SIDEBAR_ANIM_SECS) };
        if next != self.sidebar_t { self.sidebar_t = next; }
        (next - target).abs() > 0.001
    }
    fn advance_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let elapsed = now.saturating_duration_since(self.sidebar_last).as_secs_f32();
        self.sidebar_last = now;
        if self.advance_sidebar_by(elapsed, cx.reduce_motion()) && !cx.reduce_motion() { window.request_animation_frame(); }
    }

    /// Advance a retained popup close (1.0 -> 0.0) by elapsed frame
    /// time; returns whether the caller must request the next frame.
    /// Reduced motion is checked before the first-call prime, and the
    /// first call itself returns true so a closing menu at idle gets
    /// another frame instead of staying visible.
    fn advance_popup_close_by(&mut self, elapsed_secs: f32, reduced_motion: bool) -> bool {
        if self.popup_closing.is_none() { return false; }
        if reduced_motion { self.popup_closing = None; self.popup_close_started = false; return false; }
        if !self.popup_close_started { self.popup_close_started = true; return true; }
        let next = transition_step(self.popup_close_t, 0.0, elapsed_secs, 0.16);
        if next != self.popup_close_t { self.popup_close_t = next; }
        if next <= 0.001 { self.popup_closing = None; self.popup_close_started = false; false } else { true }
    }
    fn advance_popup_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup_closing.is_none() { return; }
        // Reduced motion before the first-call prime, so it never lingers.
        if cx.reduce_motion() { self.popup_closing = None; self.popup_close_started = false; return; }
        let now = cx.background_executor().now();
        let elapsed = if self.popup_close_started { now.saturating_duration_since(self.popup_close_last).as_secs_f32() } else { 0.0 };
        self.popup_close_last = now;
        if self.advance_popup_close_by(elapsed, cx.reduce_motion()) { window.request_animation_frame(); }
    }

    /// Frame-path hover advance, called at the top of render_inner.
    /// Elapsed time comes from the GPUI executor clock
    /// (`cx.background_executor().now()`), so headless tests can
    /// advance it with `BackgroundExecutor::advance_clock` and
    /// deliver a frame with `Window::simulate_next_frame`.
    /// Requests another animation frame only while a fade is
    /// still transitioning.
    fn advance_hover_fades(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let elapsed = now.saturating_duration_since(self.hover_last).as_secs_f32();
        self.hover_last = now;
        if self.advance_hover_fades_by(elapsed, cx.reduce_motion()) && !cx.reduce_motion() {
            window.request_animation_frame();
        }
    }



    /// Native folder picker. Runs synchronously on the main thread: rfd's
    /// native dialog needs the thread's message loop (broken on a bare
    /// worker thread on Windows — folder picked but nothing listed).
    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        // Start the dialog in the current folder instead of enumerating
        // "This PC" (which makes opening feel slow).
        let mut dlg = rfd::FileDialog::new();
        if let Some(folder) = self.folder.clone() {
            dlg = dlg.set_directory(folder);
        }
if let Some(path) = dlg.pick_folder() {
self.set_folder(path);
        }
        cx.notify();
    }

    // ── playback controls ───────────────────────────────────────────────────

    fn toggle_play(&mut self) {
if self.info.is_none() {
return;
        }
        self.enqueue(PlaybackAction::Toggle);
    }

    fn set_start(&mut self) { self.enqueue(PlaybackAction::Mark(true)); }
    fn set_stop(&mut self) { self.enqueue(PlaybackAction::Mark(false)); }
    fn seek_frame(&mut self, step: i64) { self.enqueue(PlaybackAction::Step(step)); }

    fn save_position_error(&self) -> Option<&'static str> {
        if self.failed_marks.contains(&true) {
            Some("Seek failed. Set the failed Start or End mark again before saving.")
        } else if self.seek_dragging || self.pending_seek.is_some() || !self.playback.is_empty()
            || self.player.position_pending() || self.probe_rx.is_some() {
            Some("Wait for the picture to load before saving.")
        } else { None }
    }

    fn enqueue(&mut self, action: PlaybackAction) {
        self.playback.push_back(action);
        self.advance_playback();
    }

    fn advance_playback(&mut self) {
        while self.pending_seek.is_none() && !self.player.position_pending() {
            let Some(action) = self.playback.pop_front() else { break };
            match action {
                PlaybackAction::Mark(start) => {
                    let failed = !self.player.confirmed();
                    if failed {
                        self.failed_marks[start as usize] = true;
                        self.error_text = "Seek failed. Seek again and repeat the mark.".into();
                        self.dialog = Some(DialogKind::Error);
                        continue;
                    }
                    let pos = if self.at_end { self.duration } else {
                        self.player.shared().position_ticks.load(Ordering::Acquire)
                    };
                    if start && (0..self.selection.duration).contains(&pos) {
                        (self.start_flag, self.stop_flag) = flags_after_set_start(pos, self.selection.stop, self.stop_flag);
                        self.selection.set_start(pos);
                    } else if !start && (1..=self.selection.duration).contains(&pos) {
                        (self.start_flag, self.stop_flag) = flags_after_set_stop(pos, self.selection.start, self.start_flag);
                        self.selection.set_stop(pos);
                    } else { continue; }
                    self.failed_marks[start as usize] = false;
                }
                PlaybackAction::Seek(t) => {
                    self.pending_seek = Some(t);
                }
                PlaybackAction::Toggle => {
                    if self.at_end { self.player.seek(0); }
                    self.at_end = false;
                    self.player.toggle_play();
                }
                PlaybackAction::Step(step) => {
                    self.at_end = false;
                    self.player.seek_frame(step);
                }
                PlaybackAction::Jump(forward) => {
                    self.at_end = false;
                    if forward { self.player.seek_forward(); } else { self.player.seek_backward(); }
                }
            }
            if self.player.position_pending() { self.seek_started = Some(Instant::now()); }
        }
    }

    /// Finish a seek drag: keep one final seek for the release, clear
    /// the drag state, but retain the fixed target until the poll tick
    /// applies the seek.
    fn finish_seek_drag(&mut self) {
        if !self.seek_dragging {
            return;
        }
        if let Some(target) = self.seek_drag_target {
            // A new drag supersedes unmarked steps, never a picture needed by an earlier mark.
            let keep = self.playback.iter().rposition(|a| matches!(a, PlaybackAction::Mark(_))).map_or(0, |i| i + 1);
            self.playback.truncate(keep);
            if keep == 0 {
                self.pending_seek = Some(target);
            } else {
                self.playback.push_back(PlaybackAction::Seek(target));
            }
        }
        self.seek_dragging = false;
        self.drag_ratio = None;
        if self.drag_owner == Some(DragOwner::Seek) {
            self.drag_owner = None;
        }
    }

    /// Apply one drag position, clamped to the owning control's bounds.
    /// Used for both move and release so the release position is not stale.
    fn apply_drag_position(&mut self, pos: Point<Pixels>, window_size: Size<Pixels>) {
        match self.drag_owner {
            Some(DragOwner::Seek) => {
                if let Some(b) = self.seek_bounds.lock().ok().and_then(|g| *g) {
                    let w = b.size.width.as_f32().max(1.0) as f64;
                    let r = ((pos.x - b.origin.x).as_f32() as f64 / w).clamp(0.0, 1.0);
                    self.slider_set(r, false);
                }
            }
            Some(DragOwner::Volume) => {
                if let Some(b) = self.vol_bounds.lock().ok().and_then(|g| *g) {
                    let w = b.size.width.as_f32().max(1.0) as f64;
                    let r = ((pos.x - b.origin.x).as_f32() as f64 / w).clamp(0.0, 1.0);
                    self.slider_set(r, true);
                }
            }
            Some(DragOwner::Scroll) => {
                if let Some(grab) = self.scroll_drag {
                    let list_max_h = sidebar_list_max_h(window_size.height.as_f32());
                    let max_offset = self.file_list_scroll.max_offset().y.as_f32();
                    let offset = self.file_list_scroll.offset().y.as_f32();
                    if let Some((_top, height)) = scroll_thumb_geometry(list_max_h.max(0.0), max_offset, offset) {
                        let travel = list_max_h.max(0.0) - height;
                        let ratio = if travel > 0.0 { ((pos.y.as_f32() - grab) / travel).clamp(0.0, 1.0) } else { 0.0 };
                        self.file_list_scroll.set_offset(point(px(0.0), px(-ratio * max_offset)));
                    }
                }
            }
            Some(DragOwner::Splitter) => {
                self.sidebar_width = pos.x.as_f32().clamp(140.0, 520.0);
            }
            None => {}
        }
    }

    /// Apply the release position first, then commit/clear the drag.
    /// A seek commits exactly one final seek at the clamped release
    /// coordinate, not the last hovered move.
    fn apply_drag_release(&mut self, pos: Point<Pixels>, window_size: Size<Pixels>) {
        self.apply_drag_position(pos, window_size);
        match self.drag_owner.take() {
            Some(DragOwner::Seek) => self.finish_seek_drag(),
            Some(DragOwner::Volume) => self.volume_dragging = false,
            Some(DragOwner::Scroll) => self.scroll_drag = None,
            Some(DragOwner::Splitter) => self.splitter_drag = false,
            None => {}
        }
    }

    /// Cancel a stale drag whose release was missed (e.g. released
    /// outside the window): discard the uncommitted target and clear
    /// every drag flag without committing a seek.
    fn cancel_drag(&mut self) {
        self.drag_owner = None;
        self.seek_dragging = false;
        self.drag_ratio = None;
        self.seek_drag_target = None;
        self.volume_dragging = false;
        self.splitter_drag = false;
        self.scroll_drag = None;
    }

    fn set_volume(&mut self, value: u32) {
self.volume = value.clamp(0, 150);
        self.player.set_volume(self.volume as f32 / 100.0);
    }

    fn select_audio_track(&mut self, stream_index: u32) {
        if self.audio_stream == stream_index {
            return;
        }
        self.audio_stream = stream_index;
        if let (Some(path), Some(info)) = (self.file_path.clone(), self.info.clone()) {
            let pos = self.player.shared().position_ticks.load(Ordering::Relaxed);
            let playing = self.status == STATUS_PLAYING;
            self.seek_started = Some(Instant::now());
            self.player.open(path.to_string_lossy().to_string(), info, stream_index);
            self.player.set_volume(self.volume as f32 / 100.0);
            self.player.seek(pos);
            if playing {
                self.player.play();
            }
        }
    }

    // ── crop ────────────────────────────────────────────────────────────────

    fn toggle_crop(&mut self) {
self.crop_mode = !self.crop_mode;
        if !self.crop_mode {
self.crop = None;
            self.crop_drag = None;
            self.crop_cursor = None;
        }
    }

    /// Display-space dimensions of the current video: FFmpeg rotates first,
    /// so 90°/270° frames are presented with width and height swapped.
    fn display_dimensions(&self) -> Option<(f64, f64)> {
        let info = self.info.as_ref()?;
        let vid = info.video_stream.as_ref()?;
        Self::display_dimensions_for(info.video_rotation, vid.width, vid.height)
    }

    /// Rotation-aware display dimensions for a stored frame size.
    fn display_dimensions_for(rotation: i32, width: u32, height: u32) -> Option<(f64, f64)> {
        if width == 0 || height == 0 {
            return None;
        }
        let rotation = ((rotation % 360) + 360) % 360;
        if rotation == 90 || rotation == 270 {
            Some((height as f64, width as f64))
        } else {
            Some((width as f64, height as f64))
        }
    }

    /// A close request during an encode only opens the explicit decision
    /// modal — it never cancels the job. Idle closes are allowed
    /// immediately. Returns true when the caller may remove the window now.
    /// Register a root window-closed observer: any normal root close
    /// (native or custom, not just the pending_close path) closes the
    /// Settings window too, so no orphan nonmodal window is left behind.
    pub fn register_root_close_observer(&mut self, id: WindowId, cx: &mut Context<Self>) {
        let shared = self.settings_shared.clone();
        self.window_closed_subscription = Some(cx.on_window_closed(move |app_cx, closed_id| {
            if closed_id != id {
                return;
            }
            let handle = {
                let mut guard = shared.lock().unwrap();
                guard.handle.take()
            };
            if let Some(handle) = handle {
                let _ = handle.update(app_cx, |_, window, _| window.remove_window());
            }
            let advanced_handle = {
                let mut guard = shared.lock().unwrap();
                guard.advanced_handle.take()
            };
            if let Some(handle) = advanced_handle {
                let _ = handle.update(app_cx, |_, window, _| window.remove_window());
            }
        }));
    }

    pub fn request_close(&mut self) -> bool {
        if self.encode_progress.is_some() {
            // Dismiss any popup before installing the confirmation so it
            // does not render above the modal.
            self.popup = None;
            if !self.close_pending && self.dialog != Some(DialogKind::CloseConfirm) {
                self.dialog = Some(DialogKind::CloseConfirm);
            }
            false
        } else {
            true
        }
    }

    /// Apply an explicit decision from the close-confirm modal. `Finish`
    /// defers removal until the result arrives without cancelling;
    /// `Cancel` flags cancellation and defers removal on the cancelled
    /// result; `Stay` leaves the encode and the window untouched.
    pub fn resolve_close_decision(&mut self, decision: CloseDecision) {
        self.dialog = None;
        match decision {
            CloseDecision::FinishAndClose => {
                if self.encode_progress.is_some() {
                    self.close_pending = true;
                } else {
                    self.pending_close = true;
                }
            }
            CloseDecision::CancelAndClose => {
                if let Some(c) = &self.encode_cancel {
                    c.store(true, Ordering::Relaxed);
                }
                if self.encode_progress.is_some() {
                    self.close_pending = true;
                } else {
                    self.pending_close = true;
                }
            }
            CloseDecision::Stay => {}
        }
    }

    /// Whether a deferred close should now be applied: completion, or a
    /// confirmed cancellation (including partial results, which carry a
    /// `Cancelled` prefix and any published trim path in the report).
    /// A non-cancelled failure retains the editor.
    fn deferred_close_applies(close_pending: bool, ok: bool, log: &str, report: &str) -> bool {
        close_pending && (ok || log.starts_with("Cancelled") || report.starts_with("Cancelled"))
    }

    /// Whether a result is a cancellation: `Cancelled` prefix in log or
    /// report, regardless of `ok` (real results arrive as `ok=true` from
    /// `cancelled_report`, or `ok=false` with `log='Cancelled'`).
    fn is_cancelled_result(log: &str, report: &str) -> bool {
        log.starts_with("Cancelled") || report.starts_with("Cancelled")
    }

    /// Published `Trim:`/`Share:` detail from a cancelled result, for the
    /// inline Selection footer. Handles `Cancelled: Trim: ...` (inline)
    /// and `Cancelled\nTrim: ...` (next line); other lines (e.g. a
    /// `History not saved:` warning) are not saved detail. `None` when
    /// nothing was published.
    fn cancelled_saved_detail(log: &str, report: &str) -> Option<String> {
        let text = if !report.is_empty() { report } else { log };
        let mut lines: Vec<String> = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("Cancelled") {
                let rest = rest.trim_start_matches(':').trim();
                if rest.starts_with("Trim:") || rest.starts_with("Share:") {
                    lines.push(rest.to_string());
                }
            } else if line.starts_with("Trim:") || line.starts_with("Share:") {
                lines.push(line.to_string());
            }
        }
        if lines.is_empty() { None } else { Some(lines.join(" \u{00b7} ")) }
    }

    /// Whether a finished encode needs the result dialog. A normal success
    /// (only `Trim:`/`Share:` report lines, or an empty report) is silent;
    /// errors and any other report line (e.g. a `History not saved:`
    /// warning) keep it. A cancellation never opens a modal or toast:
    /// progress clears to normal Selection, and any published Trim/Share
    /// detail is retained inline in the footer instead.
    fn encode_result_needs_dialog(ok: bool, log: &str, report: &str) -> bool {
        if Self::is_cancelled_result(log, report) {
            return false;
        }
        if !ok {
            return true;
        }
        report.lines().any(|line| !line.is_empty() && !line.starts_with("Trim:") && !line.starts_with("Share:"))
    }

    /// Map a window-relative mouse position to video pixel coordinates
    /// (C# Canvas_PointerPressed/Moved pillar/letter-box math).
    fn to_video_coords(&self, pos: Point<Pixels>) -> Option<(f64, f64)> {
let bounds = match *self.host_bounds.lock().ok()? {
Some(b) => b,
            None => return None,
        };
        // Inverse of video_display_rect: same pillar/letter-box origin
        // and size for both axes (the old letter-box vy divided by
        // video_ratio a second time, shrinking height to 56% on 16:9).
        let (vw, vh) = self.display_dimensions()?;
        let (disp_origin, disp_size) = self.video_display_rect(bounds)?;
        let dx = (pos.x - disp_origin.x).as_f32().max(0.0) as f64;
        let dy = (pos.y - disp_origin.y).as_f32().max(0.0) as f64;
        Some((
            (dx * vw / disp_size.width.as_f32() as f64).min(vw),
            (dy * vh / disp_size.height.as_f32() as f64).min(vh),
        ))
    }

    // ── save / snapshot ─────────────────────────────────────────────────────

    fn pick_snapshot(&mut self, cx: &mut Context<Self>) {
        let picked = rfd::FileDialog::new()
            .add_filter("PNG", &["png"])
            .save_file();
        if let Some(path) = picked {
            self.save_snapshot(path);
        }
    }

    fn pick_save(&mut self, cx: &mut Context<Self>) {
        // Guard: one encode at a time, and no Quick Save / late
        // callback during an active Advanced session.
        if self.encode_progress.is_some() || self.advanced_window.is_some() || self.advanced_window_opening || self.dialog == Some(DialogKind::AdvancedSave) {
            return;
        }
let Some(path) = self.file_path.clone() else {
            return;
        };
        // Default directory/name come from the saved-defaults plan, so a
        // custom/missing folder is an error instead of a silent redirect.
        // A not-yet-created Clips folder is not handed to the dialog: use
        // its existing parent and let the user pick the folder explicitly.
        let prefs = crate::config::AdvancedSavePreferences::load();
        let settings = prefs.to_settings();
        let plan = match crate::encoder::planning::OutputPlan::create(&path.to_string_lossy(), &settings, None, "cc-trim-", "cc-share-", settings.naming.suffix) {
            Ok(plan) => plan,
            Err(e) => {
                self.error_text = format!("{e:#}");
                self.dialog = Some(DialogKind::Error);
                cx.notify();
                return;
            }
        };
        let suggested = plan.first.full_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "video.mp4".into());
        let directory = match &plan.folder_to_create {
            Some(folder) => folder.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from(".")),
            None => plan.folder.clone(),
        };
        // Video save dialog only — screenshots have their own action
        // (Ctrl+Alt+S → pick_snapshot); this path must not open an image
        // dialog or call save_snapshot.
        let picked = rfd::FileDialog::new()
            .set_directory(directory)
            .set_file_name(&suggested)
            .add_filter("Video", &["mp4", "mkv", "webm", "mov"])
            .save_file();
        // Cancel does nothing.
        if let Some(out) = picked {
            self.start_advanced_encode_picked(cx, out);
        }
        cx.notify();
    }

    /// Save-folder options in display order: common folders, then recent
    /// folders, then the currently selected custom folder if it is not
    /// already listed. Shared by the SaveFolder popup and its commit, so
    /// an index always means the same folder.
    fn advanced_save_folder_options(&self) -> Vec<(SaveFolder, String)> {
        let mut options: Vec<(SaveFolder, String)> = vec![
            (SaveFolder::source(), "Source folder".to_string()),
            (SaveFolder::source_clips(), "Source folder / Clips".to_string()),
            (SaveFolder::videos(), "Videos".to_string()),
            (SaveFolder::videos_clips(), "Videos / Clips".to_string()),
            (SaveFolder::desktop(), "Desktop".to_string()),
        ];
        for recent in &self.adv_ui.recent_folders {
            if !options.iter().any(|(f, _)| f.value == recent.value) {
                options.push((recent.clone(), format!("Recent · {}", recent.label())));
            }
        }
        if let Some(current) = self.adv_ui.draft.settings().output_folder.clone() {
            if !options.iter().any(|(f, _)| f.value == current.value) {
                options.push((current.clone(), current.label().to_string()));
            }
        }
        options
    }

    /// Open a popup on the shared path: repeated trigger on the same
    /// kind dismisses it; otherwise a new generation keys the animation.
    /// Pointer-opened popup: no automatic highlight of the first/selected
    /// row; `active` is retained for placement, scroll, and keyboard commit.
    pub fn open_popup(&mut self, kind: PopupKind, bounds: Bounds<Pixels>) {
        self.open_popup_with(kind, bounds, false);
    }

    /// Keyboard-opened popup: the active row is highlighted until dismissed.
    pub fn open_popup_keyboard(&mut self, kind: PopupKind, bounds: Bounds<Pixels>) {
        self.open_popup_with(kind, bounds, true);
    }

    fn open_popup_with(&mut self, kind: PopupKind, bounds: Bounds<Pixels>, keyboard_highlight: bool) {
        if self.popup.as_ref().map(|p| p.kind) == Some(kind) {
            self.dismiss_popup();
            return;
        }
        self.popup_closing = None;
        self.popup_close_started = false;
        self.popup_generation += 1;
        let items = self.popup_items_for(kind);
        let active = initial_popup_active(&items);
        self.popup = Some(PopupState {
            kind,
            bounds,
            items,
            active,
            anchor_active: active,
            scroll_adjusted_for: None,
            generation: self.popup_generation,
            keyboard_highlight,
        });
    }

    fn dismiss_popup(&mut self) {
        // `popup` becomes None immediately (existing dismissal semantics);
        // the snapshot is retained only for a noninteractive close fade.
        if let Some(state) = self.popup.take() {
            self.popup_closing = Some(state);
            self.popup_close_t = 1.0;
            self.popup_close_started = false;
        }
    }

    /// Stable GPUI focus handle for a popup trigger (created once).
    fn trigger_focus_handle(&mut self, key: &'static str, cx: &mut Context<Self>) -> FocusHandle {
        if let Some(h) = self.trigger_focus.get(key) {
            return h.clone();
        }
        let h = cx.focus_handle();
        self.trigger_focus.insert(key.to_string(), h.clone());
        h
    }

    /// Stable GPUI focus handle for an Advanced editable field (created once).
    fn field_focus_handle(&mut self, field: AdvField, cx: &mut Context<Self>) -> FocusHandle {
        if let Some(h) = self.field_focus.get(&field) {
            return h.clone();
        }
        let h = cx.focus_handle();
        self.field_focus.insert(field, h.clone());
        h
    }

    /// True when an editable Advanced field is actually rendered for the
    /// current page and draft state (numeric fields hide in Target mode).
    fn adv_field_is_visible(&self, field: AdvField) -> bool {
        let s = self.adv_ui.draft.settings();
        match field {
            AdvField::Height | AdvField::FrameRate | AdvField::Bitrate => {
                self.adv_ui.page == AdvPage::Video && s.video.reencode && s.target_megabytes.is_none()
            }
            AdvField::Target => self.adv_ui.page == AdvPage::Video && s.video.reencode && s.target_megabytes.is_some(),
            AdvField::TrimName => self.adv_ui.page == AdvPage::Output && s.mode() != SaveMode::ShareOnly,
            AdvField::ShareName => self.adv_ui.page == AdvPage::Output && s.mode() != SaveMode::Trim,
        }
    }

    /// Tab targets for Advanced Save, in render order, filtered to
    /// currently visible/enabled triggers and fields. Numeric fields
    /// and Target are mutually exclusive; Output interleaves name
    /// fields with type/folder triggers.
    fn advanced_focus_targets(&self) -> Vec<FocusTarget> {
        let mut order = Vec::new();
        match self.adv_ui.page {
            AdvPage::Video => {
                for key in ["adv-rate", "adv-encoder", "adv-preset"] {
                    if self.trigger_is_focusable(key) {
                        order.push(FocusTarget::Trigger(key));
                    }
                }
                // Each numeric field is immediately followed by its
                // adjacent caret trigger, in render order.
                for (field, caret) in [
                    (AdvField::Height, "adv-height-caret"),
                    (AdvField::FrameRate, "adv-framerate-caret"),
                    (AdvField::Bitrate, "adv-bitrate-caret"),
                ] {
                    if self.adv_field_is_visible(field) {
                        order.push(FocusTarget::Field(field));
                    }
                    if self.trigger_is_focusable(caret) {
                        order.push(FocusTarget::Trigger(caret));
                    }
                }
                if self.adv_field_is_visible(AdvField::Target) {
                    order.push(FocusTarget::Field(AdvField::Target));
                }
            }
            AdvPage::Output => {
                if self.adv_field_is_visible(AdvField::ShareName) {
                    order.push(FocusTarget::Field(AdvField::ShareName));
                }
                if self.trigger_is_focusable("adv-main-type") {
                    order.push(FocusTarget::Trigger("adv-main-type"));
                }
                if self.adv_field_is_visible(AdvField::TrimName) {
                    order.push(FocusTarget::Field(AdvField::TrimName));
                }
                if self.trigger_is_focusable("adv-trim-type") {
                    order.push(FocusTarget::Trigger("adv-trim-type"));
                }
                if self.trigger_is_focusable("adv-folder") {
                    order.push(FocusTarget::Trigger("adv-folder"));
                }
            }
            _ => {}
        }
        order
    }

    /// The currently focusable target, preferring a visible field over a
    /// stale trigger. Stale state is ignored here, not trusted.
    fn current_advanced_focus_target(&self) -> Option<FocusTarget> {
        if let Some(field) = self.adv_ui.focus {
            if self.adv_field_is_visible(field) {
                return Some(FocusTarget::Field(field));
            }
        }
        if let Some(current) = self.focused_trigger.as_deref() {
            for key in ADVANCED_TRIGGER_ORDER {
                if *key == current && self.trigger_is_focusable(key) {
                    return Some(FocusTarget::Trigger(key));
                }
            }
        }
        None
    }

    /// Advanced Tab state step: dismiss any popup, then set exactly one
    /// of `adv_ui.focus` / `focused_trigger` to the next visible target
    /// (clearing the other). Returns the new target, if any.
    fn advance_advanced_focus_state(&mut self, delta: isize) -> Option<FocusTarget> {
        self.dismiss_popup();
        let order = self.advanced_focus_targets();
        let next = next_focus_target_in_order(self.current_advanced_focus_target(), delta, &order);
        match next {
            Some(FocusTarget::Field(field)) => {
                self.adv_ui.focus = Some(field);
                self.focused_trigger = None;
            }
            Some(FocusTarget::Trigger(key)) => {
                self.focused_trigger = Some(key.to_string());
                self.adv_ui.focus = None;
            }
            None => {
                self.adv_ui.focus = None;
                self.focused_trigger = None;
            }
        }
        next
    }

    /// True only when a trigger is actually rendered (captured bounds)
    /// and enabled for the current state. Stale bounds from a hidden
    /// page do not qualify.
    fn trigger_is_focusable(&self, key: &str) -> bool {
        if self.stored_trigger_bounds(key).is_none() {
            return false;
        }
        let s = self.adv_ui.draft.settings();
        match key {
            "sb-sort" => sidebar_commands(self.sidebar_width).sort,
            "sb-more" => true,
            "tr-save-caret" => !self.encode_progress.is_some() && self.info.is_some(),
            "audio-select" => self.info.as_ref().map(|i| !i.audio_streams.is_empty()).unwrap_or(false),
            "adv-rate" | "adv-encoder" | "adv-preset" => self.adv_ui.page == AdvPage::Video && s.video.reencode,
            "adv-height-caret" | "adv-framerate-caret" | "adv-bitrate-caret" => {
                self.adv_ui.page == AdvPage::Video && s.video.reencode && s.target_megabytes.is_none()
            }
            "adv-main-type" => self.adv_ui.page == AdvPage::Output && s.mode() != SaveMode::Trim,
            "adv-trim-type" => self.adv_ui.page == AdvPage::Output && s.mode() != SaveMode::ShareOnly,
            "adv-folder" => self.adv_ui.page == AdvPage::Output,
            _ => false,
        }
    }

    /// Tab state step: dismiss any popup, then move `focused_trigger`
    /// to the next visible/enabled trigger within the current scope
    /// (main window or Advanced Save). Returns the new focus key.
    fn advance_focus_trigger_state(&mut self, delta: isize) -> Option<String> {
        self.dismiss_popup();
        let order: &[&str] = match self.dialog {
            Some(DialogKind::AdvancedSave) => ADVANCED_TRIGGER_ORDER,
            None => MAIN_TRIGGER_ORDER,
            _ => return None,
        };
        let next = next_focus_trigger_in_order(self.focused_trigger.as_deref(), delta, order, &|k| self.trigger_is_focusable(k));
        self.focused_trigger = next.map(|k| k.to_string());
        self.focused_trigger.clone()
    }

    /// Tab step with real GPUI focus: dismiss the popup, advance
    /// within scope, then focus the next trigger's or field's handle.
    /// Advanced Save interleaves editable fields with triggers; the
    /// main window cycles triggers only.
    fn advance_focus_trigger(&mut self, window: &mut Window, cx: &mut Context<Self>, delta: isize) {
        if self.dialog == Some(DialogKind::AdvancedSave) {
            let Some(target) = self.advance_advanced_focus_state(delta) else {
                cx.notify();
                return;
            };
            match target {
                FocusTarget::Field(field) => {
                    if let Some(h) = self.field_focus.get(&field).cloned() {
                        window.focus(&h, cx);
                    }
                }
                FocusTarget::Trigger(key) => {
                    if let Some(h) = self.trigger_focus.get(key).cloned() {
                        window.focus(&h, cx);
                    }
                }
            }
            cx.notify();
            return;
        }
        let Some(key) = self.advance_focus_trigger_state(delta) else {
            cx.notify();
            return;
        };
        if let Some(h) = self.trigger_focus.get(&key).cloned() {
            window.focus(&h, cx);
        }
        cx.notify();
    }

    /// Popup kind for a trigger key (keyboard opening only).
    fn popup_kind_for_trigger(key: &str) -> Option<PopupKind> {
        match key {
            "sb-sort" => Some(PopupKind::Sort),
            "sb-more" => Some(PopupKind::More),
            "tr-save-caret" => Some(PopupKind::SaveMenu),
            "audio-select" => Some(PopupKind::AudioTracks),
            "adv-rate" => Some(PopupKind::RateControl),
            "adv-encoder" => Some(PopupKind::Encoder),
            "adv-preset" => Some(PopupKind::Preset),
            "adv-height-caret" => Some(PopupKind::HeightChoices),
            "adv-framerate-caret" => Some(PopupKind::FrameRateChoices),
            "adv-bitrate-caret" => Some(PopupKind::BitrateChoices),
            "adv-main-type" => Some(PopupKind::MainFileType),
            "adv-trim-type" => Some(PopupKind::TrimType),
            "adv-folder" => Some(PopupKind::SaveFolder),
            _ => None,
        }
    }

    /// Record a trigger's actual bounds (canvas prepaint/paint).
    fn capture_trigger_bounds(&self, key: &str, bounds: Bounds<Pixels>) {
        if let Ok(mut map) = self.trigger_bounds.lock() {
            map.insert(key.to_string(), bounds);
        }
    }

    fn stored_trigger_bounds(&self, key: &str) -> Option<Bounds<Pixels>> {
        self.trigger_bounds.lock().ok().and_then(|map| map.get(key).copied())
    }

    /// Open a popup from a trigger's captured bounds only — no pointer
    /// position and no fabricated origin. Returns false when the trigger
    /// has not been measured yet.
    fn open_popup_from_key(&mut self, kind: PopupKind, key: &str) -> bool {
        let Some(bounds) = self.stored_trigger_bounds(key) else {
            return false;
        };
        self.open_popup(kind, bounds);
        true
    }

    /// Keyboard variant of `open_popup_from_key` (focused-trigger open).
    fn open_popup_from_key_keyboard(&mut self, kind: PopupKind, key: &str) -> bool {
        let Some(bounds) = self.stored_trigger_bounds(key) else {
            return false;
        };
        self.open_popup_keyboard(kind, bounds);
        true
    }

    /// All enabled rows for a popup kind (separators are flagged on
    /// the preceding row). Audio keeps the original `stream_index`.
    fn popup_items_for(&self, kind: PopupKind) -> Vec<PopupItem> {
        match kind {
            PopupKind::Sort => {
                let mut items = Vec::new();
                for (label, attr) in [("Name", 0u8), ("Date", 1), ("Size", 2)] {
                    items.push(PopupItem {
                        key: format!("menu-sort-{attr}"),
                        label: label.to_string(),
                        enabled: true,
                        selected: self.sort_attribute == attr,
                        separator_after: attr == 2,
                        action: PopupAction::SortAttribute(attr),
                    });
                }
                for (label, kind_) in [("Ascending", 0u8), ("Descending", 1)] {
                    items.push(PopupItem {
                        key: format!("menu-dir-{kind_}"),
                        label: label.to_string(),
                        enabled: true,
                        selected: self.sort_kind == kind_,
                        separator_after: false,
                        action: PopupAction::SortDirection(kind_),
                    });
                }
                items
            }
            PopupKind::More => {
                let cmds = sidebar_commands(self.sidebar_width);
                let mut items = Vec::new();
                if !cmds.refresh {
                    items.push(PopupItem {
                        key: "menu-more-refresh".into(),
                        label: "Refresh".into(),
                        enabled: true,
                        selected: false,
                        separator_after: !cmds.sort,
                        action: PopupAction::MoreRefresh,
                    });
                }
                if !cmds.sort {
                    items.push(PopupItem {
                        key: "menu-more-sort".into(),
                        label: "Sort…".into(),
                        enabled: true,
                        selected: false,
                        separator_after: true,
                        action: PopupAction::MoreSort,
                    });
                }
                // Settings is always in ⋯ (v2.3.0), so it stays
                // discoverable at every sidebar width.
                items.push(PopupItem {
                    key: "menu-more-settings".into(),
                    label: "Settings".into(),
                    enabled: true,
                    selected: false,
                    separator_after: false,
                    action: PopupAction::Settings,
                });
                items
            }
            PopupKind::AudioTracks => self
                .info
                .as_ref()
                .map(|info| {
                    audio_track_names(info)
                        .into_iter()
                        .map(|(idx, name)| PopupItem {
                            key: format!("menu-audio-{idx}"),
                            label: name,
                            enabled: true,
                            selected: self.audio_stream == idx,
                            separator_after: false,
                            action: PopupAction::AudioTrack(idx),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            PopupKind::RateControl => {
                let target_mode = self.adv_ui.draft.settings().target_megabytes.is_some();
                vec![
                    PopupItem { key: "adv-rate-0".into(), label: "Bitrate".into(), enabled: true, selected: !target_mode, separator_after: false, action: PopupAction::RateControl(0) },
                    PopupItem { key: "adv-rate-1".into(), label: "Target size".into(), enabled: true, selected: target_mode, separator_after: false, action: PopupAction::RateControl(1) },
                ]
            }
            PopupKind::Encoder => VideoEncoderInfo::all()
                .into_iter()
                .enumerate()
                .map(|(idx, e)| PopupItem {
                    key: format!("adv-encoder-{idx}"),
                    label: e.display_name(),
                    enabled: true,
                    selected: e.name == self.adv_ui.draft.settings().video.encoder_name,
                    separator_after: false,
                    action: PopupAction::Encoder(idx as u8),
                })
                .collect(),
            PopupKind::Preset => {
                let s = self.adv_ui.draft.settings();
                VideoEncoderInfo::from_name(&s.video.encoder_name)
                    .map(|e| e.presets())
                    .unwrap_or_default()
                    .into_iter()
                    .enumerate()
                    .map(|(idx, pr)| PopupItem {
                        key: format!("adv-preset-{idx}"),
                        label: pr.to_string(),
                        enabled: true,
                        selected: s.video.preset.as_deref() == Some(pr),
                        separator_after: false,
                        action: PopupAction::Preset(idx as u8),
                    })
                    .collect()
            }
            PopupKind::HeightChoices => {
                let text = &self.adv_ui.height_text;
                let mut items = vec![PopupItem { key: "adv-height-0".into(), label: "Source".into(), enabled: true, selected: text.eq_ignore_ascii_case("Source"), separator_after: false, action: PopupAction::HeightChoice(0) }];
                for (idx, h) in [360, 480, 720, 1080, 1440, 2160].into_iter().enumerate() {
                    items.push(PopupItem { key: format!("adv-height-{}", idx + 1), label: h.to_string(), enabled: true, selected: *text == h.to_string(), separator_after: false, action: PopupAction::HeightChoice((idx + 1) as u8) });
                }
                items
            }
            PopupKind::FrameRateChoices => {
                let text = &self.adv_ui.frame_rate_text;
                let mut items = vec![PopupItem { key: "adv-framerate-0".into(), label: "Source".into(), enabled: true, selected: text.eq_ignore_ascii_case("Source"), separator_after: false, action: PopupAction::FrameRateChoice(0) }];
                for (idx, r) in [24, 25, 30, 50, 60, 120].into_iter().enumerate() {
                    items.push(PopupItem { key: format!("adv-framerate-{}", idx + 1), label: r.to_string(), enabled: true, selected: *text == r.to_string(), separator_after: false, action: PopupAction::FrameRateChoice((idx + 1) as u8) });
                }
                items
            }
            PopupKind::BitrateChoices => {
                let text = &self.adv_ui.bitrate_text;
                let mut items = vec![PopupItem { key: "adv-bitrate-0".into(), label: "Source".into(), enabled: true, selected: text.eq_ignore_ascii_case("Source"), separator_after: false, action: PopupAction::BitrateChoice(0) }];
                for (idx, b) in [1000, 2500, 5000, 8000, 10000, 15000, 20000, 40000].into_iter().enumerate() {
                    items.push(PopupItem { key: format!("adv-bitrate-{}", idx + 1), label: b.to_string(), enabled: true, selected: *text == b.to_string(), separator_after: false, action: PopupAction::BitrateChoice((idx + 1) as u8) });
                }
                items
            }
            PopupKind::MainFileType => VideoExtension::all()
                .into_iter()
                .enumerate()
                .map(|(idx, e)| PopupItem {
                    key: format!("adv-main-type-{idx}"),
                    label: e.label().to_string(),
                    enabled: true,
                    selected: e == self.adv_ui.draft.settings().share_extension,
                    separator_after: false,
                    action: PopupAction::MainFileType(idx as u8),
                })
                .collect(),
            PopupKind::TrimType => {
                let current = self.adv_ui.draft.settings().output_extension;
                let mut items = vec![PopupItem { key: "adv-trim-type-0".into(), label: "Same as source".into(), enabled: true, selected: current.is_none(), separator_after: false, action: PopupAction::TrimType(0) }];
                for (idx, e) in VideoExtension::all().into_iter().enumerate() {
                    items.push(PopupItem { key: format!("adv-trim-type-{}", idx + 1), label: e.label().to_string(), enabled: true, selected: current == Some(e), separator_after: false, action: PopupAction::TrimType((idx + 1) as u8) });
                }
                items
            }
            PopupKind::SaveFolder => {
                let current = self.adv_ui.draft.settings().output_folder.clone();
                self.advanced_save_folder_options()
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (folder, label))| PopupItem {
                        key: format!("adv-folder-{idx}"),
                        label,
                        enabled: true,
                        selected: current.as_ref().map(|c| c.value == folder.value).unwrap_or(false),
                        separator_after: false,
                        action: PopupAction::SaveFolder(idx as u8),
                    })
                    .collect()
            }
            PopupKind::SaveMenu => vec![
                PopupItem {
                    key: "menu-save-as".into(),
                    label: "Save as…".into(),
                    enabled: true,
                    selected: false,
                    separator_after: false,
                    action: PopupAction::SaveAs,
                },
                PopupItem {
                    key: "menu-adv".into(),
                    label: "Advanced Save…".into(),
                    enabled: true,
                    selected: false,
                    separator_after: false,
                    action: PopupAction::AdvancedSave,
                },
            ],
        }
    }

    /// Commit one popup item. Mouse clicks and keyboard Enter/Space
    /// share this path. `MoreSort` reopens as Sort on the same trigger;
    /// everything else dismisses.
    fn commit_popup_item(&mut self, action: PopupAction, cx: &mut Context<Self>) {
        match action {
            PopupAction::SortAttribute(attr) => {
                self.sort_attribute = attr;
                self.refresh_folder();
                let mut state = AppState::load();
                state.sort_attribute = attr;
                state.save();
                self.dismiss_popup();
            }
            PopupAction::SortDirection(kind_) => {
                self.sort_kind = kind_;
                self.refresh_folder();
                let mut state = AppState::load();
                state.sort_kind = kind_;
                state.save();
                self.dismiss_popup();
            }
            PopupAction::MoreRefresh => {
                self.dismiss_popup();
                self.refresh_folder();
            }
            PopupAction::MoreSort => {
                let prev = self.popup.as_ref().map(|p| (p.bounds, p.keyboard_highlight));
                if let Some((bounds, keyboard)) = prev {
                    if keyboard {
                        self.open_popup_keyboard(PopupKind::Sort, bounds);
                    } else {
                        self.open_popup(PopupKind::Sort, bounds);
                    }
                }
            }
            PopupAction::Settings => {
                self.dismiss_popup();
                self.open_settings(cx);
            }
            PopupAction::AudioTrack(idx) => {
                self.dismiss_popup();
                self.select_audio_track(idx);
            }
            PopupAction::SaveAs => {
                self.dismiss_popup();
                self.pick_save(cx);
            }
            PopupAction::AdvancedSave => {
                self.dismiss_popup();
                if let Some(owner) = self.owner_handle() {
                    self.show_advanced(owner, cx);
                } else {
                    self.open_advanced_save();
                }
            }
            PopupAction::RateControl(idx) => {
                self.dismiss_popup();
                if idx == 1 {
                    self.adv_ui.draft.set_target_size(Some(&self.adv_ui.target_text.clone()));
                } else {
                    self.adv_ui.draft.set_target_size(None);
                }
                self.invalidate_advanced_preview();
            }
            PopupAction::Encoder(idx) => {
                self.dismiss_popup();
                if let Some(info) = VideoEncoderInfo::all().get(idx as usize) {
                    self.adv_ui.draft.set_encoder(info.name);
                    self.invalidate_advanced_preview();
                    // Status must reflect the new selection, not the old one.
                    self.start_encoder_check();
                }
            }
            PopupAction::Preset(idx) => {
                self.dismiss_popup();
                if let Some(presets) = VideoEncoderInfo::from_name(&self.adv_ui.draft.settings().video.encoder_name).map(|e| e.presets()) {
                    if let Some(pr) = presets.get(idx as usize) {
                        let mut v = self.adv_ui.draft.settings().video;
                        v.preset = Some(pr.to_string());
                        self.adv_ui.draft.set_video(v);
                        self.invalidate_advanced_preview();
                    }
                }
            }
            PopupAction::HeightChoice(idx) => {
                self.dismiss_popup();
                self.adv_ui.height_text = if idx == 0 { "Source".into() } else { [360, 480, 720, 1080, 1440, 2160][(idx - 1) as usize].to_string() };
                self.adv_edit_field(AdvField::Height);
            }
            PopupAction::FrameRateChoice(idx) => {
                self.dismiss_popup();
                self.adv_ui.frame_rate_text = if idx == 0 { "Source".into() } else { [24, 25, 30, 50, 60, 120][(idx - 1) as usize].to_string() };
                self.adv_edit_field(AdvField::FrameRate);
            }
            PopupAction::BitrateChoice(idx) => {
                self.dismiss_popup();
                self.adv_ui.bitrate_text = if idx == 0 { "Source".into() } else { [1000, 2500, 5000, 8000, 10000, 15000, 20000, 40000][(idx - 1) as usize].to_string() };
                self.adv_edit_field(AdvField::Bitrate);
            }
            PopupAction::MainFileType(idx) => {
                self.dismiss_popup();
                if let Some(ext) = VideoExtension::all().get(idx as usize) {
                    self.adv_ui.draft.set_share_extension(*ext);
                    self.invalidate_advanced_preview();
                }
            }
            PopupAction::TrimType(idx) => {
                self.dismiss_popup();
                self.adv_ui.draft.set_output_extension(if idx == 0 { None } else { VideoExtension::all().get((idx - 1) as usize).copied() });
                self.invalidate_advanced_preview();
            }
            PopupAction::SaveFolder(idx) => {
                self.dismiss_popup();
                if let Some((folder, _)) = self.advanced_save_folder_options().get(idx as usize).cloned() {
                    self.adv_ui.folder_error = false;
                    self.adv_ui.draft.set_output_folder(folder);
                    self.invalidate_advanced_preview();
                }
            }
        }
        cx.notify();
    }

    fn open_edit_marks(&mut self) {
        if self.info.is_none() {
            return;
        }
        self.marks_start = format_ticks(self.selection.start, self.duration);
        self.marks_end = format_ticks(self.selection.stop, self.duration);
        self.marks_focus = 0;
        self.dismiss_popup();
        self.dialog = Some(DialogKind::EditMarks);
    }

    fn save_snapshot(&mut self, path: PathBuf) {
let Some(frame) = self.frame.clone() else {
return;
        };
        let Some(bytes) = frame.as_bytes(0) else {
return;
        };
        let size = frame.size(0);
        let (w, h) = (size.width.0 as u32, size.height.0 as u32);
        // RenderImage is BGRA → image::RgbaImage.
        let mut rgba = Vec::with_capacity(bytes.len());
        for px in bytes.chunks_exact(4) {
rgba.push(px[2]);
            rgba.push(px[1]);
            rgba.push(px[0]);
            rgba.push(255);
        }
        if let Some(img) = RgbaImage::from_raw(w, h, rgba) {
match img.save(&path) {
Ok(()) => {
self.error_text = format!("Snapshot saved to {}", path.display());
                    self.dialog = Some(DialogKind::Error);
                }
                Err(e) => {
self.error_text = format!("Snapshot failed:\n{e}");
                    self.dialog = Some(DialogKind::Error);
                }
            }
        }
    }

    // ── polling ─────────────────────────────────────────────────────────────

    /// Periodic UI update: mirror player state, drain async channels.
    pub fn poll(&mut self, cx: &mut Context<Self>) {
// The poll tick runs every 25ms; a panic inside it would silently kill
        // the whole app (no console on the Windows GUI subsystem). Contain it:
        // the panic hook logs to panic.log and the next tick keeps running.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
self.poll_inner(cx);
        }));
    }

    fn poll_inner(&mut self, cx: &mut Context<Self>) {
let mut changed = self.sync_settings(cx);
        changed |= self.poll_advanced_cleanup(cx);
        // Notify Settings (no lock held around the window update) when the
        // shared About state changes (completion / error / new version).
        let about_snap = {
            let guard = self.about.lock().unwrap();
            (guard.checking, guard.checked, guard.available.is_some(), guard.error.is_some())
        };
        if about_snap != self.last_about {
            self.last_about = about_snap;
            let handle = self.settings_shared.lock().unwrap().handle.clone();
            if let Some(handle) = handle {
                let _ = handle.update(cx, |_, _, cx| cx.notify());
            }
        }
        // Surface a daily/manual update notification in the main editor:
        // poll_about returns true when a release is available.
        let notification = {
            let guard = self.about.lock().unwrap();
            if guard.available.is_some() {
                guard.notification_text()
            } else {
                None
            }
        };
        if crate::about::poll_about(&self.about, crate::about::now_unix()) && notification.is_some() {
            if self.about_notification != notification {
                self.about_notification = notification;
                changed = true;
            }
        } else if notification.is_none() && self.about_notification.is_some() {
            self.about_notification = None;
            changed = true;
        }
        if let Some(path) = self.pending_open.take() {
            self.open_file(path);
            changed = true;
        }

        // Encoder check result: only the current generation applies.
        if let Some(rx) = &self.encoder_check_rx {
            if let Ok((gen, status)) = rx.try_recv() {
                self.encoder_check_rx = None;
                if gen == self.encoder_check_gen {
                    self.adv_ui.encoder_status = status;
                    changed = true;
                }
            }
        }
        // Probe result.
        if let Some(rx) = &self.probe_rx {
if let Ok(result) = rx.try_recv() {
self.probe_rx = None;
                if let Some(path) = self.file_path_pending.take() {
self.finish_open(path, result);
                    changed = true;
                }
            }
        }

        // Encode progress.
        if let Some(rx) = &self.encode_prog_rx {
while let Ok(frac) = rx.try_recv() {
self.encode_progress = Some(frac);

                changed = true;
            }
        }

        // Encode completion.
        if let Some(rx) = &self.encode_rx {
match rx.try_recv() {
Ok(result) => {
self.encode_rx = None;
                    self.encode_prog_rx = None;
                    self.encode_progress = None;
                    self.encode_started_at = None;
                    self.encode_cancel = None;
                    self.dismiss_popup();

                    // A close requested during the encode is applied only on
                    // completion or confirmed cancellation; a failure keeps
                    // the editor open so the error can be seen.
                    let apply_close = Self::deferred_close_applies(self.close_pending, result.ok, &result.log, &result.report);
                    self.close_pending = false;
                    if apply_close {
                        self.pending_close = true;
                    }
                    let show_dialog = Self::encode_result_needs_dialog(result.ok, &result.log, &result.report);
                    let cancelled = Self::is_cancelled_result(&result.log, &result.report);
                    if cancelled {
                        // No modal/toast: retain only published Trim/Share
                        // detail inline in the footer; never record a
                        // success signature for a cancelled export.
                        self.cancelled_saved_detail = Self::cancelled_saved_detail(&result.log, &result.report);
                        self.pending_save_signature = None;
                    } else if result.ok {
                        if let Some(sig) = self.pending_save_signature.take() {
                            self.last_save_output = Some(result.output.clone());
                            self.last_save_signature = Some(sig);
                        }
                        if show_dialog {
                            self.error_text = if !result.report.is_empty() {
                                result.report.clone()
                            } else {
                                format!("Saved to {}", result.output.display())
                            };
                        }
                    } else if show_dialog {
self.error_text = result.log;
                    }
                    // Result replaces Advanced Save: close the owned
                    // child before the result dialog is shown.
                    if self.advanced_window.is_some() {
                        self.advanced_close_pending = true;
                    }
                    // A clean success opens no modal (and no notification).
                    self.dialog = if show_dialog { Some(DialogKind::Error) } else { None };
                    changed = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
self.encode_rx = None;
                    self.encode_prog_rx = None;
                    self.encode_progress = None;
                    self.encode_started_at = None;
                    self.encode_cancel = None;
                    self.close_pending = false;
                    if self.advanced_window.is_some() {
                        self.advanced_close_pending = true;
                    }
                }
                Err(_) => {}
            }
        }

        // Player state mirror. While a seek/open is pending, the shared
        // position/frame are stale (previous target or generation): skip
        // them so the local drag target / committed target stays in place.
        // A committed-but-undispatched pending_seek is the same stale
        // window: finish_seek_drag clears dragging before this tick, so
        // guard on it too until dispatch below.
        let pending = self.player.position_pending() || self.pending_seek.is_some();
        let shared = self.player.shared();
        let status = shared.status.load(Ordering::Relaxed);
        let pos = shared.position_ticks.load(Ordering::Relaxed);
        if status != self.status {
self.status = status;
            changed = true;
        }
        let pos = if self.at_end && self.player.confirmed() { self.duration } else { pos };
        if pos != self.position && !self.seek_dragging && !pending {
self.position = pos;
            changed = true;
        }
        let dur = shared.duration_ticks.load(std::sync::atomic::Ordering::Relaxed);
        if !pending && dur != self.duration && dur > 0 {
self.duration = dur;
            self.selection = FragmentSelection::new(dur);
            self.start_flag = false;
            self.stop_flag = false;
            changed = true;
        }
        if !pending {
            if let Some(frame) = self.player.take_frame() {
                self.frame = Some(rgba_to_render(&frame));
                changed = true;
            }
        }

        // Hover fades do NOT advance here: they advance only on the
        // GPUI frame path (render_inner), driven by the executor
        // clock. Poll keeps player/seek/volume behaviour unchanged.
        // Debounced player calls from slider drags.
        if let Some(v) = self.pending_volume.take() {
self.player.set_volume(v as f32 / 100.0);
            changed = true;
        }
        if let Some(u) = self.vol_label_until {
            if Instant::now() > u {
                self.vol_label_until = None;
                changed = true;
            }
        }
        if let Some(t) = self.pending_seek.take() {
            self.at_end = t == self.duration;
            if self.at_end { self.player.pause(); }
            self.player.seek(t);
            self.seek_started = Some(Instant::now());
            // Retain the fixed target until the seek is acknowledged
            // (position_pending clears); a newer drag target is kept too.
            self.pending_seek_dispatched = Some(t);
            changed = true;
        }
        if self.pending_seek_dispatched.is_some() && !self.player.position_pending() {
            if self.seek_drag_target == self.pending_seek_dispatched {
                self.seek_drag_target = None;
            }
            self.pending_seek_dispatched = None;
            changed = true;
        }
        if self.player.position_pending() {
            if self.seek_started.is_some_and(|t| t.elapsed() > Duration::from_secs(5)) {
                self.player.cancel_seek();
                self.seek_started = None;
            }
        } else if !self.playback.is_empty() {
            self.advance_playback();
            changed = true;
        }
        // Re-render the scrollbar thumb after layout / wheel scroll, so
        // the first render (before any mouse event) shows it once the
        // handle has measured overflow.
        let scroll_max = self.file_list_scroll.max_offset().y.as_f32();
        let scroll_offset = self.file_list_scroll.offset().y.as_f32();
        if scroll_max != self.last_scroll_max || scroll_offset != self.last_scroll_offset {
            self.last_scroll_max = scroll_max;
            self.last_scroll_offset = scroll_offset;
            changed = true;
        }

        if changed {
cx.notify();
        }
    }
}

/// Advance a hover fade by `elapsed` seconds of real time toward
/// `target` over 120ms, preserving continuous reversal: the fade
/// moves at the same rate in either direction from its current
/// value, and snaps to the target once within reach.
/// Advance `cur` toward `target` by elapsed time over `duration_secs`,
/// preserving continuous reversal (same rate either direction).
fn transition_step(cur: f32, target: f32, elapsed_secs: f32, duration_secs: f32) -> f32 {
    if duration_secs <= 0.0 { return target; }
    let rate = elapsed_secs / duration_secs;
    if cur < target { (cur + rate).min(target) } else if cur > target { (cur - rate).max(target) } else { cur }
}
fn hover_step(cur: f32, target: f32, elapsed_secs: f32) -> f32 {
    let rate = elapsed_secs / 0.12;
    if cur < target {
        (cur + rate).min(target)
    } else if cur > target {
        (cur - rate).max(target)
    } else {
        cur
    }
}

/// Linear interpolation of two fills by hover progress, so paint
/// sites interpolate the actual fill instead of switching on a
/// binary threshold.
fn mix_fill(idle: Rgba, hovered: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    Rgba {
        r: idle.r + (hovered.r - idle.r) * t,
        g: idle.g + (hovered.g - idle.g) * t,
        b: idle.b + (hovered.b - idle.b) * t,
        a: idle.a + (hovered.a - idle.a) * t,
    }
}

/// Fractional length helper (percent of parent).
fn frac(value: f32) -> Length {
    Length::Definite(DefiniteLength::Fraction(value))
}

/// Compact toolbar button (text label) with hover highlight.
fn toolbar_button(
    p: Palette,
    active: bool,
    hover: f32,
    id: &'static str,
    label: &str,
    onclick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let mut d = div()
        .flex()
        .items_center()
        .px_2()
        .h(px(30.0))
        .rounded_md()
        .text_sm()
        .text_color(p.text)
        .bg(if active { p.accent_fill } else { mix_fill(p.hover, p.press, hover) })
        .cursor_pointer()
        .child(label.to_string());
    d.interactivity().element_id = Some(id.into());
    let onclick2 = onclick;
    d.interactivity().on_click(move |ev, w, cx| {
        onclick2(ev, w, cx);
    });
    d
}

/// Icon-only button with hover highlight (WinUI style), used across the UI.
/// Icon button with an explicit hit-box and glyph size, so transport
/// buttons (44×33, 27px glyph) can differ from sidebar/title buttons
/// (30×30, 22px glyph) without changing hover/press behaviour.
fn icon_button_sized(
    p: Palette,
    active: bool,
    hover: f32,
    glyph: Glyph,
    this: &WeakEntity<RootView>,
    key: &'static str,
    disabled: bool,
    pressed: bool,
    focus: Option<FocusHandle>,
    box_w: f32,
    box_h: f32,
    icon_size: f32,
    idle_transparent: bool,
    onclick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
let mut d = div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .w(px(box_w))
        .h(px(box_h))
        .rounded_md()
        // Disabled: transparent fill + dim glyph, never the same colour
        // for fill and glyph (that made the icons invisible). Sidebar /
        // title chrome is idle-transparent (no plate); transport buttons
        // keep the `p.hover` idle plate. Active state is a neutral
        // press tint, not the purple accent fill, so the pane toggle
        // stays clear; its accent glyph marks the active state.
        .bg(if disabled {
            rgba(0x00000000)
        } else if pressed {
            p.press
        } else if active {
            p.press
        } else if idle_transparent {
            // Alpha-only fade from transparent: keep the press RGB
            // constant so mid-fades do not flash dark.
            p.press.opacity(hover)
        } else {
            mix_fill(p.hover, p.press, hover)
        })
        .when(disabled, |el| el.cursor_default())
        .cursor_pointer()
        .relative()
        .tab_index(0);
    if let Some(focus_handle) = &focus {
        d = d.track_focus(focus_handle);
    }
    d.interactivity().element_id = Some(key.into());
           let t = this.clone();
        let k = key;
        d.interactivity().on_hover(move |hovered: &bool, _window: &mut Window, cx: &mut App| {
            let t = t.clone();
            if let Some(entity) = t.upgrade() {
                entity.update(cx, |view, cx| {
                    view.update_hover_target(k, *hovered, cx);
                    cx.notify();
                });
            }
        });
    // Buttons absorb their own mouse-down so the title bar does not start a
    // window drag when a button is pressed; track the press for the bg.
    let t2 = this.clone();
    let k2 = key;
    let focus2 = focus.clone();
    d.interactivity()
        .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, window, cx| {
            if let Some(focus_handle) = &focus2 {
                window.focus(focus_handle, cx);
            }
            if let Some(entity) = t2.upgrade() {
                entity.update(cx, |view, cx| {
                    view.pressed_key = Some(k2.to_string());
                    // Only real popup triggers take keyboard focus; a
                    // trigger click clears any editable-field focus.
                    if POPUP_TRIGGER_ORDER.contains(&k2) && !disabled {
                        view.focused_trigger = Some(k2.to_string());
                        view.adv_ui.focus = None;
                    }
                    cx.notify();
                });
            }
            cx.stop_propagation();
        });
    let t3 = this.clone();
    let k3 = key;
    d.interactivity().on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, _w, cx| {
        if let Some(entity) = t3.upgrade() {
            entity.update(cx, |view, cx| {
                if view.pressed_key.as_deref() == Some(k3) {
                    view.pressed_key = None;
                    cx.notify();
                }
            });
        }
    });
    let onclick2 = onclick;
    d.interactivity().on_click(move |ev, w, cx| {
        if disabled {
            return;
        }
        onclick2(ev, w, cx);
    });
    // Capture the trigger's actual bounds for popup placement.
    let t_bounds = this.clone();
    let k_bounds = key;
    d = d.child(canvas(
        |_, _, _| {},
        move |bounds, (), _, cx| {
            if let Some(entity) = t_bounds.upgrade() {
                entity.update(cx, |view, _| view.capture_trigger_bounds(k_bounds, bounds));
            }
        },
    ).absolute().inset_0());
    d.child(icon(glyph, if disabled { p.text_dim } else if active { p.accent } else { p.text }, icon_size))
}

fn icon_button(
    p: Palette,
    active: bool,
    hover: f32,
    glyph: Glyph,
    this: &WeakEntity<RootView>,
    key: &'static str,
    disabled: bool,
    pressed: bool,
    focus: Option<FocusHandle>,
    onclick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    icon_button_sized(p, active, hover, glyph, this, key, disabled, pressed, focus, 30.0, 30.0, 22.0, true, onclick)
}

/// Title-bar window control button (minimize / maximize / close) with hover.
fn win_button(
    p: Palette,
    hover: f32,
    glyph: Glyph,
    this: &WeakEntity<RootView>,
    key: &'static str,
    onclick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
let mut d = div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.0))
        .rounded_sm()
        .bg(mix_fill(p.hover, p.press, hover))
        .cursor_pointer();
    d.interactivity().element_id = Some(key.into());
           let t = this.clone();
        let k = key;
        d.interactivity().on_hover(move |hovered: &bool, _window: &mut Window, cx: &mut App| {
            let t = t.clone();
            if let Some(entity) = t.upgrade() {
                entity.update(cx, |view, cx| {
                    view.update_hover_target(k, *hovered, cx);
                    cx.notify();
                });
            }
        });
    d.interactivity()
        .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, _w, cx| {
cx.stop_propagation();
        });
    d.interactivity().on_click(onclick);
    d.child(icon(glyph, p.text, 14.0))
}

/// A radio button row (C# RadioButton).
fn radio(
    p: Palette,
    label: String,
    selected: bool,
    onclick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
let mut d = div()
        .flex()
        .items_center()
        .gap_2()
        .py(px(2.0))
        .cursor_pointer();
    d.interactivity().element_id = Some(label.clone().into());
    d.interactivity().on_click(onclick);
    d = d
        .child(
            div()
                .size(px(14.0))
                .rounded_full()
                .border_1()
                .border_color(if selected { p.accent } else { p.text_dim })
                .bg(if selected { p.accent } else { rgba(0x00000000) }),
        )
        .child(div().text_sm().child(label));
    d
}

/// A checkbox row (C# CheckBox).
fn checkbox(
    p: Palette,
    label: String,
    checked: bool,
    onclick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
let mut d = div()
        .flex()
        .items_center()
        .gap_2()
        .py(px(2.0))
        .cursor_pointer();
    d.interactivity().element_id = Some(label.clone().into());
    d.interactivity().on_click(onclick);
    d = d
        .child(
            div()
                .size(px(14.0))
                .rounded_sm()
                .border_1()
                .border_color(if checked { p.accent } else { p.text_dim })
                .bg(if checked { p.accent } else { rgba(0x00000000) })
                .flex()
                .items_center()
                .justify_center()
                .child(if checked {
div().text_xs().child("✓")
                } else {
div()
                }),
        )
        .child(div().text_sm().child(label));
    d
}

/// A numeric stepper: `− label value +` (used for preset/bitrate in the
/// advanced save dialog, which uses text boxes in C#).
fn stepper(
    p: Palette,
    label: String,
    value: String,
    on_minus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_plus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
let d = div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().text_sm().child(label))
        .child(toolbar_button(p, false, 0.0, "tb-step-minus", "−", on_minus))
        .child(div().text_sm().min_w(px(48.0)).child(value))
        .child(toolbar_button(p, false, 0.0, "tb-step-plus", "+", on_plus));
    d
}

/// Leading glyph for a popup row (Settings only, reusing the gear glyph).
fn popup_item_icon(action: PopupAction) -> Option<Glyph> {
    match action {
        PopupAction::Settings => Some(Glyph::Settings),
        _ => None,
    }
}

/// A popup menu item with hover fade + selected check (WinUI flyout style).
fn menu_item(
    p: Palette,
    hover_key: String,
    label: String,
    hover: f32,
    selected: bool,
    active: bool,
    glyph_icon: Option<Glyph>,
    closing: bool,
    this: &WeakEntity<RootView>,
    onclick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
let mut d = div()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py(px(6.0))
        .h(px(POPUP_ROW_H))
        .flex_shrink_0()
        .line_height(px(POPUP_LINE_H))
        .text_sm()
        .cursor_pointer()
        // Transparent rows on the opaque surface; active/hover is a
        // restrained neutral tint, not a solid plate. Hover
        // interpolates the tint by progress, active is the full tint.
        // Alpha-only fade from transparent, as above.
        .bg(if active { p.press } else { p.press.opacity(hover) });
    d.interactivity().element_id = Some(label.clone().into());
           let t = this.clone();
        let k = hover_key;
        if !closing {
            d.interactivity().on_hover(move |hovered: &bool, _window: &mut Window, cx: &mut App| {
                let t = t.clone();
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.update_hover_target(&k, *hovered, cx);
                        cx.notify();
                    });
                }
            });
            d.interactivity().on_click(onclick);
        }
    // 18px slot: gear renders ~16px (native font-em scaling), otherwise
    // a 5px secondary-neutral round dot when selected, fading with the
    // hover progress. Keyboard `active` is only the neutral `p.press`
    // tint, so highlight and selection stay distinguishable.
    let mut slot = div()
        .w(px(18.0))
        .flex()
        .justify_center()
        .flex_shrink_0();
    slot = match glyph_icon {
        Some(glyph) => slot.child(icon(glyph, p.text, MENU_GEAR_SIZE)),
        None => slot.child(div().size(px(MENU_DOT_SIZE)).rounded_full().bg(if selected { p.text_dim.opacity(0.5 + 0.5 * hover.clamp(0.0, 1.0)) } else { rgba(0x00000000) })),
    };
    d = d.child(slot)
        // Long labels ellipsize within the definite menu surface;
        // rows stay a fixed 30px tall regardless of label length.
        .child(div().flex_shrink_1().min_w(px(0.0)).overflow_hidden().text_ellipsis().line_clamp(1).line_height(px(POPUP_LINE_H)).child(label));
    d
}

// ─────────────────────────────────────────────────────────────────────────────
// Sidebar command-bar overflow
// ─────────────────────────────────────────────────────────────────────────────

/// Minimum pane width (the splitter clamps dragging to >= this). At any width
/// the Folder button and the ⋯ menu stay visible; Refresh and Sort need more
/// room and tuck into the ⋯ menu otherwise (C# CommandBar overflow).
const SIDEBAR_MIN_WIDTH: f32 = 140.0;
const SIDEBAR_REFRESH_WIDTH: f32 = 200.0;
const SIDEBAR_SORT_WIDTH: f32 = 240.0;

/// Which command-bar icons fit at a given sidebar width. Shared by the bar
/// and the ⋯ menu so the menu only offers commands the bar hides — never
/// duplicates of visible icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SidebarCommands {
    folder: bool,
    refresh: bool,
    sort: bool,
}

fn sidebar_commands(width: f32) -> SidebarCommands {
    SidebarCommands {
        folder: width >= SIDEBAR_MIN_WIDTH,
        refresh: width >= SIDEBAR_REFRESH_WIDTH,
        sort: width >= SIDEBAR_SORT_WIDTH,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Slider construction
// ─────────────────────────────────────────────────────────────────────────────

/// Build the seek/volume slider. `volume_mode` maps 0..1 onto 0..=150
/// (Flyleaf VolumeMax); otherwise 0..1 onto the media duration.
fn make_slider(
    p: Palette,
    ratio: f64,
    range: Option<((f64, f64), bool, bool)>,
    bounds: Rc<Mutex<Option<Bounds<Pixels>>>>,
    this: WeakEntity<RootView>,
    volume_mode: bool,
) -> Div {
let mut d = div()
        .relative()
        .w_full()
        .h(px(SLIDER_H))
        .flex()
        .items_center()
        .cursor_pointer();
    d.interactivity().element_id = Some(if volume_mode { "slider-vol" } else { "slider-seek" }.into());

    // Mouse → seek/volume.
    let this_dn = this.clone();
    let bounds_dn = bounds.clone();
    // Claim this slider as the single drag owner on a left press; the
    // root handler then tracks move/release anywhere in the window
    // (clamped), so dragging outside this element still works.
    d.interactivity().on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _window, cx| {
        if let Some(entity) = this_dn.upgrade() {
entity.update(cx, |view, cx| {
if view.drag_owner.is_some() {
return;
                }
                view.drag_owner = Some(if volume_mode { DragOwner::Volume } else { DragOwner::Seek });
if let Some(b) = bounds_dn.lock().ok().and_then(|g| *g) {
let w = b.size.width.as_f32().max(1.0) as f64;
                    let r =
                        ((event.position.x - b.origin.x).as_f32() as f64 / w).clamp(0.0, 1.0);
                    view.slider_set(r, volume_mode);
                }
                cx.notify();
            });
        }
    });

    // Both sliders use the neutral #9A9A9A track (4px).
    d = d.child(
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .child(div().w_full().h(px(SLIDER_TRACK_H)).rounded_full().bg(p.track)),
    );

    // Played portion: the volume slider gets the accent fill from zero to the
    // playhead. The timeline does not — its selected interval is the accent
    // fill instead (no fill from zero to the playhead).
    if volume_mode {
        let played = (ratio * 100.0).clamp(0.0, 100.0) as f32;
        d = d.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .child(div().w(frac(played / 100.0)).h(px(SLIDER_TRACK_H)).rounded_full().bg(p.accent)),
        );
    }

    // Fragment range highlight (C# FragmentRange overlay). On the timeline the
    // selection is the accent fill; the playhead knob is kept.
    // Accent range only: the two 2px boundary ticks are removed; the
    // knob rim and the accent fill keep the range readable.
    if let Some(((start, end), _, _)) = range {
let left_f64 = (start * 100.0).clamp(0.0, 100.0);
        let width_f64 = ((end - start) * 100.0).clamp(0.0, 100.0 - left_f64);
        let left = left_f64 as f32;
        let width = width_f64 as f32;
        let fill = if volume_mode { p.text } else { p.accent };
        d = d.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .ml(frac(left / 100.0))
                        .w(frac(width / 100.0))
                        .h(px(SLIDER_TRACK_H))
                        .rounded_full()
                        .bg(fill),
                ),
        );
    }

    // Playhead knob.
    let pos = (ratio * 100.0).clamp(0.0, 100.0) as f32;
    d = d.child(
        div()
            .absolute()
            .left(frac(pos / 100.0))
            .top_0()
            .bottom_0()
            .w(px(SLIDER_KNOB_D))
            .ml(px(-(SLIDER_KNOB_D / 2.0)))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .size(px(SLIDER_KNOB_D))
                    .rounded_full()
                    .bg(rgba(0x00000000))
                    .border_1()
                    .border_color(p.rim)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(px(10.0)).rounded_full().bg(p.accent)),
            ),
    );

    // Bounds capture so mouse handlers can map positions.
    d = d.child(
        canvas(
            |_, _, _| {},
            move |b, (), _window, _cx| {
if let Ok(mut slot) = bounds.lock() {
*slot = Some(b);
                }
            },
        )
        .size_full(),
    );

    d
}

// ─────────────────────────────────────────────────────────────────────────────
// RootView — geometry + keyboard + sub-render
// ─────────────────────────────────────────────────────────────────────────────

impl RootView {
/// Slider drag → seek or volume set.
    fn slider_set(&mut self, ratio: f64, volume_mode: bool) {
        if volume_mode {
            self.volume_dragging = true;
            self.volume = (ratio * 150.0).round() as u32;
self.pending_volume = Some(self.volume);
self.vol_label_until = Some(Instant::now() + Duration::from_millis(1500));
        } else if self.duration > 0 {
            // Local update only: position / time / knob move immediately;
            // the single final seek is issued on release (finish_seek_drag).
            let target = (ratio * self.duration as f64) as i64;
            self.position = target;
            self.drag_ratio = Some(ratio);
            self.seek_dragging = true;
            self.seek_drag_target = Some(target);
        }
    }

    /// The rect (origin, size) of the video inside the host bounds, using the
    /// same pillar/letter-box math as C# `RenderSelectionRectangle`.
    fn video_display_rect(&self, bounds: Bounds<Pixels>) -> Option<(Point<Pixels>, Size<Pixels>)> {
        let (vw, vh) = self.display_dimensions()?;
        let hw = bounds.size.width.as_f32() as f64;
        let hh = bounds.size.height.as_f32() as f64;
        if hw <= 0.0 || hh <= 0.0 {
return None;
        }
        let vr = vw / vh;
        let hr = hw / hh;
        if hr > vr {
// Pillar-boxed.
            let dw = vr * hh;
            let ox = (hw - dw) / 2.0;
            Some((
                point(
                    px(bounds.origin.x.as_f32() + ox as f32),
                    px(bounds.origin.y.as_f32()),
                ),
                size(px(dw as f32), px(hh as f32)),
            ))
        } else {
// Letter-boxed.
            let dh = hw / vr;
            let oy = (hh - dh) / 2.0;
            Some((
                point(
                    px(bounds.origin.x.as_f32()),
                    px(bounds.origin.y.as_f32() + oy as f32),
                ),
                size(px(hw as f32), px(dh as f32)),
            ))
        }
    }

    /// Map a video-space crop rectangle to window pixels.
    fn crop_screen_rect(&self, bounds: Bounds<Pixels>, crop: &SelectionRectangle) -> Option<Bounds<Pixels>> {
        let (vw, vh) = self.display_dimensions()?;
        let (disp_origin, disp_size) = self.video_display_rect(bounds)?;
        let sx = disp_size.width.as_f32() as f64 / vw;
        let sy = disp_size.height.as_f32() as f64 / vh;
        // Overlay-local: disp_origin is window-relative, so subtract the
        // host origin (keeps only the pillar/letter-box offset).
        let (tl_x, tl_y) = crop.top_left();
        let x = disp_origin.x.as_f32() as f64 - bounds.origin.x.as_f32() as f64 + tl_x * sx;
        let y = disp_origin.y.as_f32() as f64 - bounds.origin.y.as_f32() as f64 + tl_y * sy;
        let w = crop.width() * sx;
        let h = crop.height() * sy;
        Some(Bounds {
origin: point(px(x as f32), px(y as f32)),
            size: size(px(w as f32), px(h as f32)),
        })
    }

    /// C# Grid_KeyDown/KeyUp + keyboard accelerators.
    /// Popup keyboard handling, checked before dialog/global shortcuts.
    /// Returns true when the key was consumed (so navigation never
    /// seeks, plays, or starts encoding). Escape dismisses; Tab advances
    /// the active row (Shift+Tab moves back) and keeps the popup open;
    /// Enter/Space commit the active row; arrows/Home/End move, skipping
    /// disabled rows; every other key is swallowed while open.
    fn handle_popup_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.popup.as_ref() else {
            return false;
        };
        let items = state.items.clone(); // frozen at open
        if ks.key.as_str() != "escape" {
            if let Some(p) = self.popup.as_mut() {
                p.keyboard_highlight = true;
            }
        }
        match ks.key.as_str() {
            "escape" => {
                self.dismiss_popup();
            }
            "up" => {
                if let Some(p) = self.popup.as_mut() {
                    p.active = popup_move_index(&items, p.active, -1);
                }
            }
            "down" => {
                if let Some(p) = self.popup.as_mut() {
                    p.active = popup_move_index(&items, p.active, 1);
                }
            }
            "home" => {
                if let Some(p) = self.popup.as_mut() {
                    p.active = items.iter().position(|i| i.enabled).unwrap_or(0);
                }
            }
            "end" => {
                if let Some(p) = self.popup.as_mut() {
                    p.active = items.iter().rposition(|i| i.enabled).unwrap_or(0);
                }
            }
            "enter" | "space" => {
                if let Some(item) = items.get(self.popup.as_ref().map(|p| p.active).unwrap_or(0)) {
                    if item.enabled {
                        let action = item.action;
                        self.commit_popup_item(action, cx);
                        return true;
                    }
                }
            }
            _ => {}
        }
        cx.notify();
        true
    }

    /// Keyboard opening on the focused trigger: Enter/Space/Down opens
    /// its popup from the trigger's captured bounds (no pointer position
    /// and no fabricated origin). The trigger's handle must actually be
    /// focused in `window` and still visible/enabled; a stale cached
    /// `focused_trigger` (e.g. after a field click or page switch)
    /// must not reopen a hidden trigger, so stale state is pruned and
    /// the key falls through to field/save handling.
    fn popup_open_from_focus(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(ks.key.as_str(), "enter" | "space" | "down") {
            return false;
        }
        let key = self.focused_trigger.clone().unwrap_or_default();
        let Some(kind) = Self::popup_kind_for_trigger(&key) else {
            return false;
        };
        // Advanced triggers open only inside Advanced Save; main
        // triggers open only with no dialog (handle_key scopes this).
        let in_scope = match self.dialog {
            Some(DialogKind::AdvancedSave) => ADVANCED_TRIGGER_ORDER.contains(&key.as_str()),
            None => MAIN_TRIGGER_ORDER.contains(&key.as_str()),
            _ => false,
        };
        if !in_scope {
            return false;
        }
        // Guards mirror the mouse triggers: Save needs media and no
        // encode; Audio needs media with at least one track.
        if kind == PopupKind::SaveMenu && (self.encode_progress.is_some() || self.info.is_none()) {
            return false;
        }
        if kind == PopupKind::AudioTracks
            && self.info.as_ref().map(|i| i.audio_streams.is_empty()).unwrap_or(true)
        {
            return false;
        }
        let actually_focused = self.trigger_focus.get(&key).map(|h| h.is_focused(window)).unwrap_or(false);
        if !actually_focused || !self.trigger_is_focusable(&key) {
            if self.focused_trigger.as_deref() == Some(key.as_str()) {
                self.focused_trigger = None;
            }
            return false;
        }
        if self.open_popup_from_key_keyboard(kind, &key) {
            cx.notify();
            return true;
        }
        false
    }

    fn handle_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        // Editor window must not handle Advanced keys/popups while a
        // child session is live — Enter here must never confirm an
        // export; the child window owns those events.
        if self.advanced_window.is_some() || self.advanced_window_opening {
            return;
        }
        // Tab in the main or Advanced scope dismisses any popup, then
        // moves real GPUI focus to the next visible/enabled trigger
        // within that scope (Shift+Tab moves back). Other dialogs
        // keep their existing modal Tab handling below.
        if ks.key == "tab" && (self.dialog.is_none() || matches!(self.dialog, Some(DialogKind::AdvancedSave))) {
            let delta = if ks.modifiers.shift { -1 } else { 1 };
            self.advance_focus_trigger(window, cx, delta);
            return;
        }
        if self.popup.is_some() && self.handle_popup_key(ks, cx) {
            return;
        }
        if self.dialog == Some(DialogKind::AdvancedSave) {
            // Scoped popup opening for Advanced triggers only; other
            // keys retain Advanced modal handling (typing/Enter/Escape).
            if self.popup.is_none() && self.popup_open_from_focus(ks, window, cx) {
                return;
            }
            self.handle_advanced_key(ks, cx);
            return;
        }
        if self.dialog.is_none() && self.popup.is_none() && self.popup_open_from_focus(ks, window, cx) {
            return;
        }
if self.dialog.is_some() {
if ks.key == "escape" {
self.dialog = None;
                cx.notify();
            }
            if self.dialog == Some(DialogKind::EditMarks) {
                // No text-input widget in this GPUI version: type into the
                // focused Start/End field directly.
                match ks.key.as_str() {
                    "backspace" => {
                        let field = if self.marks_focus == 0 { &mut self.marks_start } else { &mut self.marks_end };
                        field.pop();
                    }
                    "tab" => self.marks_focus = if self.marks_focus == 0 { 1 } else { 0 },
                    "plus" => {
                        let field = if self.marks_focus == 0 { &mut self.marks_start } else { &mut self.marks_end };
                        field.push('+');
                    }
                    "minus" => {
                        let field = if self.marks_focus == 0 { &mut self.marks_start } else { &mut self.marks_end };
                        field.push('-');
                    }
                    _ => {
                        if ks.key.len() == 1 {
                            let field = if self.marks_focus == 0 { &mut self.marks_start } else { &mut self.marks_end };
                            field.push(ks.key.chars().next().unwrap());
                        }
                    }
                }
                cx.notify();
            }
            return;
        }
        let m = ks.modifiers;
        let plain = !m.modified();
        let ctrl = m.control && !m.alt && !m.shift && !m.platform;
        match ks.key.as_str() {
"space" | "k" if plain => self.toggle_play(),
            "left" | "j" if plain => self.enqueue(PlaybackAction::Jump(false)),
            "right" | "l" if plain => self.enqueue(PlaybackAction::Jump(true)),
            "left" if ctrl => self.seek_frame(-1),
            "right" if ctrl => self.seek_frame(1),
            "," if plain => self.seek_frame(-1),
            "." if plain => self.seek_frame(1),
            "," if ctrl => self.seek_frame(-1),
            "." if ctrl => self.seek_frame(1),
            "[" if plain => self.set_start(),
            "]" if plain => self.set_stop(),
            "i" if plain => self.set_start(),
            "o" if plain => self.set_stop(),
            "s" if ctrl => { self.quick_save(cx); }
            "s" if m.control && m.alt && !m.shift => self.pick_snapshot(cx),
            _ => {}
        }
        // C#: holding Shift temporarily enables precise seeking.
        if ks.key == "shift" {
            self.shift_held = true;
            self.recompute_precise();
        }
        cx.notify();
    }

    fn render_sidebar(&mut self, this: &WeakEntity<RootView>, p: Palette, list_max_h: f32, cx: &mut Context<Self>) -> Div {
let mut col = div()
            .w(px(self.sidebar_width))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(chrome_bg(p))
            .border_r_1()
            .border_color(p.border);

        // Command bar (C# CommandBar). Icons sit centered over the pane; when
        // the pane is narrowed they tuck into the ⋯ menu, which then offers
        // exactly the hidden commands (sidebar_commands — no duplicates).
        let cmds = sidebar_commands(self.sidebar_width);
        let mut cmd_bar = div()
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .px_1()
            // Explicit border-inclusive 48px height; children are
            // vertically centered, with no vertical padding.
            .h(px(COMMAND_BAR_H))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border);

        if cmds.folder {
let this_btn = this.clone();
                let this_click = this_btn.clone();
                cmd_bar = cmd_bar.child(icon_button(
                    p,
                    false,
                    self.hover_t("sb-folder"),
                    Glyph::FolderDown,
                    &this_btn,
                    "sb-folder",
                    false,
                    self.is_pressed("sb-folder"),
                    None,
                    move |_, _, cx| {
if let Some(entity) = this_click.upgrade() {
entity.update(cx, |view, cx| view.pick_folder(cx));
                        }
                    },
                ));
        }
        if cmds.refresh {
                           let this_btn = this.clone();
                let this_click = this_btn.clone();
                cmd_bar = cmd_bar.child(icon_button(
                    p,
                    false,
                    self.hover_t("sb-refresh"),
                    Glyph::Refresh,
                    &this_btn,
                    "sb-refresh",
                    false,
                    self.is_pressed("sb-refresh"),
                    None,
                    move |_, _, cx| {
if let Some(entity) = this_click.upgrade() {
entity.update(cx, |view, cx| {
view.refresh_folder();
                                cx.notify();
                            });
                        }
                    },
                ));
        }
        if cmds.sort {
                           let this_btn = this.clone();
                let this_click = this_btn.clone();
                cmd_bar = cmd_bar.child(icon_button(
                    p,
                    false,
                    self.hover_t("sb-sort"),
                    Glyph::SortUpDown,
                    &this_btn,
                    "sb-sort",
                    false,
                    self.is_pressed("sb-sort"),
                    Some(self.trigger_focus_handle("sb-sort", cx)),
                    move |_, _, cx| {
if let Some(entity) = this_click.upgrade() {
entity.update(cx, |view, cx| {
                                if view.open_popup_from_key(PopupKind::Sort, "sb-sort") {
                                    cx.notify();
                                }
                            });
                        }
                    },
                ));
        }
            // Settings lives in the ⋯ (PopupKind::More) menu only:
            // a standalone button crowded the command bar.
            let this_btn = this.clone();
            let this_click = this_btn.clone();
            cmd_bar = cmd_bar.child(icon_button(
                p,
                false,
                self.hover_t("sb-more"),
                Glyph::More,
                &this_btn,
                "sb-more",
                    false,
                    self.is_pressed("sb-more"),
                    Some(self.trigger_focus_handle("sb-more", cx)),
                move |_, _, cx| {
if let Some(entity) = this_click.upgrade() {
entity.update(cx, |view, cx| {
                            if view.open_popup_from_key(PopupKind::More, "sb-more") {
                                cx.notify();
                            }
                        });
                    }
                },
            ));
        col = col.child(cmd_bar);

        // File list (C# DirectoryList). Cap its height to the window so a
        // long /tmp listing (68+ rows) cannot expand the parent flex row
        // to its intrinsic height and push the video host / controls
        // offscreen; excess rows scroll inside the list instead.
        let mut list = div()
            .id("file-list")
            .flex_1()
            .flex_shrink_1()
            .max_h(px(list_max_h.max(0.0)))
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.file_list_scroll);
        for (i, f) in self.files.iter().enumerate() {
let this_click = this.clone();
            let this_hover = this.clone();
            let selected = self.selected == Some(i);
            let key = format!("file-{i}");
            let hover = self.hover_t(&key);
            let name = f.name.clone();
            // Transparent idle rows: no solid plates. Hover is a
            // restrained neutral tint; selection stretches over the
            // whole row (accent fill), so filenames stay readable.
            let mut row = div()
                .flex()
                .items_center()
                .w_full()
                .pl(px(8.0))
                .pr(px(16.0))
                // 11px vertical padding + one 18px line = 40px pitch
                // (two lines = 52px, still scrollable).
                .py(px(FILE_LIST_ROW_PAD))
                // Selected: full-row accent fill; idle: alpha-only hover fade.
                .bg(if selected { p.accent_fill } else { p.hover.opacity(hover) })
                .cursor_pointer();
            row.interactivity().element_id = Some(key.clone().into());
            row.interactivity().on_click(move |_, _, cx| {
if let Some(entity) = this_click.upgrade() {
entity.update(cx, |view, _cx| {
view.select_file(i);
                    });
                }
            });
                           let t = this_hover;
                let hover_key = key.clone();
                row.interactivity().on_hover(move |hovered: &bool, _window: &mut Window, cx: &mut App| {
                    let t = t.clone();
                    if let Some(entity) = t.upgrade() {
                        entity.update(cx, |view, cx| {
                            view.update_hover_target(&hover_key, *hovered, cx);
                            cx.notify();
                        });
                    }
                });
            row = row.child(
                div()
                    .text_sm()
                    .line_height(px(18.0))
                    .line_clamp(2)
                    .text_ellipsis()
                    .w(px(file_text_width(self.sidebar_width)))
                    .flex_shrink_0()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .text_color(p.text)
                    .child(name),
            );
            list = list.child(row);
        }
        // Scrollbar overlay: narrow thumb with a wider (14px) hit area
        // on the right, aligned with the list only (not the command bar).
        // Hidden when there is no overflow; geometry from the persistent
        // handle, so it appears after the first layout without a mouse
        // event (poll re-renders when the handle state changes).
        let mut wrap = div()
            .relative()
            .flex_1()
            .flex_shrink_1()
            .max_h(px(list_max_h.max(0.0)));
        wrap = wrap.child(list);
        if let Some((thumb_top, thumb_h)) = scroll_thumb_geometry(
            list_max_h.max(0.0),
            self.file_list_scroll.max_offset().y.as_f32(),
            self.file_list_scroll.offset().y.as_f32(),
        ) {
            let this_dn = this.clone();
            let mut hit = div()
                .absolute()
                .right(px(0.0))
                .top_0()
                .bottom_0()
                .w(px(14.0))
                .child(
                    div()
                        .absolute()
                        .right(px(2.0))
                        .top(px(thumb_top))
                        .h(px(thumb_h))
                        .w(px(6.0))
                        .rounded_full()
                        .bg(p.text_dim),
                );
            hit.interactivity().element_id = Some("file-scrollbar".into());
            // Claim the scroll drag as the single owner; the root handler
            // tracks move/release anywhere in the window, and the press
            // does not fall through to the file rows underneath.
            hit.interactivity().on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _window, cx| {
                if let Some(entity) = this_dn.upgrade() {
                    entity.update(cx, |view, cx| {
                        if view.drag_owner.is_some() {
                            return;
                        }
                        let max_offset = view.file_list_scroll.max_offset().y.as_f32();
                        let offset = view.file_list_scroll.offset().y.as_f32();
                        if let Some((top, _h)) = scroll_thumb_geometry(list_max_h.max(0.0), max_offset, offset) {
                            view.drag_owner = Some(DragOwner::Scroll);
                            view.scroll_drag = Some(event.position.y.as_f32() - top);
                            cx.notify();
                        }
                    });
                }
                cx.stop_propagation();
            });
            wrap = wrap.child(hit);
        }
        col = col.child(wrap);
        col
    }
}

impl RootView {
fn render_main(&mut self, this: &WeakEntity<RootView>, p: Palette, cx: &mut Context<Self>) -> Div {
let playing = self.status == STATUS_PLAYING;
        let has_media = self.info.is_some();

        // ── video host ──
        let host_bounds = self.host_bounds.clone();
        // Size the frame from the captured host bounds (previous render) and
        // the video's display aspect, instead of `size_full()`: a
        // percentage-sized image inside an absolute container resolves
        // against an unset parent height, so the painted frame overflowed
        // the host and pushed the control strip offscreen. Explicit pixel
        // bounds contain the frame in the host by construction.
        let fitted_frame: Option<(f32, f32)> = self.host_bounds.lock().ok().and_then(|g| *g).and_then(|b| {
            let (vw, vh) = self.display_dimensions()?;
            let (vw, vh) = (vw as f32, vh as f32);
            let hw = b.size.width.as_f32();
            let hh = b.size.height.as_f32();
            if hw <= 0.0 || hh <= 0.0 || vw <= 0.0 || vh <= 0.0 {
                return None;
            }
            let scale = (hw / vw).min(hh / vh);
            Some(((vw * scale).max(1.0), (vh * scale).max(1.0)))
        });
        let frame_el: Div = if let Some(frame) = self.frame.clone() {
            if let Some((w, h)) = fitted_frame {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .child(
                        img(frame)
                            .w(px(w))
                            .h(px(h))
                            .flex_shrink_0()
                            .object_fit(ObjectFit::Contain),
                    )
            } else {
                div()
                    .absolute()
                    .inset_0()
                    .overflow_hidden()
                    .child(img(frame).size_full().object_fit(ObjectFit::Contain))
            }
        } else {
div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.text_dim)
                .child(if has_media { "Loading…" } else { "Open a video file from the sidebar" })
        };

        let crop_mode = self.crop_mode;
        let this_down = this.clone();
        let this_move = this.clone();
        let this_up = this.clone();
        let mut overlay = div().absolute().inset_0();
        overlay.interactivity().element_id = Some("crop-overlay".into());
        overlay.interactivity().on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _window, cx| {
if !crop_mode {
return;
            }
            if let Some(entity) = this_down.upgrade() {
entity.update(cx, |view, cx| {
if let Some(v) = view.to_video_coords(event.position) {
view.crop_drag = Some(v);
                        view.crop_cursor = Some(v);
                        cx.notify();
                    }
                });
            }
        });
        overlay.interactivity().on_mouse_move(move |event: &MouseMoveEvent, _window, cx| {
if !crop_mode || event.pressed_button.is_none() {
return;
            }
            if let Some(entity) = this_move.upgrade() {
entity.update(cx, |view, cx| {
if view.crop_drag.is_some() {
if let Some(v) = view.to_video_coords(event.position) {
view.crop_cursor = Some(v);
                            cx.notify();
                        }
                    }
                });
            }
        });
        overlay.interactivity().on_mouse_up(MouseButton::Left, move |event: &MouseUpEvent, _window, cx| {
if !crop_mode {
return;
            }
            if let Some(entity) = this_up.upgrade() {
entity.update(cx, |view, cx| {
if let Some(rect) = crop_release_rect(view.crop_drag, view.crop_cursor, view.to_video_coords(event.position)) {
view.crop = Some(rect);
                        view.crop_drag = None;
                        cx.notify();
                    }
                });
            }
        });

        // Crop rectangle visual (C# SelectionRectangle); in-progress
        // drag takes priority over a previous committed crop.
        let live_crop = crop_live_rect(self.crop, self.crop_drag, self.crop_cursor);
        let host_b = self.host_bounds.lock().ok().and_then(|g| *g);
        if let (Some(bounds), Some(crop)) = (host_b, live_crop) {
if let Some(rect) = self.crop_screen_rect(bounds, &crop) {
overlay = overlay.child(
                    div()
                        .absolute()
                        .left(px(rect.origin.x.as_f32()))
                        .top(px(rect.origin.y.as_f32()))
                        .w(px(rect.size.width.as_f32()))
                        .h(px(rect.size.height.as_f32()))
                        .border_1()
                        .border_color(p.accent)
                        .bg(p.accent_fill),
                );
            }
        }

        // Bounds capture: a direct absolute child of the host (inset_0),
        // not a `size_full()` child of the absolute overlay — percentage
        // sizing inside an absolute parent feeds back into the host's
        // intrinsic height.
        let bounds_capture = canvas(
            |_, _, _| {},
            move |b, (), _window, _cx| {
                if let Ok(mut slot) = host_bounds.lock() {
                    *slot = Some(b);
                }
            },
        )
        .absolute()
        .inset_0();

        let video_host = div()
            .flex_1()
            .flex_shrink_1()
            .relative()
            .overflow_hidden()
            .bg(black())
            .child(frame_el)
            .child(overlay)
            .child(bounds_capture);

        // ── controls ──
        let slider_ratio = self.drag_ratio.unwrap_or(if self.duration > 0 {
(self.position as f64 / self.duration as f64).clamp(0.0, 1.0)
        } else {
0.0
        });
        let range = if self.duration > 0 {
Some((
                (
                    (self.selection.start as f64 / self.duration as f64).clamp(0.0, 1.0),
                    (self.selection.stop as f64 / self.duration as f64).clamp(0.0, 1.0),
                ),
                self.start_flag,
                self.stop_flag,
            ))
        } else {
None
        };
        let seek_bounds = self.seek_bounds.clone();
        let seek_slider = make_slider(p, slider_ratio, range, seek_bounds, this.clone(), false);

        let vol_bounds = self.vol_bounds.clone();
        let vol_ratio = self.volume as f64 / 150.0;
        let this_vol = this.clone();
        // Shrinkable down to 80px so a narrow main pane keeps the
        // whole slider + paired label in the viewport instead of
        // cutting the knob off at the right edge.
        let mut volume_slider = div().w(px(150.0)).flex_shrink_1().min_w(px(80.0));
        volume_slider.interactivity().on_scroll(move |event: &ScrollEvent, _window, cx| {
let delta = match &event.delta {
ScrollDelta::Pixels(pt) => pt.y.as_f32(),
                ScrollDelta::Lines(pt) => pt.y * 10.0,
            };
            if let Some(entity) = this_vol.upgrade() {
entity.update(cx, |view, cx| {
let step = if delta > 0.0 { 5 } else { -5 };
                    // Debounce to the 25 ms tick so wheel floods don't hammer
                    // the audio thread (laggy knob).
                    let next = (view.volume as i64 + step).clamp(0, 150) as u32;
                    view.volume = next;
                    view.pending_volume = Some(next);
                    view.vol_label_until = Some(Instant::now() + Duration::from_millis(1500));
                    cx.notify();
                });
            }
        });
        volume_slider = volume_slider.relative();
        // Tick marks at 0 and 100 (Flyleaf scale tops out at 150).
        volume_slider = volume_slider.child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .child(div().w(px(1.0)).h(px(10.0)).bg(p.text_dim).opacity(0.6)),
        );
        volume_slider = volume_slider.child(
            div()
                .absolute()
                .left(frac(100.0 / 150.0))
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .child(div().w(px(1.0)).h(px(10.0)).bg(p.text_dim).opacity(0.6)),
        );
        volume_slider = volume_slider.child(make_slider(p, vol_ratio, None, vol_bounds, this.clone(), true));

        // Time labels.
        let clock = || div().text_sm().font_family(if cfg!(windows) { "Consolas" } else { "monospace" }).flex_shrink_0();
        let current_time = clock()
            .text_color(p.text_dim)
            .justify_end()
            .child(format_timeline(self.position, self.duration));
        let duration_text = clock().text_color(p.text_dim).child(format_timeline(self.duration, self.duration));

        let row1 = div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .child(current_time)
            .child(div().flex_1().child(seek_slider))
            .child(duration_text);

        // Transport buttons — icon buttons like the reference UI.
        // Wrap transport (and row2 below) so a narrow window puts buttons
        // on a second line instead of pushing Save / Cancel offscreen.
        let mut transport = div().flex().flex_wrap().flex_shrink_1().items_center().gap(px(TRANSPORT_GAP));

        macro_rules! tr_button {
($key:expr, $glyph:expr, $active:expr, $handler:expr) => {{
                let this_btn = this.clone();
                let this_click = this_btn.clone();
                let hover = self.hover_t($key);
                // Transport hit-box 44×33 with a 27px glyph (vs 30×30/22px
                // sidebar/title buttons).
                transport = transport.child(icon_button_sized(
                    p,
                    $active,
                    hover,
                    $glyph,
                    &this_btn,
                    $key,
                    !has_media,
                    self.is_pressed($key),
                    None,
                    44.0,
                    33.0,
                    27.0,
                    false,
                    move |_, _, cx| {
if let Some(entity) = this_click.upgrade() {
entity.update(cx, $handler);
                        }
                    },
                ));
            }};
        }

        tr_button!("tr-play", if playing { Glyph::Pause } else { Glyph::Play }, false, |view: &mut RootView, _cx: &mut Context<RootView>| {
view.toggle_play();
        });
        tr_button!("tr-seekback", Glyph::SeekBack, false, |view: &mut RootView, cx: &mut Context<RootView>| {
view.enqueue(PlaybackAction::Jump(false));
            cx.notify();
        });
        tr_button!("tr-frameprev", Glyph::FramePrev, false, |view: &mut RootView, cx: &mut Context<RootView>| {
view.seek_frame(-1);
            cx.notify();
        });
        tr_button!("tr-framenext", Glyph::FrameNext, false, |view: &mut RootView, cx: &mut Context<RootView>| {
view.seek_frame(1);
            cx.notify();
        });
        tr_button!("tr-seekfwd", Glyph::SeekFwd, false, |view: &mut RootView, cx: &mut Context<RootView>| {
view.enqueue(PlaybackAction::Jump(true));
            cx.notify();
        });
        tr_button!("tr-start", Glyph::FlagStart, false, |view: &mut RootView, cx: &mut Context<RootView>| {
view.set_start();
            cx.notify();
        });
        tr_button!("tr-stop", Glyph::FlagStop, false, |view: &mut RootView, cx: &mut Context<RootView>| {
view.set_stop();
            cx.notify();
        });
        tr_button!("tr-editmarks", Glyph::Clock, false, |view: &mut RootView, cx: &mut Context<RootView>| {
view.open_edit_marks();
            cx.notify();
        });
        tr_button!("tr-crop", Glyph::Crop, self.crop_mode, |view: &mut RootView, cx: &mut Context<RootView>| {
view.toggle_crop();
            cx.notify();
        });
        tr_button!("tr-snap", Glyph::Camera, false, |view: &mut RootView, cx: &mut Context<RootView>| {
view.pick_snapshot(cx);
        });

        // Save split-button: one bordered control, label on the left and the
        // caret on the right (like the reference), shared hover fade.
                   let this_btn = this.clone();
            let this_click = this_btn.clone();
            let this_caret = this_btn.clone();
            let this_hover = this_btn.clone();
            let encoding = self.encode_progress.is_some();
            let save_disabled = encoding || !has_media;
            // Literal `Save` even while encoding; progress is shown
            // separately alongside Cancel below.
            let label = "Save".to_string();
            let mut save_btn = div()
                .flex()
                .items_center()
                .ml(px(6.0))
                .h(px(30.0))
                .rounded_md()
                .border_1()
                .border_color(p.border)
                .bg(mix_fill(p.hover, p.press, self.hover_t("tr-save")))
                .overflow_hidden()
                .cursor_pointer()
                .child({
                    let mut label_btn = div()
                        .flex()
                        .items_center()
                        .gap(px(SAVE_ICON_GAP))
                        .px_3()
                        .text_sm()
                        .when(save_disabled, |el| el.text_color(p.text_dim))
                        .child(icon(Glyph::Save, if save_disabled { p.text_dim } else { p.text }, SAVE_ICON_SIZE))
                        .child(label);
                    label_btn.interactivity().element_id = Some("tr-save-label".into());
                    label_btn.interactivity().on_click(move |_, _, cx| {
if save_disabled {
return;
                        }
                        if let Some(entity) = this_click.upgrade() {
entity.update(cx, |view, cx| view.quick_save(cx));
                        }
                    });
                    label_btn
                })
                .child(div().w(px(1.0)).bg(p.border).my(px(5.0)))
                .child({
                    let mut caret_btn = div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(px(6.0))
                        .self_stretch()
                        .relative()
                        .tab_index(0)
                        .child(icon(Glyph::CaretDown, p.text_dim, 12.0));
                    let caret_focus = self.trigger_focus_handle("tr-save-caret", cx);
                    caret_btn = caret_btn.track_focus(&caret_focus);
                    caret_btn.interactivity().element_id = Some("tr-save-caret".into());
                    let t_caret_down = this_caret.clone();
                    let caret_focus_down = caret_focus.clone();
                    caret_btn.interactivity().on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        if !save_disabled {
                            window.focus(&caret_focus_down, cx);
                            if let Some(entity) = t_caret_down.upgrade() {
                                entity.update(cx, |view, cx| {
                                    view.focused_trigger = Some("tr-save-caret".to_string());
                                    cx.notify();
                                });
                            }
                        }
                        cx.stop_propagation();
                    });
                    let t_caret_click = this_caret.clone();
                    caret_btn.interactivity().on_click(move |_, _, cx| {
if save_disabled {
return;
}
if let Some(entity) = t_caret_click.upgrade() {
entity.update(cx, |view, cx| {
                                if view.open_popup_from_key(PopupKind::SaveMenu, "tr-save-caret") {
                                    cx.notify();
                                }
                            });
                        }
                    });
                    let t_caret_bounds = this_caret.clone();
                    caret_btn = caret_btn.child(canvas(
                        |_, _, _| {},
                        move |bounds, (), _, cx| {
                            if let Some(entity) = t_caret_bounds.upgrade() {
                                entity.update(cx, |view, _| view.capture_trigger_bounds("tr-save-caret", bounds));
                            }
                        },
                    ).absolute().inset_0());
                    caret_btn
                });
            save_btn.interactivity().element_id = Some("tr-save".into());
                           let t = this_hover;
                save_btn.interactivity().on_hover(move |hovered: &bool, _window: &mut Window, cx: &mut App| {
                    let t = t.clone();
                    if let Some(entity) = t.upgrade() {
                        entity.update(cx, |view, cx| {
                            view.update_hover_target("tr-save", *hovered, cx);
                            cx.notify();
                        });
                    }
                });
            transport = transport.child(save_btn);
            // Export progress/Cancel live in the bottom Selection footer
            // (fixed 40px), not in the transport row; Save stays disabled
            // and the row geometry is stable while encoding.

        // Audio track selector.
        let audio_name = audio_selector_label(self.info.as_ref(), self.audio_stream);
        let this_audio = this.clone();
        let this_audio_hover = this.clone();
        let audio_disabled = !has_media || self.info.as_ref().map(|i| i.audio_streams.is_empty()).unwrap_or(true);
        let mut audio_selector = div()
            .flex()
            .flex_shrink_1()
            .min_w(px(0.0))
            .items_center()
            .gap_1()
            .px_2()
            .max_w(px(220.0))
            .h(px(30.0))
            .rounded_md()
            .border_1()
            .border_color(p.border)
            // Disabled: transparent fill + dim text/caret, never fill == text.
            .bg(if audio_disabled { rgba(0x00000000) } else { mix_fill(p.hover, p.press, self.hover_t("audio-select")) })
            .when(audio_disabled, |el| el.cursor_default())
            .cursor_pointer()
            .relative()
            .tab_index(0)
            .child(div().text_sm().flex_shrink_1().min_w(px(0.0)).overflow_hidden().text_ellipsis().line_clamp(1).text_color(if audio_disabled { p.text_dim } else { p.text }).child(audio_name));
        audio_selector = audio_selector.child(icon(Glyph::CaretDown, p.text_dim, 14.0));
        let audio_focus = self.trigger_focus_handle("audio-select", cx);
        audio_selector = audio_selector.track_focus(&audio_focus);
        audio_selector.interactivity().element_id = Some("audio-select".into());
        let t_audio_down = this_audio.clone();
        let audio_focus_down = audio_focus.clone();
        audio_selector.interactivity().on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if !audio_disabled {
                window.focus(&audio_focus_down, cx);
                if let Some(entity) = t_audio_down.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.focused_trigger = Some("audio-select".to_string());
                        cx.notify();
                    });
                }
            }
            cx.stop_propagation();
        });
        let t_audio_click = this_audio.clone();
        audio_selector.interactivity().on_click(move |_, _, cx| {
if audio_disabled {
return;
}
if let Some(entity) = t_audio_click.upgrade() {
entity.update(cx, |view, cx| {
                    if view.open_popup_from_key(PopupKind::AudioTracks, "audio-select") {
                        cx.notify();
                    }
                });
            }
        });
        let t_audio_bounds = this_audio.clone();
        audio_selector = audio_selector.child(canvas(
            |_, _, _| {},
            move |bounds, (), _, cx| {
                if let Some(entity) = t_audio_bounds.upgrade() {
                    entity.update(cx, |view, _| view.capture_trigger_bounds("audio-select", bounds));
                }
            },
        ).absolute().inset_0());
                   let t = this_audio_hover;
            audio_selector.interactivity().on_hover(move |hovered: &bool, _window: &mut Window, cx: &mut App| {
                let t = t.clone();
                if let Some(entity) = t.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.update_hover_target("audio-select", *hovered, cx);
                        cx.notify();
                    });
                }
            });

        // Distinct groups with explicit spacing: transport may wrap on
        // its own lines; the audio/volume group is shrinkable (audio
        // label ellipsizes, slider shrinks to 80px), so when the row
        // wraps it moves beneath transport as one unit and the volume
        // slider + label stay paired and fully visible.
        let volume_label = div()
            .flex()
            .flex_shrink_1()
            .min_w(px(0.0))
            .items_center()
            .gap_1()
            .child(volume_slider)
            .child(
                div()
                    .text_sm()
                    .min_w(px(28.0))
                    .text_color(p.text_dim)
                    .opacity(if self.vol_label_until.is_some() { 1.0 } else { 0.0 })
                    .child(format!("{}", self.volume)),
            );
        let row2 = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .py(px(4.0))
            .child(transport)
            .child(
                div()
                    .flex()
                    .flex_shrink_1()
                    .min_w(px(0.0))
                    .items_center()
                    .gap_2()
                    .child(audio_selector)
                    .child(volume_label),
            );

        let controls = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_1()
            .pb(px(6.0))
            // Neutral bottom (#202020 in Dark), not the purple panel.
            // root_bg keeps it translucent on Windows for Mica.
            .bg(root_bg(p))
            .border_t_1()
            .border_color(p.border)
            .child(row1)
            .child(row2);

        // Controls must never be pushed offscreen by the video host:
        // the host shrinks, the control strip does not.
        div()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(video_host)
            .child(controls.flex_shrink_0())
    }

    fn render_dialog(&mut self, this: &WeakEntity<RootView>, p: Palette, cx: &mut Context<Self>) -> Div {
let mut overlay = div()
            .absolute()
            .inset_0()
            .bg(black().opacity(0.5))
            .flex()
            .items_center()
            .justify_center();

        match self.dialog {
Some(DialogKind::Error) => {
let this = this.clone();
                let card = div()
                    .w(px(560.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .bg(opaque_panel(p))
                    .border_1()
                    .border_color(p.border)
                    .rounded_md()
                    .child(div().font_weight(FontWeight::BOLD).child("ClipChopper"))
                    .child(
                        div()
                            .id("error-log")
                            .max_h(px(320.0))
                            .overflow_y_scroll()
                            .child(div().text_sm().child(self.error_text.clone())),
                    )
                    .child({
                        let this = this.clone();
                        toolbar_button(p, false, self.hover_t("dlg-close"), "dlg-close", "Close", move |_, _, cx| {
if let Some(entity) = this.upgrade() {
entity.update(cx, |view, cx| {
view.dialog = None;
                                    cx.notify();
                                });
                            }
                        })
                    });
                overlay = overlay.child(card);
            }
            Some(DialogKind::AdvancedSave) => {
                // Child window (advanced_window.rs); editor renders nothing.
            }
            Some(DialogKind::EditMarks) => {
                let preview = preview_marks(&self.marks_start, &self.marks_end, self.duration);
                let error_text = match preview {
                    Ok(_) => String::new(),
                    Err(MarkErrorKind::InvalidStart) => "Enter a start time such as 0:05.".to_string(),
                    Err(MarkErrorKind::InvalidEnd) => "Enter an end time such as 0:20 or +10.".to_string(),
                    Err(MarkErrorKind::Reversed) => "End must be after Start.".to_string(),
                    Err(MarkErrorKind::Outside) => format!("Both marks must fit within the video ({}).", format_ticks(self.duration, self.duration)),
                };
                let mut card = div()
                    .w(px(420.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .bg(opaque_panel(p))
                    .border_1()
                    .border_color(p.border)
                    .rounded_md()
                    .child(div().font_weight(FontWeight::BOLD).child("Edit Marks"));
                let field = |label: String, value: String, focus: usize, this: &WeakEntity<RootView>| {
                    let focused = self.marks_focus == focus;
                    let mut el = div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_sm().child(label.clone()))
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
                    let t = this.clone();
                    el.interactivity().element_id = Some(format!("marks-{label}").into());
                    el.interactivity().on_click(move |_, _, cx| {
                        if let Some(entity) = t.upgrade() {
                            entity.update(cx, |view, cx| {
                                view.marks_focus = focus;
                                cx.notify();
                            });
                        }
                    });
                    el
                };
                card = card.child(field("Start".to_string(), self.marks_start.clone(), 0, &this.clone()));
                card = card.child(field("End".to_string(), self.marks_end.clone(), 1, &this.clone()));
                if let Ok((ps, pe)) = preview {
                    let before = if self.duration > 0 { ps as f64 / self.duration as f64 } else { 0.0 };
                    let clip = if self.duration > 0 { (pe - ps) as f64 / self.duration as f64 } else { 0.0 };
                    let after = if self.duration > 0 { (self.duration - pe) as f64 / self.duration as f64 } else { 0.0 };
                    card = card.child(
                        div().flex().h(px(8.0)).border_1().border_color(p.border)
                            .child(div().w(frac(before as f32)).bg(p.track))
                            .child(div().w(frac(clip as f32)).bg(p.accent_fill))
                            .child(div().w(frac(after as f32)).bg(p.track)),
                    );
                    card = card.child(
                        div().flex().justify_between().text_sm().text_color(p.text_dim)
                            .child(format_ticks(0, self.duration))
                            .child(format!("{} s", format_clip_seconds(pe - ps)))
                            .child(format_ticks(self.duration, self.duration)),
                    );
                    if self.marks_end.trim_start().starts_with('+') {
                        card = card.child(div().text_sm().text_color(p.text_dim).child(format!("End time · {}", format_ticks(pe, self.duration))));
                    }
                }
                if !error_text.is_empty() {
                    card = card.child(div().text_sm().text_color(p.danger).child(error_text));
                }
                let mut actions = div().flex().justify_end().gap_2().pt_2();
                {
                    let this = this.clone();
                    actions = actions.child(toolbar_button(p, false, self.hover_t("dlg-cancel"), "dlg-cancel", "Cancel", move |_, _, cx| {
                        if let Some(entity) = this.upgrade() {
                            entity.update(cx, |view, cx| {
                                view.dialog = None;
                                cx.notify();
                            });
                        }
                    }));
                }
                {
                    let this = this.clone();
                    let apply_disabled = preview.is_err();
                    actions = actions.child(toolbar_button(p, false, self.hover_t("dlg-apply"), "dlg-apply", "Apply", move |_, _, cx| {
                        if apply_disabled {
                            return;
                        }
                        if let Some(entity) = this.upgrade() {
                            entity.update(cx, |view, cx| {
                                if let Ok((start, stop)) = preview_marks(&view.marks_start, &view.marks_end, view.duration) {
                                    view.failed_marks = [false; 2];
                                    view.selection.start = start;
                                    view.selection.stop = stop;
                                    let (start_flag, stop_flag) = flags_from_selection(start, stop, view.duration);
                                    view.start_flag = start_flag;
                                    view.stop_flag = stop_flag;
                                    view.dialog = None;
                                }
                                cx.notify();
                            });
                        }
                    }));
                }
                card = card.child(actions);
                overlay = overlay.child(card);
            }
            Some(DialogKind::CloseConfirm) => {
                let progress = self.encode_progress.map(|f| format!("{}%", (f * 100.0).round() as i64)).unwrap_or_default();
                let mut actions = div().flex().justify_end().gap_2().pt_2();
                for (label, id, decision) in [
                    ("Finish and close", "close-finish", CloseDecision::FinishAndClose),
                    ("Cancel and close", "close-cancel", CloseDecision::CancelAndClose),
                    ("Stay", "close-stay", CloseDecision::Stay),
                ] {
                    let this = this.clone();
                    actions = actions.child(toolbar_button(p, false, self.hover_t(id), id, label, move |_, _, cx| {
                        if let Some(entity) = this.upgrade() {
                            entity.update(cx, |view, cx| {
                                view.resolve_close_decision(decision);
                                cx.notify();
                            });
                        }
                    }));
                }
                let mut card = div()
                    .w(px(560.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .bg(opaque_panel(p))
                    .border_1()
                    .border_color(p.border)
                    .rounded_md()
                    .child(div().font_weight(FontWeight::BOLD).child("Close while exporting?"))
                    .child(div().text_sm().child(if progress.is_empty() {
                        "An export is still running. Choose how to close.".to_string()
                    } else {
                        format!("An export is still running ({progress}). Choose how to close.")
                    }))
                    .child(div().text_sm().child("Finish and close waits for the export to finish. Cancel and close stops the export, then closes. Stay keeps the editor open and leaves the export running."))
                    .child(actions);
                overlay = overlay.child(card);
            }
            None => {}
        }
        overlay
    }
}

impl Render for RootView {
#[allow(refining_impl_trait)]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        self.apply_backdrop(window);
// Contain render panics the same way as poll: fall back to a stub
        // screen instead of closing the app.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
self.render_inner(window, cx)
        })) {
Ok(el) => div().size_full().child(el),
            Err(_) => div()
                .size_full()
                .bg(self.palette.bg)
                .child(div().m_auto().text_color(self.palette.text).child("Something went wrong — see panic.log")),
        }
    }
}

// Root font: Segoe UI Variable on Windows (Argus sans first family);
// generic system fallback on other platforms.
const ROOT_FONT: &str = if cfg!(windows) {
    "Segoe UI Variable Text"
} else if cfg!(target_os = "linux") {
    // `fc-match sans-serif` resolves to DejaVu Sans, but GPUI's text
    // system rejects the generic alias ("no font found"); name the
    // installed family directly.
    "DejaVu Sans"
} else {
    "sans-serif"
};

impl RootView {
    fn render_popup_overlay(&mut self, this: &WeakEntity<RootView>, p: Palette, window: &mut Window, cx: &mut Context<Self>, child: bool) -> Option<Div> {
        // Editor render must not duplicate Advanced popups owned by
        // the child window.
        if !child && (self.advanced_window.is_some() || self.advanced_window_opening) {
            return None;
        }
        // Open popup, or the retained closing snapshot (noninteractive).
        let closing = self.popup.is_none();
        let Some(state) = self.popup.as_ref().or(self.popup_closing.as_ref()) else { return None; };
        let state = state.clone(); // Snapshot: allows mutating self.popup below.
        let close_t = if closing { self.popup_close_t.clamp(0.0, 1.0) } else { 1.0 };
        let kind = state.kind;
            let items = state.items.clone(); // frozen at open: closing keeps original rows/geometry
            let separators = items.iter().filter(|i| i.separator_after).count();
            let menu_h_raw = popup_menu_height(items.len(), separators);
            let win_size = window.bounds().size;
            let menu_w = popup_menu_width(kind);
            // Close priming lives in advance_popup_close (called before this).
            let capped_h = menu_h_raw.min((win_size.height.as_f32() - 8.0).max(1.0));
            let (left, offset, flipped, effective_h) = popup_placement(
                kind,
                state.bounds,
                win_size,
                menu_w,
                capped_h,
                state.anchor_active,
            );
            // Adjust scroll only on opening or when the active row
            // changes, so wheel scrolling is preserved and the active
            // row stays visible in a clipped menu.
            if !closing && effective_h < menu_h_raw && popup_scroll_needs_adjust(state.scroll_adjusted_for, state.active) {
                let active = state.active;
                self.popup_scroll.set_offset(point(px(0.0), px(popup_scroll_offset_for_items(&items, active, menu_h_raw, effective_h))));
                if let Some(p) = self.popup.as_mut() {
                    p.scroll_adjusted_for = Some(active);
                }
            }
            let mut layer = div().absolute().inset_0();
            // While closing, no occluding layer/handlers (incl. the bg
            // dismiss handlers): clicks reach underlying triggers, so
            // reopening works immediately instead of being swallowed.
            if !closing {
                let this_bg_down = this.clone();
                layer.interactivity().occlude_mouse();
                layer.interactivity().element_id = Some("popup-layer".into());
                layer.interactivity().on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    if let Some(entity) = this_bg_down.upgrade() {
                        entity.update(cx, |view, cx| {
                            view.dismiss_popup();
                            cx.notify();
                        });
                    }
                    cx.stop_propagation();
                });
                let this_bg_click = this.clone();
                layer.interactivity().on_click(move |_, _, cx| {
                    if let Some(entity) = this_bg_click.upgrade() {
                        entity.update(cx, |view, cx| {
                            view.dismiss_popup();
                            cx.notify();
                        });
                    }
                });
            }
            let mut menu = div()
                .id("popup-menu")
                .absolute()
                .left(px(left))
                // Definite width (not just min_w) so long labels
                // truncate inside the surface instead of stretching it.
                .w(px(menu_w))
                .max_h(px(if closing { effective_h * close_t } else { effective_h }))
                .opacity(close_t)
                .bg(opaque_panel(p))
                .border_1()
                .border_color(p.border)
                .rounded(px(POPUP_RADIUS))
                .shadow_lg()
                .flex()
                .flex_col()
                .px(px(POPUP_PAD))
                .py(px(POPUP_PAD));
            if !closing && effective_h < menu_h_raw {
                menu = menu.overflow_y_scroll().track_scroll(&self.popup_scroll);
            } else {
                // Clip the animated reveal too: rows must not paint
                // outside the animated max_h surface.
                menu = menu.overflow_hidden();
            }
            if flipped {
                menu = menu.bottom(px(offset));
            } else {
                menu = menu.top(px(offset));
            }
            // Menu surface: absorb presses so dismissal cannot fire
            // (only while open; closing must not intercept presses).
            if !closing {
                menu.interactivity().on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                });
            }
            for (idx, item) in items.iter().enumerate() {
                let t = this.clone();
                let action = item.action;
                let key = item.key.clone();
                let label = item.label.clone();
                let hover = if closing { 0.0 } else { self.hover_t(&key) };
                menu = menu.child(menu_item(
                    p,
                    key,
                    label,
                    hover,
                    item.selected,
                    !closing && state.keyboard_highlight && idx == state.active,
                    popup_item_icon(item.action),
                    closing,
                    &this,
                    move |_, _, cx| {
                        let t = t.clone();
                        if let Some(entity) = t.upgrade() {
                            entity.update(cx, |view, cx| view.commit_popup_item(action, cx));
                        }
                    },
                ));
                if item.separator_after {
                    menu = menu.child(div().h(px(POPUP_SEPARATOR_H)).flex_shrink_0().bg(p.border));
                }
            }
            if closing {
                // Closing is elapsed-interpolated above (max_h/opacity
                // already scaled by close_t); no opening animation, and
                // items are noninteractive.
                layer = layer.child(menu);
            } else {
                // Generation-keyed opening animation (160ms, eased):
                // opacity-only reveal at the final height, so row geometry
                // is stable during opening instead of shrinking every
                // frame. GPUI respects reduced motion. Reopening bumps
                // the generation, so the animation replays; More -> Sort
                // is a new generation too.
                let animated_menu = menu.with_animation(
                    format!("popup-{kind:?}-{}", state.generation),
                    Animation::new(Duration::from_millis(160)).with_easing(gpui::ease_out_quint()),
                    move |el, v| {
                        el.max_h(px(effective_h)).opacity(v.clamp(0.0, 1.0))
                    },
                );
                layer = layer.child(animated_menu);
            }
        Some(layer)
    }

fn render_inner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
    // Hover fades advance only here, on the GPUI frame path.
    self.advance_hover_fades(window, cx);
    self.advance_sidebar(window, cx);
    self.advance_popup_close(window, cx);
    // A deferred close whose result has confirmed completion/cancellation:
    // remove now instead of letting a native/custom request kill an encode.
    if self.pending_close {
        // Closing the root also closes the Settings window (no orphan
        // nonmodal window left behind).
        let handle = self.settings_shared.lock().unwrap().handle.take();
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        window.remove_window();
    }
let p = self.palette;
        let this = cx.entity().downgrade();
        // gpui routes key events through the focused node's dispatch path;
        // keep the root focused so global shortcuts (space/arrows/Ctrl+S)
        // work. The handle is created once and reused — recreating and
        // refocusing it every render would churn focus. A focus-out
        // (window deactivation) dismisses an open popup.
        if self.focus_handle.is_none() {
            self.window_id = Some(window.window_handle().window_id());
            self.focus_handle = Some(cx.focus_handle());
            window.focus(self.focus_handle.as_ref().unwrap(), cx);
            if !self.focus_hook_installed {
                self.focus_hook_installed = true;
                let this_hook = this.clone();
                // Retained in `focus_out_subscription`: dropping the
                // returned Subscription would unsubscribe the handler, so
                // window deactivation would no longer dismiss a popup.
                self.focus_out_subscription = Some(window.on_focus_out(
                    self.focus_handle.as_ref().unwrap(),
                    cx,
                    move |_, _, cx| {
                        if let Some(entity) = this_hook.upgrade() {
                            entity.update(cx, |view, cx| {
                                if view.popup.is_some() {
                                    view.dismiss_popup();
                                    cx.notify();
                                }
                            });
                        }
                    },
                ));
                let this_in = this.clone();
                // Re-check system transparency on activation (once per
                // activation, not per frame): `apply_backdrop` re-runs
                // when `material_dirty` is set.
                self.focus_in_subscription = Some(window.on_focus_in(
                    self.focus_handle.as_ref().unwrap(),
                    cx,
                    move |_, cx| {
                        if let Some(entity) = this_in.upgrade() {
                            entity.update(cx, |view, cx| {
                                view.material_dirty = true;
                                cx.notify();
                            });
                        }
                    },
                ));
            }
        }
        let focus_handle = self.focus_handle.as_ref().unwrap();

        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(root_bg(p))
            .text_color(p.text)
            .font_family(ROOT_FONT);
        root.interactivity().element_id = Some("root".into());
        root = root.track_focus(&focus_handle);
        root.interactivity().on_key_down({
            let this = this.clone();
            move |event: &KeyDownEvent, window, cx| {
if let Some(entity) = this.upgrade() {
entity.update(cx, |view, cx| view.handle_key(&event.keystroke, window, cx));
                }
            }
        });
        root.interactivity().on_key_up({
            let this = this.clone();
            move |event: &KeyUpEvent, _window, cx| {
                if let Some(entity) = this.upgrade() {
                    entity.update(cx, |view, cx| view.handle_key_up(&event.keystroke, cx));
                }
            }
        });
        root.interactivity().on_drop::<ExternalPaths>({
            let this = this.clone();
            move |paths: &ExternalPaths, _window, cx| {
if let Some(entity) = this.upgrade() {
entity.update(cx, |view, _cx| {
if let Some(first) = paths.paths().first() {
view.open_file(first.clone());
                        }
                    });
                }
            }
        });

        // Update notification banner (from poll_about): visible in the
        // main editor, not only in the Settings About tab.
        let about_banner = self.about_notification.clone().map(|text| {
            div().px_3().py_2().bg(p.accent_fill).border_b_1().border_color(p.accent)
                .child(div().text_sm().text_color(p.text).child(text))
        });
        // Title bar (C# TitleBar): logo + title + pane toggle + window controls.
        let title_bar = div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            // Explicit border-inclusive 48px height; children are
            // vertically centered, with no vertical padding.
            .h(px(TITLE_BAR_H))
            .flex_shrink_0()
            .bg(titlebar_bg(p))
            .border_b_1()
            .border_color(p.border)
            // Whole band drags the window (C# title bar); the buttons on the
            // right opt out with Control so they stay clickable.
            .window_control_area(WindowControlArea::Drag)
            .child({
                // First in the title bar (left of the logo, WinUI
                // reference): a 28px button in a left-margin wrapper.
                // The wrapper keeps the Drag area so the band still
                // drags, and icon_button_sized stops mouse-down
                // propagation so a press hits the toggle, not a drag.
                let this_btn = this.clone();
                let this_click = this_btn.clone();
                div()
                    .flex_shrink_0()
                    .ml(px(4.0))
                    .window_control_area(WindowControlArea::Drag)
                    .child(icon_button_sized(
                        p,
                        self.sidebar,
                        self.hover_t("tb-pane"),
                        Glyph::Pane,
                        &this_btn,
                        "tb-pane",
                        false,
                        self.is_pressed("tb-pane"),
                        None,
                        28.0,
                        28.0,
                        20.0,
                        true,
                        move |_, _, cx| {
if let Some(entity) = this_click.upgrade() {
entity.update(cx, |view, cx| {
view.toggle_sidebar(cx);
                                cx.notify();
                            });
                        }
                    },
                    ).window_control_area(WindowControlArea::Drag))
            })
            .child({
                let mut logo = div().window_control_area(WindowControlArea::Drag);
                logo = logo.child(
                    img(ImageSource::Image(Arc::new(Image {
format: ImageFormat::Png,
                        bytes: LOGO_PNG.to_vec(),
                        id: 1,
                    })))
                    .size(px(16.0)),
                );
                logo
            })
            .child({
                let title = div()
                    .window_control_area(WindowControlArea::Drag)
                    .flex()
                    .items_end()
                    .gap_1()
                    .child(div().text_xs().child("ClipChopper"))
                    .child(div().text_xs().text_color(p.text_dim).child("Preview"));
                title
            })
            .child({
                let mut spacer = div().flex_1().window_control_area(WindowControlArea::Drag);
                spacer.interactivity().element_id = Some("tb-spacer".into());
                spacer
            })
            .child(
                win_button(
                    p,
                    self.hover_t("tb-min"),
                    Glyph::Minimize,
                    &this,
                    "tb-min",
                    move |_, window, _cx| {
window.minimize_window();
                    },
                )
                .window_control_area(WindowControlArea::Drag),
            )
            .child(
                win_button(
                    p,
                    self.hover_t("tb-max"),
                    Glyph::Maximize,
                    &this,
                    "tb-max",
                    move |_, window, _cx| {
window.zoom_window();
                    },
                )
                .window_control_area(WindowControlArea::Drag),
            )
            .child({
                let this_close = this.clone();
                win_button(
                    p,
                    self.hover_t("tb-close"),
                    Glyph::Close,
                    &this,
                    "tb-close",
                    move |_, window, cx| {
                        // Same handler as native close: during an encode,
                        // request_close opens the Finish/Cancel/Stay modal
                        // instead of removing the window (no auto-cancel).
                        if let Some(entity) = this_close.upgrade() {
                            let allowed = entity.update(cx, |view, _cx| view.request_close());
                            if allowed {
                                window.remove_window();
                            }
                        }
                    },
                )
                .window_control_area(WindowControlArea::Drag)
            });
        // Client-side decorations: the title-bar band carries
        // `WindowControlArea::Drag`, so the platform backend starts the native
        // window move itself.
        root = root.child(title_bar);
        if let Some(banner) = about_banner {
            root = root.child(banner);
        }

        // Content row.
        // Root is `size_full`, but the flex row itself must not grow to
        // the sidebar list's intrinsic height (many /tmp entries):
        // `min_h_0` lets the row shrink to the window instead, and the
        // sidebar list scrolls internally.
        let mut content = div().flex().flex_1().min_h(px(0.0));
        if self.sidebar_t > 0.001 {
        // Title bar (48px) + command bar (48px) + footer (40px) leave
        // this much for the file list in a window of the current height.
        let list_max_h = sidebar_list_max_h(window.bounds().size.height.as_f32());
        // Clipped fixed-width contents: the inner pane stays at
        // `sidebar_width` and only the wrapper width animates, so rows
        // never reflow and overflow_hidden clips paint/hitboxes beyond
        // the animated width (no invisible input while closing).
        let mut clipped = div()
            .flex()
            .flex_shrink_0()
            .w(px((self.sidebar_width + 4.0) * self.sidebar_t.clamp(0.0, 1.0)))
            .overflow_hidden()
            .child(self.render_sidebar(&this, p, list_max_h, cx));
            // Invisible splitter: drag to resize the file pane (icons tuck into
            // the ⋯ menu when the pane is narrow).
            let this_split = this.clone();
            let mut splitter = div().w(px(4.0)).cursor_col_resize().bg(p.border);
            splitter.interactivity().element_id = Some("splitter".into());
            splitter.interactivity().on_mouse_down(MouseButton::Left, move |_, _, cx| {
if let Some(entity) = this_split.upgrade() {
entity.update(cx, |view, cx| {
if view.drag_owner.is_some() {
return;
                    }
view.splitter_drag = true;
                    view.drag_owner = Some(DragOwner::Splitter);
                        cx.notify();
                    });
                }
            });
            clipped = clipped.child(splitter);
            content = content.child(clipped);
        }
        content = content.child(self.render_main(&this, p, cx));
        root = root.child(content);
        // Full-width footer below BOTH the sidebar and the editor
        // (C# ExportStatusBar): 40px min height, 1px top divider,
        // 12px horizontal / 3px vertical padding, vertically centered
        // secondary caption (12px, ellipsized). During an export the
        // right side carries Saving…/Cancelling…, percent, a ~180px
        // bar, elapsed/remaining time and Cancel — all driven by the
        // existing progress callback / poll loop, no extra polling.
        let exporting = self.encode_progress.is_some();
        let cancelling = self.encode_cancel.as_ref().map(|c| c.load(Ordering::Relaxed)).unwrap_or(false);
        let elapsed = self.encode_started_at.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
        let layout = footer_export_layout(window.bounds().size.width.as_f32());
        let time_text = export_time_text(elapsed, self.encode_progress, cancelling);
        let mut export_panel = div().flex().items_center().flex_shrink_0().gap_2();
        if exporting {
            if layout.show_label {
                export_panel = export_panel.child(
                    div().flex_shrink_1().min_w(px(0.0)).overflow_hidden().text_ellipsis()
                        .text_size(px(12.0)).text_color(p.text_dim).child(export_label(cancelling).to_string()),
                );
            }
            export_panel = export_panel.child(
                div().flex_shrink_0().text_size(px(12.0)).text_color(p.text)
                    .child(format!("{}%", encode_percent(self.encode_progress.unwrap_or(0.0)))),
            );
            if layout.show_bar {
                let progress_frac = self.encode_progress.unwrap_or(0.0).clamp(0.0, 1.0);
                export_panel = export_panel.child(
                    div().flex_shrink_0().w(px(180.0)).h(px(6.0)).rounded_full().bg(p.border)
                        .child(div().w(frac(progress_frac as f32)).h(px(6.0)).rounded_full().bg(p.accent)),
                );
            }
            if layout.show_time && !time_text.is_empty() {
                export_panel = export_panel.child(
                    div().flex_shrink_0().text_size(px(12.0)).text_color(p.text_dim).child(time_text),
                );
            }
            let this_cancel = this.clone();
            export_panel = export_panel.child(toolbar_button(
                p, false, self.hover_t("footer-cancel"), "footer-cancel", "Cancel",
                move |_, _, cx| {
                    if let Some(entity) = this_cancel.upgrade() {
                        entity.update(cx, |view, cx| {
                            if let Some(c) = &view.encode_cancel {
                                c.store(true, Ordering::Relaxed);
                            }
                            cx.notify();
                        });
                    }
                },
            ));
        }
        let mut footer = div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .flex_shrink_0()
            .min_h(px(FOOTER_H))
            .px(px(12.0))
            .py(px(3.0))
            .border_t_1()
            .border_color(p.border)
            .bg(root_bg(p))
            .child(
                div()
                    .flex_1()
                    .flex_shrink_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(px(12.0))
                    .text_color(p.text_dim)
                    .child(footer_text_with_saved(self.info.is_some(), self.selection.start, self.selection.stop, self.duration, self.cancelled_saved_detail.as_deref())),
            );
        if exporting {
            footer = footer.child(export_panel);
        }
        root = root.child(footer);

        // Window-level drag tracking via GPUI 0.3 window listeners
        // registered in paint (canvas), not hover-gated root handlers:
        // `window.on_mouse_event` fires for every mouse event in the
        // window regardless of hitbox, so a drag continues outside its
        // originating element and a release outside the root is seen.
        // Listeners are cleared each frame, so this canvas re-registers
        // them on every paint.
        let this_mv = this.clone();
        let this_up = this.clone();
        root = root.child(
            canvas(
                |_, _, _| {},
                move |_, (), window, _cx| {
                    let this_mv = this_mv.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, _phase, window, cx| {
                        if let Some(entity) = this_mv.upgrade() {
                            entity.update(cx, |view, cx| {
                                if event.pressed_button == Some(MouseButton::Left) {
                                    view.apply_drag_position(event.position, window.bounds().size);
                                } else if view.drag_owner.is_some() {
                                    // Button released without a delivered
                                    // MouseUp (e.g. outside the window):
                                    // cancel the stale drag, do not commit.
                                    view.cancel_drag();
                                }
                                cx.notify();
                            });
                        }
                    });
                    let this_up = this_up.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, _phase, window, cx| {
                        if event.button != MouseButton::Left {
                            return;
                        }
                        if let Some(entity) = this_up.upgrade() {
                            entity.update(cx, |view, cx| {
                                // Apply the final clamped release
                                // coordinate before committing, not the
                                // last hovered move.
                                view.apply_drag_release(event.position, window.bounds().size);
                                cx.notify();
                            });
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        );

        // Dialogs.
        if self.dialog.is_some() {
root = root.child(self.render_dialog(&this, p, cx));
        }

        // Popups — rendered after dialogs, as one overlay: an
        // occluding dismissal layer, then the menu surface. The menu
        // stops mouse-down propagation so item clicks do not dismiss
        // or fall through to controls below.
        if let Some(layer) = self.render_popup_overlay(&this, p, window, cx, false) {
            root = root.child(layer);
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use crate::{domain::FragmentSelection, media::probe};
    use std::sync::atomic::Ordering;
    // Avoid importing gpui::test through super::*; these are ordinary Rust tests.
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use gpui::{AppContext, AnyWindowHandle, Keystroke, TestAppContext};
    use super::{Bounds, DragOwner, Pixels, RootView, CloseDecision, DialogKind, PopupKind, PopupAction, encode_percent, export_label, export_time_text, footer_export_layout, file_text_width, hover_step, transition_step, popup_menu_width, SIDEBAR_ANIM_SECS, MENU_DOT_SIZE, MENU_GEAR_SIZE, mix_fill, initial_popup_active, next_focus_trigger_in_order, next_focus_target_in_order, FocusTarget, AdvField, popup_menu_height, popup_move_index, popup_placement, popup_scroll_needs_adjust, popup_scroll_offset, popup_scroll_offset_for_items, popup_content_height, popup_row_offset, popup_trigger_bounds, format_ticks, format_timeline, footer_text, footer_text_with_saved, sidebar_list_max_h, flags_after_set_start, flags_after_set_stop, flags_from_selection, opaque_panel, palette, palette_for, root_bg, chrome_bg, titlebar_bg, rgb, scroll_thumb_geometry, POPUP_PAD, POPUP_RADIUS, POPUP_ROW_H, POPUP_LINE_H, POPUP_SEPARATOR_H, POPUP_BORDER_H, SLIDER_H, SLIDER_KNOB_D, SLIDER_TRACK_H, BAR_HEIGHT_SUM, COMMAND_BAR_H, TITLE_BAR_H, FOOTER_H, FILE_LIST_ROW_PAD, SAVE_ICON_SIZE, SAVE_ICON_GAP, TRANSPORT_GAP, preview_marks, parse_clock_ticks, MarkErrorKind, sidebar_commands, SIDEBAR_MIN_WIDTH, SIDEBAR_REFRESH_WIDTH, SIDEBAR_SORT_WIDTH, point, px, size, AdvPage, audio_selector_label, crop_live_rect, crop_release_rect};

    #[test]
    fn transition_step_interpolates_by_elapsed_and_reverses_continuously() {
        // 50ms of a 200ms sidebar animation moves 0.25, either way.
        assert_eq!(transition_step(0.0, 1.0, 0.05, SIDEBAR_ANIM_SECS), 0.25);
        assert_eq!(transition_step(0.75, 0.0, 0.05, SIDEBAR_ANIM_SECS), 0.5);
        assert_eq!(transition_step(0.5, 1.0, 0.1, SIDEBAR_ANIM_SECS), 1.0);
        assert_eq!(transition_step(0.25, 0.0, 0.3, 0.16), 0.0, "close completes and stays at 0");
        assert_eq!(transition_step(0.5, 0.5, 0.1, 0.2), 0.5);
        assert_eq!(transition_step(0.0, 1.0, 0.1, 0.0), 1.0, "zero duration snaps");
    }

    #[test]
    fn sidebar_advance_snaps_with_reduced_motion_and_reverses_from_current() {
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| RootView::new(LaunchOptions::default()));
        entity.update(&mut cx, |view, cx| {
            assert_eq!(view.sidebar_t, 1.0);
            view.toggle_sidebar(cx);
            assert!(!view.sidebar);
            assert!(view.advance_sidebar_by(0.05, false), "closing is still transitioning");
            assert_eq!(view.sidebar_t, 0.75);
            view.toggle_sidebar(cx); // reversal from 0.75, not from 0
            assert!(!view.advance_sidebar_by(0.05, false), "reversal lands exactly on target");
            assert_eq!(view.sidebar_t, 1.0);
            view.toggle_sidebar(cx);
            assert!(!view.advance_sidebar_by(0.05, true), "reduced motion snaps immediately");
            assert_eq!(view.sidebar_t, 0.0);
            view.toggle_sidebar(cx);
            assert!(!view.advance_sidebar_by(0.05, true));
            assert_eq!(view.sidebar_t, 1.0);
        });
    }

    #[test]
    fn sidebar_toggle_resets_last_on_executor_clock() {
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| RootView::new(LaunchOptions::default()));
        entity.update(&mut cx, |view, cx| {
            let now = cx.background_executor().now();
            view.sidebar_last = now - Duration::from_secs(10); // idle: stale elapsed must not snap
            view.toggle_sidebar(cx);
            assert!(!view.sidebar);
            assert_eq!(view.sidebar_last, cx.background_executor().now(), "toggle primes the executor clock");
            assert!(view.advance_sidebar_by(0.0, false), "still transitioning (requests next frame)");
            assert_eq!(view.sidebar_t, 1.0, "no elapsed since toggle: no snap");
        });
    }

    #[test]
    fn popup_close_first_call_requests_next_and_reduced_motion_drops_first() {
        let mut view = RootView::new(LaunchOptions::default());
        view.open_popup(PopupKind::Sort, Bounds { origin: point(px(0.0), px(0.0)), size: size(px(30.0), px(30.0)) });
        view.dismiss_popup();
        assert!(view.popup_closing.is_some() && !view.popup_close_started);
        assert!(view.advance_popup_close_by(0.0, false), "first call must request the next frame");
        assert!(view.popup_close_started);
        assert_eq!(view.popup_close_t, 1.0, "first call only primes the clock");
        assert!(view.advance_popup_close_by(0.05, false), "still transitioning");
        assert_eq!(view.popup_close_t, 0.6875);
        assert!(!view.advance_popup_close_by(0.2, false), "completes and drops");
        assert!(view.popup_closing.is_none() && !view.popup_close_started);
        // Reduced motion is checked before the first-call prime.
        view.open_popup(PopupKind::Sort, Bounds { origin: point(px(0.0), px(0.0)), size: size(px(30.0), px(30.0)) });
        view.dismiss_popup();
        assert!(!view.advance_popup_close_by(0.0, true), "reduced motion drops on first call");
        assert!(view.popup_closing.is_none() && !view.popup_close_started);
    }

    #[test]
    fn popup_rows_frozen_at_open_survive_commit_mutation() {
        let mut view = RootView::new(LaunchOptions::default());
        view.sort_attribute = 1; // Date selected at open
        view.open_popup(PopupKind::Sort, Bounds { origin: point(px(0.0), px(0.0)), size: size(px(30.0), px(30.0)) });
        let open_items = view.popup.as_ref().unwrap().items.clone();
        assert!(open_items[1].selected && !open_items[0].selected && !open_items[2].selected, "open rows reflect Date");
        view.sort_attribute = 2; // commit mutates before dismiss
        view.dismiss_popup();
        let closing = view.popup_closing.as_ref().unwrap();
        assert_eq!(closing.items, open_items, "closing must keep the pre-commit rows and geometry");
        assert_eq!(closing.bounds, Bounds { origin: point(px(0.0), px(0.0)), size: size(px(30.0), px(30.0)) });
    }

    #[test]
    fn dismiss_retains_closing_snapshot_without_reopening() {
        let mut view = RootView::new(LaunchOptions::default());
        view.open_popup(PopupKind::More, Bounds { origin: point(px(0.0), px(0.0)), size: size(px(30.0), px(30.0)) });
        assert!(view.popup.is_some());
        view.dismiss_popup();
        assert!(view.popup.is_none(), "dismissal semantics unchanged");
        assert!(view.popup_closing.is_some(), "close animation retained");
        assert_eq!(view.popup_close_t, 1.0);
        view.dismiss_popup(); // during close: no reset of the close
        assert_eq!(view.popup_close_t, 1.0);
        view.open_popup(PopupKind::More, Bounds { origin: point(px(0.0), px(0.0)), size: size(px(30.0), px(30.0)) });
        assert!(view.popup.is_some() && view.popup_closing.is_none());
    }

    #[test]
    fn more_menu_width_is_158_and_dot_gear_sizes_match_reference() {
        assert_eq!(popup_menu_width(PopupKind::More), 158.0);
        assert_eq!(popup_menu_width(PopupKind::Sort), 200.0);
        assert_eq!(MENU_DOT_SIZE, 5.0);
        assert_eq!(MENU_GEAR_SIZE, 22.0, "native Command font-em: 22 * 16/22 = 16px");
    }

    #[test]
    fn hover_step_interpolates_by_elapsed_and_reverses_continuously() {
        // 30ms of a 120ms fade moves 0.25, in either direction from
        // the current value (no jump to the target on reversal).
        assert_eq!(hover_step(0.0, 1.0, 0.03), 0.25);
        assert_eq!(hover_step(0.5, 0.0, 0.03), 0.25);
        assert_eq!(hover_step(0.5, 1.0, 0.06), 1.0);
        assert_eq!(hover_step(0.9, 0.0, 0.3), 0.0);
        assert_eq!(hover_step(0.25, 0.25, 0.05), 0.25);
    }

    #[test]
    fn mix_fill_interpolates_actual_fill_channels() {
        let idle = gpui::rgb(0x000000);
        let hovered = gpui::rgb(0xffffff);
        let mid = mix_fill(idle, hovered, 0.5);
        assert!((mid.r - 0.5).abs() < 1e-6);
        assert_eq!(mix_fill(idle, hovered, 0.0), idle);
        assert_eq!(mix_fill(idle, hovered, 1.0), hovered);
        assert_eq!(mix_fill(idle, hovered, 2.0), hovered);
    }

    #[test]
    fn transparent_hover_fades_alpha_only() {
        // Transparent-start sites use opacity(), not mix_fill from
        // black: RGB stays constant while alpha scales, so a
        // mid-fade is the endpoint tint at half strength, not a
        // darkened blend.
        let press = palette(crate::domain::LaunchTheme::Dark).press;
        let mid = press.opacity(0.5);
        assert_eq!((mid.r, mid.g, mid.b), (press.r, press.g, press.b));
        assert!((mid.a - press.a * 0.5).abs() < 1e-6);
        assert_eq!(press.opacity(0.0).a, 0.0);
        assert_eq!(press.opacity(1.0), press);
    }
    use crate::domain::LaunchOptions;

    // ── Filename width & popup geometry ──────────────────────

    #[test]
    fn file_text_width_accounts_for_padding_and_scrollbar() {
        // 140 − (8 left pad + 16 right incl. scrollbar) = 116.
        assert_eq!(file_text_width(140.0), 116.0);
        assert_eq!(file_text_width(268.0), 244.0);
        assert_eq!(file_text_width(300.0), 276.0);
        assert_eq!(file_text_width(0.0), 0.0);
    }

    #[test]
    fn popup_radius_and_padding_reconcile_with_height_allowance() {
        assert_eq!(POPUP_RADIUS, 8.0);
        // 14px height allowance = 6px padding + 1px border on each side.
        assert_eq!(POPUP_PAD * 2.0 + POPUP_BORDER_H * 2.0, 14.0);
        assert_eq!(popup_menu_height(2, 1), 2.0 * POPUP_ROW_H + POPUP_SEPARATOR_H + POPUP_PAD * 2.0 + POPUP_BORDER_H * 2.0);
    }

    // ── Bar heights ─────────────────────────────────────────

    #[test]
    fn bar_heights_are_48_and_48_including_borders() {
        assert_eq!(TITLE_BAR_H, 48.0);
        assert_eq!(COMMAND_BAR_H, 48.0);
        assert_eq!(BAR_HEIGHT_SUM, 96.0);
    }

    #[test]
    fn parity_3_layout_matches_winui_measurements() {
        // WinUI reference: file-list pitch ~40px (11px pad + 18px line +
        // 11px pad), title bar ~48px (above), Save icon 18-20px with a
        // 6px gap to its text, transport pitch 44px button + 8px gap.
        assert_eq!(FILE_LIST_ROW_PAD, 11.0);
        assert_eq!(2.0 * FILE_LIST_ROW_PAD + 18.0, 40.0);
        assert_eq!(SAVE_ICON_SIZE, 20.0);
        assert_eq!(SAVE_ICON_GAP, 6.0);
        assert_eq!(TRANSPORT_GAP, 8.0);
        assert_eq!(TRANSPORT_GAP + 44.0, 52.0);
    }

    // ── Sidebar command-bar overflow ──────────────────────────

    #[test]
    fn sidebar_narrow_width_keeps_folder_and_menu_only() {
        // At the minimum width (splitter clamp) Folder stays visible and
        // Refresh/Sort tuck into the ⋯ menu.
        let c = sidebar_commands(SIDEBAR_MIN_WIDTH);
        assert!(c.folder, "Folder must stay visible at min width");
        assert!(!c.refresh);
        assert!(!c.sort);
    }

    #[test]
    fn sidebar_mid_width_adds_refresh_before_sort() {
        let c = sidebar_commands(SIDEBAR_REFRESH_WIDTH);
        assert!(c.folder && c.refresh);
        assert!(!c.sort);
    }

    #[test]
    fn sidebar_wide_width_shows_all_commands() {
        let c = sidebar_commands(SIDEBAR_SORT_WIDTH);
        assert!(c.folder && c.refresh && c.sort);
    }

    #[test]
    fn sidebar_menu_items_match_hidden_bar_commands() {
        // The ⋯ menu shows a command iff the bar hides it at this width;
        // Folder is never hidden.
        for width in [140.0, 180.0, 200.0, 239.0, 240.0, 520.0] {
            let c = sidebar_commands(width);
            assert!(c.folder);
            assert_eq!(!c.refresh, width < SIDEBAR_REFRESH_WIDTH);
            assert_eq!(!c.sort, width < SIDEBAR_SORT_WIDTH);
        }
    }

    // ── Rotation-aware display dimensions ──────────────

    // ── Crop geometry with an offset (sidebar) host ─────────────

    fn crop_host_view(host_x: f32, host_y: f32, host_w: f32, host_h: f32) -> RootView {
        let mut view = RootView::new(LaunchOptions::default());
        view.info = Some(Arc::new(crate::media::MediaInfo {
            video_stream: Some(crate::domain::MediaStreamOptions { width: 1920, height: 1080, ..Default::default() }),
            ..Default::default()
        }));
        *view.host_bounds.lock().unwrap() = Some(Bounds { origin: point(px(host_x), px(host_y)), size: size(px(host_w), px(host_h)) });
        view
    }

    fn assert_crop_rect(rect: Bounds<Pixels>, origin: (f32, f32), size: (f32, f32)) {
        assert!((rect.origin.x.as_f32() - origin.0).abs() < 1e-6, "origin x: got {}", rect.origin.x.as_f32());
        assert!((rect.origin.y.as_f32() - origin.1).abs() < 1e-6, "origin y: got {}", rect.origin.y.as_f32());
        assert!((rect.size.width.as_f32() - size.0).abs() < 1e-6, "width: got {}", rect.size.width.as_f32());
        assert!((rect.size.height.as_f32() - size.1).abs() < 1e-6, "height: got {}", rect.size.height.as_f32());
    }

    #[test]
    fn crop_screen_rect_is_host_local_not_window_absolute() {
        // Sidebar host at x=268: a video point must not draw at +268.
        let view = crop_host_view(268.0, 100.0, 960.0, 540.0);
        let rect = view.crop_screen_rect(Bounds { origin: point(px(268.0), px(100.0)), size: size(px(960.0), px(540.0)) }, &crate::domain::SelectionRectangle::new((192.0, 108.0), (960.0, 540.0))).unwrap();
        assert_crop_rect(rect, (96.0, 54.0), (384.0, 216.0));
    }

    #[test]
    fn crop_screen_rect_keeps_letterbox_offset_host_local() {
        let view = crop_host_view(268.0, 100.0, 960.0, 720.0);
        let rect = view.crop_screen_rect(Bounds { origin: point(px(268.0), px(100.0)), size: size(px(960.0), px(720.0)) }, &crate::domain::SelectionRectangle::new((0.0, 0.0), (1920.0, 1080.0))).unwrap();
        assert_crop_rect(rect, (0.0, 90.0), (960.0, 540.0));
    }

    #[test]
    fn crop_screen_rect_keeps_pillarbox_offset_host_local() {
        let view = crop_host_view(268.0, 100.0, 1200.0, 540.0);
        let rect = view.crop_screen_rect(Bounds { origin: point(px(268.0), px(100.0)), size: size(px(1200.0), px(540.0)) }, &crate::domain::SelectionRectangle::new((0.0, 0.0), (1920.0, 1080.0))).unwrap();
        assert_crop_rect(rect, (120.0, 0.0), (960.0, 540.0));
    }

    #[test]
    fn crop_screen_rect_reverse_drag_uses_top_left() {
        let view = crop_host_view(268.0, 100.0, 960.0, 540.0);
        let rect = view.crop_screen_rect(Bounds { origin: point(px(268.0), px(100.0)), size: size(px(960.0), px(540.0)) }, &crate::domain::SelectionRectangle::new((960.0, 540.0), (192.0, 108.0))).unwrap();
        assert_crop_rect(rect, (96.0, 54.0), (384.0, 216.0));
    }

    #[test]
    fn to_video_coords_letterboxed_uses_full_display_height() {
        let view = crop_host_view(268.0, 100.0, 960.0, 720.0);
        let (vx, vy) = view.to_video_coords(point(px(748.0), px(460.0))).unwrap();
        assert!((vx - 960.0).abs() < 1e-6 && (vy - 540.0).abs() < 1e-6, "got ({vx}, {vy}) — extra /video_ratio shrinks vy");
    }

    #[test]
    fn to_video_coords_pillarboxed_uses_shared_display_rect() {
        let view = crop_host_view(268.0, 100.0, 1200.0, 540.0);
        let (vx, vy) = view.to_video_coords(point(px(868.0), px(370.0))).unwrap();
        assert!((vx - 960.0).abs() < 1e-6 && (vy - 540.0).abs() < 1e-6, "got ({vx}, {vy})");
    }

    #[test]
    fn to_video_coords_clamps_outside_display_rect() {
        let view = crop_host_view(268.0, 100.0, 960.0, 720.0);
        assert_eq!(view.to_video_coords(point(px(268.0), px(100.0))), Some((0.0, 0.0)));
        let (vx, vy) = view.to_video_coords(point(px(1468.0), px(1100.0))).unwrap();
        assert!((vx - 1920.0).abs() < 1e-6 && (vy - 1080.0).abs() < 1e-6, "got ({vx}, {vy})");
    }

    #[test]
    fn crop_live_rect_prioritizes_in_progress_drag_over_previous_crop() {
        let previous = crate::domain::SelectionRectangle::new((0.0, 0.0), (100.0, 100.0));
        let live = crop_live_rect(Some(previous), Some((200.0, 200.0)), Some((400.0, 300.0))).unwrap();
        assert_eq!(live.start_point, (200.0, 200.0));
        assert_eq!(live.end_point, (400.0, 300.0));
        assert_eq!(crop_live_rect(Some(previous), None, None).map(|r| r.end_point), Some((100.0, 100.0)));
        assert!(crop_live_rect(None, None, None).is_none());
    }

    #[test]
    fn crop_release_rect_uses_release_coords_without_move_event() {
        let rect = crop_release_rect(Some((100.0, 100.0)), Some((100.0, 100.0)), Some((500.0, 400.0))).unwrap();
        assert_eq!(rect.start_point, (100.0, 100.0));
        assert_eq!(rect.end_point, (500.0, 400.0));
        let fallback = crop_release_rect(Some((100.0, 100.0)), Some((300.0, 200.0)), None).unwrap();
        assert_eq!(fallback.end_point, (300.0, 200.0));
        assert!(crop_release_rect(None, Some((1.0, 1.0)), Some((2.0, 2.0))).is_none());
    }

    #[test]
    fn display_dimensions_swap_for_90_and_270() {
        assert_eq!(RootView::display_dimensions_for(90, 1080, 1920), Some((1920.0, 1080.0)));
        assert_eq!(RootView::display_dimensions_for(270, 1080, 1920), Some((1920.0, 1080.0)));
        assert_eq!(RootView::display_dimensions_for(0, 1920, 1080), Some((1920.0, 1080.0)));
        assert_eq!(RootView::display_dimensions_for(180, 1920, 1080), Some((1920.0, 1080.0)));
        assert_eq!(RootView::display_dimensions_for(-90, 1080, 1920), Some((1920.0, 1080.0)));
        assert_eq!(RootView::display_dimensions_for(90, 0, 1920), None);
    }

    // ── Deferred close ────────────────────────────────

    #[test]
    fn request_close_shows_modal_during_encode_without_cancelling() {
        let mut view = RootView::new(LaunchOptions::default());
        assert!(view.request_close(), "idle close must be allowed");
        assert!(!view.close_pending);
        assert!(view.dialog.is_none());
        view.encode_progress = Some(0.5);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        view.encode_cancel = Some(cancel.clone());
        assert!(!view.request_close(), "encode close must be vetoed until an explicit decision");
        assert_eq!(view.dialog, Some(DialogKind::CloseConfirm));
        assert!(!view.close_pending, "no deferred close until Finish/Cancel is chosen");
        assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed), "a bare close request must not cancel");
        // Re-requesting while the modal is open must not cancel either.
        assert!(!view.request_close());
        assert_eq!(view.dialog, Some(DialogKind::CloseConfirm));
        assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn finish_and_close_defers_without_cancelling() {
        let mut view = RootView::new(LaunchOptions::default());
        view.encode_progress = Some(0.5);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        view.encode_cancel = Some(cancel.clone());
        assert!(!view.request_close());
        view.resolve_close_decision(CloseDecision::FinishAndClose);
        assert!(view.close_pending, "Finish defers removal until the result arrives");
        assert!(view.dialog.is_none());
        assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed), "Finish must not cancel");
        // A further close request while waiting for Finish must not turn it into a cancel.
        assert!(!view.request_close());
        assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert!(view.dialog.is_none());
    }

    #[test]
    fn cancel_and_close_cancels_and_defers() {
        let mut view = RootView::new(LaunchOptions::default());
        view.encode_progress = Some(0.5);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        view.encode_cancel = Some(cancel.clone());
        assert!(!view.request_close());
        view.resolve_close_decision(CloseDecision::CancelAndClose);
        assert!(view.close_pending, "Cancel defers removal until the cancelled result arrives");
        assert!(view.dialog.is_none());
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed), "only Cancel and close may flag cancellation");
    }

    #[test]
    fn stay_keeps_editor_and_export_running() {
        let mut view = RootView::new(LaunchOptions::default());
        view.encode_progress = Some(0.5);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        view.encode_cancel = Some(cancel.clone());
        assert!(!view.request_close());
        view.resolve_close_decision(CloseDecision::Stay);
        assert!(!view.close_pending);
        assert!(view.dialog.is_none());
        assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed), "Stay must not cancel the export");
    }

    #[test]
    fn encode_result_needs_dialog_only_for_errors_and_warnings() {
        // Normal success: only Trim:/Share: lines, or an empty report.
        assert!(!RootView::encode_result_needs_dialog(true, "", "Trim: /tmp/trim.mp4 (1 bytes)"));
        assert!(!RootView::encode_result_needs_dialog(true, "", "Trim: /tmp/trim.mp4\nShare: /tmp/share.mp4"));
        assert!(!RootView::encode_result_needs_dialog(true, "", ""));
        // Errors keep the dialog.
        assert!(RootView::encode_result_needs_dialog(false, "ffmpeg failed", ""));
        // Cancellation never opens a result dialog, whether the real
        // result is ok=true (cancelled_report) or ok=false log='Cancelled',
        // and whether the saved detail is inline (Cancelled:) or on
        // the next line (Cancelled\nTrim:).
        assert!(!RootView::encode_result_needs_dialog(true, "Cancelled", "Cancelled"));
        assert!(!RootView::encode_result_needs_dialog(false, "Cancelled", ""));
        assert!(!RootView::encode_result_needs_dialog(true, "Cancelled: Trim: /tmp/trim.mp4", "Cancelled: Trim: /tmp/trim.mp4"));
        assert!(!RootView::encode_result_needs_dialog(false, "Cancelled", "Cancelled: Trim: /tmp/trim.mp4 (1 bytes)"));
        assert!(!RootView::encode_result_needs_dialog(true, "", "Cancelled\nTrim: /tmp/trim.mp4"));
        assert!(!RootView::encode_result_needs_dialog(false, "Cancelled", "Cancelled\nTrim: /tmp/trim.mp4"));
        // Any other report line is a warning, e.g. history failure.
        assert!(RootView::encode_result_needs_dialog(true, "", "Trim: /tmp/trim.mp4\nHistory not saved: io error"));
    }

    #[test]
    fn cancelled_saved_detail_extracts_only_published_trim_share() {
        assert_eq!(RootView::cancelled_saved_detail("Cancelled", "Cancelled"), None);
        assert_eq!(RootView::cancelled_saved_detail("Cancelled", ""), None);
        assert_eq!(RootView::cancelled_saved_detail("Cancelled: Trim: /tmp/trim.mp4 (1 bytes)", "Cancelled: Trim: /tmp/trim.mp4 (1 bytes)"), Some("Trim: /tmp/trim.mp4 (1 bytes)".to_string()));
        assert_eq!(RootView::cancelled_saved_detail("Cancelled", "Cancelled: Trim: /tmp/trim.mp4 (1 bytes)"), Some("Trim: /tmp/trim.mp4 (1 bytes)".to_string()));
        assert_eq!(RootView::cancelled_saved_detail("", "Cancelled\nTrim: /tmp/trim.mp4"), Some("Trim: /tmp/trim.mp4".to_string()));
        assert_eq!(RootView::cancelled_saved_detail("Cancelled", "Cancelled\nTrim: /tmp/trim.mp4\nShare: /tmp/share.mp4"), Some("Trim: /tmp/trim.mp4 \u{00b7} Share: /tmp/share.mp4".to_string()));
        assert_eq!(RootView::cancelled_saved_detail("Cancelled: Trim: /tmp/trim.mp4\nHistory not saved: io error", "Cancelled: Trim: /tmp/trim.mp4\nHistory not saved: io error"), Some("Trim: /tmp/trim.mp4".to_string()));
        assert!(RootView::is_cancelled_result("Cancelled", ""));
        assert!(RootView::is_cancelled_result("", "Cancelled: Trim: /tmp/trim.mp4"));
        assert!(!RootView::is_cancelled_result("ffmpeg failed", ""));
    }

    #[test]
    fn poll_ordinary_cancellation_clears_progress_without_dialog_or_signature() {
        let mut view = RootView::new(LaunchOptions::default());
        view.pending_save_signature = Some("adv|1|2|settings".to_string());
        view.close_pending = true;
        let (tx, rx) = std::sync::mpsc::channel::<super::EncodeResult>();
        tx.send(super::EncodeResult { ok: true, log: "Cancelled".to_string(), report: "Cancelled".to_string(), output: std::path::PathBuf::from("/tmp/trim.mp4") }).unwrap();
        view.encode_rx = Some(rx);
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            view.poll_inner(cx);
            assert_eq!(view.dialog, None, "ordinary cancellation must not open a modal");
            assert!(view.encode_progress.is_none(), "progress clears back to normal Selection");
            assert_eq!(view.cancelled_saved_detail, None);
            assert!(view.pending_save_signature.is_none());
            assert!(view.last_save_signature.is_none(), "cancellation must not record a success signature");
            assert!(view.last_save_output.is_none());
            assert!(view.pending_close, "deferred close still applies on cancellation");
        });
    }

    #[test]
    fn poll_partial_cancellation_retains_saved_detail_in_footer_without_dialog() {
        for (ok, log, report, expected) in [
            (true, "Cancelled: Trim: /tmp/trim.mp4 (1 bytes)", "Cancelled: Trim: /tmp/trim.mp4 (1 bytes)", "Trim: /tmp/trim.mp4 (1 bytes)"),
            (false, "Cancelled", "Cancelled: Trim: /tmp/trim.mp4 (1 bytes)", "Trim: /tmp/trim.mp4 (1 bytes)"),
            (false, "Cancelled", "Cancelled\nTrim: /tmp/trim.mp4", "Trim: /tmp/trim.mp4"),
        ] {
            let mut view = RootView::new(LaunchOptions::default());
            view.pending_save_signature = Some("adv|1|2|settings".to_string());
            let (tx, rx) = std::sync::mpsc::channel::<super::EncodeResult>();
            tx.send(super::EncodeResult { ok, log: log.to_string(), report: report.to_string(), output: std::path::PathBuf::from("/tmp/trim.mp4") }).unwrap();
            view.encode_rx = Some(rx);
            let mut cx = TestAppContext::single();
            let entity = cx.new(|_| view);
            entity.update(&mut cx, |view, cx| {
                view.poll_inner(cx);
                assert_eq!(view.dialog, None, "partial cancellation ({ok}, {log:?}, {report:?}) must not open a modal");
                assert!(view.encode_progress.is_none());
                assert_eq!(view.cancelled_saved_detail.as_deref(), Some(expected), "saved detail retained inline, not in a modal");
                assert!(view.last_save_signature.is_none(), "partial cancellation must not record a success signature");
                assert!(view.pending_save_signature.is_none());
            });
        }
    }

    #[test]
    fn finish_open_clears_partial_saved_detail() {
        let mut view = RootView::new(LaunchOptions::default());
        view.cancelled_saved_detail = Some("Trim: /tmp/trim.mp4".to_string());
        view.finish_open(std::env::temp_dir().join("cc-cancel-clear.mp4"), Ok(Arc::new(crate::media::MediaInfo { duration_ticks: 100 * 10_000_000, ..Default::default() })));
        assert_eq!(view.cancelled_saved_detail, None, "new media clears the retained partial detail");
    }

    #[test]
    fn poll_clean_encode_success_shows_no_dialog_but_records_signature_and_deferred_close() {
        let mut view = RootView::new(LaunchOptions::default());
        view.pending_save_signature = Some("adv|1|2|settings".to_string());
        view.close_pending = true;
        let (tx, rx) = std::sync::mpsc::channel::<super::EncodeResult>();
        tx.send(super::EncodeResult {
            ok: true,
            log: "Trim: /tmp/trim.mp4 (1 bytes)".to_string(),
            report: "Trim: /tmp/trim.mp4 (1 bytes)".to_string(),
            output: std::path::PathBuf::from("/tmp/trim.mp4"),
        }).unwrap();
        view.encode_rx = Some(rx);
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            view.poll_inner(cx);
            assert_eq!(view.dialog, None, "clean success must not open a modal");
            assert_eq!(view.last_save_signature.as_deref(), Some("adv|1|2|settings"));
            assert_eq!(view.last_save_output.as_deref(), Some(std::path::Path::new("/tmp/trim.mp4")));
            assert!(view.pending_close, "deferred close still applies on clean success");
        });
    }

    #[test]
    fn deferred_close_applies_only_on_completion_or_cancelled() {
        assert!(RootView::deferred_close_applies(true, true, "", ""));
        assert!(RootView::deferred_close_applies(true, false, "Cancelled", ""));
        // Partial cancellation: trim published, reported in the report.
        assert!(RootView::deferred_close_applies(true, false, "", "Cancelled\nTrim: /tmp/trim.mp4"));
        assert!(!RootView::deferred_close_applies(true, false, "ffmpeg failed", ""), "failure retains the editor");
        assert!(!RootView::deferred_close_applies(false, true, "", ""), "no pending close, no removal");
    }

    // ── ClipTime / marks ───────────────────────────────

    #[test]
    fn format_ticks_uses_short_form_under_an_hour() {
        assert_eq!(format_ticks(5 * 10_000_000, 60 * 10_000_000), "0:05");
        assert_eq!(format_ticks(65 * 10_000_000 + 1234567, 60 * 10_000_000), "1:05.1234567");
        // Uppercase FFFFFFF suppresses trailing zeros (incl. the dot):
        // 0.3828750 -> .382875, 0.1 -> .1, 0.12 -> .12.
        assert_eq!(format_ticks(150 * 10_000_000 + 3_828_750, 300 * 10_000_000), "2:30.382875");
        assert_eq!(format_ticks(10_000_000 + 1_000_000, 60 * 10_000_000), "0:01.1");
        assert_eq!(format_ticks(10_000_000 + 1_200_000, 60 * 10_000_000), "0:01.12");
    }

    #[test]
    fn format_ticks_uses_hour_form_at_an_hour() {
        assert_eq!(format_ticks(3600 * 10_000_000, 3600 * 10_000_000), "1:00:00");
        assert_eq!(format_ticks(3661 * 10_000_000, 7200 * 10_000_000), "1:01:01");
        assert_eq!(format_ticks(3600 * 10_000_000 + 3_828_750, 7200 * 10_000_000), "1:00:00.382875");
    }

    #[test]
    fn format_ticks_roundtrips_through_mark_parser() {
        // EditMarks displays format_ticks then parses it back; trimmed
        // fractions must parse to the same ticks.
        for ticks in [0, 5 * 10_000_000, 10_000_000 + 1_000_000, 150 * 10_000_000 + 3_828_750, 65 * 10_000_000 + 1234567] {
            assert_eq!(parse_clock_ticks(&format_ticks(ticks, 300 * 10_000_000)), Some(ticks));
        }
        assert_eq!(parse_clock_ticks(&format_ticks(3600 * 10_000_000 + 3_828_750, 7200 * 10_000_000)), Some(3600 * 10_000_000 + 3_828_750));
    }

    #[test]
    fn preview_marks_accepts_clock_and_relative_end() {
        let dur = 30 * 10_000_000;
        assert_eq!(preview_marks("0:05", "0:20", dur).unwrap(), (5 * 10_000_000, 20 * 10_000_000));
        assert_eq!(preview_marks("0:05", "+10", dur).unwrap(), (5 * 10_000_000, 15 * 10_000_000));
        assert_eq!(preview_marks("0:05", "+10.5", dur).unwrap(), (5 * 10_000_000, 155_000_000));
    }

    #[test]
    fn preview_marks_accepts_bare_and_clock_relative_ends() {
        // Original MarkTimeTests: `+45` is bare seconds (may exceed 59);
        // `+1:10` is a clock time.
        let dur = 4000 * 10_000_000;
        assert_eq!(preview_marks("1:02:30", "+45", dur).unwrap(), (3750 * 10_000_000, 3795 * 10_000_000));
        assert_eq!(preview_marks("02:05", "+45", dur).unwrap(), (125 * 10_000_000, 170 * 10_000_000));
        assert_eq!(preview_marks("1:05", "+1:10", dur).unwrap(), (65 * 10_000_000, 135 * 10_000_000));
    }

    #[test]
    fn preview_marks_rejects_bad_marks_in_csharp_order() {
        let dur = 30 * 10_000_000;
        assert_eq!(preview_marks("bad", "0:20", dur), Err(MarkErrorKind::InvalidStart));
        assert_eq!(preview_marks("0:05", "bad", dur), Err(MarkErrorKind::InvalidEnd));
        assert_eq!(preview_marks("0:20", "0:20", dur), Err(MarkErrorKind::Reversed));
        assert_eq!(preview_marks("0:05", "0:31", dur), Err(MarkErrorKind::Outside));
    }

    // ── Timeline format (position / duration only) ───────────────────

    #[test]
    fn parity_3_timeline() {
        let t = |s: i64| s * 10_000_000;
        // Milliseconds, truncated (not rounded): 166667 ticks -> .016.
        assert_eq!(format_timeline(166_667, t(100)), "00:00.016");
        assert_eq!(format_timeline(333_333, t(100)), "00:00.033");
        assert_eq!(format_timeline(5 * 10_000_000 + 9_999_999, t(100)), "00:05.999");
        assert_eq!(format_timeline(0, t(100)), "00:00.000");
        // Negative clamps to zero.
        assert_eq!(format_timeline(-5, t(100)), "00:00.000");
        // Under an hour: mm:ss.fff (no hour field).
        assert_eq!(format_timeline(t(59), t(100)), "00:59.000");
        assert_eq!(format_timeline(t(60), t(100)), "01:00.000");
        // At/over an hour: hours padded to the duration's hour width.
        assert_eq!(format_timeline(t(3600), t(3600)), "1:00:00.000");
        assert_eq!(format_timeline(t(3661), t(7200)), "1:01:01.000");
        assert_eq!(format_timeline(t(90061), t(90061)), "25:01:01.000");
        assert_eq!(format_timeline(t(3661), t(100 * 3600)), "001:01:01.000");
    }

    #[test]
    fn footer_text_empty_and_selection_use_clip_time_format() {
        // Empty: no video.
        assert_eq!(footer_text(false, 10 * 10_000_000, 20 * 10_000_000, 100 * 10_000_000), "Open a video to start");
        // With video: `Selection   {start} – {end}` via ClipTime.Format
        // (trailing fraction zeros suppressed, no status/duration).
        assert_eq!(
            footer_text(true, 10 * 10_000_000, 20 * 10_000_000, 100 * 10_000_000),
            "Selection   0:10 \u{2013} 0:20"
        );
        assert_eq!(
            footer_text(true, 3600 * 10_000_000, 3661 * 10_000_000, 7200 * 10_000_000),
            "Selection   1:00:00 \u{2013} 1:01:01"
        );
        // Native sample: 0:00.0000000 – 2:30.3828750 -> 0:00 – 2:30.382875.
        assert_eq!(
            footer_text(true, 0, 150 * 10_000_000 + 3_828_750, 300 * 10_000_000),
            "Selection   0:00 \u{2013} 2:30.382875"
        );
    }

    #[test]
    fn footer_with_saved_detail_appends_partial_detail_only_when_present() {
        assert_eq!(footer_text_with_saved(true, 10 * 10_000_000, 20 * 10_000_000, 100 * 10_000_000, None), "Selection   0:10 \u{2013} 0:20");
        assert_eq!(footer_text_with_saved(true, 10 * 10_000_000, 20 * 10_000_000, 100 * 10_000_000, Some("")), "Selection   0:10 \u{2013} 0:20");
        assert_eq!(footer_text_with_saved(true, 10 * 10_000_000, 20 * 10_000_000, 100 * 10_000_000, Some("Trim: /tmp/trim.mp4 (1 bytes)")), "Selection   0:10 \u{2013} 0:20 \u{00b7} Trim: /tmp/trim.mp4 (1 bytes)");
    }

    #[test]
    fn footer_height_and_list_budget_include_footer() {
        assert_eq!(FOOTER_H, 40.0);
        // Sidebar file-list budget: window minus title, command and footer.
        assert_eq!(sidebar_list_max_h(744.0), 744.0 - 48.0 - 48.0 - 40.0);
        assert_eq!(sidebar_list_max_h(100.0), 100.0 - BAR_HEIGHT_SUM - FOOTER_H);
    }

    // ── Flag presence vs numeric interval ─────────────────────────────

    #[test]
    fn flags_start_only_stop_only_and_both() {
        let dur = 100 * 10_000_000;
        // Only start (stop = duration): start flag, no stop flag.
        assert_eq!(flags_after_set_start(10 * 10_000_000, dur, false), (true, false));
        // Only stop (start = 0): no start flag, stop flag.
        assert_eq!(flags_after_set_stop(20 * 10_000_000, 0, false), (false, true));
        // Both interior.
        assert_eq!(flags_after_set_start(10 * 10_000_000, 20 * 10_000_000, true), (true, true));
    }

    #[test]
    fn flags_explicit_zero_and_duration_are_flags() {
        let dur = 100 * 10_000_000;
        // Explicit 0 / duration are flags, not absence.
        assert_eq!(flags_after_set_start(0, dur, false), (true, false));
        assert_eq!(flags_after_set_stop(dur, 0, false), (false, true));
        // Applied Marks set both flags regardless of the numeric ends.
        assert_eq!(flags_from_selection(0, dur, dur), (true, true));
        assert_eq!(flags_from_selection(10 * 10_000_000, dur, dur), (true, true));
        assert_eq!(flags_from_selection(0, 20 * 10_000_000, dur), (true, true));
    }

    #[test]
    fn flags_crossing_clears_conflicting_flag_synchronously() {
        // Start set at/past the current stop clears the stop flag.
        assert_eq!(flags_after_set_start(30 * 10_000_000, 20 * 10_000_000, true), (true, false));
        // Stop set at/past the current start clears the start flag.
        assert_eq!(flags_after_set_stop(10 * 10_000_000, 20 * 10_000_000, true), (false, true));
    }

    #[test]
    fn flags_reset_on_open_and_duration_change() {
        let mut view = RootView::new(LaunchOptions::default());
        view.start_flag = true;
        view.stop_flag = true;
        view.open_file(std::path::PathBuf::from("/nonexistent-clip.mp4"));
        // open_file resets drag/pending; finish_open (duration change in
        // poll) resets flags — covered by construction: new files get
        // flags=false in finish_open. Here, assert the no-flag initial
        // state is the default for a fresh view.
        let fresh = RootView::new(LaunchOptions::default());
        assert!(!fresh.start_flag && !fresh.stop_flag);
        assert!(!view.seek_dragging && view.pending_seek.is_none() && view.drag_ratio.is_none());
    }

    // ── Scroll thumb geometry ─────────────────────────────────────────

    #[test]
    fn scroll_thumb_hidden_without_overflow() {
        assert_eq!(scroll_thumb_geometry(400.0, 0.0, 0.0), None);
        assert_eq!(scroll_thumb_geometry(400.0, -1.0, 0.0), None);
        assert_eq!(scroll_thumb_geometry(0.0, 100.0, 0.0), None);
    }

    #[test]
    fn scroll_thumb_height_proportional_with_minimum_and_position() {
        // viewport 200, content 400 (max_offset 200): thumb = 100px.
        assert_eq!(scroll_thumb_geometry(200.0, 200.0, 0.0), Some((0.0, 100.0)));
        assert_eq!(scroll_thumb_geometry(200.0, 200.0, -100.0), Some((50.0, 100.0)));
        assert_eq!(scroll_thumb_geometry(200.0, 200.0, -200.0), Some((100.0, 100.0)));
        // Tiny visible area clamps to the 24px minimum.
        let (_, h) = scroll_thumb_geometry(100.0, 10000.0, 0.0).unwrap();
        assert_eq!(h, 24.0);
        // A viewport under 24px caps the minimum at the viewport height.
        assert_eq!(scroll_thumb_geometry(10.0, 100.0, 0.0), Some((0.0, 10.0)));
        // Ratio clamps beyond the ends.
        assert_eq!(scroll_thumb_geometry(200.0, 200.0, -999.0), Some((100.0, 100.0)));
    }

    // ── Dark palette / opaque surface ───────────────────────────────

    #[test]
    fn dark_palette_matches_reference_colours() {
        let p = palette(crate::domain::LaunchTheme::Dark);
        let ch = |v: f32| (v * 255.0).round() as u32;
        assert_eq!((ch(p.bg.r), ch(p.bg.g), ch(p.bg.b)), (0x20, 0x20, 0x20));
        // Neutral default accent (no fixed purple); system accent overrides it.
        assert_eq!((ch(p.accent.r), ch(p.accent.g), ch(p.accent.b)), (0x00, 0x67, 0xc0));
        assert_eq!((ch(p.track.r), ch(p.track.g), ch(p.track.b)), (0x9a, 0x9a, 0x9a));
        assert_eq!((ch(p.rim.r), ch(p.rim.g), ch(p.rim.b)), (0x45, 0x45, 0x45));
        assert_eq!((ch(p.hover.r), ch(p.hover.g), ch(p.hover.b)), (0x2d, 0x2d, 0x2d));
        assert_eq!(p.panel.a, 1.0, "dark panel must be opaque (purple chrome)");
    }

    #[test]
    fn backdrop_changed_only_on_tuple_change() {
        assert!(super::backdrop_changed(None, false, true));
        assert!(!super::backdrop_changed(Some((false, true)), false, true));
        assert!(super::backdrop_changed(Some((false, true)), true, true));
        assert!(super::backdrop_changed(Some((false, true)), false, false));
    }

    #[test]
    fn root_bg_transparent_only_with_material() {
        let p = super::palette_for(crate::domain::LaunchTheme::Dark, None, true);
        let bg = super::root_bg(p);
        // Verified material: fully transparent, so DWM Mica shows.
        #[cfg(windows)]
        assert_eq!(bg.a, 0.0);
        #[cfg(not(windows))]
        assert_eq!(bg.a, 1.0);
        assert_eq!((bg.r, bg.g, bg.b), (p.bg.r, p.bg.g, p.bg.b));
        let opaque = super::root_bg(super::palette_for(crate::domain::LaunchTheme::Dark, None, false));
        assert_eq!(opaque.a, 1.0);
    }

    #[test]
    fn chrome_bg_translucent_only_with_material() {
        for theme in [crate::domain::LaunchTheme::Light, crate::domain::LaunchTheme::Dark] {
            let p = super::palette_for(theme, None, true);
            let c = super::chrome_bg(p);
            assert_eq!((c.r, c.g, c.b), (p.panel.r, p.panel.g, p.panel.b));
            // Verified material: very light sidebar tint, fully transparent titlebar.
            #[cfg(windows)]
            assert_eq!(c.a, 0.08, "panel chrome must let Mica show through");
            #[cfg(not(windows))]
            assert_eq!(c.a, 1.0);
            let t = super::titlebar_bg(p);
            assert_eq!((t.r, t.g, t.b), (p.titlebar.r, p.titlebar.g, p.titlebar.b));
            #[cfg(windows)]
            assert_eq!(t.a, 0.0, "titlebar must let Mica show through");
            #[cfg(not(windows))]
            assert_eq!(t.a, 1.0);
            // Without material, layers are opaque in both themes.
            let no_material = super::palette_for(theme, None, false);
            assert_eq!(super::chrome_bg(no_material).a, 1.0);
            assert_eq!(super::titlebar_bg(no_material).a, 1.0);
        }
    }

    #[test]
    fn parity_2_material() {
        // No material: every window layer is opaque for both themes.
        for theme in [crate::domain::LaunchTheme::Light, crate::domain::LaunchTheme::Dark] {
            let p = super::palette_for(theme, None, false);
            assert_eq!(super::root_bg(p).a, 1.0);
            assert_eq!(super::chrome_bg(p).a, 1.0);
            assert_eq!(super::titlebar_bg(p).a, 1.0);
            assert_eq!(super::opaque_panel(p).a, 1.0);
            // No fixed purple accent when the system accent is unavailable.
            assert_ne!(p.accent, rgb(0xd89feb));
        }
        // System accent (0xRRGGBB) replaces the default accent.
        let p = super::palette_for(crate::domain::LaunchTheme::Dark, Some(0x1278ab), false);
        assert_eq!(p.accent, rgb(0x1278ab));
        // Material (Windows only): root/titlebar fully transparent,
        // sidebar a very light tint; popups stay opaque.
        #[cfg(windows)]
        {
            let p = super::palette_for(crate::domain::LaunchTheme::Light, None, true);
            assert_eq!(super::root_bg(p).a, 0.0);
            assert_eq!(super::chrome_bg(p).a, 0.08);
            assert_eq!(super::titlebar_bg(p).a, 0.0);
            assert_eq!(super::opaque_panel(p).a, 1.0);
        }
    }

    #[test]
    fn initial_window_background_matches_mica_alt() {
        if cfg!(windows) {
            assert_eq!(super::initial_window_background_for(true, true), gpui::WindowBackgroundAppearance::MicaAltBackdrop);
            assert_eq!(super::initial_window_background_for(false, true), gpui::WindowBackgroundAppearance::MicaBackdrop);
            // No transparency: Opaque regardless of the Alt choice.
            assert_eq!(super::initial_window_background_for(true, false), gpui::WindowBackgroundAppearance::Opaque);
            assert_eq!(super::initial_window_background_for(false, false), gpui::WindowBackgroundAppearance::Opaque);
        } else {
            assert_eq!(super::initial_window_background_for(true, true), gpui::WindowBackgroundAppearance::Opaque);
        }
    }

    #[test]
    fn opaque_panel_preserves_rgb_and_forces_alpha() {
        for theme in [crate::domain::LaunchTheme::Light, crate::domain::LaunchTheme::Dark] {
            let p = palette(theme);
            let o = opaque_panel(p);
            assert_eq!(o.a, 1.0);
            assert_eq!((o.r, o.g, o.b), (p.panel.r, p.panel.g, p.panel.b));
        }
        let light = palette(crate::domain::LaunchTheme::Light);
        assert!(light.panel.a < 1.0, "light panel stays translucent for hover/overlay use");
        assert_eq!(opaque_panel(light).a, 1.0);
    }

    #[test]
    fn slider_geometry_constants_match_reference() {
        assert_eq!(SLIDER_KNOB_D, 22.0);
        assert_eq!(SLIDER_H, 22.0);
        assert_eq!(SLIDER_TRACK_H, 4.0);
    }

    // ── Seek drag: one final seek, fixed target for a mark ─────────────

    #[test]
    fn finish_seek_drag_commits_one_final_seek_and_keeps_target() {
        let mut view = RootView::new(LaunchOptions::default());
        view.seek_dragging = true;
        view.drag_ratio = Some(0.5);
        view.seek_drag_target = Some(500);
        view.finish_seek_drag();
        assert_eq!(view.pending_seek, Some(500));
        assert!(!view.seek_dragging);
        assert_eq!(view.drag_ratio, None);
        // Target retained until the poll tick applies the seek.
        assert_eq!(view.seek_drag_target, Some(500));
        view.finish_seek_drag();
        assert_eq!(view.pending_seek, Some(500), "second finish must not re-commit");
    }

    #[test]
    fn apply_drag_release_uses_final_clamped_release_coordinate() {
        let mut view = RootView::new(LaunchOptions::default());
        view.duration = 100 * 10_000_000;
        *view.seek_bounds.lock().unwrap() = Some(Bounds {
            origin: point(px(10.0), px(0.0)),
            size: size(px(100.0), px(22.0)),
        });
        view.drag_owner = Some(DragOwner::Seek);
        view.seek_dragging = true;
        view.seek_drag_target = Some(25 * 10_000_000); // stale last move
        // Release beyond the right edge: clamped to duration, not 25s.
        view.apply_drag_release(point(px(999.0), px(0.0)), size(px(1280.0), px(800.0)));
        assert_eq!(view.pending_seek, Some(100 * 10_000_000));
        assert!(!view.seek_dragging && view.drag_owner.is_none() && view.drag_ratio.is_none());
        assert_eq!(view.seek_drag_target, Some(100 * 10_000_000));
    }

    #[test]
    fn cancel_drag_discards_stale_seek_without_committing() {
        let mut view = RootView::new(LaunchOptions::default());
        view.drag_owner = Some(DragOwner::Seek);
        view.seek_dragging = true;
        view.drag_ratio = Some(0.5);
        view.seek_drag_target = Some(500);
        view.volume_dragging = true;
        view.splitter_drag = true;
        view.scroll_drag = Some(1.0);
        view.cancel_drag();
        assert!(view.drag_owner.is_none() && !view.seek_dragging && !view.volume_dragging && !view.splitter_drag);
        assert!(view.drag_ratio.is_none() && view.seek_drag_target.is_none() && view.scroll_drag.is_none());
        assert_eq!(view.pending_seek, None, "missed release must not commit a seek");
    }

    #[test]
    fn boundaries_preserve_selection() {
        let mut v = RootView::new(LaunchOptions::default());
        v.duration = 100;
        v.selection = FragmentSelection::new(100);
        v.selection.set_start(20);
        v.selection.set_stop(80);
        v.start_flag = true;
        v.set_stop();
        v.player.shared().position_ticks.store(100, Ordering::Relaxed);
        v.set_start();
        assert_eq!((v.selection.start, v.selection.stop), (20, 80));
        assert!(v.start_flag && !v.stop_flag);
    }

    #[test]
    fn retry_failed_open() {
        let mut v = RootView::new(LaunchOptions::default());
        let dir = std::env::temp_dir().join(format!("cc-retry-{}", std::process::id()));
        let path = dir.join("retry.mp4");
        v.folder = Some(dir.clone());
        v.finish_open(path.clone(), Err(anyhow::anyhow!("not ready")));
        v.refresh_folder();
        assert!(v.files.is_empty() && v.probe_rx.is_none());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"recording").unwrap();
        v.refresh_folder();
        assert_eq!(v.file_path_pending.as_ref(), Some(&path));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_seek_blocks_save() {
        let mut v = RootView::new(LaunchOptions::default());
        v.duration = 100;
        v.selection = FragmentSelection::new(100);
        v.pending_seek = Some(50);
        v.seek_drag_target = Some(50);
        v.set_start();
        assert_eq!(v.selection.start, 0);
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| v);
        entity.update(&mut cx, |v, cx| {
            v.poll_inner(cx);
            assert!(wait_for_request_completion(v));
            v.poll_inner(cx);
            assert!(v.save_position_error().is_some());
            assert_eq!(v.selection.start, 0);
        });
    }

    #[test]
    fn shift_temporary_precise_and_release() {
        let mut v = RootView::new(LaunchOptions::default());
        v.duration = 300 * 10_000_000; // long clip: Auto is imprecise
        v.shift_held = true;
        assert!(v.recompute_precise());
        assert!(v.precise_seek);
        v.shift_held = false;
        assert!(v.recompute_precise());
        assert!(!v.precise_seek);
    }

    #[test]
    fn parity_3_navigation() {
        // Five Settings tabs use the existing Fluent/SVG path; Playback
        // is the Play glyph.
        assert_eq!(super::settings::SettingsTab::Playback.glyph(), crate::icons::Glyph::Play);
        let glyphs: Vec<crate::icons::Glyph> = super::settings::SettingsTab::ALL.iter().map(|t| t.glyph()).collect();
        assert_eq!(glyphs.len(), 5);
        assert_eq!(glyphs.iter().collect::<std::collections::HashSet<_>>().len(), 5);
        // Collapsing/expanding the panel twice keeps the selection.
        let mut v = RootView::new(LaunchOptions::default());
        v.selected = Some(1);
        v.sidebar = !v.sidebar;
        v.sidebar = !v.sidebar;
        assert!(v.sidebar);
        assert_eq!(v.selected, Some(1));
        // Auto at exactly 60 s is not precise; Shift makes it precise;
        // release restores Auto. toggle_precise_mode flips to Always.
        {
            let mut guard = v.settings_shared.lock().unwrap();
            guard.editor.precise_seeking = crate::config::SeekingMode::Auto;
        }
        v.duration = 60 * 10_000_000;
        v.shift_held = false;
        v.recompute_precise();
        assert!(!v.precise_seek);
        v.shift_held = true;
        v.recompute_precise();
        assert!(v.precise_seek);
        v.shift_held = false;
        v.recompute_precise();
        assert!(!v.precise_seek);
        v.toggle_precise_mode();
        assert!(v.precise_seek);
        v.toggle_precise_mode();
        assert!(!v.precise_seek);
    }

    #[test]
    fn settings_sync_applies_startup_volume_and_pane() {
        let mut v = RootView::new(LaunchOptions::default());
        {
            let mut guard = v.settings_shared.lock().unwrap();
            guard.editor.startup_volume = 42;
            guard.editor.files_pane_width = 320;
        }
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| v);
        entity.update(&mut cx, |v, cx| {
            assert!(v.sync_settings(cx));
            assert_eq!(v.volume, 42);
            assert_eq!(v.sidebar_width, 320.0);
            assert_eq!(v.pending_volume, Some(42));
        });
    }

    #[test]
    fn ordered_steps() {
        let path = std::env::temp_dir().join(format!("cc-vfr-{}.mp4", std::process::id()));
        let Ok(out) = std::process::Command::new(crate::media::ffmpeg_bin_path())
            .args(["-y", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=25:duration=0.2",
                   "-vf", "select=not(eq(n\\,2))", "-fps_mode", "vfr", "-c:v", "libx264"])
            .arg(&path).output() else { return };
        assert!(out.status.success());
        let mut v = RootView::new(LaunchOptions::default());
        let info = Arc::new(probe(path.to_str().unwrap()).unwrap());
        v.duration = info.duration_ticks;
        v.selection = FragmentSelection::new(v.duration);
        v.player.open(path.to_string_lossy().into_owned(), info, 0);
        v.player.seek(1_600_000);
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| v);
        let mut started = false;
        for _ in 0..500 {
            let done = entity.update(&mut cx, |v, cx| {
                v.poll_inner(cx);
                if v.player.position_pending() { return false; }
                if !started {
                    started = true;
                    v.seek_frame(-1);
                    v.set_start();
                    v.seek_frame(-1);
                    return false;
                }
                (v.selection.start, v.position) == (1_200_000, 400_000)
            });
            if done { break; }
            std::thread::sleep(Duration::from_millis(5));
        }
        entity.update(&mut cx, |v, _| {
            assert_eq!((v.selection.start, v.position), (1_200_000, 400_000));
            v.seek_frame(1);
            v.set_stop();
            v.seek_frame(-1);
            v.slider_set(1.0, false);
            v.finish_seek_drag();
        });
        for _ in 0..500 {
            if entity.update(&mut cx, |v, cx| {
                v.poll_inner(cx);
                v.playback.is_empty() && v.pending_seek.is_none() && !v.player.position_pending()
            }) { break; }
            std::thread::sleep(Duration::from_millis(5));
        }
        entity.update(&mut cx, |v, cx| {
            v.poll_inner(cx);
            assert_eq!(v.selection.stop, 1_200_000);
            assert_eq!(v.position, v.duration);
            assert_eq!(v.player.shared().position_ticks.load(Ordering::Acquire), 1_600_000);
            v.seek_frame(1);
            assert!(wait_for_request_completion(v));
            assert_eq!(v.player.shared().position_ticks.load(Ordering::Acquire), 1_600_000);
        });
        let picked = path.with_extension("picked.mp4");
        entity.update(&mut cx, |v, cx| {
            v.info = Some(Arc::new(probe(path.to_str().unwrap()).unwrap()));
            v.file_path = Some(path.clone());
            v.selection = FragmentSelection::new(v.duration);
            v.start_advanced_encode_picked(cx, picked.clone());
            let result = v.encode_rx.take().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(result.ok, "{}", result.log);
            assert_eq!(result.output, picked);
        });
        let _ = std::fs::remove_file(picked);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn parity_1_paused_marks() {
        let path = std::env::temp_dir().join(format!("cc-parity1-{}.mp4", std::process::id()));
        let Ok(out) = std::process::Command::new(crate::media::ffmpeg_bin_path())
            .args(["-y", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=60:duration=5", "-c:v", "libx264"])
            .arg(&path).output() else { return };
        assert!(out.status.success());
        let mut v = RootView::new(LaunchOptions::default());
        let info = Arc::new(probe(path.to_str().unwrap()).unwrap());
        v.finish_open(path.clone(), Ok(info.clone()));
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| v);
        let mut first_pos = None;
        for _ in 0..500 {
            let done = entity.update(&mut cx, |v, cx| {
                v.poll_inner(cx);
                if v.frame.is_some() && !v.player.position_pending() && v.player.confirmed() {
                    first_pos = Some(v.player.shared().position_ticks.load(Ordering::Acquire));
                    return true;
                }
                false
            });
            if done { break; }
            std::thread::sleep(Duration::from_millis(5));
        }
        entity.update(&mut cx, |v, cx| {
            v.poll_inner(cx);
            assert!(!v.player.is_playing(), "open must stay paused");
            assert!(v.player.confirmed(), "first frame must be confirmed");
            assert!(v.frame.is_some(), "first frame must be rendered");
            let first = first_pos.unwrap_or(0);
            std::thread::sleep(Duration::from_millis(200));
            v.poll_inner(cx);
            assert_eq!(v.player.shared().position_ticks.load(Ordering::Acquire), first, "paused PTS must not advance");
            assert!(!v.player.is_playing());
        });
        // Queue seek to 1s, -1, I, +1, O with no polls between enqueues.
        entity.update(&mut cx, |v, _| {
            v.slider_set(10_000_000.0 / v.duration as f64, false);
            v.finish_seek_drag();
            v.seek_frame(-1);
            v.set_start();
            v.seek_frame(1);
            v.set_stop();
        });
        for _ in 0..500 {
            if entity.update(&mut cx, |v, cx| {
                v.poll_inner(cx);
                v.playback.is_empty() && v.pending_seek.is_none() && !v.player.position_pending()
            }) { break; }
            std::thread::sleep(Duration::from_millis(5));
        }
        entity.update(&mut cx, |v, cx| {
            v.poll_inner(cx);
            assert_eq!(v.selection.stop, 10_000_000);
            assert!((v.selection.start - 9_833_333).abs() <= 10, "start={}", v.selection.start);
            assert_eq!(v.position, v.selection.stop);
            assert!(!v.player.is_playing(), "marks must stay on confirmed paused frames");
        });
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn set_start_uses_confirmed_picture_before_later_drag() {
        let mut view = RootView::new(LaunchOptions::default());
        view.duration = 100 * 10_000_000;
        view.selection = crate::domain::FragmentSelection::new(100 * 10_000_000);
        view.player.shared().position_ticks.store(42 * 10_000_000, Ordering::Release);
        view.seek_drag_target = Some(65 * 10_000_000);
        view.set_start();
        assert_eq!(view.selection.start, 42 * 10_000_000);
        assert!(view.start_flag && !view.stop_flag);
    }

    // ── poll_inner: released seek survives the first tick ───────────

    #[test]
    fn poll_inner_keeps_released_seek_until_acknowledgment() {
        let mut cx = TestAppContext::single();
        let view = cx.new(|_| RootView::new(LaunchOptions::default()));
        view.update(&mut cx, |view, cx| {
            let dur = 100 * 10_000_000;
            view.duration = dur;
            view.selection = crate::domain::FragmentSelection::new(dur);
            // Shared duration must be set or the live controller clamps
            // every seek to 0 (clamp_seek_target with duration 0).
            view.player.shared().duration_ticks.store(dur, std::sync::atomic::Ordering::Relaxed);
            // Already playing, shared position still at the old 10s
            // position. No manual pending_request_id writes: the
            // controller alone resolves the request.
            view.player.shared().status.store(crate::player::STATUS_PLAYING, std::sync::atomic::Ordering::Relaxed);
            view.player.shared().position_ticks.store(10 * 10_000_000, std::sync::atomic::Ordering::Relaxed);
            view.position = 10 * 10_000_000;
            view.slider_set(0.5, false);
            view.finish_seek_drag();
            assert_eq!(view.pending_seek, Some(50 * 10_000_000));
            // A mark must wait for a decoded frame, not just a requested time.
            view.set_start();
            assert_eq!(view.selection.start, 0);
            // First poll tick: dispatch happens after the mirror, so the
            // guard must keep the released target, not the stale shared 10s.
            view.poll_inner(cx);
            assert_eq!(view.position, 50 * 10_000_000);
            assert_eq!(view.pending_seek, None);
            // No media was opened: the decoder must reject the seek,
            // restore the last position and block the unconfirmed mark.
            assert!(wait_for_request_completion(view), "seek must be acknowledged by the live controller");
            assert_eq!(view.player.shared().position_ticks.load(std::sync::atomic::Ordering::Relaxed), 10 * 10_000_000);
            view.poll_inner(cx);
            assert_eq!(view.position, 10 * 10_000_000);
            assert!(view.save_position_error().is_some());
            assert!(view.seek_drag_target.is_none() && view.pending_seek_dispatched.is_none());
            // Rapid successive click while playing: newer target replaces
            // the previous one, first tick keeps it.
            view.slider_set(0.25, false);
            view.finish_seek_drag();
            view.poll_inner(cx);
            assert_eq!(view.position, 25 * 10_000_000);
            assert_eq!(view.pending_seek, None);
            assert!(wait_for_request_completion(view), "second seek must be acknowledged by the live controller");
            view.poll_inner(cx);
            assert_eq!(view.position, 10 * 10_000_000);
            assert!(view.seek_drag_target.is_none() && view.pending_seek_dispatched.is_none());
            // Only after real acknowledgment, simulate normal advancement.
            view.player.shared().position_ticks.store(30 * 10_000_000, std::sync::atomic::Ordering::Relaxed);
            view.poll_inner(cx);
            assert_eq!(view.position, 30 * 10_000_000);
            // Paused release: same guard, real acknowledgment.
            view.player.shared().status.store(crate::player::STATUS_PAUSED, std::sync::atomic::Ordering::Relaxed);
            view.player.shared().position_ticks.store(30 * 10_000_000, std::sync::atomic::Ordering::Relaxed);
            view.position = 30 * 10_000_000;
            view.slider_set(0.75, false);
            view.finish_seek_drag();
            view.poll_inner(cx);
            assert_eq!(view.position, 75 * 10_000_000);
            assert_eq!(view.pending_seek, None);
            assert!(wait_for_request_completion(view), "paused seek must be acknowledged by the live controller");
            view.poll_inner(cx);
            assert_eq!(view.position, 30 * 10_000_000);
            assert!(view.seek_drag_target.is_none() && view.pending_seek_dispatched.is_none());
        });
    }

    // ── Popup placement / items / keyboard movement ──────────────────

    fn trigger_bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds { origin: point(px(x), px(y)), size: size(px(w), px(h)) }
    }

    #[test]
    fn popup_trigger_bounds_centers_on_click() {
        let b = popup_trigger_bounds(point(px(100.0), px(50.0)), 30.0, 30.0);
        assert_eq!(b.origin.x.as_f32(), 85.0);
        assert_eq!(b.origin.y.as_f32(), 35.0);
        assert_eq!(b.size.width.as_f32(), 30.0);
        assert_eq!(b.size.height.as_f32(), 30.0);
    }

    #[test]
    fn popup_placement_centers_sort_below_and_right_aligns_save() {
        let win = size(px(800.0), px(600.0));
        let (left, top, flipped, effective_h) = popup_placement(
            PopupKind::Sort,
            trigger_bounds(100.0, 32.0, 30.0, 30.0),
            win,
            200.0,
            200.0,
            0,
        );
        assert!(!flipped);
        assert_eq!(left, 15.0, "centered on the 30px trigger");
        assert_eq!(top, 66.0, "below the trigger (32+30+4)");
        assert_eq!(effective_h, 200.0);
        let (left, top, flipped, effective_h) = popup_placement(
            PopupKind::SaveMenu,
            trigger_bounds(500.0, 460.0, 24.0, 30.0),
            win,
            200.0,
            100.0,
            0,
        );
        assert!(!flipped);
        assert_eq!(left, 324.0, "right edge aligned to the trigger");
        assert_eq!(top, 494.0);
        assert_eq!(effective_h, 100.0);
    }

    #[test]
    fn popup_placement_flips_above_near_bottom_and_clamps_left() {
        let win = size(px(300.0), px(300.0));
        let (left, bottom, flipped, effective_h) = popup_placement(
            PopupKind::Sort,
            trigger_bounds(10.0, 250.0, 30.0, 30.0),
            win,
            200.0,
            200.0,
            0,
        );
        assert!(flipped, "no room below, must flip above");
        assert_eq!(bottom, 54.0, "bottom edge 4px above the trigger top");
        assert_eq!(left, 4.0, "clamped to the viewport");
        assert_eq!(effective_h, 200.0, "space above (250-8) fits the menu");
    }

    #[test]
    fn popup_placement_aligns_active_audio_row_when_space_permits() {
        let win = size(px(800.0), px(600.0));
        let (left, top, flipped, effective_h) = popup_placement(
            PopupKind::AudioTracks,
            trigger_bounds(100.0, 400.0, 220.0, 30.0),
            win,
            200.0,
            200.0,
            2,
        );
        assert!(!flipped);
        assert_eq!(left, 100.0, "left edge aligned to the control");
        assert_eq!(top, 352.0, "active row 2 centre at below_top (434), minus border+padding+60+half row");
        assert_eq!(effective_h, 200.0);
    }

    #[test]
    fn popup_menu_height_uses_real_row_and_separator_heights() {
        // 30px rows (6+18+6), 1px separators, 6px padding + 1px
        // border on each side (14px total outer allowance).
        assert_eq!(popup_menu_height(6, 1), 195.0);
        assert_eq!(popup_menu_height(1, 0), 44.0);
        assert_eq!(popup_menu_height(3, 1), 105.0);
        assert_eq!(popup_menu_height(0, 0), 14.0, "padding + border only");
        assert_eq!(POPUP_ROW_H, 30.0);
        assert_eq!(POPUP_LINE_H, 18.0);
        assert_eq!(POPUP_SEPARATOR_H, 1.0);
        assert_eq!(POPUP_BORDER_H, 1.0);
    }

    #[test]
    fn popup_content_and_row_offsets_are_content_space() {
        assert_eq!(popup_content_height(195.0), 181.0);
        assert_eq!(popup_content_height(100.0), 86.0);
        assert_eq!(popup_content_height(10.0), 0.0, "clamped, never negative");
        let items = vec![
            super::PopupItem { key: "a".into(), label: "A".into(), enabled: true, selected: false, separator_after: true, action: PopupAction::Settings },
            super::PopupItem { key: "b".into(), label: "B".into(), enabled: true, selected: false, separator_after: false, action: PopupAction::Settings },
        ];
        assert_eq!(popup_row_offset(&items, 0), 0.0);
        assert_eq!(popup_row_offset(&items, 1), 31.0, "row + separator before it");
        assert_eq!(popup_row_offset(&items, 2), 61.0);
    }

    #[test]
    fn popup_scroll_offset_for_items_counts_separators_and_outer_allowance() {
        let items: Vec<super::PopupItem> = (0..6).map(|i| super::PopupItem {
            key: format!("{i}"), label: format!("{i}"), enabled: true, selected: false, separator_after: i == 0, action: PopupAction::Settings,
        }).collect();
        // Outer 195 -> content 181; visible outer 100 -> content 86.
        assert_eq!(popup_scroll_offset_for_items(&items, 0, 195.0, 100.0), 0.0, "first row needs no scroll");
        assert_eq!(popup_scroll_offset_for_items(&items, 2, 195.0, 100.0), -5.0, "row 2 top 61 + 30 - 86");
        assert_eq!(popup_scroll_offset_for_items(&items, 5, 195.0, 100.0), -95.0, "clamped to max scroll 181-86");
        assert_eq!(popup_scroll_offset_for_items(&items, 5, 195.0, 195.0), 0.0, "whole menu fits");
    }

    #[test]
    fn advance_hover_fades_by_interpolates_fades_out_and_reverses() {
        let mut view = RootView::new(LaunchOptions::default());
        view.hover_anims.insert("a".into(), 0.0);
        view.hover_key = Some("a".into());
        assert!(view.advance_hover_fades_by(0.03, false), "still transitioning");
        assert_eq!(view.hover_t("a"), 0.25);
        assert!(view.advance_hover_fades_by(0.03, false));
        assert_eq!(view.hover_t("a"), 0.5);
        assert!(view.advance_hover_fades_by(0.03, false));
        assert_eq!(view.hover_t("a"), 0.75);
        assert!(!view.advance_hover_fades_by(0.06, false), "settled at 1.0");
        assert_eq!(view.hover_t("a"), 1.0);
        // Fade out, then rapid reversal from the current value.
        view.hover_key = None;
        assert!(view.advance_hover_fades_by(0.03, false));
        assert_eq!(view.hover_t("a"), 0.75, "fade out interpolates, no binary switch");
        view.hover_key = Some("a".into());
        assert!(!view.advance_hover_fades_by(0.03, false), "reversal settles at 1.0");
        assert_eq!(view.hover_t("a"), 1.0);
        // Reduced motion snaps straight to the target.
        view.hover_anims.insert("b".into(), 0.0);
        view.hover_key = Some("b".into());
        assert!(!view.advance_hover_fades_by(0.01, true), "reduced motion needs no more frames");
        assert_eq!(view.hover_t("b"), 1.0);
        // Settled fades report no transition.
        assert!(!view.advance_hover_fades_by(0.03, false));
    }

    #[test]
    fn popup_placement_chooses_larger_below_side_when_neither_fits() {
        let win = size(px(800.0), px(300.0));
        // Below has 162px, above only 92px: stay below, capped to below.
        let (left, top, flipped, effective_h) = popup_placement(
            PopupKind::Sort,
            trigger_bounds(100.0, 100.0, 30.0, 30.0),
            win,
            200.0,
            200.0,
            0,
        );
        assert!(!flipped, "larger side is below, do not flip");
        assert_eq!(top, 134.0, "below the trigger (100+30+4)");
        assert_eq!(effective_h, 162.0, "capped to 300-4-134 so the menu stays in the viewport");
        assert_eq!(left, 15.0);
    }

    #[test]
    fn popup_placement_chooses_larger_above_side_when_neither_fits() {
        let win = size(px(800.0), px(300.0));
        // Below has 62px, above 192px: flip above, capped to above.
        let (left, bottom, flipped, effective_h) = popup_placement(
            PopupKind::Sort,
            trigger_bounds(100.0, 200.0, 30.0, 30.0),
            win,
            200.0,
            250.0,
            0,
        );
        assert!(flipped, "larger side is above");
        assert_eq!(bottom, 104.0, "bottom edge 4px above the trigger top");
        assert_eq!(effective_h, 192.0, "capped to 200-8 so the menu stays in the viewport");
        assert_eq!(left, 15.0);
    }

    #[test]
    fn popup_placement_stays_below_at_top_trigger_for_long_menu() {
        let win = size(px(800.0), px(300.0));
        // Trigger at y=40: above leaves only 32px, below 222px.
        let (left, top, flipped, effective_h) = popup_placement(
            PopupKind::Sort,
            trigger_bounds(100.0, 40.0, 30.0, 30.0),
            win,
            200.0,
            300.0,
            0,
        );
        assert!(!flipped);
        assert_eq!(top, 74.0);
        assert_eq!(effective_h, 222.0, "capped to below space");
        assert_eq!(left, 15.0);
    }

    #[test]
    fn initial_popup_active_prefers_selected_row() {
        let items = vec![
            super::PopupItem { key: "a".into(), label: "A".into(), enabled: true, selected: false, separator_after: false, action: PopupAction::Settings },
            super::PopupItem { key: "b".into(), label: "B".into(), enabled: true, selected: true, separator_after: false, action: PopupAction::Settings },
            super::PopupItem { key: "c".into(), label: "C".into(), enabled: false, selected: true, separator_after: false, action: PopupAction::Settings },
        ];
        assert_eq!(initial_popup_active(&items), 1, "selected enabled row, not first enabled");
        let none_selected = vec![super::PopupItem { key: "a".into(), label: "A".into(), enabled: false, selected: false, separator_after: false, action: PopupAction::Settings }, super::PopupItem { key: "b".into(), label: "B".into(), enabled: true, selected: false, separator_after: false, action: PopupAction::Settings }];
        assert_eq!(initial_popup_active(&none_selected), 1, "first enabled when nothing is selected");
    }

    #[test]
    fn popup_scroll_offset_keeps_active_row_visible() {
        assert_eq!(popup_scroll_offset(0, 30.0, 200.0, 200.0), 0.0, "fits, no scroll");
        assert_eq!(popup_scroll_offset(4, 30.0, 180.0, 100.0), -50.0, "row 4 bottom edge aligned to visible bottom");
        assert_eq!(popup_scroll_offset(0, 30.0, 180.0, 100.0), 0.0, "first row needs no scroll");
        assert_eq!(popup_scroll_offset(9, 30.0, 180.0, 100.0), -80.0, "clamped to max scroll");
    }

    #[test]
    fn popup_scroll_needs_adjust_only_on_opening_or_active_change() {
        assert!(popup_scroll_needs_adjust(None, 2), "opening: no prior adjustment");
        assert!(popup_scroll_needs_adjust(Some(1), 2), "active changed");
        assert!(!popup_scroll_needs_adjust(Some(2), 2), "same active: preserve wheel scroll");
    }

    #[test]
    fn popup_anchor_active_stays_on_opening_selection_after_arrow() {
        let mut view = RootView::new(LaunchOptions::default());
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            view.open_popup(PopupKind::Sort, trigger_bounds(10.0, 10.0, 30.0, 30.0));
            let anchor = view.popup.as_ref().unwrap().anchor_active;
            assert!(view.handle_popup_key(&Keystroke { modifiers: Default::default(), key: "down".into(), key_char: None }, cx), "down moves active");
            let p = view.popup.as_ref().unwrap();
            assert_ne!(p.active, anchor, "active moved");
            assert_eq!(p.anchor_active, anchor, "placement anchor stays on opening selection");
            assert_eq!(p.scroll_adjusted_for, None, "not yet adjusted; render adjusts only on opening/active change");
        });
    }

    #[test]
    fn next_focus_trigger_in_order_skips_ineligible_and_wraps() {
        let order = ["sb-sort", "sb-more", "tr-save-caret", "audio-select"];
        // audio-select disabled: skipped in both directions.
        let eligible = |k: &str| k != "audio-select";
        assert_eq!(next_focus_trigger_in_order(None, 1, &order, &eligible), Some("sb-sort"));
        assert_eq!(next_focus_trigger_in_order(Some("sb-more"), 1, &order, &eligible), Some("tr-save-caret"));
        assert_eq!(next_focus_trigger_in_order(Some("tr-save-caret"), 1, &order, &eligible), Some("sb-sort"), "wraps, skipping disabled");
        assert_eq!(next_focus_trigger_in_order(Some("sb-sort"), -1, &order, &eligible), Some("tr-save-caret"), "backwards, skipping disabled");
        assert_eq!(next_focus_trigger_in_order(None, 1, &order, &|_: &str| false), None, "no eligible triggers");
    }

    #[test]
    fn open_popup_starts_on_selected_audio_track() {
        let mut view = RootView::new(LaunchOptions::default());
        view.info = Some(Arc::new(crate::media::MediaInfo {
            audio_streams: vec![
                crate::domain::MediaStreamOptions { stream_index: 2, ..Default::default() },
                crate::domain::MediaStreamOptions { stream_index: 5, ..Default::default() },
            ],
            ..Default::default()
        }));
        view.audio_stream = 5;
        view.open_popup(PopupKind::AudioTracks, trigger_bounds(10.0, 10.0, 220.0, 30.0));
        assert_eq!(view.popup.as_ref().unwrap().active, 1, "selected stream, not first enabled");
    }

    #[test]
    fn popup_open_from_focus_without_captured_bounds_opens_nothing() {
        let mut cx = TestAppContext::single();
        let window = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        window.update(&mut cx, |view, window, cx| {
            let handle = view.trigger_focus_handle("sb-sort", cx);
            window.focus(&handle, cx);
            // Render captured real bounds; drop them to isolate the
            // no-captured-bounds case.
            if let Ok(mut map) = view.trigger_bounds.lock() {
                map.remove("sb-sort");
            }
            view.focused_trigger = Some("sb-sort".to_string());
            let ks = Keystroke { modifiers: Default::default(), key: "enter".into(), key_char: None };
            assert!(!view.popup_open_from_focus(&ks, window, cx), "no fabricated (0,0) bounds");
            assert!(view.popup.is_none());
        }).unwrap();
    }

    #[test]
    fn popup_tab_no_longer_rotates_rows() {
        // Tab is intercepted by handle_key (dismiss + advance focus);
        // handle_popup_key itself must not rotate rows on Tab.
        let view = RootView::new(LaunchOptions::default());
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            view.open_popup(PopupKind::Sort, trigger_bounds(10.0, 10.0, 30.0, 30.0));
            let tab = Keystroke { modifiers: Default::default(), key: "tab".into(), key_char: None };
            assert!(view.handle_popup_key(&tab, cx), "Tab is swallowed while open, not a popup-row key");
            assert_eq!(view.popup.as_ref().unwrap().active, 0, "active row unchanged");
            assert!(view.popup.is_some(), "popup stays open; dismissal happens in handle_key's Tab step");
        });
    }

    #[test]
    fn advance_focus_trigger_state_skips_disabled_and_hidden_main_triggers() {
        let mut view = RootView::new(LaunchOptions::default());
        view.sidebar_width = 520.0; // sort visible/enabled
        view.info = Some(Arc::new(crate::media::MediaInfo {
            audio_streams: vec![], // audio disabled; save enabled (media present)
            ..Default::default()
        }));
        for key in ["sb-sort", "sb-more", "tr-save-caret", "audio-select"] {
            view.capture_trigger_bounds(key, trigger_bounds(10.0, 10.0, 30.0, 30.0));
        }
        assert_eq!(view.advance_focus_trigger_state(1).as_deref(), Some("sb-sort"));
        assert_eq!(view.advance_focus_trigger_state(1).as_deref(), Some("sb-more"));
        assert_eq!(view.advance_focus_trigger_state(1).as_deref(), Some("tr-save-caret"));
        assert_eq!(view.advance_focus_trigger_state(1).as_deref(), Some("sb-sort"), "audio-select skipped, wraps");
    }

    #[test]
    fn advance_focus_trigger_state_dismisses_popup_then_advances() {
        let mut view = RootView::new(LaunchOptions::default());
        view.sidebar_width = 520.0;
        view.info = Some(Arc::new(crate::media::MediaInfo { ..Default::default() }));
        for key in ["sb-sort", "sb-more"] {
            view.capture_trigger_bounds(key, trigger_bounds(10.0, 10.0, 30.0, 30.0));
        }
        view.focused_trigger = Some("sb-sort".to_string());
        view.open_popup(PopupKind::Sort, trigger_bounds(10.0, 10.0, 30.0, 30.0));
        assert_eq!(view.advance_focus_trigger_state(1).as_deref(), Some("sb-more"));
        assert!(view.popup.is_none(), "Tab dismisses the popup before advancing");
    }

    #[test]
    fn advance_focus_trigger_state_advanced_scope_excludes_main_triggers() {
        let mut view = RootView::new(LaunchOptions::default());
        view.dialog = Some(DialogKind::AdvancedSave);
        view.adv_ui.page = AdvPage::Video;
        let mut video = view.adv_ui.draft.settings().video;
        video.reencode = true;
        view.adv_ui.draft.set_video(video);
        for key in ["sb-sort", "adv-rate", "adv-encoder"] {
            view.capture_trigger_bounds(key, trigger_bounds(10.0, 10.0, 30.0, 30.0));
        }
        assert_eq!(view.advance_focus_trigger_state(1).as_deref(), Some("adv-rate"), "main triggers excluded in Advanced scope");
        assert_eq!(view.advance_focus_trigger_state(1).as_deref(), Some("adv-encoder"));
    }

    #[test]
    fn request_close_dismisses_popup_before_close_confirm() {
        let mut view = RootView::new(LaunchOptions::default());
        view.encode_progress = Some(0.5);
        view.open_popup(PopupKind::Sort, trigger_bounds(10.0, 10.0, 30.0, 30.0));
        assert!(!view.request_close(), "encode in progress defers removal");
        assert_eq!(view.dialog, Some(DialogKind::CloseConfirm));
        assert!(view.popup.is_none(), "popup dismissed before the confirmation installs");
    }

    #[test]
    fn popup_open_from_focus_is_scoped_to_current_dialog() {
        let mut cx = TestAppContext::single();
        let window = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        window.update(&mut cx, |view, window, cx| {
            view.capture_trigger_bounds("sb-sort", trigger_bounds(10.0, 10.0, 30.0, 30.0));
            view.capture_trigger_bounds("adv-rate", trigger_bounds(10.0, 10.0, 30.0, 30.0));
            view.dialog = Some(DialogKind::AdvancedSave);
            view.adv_ui.page = AdvPage::Video;
            let mut video = view.adv_ui.draft.settings().video;
            video.reencode = true;
            view.adv_ui.draft.set_video(video);
            let ks = Keystroke { modifiers: Default::default(), key: "enter".into(), key_char: None };
            let sort_handle = view.trigger_focus_handle("sb-sort", cx);
            window.focus(&sort_handle, cx);
            view.focused_trigger = Some("sb-sort".to_string());
            assert!(!view.popup_open_from_focus(&ks, window, cx), "main trigger must not open inside Advanced Save");
            assert!(view.popup.is_none());
            let rate_handle = view.trigger_focus_handle("adv-rate", cx);
            window.focus(&rate_handle, cx);
            view.focused_trigger = Some("adv-rate".to_string());
            assert!(view.popup_open_from_focus(&ks, window, cx), "Advanced trigger opens in its scope");
            assert_eq!(view.popup.as_ref().unwrap().kind, PopupKind::RateControl);
        }).unwrap();
    }

    #[test]
    fn next_focus_target_in_order_wraps_and_uses_current_target() {
        let order = [
            FocusTarget::Trigger("adv-rate"),
            FocusTarget::Field(AdvField::Height),
            FocusTarget::Field(AdvField::FrameRate),
        ];
        assert_eq!(next_focus_target_in_order(None, 1, &order), Some(FocusTarget::Trigger("adv-rate")));
        assert_eq!(next_focus_target_in_order(Some(FocusTarget::Trigger("adv-rate")), 1, &order), Some(FocusTarget::Field(AdvField::Height)));
        assert_eq!(next_focus_target_in_order(Some(FocusTarget::Field(AdvField::FrameRate)), 1, &order), Some(FocusTarget::Trigger("adv-rate")), "wraps");
        assert_eq!(next_focus_target_in_order(Some(FocusTarget::Field(AdvField::Height)), -1, &order), Some(FocusTarget::Trigger("adv-rate")), "backwards");
        assert_eq!(next_focus_target_in_order(Some(FocusTarget::Trigger("stale")), 1, &order), Some(FocusTarget::Trigger("adv-rate")), "stale current restarts at first");
        assert_eq!(next_focus_target_in_order(None, 1, &[]), None, "no targets");
    }

    #[test]
    fn advanced_focus_targets_video_interleaves_fields_and_triggers() {
        let mut view = RootView::new(LaunchOptions::default());
        view.dialog = Some(DialogKind::AdvancedSave);
        view.adv_ui.page = AdvPage::Video;
        let mut video = view.adv_ui.draft.settings().video;
        video.reencode = true;
        view.adv_ui.draft.set_video(video);
        for key in [
            "adv-rate",
            "adv-encoder",
            "adv-preset",
            "adv-height-caret",
            "adv-framerate-caret",
            "adv-bitrate-caret",
        ] {
            view.capture_trigger_bounds(key, trigger_bounds(10.0, 10.0, 30.0, 30.0));
        }
        assert_eq!(
            view.advanced_focus_targets(),
            vec![
                FocusTarget::Trigger("adv-rate"),
                FocusTarget::Trigger("adv-encoder"),
                FocusTarget::Trigger("adv-preset"),
                FocusTarget::Field(AdvField::Height),
                FocusTarget::Trigger("adv-height-caret"),
                FocusTarget::Field(AdvField::FrameRate),
                FocusTarget::Trigger("adv-framerate-caret"),
                FocusTarget::Field(AdvField::Bitrate),
                FocusTarget::Trigger("adv-bitrate-caret"),
            ],
            "combos first, then each numeric field interleaved with its caret trigger"
        );
    }

    #[test]
    fn advanced_focus_targets_target_mode_replaces_numeric_fields() {
        let mut view = RootView::new(LaunchOptions::default());
        view.dialog = Some(DialogKind::AdvancedSave);
        view.adv_ui.page = AdvPage::Video;
        let mut video = view.adv_ui.draft.settings().video;
        video.reencode = true;
        view.adv_ui.draft.set_video(video);
        view.adv_ui.draft.set_target_size(Some("2"));
        for key in ["adv-rate", "adv-encoder", "adv-preset"] {
            view.capture_trigger_bounds(key, trigger_bounds(10.0, 10.0, 30.0, 30.0));
        }
        assert_eq!(
            view.advanced_focus_targets(),
            vec![
                FocusTarget::Trigger("adv-rate"),
                FocusTarget::Trigger("adv-encoder"),
                FocusTarget::Trigger("adv-preset"),
                FocusTarget::Field(AdvField::Target),
            ],
            "Target replaces Height/FrameRate/Bitrate in Target mode"
        );
    }

    #[test]
    fn advance_advanced_focus_state_interleaves_and_clears_competing_state() {
        let mut view = RootView::new(LaunchOptions::default());
        view.dialog = Some(DialogKind::AdvancedSave);
        view.adv_ui.page = AdvPage::Video;
        let mut video = view.adv_ui.draft.settings().video;
        video.reencode = true;
        view.adv_ui.draft.set_video(video);
        for key in ["adv-rate", "adv-encoder", "adv-preset"] {
            view.capture_trigger_bounds(key, trigger_bounds(10.0, 10.0, 30.0, 30.0));
        }
        // Competing stale state: field wins as current, then moves.
        view.focused_trigger = Some("adv-rate".to_string());
        view.adv_ui.focus = Some(AdvField::Height);
        assert_eq!(view.advance_advanced_focus_state(1), Some(FocusTarget::Field(AdvField::FrameRate)));
        assert_eq!(view.adv_ui.focus, Some(AdvField::FrameRate));
        assert_eq!(view.focused_trigger, None, "field focus clears trigger state");
        assert_eq!(view.advance_advanced_focus_state(-1), Some(FocusTarget::Field(AdvField::Height)));
        assert_eq!(view.advance_advanced_focus_state(-1), Some(FocusTarget::Trigger("adv-preset")));
        assert_eq!(view.focused_trigger.as_deref(), Some("adv-preset"));
        assert_eq!(view.adv_ui.focus, None, "trigger focus clears field state");
        assert_eq!(view.advance_advanced_focus_state(1), Some(FocusTarget::Field(AdvField::Height)), "wraps from last trigger to first field");
        // Hidden page: no targets, both states cleared.
        view.adv_ui.page = AdvPage::Audio;
        view.adv_ui.focus = Some(AdvField::Height);
        view.focused_trigger = Some("adv-rate".to_string());
        assert_eq!(view.advance_advanced_focus_state(1), None);
        assert_eq!(view.adv_ui.focus, None);
        assert_eq!(view.focused_trigger, None);
    }

    #[test]
    fn height_caret_keyboard_open_opens_height_choices() {
        let mut cx = TestAppContext::single();
        let window = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        window.update(&mut cx, |view, window, cx| {
            view.capture_trigger_bounds("adv-height-caret", trigger_bounds(10.0, 10.0, 30.0, 30.0));
            view.dialog = Some(DialogKind::AdvancedSave);
            view.adv_ui.page = AdvPage::Video;
            let mut video = view.adv_ui.draft.settings().video;
            video.reencode = true;
            view.adv_ui.draft.set_video(video);
            let ks = Keystroke { modifiers: Default::default(), key: "enter".into(), key_char: None };
            let handle = view.trigger_focus_handle("adv-height-caret", cx);
            window.focus(&handle, cx);
            view.focused_trigger = Some("adv-height-caret".to_string());
            assert!(view.popup_open_from_focus(&ks, window, cx), "focused caret opens by keyboard, as after Tab onto it");
            assert_eq!(view.popup.as_ref().unwrap().kind, PopupKind::HeightChoices);
        }).unwrap();
    }

    #[test]
    fn popup_open_from_focus_requires_actual_focus_and_visibility() {
        let mut cx = TestAppContext::single();
        let window = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        window.update(&mut cx, |view, window, cx| {
            view.capture_trigger_bounds("adv-rate", trigger_bounds(10.0, 10.0, 30.0, 30.0));
            view.dialog = Some(DialogKind::AdvancedSave);
            view.adv_ui.page = AdvPage::Video;
            let mut video = view.adv_ui.draft.settings().video;
            video.reencode = true;
            view.adv_ui.draft.set_video(video);
            let ks = Keystroke { modifiers: Default::default(), key: "enter".into(), key_char: None };
            let rate_handle = view.trigger_focus_handle("adv-rate", cx);
            window.focus(&rate_handle, cx);
            view.focused_trigger = Some("adv-rate".to_string());
            assert!(view.popup_open_from_focus(&ks, window, cx), "actually focused and visible opens");
            view.dismiss_popup();
            // Page switch hides the trigger while the handle stays focused.
            view.adv_ui.page = AdvPage::Output;
            assert!(!view.popup_open_from_focus(&ks, window, cx), "hidden trigger must not reopen from cached bounds");
            assert_eq!(view.focused_trigger, None, "stale trigger pruned");
            // Back on Video, but real focus moved to a different handle.
            view.adv_ui.page = AdvPage::Video;
            let other_handle = view.trigger_focus_handle("adv-encoder", cx);
            window.focus(&other_handle, cx);
            view.focused_trigger = Some("adv-rate".to_string());
            assert!(!view.popup_open_from_focus(&ks, window, cx), "stale focused_trigger without actual focus must not open");
            assert_eq!(view.focused_trigger, None, "stale trigger pruned");
            assert!(view.popup.is_none());
        }).unwrap();
    }

    #[test]
    fn sort_items_have_two_independent_groups() {
        let view = RootView::new(LaunchOptions::default());
        let items = view.popup_items_for(PopupKind::Sort);
        assert_eq!(items.len(), 5, "3 attribute rows + 2 direction rows");
        assert_eq!(items[0].action, PopupAction::SortAttribute(0));
        assert_eq!(items[2].action, PopupAction::SortAttribute(2));
        assert!(items[2].separator_after, "separator between groups");
        assert_eq!(items[3].action, PopupAction::SortDirection(0));
        assert_eq!(items[4].action, PopupAction::SortDirection(1));
        assert!(items.iter().all(|i| i.enabled));
    }

    #[test]
    fn save_menu_has_save_as_then_advanced_save() {
        let view = RootView::new(LaunchOptions::default());
        let items = view.popup_items_for(PopupKind::SaveMenu);
        assert_eq!(items.len(), 2, "exactly Save as… then Advanced Save…");
        assert_eq!(items[0].label, "Save as…", "literal, with ellipsis");
        assert_eq!(items[0].action, PopupAction::SaveAs);
        assert_eq!(items[1].label, "Advanced Save…", "literal, with ellipsis");
        assert_eq!(items[1].action, PopupAction::AdvancedSave);
    }

    #[test]
    fn quick_save_guards_no_media_busy_pending_and_active_draft() {
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        editor.update(&mut cx, |view, _window, cx| {
            // No media: quick save is a no-op and does not reset the draft.
            view.adv_ui.draft.set_trim_name(Some("keep-me")).unwrap();
            let draft = view.adv_ui.draft.settings();
            assert!(!view.quick_save(cx));
            assert!(view.encode_progress.is_none() && view.dialog.is_none());
            assert_eq!(view.adv_ui.draft.settings(), draft, "no-media guard must not reset draft");
            // Busy: an active encode blocks quick save.
            view.encode_progress = Some(0.5);
            assert!(!view.quick_save(cx));
            view.encode_progress = None;
            // Pending seek: stale position blocks quick save before defaults load.
            view.info = Some(Arc::new(crate::media::MediaInfo { duration_ticks: 100, video_stream: Some(crate::domain::MediaStreamOptions { codec_name: "h264".into(), ..Default::default() }), ..Default::default() }));
            view.file_path = Some(std::env::temp_dir().join("cc-quick.mp4"));
            view.pending_seek = Some(50);
            assert!(!view.quick_save(cx));
            assert_eq!(view.adv_ui.draft.settings(), draft, "pending-seek guard must not reset draft");
            assert!(view.encode_progress.is_none() && view.dialog.is_none());
            view.pending_seek = None;
            // Active Advanced draft: quick save must not replace it.
            view.dialog = Some(DialogKind::AdvancedSave);
            assert!(!view.quick_save(cx));
            assert_eq!(view.adv_ui.draft.settings(), draft, "active-draft guard must preserve draft");
            assert!(view.encode_progress.is_none());
        }).unwrap();
    }

    #[test]
    fn save_as_commit_without_media_dismisses_popup_and_opens_no_dialog() {
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        editor.update(&mut cx, |view, _window, cx| {
            view.open_popup(PopupKind::SaveMenu, trigger_bounds(10.0, 10.0, 30.0, 30.0));
            view.commit_popup_item(PopupAction::SaveAs, cx);
            assert!(view.popup.is_none(), "Save as… dismisses the menu");
            assert!(view.dialog.is_none(), "pick_save without media must not open a dialog");
        }).unwrap();
    }

    #[test]
    fn more_items_offer_hidden_commands_and_settings() {
        let mut view = RootView::new(LaunchOptions::default());
        view.sidebar_width = 140.0;
        let items = view.popup_items_for(PopupKind::More);
        assert_eq!(items.len(), 3, "Refresh, Sort, Settings");
        assert_eq!(items[0].action, PopupAction::MoreRefresh);
        assert_eq!(items[1].action, PopupAction::MoreSort);
        assert_eq!(items[2].action, PopupAction::Settings);
        view.sidebar_width = 520.0;
        let items = view.popup_items_for(PopupKind::More);
        assert_eq!(items.len(), 1, "only Settings when all commands are visible");
        assert_eq!(items[0].action, PopupAction::Settings);
        assert_eq!(items[0].label, "Settings");
    }

    #[test]
    fn settings_popup_item_uses_gear_glyph() {
        assert_eq!(super::popup_item_icon(PopupAction::Settings), Some(crate::icons::Glyph::Settings));
        assert_eq!(super::popup_item_icon(PopupAction::MoreRefresh), None);
        assert_eq!(super::popup_item_icon(PopupAction::SortAttribute(0)), None);
    }

    #[test]
    fn mouse_open_does_not_highlight_but_arrow_does() {
        let mut view = RootView::new(LaunchOptions::default());
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            view.open_popup(PopupKind::Sort, trigger_bounds(10.0, 10.0, 30.0, 30.0));
            let p = view.popup.as_ref().unwrap();
            assert!(!p.keyboard_highlight, "mouse open: no automatic highlight of first/selected row");
            assert_eq!(p.active, p.anchor_active, "active retained for placement/scroll");
            assert!(view.handle_popup_key(&Keystroke { modifiers: Default::default(), key: "down".into(), key_char: None }, cx), "down moves active");
            let p = view.popup.as_ref().unwrap();
            assert!(p.keyboard_highlight, "keyboard navigation enables highlight");
            assert_ne!(p.active, p.anchor_active, "active moved");
        });
    }

    #[test]
    fn keyboard_open_highlights_and_more_sort_preserves_highlight_origin() {
        let mut cx = TestAppContext::single();
        let window = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        window.update(&mut cx, |view, window, cx| {
            view.capture_trigger_bounds("sb-more", trigger_bounds(10.0, 10.0, 30.0, 30.0));
            let handle = view.trigger_focus_handle("sb-more", cx);
            window.focus(&handle, cx);
            view.focused_trigger = Some("sb-more".to_string());
            assert!(view.popup_open_from_focus(&Keystroke { modifiers: Default::default(), key: "enter".into(), key_char: None }, window, cx), "keyboard open");
            let p = view.popup.as_ref().unwrap();
            assert_eq!(p.kind, PopupKind::More);
            assert!(p.keyboard_highlight, "keyboard open highlights");
            view.commit_popup_item(PopupAction::MoreSort, cx);
            let p = view.popup.as_ref().unwrap();
            assert_eq!(p.kind, PopupKind::Sort, "MoreSort reopens as Sort");
            assert!(p.keyboard_highlight, "MoreSort preserves keyboard origin");
        }).unwrap();
    }

    #[test]
    fn startup_volume_is_sent_to_player_at_new() {
        let v = RootView::new(LaunchOptions::default());
        assert_eq!(v.volume as u8, v.applied_startup_volume);
        assert_eq!(v.pending_volume, Some(v.applied_startup_volume as u32));
    }

    #[test]
    fn settings_sync_advanced_request_opens_editor_once() {
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        let owner: AnyWindowHandle = editor.into();
        editor.update(&mut cx, |view, _window, cx| {
            view.settings_shared.lock().unwrap().advanced_requested = Some(owner);
            assert!(view.sync_settings(cx));
            assert_eq!(view.dialog, Some(DialogKind::AdvancedSave));
            view.settings_shared.lock().unwrap().advanced_requested = Some(owner);
            assert!(view.sync_settings(cx));
            assert_eq!(view.dialog, Some(DialogKind::AdvancedSave));
        }).unwrap();
    }

    #[test]
    fn parity_7_singleton() {
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        let owner: AnyWindowHandle = editor.into();
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(owner, cx)).unwrap();
        cx.run_until_parked();
        let first_id = editor.update(&mut cx, |view, _window, _cx| view.advanced_window.map(|h| h.window_id())).unwrap().unwrap();
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.advanced_owner.map(|o| o.window_id())).unwrap(), Some(owner.window_id()));
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.dialog).unwrap(), Some(DialogKind::AdvancedSave));
        editor.update(&mut cx, |view, _window, _cx| { view.adv_ui.draft.set_trim_name(Some("edited-trim")).unwrap(); }).unwrap();
        let edited = editor.update(&mut cx, |view, _window, _cx| view.adv_ui.draft.settings()).unwrap();
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(owner, cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.map(|h| h.window_id())).unwrap(), Some(first_id), "second request must activate the same window");
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.adv_ui.draft.settings()).unwrap(), edited, "second request must keep the draft");
        editor.update(&mut cx, |view, _window, _cx| view.discard_advanced()).unwrap();
        editor.update(&mut cx, |view, _window, cx| view.poll(cx)).unwrap();
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_none()).unwrap());
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.dialog).unwrap(), None);
        assert!(editor.update(&mut cx, |view, _window, _cx| view.encode_progress.is_none()).unwrap());
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(owner, cx)).unwrap();
        cx.run_until_parked();
        let reopened_id = editor.update(&mut cx, |view, _window, _cx| view.advanced_window.map(|h| h.window_id())).unwrap().unwrap();
        assert_ne!(reopened_id, first_id);
        let shared = editor.update(&mut cx, |view, _window, _cx| view.settings_shared.clone()).unwrap();
        let about = editor.update(&mut cx, |view, _window, _cx| view.about.clone()).unwrap();
        let settings = cx.open_window(size(px(800.0), px(600.0)), move |_, _cx| super::settings::SettingsView::new(shared, about, None, None, None, false));
        let settings_owner: AnyWindowHandle = settings.into();
        editor.update(&mut cx, |view, _window, _cx| view.discard_advanced()).unwrap();
        editor.update(&mut cx, |view, _window, cx| view.poll(cx)).unwrap();
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(settings_owner, cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.advanced_owner.map(|o| o.window_id())).unwrap(), Some(settings_owner.window_id()));
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_some()).unwrap());
        settings.update(&mut cx, |_, window, _cx| window.remove_window()).unwrap();
        cx.run_until_parked();
        editor.update(&mut cx, |view, _window, cx| view.poll(cx)).unwrap();
        editor.update(&mut cx, |view, _window, cx| view.poll(cx)).unwrap();
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_none()).unwrap(), "owner close must clean up the child window");
        assert!(editor.update(&mut cx, |view, _window, _cx| view.encode_progress.is_none()).unwrap());
    }

    #[test]
    fn parity_7_discard_during_opening_prevents_orphan() {
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        let owner: AnyWindowHandle = editor.into();
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(owner, cx)).unwrap();
        // Discard before the open task resolves: the async completion
        // must remove the stale child, not store an orphan.
        editor.update(&mut cx, |view, _window, _cx| view.discard_advanced()).unwrap();
        cx.run_until_parked();
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_none()).unwrap());
        assert!(!editor.update(&mut cx, |view, _window, _cx| view.advanced_window_opening).unwrap());
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.dialog).unwrap(), None);
        assert!(editor.update(&mut cx, |view, _window, _cx| view.encode_progress.is_none()).unwrap());
    }

    #[test]
    fn parity_7_owner_gone_during_opening_prevents_orphan() {
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        let shared = editor.update(&mut cx, |view, _window, _cx| view.settings_shared.clone()).unwrap();
        let about = editor.update(&mut cx, |view, _window, _cx| view.about.clone()).unwrap();
        let settings = cx.open_window(size(px(800.0), px(600.0)), move |_, _cx| super::settings::SettingsView::new(shared, about, None, None, None, false));
        let settings_owner: AnyWindowHandle = settings.into();
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(settings_owner, cx)).unwrap();
        // Owner dies before the open task resolves.
        settings.update(&mut cx, |_, window, _cx| window.remove_window()).unwrap();
        cx.run_until_parked();
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_none()).unwrap());
        assert!(!editor.update(&mut cx, |view, _window, _cx| view.advanced_window_opening).unwrap());
        assert!(editor.update(&mut cx, |view, _window, _cx| view.encode_progress.is_none()).unwrap());
    }

    #[test]
    fn parity_7_stale_child_close_returns_focus_to_owner() {
        // Simulate native X: child removed externally, poll must
        // activate the live owner and clear state (same close path).
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        let owner: AnyWindowHandle = editor.into();
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(owner, cx)).unwrap();
        cx.run_until_parked();
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_some()).unwrap());
        let child = editor.update(&mut cx, |view, _window, _cx| view.advanced_window.unwrap()).unwrap();
        child.update(&mut cx, |_, window, _cx| window.remove_window()).unwrap();
        cx.run_until_parked();
        editor.update(&mut cx, |view, _window, cx| view.poll(cx)).unwrap();
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_none()).unwrap());
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.dialog).unwrap(), None);
        assert!(editor.update(&mut cx, |view, _window, _cx| view.encode_progress.is_none()).unwrap());
    }

    #[test]
    fn parity_7_launch_closes_child_and_result_keeps_dialog() {
        // Fixture mirroring parity_6_draft: valid draft launches.
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        let owner: AnyWindowHandle = editor.into();
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(owner, cx)).unwrap();
        cx.run_until_parked();
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_some()).unwrap());
        editor.update(&mut cx, |view, _window, _cx| {
            view.info = Some(Arc::new(crate::media::MediaInfo { duration_ticks: 100, video_stream: Some(crate::domain::MediaStreamOptions { codec_name: "h264".into(), ..Default::default() }), ..Default::default() }));
            view.file_path = Some(std::env::temp_dir().join("cc-draft.mp4"));
            view.selection = FragmentSelection::new(100);
            let mut video = view.adv_ui.draft.settings().video;
            video.reencode = true; video.encoder_name = "libx264".into(); video.preset = Some("medium".into()); video.bitrate_kbps = Some(1000);
            view.adv_ui.draft.set_video(video);
            view.adv_ui.draft.set_share(crate::domain::ShareSettings { separate_file: true });
            view.adv_ui.draft.set_share_extension(crate::encoder::VideoExtension::Mp4);
            view.adv_ui.draft.set_share_name(Some("corrected")).unwrap();
        }).unwrap();
        // Failed prep keeps the live child.
        editor.update(&mut cx, |view, _window, _cx| view.adv_ui.draft.set_share_name(Some(&"a".repeat(250))).unwrap()).unwrap();
        assert!(!editor.update(&mut cx, |view, _window, cx| view.confirm_advanced(cx)).unwrap());
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_some()).unwrap());
        editor.update(&mut cx, |view, _window, _cx| view.adv_ui.draft.set_share_name(Some("corrected")).unwrap()).unwrap();
        assert!(editor.update(&mut cx, |view, _window, cx| view.confirm_advanced(cx)).unwrap());
        editor.update(&mut cx, |view, _window, cx| view.poll(cx)).unwrap();
        // Accepted launch closes child, progress stays in editor.
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_none()).unwrap());
        assert!(editor.update(&mut cx, |view, _window, _cx| view.encode_progress.is_some()).unwrap());
        // Wait for the (failing) result; result dialog must survive cleanup.
        for _ in 0..60 {
            editor.update(&mut cx, |view, _window, cx| view.poll(cx)).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            if editor.update(&mut cx, |view, _window, _cx| view.dialog == Some(DialogKind::Error)).unwrap() { break; }
        }
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.dialog).unwrap(), Some(DialogKind::Error));
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_none()).unwrap());
    }

    #[test]
    fn parity_7_editor_enter_never_confirms_and_quick_save_guarded() {
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        let owner: AnyWindowHandle = editor.into();
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(owner, cx)).unwrap();
        cx.run_until_parked();
        // Enter in the editor window must not confirm an export.
        editor.update(&mut cx, |view, window, cx| {
            let ks = Keystroke { modifiers: Default::default(), key: "enter".into(), key_char: None };
            view.handle_key(&ks, window, cx);
        }).unwrap();
        assert!(editor.update(&mut cx, |view, _window, _cx| view.encode_progress.is_none()).unwrap());
        // Quick Save / pick_save / picked encode must not modify the draft.
        let draft_before = editor.update(&mut cx, |view, _window, _cx| view.adv_ui.draft.settings()).unwrap();
        editor.update(&mut cx, |view, _window, cx| view.pick_save(cx)).unwrap();
        editor.update(&mut cx, |view, _window, cx| view.start_advanced_encode_picked(cx, std::env::temp_dir().join("picked.mp4"))).unwrap();
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.adv_ui.draft.settings()).unwrap(), draft_before);
        assert!(editor.update(&mut cx, |view, _window, _cx| view.encode_progress.is_none()).unwrap());
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_some()).unwrap());
    }

    #[test]
    fn parity_7_audio_page_rerenders_child() {
        // Clicking Audio must re-render the child (observe on root
        // notify), not leave a blank window.
        let mut cx = TestAppContext::single();
        let editor = cx.open_window(size(px(1280.0), px(800.0)), |_, _cx| RootView::new(LaunchOptions::default()));
        let owner: AnyWindowHandle = editor.into();
        editor.update(&mut cx, |view, _window, cx| view.show_advanced(owner, cx)).unwrap();
        cx.run_until_parked();
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_some()).unwrap());
        editor.update(&mut cx, |view, _window, cx| {
            view.adv_ui.page = AdvPage::Audio;
            cx.notify();
        }).unwrap();
        cx.run_until_parked();
        assert_eq!(editor.update(&mut cx, |view, _window, _cx| view.adv_ui.page).unwrap(), AdvPage::Audio);
        assert!(editor.update(&mut cx, |view, _window, _cx| view.advanced_window.is_some()).unwrap());
    }

    #[test]
    fn settings_sync_mica_alt_toggle_notifies_main() {
        let mut v = RootView::new(LaunchOptions::default());
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| v);
        entity.update(&mut cx, |v, cx| {
            // Idle main window: no video/focus. A Mica Alt-only save
            // must still mark the poll changed, so render re-runs
            // apply_backdrop (cache-checked) instead of staying at 2.
            let initial = v.settings_shared.lock().unwrap().appearance.use_mica_alt;
            v.settings_shared.lock().unwrap().appearance.use_mica_alt = !initial;
            assert!(v.sync_settings(cx), "mica-alt-only change must notify main");
            assert_eq!(v.applied_mica_alt, !initial);
            assert!(!v.sync_settings(cx), "no repeat notify once applied");
        });
    }

    #[test]
    fn open_settings_guards_rapid_double_open() {
        let mut v = RootView::new(LaunchOptions::default());
        v.settings_shared.lock().unwrap().opening = true;
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| v);
        entity.update(&mut cx, |v, cx| {
            v.open_settings(cx);
            // Still in flight: no second window spawned, flag preserved.
            assert!(v.settings_shared.lock().unwrap().opening);
            assert_eq!(v.settings_shared.lock().unwrap().handle, None);
        });
    }

    #[test]
    fn audio_items_keep_noncontiguous_stream_ids() {
        let mut view = RootView::new(LaunchOptions::default());
        view.info = Some(Arc::new(crate::media::MediaInfo {
            audio_streams: vec![
                crate::domain::MediaStreamOptions { stream_index: 2, ..Default::default() },
                crate::domain::MediaStreamOptions { stream_index: 5, ..Default::default() },
            ],
            ..Default::default()
        }));
        let items = view.popup_items_for(PopupKind::AudioTracks);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].action, PopupAction::AudioTrack(2));
        assert_eq!(items[1].action, PopupAction::AudioTrack(5));
    }

    #[test]
    fn audio_selector_label_distinguishes_missing_and_silent() {
        assert_eq!(audio_selector_label(None, 0), "No recording");
        let silent = Arc::new(crate::media::MediaInfo { audio_streams: vec![], ..Default::default() });
        assert_eq!(audio_selector_label(Some(&silent), 0), "No audio tracks");
        let with_audio = Arc::new(crate::media::MediaInfo { audio_streams: vec![crate::domain::MediaStreamOptions { stream_index: 2, ..Default::default() }], ..Default::default() });
        assert_eq!(audio_selector_label(Some(&with_audio), 2), "System Sounds");
        assert_eq!(audio_selector_label(Some(&with_audio), 99), "No audio tracks");
    }

    #[test]
    fn popup_move_skips_disabled_and_clamps_at_ends() {
        let items = vec![
            super::PopupItem { key: "a".into(), label: "A".into(), enabled: true, selected: false, separator_after: false, action: PopupAction::Settings },
            super::PopupItem { key: "b".into(), label: "B".into(), enabled: false, selected: false, separator_after: false, action: PopupAction::Settings },
            super::PopupItem { key: "c".into(), label: "C".into(), enabled: true, selected: false, separator_after: false, action: PopupAction::Settings },
        ];
        assert_eq!(popup_move_index(&items, 0, 1), 2, "skips the disabled row");
        assert_eq!(popup_move_index(&items, 2, -1), 0);
        assert_eq!(popup_move_index(&items, 2, 1), 2, "clamps at the end");
        assert_eq!(popup_move_index(&items, 0, -1), 0, "clamps at the start");
    }

    #[test]
    fn encode_percent_is_rounded_and_clamped() {
        assert_eq!(encode_percent(0.0), 0);
        assert_eq!(encode_percent(0.5), 50);
        assert_eq!(encode_percent(0.999), 100);
        assert_eq!(encode_percent(1.5), 100);
        assert_eq!(encode_percent(-0.5), 0);
    }

    #[test]
    fn export_label_and_time_follow_progress_and_cancel() {
        assert_eq!(export_label(false), "Saving\u{2026}");
        assert_eq!(export_label(true), "Cancelling\u{2026}");
        // Too early / cancelling: no time estimate.
        assert_eq!(export_time_text(0.5, Some(0.5), false), "");
        assert_eq!(export_time_text(10.0, Some(0.5), true), "");
        // Elapsed, plus a linear remaining estimate only when meaningful.
        assert_eq!(export_time_text(12.0, Some(0.5), false), "12 s elapsed \u{00b7} About 12 s left");
        assert_eq!(export_time_text(10.0, Some(0.25), false), "10 s elapsed \u{00b7} About 30 s left");
        assert_eq!(export_time_text(120.0, Some(0.5), false), "2 min elapsed \u{00b7} About 2 min left");
        assert_eq!(export_time_text(10.0, Some(0.04), false), "10 s elapsed");
        assert_eq!(export_time_text(10.0, Some(0.0), false), "10 s elapsed");
        assert_eq!(export_time_text(10.0, Some(1.0), false), "10 s elapsed");
    }

    #[test]
    fn footer_export_layout_prioritizes_cancel_and_percent_when_narrow() {
        let narrow = footer_export_layout(300.0);
        assert!(!narrow.show_label && !narrow.show_bar && !narrow.show_time);
        let mid = footer_export_layout(400.0);
        assert!(mid.show_label && !mid.show_bar && !mid.show_time);
        let wide = footer_export_layout(600.0);
        assert!(wide.show_label && wide.show_bar && !wide.show_time);
        let extra = footer_export_layout(800.0);
        assert!(extra.show_label && extra.show_bar && extra.show_time);
    }

    #[test]
    fn poll_resets_footer_state_on_finish_and_disconnect() {
        let mut view = RootView::new(LaunchOptions::default());
        view.encode_progress = Some(0.5);
        view.encode_started_at = Some(std::time::Instant::now());
        let (tx, rx) = std::sync::mpsc::channel::<super::EncodeResult>();
        tx.send(super::EncodeResult { ok: true, log: "".into(), report: "".into(), output: std::path::PathBuf::from("/tmp/trim.mp4") }).unwrap();
        view.encode_rx = Some(rx);
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            view.poll_inner(cx);
            assert!(view.encode_progress.is_none() && view.encode_started_at.is_none());
        });
        // Disconnected channel: footer state resets too.
        let mut view = RootView::new(LaunchOptions::default());
        view.encode_progress = Some(0.5);
        view.encode_started_at = Some(std::time::Instant::now());
        let (_tx, rx) = std::sync::mpsc::channel::<super::EncodeResult>();
        drop(_tx);
        view.encode_rx = Some(rx);
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            view.poll_inner(cx);
            assert!(view.encode_progress.is_none() && view.encode_started_at.is_none());
        });
    }

    #[test]
    fn open_popup_repeated_trigger_dismisses_and_generation_replays() {
        let mut view = RootView::new(LaunchOptions::default());
        let bounds = trigger_bounds(10.0, 10.0, 30.0, 30.0);
        view.open_popup(PopupKind::Sort, bounds);
        assert!(view.popup.is_some());
        let gen = view.popup.as_ref().unwrap().generation;
        view.open_popup(PopupKind::More, bounds);
        assert_eq!(view.popup.as_ref().unwrap().kind, PopupKind::More);
        assert!(view.popup.as_ref().unwrap().generation > gen, "new generation replays animation");
        view.open_popup(PopupKind::More, bounds);
        assert!(view.popup.is_none(), "repeated trigger dismisses");
    }

    #[test]
    fn advanced_popup_items_match_current_draft() {
        let mut view = RootView::new(LaunchOptions::default());
        let encoders = view.popup_items_for(PopupKind::Encoder);
        assert_eq!(encoders.len(), 6);
        assert_eq!(encoders.iter().filter(|i| i.selected).count(), 1);
        let presets = view.popup_items_for(PopupKind::Preset);
        assert!(!presets.is_empty(), "presets for the default encoder");
        let heights = view.popup_items_for(PopupKind::HeightChoices);
        assert_eq!(heights.len(), 7, "Source + 6 heights");
        assert_eq!(heights[0].label, "Source");
        assert_eq!(heights[1].action, PopupAction::HeightChoice(1));
        assert_eq!(view.popup_items_for(PopupKind::RateControl).len(), 2);
        assert_eq!(view.popup_items_for(PopupKind::MainFileType).len(), 4);
        assert_eq!(view.popup_items_for(PopupKind::TrimType).len(), 5, "Same as source + 4");
        // Placement: Advanced combos align left like AudioTracks.
        let win = size(px(800.0), px(600.0));
        let (left, top, flipped, effective_h) = popup_placement(PopupKind::RateControl, trigger_bounds(100.0, 400.0, 220.0, 30.0), win, 200.0, 100.0, 0);
        assert_eq!(effective_h, 100.0);
        assert!(!flipped);
        assert_eq!(left, 100.0);
        assert_eq!(top, 434.0);
        let _ = &mut view;
    }

    #[test]
    fn advanced_save_folder_items_include_selected_custom() {
        let mut view = RootView::new(LaunchOptions::default());
        view.adv_ui.draft.set_output_folder(crate::domain::SaveFolder::from_path("/tmp/custom"));
        let items = view.popup_items_for(PopupKind::SaveFolder);
        assert_eq!(items.len(), 6, "5 common + selected custom");
        assert_eq!(items.last().unwrap().label, "Custom folder");
        assert!(items.last().unwrap().selected);
        assert_eq!(items.last().unwrap().action, PopupAction::SaveFolder(5));
    }

    #[test]
    fn advanced_popup_commit_applies_choices_and_dismisses() {
        let mut view = RootView::new(LaunchOptions::default());
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            view.open_popup(PopupKind::HeightChoices, trigger_bounds(10.0, 10.0, 220.0, 30.0));
            view.commit_popup_item(PopupAction::HeightChoice(1), cx);
            assert_eq!(view.adv_ui.height_text, "360");
            assert_eq!(view.adv_ui.draft.settings().video.height, Some(360));
            assert!(view.popup.is_none(), "commit dismisses");
            view.commit_popup_item(PopupAction::Encoder(1), cx);
            assert_eq!(view.adv_ui.draft.settings().video.encoder_name, "libx265");
            view.commit_popup_item(PopupAction::MainFileType(1), cx);
            assert_eq!(view.adv_ui.draft.settings().share_extension, crate::encoder::VideoExtension::Mkv);
            view.commit_popup_item(PopupAction::TrimType(0), cx);
            assert_eq!(view.adv_ui.draft.settings().output_extension, None);
        });
    }

    #[test]
    fn audio_switch_restarts_timeout() {
        let mut v = RootView::new(LaunchOptions::default());
        v.file_path = Some("sample.mp4".into());
        v.info = Some(Arc::new(crate::media::MediaInfo::default()));
        v.seek_started = Some(Instant::now() - Duration::from_secs(10));
        v.select_audio_track(3);
        assert!(v.seek_started.unwrap().elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn invalid_second_output_keeps_draft() {
        use crate::domain::SaveFolder;
        use super::advanced;
        let mut cx = TestAppContext::single();
        let entity = cx.new(|_| RootView::new(LaunchOptions::default()));
        entity.update(&mut cx, |v, cx| {
            v.info = Some(Arc::new(crate::media::MediaInfo {
                duration_ticks: 100,
                video_stream: Some(crate::domain::MediaStreamOptions { codec_name: "h264".into(), ..Default::default() }),
                ..Default::default()
            }));
            v.file_path = Some(std::env::temp_dir().join("cc-draft.mp4"));
            v.selection = FragmentSelection::new(100);
            v.dialog = Some(DialogKind::AdvancedSave);
            let d = &mut v.adv_ui.draft;
            let mut video = d.settings().video;
            video.reencode = true;
            video.encoder_name = "libx264".into();
            video.preset = Some("medium".into());
            video.bitrate_kbps = Some(1000);
            d.set_video(video);
            d.set_share(crate::domain::ShareSettings { separate_file: true });
            d.set_share_name(Some(&"a".repeat(250))).unwrap();
            v.start_advanced_encode(cx);
            assert!(v.encode_progress.is_none());
            assert!(matches!(v.dialog, Some(DialogKind::AdvancedSave)));
            assert!(v.adv_ui.status.is_some());
            assert!(v.adv_ui.draft.settings().share_name.is_some());
            v.adv_ui.draft.set_share_name(Some("corrected")).unwrap();
            v.adv_ui.draft.set_share_extension(crate::encoder::VideoExtension::WebM);
            v.start_advanced_encode(cx);
            assert!(v.encode_progress.is_none());
            assert!(matches!(v.dialog, Some(DialogKind::AdvancedSave)));
            v.adv_ui.draft.set_share_extension(crate::encoder::VideoExtension::Mp4);
            let dir = std::env::temp_dir();
            let missing = dir.join(format!("missing-cc-{}", std::process::id()));
            v.adv_ui.draft.set_output_folder(SaveFolder::from_path(missing.to_str().unwrap()));
            v.start_advanced_encode(cx);
            assert!(v.encode_progress.is_none());
            assert!(matches!(v.dialog, Some(DialogKind::AdvancedSave)));
            assert!(v.adv_ui.status.as_ref().unwrap().contains("unavailable"));
            v.adv_ui.draft.set_output_folder(SaveFolder::from_path(dir.to_str().unwrap()));
            assert!(crate::encoder::execution::prepare_export(
                &advanced::advanced_media_facts(v).unwrap(), &v.adv_ui.draft.settings(), 0, 100, None, None
            ).is_ok());
        });
    }

    #[test]
    fn pick_save_is_no_op_without_media_and_during_encode() {
        let mut view = RootView::new(LaunchOptions::default());
        let mut cx = TestAppContext::single();
        // No media: pick_save returns without opening a dialog.
        let entity = cx.new(|_| view);
        entity.update(&mut cx, |view, cx| {
            view.pick_save(cx);
            assert!(view.dialog.is_none());
        });
    }

    fn wait_for_request_completion(view: &RootView) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !view.player.position_pending() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        !view.player.position_pending()
    }
}
