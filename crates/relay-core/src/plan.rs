//! The plan language: one command per line, streamed by the model and run as
//! soon as each line is complete.
//!
//! ```text
//! open "outlook"
//! expect window "Outlook"
//! invoke "New mail" button
//! expect exists "To" edit
//! set "To" edit "ravi@example.com"
//! set "Subject" "Weekly report"
//! click "Send" button
//! expect gone "Send" button
//! done "Sent the weekly report to Ravi"
//! ```
//!
//! Targets: `#12` (element id from this turn's list), `300 400` (pixels), or
//! `"Name" [role]` (looked up by name; survives across turns and is what skills store).

use crate::expect::Expectation;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    Id { id: u32 },
    Point { x: i32, y: i32 },
    Name { name: String, role: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Action {
    /// Real mouse click (needs the foreground).
    Click {
        target: Target,
        button: Button,
        count: u8,
    },
    /// Press a control through UI Automation: no mouse, works in the background.
    Invoke {
        target: Target,
    },
    /// Set a field's text through UI Automation: no keyboard, works in the background.
    Set {
        target: Target,
        text: String,
    },
    Focus {
        target: Target,
    },
    /// Type into whatever has focus (needs the foreground).
    Type {
        text: String,
    },
    /// Key chord, e.g. `ctrl+shift+t`.
    Press {
        keys: Vec<String>,
    },
    Scroll {
        target: Option<Target>,
        dy: i32,
    },
    /// Open an app, URL, file or folder directly, without clicking through menus.
    Open {
        what: String,
    },
    /// Run a PowerShell command. Always asks the user first.
    Shell {
        command: String,
    },
    Wait {
        ms: u32,
    },
    Say {
        text: String,
    },
    /// Ask the user something and stop until they answer.
    Ask {
        text: String,
    },
    Note {
        text: String,
    },
    /// Run a saved skill: `skill send-email to="ravi@x.com" subject="Hi"`.
    Skill {
        name: String,
        args: Vec<(String, String)>,
    },
    Done {
        summary: String,
    },
}

impl Action {
    /// Actions that need the real mouse or keyboard, so they cannot run in
    /// parallel with the user or with another task.
    pub fn needs_foreground(&self) -> bool {
        matches!(self, Action::Click { .. } | Action::Type { .. } | Action::Press { .. })
            || matches!(self, Action::Scroll { target: Some(Target::Point { .. }), .. })
    }

    /// Actions that change something (as opposed to say/note/wait/done).
    pub fn acts(&self) -> bool {
        !matches!(
            self,
            Action::Wait { .. } | Action::Say { .. } | Action::Ask { .. } | Action::Note { .. } | Action::Done { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "line", rename_all = "snake_case")]
pub enum Line {
    Act(Action),
    Expect(Expectation),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("empty line")]
    Empty,
    #[error("unknown command {0:?}")]
    Unknown(String),
    #[error("{0}")]
    Bad(String),
}

fn bad<T>(msg: impl Into<String>) -> Result<T, ParseError> {
    Err(ParseError::Bad(msg.into()))
}

pub const ROLES: &[&str] = &[
    "button",
    "edit",
    "link",
    "checkbox",
    "radio",
    "menuitem",
    "menu",
    "tab",
    "tabitem",
    "list",
    "listitem",
    "combobox",
    "text",
    "document",
    "tree",
    "treeitem",
    "slider",
    "hyperlink",
    "image",
    "pane",
    "window",
    "group",
    "toolbar",
    "dataitem",
    "table",
    "spinner",
    "splitbutton",
    "header",
    "headeritem",
];

/// Split a line into words; "quoted strings" keep spaces and support \" \\ \n \t.
pub fn tokenize(line: &str) -> Result<Vec<Tok>, ParseError> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut s = String::new();
            let mut closed = false;
            while let Some(c) = chars.next() {
                match c {
                    '"' => {
                        closed = true;
                        break;
                    }
                    // Keep escapes for `unescape`, except \" which ends nothing.
                    '\\' => {
                        s.push('\\');
                        if let Some(n) = chars.next() {
                            s.push(n);
                        }
                    }
                    o => s.push(o),
                }
            }
            if !closed {
                return bad("unclosed quote");
            }
            out.push(Tok::Quoted(s));
        } else {
            let mut s = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                // key="value" keeps the quoted value attached.
                if c == '"' {
                    chars.next();
                    let mut q = String::new();
                    for c in chars.by_ref() {
                        if c == '"' {
                            break;
                        }
                        q.push(c);
                    }
                    s.push_str(&q);
                    continue;
                }
                s.push(c);
                chars.next();
            }
            out.push(Tok::Word(s));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Word(String),
    Quoted(String),
}

