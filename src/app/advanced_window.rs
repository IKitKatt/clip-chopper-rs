//! Separate Advanced Save window: a GPUI child window whose root
//! delegates rendering to the editor (`RootView`) entity. The draft,
//! popup and encode state stay on the editor; this window only owns
//! its HWND, focus and backdrop.

use super::*;
use gpui::prelude::*;
use gpui::{AnyWindowHandle, FocusHandle, Render, Subscription, Window, WindowHandle};

#[cfg(windows)]
extern "system" {
    fn SetWindowLongPtrW(hwnnd: *mut std::ffi::c_void, index: i32, new_long: isize) -> isize;
    fn GetWindow(hwnnd: *mut std::ffi::c_void, cmd: u32) -> *mut std::ffi::c_void;
}
#[cfg(windows)]
const GWLP_HWNDPARENT: i32 = -8;
#[cfg(windows)]
const GW_OWNER: u32 = 4;

#[cfg(windows)]
fn set_window_owner(child: &mut Window, owner_hwnd: *mut std::ffi::c_void) -> bool {
    let Some(child_hwnd) = super::backdrop::hwnd_of(child) else { return false };
    // SAFETY: both HWNDs are live native handles for this process.
    // SetWindowLongPtrW returns the previous value (0 is valid), so
    // verify by reading GW_OWNER back instead of trusting the return.
    unsafe {
        let _ = SetWindowLongPtrW(child_hwnd, GWLP_HWNDPARENT, owner_hwnd as isize);
        GetWindow(child_hwnd, GW_OWNER) == owner_hwnd
    }
}
#[cfg(not(windows))]
fn set_window_owner(_child: &mut Window, _owner_hwnd: *mut std::ffi::c_void) -> bool {
    false
}

pub struct AdvancedWindow {
    root: WeakEntity<RootView>,
    focus_handle: Option<FocusHandle>,
    observe_subscription: Option<Subscription>,
    backdrop_cache: Option<(bool, bool)>,
    alt: bool,
    dark: bool,
    material: bool,
}

impl AdvancedWindow {
    pub fn new(root: WeakEntity<RootView>, alt: bool, dark: bool, material: bool) -> Self {
        Self { root, focus_handle: None, observe_subscription: None, backdrop_cache: None, alt, dark, material }
    }
}

impl Render for AdvancedWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        if self.focus_handle.is_none() {
            self.focus_handle = Some(cx.focus_handle());
            window.focus(self.focus_handle.as_ref().unwrap(), cx);
        }
        if self.backdrop_cache != Some((self.alt, self.dark)) {
            self.material = super::backdrop::apply(window, self.alt, self.dark);
            self.backdrop_cache = Some((self.alt, self.dark));
        }
        if self.observe_subscription.is_none() {
            // Re-render the child whenever the root notifies (page
            // clicks, async encoder checks, poll). Notifying this
            // window does not notify the root, so no feedback loop.
            // Retain the subscription for the child lifetime —
            // dropping it unsubscribes immediately.
            if let Some(entity) = self.root.upgrade() {
                self.observe_subscription = Some(cx.observe(&entity, move |_, _, cx| {
                    cx.notify();
                }));
            }
        }
        // Direct update, not update_in: update_in uses
        // with_window(root entity) which can fail while the child
        // window is rendering and blanks the page.
        let root = self.root.clone();
        let mut div_el = match root.update(cx, |view, root_cx| {
            view.render_advanced_window(window, root_cx)
        }) {
            Ok(el) => el,
            Err(_) => div().size_full(),
        };
        let focus_handle = self.focus_handle.clone().unwrap();
        let this_root = root.clone();
        div_el = div_el.track_focus(&focus_handle);
        div_el.interactivity().element_id = Some("advanced-window".into());
        let t_down = this_root.clone();
        div_el.interactivity().on_key_down(move |event: &KeyDownEvent, window, cx| {
            if let Some(entity) = t_down.upgrade() {
                entity.update(cx, |view, root_cx| view.handle_advanced_window_key(&event.keystroke, window, root_cx));
            }
        });
        let t_up = this_root.clone();
        div_el.interactivity().on_key_up(move |event: &KeyUpEvent, _window, cx| {
            if let Some(entity) = t_up.upgrade() {
                entity.update(cx, |view, root_cx| view.handle_key_up(&event.keystroke, root_cx));
            }
        });
        div_el
    }
}

impl RootView {
    /// The editor window's own handle, for use as an Advanced owner.
    pub fn owner_handle(&self) -> Option<AnyWindowHandle> {
        self.window_id.map(|id| WindowHandle::<RootView>::new(id).into())
    }

