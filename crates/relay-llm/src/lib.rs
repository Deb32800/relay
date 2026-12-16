//! Model providers. Every provider streams plain text; the agent parses each
//! complete line as it arrives and acts on it immediately.
//!
//! Pick a model with one string, `provider:model`, or a comma-separated
//! fallback chain (free tiers rate-limit often, so the next one takes over):
//!
//! ```text
//! openrouter:some-vendor/some-model:free
//! gemini:gemini-flash-latest
//! ollama:qwen3-vl
//! anthropic:claude-opus-5-5
//! groq:some-model,ollama:qwen3-vl
//! ```

mod anthropic;
mod openai;
mod sse;

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use std::time::Duration;
use tokio::sync::mpsc;

pub use anthropic::Anthropic;
pub use openai::OpenAiCompatible;

/// A JPEG or PNG image for vision models.
#[derive(Clone, Debug)]
pub struct Image {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

impl Image {
    pub fn b64(&self) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(&self.bytes)
    }
}

/// One model request. `system` must stay byte-identical across a session so
/// providers can cache it; everything that changes goes in `user`.
#[derive(Clone, Debug)]
pub struct Request {
    pub system: String,
    pub user: String,
    pub images: Vec<Image>,
    pub max_tokens: u32,
}

/// Text chunks as they stream in. The channel closes when the reply ends.
pub type TextStream = mpsc::UnboundedReceiver<Result<String>>;

#[async_trait]
pub trait Provider: Send + Sync {
    /// Human-readable `provider:model`.
    fn name(&self) -> String;
    fn supports_images(&self) -> bool;
    async fn stream(&self, req: Request) -> Result<TextStream>;
}

pub type BoxProvider = Box<dyn Provider>;

struct Preset {
    id: &'static str,
    base: &'static str,
    key_env: Option<&'static str>,
}

/// Well-known OpenAI-compatible endpoints. Most have free tiers or run locally.
const PRESETS: &[Preset] = &[
    Preset { id: "openai", base: "https://api.openai.com/v1", key_env: Some("OPENAI_API_KEY") },
    Preset { id: "openrouter", base: "https://openrouter.ai/api/v1", key_env: Some("OPENROUTER_API_KEY") },
    Preset {
        id: "gemini",
        base: "https://generativelanguage.googleapis.com/v1beta/openai",
        key_env: Some("GEMINI_API_KEY"),
    },
    Preset { id: "groq", base: "https://api.groq.com/openai/v1", key_env: Some("GROQ_API_KEY") },
    Preset { id: "deepseek", base: "https://api.deepseek.com/v1", key_env: Some("DEEPSEEK_API_KEY") },
    Preset { id: "mistral", base: "https://api.mistral.ai/v1", key_env: Some("MISTRAL_API_KEY") },
    Preset { id: "together", base: "https://api.together.xyz/v1", key_env: Some("TOGETHER_API_KEY") },
    Preset { id: "cerebras", base: "https://api.cerebras.ai/v1", key_env: Some("CEREBRAS_API_KEY") },
    Preset { id: "ollama", base: "http://localhost:11434/v1", key_env: None },
    Preset { id: "lmstudio", base: "http://localhost:1234/v1", key_env: None },
];

pub fn preset_names() -> Vec<&'static str> {
    let mut v: Vec<_> = PRESETS.iter().map(|p| p.id).collect();
    v.extend(["anthropic", "custom", "script"]);
    v
}

/// Build one provider from `provider:model`.
pub fn from_spec_one(spec: &str) -> Result<BoxProvider> {
    let (vendor, model) =
        spec.split_once(':').ok_or_else(|| anyhow!("model must look like provider:model, got {spec:?}"))?;
    let vendor = vendor.trim().to_lowercase();
    let model = model.trim().to_string();
    if model.is_empty() {
        bail!("missing model name in {spec:?}");
    }
    let vision = std::env::var("RELAY_VISION").map(|v| v != "0").unwrap_or(true);
    match vendor.as_str() {
        "anthropic" | "claude" => {
            let key = std::env::var("ANTHROPIC_API_KEY").map_err(|_| anyhow!("set ANTHROPIC_API_KEY to use {spec}"))?;
            Ok(Box::new(Anthropic::new(model, key)))
        }
        "custom" => {
            let base = std::env::var("RELAY_BASE_URL").map_err(|_| anyhow!("set RELAY_BASE_URL for custom:"))?;
            let key = std::env::var("RELAY_API_KEY").ok();
            Ok(Box::new(OpenAiCompatible::new("custom", base, model, key, vision)))
        }
        "script" => Ok(Box::new(Scripted::from_file(&model)?)),
        v => {
            let p = PRESETS
                .iter()
                .find(|p| p.id == v)
                .ok_or_else(|| anyhow!("unknown provider {v:?}; known: {}", preset_names().join(", ")))?;
            let base = std::env::var(format!("RELAY_{}_BASE_URL", v.to_uppercase())).unwrap_or_else(|_| p.base.into());
            let key = match p.key_env {
                Some(env) => Some(std::env::var(env).map_err(|_| anyhow!("set {env} to use {spec}"))?),
                None => None,
            };
            Ok(Box::new(OpenAiCompatible::new(p.id, base, model, key, vision)))
        }
    }
}

