//! A simulated mail app, for tests, demos and benchmarks: no OS, no model.
//! Screen changes land after a delay, like a real app.

use crate::{Desktop, Op, Shot};
use anyhow::{bail, Result};
use async_trait::async_trait;
use relay_core::{Element, Rect, Snapshot};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Screen {
    Desktop,
    Inbox,
    Compose,
}

struct State {
    screen: Screen,
    to: String,
    subject: String,
    body: String,
    sent: Vec<String>,
    /// A screen change that becomes visible at the given time.
    next: Option<(Instant, Screen)>,
}

pub struct FakeMail {
    state: Mutex<State>,
    delay: Duration,
    /// Every operation performed, as text, for assertions.
    pub log: Mutex<Vec<String>>,
}

impl FakeMail {
    pub fn new(delay: Duration) -> Self {
        Self {
            state: Mutex::new(State {
                screen: Screen::Desktop,
                to: String::new(),
                subject: String::new(),
                body: String::new(),
                sent: vec![],
                next: None,
            }),
            delay,
            log: Mutex::new(vec![]),
        }
    }

    pub fn sent(&self) -> Vec<String> {
        self.state.lock().unwrap().sent.clone()
    }

    fn go(&self, s: &mut State, to: Screen) {
        s.next = Some((Instant::now() + self.delay, to));
    }
}

fn el(id: u32, role: &str, name: &str, value: &str, x: i32, y: i32) -> Element {
    Element {
        id,
        role: role.into(),
        name: name.into(),
        value: value.into(),
        automation_id: format!("{role}-{}", name.to_lowercase().replace(' ', "-")),
        rect: Rect { x, y, w: 120, h: 30 },
        enabled: true,
        ..Default::default()
    }
}

#[async_trait]
impl Desktop for FakeMail {
    async fn snapshot(&self) -> Result<Snapshot> {
        let mut s = self.state.lock().unwrap();
        if let Some((at, to)) = s.next {
            if Instant::now() >= at {
                s.screen = to;
                s.next = None;
            }
        }
        let (window, app, elements) = match s.screen {
            Screen::Desktop => ("Desktop", "explorer.exe", vec![el(1, "button", "Start", "", 0, 1050)]),
            Screen::Inbox => {
                let mut v = vec![el(1, "button", "New mail", "", 10, 60), el(2, "edit", "Search mail", "", 300, 60)];
                for (i, subj) in s.sent.iter().enumerate() {
                    v.push(el(10 + i as u32, "listitem", &format!("Sent: {subj}"), "", 10, 120 + 40 * i as i32));
                }
                ("Inbox - Mail", "mail.exe", v)
            }
            Screen::Compose => (
                "New message - Mail",
                "mail.exe",
                vec![
                    el(3, "edit", "To", &s.to, 10, 100),
                    el(4, "edit", "Subject", &s.subject, 10, 140),
                    el(5, "document", "Body", &s.body, 10, 180),
                    el(6, "button", "Send", "", 10, 400),
                    el(7, "button", "Discard", "", 140, 400),
                ],
            ),
        };
        Ok(Snapshot { window: window.into(), app: app.into(), elements, at_ms: 0 })
    }

    async fn screenshot(&self) -> Result<Option<Shot>> {
        Ok(None)
    }

    async fn perform(&self, op: &Op) -> Result<Option<String>> {
        self.log.lock().unwrap().push(format!("{op:?}"));
        let mut s = self.state.lock().unwrap();
        match op {
            Op::Open { what } if what.to_lowercase().contains("mail") => self.go(&mut s, Screen::Inbox),
            Op::Invoke { el } => match (s.screen, el.name.as_str()) {
                (Screen::Inbox, "New mail") => {
                    s.to.clear();
                    s.subject.clear();
                    s.body.clear();
                    self.go(&mut s, Screen::Compose);
                }
                (Screen::Compose, "Send") => {
                    let subj = s.subject.clone();
                    s.sent.push(subj);
                    self.go(&mut s, Screen::Inbox);
                }
                (Screen::Compose, "Discard") => self.go(&mut s, Screen::Inbox),
                (_, n) => bail!("{n:?} does nothing here"),
            },
            Op::Set { el, text } => match el.name.as_str() {
                "To" => s.to = text.clone(),
                "Subject" => s.subject = text.clone(),
                "Body" => s.body = text.clone(),
                n => bail!("{n:?} is not editable"),
            },
            Op::Shell { command } => return Ok(Some(format!("ran {command}"))),
            _ => {}
        }
        Ok(None)
    }
}
