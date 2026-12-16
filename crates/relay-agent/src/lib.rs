//! The agent: turns a request into actions on a [`Desktop`], fast.
//!
//! The model streams a plan, with `expect` lines after steps that change the
//! screen. Each action runs as soon as its line is complete; expectations are
//! checked locally against UI snapshots, so the model is called again only on
//! a surprise, not after every step.

pub mod agent;
pub mod fake;
pub mod hub;
pub mod prompt;
pub mod skills;

use anyhow::Result;
use async_trait::async_trait;
use relay_core::plan::Button;
use relay_core::{Element, Snapshot};
use relay_llm::Image;

pub use agent::{Agent, AgentConfig, RunResult};
pub use hub::{Event, Hub};
pub use skills::SkillStore;

/// A screenshot and how its pixels map to the screen: `screen = origin + px / scale`.
#[derive(Clone, Debug)]
pub struct Shot {
    pub image: Image,
    pub origin_x: i32,
    pub origin_y: i32,
    pub scale: f32,
}

impl Shot {
    pub fn to_screen(&self, x: i32, y: i32) -> (i32, i32) {
        (
            self.origin_x + (x as f32 / self.scale).round() as i32,
            self.origin_y + (y as f32 / self.scale).round() as i32,
        )
    }
}

/// Low-level operations. Element ops carry the element from the latest
/// snapshot; its id, automation id and rect let the platform find it again.
#[derive(Clone, Debug)]
pub enum Op {
    Click { x: i32, y: i32, button: Button, count: u8 },
    Invoke { el: Element },
    Set { el: Element, text: String },
    Focus { el: Element },
    Type { text: String },
    Keys { keys: Vec<String> },
    Scroll { el: Option<Element>, at: Option<(i32, i32)>, dy: i32 },
    Open { what: String },
    Shell { command: String },
}

impl Op {
    /// Needs the real mouse or keyboard (and so the window in front).
    pub fn foreground(&self) -> bool {
        matches!(self, Op::Click { .. } | Op::Type { .. } | Op::Keys { .. } | Op::Scroll { el: None, .. })
    }
}

/// What the agent drives. One instance per task, so parallel tasks each work
/// in their own window.
#[async_trait]
pub trait Desktop: Send + Sync {
    /// Elements of this task's window (the foreground window until bound).
    async fn snapshot(&self) -> Result<Snapshot>;
    /// Screenshot of that window, for vision models.
    async fn screenshot(&self) -> Result<Option<Shot>>;
    /// Run one operation; `Shell` returns its output.
    async fn perform(&self, op: &Op) -> Result<Option<String>>;
    /// Bind this task to the current foreground window (after `open`).
    async fn bind_foreground(&self) -> Result<()> {
        Ok(())
    }
    /// Bring this task's window to the front, before mouse or keyboard ops.
    async fn activate(&self) -> Result<()> {
        Ok(())
    }
}
