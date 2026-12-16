//! Relay on Windows.
//!
//! - [`uia`]: UI Automation on a dedicated COM thread: snapshots, and actions
//!   that need no mouse or keyboard (invoke, set value, focus, scroll), so
//!   tasks can run while you keep working.
//! - [`input`]: real mouse and keyboard through SendInput.
//! - [`capture`]: window screenshots, including windows that are not in front.
//! - [`launch`]: open apps by name, URLs and files directly.
//! - [`teach`]: watch the user do a task once and save it as a skill.
#![cfg(windows)]

pub mod capture;
pub mod input;
pub mod launch;
pub mod teach;
pub mod uia;
mod window;

use anyhow::Result;
use async_trait::async_trait;
use relay_agent::{Desktop, Op, Shot};
use relay_core::Snapshot;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;

pub use window::{foreground, front_except};

/// Call once at startup: makes UI Automation rects, screenshots and mouse
/// coordinates agree on every monitor.
pub fn init() {
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// One task's view of the PC.
pub struct WinDesktop {
    uia: uia::Uia,
    /// The window this task works in; 0 = whatever is in front.
    bound: AtomicIsize,
    /// A window never to act on (the terminal Relay was started from).
    exclude: isize,
}

impl WinDesktop {
    pub fn new(exclude: isize) -> Result<Self> {
        Ok(Self { uia: uia::Uia::start()?, bound: AtomicIsize::new(0), exclude })
    }

    fn target(&self) -> isize {
        let b = self.bound.load(Ordering::Relaxed);
        if b != 0 && window::alive(b) {
            return b;
        }
        window::front_except(self.exclude)
    }
}

#[async_trait]
impl Desktop for WinDesktop {
    async fn snapshot(&self) -> Result<Snapshot> {
        self.uia.snapshot(self.target()).await
    }

    async fn screenshot(&self) -> Result<Option<Shot>> {
        let hwnd = self.target();
        Ok(tokio::task::spawn_blocking(move || capture::window(hwnd)).await??.into())
    }

    async fn perform(&self, op: &Op) -> Result<Option<String>> {
        match op {
            Op::Invoke { el } => self.uia.invoke(el.clone()).await.map(|_| None),
            Op::Set { el, text } => self.uia.set(el.clone(), text.clone()).await.map(|_| None),
            Op::Focus { el } => self.uia.focus(el.clone()).await.map(|_| None),
            Op::Scroll { el: Some(el), dy, .. } => self.uia.scroll(el.clone(), *dy).await.map(|_| None),
            Op::Scroll { el: None, at, dy } => input::scroll(*at, *dy).map(|_| None),
            Op::Click { x, y, button, count } => input::click(*x, *y, *button, *count).map(|_| None),
            Op::Type { text } => input::type_text(text).map(|_| None),
            Op::Keys { keys } => input::chord(keys).map(|_| None),
            Op::Open { what } => launch::open(what).await.map(|_| None),
            Op::Shell { command } => launch::powershell(command).await.map(Some),
        }
    }

    async fn bind_foreground(&self) -> Result<()> {
        let f = window::front_except(self.exclude);
        if f != 0 {
            self.bound.store(f, Ordering::Relaxed);
        }
        Ok(())
    }

    async fn activate(&self) -> Result<()> {
        let b = self.bound.load(Ordering::Relaxed);
        if b != 0 {
            window::bring_to_front(b);
        }
        Ok(())
    }
}

/// Press Esc twice quickly to stop every running task.
pub fn watch_escape(stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
        let mut down = false;
        let mut last = std::time::Instant::now() - std::time::Duration::from_secs(5);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(25));
            let now_down = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } as u16 & 0x8000 != 0;
            if now_down && !down {
                if last.elapsed() < std::time::Duration::from_millis(600) {
                    stop.store(true, Ordering::Relaxed);
                }
                last = std::time::Instant::now();
            }
            down = now_down;
        }
    });
}
