//! Minimal server-sent-events reader: yields each `data:` payload.

use anyhow::{bail, Result};
use futures_util::StreamExt;

pub async fn check_status(resp: reqwest::Response, who: &str) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    let body: String = body.chars().take(500).collect();
    bail!("{who} returned HTTP {status}: {body}")
}

/// Calls `on_data` with each event's data payload until the stream ends or
/// `on_data` returns false.
pub async fn for_each_data<F>(resp: reqwest::Response, mut on_data: F) -> Result<()>
where
    F: FnMut(&str) -> Result<bool>,
{
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        buf.extend_from_slice(&chunk?);
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(data) = line.strip_prefix("data:") {
                let data = data.trim_start();
                if data == "[DONE]" {
                    return Ok(());
                }
                if !on_data(data)? {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}
