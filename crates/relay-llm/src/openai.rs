//! Any OpenAI-compatible `/chat/completions` endpoint, streaming.

use crate::sse::{check_status, for_each_data};
use crate::{Provider, Request, TextStream};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::mpsc;

pub struct OpenAiCompatible {
    vendor: &'static str,
    base: String,
    model: String,
    key: Option<String>,
    vision: bool,
    http: reqwest::Client,
}

impl OpenAiCompatible {
    pub fn new(vendor: &'static str, base: String, model: String, key: Option<String>, vision: bool) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .build()
            .expect("http client");
        Self { vendor, base: base.trim_end_matches('/').into(), model, key, vision, http }
    }

    pub fn payload(&self, req: &Request) -> Value {
        let user: Value = if req.images.is_empty() || !self.vision {
            json!(req.user)
        } else {
            let mut parts: Vec<Value> = req
                .images
                .iter()
                .map(|i| json!({"type": "image_url", "image_url": {"url": format!("data:{};base64,{}", i.mime, i.b64())}}))
                .collect();
            parts.push(json!({"type": "text", "text": req.user}));
            json!(parts)
        };
        json!({
            "model": self.model,
            "stream": true,
            "max_tokens": req.max_tokens,
            "messages": [
                {"role": "system", "content": req.system},
                {"role": "user", "content": user},
            ],
        })
    }
}

#[async_trait]
impl Provider for OpenAiCompatible {
    fn name(&self) -> String {
        format!("{}:{}", self.vendor, self.model)
    }
    fn supports_images(&self) -> bool {
        self.vision
    }
    async fn stream(&self, req: Request) -> Result<TextStream> {
        let mut rb = self.http.post(format!("{}/chat/completions", self.base)).json(&self.payload(&req));
        if let Some(k) = &self.key {
            rb = rb.bearer_auth(k);
        }
        if self.vendor == "openrouter" {
            rb = rb.header("X-Title", "Relay");
        }
        let resp = rb.send().await.map_err(|e| anyhow!("{}: {e}", self.name()))?;
        let resp = check_status(resp, &self.name()).await?;
        let (tx, rx) = mpsc::unbounded_channel();
        let name = self.name();
        tokio::spawn(async move {
            let res = for_each_data(resp, |data| {
                let v: Value = match serde_json::from_str(data) {
                    Ok(v) => v,
                    Err(_) => return Ok(true),
                };
                if let Some(err) = v.get("error") {
                    return Err(anyhow!("{name}: {err}"));
                }
                if let Some(t) = v.pointer("/choices/0/delta/content").and_then(Value::as_str) {
                    if !t.is_empty() && tx.send(Ok(t.to_string())).is_err() {
                        return Ok(false); // receiver gone: stop reading
                    }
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
