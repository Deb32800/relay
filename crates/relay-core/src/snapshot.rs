//! A flattened, model-friendly view of what is on screen.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

/// One actionable or informative UI element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Element {
    /// Short id, stable only within one snapshot (`#12`).
    pub id: u32,
    /// Control type, lower case: button, edit, link, checkbox, menuitem, tab, list, listitem, text, document, ...
    pub role: String,
    pub name: String,
    /// Current value for edits, combo boxes, sliders.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// Developer id (UIA AutomationId). Survives across runs, so skills anchor on it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub automation_id: String,
    pub rect: Rect,
    #[serde(default)]
    pub focused: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// True for password fields: the value is never read or sent anywhere.
    #[serde(default)]
    pub secret: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Snapshot {
    /// Foreground window title.
    pub window: String,
    /// Process name of the foreground window (e.g. `chrome.exe`).
    pub app: String,
    pub elements: Vec<Element>,
    /// Milliseconds since an arbitrary epoch, for ordering.
    pub at_ms: u64,
}

pub fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

impl Snapshot {
    pub fn get(&self, id: u32) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }

    pub fn focused(&self) -> Option<&Element> {
        self.elements.iter().find(|e| e.focused)
    }

    /// Elements whose name contains `needle` (case and whitespace insensitive),
    /// exact matches first.
    pub fn find_by_name<'a>(&'a self, needle: &str, role: Option<&str>) -> Vec<&'a Element> {
        let n = norm(needle);
        let mut hits: Vec<&Element> = self
            .elements
            .iter()
            .filter(|e| role.map_or(true, |r| e.role.eq_ignore_ascii_case(r)))
            .filter(|e| norm(&e.name).contains(&n))
            .collect();
        hits.sort_by_key(|e| (norm(&e.name) != n, e.name.len()));
        hits
    }

    /// The compact text the model sees: one element per line.
    /// `#12 button "Send"`, `#4 edit "To" = "ravi@example.com" (focused)`.
    pub fn render(&self, max: usize) -> String {
        let mut out = format!("window: {:?} app: {}\n", self.window, self.app);
        for e in self.elements.iter().take(max) {
            out.push_str(&format!("#{} {} {:?}", e.id, e.role, e.name));
            if e.secret {
                out.push_str(" = <hidden>");
            } else if !e.value.is_empty() {
                let v: String = e.value.chars().take(80).collect();
                out.push_str(&format!(" = {:?}", v));
            }
            if e.focused {
                out.push_str(" (focused)");
            }
            if !e.enabled {
                out.push_str(" (disabled)");
            }
            out.push('\n');
        }
        if self.elements.len() > max {
            out.push_str(&format!("... {} more not listed\n", self.elements.len() - max));
        }
        out
    }

    /// Cheap fingerprint: changes when the window, focus, names or values change.
    pub fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.window.hash(&mut h);
        for e in &self.elements {
            e.role.hash(&mut h);
            e.name.hash(&mut h);
            if !e.secret {
                e.value.hash(&mut h);
            }
            e.focused.hash(&mut h);
        }
        h.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: u32, role: &str, name: &str) -> Element {
        Element { id, role: role.into(), name: name.into(), enabled: true, ..Default::default() }
    }

    #[test]
    fn find_prefers_exact() {
        let s = Snapshot {
            elements: vec![el(1, "button", "Send later"), el(2, "button", "Send")],
            ..Default::default()
        };
        assert_eq!(s.find_by_name("send", Some("button"))[0].id, 2);
    }

    #[test]
    fn render_hides_secrets() {
        let mut e = el(1, "edit", "Password");
        e.value = "hunter2".into();
        e.secret = true;
        let s = Snapshot { elements: vec![e], ..Default::default() };
        assert!(!s.render(10).contains("hunter2"));
    }
}
