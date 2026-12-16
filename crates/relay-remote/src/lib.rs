//! Phone remote. `relay serve` starts it and prints a QR code; scan it on a
//! phone on the same network (or through Tailscale from anywhere).
//!
//! One WebSocket carries everything: agent events and a live view out, tasks,
//! answers, approvals and stop in. Every request needs the pairing token.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use relay_agent::Hub;
use serde::Deserialize;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

const PAGE: &str = include_str!("phone.html");

/// What the remote can do on the PC; the CLI provides these.
#[derive(Clone)]
pub struct Controls {
    pub hub: Hub,
    pub start_task: Arc<dyn Fn(String) + Send + Sync>,
    pub stop_all: Arc<dyn Fn() + Send + Sync>,
    /// A JPEG of what Relay is working on (blocking; called off the async runtime).
    pub frame: Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>,
}

#[derive(Clone)]
struct AppState {
    token: Arc<String>,
    c: Controls,
}

#[derive(Deserialize)]
struct Auth {
    token: Option<String>,
}

/// Constant-time comparison, so the token cannot be guessed byte by byte.
fn token_ok(expected: &str, given: Option<&str>) -> bool {
    let Some(g) = given else { return false };
    let (a, b) = (expected.as_bytes(), g.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn new_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// The address phones on this network can reach (no packet is sent).
pub fn lan_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("8.8.8.8:80").ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

/// A QR code drawn with block characters, for the terminal.
pub fn qr(text: &str) -> String {
    match qrcode::QrCode::new(text) {
        Ok(code) => code.render::<qrcode::render::unicode::Dense1x2>().quiet_zone(true).build(),
        Err(_) => String::new(),
    }
}

pub async fn serve(addr: SocketAddr, token: String, controls: Controls) -> anyhow::Result<()> {
    let state = AppState { token: Arc::new(token), c: controls };
    let app = Router::new().route("/", get(page)).route("/ws", get(ws)).with_state(state);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn page(State(s): State<AppState>, Query(q): Query<Auth>) -> Response {
    if !token_ok(&s.token, q.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, "Scan the QR code from `relay serve` again.").into_response();
    }
    Html(PAGE).into_response()
}

async fn ws(State(s): State<AppState>, Query(q): Query<Auth>, up: WebSocketUpgrade) -> Response {
    if !token_ok(&s.token, q.token.as_deref()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    up.on_upgrade(move |sock| session(sock, s.c))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum In {
    Task {
        text: String,
    },
    Answer {
        id: String,
        text: String,
    },
    Stop,
    /// Live view on or off (off saves the phone's battery and data).
    View {
        on: bool,
    },
}

async fn session(sock: WebSocket, c: Controls) {
    let (mut tx, mut rx) = sock.split();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    // Agent events out.
    let mut events = c.hub.subscribe();
    let o = out_tx.clone();
    let ev_task = tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(e) => {
                    if o.send(serde_json::to_string(&e).unwrap_or_default()).is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });

    // Live view: about 3 frames a second while on, skipping unchanged frames.
    let view_on = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (v, o, frame) = (view_on.clone(), out_tx.clone(), c.frame.clone());
    let view_task = tokio::spawn(async move {
        let mut last_len = 0usize;
        loop {
            tokio::time::sleep(Duration::from_millis(330)).await;
            if !v.load(std::sync::atomic::Ordering::Relaxed) {
                continue;
            }
            let f = frame.clone();
            let Ok(Some(jpeg)) = tokio::task::spawn_blocking(move || f()).await else { continue };
            if jpeg.len() == last_len {
                continue;
            }
            last_len = jpeg.len();
            let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
            if o.send(format!(r#"{{"type":"frame","jpeg":"{b64}"}}"#)).is_err() {
                break;
            }
        }
    });

    let writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            if tx.send(Message::Text(m)).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = rx.next().await {
        let Message::Text(t) = msg else { continue };
        match serde_json::from_str::<In>(&t) {
            Ok(In::Task { text }) if !text.trim().is_empty() => (c.start_task)(text),
            Ok(In::Answer { id, text }) => {
                c.hub.answer(&id, &text);
            }
            Ok(In::Stop) => (c.stop_all)(),
            Ok(In::View { on }) => view_on.store(on, std::sync::atomic::Ordering::Relaxed),
            _ => {}
        }
    }
    ev_task.abort();
    view_task.abort();
    writer.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_check() {
        assert!(token_ok("abc123", Some("abc123")));
        assert!(!token_ok("abc123", Some("abc124")));
        assert!(!token_ok("abc123", Some("abc")));
        assert!(!token_ok("abc123", None));
    }
}
