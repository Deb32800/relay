//! UI Automation on its own COM thread.
//!
//! A snapshot is one `FindAllBuildCache` call: every property Relay needs
//! comes back in a single cross-process round trip, instead of one call per
//! property per element.

use crate::window::hwnd;
use anyhow::{anyhow, bail, Context, Result};
use relay_core::expect::same_element;
use relay_core::{Element, Rect, Snapshot};
use std::sync::mpsc;
use windows::core::{BSTR, VARIANT};
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextW, GetWindowThreadProcessId};

const MAX_ELEMENTS: usize = 400;

type Job = Box<dyn FnOnce(&mut Ctx) + Send>;

pub struct Ctx {
    pub uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    cond: IUIAutomationCondition,
    /// Elements of the last snapshot, index = id - 1.
    last: Vec<IUIAutomationElement>,
    last_snap: Snapshot,
}

pub struct Uia {
    tx: mpsc::Sender<Job>,
}

impl Uia {
    pub fn start() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        std::thread::Builder::new().name("relay-uia".into()).spawn(move || {
            let ctx = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }
                .map_err(anyhow::Error::from)
                .and_then(|_| Ctx::new());
            let mut ctx = match ctx {
                Ok(c) => {
                    let _ = ready_tx.send(Ok(()));
                    c
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            for job in rx {
                job(&mut ctx);
            }
        })?;
        ready_rx.recv()??;
        Ok(Self { tx })
    }

    /// Run `f` on the UI Automation thread.
    pub async fn call<R: Send + 'static>(&self, f: impl FnOnce(&mut Ctx) -> Result<R> + Send + 'static) -> Result<R> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(Box::new(move |c| {
                let _ = tx.send(f(c));
            }))
            .map_err(|_| anyhow!("UI Automation thread stopped"))?;
        rx.await.map_err(|_| anyhow!("UI Automation thread stopped"))?
    }

    pub async fn snapshot(&self, window: isize) -> Result<Snapshot> {
        self.call(move |c| c.snapshot(window)).await
    }

    pub async fn invoke(&self, el: Element) -> Result<()> {
        self.call(move |c| {
            let e = c.find(&el)?;
            c.invoke(&e)
        })
        .await
    }

    pub async fn set(&self, el: Element, text: String) -> Result<()> {
        self.call(move |c| {
            let e = c.find(&el)?;
            unsafe {
                let vp: IUIAutomationValuePattern = e
                    .GetCurrentPatternAs(UIA_ValuePatternId)
                    .with_context(|| format!("{:?} cannot be set directly; focus it and type instead", el.name))?;
                vp.SetValue(&BSTR::from(text.as_str()))?;
            }
            Ok(())
        })
        .await
    }

    pub async fn focus(&self, el: Element) -> Result<()> {
        self.call(move |c| unsafe { Ok(c.find(&el)?.SetFocus()?) }).await
    }

    pub async fn scroll(&self, el: Element, dy: i32) -> Result<()> {
        self.call(move |c| {
            let e = c.find(&el)?;
            // Walk up to the nearest scrollable ancestor.
            let walker = unsafe { c.uia.ControlViewWalker()? };
            let mut cur = Some(e);
            while let Some(x) = cur {
                if let Ok(sp) = unsafe { x.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) } {
                    let amount = if dy >= 0 { ScrollAmount_SmallIncrement } else { ScrollAmount_SmallDecrement };
                    let steps = (dy.unsigned_abs() / 100).clamp(1, 30);
                    for _ in 0..steps {
                        unsafe { sp.Scroll(ScrollAmount_NoAmount, amount)? };
                    }
                    return Ok(());
                }
                cur = unsafe { walker.GetParentElement(&x).ok() };
            }
            bail!("nothing scrollable there")
        })
        .await
    }

    /// The element under a screen point, for teach mode.
    pub async fn element_at(&self, x: i32, y: i32) -> Result<Element> {
        self.call(move |c| unsafe {
            let e = c.uia.ElementFromPointBuildCache(POINT { x, y }, &c.cache)?;
            Ok(read(&e, 0))
        })
        .await
    }

    pub async fn focused(&self) -> Result<Element> {
        self.call(|c| unsafe {
            let e = c.uia.GetFocusedElementBuildCache(&c.cache)?;
            Ok(read(&e, 0))
        })
        .await
    }
}

