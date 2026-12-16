//! The hub connects tasks with whoever is watching (terminal, phone): it
//! broadcasts events, and holds approvals and questions until someone answers.

use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Started {
        task: String,
        text: String,
    },
    Thinking {
        task: String,
        turn: u32,
        model: String,
    },
    Acted {
        task: String,
        text: String,
        ms: u64,
    },
    /// An expectation confirmed locally, with no model call.
    Checked {
        task: String,
        text: String,
        ms: u64,
    },
    /// Reality differed from the plan; the model is asked again.
    Surprise {
        task: String,
        why: String,
    },
    Say {
        task: String,
        text: String,
    },
    Ask {
        task: String,
        id: String,
        text: String,
    },
    Approval {
        task: String,
        id: String,
        reason: String,
    },
    Resolved {
        id: String,
        ok: bool,
    },
    Done {
        task: String,
        summary: String,
        model_calls: u32,
        actions: u32,
        checks: u32,
        ms: u64,
    },
    Failed {
        task: String,
        error: String,
    },
}

enum Pending {
    Approval(oneshot::Sender<bool>),
    Question(oneshot::Sender<String>),
}

#[derive(Clone)]
pub struct Hub {
    tx: broadcast::Sender<Event>,
    pending: Arc<Mutex<HashMap<String, Pending>>>,
    /// Approve without asking (`--yes`). Blocked actions still never run.
    pub auto_approve: bool,
    pub timeout: Duration,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(1024).0,
            pending: Default::default(),
            auto_approve: false,
            timeout: Duration::from_secs(180),
        }
    }
}

fn short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

impl Hub {
    pub fn new(auto_approve: bool) -> Self {
        Self { auto_approve, ..Default::default() }
    }

    pub fn emit(&self, e: Event) {
        let _ = self.tx.send(e);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    /// Wait for the user's yes; no or timeout means no.
    pub async fn approve(&self, task: &str, reason: &str) -> bool {
        if self.auto_approve {
            return true;
        }
        let id = short_id();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), Pending::Approval(tx));
        self.emit(Event::Approval { task: task.into(), id: id.clone(), reason: reason.into() });
        let ok = matches!(tokio::time::timeout(self.timeout, rx).await, Ok(Ok(true)));
        self.pending.lock().unwrap().remove(&id);
        ok
    }

    pub async fn ask(&self, task: &str, text: &str) -> Option<String> {
        let id = short_id();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), Pending::Question(tx));
        self.emit(Event::Ask { task: task.into(), id: id.clone(), text: text.into() });
        let ans = tokio::time::timeout(self.timeout, rx).await.ok().and_then(Result::ok);
        self.pending.lock().unwrap().remove(&id);
        ans
    }

    /// Answer an approval (`yes`/`no`) or a question (any text). First answer wins.
    pub fn answer(&self, id: &str, text: &str) -> bool {
        let Some(p) = self.pending.lock().unwrap().remove(id) else { return false };
        match p {
            Pending::Approval(tx) => {
                let ok = matches!(text.trim().to_lowercase().as_str(), "y" | "yes" | "ok" | "approve" | "true");
                self.emit(Event::Resolved { id: id.into(), ok });
                tx.send(ok).is_ok()
            }
            Pending::Question(tx) => tx.send(text.to_string()).is_ok(),
        }
    }

    /// The most recent pending id, so a bare "yes" in the terminal answers it.
    pub fn any_pending(&self) -> Option<String> {
        self.pending.lock().unwrap().keys().next().cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn next_approval(rx: &mut broadcast::Receiver<Event>) -> String {
        loop {
            if let Event::Approval { id, .. } = rx.recv().await.unwrap() {
                return id;
            }
        }
    }

    #[tokio::test]
    async fn approve_and_deny() {
        let hub = Hub::default();
        let mut rx = hub.subscribe();
        let h = hub.clone();
        let t = tokio::spawn(async move { h.approve("t", "Send?").await });
        let id = next_approval(&mut rx).await;
        assert!(hub.answer(&id, "yes"));
        assert!(t.await.unwrap());

        let h = hub.clone();
        let t = tokio::spawn(async move { h.approve("t", "Delete?").await });
        let id = next_approval(&mut rx).await;
        hub.answer(&id, "no");
        assert!(!t.await.unwrap());
    }
}
