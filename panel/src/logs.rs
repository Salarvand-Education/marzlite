//! `GET /api/core/logs` websocket, behaving like Marzban's.
//!
//! Sudo only, token in `?token=` (or `Authorization`). Replays the buffered lines, then
//! follows the core across restarts. With `?interval=N` (0 < N <= 10) lines are batched
//! into one frame every N seconds, newline terminated. Marzban closes a rejected socket
//! before accepting it, which clients see as HTTP 403.
use crate::api::{authenticate, App, Query};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use std::time::Duration;
use tokio::sync::broadcast::{self, error::RecvError};

/// Longest a client may take to accept a frame before it is dropped.
const SEND_TIMEOUT: Duration = Duration::from_secs(20);

async fn core_logs(State(app): State<App>, headers: HeaderMap, q: Query, ws: WebSocketUpgrade) -> Response {
    match gate(&app, &headers, &q).await {
        Ok((interval, token, permit)) => ws.max_message_size(4096).max_frame_size(4096).on_upgrade(move |socket| async move {
            let _permit = permit;
            let (recent, live) = app.xray.tail_logs();
            stream(socket, recent, live, interval, app, token).await
        }),
        Err((code, reason)) => (code, Json(json!({ "detail": reason }))).into_response(),
    }
}

async fn gate(app: &App, headers: &HeaderMap, q: &Query) -> Result<(Option<Duration>, String, tokio::sync::OwnedSemaphorePermit), (StatusCode, &'static str)> {
    static SLOTS: std::sync::LazyLock<std::sync::Arc<tokio::sync::Semaphore>> = std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(12)));
    let denied = |reason| (StatusCode::FORBIDDEN, reason);
    let token = q
        .get("token")
        .or_else(|| headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).map(|v| v.strip_prefix("Bearer ").unwrap_or(v)))
        .unwrap_or("");
    let permit = SLOTS.clone().try_acquire_owned().map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Too many log streams"))?;
    if token.is_empty() || token.len() > 4096 { return Err(denied("Unauthorized")); }
    let admin = authenticate(app.clone(), token.to_owned()).await.map_err(|_| denied("Unauthorized"))?;
    if !admin.sudo {
        return Err(denied("You're not allowed"));
    }
    let Some(raw) = q.get("interval") else { return Ok((None, token.to_owned(), permit)) };
    let secs: f64 = raw.parse().map_err(|_| denied("Invalid interval value"))?;
    if !secs.is_finite() || !(0.0..=10.0).contains(&secs) {
        return Err(denied("Interval must be more than 0 and at most 10 seconds"));
    }
    // Floor: tokio panics on a zero period (e.g. interval=1e-12).
    Ok(((secs > 0.0).then(|| Duration::from_secs_f64(secs.max(0.01))), token.to_owned(), permit))
}

async fn send(socket: &mut WebSocket, text: String) -> bool {
    matches!(tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::Text(text.into()))).await, Ok(Ok(())))
}

async fn stream(mut socket: WebSocket, recent: Vec<String>, mut live: broadcast::Receiver<String>, interval: Option<Duration>, app: App, token: String) {
    let mut cache = String::new();
    for line in recent {
        if interval.is_some() {
            cache.push_str(&line);
            cache.push('\n');
        } else if !send(&mut socket, line).await {
            return;
        }
    }
    // The first tick fires at once, which flushes the replayed lines.
    let mut tick = tokio::time::interval(interval.unwrap_or(Duration::from_secs(3600)));
    let mut recheck = tokio::time::interval(Duration::from_secs(30));
    recheck.tick().await;
    loop {
        tokio::select! {
            _ = recheck.tick() => {
                if !authenticate(app.clone(), token.clone()).await.is_ok_and(|a| a.sudo) { break; }
            }
            line = live.recv() => match line {
                Ok(line) if interval.is_some() => {
                    // Bounded: a very chatty core cannot grow this without limit.
                    if cache.len() < 1 << 20 {
                        cache.push_str(&line);
                        cache.push('\n');
                    }
                }
                Ok(line) => if !send(&mut socket, line).await { break },
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            },
            _ = tick.tick() => {
                if !cache.is_empty() && !send(&mut socket, std::mem::take(&mut cache)).await {
                    break;
                }
            }
            incoming = socket.recv() => if !matches!(incoming, Some(Ok(_))) { break },
        }
    }
}

pub fn router() -> Router<App> {
    Router::new().route("/api/core/logs", get(core_logs))
}
