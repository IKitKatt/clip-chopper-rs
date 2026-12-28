#![allow(dead_code)]
#![recursion_limit = "256"]
// Windows GUI subsystem: no console window on launch (double-click starts the
// app silently, like the original WinUI 3 application).
#![cfg_attr(windows, windows_subsystem = "windows")]
//! Clip Chopper — Rust + GPUI port of the WinUI 3 application.
//!
//! Launch options mirror the C# `Program.ParseLaunchOptions`:
//!   --theme <light|dark>   window theme
//!   --open <path>          open a media file on startup
//!   --expose-range         expose the fragment range for automation

mod app;
#[path = "app/settings/about.rs"]
mod about;
mod config;
mod domain;
mod encoder;
mod icons;
mod media;
mod player;
mod updates;

use std::path::PathBuf;
use std::time::Duration;

use gpui::*;
use gpui_platform::application;

use app::RootView;
use domain::{parse_launch_options, LaunchOptions, LaunchTheme};

/// Translate a Windows ABGR DWORD (low byte = red) to 0xRRGGBB.
fn abgr_to_rgb(v: u32) -> u32 {
    let r = v & 0xFF;
    let g = (v >> 8) & 0xFF;
    let b = (v >> 16) & 0xFF;
    (r << 16) | (g << 8) | b
}

/// Follow the system theme (Personalize `AppsUseLightTheme`) and accent
/// color (`HKCU\...\DWM\AccentColor`, stored ABGR). Reads happen once
/// at startup; no console window is shown. On any read error both stay
/// `None` — no fixed purple fallback.
fn system_theme_accent() -> (Option<LaunchTheme>, Option<u32>) {
    #[cfg(windows)]
    {
        let theme = app::backdrop::reg_dword(
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "AppsUseLightTheme",
        ).map(|v| if v == 1 { LaunchTheme::Light } else { LaunchTheme::Dark });
        let accent = app::backdrop::reg_dword(r"HKCU\Software\Microsoft\Windows\DWM", "AccentColor")
            .map(abgr_to_rgb);
        (theme, accent)
    }
    #[cfg(not(windows))]
    {
        (None, None)
    }
}

/// The Windows GUI subsystem has no console, so a panic would close the app
/// silently. Log panics to <state dir>/panic.log instead of vanishing.
fn install_panic_log() {
    std::panic::set_hook(Box::new(|info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic payload".to_string()
        };
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "?".to_string());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = crate::config::state_path().with_file_name("panic.log");
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "[{stamp}] {msg} ({loc})");
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::abgr_to_rgb;

    #[test]
    fn parity_2_accent_abgr_to_rgb() {
        // ABGR storage of RGB 0x1278ab: red in the low byte.
        assert_eq!(abgr_to_rgb(0x00ab_7812), 0x1278ab);
        assert_eq!(abgr_to_rgb(0x00ff_0000), 0x0000ff);
        assert_eq!(abgr_to_rgb(0), 0);
    }
}

fn main() {
    install_panic_log();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut launch: LaunchOptions = parse_launch_options(&args);
    let (sys_theme, sys_accent) = system_theme_accent();
    // Keep the CLI --theme separate: system detection is only the
    // default for Appearance=System, never an override of a saved/CLI choice.
    launch.system_theme = sys_theme;
    launch.system_accent = sys_accent;
    launch.system_material = app::backdrop::transparency_enabled();

    if let Some(path) = launch.screenshot.clone() {
        screenshot_mode(launch, path);
        return;
    }

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // Custom titlebar (Drag areas + own Min/Max/Close) needs
                // appears_transparent:true; initial Mica background avoids
                // an Opaque flash before the first render apply_backdrop.
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("ClipChopper — Preview".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_background: app::initial_window_background(launch.system_material),
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            move |window, cx| {
                let root = cx.new(|_| RootView::new(launch.clone()));
                // Native close goes through the same handler as the custom
                // close button: while an encode runs, veto the platform
                // close and open the explicit Finish/Cancel/Stay modal —
                // cancellation happens only on an explicit Cancel decision;
                // removal is then deferred until the result confirms
                // completion or cancellation.
                // Normal root close (native or custom) closes Settings too;
                // registered on the first poll tick (root.update during
                // open_window would panic on the App borrow).
                let root_id = window.window_handle().window_id();
                let weak = root.downgrade();
                window.on_window_should_close(cx, move |_, app_cx| {
                    weak.update(app_cx, |view, _cx| view.request_close()).unwrap_or(true)
                });

                // Periodic UI polling: mirror player state and drain async
                // channels (file pickers, probe, encode job).
                let weak = root.downgrade();
                cx.spawn(async move |cx| {
                    let mut observer_registered = false;
                    loop {
                        if !observer_registered {
                            observer_registered = true;
                            if let Some(entity) = weak.upgrade() {
                                let _ = entity.update(cx, |view, cx| view.register_root_close_observer(root_id, cx));
                            }
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(25))
                            .await;
                        let Some(entity) = weak.upgrade() else {
                            break;
                        };
                        // Contain transient RefCell collisions (poll tick racing
                        // an in-flight input dispatch): skip this tick, keep looping.
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            entity.update(cx, |view, cx| view.poll(cx));
                        }));
                    }
                })
                .detach();

                // C# --open <path>: deferred through RootView.pending_open,
                // drained by the poll loop. Calling root.update here panics
                // ("RefCell already borrowed") because cx.open_window still
                // holds the App borrow while running this closure.
                let _ = &launch.open_file;

                root
            },
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}

/// Dev aid: render the UI headlessly (wgpu headless renderer) and save a PNG.
fn screenshot_mode(launch: LaunchOptions, out: PathBuf) {
    use std::sync::Arc;

    let text_system: Arc<dyn gpui::PlatformTextSystem> =
        Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("fallback"));
    let mut hcx = gpui::HeadlessAppContext::with_platform(
        text_system,
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let open_first = launch.open_file.clone();
    let handle = hcx
        .open_window(size(px(1280.0), px(800.0)), move |_, cx| {
            cx.new(|_| RootView::new(launch.clone()))
        })
        .expect("open headless window");
    hcx.run_until_parked();

    if let Some(path) = open_first {
        hcx.update(|app| {
            let root = handle.entity(app).expect("root entity");
            root.update(app, |view, _cx| view.open_file(PathBuf::from(path.clone())));
        });
        // Let the probe thread finish and drain it; then let the player produce frames.
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(400));
            hcx.update(|app| {
                let root = handle.entity(app).expect("root entity");
                root.update(app, |view, cx| view.poll(cx));
            });
            hcx.run_until_parked();
        }
    }

    let img = hcx
        .capture_screenshot(handle.into())
        .expect("capture headless screenshot");
    img.save(&out).expect("save screenshot");
    eprintln!("saved screenshot to {}", out.display());
}