impl Ctx {
    fn new() -> Result<Self> {
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let cache = uia.CreateCacheRequest()?;
            for p in [
                UIA_NamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_AutomationIdPropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_HasKeyboardFocusPropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsPasswordPropertyId,
                UIA_ValueValuePropertyId,
                UIA_IsOffscreenPropertyId,
            ] {
                cache.AddProperty(p)?;
            }
            let control = uia.CreatePropertyCondition(UIA_IsControlElementPropertyId, &VARIANT::from(true))?;
            let onscreen = uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
            let cond = uia.CreateAndCondition(&control, &onscreen)?;
            Ok(Self { uia, cache, cond, last: vec![], last_snap: Snapshot::default() })
        }
    }

    fn snapshot(&mut self, window: isize) -> Result<Snapshot> {
        let h = hwnd(window);
        let (title, app) = unsafe {
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(h, &mut buf);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            (String::from_utf16_lossy(&buf[..n.max(0) as usize]), process_name(pid))
        };
        let mut elements = Vec::new();
        let mut handles = Vec::new();
        unsafe {
            let root = self.uia.ElementFromHandle(h)?;
            let all = root.FindAllBuildCache(TreeScope_Descendants, &self.cond, &self.cache)?;
            let n = all.Length()?;
            for i in 0..n {
                if elements.len() >= MAX_ELEMENTS {
                    break;
                }
                let e = all.GetElement(i)?;
                let mut el = read(&e, elements.len() as u32 + 1);
                if !keep(&el) {
                    continue;
                }
                el.id = elements.len() as u32 + 1;
                elements.push(el);
                handles.push(e);
            }
        }
        let snap = Snapshot { window: title, app, elements, at_ms: now_ms() };
        self.last = handles;
        self.last_snap = snap.clone();
        Ok(snap)
    }

    /// The live element for one from a snapshot: by id when the last snapshot
    /// still matches, otherwise by identity in a fresh look at the same window.
    fn find(&mut self, el: &Element) -> Result<IUIAutomationElement> {
        let idx = (el.id as usize).wrapping_sub(1);
        if let (Some(h), Some(s)) = (self.last.get(idx), self.last_snap.get(el.id)) {
            if s.role == el.role && s.name == el.name {
                return Ok(h.clone());
            }
        }
        if let Some(s) = same_element(el, &self.last_snap) {
            return Ok(self.last[s.id as usize - 1].clone());
        }
        bail!("{} {:?} is no longer on screen", el.role, el.name)
    }

    /// Press without the mouse: the first pattern the control supports.
    fn invoke(&self, e: &IUIAutomationElement) -> Result<()> {
        unsafe {
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                return Ok(p.Invoke()?);
            }
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                return Ok(p.Toggle()?);
            }
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                return Ok(p.Select()?);
            }
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
                return Ok(p.Expand()?);
            }
            if let Ok(p) =
                e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
            {
                return Ok(p.DoDefaultAction()?);
            }
        }
        bail!("this control cannot be pressed without the mouse")
    }
}

fn bstr(v: windows::core::Result<BSTR>) -> String {
    v.map(|b| b.to_string()).unwrap_or_default()
}

unsafe fn read(e: &IUIAutomationElement, id: u32) -> Element {
    let r = e.CachedBoundingRectangle().unwrap_or_default();
    let secret = e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false);
    let value = if secret {
        String::new()
    } else {
        e.GetCachedPropertyValue(UIA_ValueValuePropertyId)
            .ok()
            .and_then(|v| BSTR::try_from(&v).ok())
            .map(|b| b.to_string())
            .unwrap_or_default()
    };
    Element {
        id,
        role: role(e.CachedControlType().map(|t| t.0).unwrap_or(0)).into(),
        name: bstr(e.CachedName()).trim().chars().take(120).collect(),
        value: value.chars().take(500).collect(),
        automation_id: bstr(e.CachedAutomationId()),
        rect: Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top },
        focused: e.CachedHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false),
        enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true),
        secret,
    }
}

fn role(id: i32) -> &'static str {
    match id {
        50000 => "button",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "link",
        50006 => "image",
        50007 => "listitem",
        50008 => "list",
        50009 => "menu",
        50011 => "menuitem",
        50013 => "radio",
        50015 => "slider",
        50016 => "spinner",
        50018 => "tab",
        50019 => "tabitem",
        50020 => "text",
        50021 => "toolbar",
        50023 => "tree",
        50024 => "treeitem",
        50026 => "group",
        50028 => "table",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50032 => "window",
        50033 => "pane",
        50034 => "header",
        50035 => "headeritem",
        50036 => "table",
        _ => "other",
    }
}

/// Keep what the model can act on or needs to read; drop layout noise.
fn keep(e: &Element) -> bool {
    if e.rect.is_empty() {
        return false;
    }
    match e.role.as_str() {
        "button" | "checkbox" | "combobox" | "edit" | "link" | "listitem" | "menuitem" | "radio" | "slider"
        | "spinner" | "tabitem" | "treeitem" | "dataitem" | "splitbutton" | "headeritem" | "document" => true,
        "text" | "image" | "list" | "tab" | "menu" | "tree" | "table" | "header" | "group" | "toolbar" => {
            !e.name.is_empty()
        }
        _ => false,
    }
}

fn process_name(pid: u32) -> String {
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or_default().to_lowercase()
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
