//! Icons: WinUI system glyphs on Windows, SVG fallback elsewhere.
//!
//! On Windows, `icon()` extracts the outline of the installed Segoe Fluent
//! Icons (`SegoeIcons.ttf`) or Segoe MDL2 Assets (`segmdl2.ttf`) glyph at
//! runtime with `ttf-parser`, mirrors it exactly when the role requires
//! it, and renders it as an SVG path cached per glyph. No font file is
//! embedded or redistributed. When no system font is available (non-Windows
//! builds, or a Windows install without either font), the hand-drawn
//! 24×24 SVG artwork below is used instead, so every glyph always renders.
//!
//! Callers keep passing the SVG *box* size (hit-box glyph size, e.g. 27
//! for transport, 22 for sidebar, 14 for window controls). `icon()`
//! converts that to a font em by role — transport ≈20px, command ≈16px,
//! window ≈10px, carets ≈11–12px — and the font path is centred in the
//! em box. Hit boxes themselves live in the callers, not here.
//! See `/tmp/cc3-icon-api.md` for the API contract.

use gpui::{px, svg, Rgba, Styled, Svg};

/// Rgba → "#rrggbb".
pub fn hex(c: Rgba) -> String {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    format!("#{:02x}{:02x}{:02x}", q(c.r), q(c.g), q(c.b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Glyph {
    Play,
    Pause,
    SeekBack,
    SeekFwd,
    FramePrev,
    FrameNext,
    FlagStart,
    FlagStop,
    Crop,
    Camera,
    FolderDown,
    Refresh,
    SortUpDown,
    More,
    Pane,
    Minimize,
    Maximize,
    Restore,
    Close,
    CaretDown,
    Speaker,
    Clock,
    Save,
    Settings,
    Check,
    Video,
    Audio,
    Output,
    Preview,
    Undo,
    Logo,
    Person,
    Appearance,
}

/// Sizing role for a glyph: determines the font em used when a system
/// font outline is available. SVG fallback always uses the caller size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconRole {
    /// Transport buttons: 27px box → ≈20px em.
    Transport,
    /// Sidebar / command icons: 22px box → ≈16px em.
    Command,
    /// Window controls: 14px box → ≈10px em.
    Window,
    /// Carets: 12–14px box → ≈11–12px em.
    Caret,
}

pub fn role(glyph: Glyph) -> IconRole {
    match glyph {
        Glyph::Play | Glyph::Pause | Glyph::SeekBack | Glyph::SeekFwd
        | Glyph::FramePrev | Glyph::FrameNext | Glyph::FlagStart | Glyph::FlagStop
        | Glyph::Clock | Glyph::Crop | Glyph::Camera => IconRole::Transport,
        Glyph::Minimize | Glyph::Maximize | Glyph::Restore | Glyph::Close => IconRole::Window,
        Glyph::CaretDown => IconRole::Caret,
        _ => IconRole::Command,
    }
}

/// Font em (pixels) for a caller box `size`, by role. Proportional, so
/// the 26px Save box stays larger than the 22px sidebar icons.
pub fn font_em(glyph: Glyph, size: f32) -> f32 {
    match role(glyph) {
        IconRole::Transport => size * (20.0 / 27.0),
        IconRole::Command => size * (16.0 / 22.0),
        IconRole::Window => size * (10.0 / 14.0),
        IconRole::Caret => size * (11.5 / 12.0),
    }
}

/// WinUI Symbol code point for a glyph, plus whether the WinUI role uses
/// the horizontally mirrored glyph (SeekBack/FramePrev mirror E847/E846).
/// `None` means no system-font glyph: SVG fallback only (Logo, Person).
pub fn font_spec(glyph: Glyph) -> Option<(u32, bool)> {
    Some(match glyph {
        Glyph::Play => (0xE768, false),
        Glyph::Pause => (0xE769, false),
        Glyph::SeekBack => (0xE847, true),
        Glyph::SeekFwd => (0xE847, false),
        Glyph::FramePrev => (0xE846, true),
        Glyph::FrameNext => (0xE846, false),
        Glyph::FlagStart => (0xE819, false),
        Glyph::FlagStop => (0xE81A, false),
        Glyph::Clock => (0xE823, false),
        Glyph::Crop => (0xE7A8, false),
        Glyph::Camera => (0xE722, false),
        Glyph::FolderDown => (0xE8B7, false),
        Glyph::Refresh => (0xE72C, false),
        Glyph::SortUpDown => (0xE8CB, false),
        Glyph::More => (0xE712, false),
        Glyph::Pane => (0xE700, false),
        Glyph::Settings => (0xE713, false),
        Glyph::Check => (0xE73E, false),
        Glyph::Video => (0xE714, false),
        Glyph::Audio => (0xE767, false),
        Glyph::Output => (0xE74E, false),
        Glyph::Preview => (0xE890, false),
        Glyph::Undo => (0xE7A7, false),
        Glyph::Save => (0xE792, false),
        Glyph::Minimize => (0xE921, false),
        Glyph::Maximize => (0xE922, false),
        Glyph::Restore => (0xE923, false),
        Glyph::Close => (0xE8BB, false),
        Glyph::CaretDown => (0xE70D, false),
        Glyph::Speaker | Glyph::Logo | Glyph::Person | Glyph::Appearance => return None,
    })
}

/// Inner SVG markup for a glyph (fallback). `COLOR` tokens are
/// substituted by `icon`.
fn body(glyph: Glyph) -> &'static str {
    match glyph {
        // Per-glyph ink extents (geometry expanded by half the 1.8
        // stroke where stroked) normalized to the measured reference ink
        // at the rendered size: transport 27px (Play 17x18, seek 18x17,
        // frame 18x17, marks 18x20, crop 20x20, camera 20x19), sidebar
        // 22px (folder 16x14, refresh 16x16, sort 16x12, pane 16x10).
        // Hit boxes stay separate in `icon_button_sized` / `win_button`.
        Glyph::Play => r#"<polygon points="4.44 4 19.56 12 4.44 20" fill="COLOR" stroke="none"/>"#,
        Glyph::Pause => r#"<rect x="5.33" y="4" width="4" height="16" fill="COLOR" stroke="none"/><rect x="14.67" y="4" width="4" height="16" fill="COLOR" stroke="none"/>"#,
        Glyph::SeekBack => r#"<polygon points="20 4.44 20 19.56 12 12" fill="COLOR" stroke="none"/><polygon points="12 4.44 12 19.56 4 12" fill="COLOR" stroke="none"/>"#,
        Glyph::SeekFwd => r#"<polygon points="4 4.44 4 19.56 12 12" fill="COLOR" stroke="none"/><polygon points="12 4.44 12 19.56 20 12" fill="COLOR" stroke="none"/>"#,
        Glyph::FramePrev => r#"<line x1="5" y1="5.34" x2="5" y2="18.66" stroke="COLOR"/><polygon points="20 4.44 20 19.56 9 12" fill="COLOR" stroke="none"/>"#,
        Glyph::FrameNext => r#"<line x1="19" y1="5.34" x2="19" y2="18.66" stroke="COLOR"/><polygon points="4 4.44 4 19.56 15 12" fill="COLOR" stroke="none"/>"#,
        Glyph::FlagStart => r#"<line x1="5" y1="4" x2="5" y2="20" stroke="COLOR"/><path d="M5 5h12a2.5 2.5 0 0 1 2.5 2.5v3a2.5 2.5 0 0 1-2.5 2.5H5z" stroke="COLOR"/>"#,
        Glyph::FlagStop => r#"<line x1="19" y1="4" x2="19" y2="20" stroke="COLOR"/><path d="M19 5H7.5a2.5 2.5 0 0 0-2.5 2.5v3a2.5 2.5 0 0 0 2.5 2.5h12z" stroke="COLOR"/>"#,
        Glyph::Crop => r#"<path d="M8 4v12" stroke="COLOR"/><path d="M4 8h12" stroke="COLOR"/><path d="M16 20V8" stroke="COLOR"/><path d="M20 16H8" stroke="COLOR"/>"#,
        Glyph::Camera => r#"<path d="M4 8.45h2l2-4h8l2 4h2v11.09H4z" stroke="COLOR"/><circle cx="12" cy="13.5" r="3.5" stroke="COLOR"/>"#,
        Glyph::FolderDown => r#"<path d="M3.44 7.35a1.76 1.82 0 0 1 1.76-1.82H10.64L12.88 7.77H16.74A1.76 1.82 0 0 1 18.5 9.59V17.36A1.76 1.82 0 0 1 16.74 19.18H5.2A1.76 1.82 0 0 1 3.44 17.36z" stroke="COLOR"/><line x1="12" y1="10.09" x2="12" y2="15.88" stroke="COLOR"/><polyline points="9.64 13.27 12 15.88 14.32 13.27" stroke="COLOR"/>"#,
        Glyph::Refresh => r#"<path d="M19.9 12a7.9 7.9 0 1 1-3.1-6.3" stroke="COLOR"/><polyline points="19.9 4.1 19.9 8.5 15.5 8.5" stroke="COLOR"/>"#,
        Glyph::SortUpDown => r#"<polyline points="6.71 6.31 6.71 17.69" stroke="COLOR"/><polyline points="4.36 9.95 6.71 6.31 9.04 9.95" stroke="COLOR"/><polyline points="17.29 17.69 17.29 6.31" stroke="COLOR"/><polyline points="14.64 14.85 17.29 17.69 19.93 14.85" stroke="COLOR"/>"#,
        Glyph::More => r#"<circle cx="5" cy="12" r="1.7" fill="COLOR" stroke="none"/><circle cx="12" cy="12" r="1.7" fill="COLOR" stroke="none"/><circle cx="19" cy="12" r="1.7" fill="COLOR" stroke="none"/>"#,
        Glyph::Pane => r#"<rect x="3.44" y="5.47" width="15.86" height="9.24" rx="1.76" stroke="COLOR"/><line x1="9.04" y1="5.47" x2="9.04" y2="14.71" stroke="COLOR"/>"#,
        Glyph::Minimize => r#"<line x1="5" y1="12" x2="19" y2="12" stroke="COLOR"/>"#,
        Glyph::Maximize => r#"<rect x="5" y="5" width="14" height="14" rx="1" stroke="COLOR"/>"#,
        Glyph::Restore => r#"<rect x="9" y="9" width="11" height="11" rx="1" stroke="COLOR"/><path d="M15 9V4H4v11h5" stroke="COLOR"/>"#,
        Glyph::Close => r#"<line x1="6" y1="6" x2="18" y2="18" stroke="COLOR"/><line x1="18" y1="6" x2="6" y2="18" stroke="COLOR"/>"#,
        Glyph::CaretDown => r#"<polyline points="6 9 12 15 18 9" stroke="COLOR"/>"#,
        Glyph::Clock => r#"<ellipse cx="12" cy="12" rx="7" ry="8" stroke="COLOR"/><polyline points="12 8 12 12 16 15" stroke="COLOR"/>"#,
        Glyph::Save => r#"<path d="M4 4h12l4 4v11a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2z" stroke="COLOR"/><path d="M4 7h16" stroke="COLOR"/><rect x="7" y="4" width="9" height="5" stroke="COLOR"/>"#,
        Glyph::Settings => r#"<circle cx="12" cy="12" r="3.2" stroke="COLOR"/><path d="M12 4v3M12 17v3M4 12h3M17 12h3M6.3 6.3l2.1 2.1M15.6 15.6l2.1 2.1M17.7 6.3l-2.1 2.1M8.4 15.6l-2.1 2.1" stroke="COLOR"/>"#,
        Glyph::Check => r#"<polyline points="5 12 10 17 19 7" stroke="COLOR"/>"#,
        Glyph::Video => r#"<rect x="3" y="6" width="13" height="12" rx="2" stroke="COLOR"/><polygon points="16 10 20 8 20 16 16 14" fill="COLOR" stroke="none"/>"#,
        Glyph::Audio => r#"<path d="M11 5 6 9H3v6h3l5 4z" stroke="COLOR"/><path d="M15.5 8.5a5 5 0 0 1 0 7" stroke="COLOR"/>"#,
        Glyph::Output => r#"<path d="M5 4h11l3 3v11a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V4z" stroke="COLOR"/><path d="M5 8h14" stroke="COLOR"/><rect x="8" y="4" width="6" height="4" stroke="COLOR"/>"#,
        Glyph::Preview => r#"<path d="M2.5 12c2.5-4.5 6-6.5 9.5-6.5S19.5 7.5 22 12c-2.5 4.5-6 6.5-9.5 6.5S5 16.5 2.5 12z" stroke="COLOR"/><circle cx="12" cy="12" r="3" stroke="COLOR"/>"#,
        Glyph::Undo => r#"<path d="M9 5 4 10l5 5" stroke="COLOR"/><path d="M4 10h11a4.5 4.5 0 0 1 0 9h-6" stroke="COLOR"/>"#,
        Glyph::Speaker => r#"<path d="M11 5 6 9H3v6h3l5 4z" stroke="COLOR"/><path d="M15.5 8.5a5 5 0 0 1 0 7" stroke="COLOR"/>"#,
        Glyph::Logo => r##"<rect width="24" height="24" rx="6" fill="#2f9e44"/><g stroke="#ffffff" stroke-width="2" fill="none" stroke-linecap="round"><circle cx="7" cy="17" r="2.2"/><circle cx="15" cy="17" r="2.2"/><line x1="8.6" y1="15.4" x2="17" y2="5"/><line x1="15.4" y1="15.4" x2="7" y2="5"/></g>"##,
        // White figure silhouette (tinted by element color); used over the green logo tile.
        Glyph::Person => r#"<circle cx="12" cy="7.5" r="3.4" fill="COLOR" stroke="none"/><path d="M5.5 19.5c0-4.2 2.9-6.5 6.5-6.5s6.5 2.3 6.5 6.5z" fill="COLOR" stroke="none"/>"#,
        // Artist palette: disc with paint dots (SVG only).
        Glyph::Appearance => r#"<path d="M12 3a9 9 0 1 0 0 18c1.5 0 2.5-1 2.5-2.5 0-1.5-1-2.5-2.5-2.5H9.5a3.5 3.5 0 0 1-3.5-3.5 3.5 3.5 0 0 1 3.5-3.5h3a3.5 3.5 0 0 1 3.5 3.5" stroke="COLOR"/><circle cx="8" cy="7.5" r="1.6" fill="COLOR" stroke="none"/><circle cx="16" cy="7.5" r="1.6" fill="COLOR" stroke="none"/><circle cx="12" cy="11" r="1.6" fill="COLOR" stroke="none"/>"#,
    }
}

/// Build an icon element for `glyph`. `size` is the caller's SVG box
/// size; see the module docs for the font-em conversion. On Windows
/// with an installed system font, a native glyph outline is used;
/// otherwise the SVG fallback is used.
pub fn icon(glyph: Glyph, c: Rgba, size: f32) -> Svg {
    #[cfg(windows)]
    {
        if let Some(path) = native_path(glyph) {
            let color = hex(c);
            let markup = format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\" fill=\"{}\" stroke=\"none\"><path d=\"{}\" fill=\"{}\"/></svg>",
                color, path, color
            );
            return svg()
                .data(markup.as_bytes())
                .w(px(font_em(glyph, size)))
                .h(px(font_em(glyph, size)))
                .text_color(c);
        }
    }
    let color = hex(c);
    let mut markup = String::new();
    markup.push_str(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\" fill=\"none\" stroke-width=\"1.8\" stroke-linecap=\"round\" stroke-linejoin=\"round\">",
    );
    markup.push_str(&body(glyph).replace("COLOR", &color));
    markup.push_str("</svg>");
    svg()
        .data(markup.as_bytes())
        .w(px(size))
        .h(px(size))
        .text_color(c)
}