impl Tok {
    fn text(&self) -> &str {
        match self {
            Tok::Word(s) | Tok::Quoted(s) => s,
        }
    }
}

/// Resolve escapes in one pass: `\"` and `\\` always; `\n` and `\t` only in
/// `typed` text. Any other backslash is literal, so `C:\Users\new` survives.
pub fn unescape(raw: &str, typed: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut it = raw.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.peek() {
            Some('"') | Some('\\') => out.push(it.next().unwrap()),
            Some('n') if typed => {
                it.next();
                out.push('\n')
            }
            Some('t') if typed => {
                it.next();
                out.push('\t')
            }
            _ => out.push('\\'),
        }
    }
    out
}

struct Cursor {
    toks: Vec<Tok>,
    i: usize,
}

impl Cursor {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.i).cloned();
        self.i += 1;
        t
    }
    fn done(&self) -> bool {
        self.i >= self.toks.len()
    }
    fn quoted(&mut self, what: &str) -> Result<String, ParseError> {
        match self.next() {
            Some(Tok::Quoted(s)) => Ok(unescape(&s, false)),
            Some(Tok::Word(w)) => Ok(w), // be lenient with models that forget quotes
            None => bad(format!("missing {what}")),
        }
    }
    /// Text that is typed or shown: `\n` is a new line, `\t` a tab.
    fn text(&mut self, what: &str) -> Result<String, ParseError> {
        match self.next() {
            Some(Tok::Quoted(s)) => Ok(unescape(&s, true)),
            Some(Tok::Word(w)) => Ok(w),
            None => bad(format!("missing {what}")),
        }
    }
    fn int(&mut self, what: &str) -> Result<i32, ParseError> {
        match self.next() {
            Some(Tok::Word(w)) => w.parse().or_else(|_| bad(format!("{what} must be a number, got {w:?}"))),
            _ => bad(format!("missing {what}")),
        }
    }
    fn peek_role(&self) -> Option<String> {
        match self.peek() {
            Some(Tok::Word(w)) if ROLES.contains(&w.to_lowercase().as_str()) => Some(w.to_lowercase()),
            _ => None,
        }
    }
    /// A target: `#12`, `X Y`, or `"Name" [role]` / `role "Name"`.
    fn target(&mut self) -> Result<Target, ParseError> {
        match self.next() {
            Some(Tok::Word(w)) if w.starts_with('#') => {
                let id = w[1..].parse().or_else(|_| bad(format!("bad element id {w:?}")))?;
                Ok(Target::Id { id })
            }
            Some(Tok::Word(w)) if w.parse::<i32>().is_ok() => {
                let x = w.parse().unwrap();
                let y = self.int("y")?;
                Ok(Target::Point { x, y })
            }
            Some(Tok::Word(w)) if ROLES.contains(&w.to_lowercase().as_str()) => {
                let name = self.quoted("name")?;
                Ok(Target::Name { name, role: Some(w.to_lowercase()) })
            }
            Some(Tok::Quoted(name)) => {
                let name = unescape(&name, false);
                let role = self.peek_role();
                if role.is_some() {
                    self.i += 1;
                }
                Ok(Target::Name { name, role })
            }
            Some(Tok::Word(w)) => bad(format!("bad target {w:?}")),
            None => bad("missing target"),
        }
    }
}