/// Build a provider or a fallback chain from `a:x,b:y`.
pub fn from_spec(spec: &str) -> Result<BoxProvider> {
    let parts: Vec<&str> = spec.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    match parts.len() {
        0 => bail!("no model given"),
        1 => from_spec_one(parts[0]),
        _ => {
            let mut chain = Vec::new();
            let mut errors = Vec::new();
            for p in parts {
                match from_spec_one(p) {
                    Ok(pr) => chain.push(pr),
                    Err(e) => errors.push(format!("{p}: {e}")),
                }
            }
            if chain.is_empty() {
                bail!("no usable model: {}", errors.join("; "));
            }
            Ok(Box::new(Fallback { chain }))
        }
    }
}

/// Tries each provider in order until one starts streaming.
pub struct Fallback {
    chain: Vec<BoxProvider>,
}

#[async_trait]
impl Provider for Fallback {
    fn name(&self) -> String {
        self.chain.iter().map(|p| p.name()).collect::<Vec<_>>().join(",")
    }
    fn supports_images(&self) -> bool {
        self.chain.iter().any(|p| p.supports_images())
    }
    async fn stream(&self, req: Request) -> Result<TextStream> {
        let mut last = anyhow!("empty chain");
        for p in &self.chain {
            let mut r = req.clone();
            if !p.supports_images() {
                r.images.clear();
            }
            match p.stream(r).await {
                Ok(mut rx) => {
                    // Fail over if the first chunk is already an error (rate limit mid-handshake).
                    match rx.recv().await {
                        Some(Err(e)) => {
                            tracing::warn!("{} failed: {e:#}; trying next", p.name());
                            last = e;
                            continue;
                        }
                        first => {
                            let (tx, out) = mpsc::unbounded_channel();
                            tokio::spawn(async move {
                                if let Some(f) = first {
                                    if tx.send(f).is_err() {
                                        return;
                                    }
                                }
                                while let Some(c) = rx.recv().await {
                                    if tx.send(c).is_err() {
                                        return;
                                    }
                                }
                            });
                            return Ok(out);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("{} failed: {e:#}; trying next", p.name());
                    last = e;
                }
            }
        }
        Err(last)
    }
}

/// Replays canned replies from a file (one reply per `---` block). For demos,
/// tests and benchmarks: no key, no network. Optional latency in ms via
/// `RELAY_SCRIPT_LATENCY_MS`.
pub struct Scripted {
    replies: std::sync::Mutex<std::collections::VecDeque<String>>,
    latency: Duration,
}

impl Scripted {
    pub fn new(replies: Vec<String>, latency: Duration) -> Self {
        Self { replies: std::sync::Mutex::new(replies.into()), latency }
    }
    pub fn from_file(path: &str) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| anyhow!("script {path}: {e}"))?;
        let replies = text.split("\n---").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        let ms = std::env::var("RELAY_SCRIPT_LATENCY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        Ok(Self::new(replies, Duration::from_millis(ms)))
    }
}

#[async_trait]
impl Provider for Scripted {
    fn name(&self) -> String {
        "script".into()
    }
    fn supports_images(&self) -> bool {
        false
    }
    async fn stream(&self, _req: Request) -> Result<TextStream> {
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| "done \"script ended\"".into());
        let (tx, rx) = mpsc::unbounded_channel();
        let latency = self.latency;
        tokio::spawn(async move {
            tokio::time::sleep(latency).await;
            for line in reply.lines() {
                if tx.send(Ok(format!("{line}\n"))).is_err() {
                    return;
                }
            }
        });
        Ok(rx)
    }
}

/// Collect a whole reply (for one-shot calls such as naming a skill).
pub async fn complete(p: &dyn Provider, req: Request) -> Result<String> {
    let mut rx = p.stream(req).await?;
    let mut out = String::new();
    while let Some(c) = rx.recv().await {
        out.push_str(&c?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scripted_streams_lines() {
        let p = Scripted::new(vec!["click #1\ndone \"ok\"".into()], Duration::ZERO);
        let req = Request { system: String::new(), user: String::new(), images: vec![], max_tokens: 10 };
        assert_eq!(complete(&p, req.clone()).await.unwrap(), "click #1\ndone \"ok\"\n");
        assert!(complete(&p, req).await.unwrap().contains("script ended"));
    }

    #[test]
    fn spec_errors_are_clear() {
        assert!(from_spec_one("nocolon").is_err());
        assert!(from_spec_one("nosuch:model").err().unwrap().to_string().contains("known"));
        assert!(from_spec_one("ollama:qwen").is_ok());
    }
}
