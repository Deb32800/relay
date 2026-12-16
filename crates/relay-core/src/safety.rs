//! Which actions run straight away, which need the user's approval (on the PC
//! or with one tap on the phone), and which never run.

use crate::plan::Action;
use crate::snapshot::{norm, Element};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    Confirm { reason: String },
    Block { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    /// Ask before anything that sends, deletes, pays, posts or runs commands.
    #[default]
    Careful,
    /// Only blocked actions stop; everything else runs. For trusted skills.
    Trusted,
}

const RISKY_WORDS: &[&str] = &[
    "send",
    "delete",
    "remove",
    "discard",
    "pay",
    "buy",
    "purchase",
    "order",
    "checkout",
    "check out",
    "submit",
    "post",
    "publish",
    "tweet",
    "transfer",
    "withdraw",
    "sign",
    "uninstall",
    "format",
    "erase",
    "empty trash",
    "empty recycle",
    "reset",
    "unsubscribe",
    "accept",
    "approve",
    "share",
    "merge",
    "deploy",
];

const CHAT_FIELDS: &[&str] = &["message", "chat", "reply", "comment", "compose", "write a", "type a", "post"];

const BLOCKED_SHELL: &[&str] = &[
    "format ",
    "format-volume",
    "diskpart",
    "bcdedit",
    "cipher /w",
    "rd /s /q c:\\",
    "remove-item -recurse -force c:\\",
    "rm -rf /",
    "del /s /q c:\\",
    "reg delete hklm",
    "vssadmin delete",
    "wbadmin delete",
    "clear-disk",
    "invoke-expression (new-object",
    "iex (iwr",
    "iex(iwr",
    "set-mppreference -disable",
    "netsh advfirewall set allprofiles state off",
];

const RUNNABLE_EXT: &[&str] = &[".exe", ".bat", ".cmd", ".ps1", ".vbs", ".js", ".msi", ".scr", ".lnk", ".reg", ".hta"];

fn risky_name(name: &str) -> Option<&'static str> {
    let n = norm(name);
    RISKY_WORDS.iter().copied().find(|w| {
        n == *w || n.starts_with(&format!("{w} ")) || n.ends_with(&format!(" {w}")) || n.contains(&format!(" {w} "))
    })
}

/// Judge an action. `target` is the element it lands on, if known; `focused`
/// the element with keyboard focus (for `press return` in a chat box).
pub fn judge(action: &Action, target: Option<&Element>, focused: Option<&Element>, policy: Policy) -> Verdict {
    let v = raw_judge(action, target, focused);
    match (policy, v) {
        (Policy::Trusted, Verdict::Confirm { .. }) => Verdict::Allow,
        (_, v) => v,
    }
}

fn raw_judge(action: &Action, target: Option<&Element>, focused: Option<&Element>) -> Verdict {
    let confirm = |r: String| Verdict::Confirm { reason: r };
    match action {
        Action::Shell { command } => {
            let c = norm(command);
            if let Some(b) = BLOCKED_SHELL.iter().find(|b| c.contains(&norm(b))) {
                return Verdict::Block { reason: format!("refused: command contains {b:?}") };
            }
            confirm(format!("Run this command? {command}"))
        }
        Action::Click { .. } | Action::Invoke { .. } => {
            match target.and_then(|t| risky_name(&t.name).map(|w| (t, w))) {
                Some((t, w)) => confirm(format!("{} \"{}\" ({w})", t.role, t.name)),
                None => Verdict::Allow,
            }
        }
        Action::Set { .. } | Action::Type { .. } => {
            let field = target.or(focused);
            match field {
                Some(f) if f.secret => confirm(format!("Type into the password field \"{}\"?", f.name)),
                _ => Verdict::Allow,
            }
        }
        Action::Press { keys } => {
            let has = |k: &str| keys.iter().any(|x| x == k);
            if has("shift") && (has("delete") || has("del")) {
                return confirm("Permanently delete (Shift+Delete)?".into());
            }
            if (has("enter") || has("return")) && keys.len() <= 2 {
                if let Some(f) = focused {
                    let n = norm(&f.name);
                    if CHAT_FIELDS.iter().any(|w| n.contains(w)) {
                        return confirm(format!("Press Enter in \"{}\" (this may send it)?", f.name));
                    }
                }
            }
            Verdict::Allow
        }
        Action::Open { what } => {
            let w = what.to_lowercase();
            let path_like = w.contains('\\') || w.contains('/') && !w.starts_with("http");
            if path_like && RUNNABLE_EXT.iter().any(|e| w.ends_with(e)) {
                return confirm(format!("Run the program {what}?"));
            }
            if w.starts_with("file:") || w.starts_with("javascript:") {
                return Verdict::Block { reason: format!("refused to open {what}") };
            }
            Verdict::Allow
        }
        _ => Verdict::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{parse_line, Line};

    fn act(s: &str) -> Action {
        match parse_line(s).unwrap() {
            Line::Act(a) => a,
            _ => panic!(),
        }
    }
    fn el(role: &str, name: &str) -> Element {
        Element { role: role.into(), name: name.into(), enabled: true, ..Default::default() }
    }

    #[test]
    fn send_needs_confirm_unless_trusted() {
        let a = act(r#"invoke "Send" button"#);
        let t = el("button", "Send");
        assert!(matches!(judge(&a, Some(&t), None, Policy::Careful), Verdict::Confirm { .. }));
        assert_eq!(judge(&a, Some(&t), None, Policy::Trusted), Verdict::Allow);
        assert_eq!(judge(&a, Some(&el("button", "Sender filter")), None, Policy::Careful), Verdict::Allow);
    }

    #[test]
    fn shell_rules() {
        assert!(matches!(judge(&act(r#"shell "Get-Date""#), None, None, Policy::Trusted), Verdict::Allow));
        assert!(matches!(judge(&act(r#"shell "Get-Date""#), None, None, Policy::Careful), Verdict::Confirm { .. }));
        assert!(matches!(
            judge(&act(r#"shell "Format-Volume -DriveLetter C""#), None, None, Policy::Trusted),
            Verdict::Block { .. }
        ));
    }

    #[test]
    fn enter_in_chat() {
        let f = el("edit", "Type a message");
        assert!(matches!(judge(&act("press enter"), None, Some(&f), Policy::Careful), Verdict::Confirm { .. }));
        assert_eq!(judge(&act("press enter"), None, Some(&el("edit", "Search")), Policy::Careful), Verdict::Allow);
    }

    #[test]
    fn open_programs() {
        assert_eq!(judge(&act(r#"open "https://news.ycombinator.com""#), None, None, Policy::Careful), Verdict::Allow);
        assert!(matches!(
            judge(&act(r#"open "C:\Users\me\Downloads\setup.exe""#), None, None, Policy::Careful),
            Verdict::Confirm { .. }
        ));
    }
}