// ---- Windows system-font outlines (cfg(windows) only) ----

#[cfg(windows)]
mod win_font {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    #[derive(Debug, Clone)]
    pub enum Seg {
        Move(f32, f32),
        Line(f32, f32),
        Quad(f32, f32, f32, f32),
        Curve(f32, f32, f32, f32, f32, f32),
        Close,
    }

    struct Builder(Vec<Seg>);
    impl ttf_parser::OutlineBuilder for Builder {
        fn move_to(&mut self, x: f32, y: f32) { self.0.push(Seg::Move(x, y)); }
        fn line_to(&mut self, x: f32, y: f32) { self.0.push(Seg::Line(x, y)); }
        fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
            self.0.push(Seg::Quad(x1, y1, x, y));
        }
        fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
            self.0.push(Seg::Curve(x1, y1, x2, y2, x, y));
        }
        fn close(&mut self) { self.0.push(Seg::Close); }
    }

    /// Map font coordinates to the 24×24 viewBox, centring the glyph's
    /// bounding box in it at `units_per_em` scale. Mirroring reflects
    /// every x about the bbox centre — an exact horizontal mirror.
    pub fn path_from_segments(segs: &[Seg], bbox: ttf_parser::Rect, upem: u16, mirrored: bool) -> String {
        let scale = 24.0 / upem as f32;
        let w = (bbox.x_max - bbox.x_min) as f32;
        let h = (bbox.y_max - bbox.y_min) as f32;
        let ox = (24.0 - w * scale) / 2.0;
        let oy = (24.0 - h * scale) / 2.0;
        let map = |x: f32, y: f32| -> (f32, f32) {
            // Normal: normalize against bbox.x_min. Mirroring: reflect x
            // about the bbox centre (x_max + x_min - x), then normalize,
            // which is x_max - x — an exact reflection about x=12.
            let x = if mirrored {
                bbox.x_max as f32 - x
            } else {
                x - bbox.x_min as f32
            };
            (x * scale + ox, (bbox.y_max as f32 - y) * scale + oy)
        };
        let f = |v: f32| format!("{v:.2}");
        let mut out = String::new();
        for seg in segs {
            match *seg {
                Seg::Move(x, y) => { let (x, y) = map(x, y); out.push_str(&format!("M{} {} ", f(x), f(y))); }
                Seg::Line(x, y) => { let (x, y) = map(x, y); out.push_str(&format!("L{} {} ", f(x), f(y))); }
                Seg::Quad(x1, y1, x, y) => {
                    let (x1, y1) = map(x1, y1); let (x, y) = map(x, y);
                    out.push_str(&format!("Q{} {} {} {} ", f(x1), f(y1), f(x), f(y)));
                }
                Seg::Curve(x1, y1, x2, y2, x, y) => {
                    let (x1, y1) = map(x1, y1); let (x2, y2) = map(x2, y2); let (x, y) = map(x, y);
                    out.push_str(&format!("C{} {} {} {} {} {} ", f(x1), f(y1), f(x2), f(y2), f(x), f(y)));
                }
                Seg::Close => out.push_str("Z "),
            }
        }
        out
    }

    static FONT_BYTES: OnceLock<Vec<Option<Vec<u8>>>> = OnceLock::new();
    static PATH_CACHE: OnceLock<Mutex<HashMap<Glyph, Option<String>>>> = OnceLock::new();

    fn load_font_bytes() -> &'static Vec<Option<Vec<u8>>> {
        FONT_BYTES.get_or_init(|| {
            // Segoe Fluent Icons first, then Segoe MDL2 Assets.
            // Each font is kept separately so a glyph missing from the
            // first can fall back per glyph to the second.
            let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
            ["SegoeIcons.ttf", "segmdl2.ttf"].iter().map(|name| {
                let path = std::path::Path::new(&windir).join("Fonts").join(name);
                match std::fs::read(&path) {
                    Ok(data) if !data.is_empty() => Some(data),
                    _ => None,
                }
            }).collect()
        })
    }

    pub fn native_path(glyph: Glyph) -> Option<String> {
        let (code, mirrored) = super::font_spec(glyph)?;
        let cache = PATH_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        {
            let guard = cache.lock().ok()?;
            if let Some(cached) = guard.get(&glyph) { return cached.clone(); }
        }
        let result = (|| -> Option<String> {
            let ch = char::from_u32(code)?;
            for data in load_font_bytes().iter().filter_map(|d| d.as_ref()) {
                let face = match ttf_parser::Face::parse(data, 0) {
                    Ok(face) => face,
                    Err(_) => continue,
                };
                let gid = match face.glyph_index(ch) {
                    Some(gid) => gid,
                    None => continue,
                };
                let mut builder = Builder(Vec::new());
                let bbox = match face.outline_glyph(gid, &mut builder) {
                    Some(bbox) => bbox,
                    None => continue,
                };
                if builder.0.is_empty() { continue; }
                return Some(path_from_segments(&builder.0, bbox, face.units_per_em(), mirrored));
            }
            None
        })();
        if let Ok(mut guard) = cache.lock() {
            guard.insert(glyph, result.clone());
        }
        result
    }
}