/// Parse one line. Blank lines and `//` comments return `Err(Empty)`.
pub fn parse_line(raw: &str) -> Result<Line, ParseError> {
    let line = raw.trim().trim_start_matches(['-', '*']).trim();
    let line = line.trim_matches('`').trim();
    if line.is_empty() || line.starts_with("//") || line.starts_with("# ") {
        return Err(ParseError::Empty);
    }
    let toks = tokenize(line)?;
    let mut c = Cursor { toks, i: 0 };
    let cmd = match c.next() {
        Some(Tok::Word(w)) => w.to_lowercase(),
        _ => return Err(ParseError::Empty),
    };
    let act = |a: Action| Ok(Line::Act(a));
    let res = match cmd.as_str() {
        "click" | "double" | "right" => {
            let target = c.target()?;
            let mut button = if cmd == "right" { Button::Right } else { Button::Left };
            let mut count = if cmd == "double" { 2 } else { 1 };
            while let Some(t) = c.next() {
                match t.text().to_lowercase().as_str() {
                    "left" => button = Button::Left,
                    "right" => button = Button::Right,
                    "middle" => button = Button::Middle,
                    s if s.starts_with('x') => count = s[1..].parse().unwrap_or(1).clamp(1, 3),
                    o => return bad(format!("unexpected {o:?} after click")),
                }
            }
            act(Action::Click { target, button, count })
        }
        "invoke" | "press#" => act(Action::Invoke { target: c.target()? }),
        "set" => {
            let target = c.target()?;
            act(Action::Set { target, text: c.text("text")? })
        }
        "focus" => act(Action::Focus { target: c.target()? }),
        "type" => act(Action::Type { text: c.text("text")? }),
        "press" | "key" => {
            let chord = match c.next() {
                Some(t) => t.text().to_lowercase(),
                None => return bad("missing keys"),
            };
            let keys: Vec<String> = chord.split('+').map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
            if keys.is_empty() {
                return bad("missing keys");
            }
            act(Action::Press { keys })
        }
        "scroll" => {
            // scroll DY | scroll <target> DY
            let n = c.toks.len() - c.i;
            let target = if n >= 2 { Some(c.target()?) } else { None };
            act(Action::Scroll { target, dy: c.int("dy")? })
        }
        "open" | "launch" | "go" => act(Action::Open { what: c.quoted("what")? }),
        "shell" | "run" => act(Action::Shell { command: c.quoted("command")? }),
        "wait" => act(Action::Wait { ms: c.int("ms")?.clamp(0, 10_000) as u32 }),
        "say" => act(Action::Say { text: c.text("text")? }),
        "ask" => act(Action::Ask { text: c.text("text")? }),
        "note" => act(Action::Note { text: c.text("text")? }),
        "done" => act(Action::Done { summary: if c.done() { String::new() } else { c.text("summary")? } }),
        "skill" => {
            let name = c.quoted("skill name")?;
            let mut args = Vec::new();
            while let Some(t) = c.next() {
                let s = t.text();
                match s.split_once('=') {
                    Some((k, v)) => args.push((k.to_string(), v.to_string())),
                    None => return bad(format!("skill argument {s:?} must be key=\"value\"")),
                }
            }
            act(Action::Skill { name, args })
        }
        "expect" => return parse_expect(&mut c),
        other => return Err(ParseError::Unknown(other.to_string())),
    };
    if res.is_ok() && !c.done() && !matches!(cmd.as_str(), "click" | "double" | "right" | "skill") {
        return bad(format!("unexpected {:?} at end of line", c.peek().map(|t| t.text().to_string())));
    }
    res
}

