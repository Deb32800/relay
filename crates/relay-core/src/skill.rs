//! Skills: a finished task saved as plan text, replayed later without the model.
//!
//! A skill file (`skills/send-email.relay`) is readable and shareable:
//!
//! ```text
//! # name: send-email
//! # description: Send an email with Outlook
//! # params: to, subject, body
//! open "outlook"
//! expect window "Outlook"
//! invoke "New mail" button
//! expect exists "To" edit
//! set "To" edit "{{to}}"
//! ```
//!
//! Recorded runs store elements by role and name (never `#id` or, when
//! avoidable, pixels), so they still work after the window moves or the list
//! of elements changes.

use crate::expect::Expectation;
use crate::plan::{parse_line, Action, Button, Line, ParseError, Target};
use crate::snapshot::Snapshot;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub action: Action,
    pub expect: Vec<Expectation>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub params: Vec<String>,
    pub steps: Vec<Step>,
}

#[derive(Debug, thiserror::Error)]
pub enum SkillError {
    #[error("line {line}: {err}")]
    Parse { line: usize, err: ParseError },
    #[error("expect on line {0} has no action before it")]
    Orphan(usize),
    #[error("skill has no name")]
    NoName,
    #[error("missing value for {0:?}")]
    MissingArg(String),
}

pub fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            o => out.push(o),
        }
    }
    out.push('"');
    out
}

pub fn render_target(t: &Target) -> String {
    match t {
        Target::Id { id } => format!("#{id}"),
        Target::Point { x, y } => format!("{x} {y}"),
        Target::Name { name, role: Some(r) } => format!("{} {r}", quote(name)),
        Target::Name { name, role: None } => quote(name),
    }
}

pub fn render_action(a: &Action) -> String {
    match a {
        Action::Click { target, button, count } => {
            let mut s = format!("click {}", render_target(target));
            match button {
                Button::Left => {}
                Button::Right => s.push_str(" right"),
                Button::Middle => s.push_str(" middle"),
            }
            if *count > 1 {
                s.push_str(&format!(" x{count}"));
            }
            s
        }
        Action::Invoke { target } => format!("invoke {}", render_target(target)),
        Action::Set { target, text } => format!("set {} {}", render_target(target), quote(text)),
        Action::Focus { target } => format!("focus {}", render_target(target)),
        Action::Type { text } => format!("type {}", quote(text)),
        Action::Press { keys } => format!("press {}", keys.join("+")),
        Action::Scroll { target: Some(t), dy } => format!("scroll {} {dy}", render_target(t)),
        Action::Scroll { target: None, dy } => format!("scroll {dy}"),
        Action::Open { what } => format!("open {}", quote(what)),
        Action::Shell { command } => format!("shell {}", quote(command)),
        Action::Wait { ms } => format!("wait {ms}"),
        Action::Say { text } => format!("say {}", quote(text)),
        Action::Ask { text } => format!("ask {}", quote(text)),
        Action::Note { text } => format!("note {}", quote(text)),
        Action::Skill { name, args } => {
            let mut s = format!("skill {}", quote(name));
            for (k, v) in args {
                s.push_str(&format!(" {k}={}", quote(v)));
            }
            s
        }
        Action::Done { summary } => format!("done {}", quote(summary)),
    }
}

pub fn render_expect(e: &Expectation) -> String {
    let role = |r: &Option<String>| r.as_ref().map(|r| format!(" {r}")).unwrap_or_default();
    match e {
        Expectation::Window { contains } => format!("expect window {}", quote(contains)),
        Expectation::App { name } => format!("expect app {}", quote(name)),
        Expectation::Exists { name, role: r } => format!("expect exists {}{}", quote(name), role(r)),
        Expectation::Gone { name, role: r } => format!("expect gone {}{}", quote(name), role(r)),
        Expectation::Value { target, contains } => {
            format!("expect value {} {}", render_target(target), quote(contains))
        }
        Expectation::Focus { name } => format!("expect focus {}", quote(name)),
        Expectation::Changed => "expect changed".into(),
    }
}

