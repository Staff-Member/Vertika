//! One Vertika at a time (Windows). A second launch hands its file, if it
//! has one, to the running Vertika, which comes to the front (out of the
//! tray too), and then exits.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui;

use crate::tray::TrayState;

/// A file a later launch asked the running Vertika to open.
pub type Handoff = Arc<Mutex<Option<PathBuf>>>;

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ASFW_ANY, AllowSetForegroundWindow, IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindowAsync,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    const MUTEX: &str = "Local\\Vertika-single-instance";
    const EVENT: &str = "Local\\Vertika-show";

    fn handoff_file() -> PathBuf {
        std::env::temp_dir().join("vertika-open.txt")
    }

    /// The mutex and wake-up event this (first) Vertika owns; both are closed
    /// when dropped (e.g. before handing off to a staged installer at startup).
    pub struct Instance {
        mutex: HANDLE,
        event: HANDLE,
    }

    impl Drop for Instance {
        fn drop(&mut self) {
            unsafe {
                if !self.event.is_null() {
                    CloseHandle(self.event);
                }
                if !self.mutex.is_null() {
                    CloseHandle(self.mutex);
                }
            }
        }
    }

    // SAFETY: the handles are only waited on / closed by the owning thread.
    unsafe impl Send for Instance {}

    /// `Some` for the first Vertika. For a later one, `None` after passing
    /// `path` along and waking the first.
    pub fn claim(path: Option<&std::path::Path>) -> Option<Instance> {
        // SAFETY: plain Win32 calls with valid null-terminated names.
        unsafe {
            let mutex = CreateMutexW(std::ptr::null(), 0, wide(MUTEX).as_ptr());
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            if mutex.is_null() || !exists {
                let event = CreateEventW(std::ptr::null(), 0, 0, wide(EVENT).as_ptr());
                return Some(Instance { mutex, event });
            }
            CloseHandle(mutex);
            let file = handoff_file();
            if let Some(p) = path {
                let _ = std::fs::write(&file, p.to_string_lossy().as_bytes());
            } else {
                let _ = std::fs::remove_file(&file);
            }
            // Retry briefly in case the first instance just took the mutex and
            // hasn't created the wake event yet.
            let mut event = std::ptr::null_mut();
            for _ in 0..10 {
                event = OpenEventW(EVENT_MODIFY_STATE, 0, wide(EVENT).as_ptr());
                if !event.is_null() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if !event.is_null() {
                // Lets the first Vertika take the foreground from this one.
                AllowSetForegroundWindow(ASFW_ANY);
                SetEvent(event);
                CloseHandle(event);
            }
            None
        }
    }

    impl Instance {
        /// Waits for later launches: each brings the window `hwnd` to the
        /// front and leaves its file in the returned handoff.
        pub fn listen(self, ctx: &egui::Context, hwnd: isize, tray: Option<Arc<TrayState>>) -> Handoff {
            let handoff = Handoff::default();
            if self.event.is_null() {
                return handoff;
            }
            let (out, ctx) = (handoff.clone(), ctx.clone());
            let _ = std::thread::Builder::new().name("single-instance".into()).spawn(move || {
                let me = self;
                loop {
                    // SAFETY: a valid event handle kept alive by `me`.
                    if unsafe { WaitForSingleObject(me.event, INFINITE) } != 0 {
                        return;
                    }
                    let file = handoff_file();
                    if let Ok(text) = std::fs::read_to_string(&file) {
                        let _ = std::fs::remove_file(&file);
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            *out.lock().unwrap() = Some(PathBuf::from(trimmed));
                        }
                    }
                    if let Some(t) = &tray {
                        t.hidden.store(false, Ordering::Relaxed);
                    }
                    let h = hwnd as windows_sys::Win32::Foundation::HWND;
                    // SAFETY: `hwnd` is Vertika's own window; ShowWindowAsync
                    // avoids deadlocking if the GUI thread is in a modal dialog.
                    unsafe {
                        ShowWindowAsync(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
                        SetForegroundWindow(h);
                    }
                    ctx.request_repaint();
                }
            });
            handoff
        }
    }
}

#[cfg(windows)]
pub use imp::{Instance, claim};

/// Any number of Vertikas may run outside Windows.
#[cfg(not(windows))]
pub struct Instance;

#[cfg(not(windows))]
pub fn claim(_: Option<&std::path::Path>) -> Option<Instance> {
    Some(Instance)
}

#[cfg(not(windows))]
impl Instance {
    pub fn listen(self, _: &egui::Context, _: isize, _: Option<Arc<TrayState>>) -> Handoff {
        Handoff::default()
    }
}