    /// Open (or activate) the single Advanced Save child window owned
    /// by `owner`. Creation is deferred like `open_settings`; the
    /// interval before the task resolves is guarded by
    /// `advanced_window_opening`.
    pub fn show_advanced(&mut self, owner: AnyWindowHandle, cx: &mut Context<Self>) {
        if self.advanced_window_opening {
            return;
        }
        if let Some(handle) = self.advanced_window.clone() {
            if handle.update(cx, |_, window, _| window.activate_window()).is_ok() {
                return;
            }
            self.advanced_window = None;
        }
        // Fresh draft from saved prefs unless a window is already
        // active; open_advanced_save preserves an existing draft.
        self.open_advanced_save();
        self.advanced_owner = Some(owner);
        self.advanced_window_opening = true;
        let root_weak = cx.entity().downgrade();
        let alt = self.settings_shared.lock().unwrap().appearance.use_mica_alt;
        let dark = self.applied_theme == LaunchTheme::Dark;
        let material = self.material;
        let bounds = Bounds::centered(None, size(px(680.0), px(760.0)), &*cx);
        let task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Advanced Save".into()),
                    appears_transparent: false,
                    ..Default::default()
                }),
                window_background: super::backdrop::initial_window_background(alt, material),
                is_movable: true,
                is_minimizable: true,
                ..Default::default()
            },
            move |_window, cx| cx.new(move |_| AdvancedWindow::new(root_weak, alt, dark, material)),
        );
        cx.spawn(async move |weak, cx| {
            match task.await {
                Ok(handle) => {
                    // After creation: owner/root gone, or a discard
                    // during opening, must remove the stale child
                    // instead of storing an orphan.
                    // Retrieve the owner HWND here, after task.await:
                    // the synchronous lookup fails while the editor
                    // window is borrowed and would set owner_ok=true
                    // with no HWND. Ok(None) is headless (no HWND,
                    // owner alive); Err means the owner is gone.
                    let owner_hwnd = cx.update_window(owner, |_, window, _| super::backdrop::hwnd_of(window));
                    let owner_alive = owner_hwnd.is_ok();
                    let root_alive = weak.upgrade().is_some();

                    if !owner_alive || !root_alive {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                        if let Some(entity) = weak.upgrade() {
                            entity.update(cx, |view, _cx| {
                                view.advanced_window_opening = false;
                                view.advanced_window = None;
                                view.advanced_owner = None;
                                view.dialog = None;
                            });
                        }
                        return;
                    }
                    let discard_pending = weak.upgrade().map(|entity| entity.update(cx, |view, _cx| view.advanced_close_pending)).unwrap_or(false);
                    if discard_pending {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                        if let Some(entity) = weak.upgrade() {
                            entity.update(cx, |view, _cx| {
                                view.advanced_window_opening = false;
                                view.advanced_close_pending = false;
                                view.advanced_window = None;
                                view.advanced_owner = None;
                                view.dialog = None;
                                view.popup = None;
                                view.focused_trigger = None;
                                view.adv_ui = AdvancedSaveUi::new();
                            });
                        }
                        return;
                    }
                    let owner_ok = match owner_hwnd {
                        Ok(Some(hwnd)) => handle.update(cx, |_, window, _| set_window_owner(window, hwnd)).unwrap_or(false),
                        Ok(None) => true,
                        Err(_) => false,
                    };
                    if let Some(entity) = weak.upgrade() {
                        entity.update(cx, |view, _cx| {
                            view.advanced_window_opening = false;
                            view.advanced_window = Some(handle);
                            view.advanced_owner = Some(owner);
                            view.settings_shared.lock().unwrap().advanced_handle = Some(handle);
                            if !owner_ok {
                                view.adv_ui.status = Some("Window owner could not be set.".into());
                            }
                        });
                    }
                }
                Err(_) => {
                    if let Some(entity) = weak.upgrade() {
                        entity.update(cx, |view, _cx| {
                            view.advanced_window_opening = false;
                            view.advanced_window = None;
                            view.advanced_owner = None;
                            view.dialog = None;
                            view.error_text = "Could not open Advanced Save.".into();
                            view.dialog = Some(DialogKind::Error);
                        });
                    }
                }
            }
        })
        .detach();
    }

    /// Flush a requested child-window close (Cancel/Esc/discard) and
    /// clean up stale handles / a vanished owner on the poll tick.
    pub(crate) fn poll_advanced_cleanup(&mut self, cx: &mut Context<Self>) -> bool {
        // A discard during opening is handled by the async task;
        // clearing the flag here would lose it.
        if self.advanced_close_pending && self.advanced_window_opening {
            return false;
        }
        if self.advanced_close_pending {
            if let Some(owner) = self.advanced_owner {
                let _ = owner.update(cx, |_, window, _| window.activate_window());
            }
            if let Some(handle) = self.advanced_window.take() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            self.settings_shared.lock().unwrap().advanced_handle = None;
            self.advanced_owner = None;
            self.advanced_window_opening = false;
            self.advanced_close_pending = false;
            if self.encode_progress.is_none() {
                self.discard_advanced();
            } else {
                self.dialog = None;
            }
            return true;
        }
        if self.advanced_window.is_some() && !self.advanced_window_opening {
            let stale = self
                .advanced_window
                .as_ref()
                .map(|h| h.update(cx, |_, _, _| ()).is_err())
                .unwrap_or(false);
            if stale {
                // X / native close: same path as Cancel — return
                // focus to the live owner before clearing state.
                if let Some(owner) = self.advanced_owner {
                    let _ = owner.update(cx, |_, window, _| window.activate_window());
                }
                self.advanced_window = None;
                self.advanced_owner = None;
                self.settings_shared.lock().unwrap().advanced_handle = None;
                if self.encode_progress.is_none() {
                    self.discard_advanced();
                } else {
                    self.dialog = None;
                }
                return true;
            }
            if let Some(owner) = self.advanced_owner {
                if owner.update(cx, |_, _, _| ()).is_err() {
                    self.advanced_close_pending = true;
                    return true;
                }
            }
        }
        false
    }
}
