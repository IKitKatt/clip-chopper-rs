//! Windows Mica / Mica Alt backdrop for GPUI windows.
//!
//! GPUI already implements the backdrop itself: on Windows,
//! `Window::set_background_appearance` calls `DwmSetWindowAttribute`
//! with `DWMWA_SYSTEMBACKDROP_TYPE` (guarded to build >= 22621), using
//! value 2 (Mica, `DWMSBT_MAINWINDOW`) for `MicaBackdrop` and value 4
//! (Mica Alt, `DWMSBT_TABBEDWINDOW`) for `MicaAltBackdrop`. Prefer that
//! native API; do not re-implement the DWM call for the backdrop.
//!
//! Dark mode has no per-window native GPUI API on Windows
//! (`App::set_window_appearance` is a no-op there), so dark is applied
//! directly through `DWMWA_USE_IMMERSIVE_DARK_MODE` (20) on the raw
//! HWND obtained via `raw_window_handle::HasWindowHandle`. The light/dark
//! *palette* (opaque panels, text colors) is the caller's job; this
//! module only touches native window chrome.
//!
//! Visibility: the Mica backdrop is only visible where the window's
//! content is transparent, and only when Windows transparency is enabled
//! (`EnableTransparency` in Personalize). When it is disabled, `apply`
//! requests `Opaque` and returns `false`, so callers keep opaque theme
//! backgrounds instead of translucent layers over an opaque window.
//! Call `apply` once per window at creation and on theme/Mica toggles
//! or activation only — never per frame (it is a DWM call, not a
//! render state).

/// Parse one `reg query` output line as a DWORD for `name` (e.g.
/// `    EnableTransparency    REG_DWORD    0x1`). Accepts `0x1` and
/// `0x00000001` forms; returns `None` for other names / values.
pub(crate) fn parse_reg_dword(line: &str, name: &str) -> Option<u32> {
    let mut parts = line.split_whitespace();
    if parts.next() != Some(name) {
        return None;
    }
    let raw = parts.last()?;
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        raw.parse().ok()
    }
}

/// Query a single DWORD from a Windows registry key via `reg query`.
/// `None` on non-Windows, on a failed query, or when the value is absent.
#[cfg(windows)]
pub(crate) fn reg_dword(path: &str, name: &str) -> Option<u32> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("reg")
        .args(["query", path])
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(v) = parse_reg_dword(line, name) {
            return Some(v);
        }
    }
    None
}
#[cfg(not(windows))]
pub(crate) fn reg_dword(_path: &str, _name: &str) -> Option<u32> {
    None
}

/// Whether Windows transparency is enabled (Personalize `EnableTransparency`
/// == 1). This gates Mica (2 / 4): without it the backdrop is `Opaque`.
pub(crate) fn transparency_enabled() -> bool {
    reg_dword(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "EnableTransparency") == Some(1)
}

/// Initial `WindowOptions::window_background` for a new window, so DWM
/// is set at creation instead of flashing `Opaque` until the first
/// render calls `apply`. `material` is the startup transparency state;
/// without it the background is `Opaque` (and on non-Windows there is
/// no DWM backdrop at all).
pub(super) fn initial_window_background(alt: bool, material: bool) -> gpui::WindowBackgroundAppearance {
    #[cfg(windows)]
    { if material { backdrop_for(alt) } else { gpui::WindowBackgroundAppearance::Opaque } }
    #[cfg(not(windows))]
    { let _ = (alt, material); gpui::WindowBackgroundAppearance::Opaque }
}

/// Backdrop to request for `alt`: Mica Alt (value 4) or Mica (value 2).
pub(super) fn backdrop_for(alt: bool) -> gpui::WindowBackgroundAppearance {
    if alt {
        gpui::WindowBackgroundAppearance::MicaAltBackdrop
    } else {
        gpui::WindowBackgroundAppearance::MicaBackdrop
    }
}

/// Whether a read-back `DWMWA_SYSTEMBACKDROP_TYPE` value matches the
/// requested backdrop (2 = Mica, 4 = Mica Alt).
fn backdrop_type_matches(value: u32, alt: bool) -> bool {
    value == if alt { 4 } else { 2 }
}