fn parse_expect(c: &mut Cursor) -> Result<Line, ParseError> {
    let kind = match c.next() {
        Some(t) => t.text().to_lowercase(),
        None => return bad("expect what?"),
    };
    let e = match kind.as_str() {
        "window" | "title" => Expectation::Window { contains: c.quoted("title")? },
        "app" => Expectation::App { name: c.quoted("app")? },
        "exists" | "see" | "shows" => {
            let name = c.quoted("name")?;
            let role = c.peek_role();
            Expectation::Exists { name, role }
        }
        "gone" | "hidden" => {
            let name = c.quoted("name")?;
            let role = c.peek_role();
            Expectation::Gone { name, role }
        }
        "value" => {
            let target = c.target()?;
            Expectation::Value { target, contains: c.text("value")? }
        }
        "focus" | "focused" => Expectation::Focus { name: c.quoted("name")? },
        "changed" | "change" => Expectation::Changed,
        other => return bad(format!("unknown expectation {other:?}")),
    };
    Ok(Line::Expect(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Action {
        match parse_line(s).unwrap() {
            Line::Act(a) => a,
            other => panic!("not an action: {other:?}"),
        }
    }

    #[test]
    fn targets() {
        assert_eq!(a("click #12"), Action::Click { target: Target::Id { id: 12 }, button: Button::Left, count: 1 });
        assert_eq!(
            a("double 10 20"),
            Action::Click { target: Target::Point { x: 10, y: 20 }, button: Button::Left, count: 2 }
        );
        assert_eq!(
            a(r#"invoke "Send" button"#),
            Action::Invoke { target: Target::Name { name: "Send".into(), role: Some("button".into()) } }
        );
        assert_eq!(
            a(r#"invoke button "Send""#),
            Action::Invoke { target: Target::Name { name: "Send".into(), role: Some("button".into()) } }
        );
    }

    #[test]
    fn set_and_type_escapes() {
        assert_eq!(
            a(r#"set #4 "a \"b\"\nc""#),
            Action::Set { target: Target::Id { id: 4 }, text: "a \"b\"\nc".into() }
        );
        assert_eq!(a(r#"type "hi there""#), Action::Type { text: "hi there".into() });
    }

    #[test]
    fn windows_paths_keep_backslashes() {
        assert_eq!(a(r#"open "C:\Users\me\new.txt""#), Action::Open { what: r"C:\Users\me\new.txt".into() });
        assert_eq!(a(r#"open "C:\\temp""#), Action::Open { what: r"C:\temp".into() });
        assert_eq!(a(r#"shell "dir C:\new""#), Action::Shell { command: r"dir C:\new".into() });
        assert_eq!(a(r#"type "a\tb\nc""#), Action::Type { text: "a\tb\nc".into() });
        assert_eq!(a(r#"type "C:\\temp""#), Action::Type { text: r"C:\temp".into() });
    }

    #[test]
    fn press_and_scroll() {
        assert_eq!(a("press Ctrl+Shift+T"), Action::Press { keys: vec!["ctrl".into(), "shift".into(), "t".into()] });
        assert_eq!(a("scroll 300"), Action::Scroll { target: None, dy: 300 });
        assert_eq!(a("scroll #3 -200"), Action::Scroll { target: Some(Target::Id { id: 3 }), dy: -200 });
    }

    #[test]
    fn skill_args() {
        assert_eq!(
            a(r#"skill "send-email" to="ravi@x.com" subject="Weekly report""#),
            Action::Skill {
                name: "send-email".into(),
                args: vec![("to".into(), "ravi@x.com".into()), ("subject".into(), "Weekly report".into())]
            }
        );
    }

    #[test]
    fn expectations() {
        assert_eq!(
            parse_line(r#"expect window "Outlook""#).unwrap(),
            Line::Expect(Expectation::Window { contains: "Outlook".into() })
        );
        assert_eq!(
            parse_line(r#"expect gone "Send" button"#).unwrap(),
            Line::Expect(Expectation::Gone { name: "Send".into(), role: Some("button".into()) })
        );
        assert_eq!(
            parse_line(r#"expect value #4 "ravi""#).unwrap(),
            Line::Expect(Expectation::Value { target: Target::Id { id: 4 }, contains: "ravi".into() })
        );
    }

    #[test]
    fn lenient_and_errors() {
        assert_eq!(parse_line("   "), Err(ParseError::Empty));
        assert_eq!(parse_line("// thinking"), Err(ParseError::Empty));
        assert_eq!(a("- wait 99999"), Action::Wait { ms: 10_000 });
        assert!(matches!(parse_line("fly away"), Err(ParseError::Unknown(_))));
        assert!(parse_line(r#"type "unclosed"#).is_err());
        assert!(parse_line("wait 5 extra").is_err());
    }

    #[test]
    fn foreground_classes() {
        assert!(a("click #1").needs_foreground());
        assert!(!a(r#"invoke "OK""#).needs_foreground());
        assert!(!a(r#"set #2 "x""#).needs_foreground());
    }
}
