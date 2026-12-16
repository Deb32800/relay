//! The agent loop.
//!
//! One turn = one model call. The reply streams in; each action runs as soon
//! as its line and its `expect` lines are complete. Expectations are polled
//! against fresh snapshots; when they hold, the plan continues with no model
//! call. A failed expectation, a missing element or a user answer ends the
//! turn and the model replans from the new screen.

use crate::hub::{Event, Hub};
use crate::prompt::{self, Turn};
use crate::skills::SkillStore;
use crate::{Desktop, Op, Shot};
use anyhow::{bail, Result};
use relay_core::expect::{check_all, resolve, Outcome};
use relay_core::plan::{parse_line, Action, Line, ParseError, Target};
use relay_core::safety::{judge, Policy, Verdict};
use relay_core::skill::{render_action, render_expect, Recorder};
use relay_core::{Element, Expectation, Snapshot};
use relay_llm::{Provider, Request};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vision {
    /// Screenshot only when the element list is thin or after a surprise.
    Auto,
    Always,
    Never,
}

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub max_turns: u32,
    /// How long an expectation may take to come true.
    pub check_timeout: Duration,
    pub poll: Duration,
    /// Settle time after a step with no expectation.
    pub settle: Duration,
    pub policy: Policy,
    pub vision: Vision,
    pub max_tokens: u32,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_turns: 15,
            check_timeout: Duration::from_secs(6),
            poll: Duration::from_millis(40),
            settle: Duration::from_millis(350),
            policy: Policy::Careful,
            vision: Vision::Auto,
            max_tokens: 2048,
        }
    }
}

#[derive(Debug)]
pub struct RunResult {
    pub ok: bool,
    pub summary: String,
    pub model_calls: u32,
    pub actions: u32,
    pub checks: u32,
    pub ms: u64,
    /// The successful steps, ready to save as a skill.
    pub recorder: Recorder,
}

pub struct Agent {
    pub provider: Arc<dyn Provider>,
    pub hub: Hub,
    pub skills: SkillStore,
    pub cfg: AgentConfig,
    /// Shared by parallel tasks: only one may use the mouse and keyboard at a time.
    pub foreground: Arc<tokio::sync::Mutex<()>>,
}

/// How a step ended.
enum Flow {
    Next,
    /// End this turn and ask the model again, with a reason.
    Replan(String),
    Done(String),
    Stop(String),
}

struct Run<'a> {
    id: String,
    desktop: &'a dyn Desktop,
    stop: Arc<AtomicBool>,
    history: Vec<String>,
    notes: Vec<String>,
    /// The snapshot the model saw this turn (its `#N` ids refer to it).
    origin: Snapshot,
    /// The freshest snapshot.
    latest: Snapshot,
    shot: Option<Shot>,
    model_calls: u32,
    actions: u32,
    checks: u32,
    recorder: Recorder,
}

impl Agent {
    pub fn new(provider: Arc<dyn Provider>, hub: Hub, skills: SkillStore, cfg: AgentConfig) -> Self {
        Self { provider, hub, skills, cfg, foreground: Default::default() }
    }

    /// Run one task to the end. Set `stop` to abort between steps.
    pub async fn run(&self, task: &str, desktop: &dyn Desktop, stop: Arc<AtomicBool>) -> Result<RunResult> {
        let t0 = Instant::now();
        let id = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
        self.hub.emit(Event::Started { task: id.clone(), text: task.into() });
        let snap = desktop.snapshot().await?;
        let mut run = Run {
            id: id.clone(),
            desktop,
            stop,
            history: vec![],
            notes: vec![],
            origin: snap.clone(),
            latest: snap,
            shot: None,
            model_calls: 0,
            actions: 0,
            checks: 0,
            recorder: Recorder::default(),
        };
        let result = self.drive(task, &mut run).await;
        let ms = t0.elapsed().as_millis() as u64;
        let (ok, summary) = match result {
            Ok((ok, s)) => (ok, s),
            Err(e) => {
                self.hub.emit(Event::Failed { task: id.clone(), error: format!("{e:#}") });
                return Err(e);
            }
        };
        if ok {
            self.hub.emit(Event::Done {
                task: id,
                summary: summary.clone(),
                model_calls: run.model_calls,
                actions: run.actions,
                checks: run.checks,
                ms,
            });
        } else {
            self.hub.emit(Event::Failed { task: id, error: summary.clone() });
        }
        Ok(RunResult {
            ok,
            summary,
            model_calls: run.model_calls,
            actions: run.actions,
            checks: run.checks,
            ms,
            recorder: run.recorder,
        })
    }

