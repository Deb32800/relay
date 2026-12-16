//! Top-level window helpers. HWNDs travel as `isize` so they can cross threads.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, IsIconic, IsWindow,
    IsWindowVisible, SetForegroundWindow, ShowWindow, GWL_EXSTYLE, GW_HWNDNEXT, SW_RESTORE, WS_EX_TOOLWINDOW,
};

pub fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

pub fn foreground() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

pub fn alive(h: isize) -> bool {
    unsafe { IsWindow(hwnd(h)).as_bool() }
}

fn is_app_window(h: HWND) -> bool {
    unsafe {
        IsWindowVisible(h).as_bool()
            && GetWindowTextLengthW(h) > 0
            && (GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) == 0
            && {
                let mut r = RECT::default();
                GetWindowRect(h, &mut r).is_ok() && r.right - r.left > 50 && r.bottom - r.top > 50
            }
    }
}

/// The foreground window, or the next app window behind it when the
/// foreground is `exclude` (the terminal Relay was started from).
pub fn front_except(exclude: isize) -> isize {
    unsafe {
        let mut h = GetForegroundWindow();
        let mut guard = 0;
        while !h.0.is_null() && guard < 200 {
            if h.0 as isize != exclude && is_app_window(h) {
                return h.0 as isize;
            }
            h = GetWindow(h, GW_HWNDNEXT).unwrap_or_default();
            guard += 1;
        }
        GetForegroundWindow().0 as isize
    }
}

/// Bring a window to the front. Windows only lets the foreground process do
/// this, so tap Alt first, which lifts that lock for the next call.
pub fn bring_to_front(h: isize) {
    unsafe {
        let w = hwnd(h);
        if IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_RESTORE);
        }
        if GetForegroundWindow() != w {
            keybd_event(VK_MENU.0 as u8, 0, Default::default(), 0);
            keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_KEYUP, 0);
            let _ = SetForegroundWindow(w);
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    }
}