/// Turn `#id` targets into `"Name" role` using the snapshot they were written against.
pub fn portable_target(t: &Target, origin: &Snapshot) -> Target {
    match t {
        Target::Id { id } => match origin.get(*id) {
            Some(e) if !e.name.trim().is_empty() => Target::Name { name: e.name.clone(), role: Some(e.role.clone()) },
            Some(e) => {
                let (x, y) = e.rect.center();
                Target::Point { x, y }
            }
            None => t.clone(),
        },
        other => other.clone(),
    }
}

pub fn portable_action(a: &Action, origin: &Snapshot) -> Action {
    let p = |t: &Target| portable_target(t, origin);
    match a {
        Action::Click { target, button, count } => Action::Click { target: p(target), button: *button, count: *count },
        Action::Invoke { target } => Action::Invoke { target: p(target) },
        Action::Set { target, text } => Action::Set { target: p(target), text: text.clone() },
        Action::Focus { target } => Action::Focus { target: p(target) },
        Action::Scroll { target, dy } => Action::Scroll { target: target.as_ref().map(p), dy: *dy },
        other => other.clone(),
    }
}

pub fn portable_expect(e: &Expectation, origin: &Snapshot) -> Expectation {
    match e {
        Expectation::Value { target, contains } => {
            Expectation::Value { target: portable_target(target, origin), contains: contains.clone() }
        }
        other => other.clone(),
    }
}

impl Skill {
    pub fn parse(text: &str) -> Result<Skill, SkillError> {
        let mut sk = Skill::default();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if let Some(h) = line.strip_prefix('#') {
                if let Some((k, v)) = h.split_once(':') {
                    let v = v.trim().to_string();
                    match k.trim().to_lowercase().as_str() {
                        "name" => sk.name = v,
                        "description" => sk.description = v,
                        "params" => {
                            sk.params = v.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
                        }
                        _ => {}
                    }
                    continue;
                }
                if h.starts_with(' ') || h.is_empty() {
                    continue;
                }
            }
            match parse_line(line) {
                Ok(Line::Act(a)) => sk.steps.push(Step { action: a, expect: vec![] }),
                Ok(Line::Expect(e)) => match sk.steps.last_mut() {
                    Some(s) => s.expect.push(e),
                    None => return Err(SkillError::Orphan(i + 1)),
                },
                Err(ParseError::Empty) => {}
                Err(err) => return Err(SkillError::Parse { line: i + 1, err }),
            }
        }
        if sk.name.is_empty() {
            return Err(SkillError::NoName);
        }
        Ok(sk)
    }

    pub fn render(&self) -> String {
        let mut out = format!("# name: {}\n", self.name);
        if !self.description.is_empty() {
            out.push_str(&format!("# description: {}\n", self.description));
        }
        if !self.params.is_empty() {
            out.push_str(&format!("# params: {}\n", self.params.join(", ")));
        }
        for s in &self.steps {
            out.push_str(&render_action(&s.action));
            out.push('\n');
            for e in &s.expect {
                out.push_str(&render_expect(e));
                out.push('\n');
            }
        }
        out
    }

    /// Turn literal values into parameters: each `(name, value)` replaces
    /// `value` with `{{name}}` everywhere (longest values first, so "Ravi Kumar"
    /// wins over "Ravi").
    pub fn parameterize(self, params: &[(String, String)]) -> Skill {
        let mut ps: Vec<_> = params.iter().filter(|(_, v)| v.len() >= 2).collect();
        if ps.is_empty() {
            return self;
        }
        ps.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
        let mut text = self.render();
        for (k, v) in &ps {
            let q = quote(v);
            text = text.replace(&q[1..q.len() - 1], &format!("{{{{{k}}}}}"));
        }
        match Skill::parse(&text) {
            Ok(mut s) => {
                s.params = params.iter().map(|(k, _)| k.clone()).collect();
                s
            }
            Err(_) => self,
        }
    }

    /// One line for the planner prompt: `send-email(to, subject, body): Send an email with Outlook`.
    pub fn signature(&self) -> String {
        format!("{}({}): {}", self.name, self.params.join(", "), self.description)
    }

    /// Steps with `{{param}}` filled in. Every declared param must be given.
    pub fn instantiate(&self, args: &[(String, String)]) -> Result<Vec<Step>, SkillError> {
        for p in &self.params {
            if !args.iter().any(|(k, _)| k == p) {
                return Err(SkillError::MissingArg(p.clone()));
            }
        }
        // Placeholders sit inside quoted strings, so values are filled in escaped.
        let fill = |s: &str| {
            let mut out = s.to_string();
            for (k, v) in args {
                let q = quote(v);
                out = out.replace(&format!("{{{{{k}}}}}"), &q[1..q.len() - 1]);
            }
            out
        };
        // Round-trip through text so every string field gets filled the same way.
        let text = fill(&self.render());
        let filled = Skill::parse(&text)?;
        Ok(filled.steps)
    }
}

