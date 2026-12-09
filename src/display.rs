//! The display the window is on, from Windows: its real refresh rate (the
//! frame pacer only measures how often frames arrive), whether Windows
//! counts the window as the one in front, and a nudge that makes it look
//! at the window again (what switching away and back does).

/// The refresh rate (Hz) of the monitor showing the window.
#[cfg(windows)]
pub fn refresh_hz(hwnd: isize) -> Option<f64> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO,
        MONITORINFOEXW, MonitorFromWindow,
    };
    if hwnd == 0 {
        return None;
    }
    unsafe {
        let monitor = MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) == 0 {
            return None;
        }
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
            return None;
        }
        // 0 and 1 mean "the hardware's default".
        (mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency as f64)
    }
}

#[cfg(not(windows))]
pub fn refresh_hz(_hwnd: isize) -> Option<f64> {
    None
}

/// Whether Windows counts the window as the one in front.
#[cfg(windows)]
pub fn in_front(hwnd: isize) -> Option<bool> {
    (hwnd != 0).then(|| unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize == hwnd })
}

#[cfg(not(windows))]
pub fn in_front(_hwnd: isize) -> Option<bool> {
    None
}

/// Makes Windows look at the window afresh: its frame is recalculated
/// (which has the compositor reconsider how it presents the window) and
/// it's brought to the front again.
#[cfg(windows)]
pub fn nudge(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PostMessageW, SetForegroundWindow, WM_ACTIVATE, WM_NCACTIVATE,
    };
    if hwnd == 0 {
        return;
    }
    unsafe {
        SetForegroundWindow(hwnd as _);
        PostMessageW(hwnd as _, WM_NCACTIVATE, 1, 0);
        PostMessageW(hwnd as _, WM_ACTIVATE, 1, 0);
    }
}

#[cfg(not(windows))]
pub fn nudge(_hwnd: isize) {}

/// Adds `WS_MINIMIZEBOX` and `WS_SYSMENU` to the window's style so that
/// clicking its taskbar icon smoothly minimizes and restores the borderless
/// window instead of flickering and bouncing back and forth.
#[cfg(windows)]
pub fn fix_taskbar_minimize(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowLongW, SetWindowPos, GWL_STYLE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU,
    };
    if hwnd == 0 {
        return;
    }
    unsafe {
        let style = GetWindowLongW(hwnd as _, GWL_STYLE) as u32;
        let needed = WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU;
        if (style & needed) != needed {
            SetWindowLongW(hwnd as _, GWL_STYLE, (style | needed) as i32);
            SetWindowPos(
                hwnd as _,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

#[cfg(not(windows))]
pub fn fix_taskbar_minimize(_hwnd: isize) {}

/// Whether the native window is iconic (minimized).
#[cfg(windows)]
pub fn is_iconic(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(hwnd as _) != 0 }
}

#[cfg(not(windows))]
pub fn is_iconic(_hwnd: isize) -> bool {
    false
}


