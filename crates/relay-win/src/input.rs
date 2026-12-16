//! Real mouse and keyboard through SendInput. Coordinates are physical pixels
//! (the process is per-monitor DPI aware, see `init`).

use anyhow::{bail, Result};
use relay_core::plan::Button;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

fn send(inputs: &[INPUT]) -> Result<()> {
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if n as usize != inputs.len() {
        bail!("Windows blocked the input (is an admin window in front?)");
    }
    Ok(())
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn key(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// Screen pixel to the 0..65535 range SendInput uses across all monitors.
fn absolute(x: i32, y: i32) -> (i32, i32) {
    unsafe {
        let (vx, vy) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let (vw, vh) = (GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2), GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2));
        (((x - vx) as i64 * 65535 / (vw - 1) as i64) as i32, ((y - vy) as i64 * 65535 / (vh - 1) as i64) as i32)
    }
}

pub fn move_to(x: i32, y: i32) -> Result<()> {
    let (ax, ay) = absolute(x, y);
    send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, ax, ay, 0)])
}

pub fn click(x: i32, y: i32, button: Button, count: u8) -> Result<()> {
    move_to(x, y)?;
    let (down, up) = match button {
        Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    };
    let mut v = Vec::new();
    for _ in 0..count.max(1) {
        v.push(mouse(down, 0, 0, 0));
        v.push(mouse(up, 0, 0, 0));
    }
    send(&v)
}

/// Wheel scroll; `dy > 0` scrolls down. 120 units = one notch = about 100 px.
pub fn scroll(at: Option<(i32, i32)>, dy: i32) -> Result<()> {
    if let Some((x, y)) = at {
        move_to(x, y)?;
    }
    let notches = (dy.abs() / 100).clamp(1, 50);
    let delta = if dy > 0 { -120 } else { 120 };
    let v: Vec<INPUT> = (0..notches).map(|_| mouse(MOUSEEVENTF_WHEEL, 0, 0, delta)).collect();
    send(&v)
}

/// Type text as Unicode, so any language and symbol works regardless of keyboard layout.
pub fn type_text(text: &str) -> Result<()> {
    let mut v = Vec::new();
    for ch in text.chars() {
        match ch {
            '\n' => {
                v.push(key(VK_RETURN, 0, KEYBD_EVENT_FLAGS(0)));
                v.push(key(VK_RETURN, 0, KEYEVENTF_KEYUP));
            }
            '\t' => {
                v.push(key(VK_TAB, 0, KEYBD_EVENT_FLAGS(0)));
                v.push(key(VK_TAB, 0, KEYEVENTF_KEYUP));
            }
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    v.push(key(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE));
                    v.push(key(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                }
            }
        }
    }
    // Long text in chunks, so apps keep up.
    for chunk in v.chunks(200) {
        send(chunk)?;
    }
    Ok(())
}

/// Press a chord like `ctrl+shift+t`: modifiers down, key tap, modifiers up.
pub fn chord(keys: &[String]) -> Result<()> {
    let vks: Vec<(VIRTUAL_KEY, bool)> = keys.iter().map(|k| vk(k)).collect::<Result<_>>()?;
    let mut v = Vec::new();
    for (k, ext) in &vks {
        v.push(key(*k, 0, if *ext { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) }));
    }
    for (k, ext) in vks.iter().rev() {
        let f = if *ext { KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP } else { KEYEVENTF_KEYUP };
        v.push(key(*k, 0, f));
    }
    send(&v)
}

/// Key name to virtual key, and whether it is an extended key.
pub fn vk(name: &str) -> Result<(VIRTUAL_KEY, bool)> {
    let n = name.trim().to_lowercase();
    let k = match n.as_str() {
        "ctrl" | "control" | "cmd" => VK_CONTROL,
        "shift" => VK_SHIFT,
        "alt" | "option" => VK_MENU,
        "win" | "windows" | "super" | "meta" => return Ok((VK_LWIN, true)),
        "enter" | "return" => VK_RETURN,
        "tab" => VK_TAB,
        "esc" | "escape" => VK_ESCAPE,
        "backspace" => VK_BACK,
        "space" | "spacebar" => VK_SPACE,
        "capslock" => VK_CAPITAL,
        "menu" | "apps" | "contextmenu" => return Ok((VK_APPS, true)),
        "printscreen" | "prtsc" => VK_SNAPSHOT,
        "delete" | "del" => return Ok((VK_DELETE, true)),
        "insert" | "ins" => return Ok((VK_INSERT, true)),
        "home" => return Ok((VK_HOME, true)),
        "end" => return Ok((VK_END, true)),
        "pageup" | "pgup" => return Ok((VK_PRIOR, true)),
        "pagedown" | "pgdn" => return Ok((VK_NEXT, true)),
        "up" => return Ok((VK_UP, true)),
        "down" => return Ok((VK_DOWN, true)),
        "left" => return Ok((VK_LEFT, true)),
        "right" => return Ok((VK_RIGHT, true)),
        "," | "comma" => VK_OEM_COMMA,
        "." | "period" => VK_OEM_PERIOD,
        "-" | "minus" => VK_OEM_MINUS,
        "=" | "plus" | "equals" => VK_OEM_PLUS,
        "/" | "slash" => VK_OEM_2,
        ";" | "semicolon" => VK_OEM_1,
        "'" | "quote" => VK_OEM_7,
        "[" => VK_OEM_4,
        "]" => VK_OEM_6,
        "\\" | "backslash" => VK_OEM_5,
        "`" | "backtick" => VK_OEM_3,
        "volumeup" => VK_VOLUME_UP,
        "volumedown" => VK_VOLUME_DOWN,
        "mute" => VK_VOLUME_MUTE,
        "playpause" => VK_MEDIA_PLAY_PAUSE,
        s if s.len() > 1 && s.starts_with('f') && s[1..].parse::<u16>().is_ok_and(|n| (1..=24).contains(&n)) => {
            VIRTUAL_KEY(VK_F1.0 + s[1..].parse::<u16>().unwrap() - 1)
        }
        s if s.chars().count() == 1 && s.chars().next().unwrap().is_ascii_alphanumeric() => {
            VIRTUAL_KEY(s.to_ascii_uppercase().as_bytes()[0] as u16)
        }
        other => bail!("unknown key {other:?}"),
    };
    Ok((k, false))
}