#[cfg(windows)]
use win_font::native_path;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_extents_are_per_glyph_not_global() {
        // Transport 27px targets (in 24 units): Play 15.11x16, frame
        // 16x15.11, crop 17.78 square, camera 17.78x16.89, Save 17.78 square.
        assert!(body(Glyph::Play).contains("4.44 4 19.56 12 4.44 20"));
        assert!(body(Glyph::FramePrev).contains("20 4.44 20 19.56 9 12"));
        // Crop: opposite corners centred on 4..20 in both axes, arms
        // reaching the opposite bracket at (16, 8) and (8, 16).
        assert!(body(Glyph::Crop).contains("M8 4v12") && body(Glyph::Crop).contains("M4 8h12") && body(Glyph::Crop).contains("M16 20V8") && body(Glyph::Crop).contains("M20 16H8"));
        // Camera: centred on 4..20 x 4.45..19.54, so the 0.9 stroke
        // expansion stays inside the 24 viewBox (no x=24 edge).
        assert!(body(Glyph::Camera).contains("M4 8.45h2l2-4h8l2 4h2v11.09H4z"));
        assert!(body(Glyph::Save).contains("M4 4h12l4 4v11"));
        // Sidebar 22px targets: refresh 17.45 square, sort 17.45x13.09.
        assert!(body(Glyph::Refresh).contains("a7.9 7.9"));
        assert!(body(Glyph::SortUpDown).contains("6.71 6.31 6.71 17.69"));
    }

    #[test]
    fn font_specs_match_winui_symbols() {
        assert_eq!(font_spec(Glyph::Play), Some((0xE768, false)));
        assert_eq!(font_spec(Glyph::Pause), Some((0xE769, false)));
        // Mirrored pairs share a code point; only the left-facing roles mirror.
        assert_eq!(font_spec(Glyph::SeekBack), Some((0xE847, true)));
        assert_eq!(font_spec(Glyph::SeekFwd), Some((0xE847, false)));
        assert_eq!(font_spec(Glyph::FramePrev), Some((0xE846, true)));
        assert_eq!(font_spec(Glyph::FrameNext), Some((0xE846, false)));
        assert_eq!(font_spec(Glyph::Clock), Some((0xE823, false)));
        assert_eq!(font_spec(Glyph::Save), Some((0xE792, false)));
        assert_eq!(font_spec(Glyph::Output), Some((0xE74E, false)));
        assert_eq!(font_spec(Glyph::Settings), Some((0xE713, false)));
        assert_eq!(font_spec(Glyph::Check), Some((0xE73E, false)));
        assert_eq!(font_spec(Glyph::Video), Some((0xE714, false)));
        assert_eq!(font_spec(Glyph::Audio), Some((0xE767, false)));
        assert_eq!(font_spec(Glyph::Preview), Some((0xE890, false)));
        assert_eq!(font_spec(Glyph::Undo), Some((0xE7A7, false)));
        assert_eq!(font_spec(Glyph::Restore), Some((0xE923, false)));
        assert_eq!(font_spec(Glyph::CaretDown), Some((0xE70D, false)));
        // Logo/Person/Speaker/Appearance have no system-font glyph: SVG only.
        assert_eq!(font_spec(Glyph::Logo), None);
        assert_eq!(font_spec(Glyph::Person), None);
        assert_eq!(font_spec(Glyph::Speaker), None);
        assert_eq!(font_spec(Glyph::Appearance), None);
    }

    #[test]
    fn sizing_is_by_role_from_caller_box_size() {
        assert_eq!(role(Glyph::Play), IconRole::Transport);
        assert_eq!(role(Glyph::FolderDown), IconRole::Command);
        assert_eq!(role(Glyph::Minimize), IconRole::Window);
        assert_eq!(role(Glyph::CaretDown), IconRole::Caret);
        // Existing callers: transport box 27 → 20px em; sidebar 22 → 16px;
        // window 14 → 10px; caret 12 → ≈11.5px.
        assert!((font_em(Glyph::Play, 27.0) - 20.0).abs() < 0.01);
        assert!((font_em(Glyph::FolderDown, 22.0) - 16.0).abs() < 0.01);
        assert!((font_em(Glyph::Minimize, 14.0) - 10.0).abs() < 0.01);
        assert!((font_em(Glyph::CaretDown, 12.0) - 11.5).abs() < 0.01);
        // Larger Save box keeps its relative size: 26 → ≈18.9px em.
        assert!((font_em(Glyph::Save, 26.0) - 18.91).abs() < 0.05);
    }

    #[test]
    fn new_glyphs_have_svg_fallbacks() {
        for g in [Glyph::Settings, Glyph::Check, Glyph::Video, Glyph::Audio,
                  Glyph::Output, Glyph::Preview, Glyph::Undo, Glyph::Restore, Glyph::Appearance] {
            assert!(!body(g).is_empty(), "missing fallback for {g:?}");
            assert!(body(g).contains("COLOR"), "fallback for {g:?} must be tintable");
        }
    }

    #[cfg(windows)]
    #[test]
    fn mirroring_reflects_x_about_bbox_centre() {
        use win_font::{path_from_segments, Seg};
        let segs = [Seg::Move(100.0, 100.0), Seg::Line(200.0, 100.0), Seg::Close];
        let bbox = ttf_parser::Rect { x_min: 100, y_min: 0, x_max: 300, y_max: 200 };
        let normal = path_from_segments(&segs, bbox, 2048, false);
        let mirrored = path_from_segments(&segs, bbox, 2048, true);
        // Bbox spans 100..300, so Move(100) maps to 10.83 and Line(200)
        // (the bbox centre) to 12.00 unmirrored. Reflection about centre
        // x=12 sends 10.83 to 13.17 and leaves 12.00 unchanged.
        assert!(normal.starts_with("M10.83 12.00"), "normal: {normal}");
        assert!(normal.contains("L12.00 12.00"), "normal: {normal}");
        assert!(mirrored.starts_with("M13.17 12.00"), "mirrored: {mirrored}");
        assert!(mirrored.contains("L12.00 12.00"), "mirrored: {mirrored}");
        assert_ne!(normal, mirrored);
    }
}
