//! The notification-area (tray) icon on Windows: it keeps Vertika reachable
//! while its window is closed to the tray, so new-chapter checks and backups
//! keep running. Left-click opens the window; right-click has a menu.
//!
//! The window is hidden and shown with Win32 calls straight from the tray's
//! event handlers, because a hidden window gets no frames to act on them.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
#[cfg(windows)]
use std::sync::atomic::Ordering;

use eframe::egui;

/// Set once normal `on_exit` shutdown has begun, so the tray quit watchdog
/// does not call `std::process::exit(0)` and cut off cleanup mid-flight.
static EXITING: AtomicBool = AtomicBool::new(false);

pub fn mark_exiting() {
    EXITING.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// What the tray and the app share.
#[derive(Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct TrayState {
    /// The window is hidden in the tray.
    pub hidden: AtomicBool,
    /// "Quit" was chosen: closing must not go to the tray.
    pub quitting: AtomicBool,
    /// The tray menu's "Close to tray" was clicked (the app reads the tick).
    pub toggled: AtomicBool,
}

#[cfg(windows)]
pub use imp::Tray;

#[cfg(windows)]
mod imp {
    use super::*;
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow};

    pub struct Tray {
        _icon: TrayIcon,
        close_item: CheckMenuItem,
        hwnd: isize,
        pub state: Arc<TrayState>,
    }

    fn show(hwnd: isize, state: &TrayState, ctx: &egui::Context) {
        let hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
        unsafe {
            ShowWindow(hwnd, if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW });
            SetForegroundWindow(hwnd);
        }
        state.hidden.store(false, Ordering::Relaxed);
        ctx.request_repaint();
    }

    impl Tray {
        /// Puts the icon in the tray. `check_now` starts a check for new
        /// chapters.
        pub fn new(
            ctx: &egui::Context,
            hwnd: isize,
            close_to_tray: bool,
            check_now: impl Fn() + Send + Sync + 'static,
        ) -> Option<Self> {
            let state = Arc::new(TrayState::default());
            let open = MenuItem::new("Open Vertika", true, None);
            let check = MenuItem::new("Check for new chapters", true, None);
            let close_item = CheckMenuItem::new("Close to tray", true, close_to_tray, None);
            let quit = MenuItem::new("Quit Vertika", true, None);
            let menu = Menu::new();
            menu.append_items(&[&open, &check, &PredefinedMenuItem::separator(), &close_item, &PredefinedMenuItem::separator(), &quit])
                .ok()?;
            let img = image::load_from_memory(include_bytes!("../assets/vertika-256.png")).ok()?.resize(32, 32, image::imageops::FilterType::Lanczos3).into_rgba8();
            let (w, h) = img.dimensions();
            let icon = TrayIconBuilder::new()
                .with_tooltip("Vertika")
                .with_icon(Icon::from_rgba(img.into_raw(), w, h).ok()?)
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .build()
                .ok()?;

            let (ids, toggle_id) = ((open.id().clone(), check.id().clone(), quit.id().clone()), close_item.id().clone());
            {
                let (state, ctx) = (state.clone(), ctx.clone());
                MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
                    let (open, check, quit) = &ids;
                    if e.id == *open {
                        show(hwnd, &state, &ctx);
                    } else if e.id == *check {
                        check_now();
                    } else if e.id == toggle_id {
                        state.toggled.store(true, Ordering::Relaxed);
                        ctx.request_repaint();
                    } else if e.id == *quit {
                        if state.quitting.swap(true, Ordering::Relaxed) {
                            return;
                        }
                        // Close through eframe even when hidden in the tray: a
                        // hidden window still runs its logic pass, which honours
                        // the close, so `save`, `on_exit` and the tray icon's
                        // `Drop` all run and no write is cut off midway.
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        ctx.request_repaint();
                        if state.hidden.load(Ordering::Relaxed) {
                            // Last resort if the event loop never gets to it.
                            let ctx = ctx.clone();
                            let _ = std::thread::Builder::new().name("quit watchdog".into()).spawn(move || {
                                for _ in 0..40 {
                                    if EXITING.load(Ordering::SeqCst) {
                                        return;
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(250));
                                    ctx.request_repaint();
                                }
                                if EXITING.load(Ordering::SeqCst) {
                                    return;
                                }
                                crate::updates::install_staged_on_quit();
                                std::process::exit(0);
                            });
                        }
                    }
                }));
            }
            {
                let (state, ctx) = (state.clone(), ctx.clone());
                TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        show(hwnd, &state, &ctx);
                    }
                }));
            }
            Some(Self { _icon: icon, close_item, hwnd, state })
        }

        /// Hides the window into the tray.
        pub fn hide_window(&self) {
            self.state.hidden.store(true, Ordering::Relaxed);
            unsafe {
                ShowWindow(self.hwnd as windows_sys::Win32::Foundation::HWND, SW_HIDE);
            }
        }

        /// Keeps the menu's tick and the setting the same: a click in the
        /// menu changes the setting, a change in Settings changes the tick.
        pub fn sync_close_to_tray(&self, setting: &mut bool) {
            if self.state.toggled.swap(false, Ordering::Relaxed) {
                *setting = self.close_item.is_checked();
            } else if self.close_item.is_checked() != *setting {
                self.close_item.set_checked(*setting);
            }
        }
    }
}

/// No tray outside Windows.
#[cfg(not(windows))]
pub struct Tray {
    pub state: Arc<TrayState>,
}

#[cfg(not(windows))]
impl Tray {
    pub fn new(_: &egui::Context, _: isize, _: bool, _: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        None
    }
    pub fn hide_window(&self) {}
    pub fn sync_close_to_tray(&self, _: &mut bool) {}
}
