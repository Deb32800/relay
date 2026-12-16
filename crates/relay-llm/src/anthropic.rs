//! Anthropic Messages API, streaming, over raw HTTP (there is no official Rust SDK).
//!
//! - The system prompt is marked for prompt caching, so turns after the first
//!   skip re-reading it (lower time to first token, lower cost).
//! - Effort defaults to `low` (`RELAY_ANTHROPIC_EFFORT` to change): plan lines
//!   are short and speed matters more than long deliberation.
//! - On models that support it, refused requests are retried server-side on a
//!   fallback model (`fallbacks: "default"`); set `RELAY_ANTHROPIC_FALLBACKS=0` to turn off.

use crate::sse::{check_status, for_each_data};
use crate::{Provider, Request, TextStream};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::mpsc;

const API: &str = "https://api.anthropic.com/v1/messages";
const VERSION: &str = "2023-06-01";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const FALLBACK_MODELS: &[&str] =
    &["claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5", "claude-fable-5-1", "claude-fable-5-2"];

pub struct Anthropic {
    model: String,
    key: String,
    http: reqwest::Client,
}

impl Anthropic {
    pub fn new(model: String, key: String) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("http client");
        Self { model, key, http }
    }

    fn fallbacks(&self) -> bool {
        FALLBACK_MODELS.contains(&self.model.as_str())
            && std::env::var("RELAY_ANTHROPIC_FALLBACKS").map(|v| v != "0").unwrap_or(true)
    }

    pub fn payload(&self, req: &Request) -> Value {
        let mut content: Vec<Value> = req
            .images
            .iter()
            .map(|i| json!({"type": "image", "source": {"type": "base64", "media_type": i.mime, "data": i.b64()}}))
            .collect();
        content.push(json!({"type": "text", "text": req.user}));
        let effort = std::env::var("RELAY_ANTHROPIC_EFFORT").unwrap_or_else(|_| "low".into());
        let mut p = json!({
            "model": self.model,
            "max_tokens": req.max_tokens.max(4096),
            "stream": true,
            "system": [{"type": "text", "text": req.system, "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": content}],
            "output_config": {"effort": effort},
        });
        if self.fallbacks() {
            p["fallbacks"] = json!("default");
        }
        p
    }
}

#[async_trait]
impl Provider for Anthropic {
    fn name(&self) -> String {
        format!("anthropic:{}", self.model)
    }
    fn supports_images(&self) -> bool {
        true
    }
    async fn stream(&self, req: Request) -> Result<TextStream> {
        let mut rb = self
            .http
            .post(API)
            .header("x-api-key", &self.key)
            .header("anthropic-version", VERSION)
            .json(&self.payload(&req));
        if self.fallbacks() {
            rb = rb.header("anthropic-beta", FALLBACK_BETA);
        }
        let resp = rb.send().await.map_err(|e| anyhow!("anthropic: {e}"))?;
        let resp = check_status(resp, "anthropic").await?;
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let res = for_each_data(resp, |data| {
                let v: Value = match serde_json::from_str(data) {
                    Ok(v) => v,
                    Err(_) => return Ok(true),
                };
                match v.get("type").and_then(Value::as_str) {
                    Some("content_block_delta") => {
                        if v.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta") {
                            if let Some(t) = v.pointer("/delta/text").and_then(Value::as_str) {
                                if tx.send(Ok(t.to_string())).is_err() {
                                    return Ok(false);
                                }
                            }
                        }
                    }
                    Some("message_delta") => {
                        if v.pointer("/delta/stop_reason").and_then(Value::as_str) == Some("refusal") {
                            let why = v
                                .pointer("/delta/stop_details/explanation")
                                .and_then(Value::as_str)
                                .unwrap_or("the model declined this request");
                            return Err(anyhow!("refused: {why}"));
                        }
                    }
                    Some("message_stop") => return Ok(false),
                    Some("error") => return Err(anyhow!("anthropic: {}", v["error"])),
                    _ => {}
                }
                Ok(true)
            })
            .await;
            if let Err(e) = res {
                let _ = tx.send(Err(e));
            }
        });
        Ok(rx)
    }
}