/// Apply the backdrop (and dark chrome) to a window, then verify it
/// actually took effect by reading back `DWMWA_SYSTEMBACKDROP_TYPE`
/// (38) with `DwmGetWindowAttribute`. Returns `true` only when the
/// HRESULT is 0 and the value matches the requested type (2 / 4).
/// On failure or mismatch the window is switched to `Opaque` and
/// `false` is returned, so callers keep opaque (material=false)
/// palettes instead of translucent layers over an opaque window.
/// Non-Windows: no-op, returns `false`. Callers must cache the last
/// `(alt, dark)` and call only on change / activation, so the checks
/// inside are not a per-frame cost.
pub(super) fn apply(window: &mut gpui::Window, alt: bool, dark: bool) -> bool {
    #[cfg(windows)]
    {
        if !transparency_enabled() {
            window.set_background_appearance(gpui::WindowBackgroundAppearance::Opaque);
            set_immersive_dark(window, dark);
            return false;
        }
        window.set_background_appearance(backdrop_for(alt));
        set_immersive_dark(window, dark);
        let Some(hwnd) = hwnd_of(window) else {
            window.set_background_appearance(gpui::WindowBackgroundAppearance::Opaque);
            return false;
        };
        let mut value: u32 = 0;
        let hr = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &value as *const u32 as *const std::ffi::c_void,
                std::mem::size_of_val(&value) as u32,
            )
        };
        let ok = hr == 0 && backdrop_type_matches(value, alt);
        if !ok {
            window.set_background_appearance(gpui::WindowBackgroundAppearance::Opaque);
        }
        ok
    }
    #[cfg(not(windows))]
    {
        let _ = (window, alt, dark);
        false
    }
}

#[cfg(windows)]
pub(crate) fn hwnd_of(window: &gpui::Window) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::HasWindowHandle;
    // The inherent `window_handle()` returns AnyWindowHandle; the raw
    // handle comes from the HasWindowHandle trait method.
    let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(window) else { return None };
    let raw_window_handle::RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return None;
    };
    Some(raw.hwnd.get() as *mut std::ffi::c_void)
}

#[cfg(windows)]
fn set_immersive_dark(window: &gpui::Window, dark: bool) {
    let Some(hwnd) = hwnd_of(window) else { return };
    // SAFETY: `hwnd` is the live HWND returned for this window.
    unsafe {
        let value: u32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &value as *const u32 as *const std::ffi::c_void,
            std::mem::size_of_val(&value) as u32,
        );
    }
}

#[cfg(windows)]
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
#[cfg(windows)]
const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;

#[cfg(windows)]
extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: *mut std::ffi::c_void,
        dwm_attribute: u32,
        p_value: *const std::ffi::c_void,
        cb_value: u32,
    ) -> u32;
    fn DwmGetWindowAttribute(
        hwnd: *mut std::ffi::c_void,
        dwm_attribute: u32,
        p_value: *const std::ffi::c_void,
        cb_value: u32,
    ) -> u32;
}

#[cfg(test)]
mod tests {
    use super::{backdrop_for, backdrop_type_matches, parse_reg_dword};
    use gpui::WindowBackgroundAppearance;

    #[test]
    fn backdrop_alt_is_mica_alt() {
        assert_eq!(backdrop_for(true), WindowBackgroundAppearance::MicaAltBackdrop);
        assert_eq!(backdrop_for(false), WindowBackgroundAppearance::MicaBackdrop);
    }

    #[test]
    fn parity_2_registry_dword_forms() {
        assert_eq!(parse_reg_dword("    EnableTransparency    REG_DWORD    0x1", "EnableTransparency"), Some(1));
        assert_eq!(parse_reg_dword("    AppsUseLightTheme    REG_DWORD    0x00000001", "AppsUseLightTheme"), Some(1));
        assert_eq!(parse_reg_dword("    AppsUseLightTheme    REG_DWORD    0x00000000", "AppsUseLightTheme"), Some(0));
        assert_eq!(parse_reg_dword("    EnableTransparency    REG_DWORD    0x1", "AppsUseLightTheme"), None);
    }

    #[test]
    fn parity_2_dwm38_matches_desired_type_only() {
        assert!(backdrop_type_matches(2, false));
        assert!(backdrop_type_matches(4, true));
        assert!(!backdrop_type_matches(4, false));
        assert!(!backdrop_type_matches(2, true));
        assert!(!backdrop_type_matches(0, false));
        assert!(!backdrop_type_matches(1, true));
    }
}
