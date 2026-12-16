//! Predict-and-check: the model states what should be true after an action;
//! the client checks it against fresh UI snapshots in microseconds. The model
//! is only asked again when an expectation fails, instead of after every step.

use crate::plan::Target;
use crate::snapshot::{norm, Element, Snapshot};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "expect", rename_all = "snake_case")]
pub enum Expectation {
    /// Foreground window title contains this text.
    Window { contains: String },
    /// Foreground process name contains this text (`chrome`, `outlook`).
    App { name: String },
    /// An element with this name (and role) is present.
    Exists { name: String, role: Option<String> },
    /// No element with this name (and role) is present.
    Gone { name: String, role: Option<String> },
    /// The target's value contains this text.
    Value { target: Target, contains: String },
    /// The focused element's name contains this text.
    Focus { name: String },
    /// Anything visible changed since the action.
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Met,
    /// Not true yet; the caller keeps polling until its deadline.
    NotYet(String),
}

/// Find the element a target refers to. `#id` is looked up in `origin` (the
/// snapshot the model saw) and then matched by identity in `now`, because ids
/// are only stable within one snapshot.
pub fn resolve<'a>(target: &Target, origin: &Snapshot, now: &'a Snapshot) -> Option<&'a Element> {
    match target {
        Target::Id { id } => {
            let was = origin.get(*id)?;
            same_element(was, now).or_else(|| now.get(*id).filter(|e| e.role == was.role && e.name == was.name))
        }
        Target::Name { name, role } => now.find_by_name(name, role.as_deref()).into_iter().next(),
        Target::Point { x, y } => now
            .elements
            .iter()
            .filter(|e| {
                let r = e.rect;
                !r.is_empty() && *x >= r.x && *x < r.x + r.w && *y >= r.y && *y < r.y + r.h
            })
            .min_by_key(|e| e.rect.w as i64 * e.rect.h as i64),
    }
}

/// The same control in another snapshot: AutomationId first, then role + name,
/// nearest position breaking ties.
pub fn same_element<'a>(was: &Element, now: &'a Snapshot) -> Option<&'a Element> {
    if !was.automation_id.is_empty() {
        if let Some(e) = now
            .elements
            .iter()
            .find(|e| e.automation_id == was.automation_id && e.role == was.role)
        {
            return Some(e);
        }
    }
    let (cx, cy) = was.rect.center();
    now.elements
        .iter()
        .filter(|e| e.role == was.role && norm(&e.name) == norm(&was.name))
        .min_by_key(|e| {
            let (x, y) = e.rect.center();
            ((x - cx) as i64).pow(2) + ((y - cy) as i64).pow(2)
        })
}

fn present(s: &Snapshot, name: &str, role: Option<&str>) -> bool {
    !s.find_by_name(name, role).is_empty()
}

/// Check one expectation. `origin` is the snapshot the plan was written
/// against, `before` the one taken just before the action, `now` the latest.
pub fn check(e: &Expectation, origin: &Snapshot, before: &Snapshot, now: &Snapshot) -> Outcome {
    let ok = |b: bool, why: String| if b { Outcome::Met } else { Outcome::NotYet(why) };
    match e {
        Expectation::Window { contains } => ok(
            norm(&now.window).contains(&norm(contains)),
            format!("window is {:?}, expected it to contain {:?}", now.window, contains),
        ),
        Expectation::App { name } => ok(
            norm(&now.app).contains(&norm(name)),
            format!("app is {:?}, expected {:?}", now.app, name),
        ),
        Expectation::Exists { name, role } => ok(
            present(now, name, role.as_deref()),
            format!("no {} {:?} on screen", role.as_deref().unwrap_or("element"), name),
        ),
        Expectation::Gone { name, role } => ok(
            !present(now, name, role.as_deref()),
            format!("{} {:?} is still there", role.as_deref().unwrap_or("element"), name),
        ),
        Expectation::Value { target, contains } => match resolve(target, origin, now) {
            Some(el) if el.secret => Outcome::Met, // never read secrets; trust the write
            Some(el) => ok(
                norm(&el.value).contains(&norm(contains)),
                format!("{:?} holds {:?}, expected {:?}", el.name, el.value, contains),
            ),
            None => Outcome::NotYet("the field is not on screen".into()),
        },
        Expectation::Focus { name } => match now.focused() {
            Some(f) => ok(
                norm(&f.name).contains(&norm(name)),
                format!("focus is on {:?}, expected {:?}", f.name, name),
            ),
            None => Outcome::NotYet(format!("nothing focused, expected {name:?}")),
        },
        Expectation::Changed => ok(
            now.fingerprint() != before.fingerprint(),
            "nothing changed on screen".into(),
        ),
    }
}

/// Check several; returns the first unmet reason.
pub fn check_all(es: &[Expectation], origin: &Snapshot, before: &Snapshot, now: &Snapshot) -> Outcome {
    for e in es {
        if let Outcome::NotYet(why) = check(e, origin, before, now) {
            return Outcome::NotYet(why);
        }
    }
    Outcome::Met
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::Rect;

    fn el(id: u32, role: &str, name: &str) -> Element {
        Element { id, role: role.into(), name: name.into(), enabled: true, ..Default::default() }
    }

    fn snap(window: &str, els: Vec<Element>) -> Snapshot {
        Snapshot { window: window.into(), app: "outlook.exe".into(), elements: els, at_ms: 0 }
    }

    #[test]
    fn window_and_exists() {
        let s = snap("Inbox - Outlook", vec![el(1, "button", "New mail")]);
        assert_eq!(check(&Expectation::Window { contains: "outlook".into() }, &s, &s, &s), Outcome::Met);
        assert_eq!(
            check(&Expectation::Exists { name: "new mail".into(), role: Some("button".into()) }, &s, &s, &s),
            Outcome::Met
        );
        assert!(matches!(
            check(&Expectation::Gone { name: "New mail".into(), role: None }, &s, &s, &s),
            Outcome::NotYet(_)
        ));
    }

    #[test]
    fn id_follows_element_when_ids_shift() {
        let mut to = el(4, "edit", "To");
        to.automation_id = "ToField".into();
        let origin = snap("New message", vec![to.clone()]);
        let mut moved = to.clone();
        moved.id = 9;
        moved.value = "ravi@example.com".into();
        let now = snap("New message", vec![el(4, "button", "Send"), moved]);
        let e = Expectation::Value { target: Target::Id { id: 4 }, contains: "ravi".into() };
        assert_eq!(check(&e, &origin, &origin, &now), Outcome::Met);
    }

    #[test]
    fn point_hits_smallest() {
        let mut big = el(1, "pane", "Body");
        big.rect = Rect { x: 0, y: 0, w: 1000, h: 1000 };
        let mut small = el(2, "button", "OK");
        small.rect = Rect { x: 10, y: 10, w: 50, h: 20 };
        let s = snap("w", vec![big, small]);
        assert_eq!(resolve(&Target::Point { x: 20, y: 15 }, &s, &s).unwrap().id, 2);
    }

    #[test]
    fn changed() {
        let a = snap("a", vec![el(1, "button", "x")]);
        let b = snap("b", vec![el(1, "button", "x")]);
        assert_eq!(check(&Expectation::Changed, &a, &a, &b), Outcome::Met);
        assert!(matches!(check(&Expectation::Changed, &a, &a, &a), Outcome::NotYet(_)));
    }
}
