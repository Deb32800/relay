//! Teach mode: watch the user do a task once, save it as a skill.
//!
//! Clicks become `invoke "Name" role` (or a pixel click when the control has
//! no name), typing becomes `set "Field" "text"` read back from the field
//! itself, shortcuts become `press`, and window changes become `expect
//! window` checks. Press Esc twice to finish.

use crate::uia::Uia;
use anyhow::Result;
use relay_core::plan::{Action, Button, Target};
use relay_core::skill::{Skill, Step};
use relay_core::{Element, Expectation};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Debug)]
enum Raw {
    Click { x: i32, y: i32, right: bool },
    Key { vk: u16 },
}

static SINK: Mutex<Option<mpsc::UnboundedSender<Raw>>> = Mutex::new(None);

fn push(r: Raw) {
    if let Some(tx) = SINK.lock().unwrap().as_ref() {
        let _ = tx.send(r);
    }
}

unsafe extern "system" fn mouse_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let m = &*(l.0 as *const MSLLHOOKSTRUCT);
        let injected = m.flags & LLMHF_INJECTED != 0;
        match w.0 as u32 {
            WM_LBUTTONDOWN if !injected => push(Raw::Click { x: m.pt.x, y: m.pt.y, right: false }),
            WM_RBUTTONDOWN if !injected => push(Raw::Click { x: m.pt.x, y: m.pt.y, right: true }),
            _ => {}
        }
    }
    CallNextHookEx(None, code, w, l)
}

unsafe extern "system" fn key_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 && matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
        let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
        if k.flags.0 & LLKHF_INJECTED.0 == 0 {
            push(Raw::Key { vk: k.vkCode as u16 });
        }
    }
    CallNextHookEx(None, code, w, l)
}

fn hooks_thread() {
    std::thread::spawn(|| unsafe {
        let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0);
        let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), None, 0);
        let mut msg = MSG::default();
        while SINK.lock().unwrap().is_some() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Ok(m) = m {
            let _ = UnhookWindowsHookEx(m);
        }
        if let Ok(k) = k {
            let _ = UnhookWindowsHookEx(k);
        }
    });
}

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 }
}

fn key_name(vk: u16) -> Option<String> {
    let k = VIRTUAL_KEY(vk);
    Some(
        match k {
            VK_RETURN => "enter",
            VK_TAB => "tab",
            VK_ESCAPE => "esc",
            VK_DELETE => "delete",
            VK_UP => "up",
            VK_DOWN => "down",
            VK_LEFT => "left",
            VK_RIGHT => "right",
            VK_HOME => "home",
            VK_END => "end",
            VK_PRIOR => "pageup",
            VK_NEXT => "pagedown",
            VK_SPACE => "space",
            VK_BACK => "backspace",
            _ if (VK_F1.0..=VK_F24.0).contains(&vk) => return Some(format!("f{}", vk - VK_F1.0 + 1)),
            _ if (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk) => {
                return Some(((vk as u8) as char).to_ascii_lowercase().to_string())
            }
            _ => return None,
        }
        .into(),
    )
}

fn is_modifier(vk: u16) -> bool {
    matches!(
        VIRTUAL_KEY(vk),
        VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
    )
}