/// Builds a skill from the steps of a successful run.
#[derive(Debug, Default)]
pub struct Recorder {
    steps: Vec<Step>,
}

impl Recorder {
    pub fn record(&mut self, action: &Action, expect: &[Expectation], origin: &Snapshot) {
        if !action.acts() || matches!(action, Action::Shell { .. }) {
            return; // shell commands are never saved into a replayable skill
        }
        self.steps.push(Step {
            action: portable_action(action, origin),
            expect: expect.iter().map(|e| portable_expect(e, origin)).collect(),
        });
    }

    /// Finish into a skill; see [`Skill::parameterize`] for `params`.
    pub fn finish(self, name: &str, description: &str, params: &[(String, String)]) -> Skill {
        Skill { name: name.into(), description: description.into(), params: vec![], steps: self.steps }
            .parameterize(params)
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::Element;

    const SRC: &str = r#"# name: send-email
# description: Send an email with Outlook
# params: to, subject
open "outlook"
expect window "Outlook"
invoke "New mail" button
expect exists "To" edit
set "To" edit "{{to}}"
expect value "To" edit "{{to}}"
set "Subject" edit "{{subject}}"
"#;

    #[test]
    fn parse_render_roundtrip() {
        let sk = Skill::parse(SRC).unwrap();
        assert_eq!(sk.name, "send-email");
        assert_eq!(sk.params, vec!["to", "subject"]);
        assert_eq!(sk.steps.len(), 4);
        assert_eq!(sk.steps[0].expect.len(), 1);
        assert_eq!(Skill::parse(&sk.render()).unwrap(), sk);
    }

    #[test]
    fn instantiate_fills_and_requires_params() {
        let sk = Skill::parse(SRC).unwrap();
        let steps =
            sk.instantiate(&[("to".into(), "ravi@x.com".into()), ("subject".into(), "Hi \"there\"".into())]).unwrap();
        assert_eq!(
            steps[2].action,
            Action::Set {
                target: Target::Name { name: "To".into(), role: Some("edit".into()) },
                text: "ravi@x.com".into()
            }
        );
        assert!(matches!(sk.instantiate(&[("to".into(), "x".into())]), Err(SkillError::MissingArg(_))));
    }

    #[test]
    fn recorder_makes_portable_parameterized_skill() {
        let origin = Snapshot {
            elements: vec![Element {
                id: 7,
                role: "edit".into(),
                name: "Search".into(),
                enabled: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut r = Recorder::default();
        r.record(&Action::Set { target: Target::Id { id: 7 }, text: "cheap flights".into() }, &[], &origin);
        r.record(&Action::Press { keys: vec!["enter".into()] }, &[Expectation::Changed], &origin);
        r.record(&Action::Shell { command: "whoami".into() }, &[], &origin);
        let sk = r.finish("search", "Search for something", &[("query".into(), "cheap flights".into())]);
        let text = sk.render();
        assert!(text.contains(r#"set "Search" edit "{{query}}""#), "{text}");
        assert!(!text.contains("whoami"));
    }
}