    async fn drive(&self, task: &str, run: &mut Run<'_>) -> Result<(bool, String)> {
        let mut surprise: Option<String> = None;
        for turn in 1..=self.cfg.max_turns {
            run.origin = run.desktop.snapshot().await?;
            run.latest = run.origin.clone();
            let want_image = match self.cfg.vision {
                Vision::Never => false,
                Vision::Always => true,
                Vision::Auto => run.origin.elements.len() < 12 || surprise.is_some(),
            } && self.provider.supports_images();
            run.shot = if want_image { run.desktop.screenshot().await? } else { None };

            let user = prompt::user_message(&Turn {
                task,
                history: &run.history,
                notes: &run.notes,
                skills: &self.skills.signatures(),
                snapshot: &run.origin,
                surprise: surprise.as_deref(),
                has_image: run.shot.is_some(),
            });
            let req = Request {
                system: prompt::SYSTEM.into(),
                user,
                images: run.shot.iter().map(|s| s.image.clone()).collect(),
                max_tokens: self.cfg.max_tokens,
            };
            self.hub.emit(Event::Thinking { task: run.id.clone(), turn, model: self.provider.name() });
            run.model_calls += 1;
            let mut rx = self.provider.stream(req).await?;

            let mut buf = String::new();
            let mut pending: Option<(Action, Vec<Expectation>)> = None;
            let mut flow = Flow::Next;
            let mut ended = false;
            'stream: while !ended {
                match rx.recv().await {
                    Some(chunk) => buf.push_str(&chunk?),
                    None => {
                        ended = true;
                        buf.push('\n');
                    }
                }
                while let Some(nl) = buf.find('\n') {
                    let line: String = buf.drain(..=nl).collect();
                    match parse_line(&line) {
                        Ok(Line::Act(a)) => {
                            if let Some((pa, pe)) = pending.replace((a, vec![])) {
                                flow = self.exec(run, pa, pe).await?;
                                if !matches!(flow, Flow::Next) {
                                    break 'stream;
                                }
                            }
                        }
                        Ok(Line::Expect(e)) => match &mut pending {
                            Some((_, es)) => es.push(e),
                            None => tracing::debug!("expect with no action: {line}"),
                        },
                        Err(ParseError::Empty) => {}
                        Err(e) => {
                            // Run what we have, then tell the model its line was invalid.
                            if let Some((pa, pe)) = pending.take() {
                                flow = self.exec(run, pa, pe).await?;
                                if !matches!(flow, Flow::Next) {
                                    break 'stream;
                                }
                            }
                            flow = Flow::Replan(format!("could not run {:?}: {e}", line.trim()));
                            break 'stream;
                        }
                    }
                }
            }
            if matches!(flow, Flow::Next) {
                if let Some((pa, pe)) = pending.take() {
                    flow = self.exec(run, pa, pe).await?;
                }
            }
            drop(rx); // stops the download if we left mid-reply

            match flow {
                Flow::Done(s) => return Ok((true, s)),
                Flow::Stop(s) => return Ok((false, s)),
                Flow::Replan(why) => {
                    self.hub.emit(Event::Surprise { task: run.id.clone(), why: why.clone() });
                    run.history.push(format!("! {why}"));
                    surprise = Some(why);
                }
                Flow::Next => surprise = None, // the plan ran out; look again
            }
        }
        Ok((false, format!("stopped after {} model calls without finishing", self.cfg.max_turns)))
    }

    async fn exec(&self, run: &mut Run<'_>, action: Action, expects: Vec<Expectation>) -> Result<Flow> {
        if run.stop.load(Ordering::Relaxed) {
            return Ok(Flow::Stop("stopped by the user".into()));
        }
        let Action::Skill { name, args } = &action else {
            return self.step(run, action, expects).await;
        };
        let Some(skill) = self.skills.get(name) else {
            return Ok(Flow::Replan(format!("there is no skill {name:?}")));
        };
        let steps = match skill.instantiate(args) {
            Ok(s) => s,
            Err(e) => return Ok(Flow::Replan(format!("skill {name}: {e}"))),
        };
        run.history.push(format!("skill {name} started"));
        for (i, s) in steps.into_iter().enumerate() {
            if matches!(s.action, Action::Skill { .. }) {
                return Ok(Flow::Replan(format!("skill {name} calls another skill; not allowed")));
            }
            // Skill steps refer to elements by name, resolved against the live screen.
            run.origin = run.latest.clone();
            match self.step(run, s.action, s.expect).await? {
                Flow::Next => {}
                Flow::Replan(why) => return Ok(Flow::Replan(format!("skill {name} step {}: {why}", i + 1))),
                other => return Ok(other),
            }
        }
        run.history.push(format!("skill {name} finished"));
        Ok(Flow::Next)
    }

    /// Run one action and confirm its expectations.
    async fn step(&self, run: &mut Run<'_>, action: Action, expects: Vec<Expectation>) -> Result<Flow> {
        let line = render_action(&action);
        let id = run.id.clone();
        match &action {
            Action::Say { text } => {
                self.hub.emit(Event::Say { task: id, text: text.clone() });
                run.history.push(line);
                return Ok(Flow::Next);
            }
            Action::Note { text } => {
                run.notes.push(text.clone());
                return Ok(Flow::Next);
            }
            Action::Wait { ms } => {
                tokio::time::sleep(Duration::from_millis(*ms as u64)).await;
                run.latest = run.desktop.snapshot().await?;
                return Ok(Flow::Next);
            }
            Action::Done { summary } => return Ok(Flow::Done(summary.clone())),
            Action::Ask { text } => {
                return Ok(match self.hub.ask(&id, text).await {
                    Some(ans) => {
                        run.history.push(format!("asked {text:?}; the user answered {ans:?}"));
                        Flow::Replan(format!("the user answered {ans:?}"))
                    }
                    None => Flow::Stop(format!("no answer to {text:?}")),
                });
            }
            _ => {}
        }

        // Resolve the target against the freshest screen.
        let target = action_target(&action);
        let el: Option<Element> = match target {
            Some(t) => match resolve(t, &run.origin, &run.latest) {
                Some(e) => Some(e.clone()),
                None if matches!(t, Target::Point { .. }) => None,
                None => {
                    // The screen may have moved on since the last snapshot; look once more.
                    run.latest = run.desktop.snapshot().await?;
                    match resolve(t, &run.origin, &run.latest) {
                        Some(e) => Some(e.clone()),
                        None => return Ok(Flow::Replan(format!("{line}: element not on screen"))),
                    }
                }
            },
            None => None,
        };

        match judge(&action, el.as_ref(), run.latest.focused(), self.cfg.policy) {
            Verdict::Allow => {}
            Verdict::Block { reason } => return Ok(Flow::Replan(format!("{line}: {reason}"))),
            Verdict::Confirm { reason } => {
                if !self.hub.approve(&id, &reason).await {
                    return Ok(Flow::Stop(format!("you declined: {reason}")));
                }
            }
        }

        let op = match to_op(&action, el.clone(), run.shot.as_ref()) {
            Ok(op) => op,
            Err(e) => return Ok(Flow::Replan(format!("{line}: {e}"))),
        };
        let before = run.latest.clone();
        let t = Instant::now();
        let output = match self.perform(run.desktop, &op).await {
            Ok(o) => o,
            Err(e) => match (&op, el.as_ref()) {
                // No UI Automation pattern? Fall back to a real click.
                (Op::Invoke { .. }, Some(e2)) if !e2.rect.is_empty() => {
                    let (x, y) = e2.rect.center();
                    let click = Op::Click { x, y, button: Default::default(), count: 1 };
                    match self.perform(run.desktop, &click).await {
                        Ok(o) => o,
                        Err(e) => return Ok(Flow::Replan(format!("{line}: {e:#}"))),
                    }
                }
                _ => return Ok(Flow::Replan(format!("{line}: {e:#}"))),
            },
        };
        run.actions += 1;
        self.hub.emit(Event::Acted { task: id.clone(), text: line.clone(), ms: t.elapsed().as_millis() as u64 });

        let mut entry = line.clone();
        if let Some(out) = output {
            let out: String = out.chars().take(2000).collect();
            entry.push_str(&format!("\n  output: {out}"));
        }

        if expects.is_empty() {
            self.settle(run).await?;
        } else {
            let deadline = Instant::now() + self.cfg.check_timeout;
            loop {
                run.latest = run.desktop.snapshot().await?;
                match check_all(&expects, &run.origin, &before, &run.latest) {
                    Outcome::Met => {
                        run.checks += expects.len() as u32;
                        let text = expects.iter().map(render_expect).collect::<Vec<_>>().join("; ");
                        self.hub.emit(Event::Checked { task: id.clone(), text, ms: t.elapsed().as_millis() as u64 });
                        entry.push_str(" (confirmed)");
                        break;
                    }
                    Outcome::NotYet(why) if Instant::now() >= deadline => {
                        run.history.push(entry);
                        return Ok(Flow::Replan(format!("after {line}: {why}")));
                    }
                    Outcome::NotYet(_) => tokio::time::sleep(self.cfg.poll).await,
                }
            }
        }
        if matches!(action, Action::Open { .. }) {
            run.desktop.bind_foreground().await?;
        }
        run.recorder.record(&action, &expects, &run.origin);
        run.history.push(entry);
        Ok(Flow::Next)
    }

    async fn perform(&self, desktop: &dyn Desktop, op: &Op) -> Result<Option<String>> {
        if op.foreground() {
            let _guard = self.foreground.lock().await;
            desktop.activate().await?;
            desktop.perform(op).await
        } else {
            desktop.perform(op).await
        }
    }

    /// Wait until two snapshots in a row match, or the settle time runs out.
    async fn settle(&self, run: &mut Run<'_>) -> Result<()> {
        let deadline = Instant::now() + self.cfg.settle;
        let mut last = run.latest.fingerprint();
        let mut stable = 0;
        while Instant::now() < deadline && stable < 2 {
            tokio::time::sleep(self.cfg.poll).await;
            run.latest = run.desktop.snapshot().await?;
            let fp = run.latest.fingerprint();
            stable = if fp == last { stable + 1 } else { 0 };
            last = fp;
        }
        Ok(())
    }
}