fn title() -> String {
    let w = crate::window::foreground();
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(crate::window::hwnd(w), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// The field being typed into, and its latest text.
struct Typing {
    field: Element,
}

/// Record until Esc is pressed twice. Calls `on_step` with each new line so the UI can show progress.
pub async fn record(name: &str, description: &str, mut on_step: impl FnMut(&str)) -> Result<Skill> {
    let uia = Uia::start()?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    *SINK.lock().unwrap() = Some(tx);
    hooks_thread();

    let mut steps: Vec<Step> = Vec::new();
    let mut typing: Option<Typing> = None;
    let mut last_title = title();
    let mut last_esc = Instant::now() - Duration::from_secs(5);

    let mut add = |steps: &mut Vec<Step>, action: Action| {
        on_step(&relay_core::skill::render_action(&action));
        steps.push(Step { action, expect: vec![] });
    };

    loop {
        let ev = tokio::time::timeout(Duration::from_millis(120), rx.recv()).await;

        // A new window title after the previous step becomes its check.
        let t = title();
        if t != last_title && !t.is_empty() {
            if let Some(s) = steps.last_mut() {
                s.expect.retain(|e| !matches!(e, Expectation::Window { .. }));
                s.expect.push(Expectation::Window { contains: t.clone() });
            }
            last_title = t;
        }

        let ev = match ev {
            Ok(Some(e)) => e,
            Ok(None) => break,
            Err(_) => continue, // idle
        };

        match ev {
            Raw::Key { vk } if VIRTUAL_KEY(vk) == VK_ESCAPE => {
                if last_esc.elapsed() < Duration::from_millis(600) {
                    break;
                }
                last_esc = Instant::now();
            }
            Raw::Key { vk } if is_modifier(vk) => {}
            Raw::Key { vk } => {
                let chord = down(VK_CONTROL) || down(VK_MENU) || down(VK_LWIN) || down(VK_RWIN);
                let name = key_name(vk);
                // Letters, digits, punctuation, space and backspace are typing.
                let text = !chord && name.as_deref().is_none_or(|k| k.len() == 1 || k == "space" || k == "backspace");
                if text {
                    if typing.is_none() {
                        if let Ok(f) = uia.focused().await {
                            typing = Some(Typing { field: f });
                        }
                    }
                    continue;
                }
                let Some(k) = name else { continue };
                if let Some(t) = typing.take() {
                    save_typing(&uia, t, &mut steps, &mut add).await;
                }
                let mut keys = Vec::new();
                for (vkm, n) in [(VK_CONTROL, "ctrl"), (VK_MENU, "alt"), (VK_SHIFT, "shift"), (VK_LWIN, "win")] {
                    if down(vkm) {
                        keys.push(n.to_string());
                    }
                }
                keys.push(k);
                add(&mut steps, Action::Press { keys });
            }
            Raw::Click { x, y, right } => {
                if let Some(t) = typing.take() {
                    save_typing(&uia, t, &mut steps, &mut add).await;
                }
                let el = uia.element_at(x, y).await.ok();
                let action = match el {
                    Some(e) if !e.name.is_empty() && !right && pressable(&e.role) => {
                        Action::Invoke { target: Target::Name { name: e.name, role: Some(e.role) } }
                    }
                    Some(e) if !e.name.is_empty() && e.role == "edit" => {
                        Action::Focus { target: Target::Name { name: e.name, role: Some(e.role) } }
                    }
                    _ => Action::Click {
                        target: Target::Point { x, y },
                        button: if right { Button::Right } else { Button::Left },
                        count: 1,
                    },
                };
                add(&mut steps, action);
            }
        }
    }
    if let Some(t) = typing.take() {
        save_typing(&uia, t, &mut steps, &mut add).await;
    }
    *SINK.lock().unwrap() = None;
    Ok(Skill { name: name.into(), description: description.into(), params: vec![], steps })
}

fn pressable(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "menuitem"
            | "tabitem"
            | "checkbox"
            | "radio"
            | "listitem"
            | "treeitem"
            | "splitbutton"
            | "dataitem"
    )
}

async fn save_typing(uia: &Uia, t: Typing, steps: &mut Vec<Step>, add: &mut impl FnMut(&mut Vec<Step>, Action)) {
    let target = Target::Name { name: t.field.name.clone(), role: Some(t.field.role.clone()) };
    if t.field.secret {
        add(
            steps,
            Action::Ask { text: format!("Please type your password into \"{}\", then answer done.", t.field.name) },
        );
        return;
    }
    // Read the field's final text, so typos and corrections do not matter.
    let value = match uia.focused().await {
        Ok(f) if f.name == t.field.name => f.value,
        _ => t.field.value,
    };
    if value.is_empty() || t.field.name.is_empty() {
        return;
    }
    // The click that focused the field is redundant before a set.
    if matches!(steps.last(), Some(Step { action: Action::Focus { target: tt }, .. }) if *tt == target) {
        steps.pop();
    }
    add(steps, Action::Set { target, text: value });
}