fn action_target(a: &Action) -> Option<&Target> {
    match a {
        Action::Click { target, .. }
        | Action::Invoke { target }
        | Action::Set { target, .. }
        | Action::Focus { target } => Some(target),
        Action::Scroll { target, .. } => target.as_ref(),
        _ => None,
    }
}

fn point(t: Option<&Target>, shot: Option<&Shot>) -> Option<(i32, i32)> {
    match t {
        Some(Target::Point { x, y }) => Some(shot.map_or((*x, *y), |s| s.to_screen(*x, *y))),
        _ => None,
    }
}

fn to_op(a: &Action, el: Option<Element>, shot: Option<&Shot>) -> Result<Op> {
    let tgt = action_target(a);
    Ok(match a {
        Action::Click { button, count, .. } => {
            let (x, y) = match (&el, point(tgt, shot)) {
                (_, Some(p)) => p,
                (Some(e), None) => e.rect.center(),
                (None, None) => bail!("nothing to click"),
            };
            Op::Click { x, y, button: *button, count: *count }
        }
        Action::Invoke { .. } => match (el, point(tgt, shot)) {
            (Some(e), None) => Op::Invoke { el: e },
            (_, Some((x, y))) => Op::Click { x, y, button: Default::default(), count: 1 },
            (None, None) => bail!("nothing to invoke"),
        },
        Action::Set { text, .. } => {
            Op::Set { el: el.ok_or_else(|| anyhow::anyhow!("no field there"))?, text: text.clone() }
        }
        Action::Focus { .. } => Op::Focus { el: el.ok_or_else(|| anyhow::anyhow!("no element there"))? },
        Action::Type { text } => Op::Type { text: text.clone() },
        Action::Press { keys } => Op::Keys { keys: keys.clone() },
        Action::Scroll { dy, .. } => {
            Op::Scroll { at: point(tgt, shot), el: if point(tgt, shot).is_some() { None } else { el }, dy: *dy }
        }
        Action::Open { what } => Op::Open { what: what.clone() },
        Action::Shell { command } => Op::Shell { command: command.clone() },
        other => bail!("not an operation: {other:?}"),
    })
}
