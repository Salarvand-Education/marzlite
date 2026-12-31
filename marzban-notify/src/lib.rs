//! Webhook and Discord notifications. [`Notify::emit`] never blocks and never
//! fails, so a slow or dead receiver cannot hold up the panel.
mod config;
mod discord;

pub use config::Config;

use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Oldest entries are dropped beyond this, if a receiver stays down.
const QUEUE_CAP: usize = 10_000;
/// Webhook entries per request.
const BATCH: usize = 200;

/// `user` is the API's `UserResponse` JSON (with its `admin` object), `by` the
/// acting admin's JSON.
#[derive(Clone, Debug)]
pub enum Event {
    Created {
        user: Value,
        by: Value,
    },
    Updated {
        user: Value,
        by: Value,
    },
    /// `user` as it was just before deletion.
    Deleted {
        user: Value,
        by: Value,
    },
    /// `user.status` is the new status; `by` is `None` for background jobs.
    Status {
        user: Value,
        by: Option<Value>,
    },
    UsageReset {
        user: Value,
        by: Value,
    },
    ResetByNext {
        user: Value,
    },
    SubRevoked {
        user: Value,
        by: Value,
    },
    UsagePercent {
        user: Value,
        percent: f64,
    },
    DaysLeft {
        user: Value,
        days: i64,
    },
    Login {
        username: String,
        client_ip: String,
        success: bool,
    },
}

/// The admin used for changes made by background jobs.
pub fn system_admin() -> Value {
    json!({"username": "system", "is_sudo": true, "telegram_id": null, "discord_webhook": null, "users_usage": null})
}

fn enabled(c: &Config, e: &Event) -> bool {
    match e {
        Event::Created { .. } => c.user_created,
        Event::Updated { .. } => c.user_updated,
        Event::Deleted { .. } => c.user_deleted,
        Event::Status { .. } => c.status_change,
        Event::UsageReset { .. } | Event::ResetByNext { .. } => c.usage_reset,
        Event::SubRevoked { .. } => c.sub_revoked,
        Event::UsagePercent { .. } => c.usage_percent_reached,
        Event::DaysLeft { .. } => c.days_left_reached,
        Event::Login {
            client_ip, success, ..
        } => c.login && !(*success && c.login_white_list.contains(client_ip)),
    }
}

fn now() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64 / 1000.0
}

/// Exact Discord authority and an unambiguous API path. No redirects, userinfo,
/// port, query, escaping, fragment, or subdomain is accepted.
pub fn valid_discord_url(s: &str) -> bool {
    let tail = ["https://discord.com/api/webhooks/", "https://discordapp.com/api/webhooks/"]
        .into_iter().find_map(|prefix| s.strip_prefix(prefix));
    let Some((id, token)) = tail.and_then(|p| p.split_once('/')) else { return false; };
    (1..=22).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
        && (1..=160).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Marzban's webhook JSON for one event (`None`: not sent to webhooks).
pub fn payload(event: &Event) -> Option<Value> {
    let (action, user, by) = match event {
        Event::Created { user, by } => ("user_created", user, Some(by)),
        Event::Updated { user, by } => ("user_updated", user, Some(by)),
        Event::Deleted { user, by } => ("user_deleted", user, Some(by)),
        Event::Status { user, by } => match user["status"].as_str()? {
            "limited" => ("user_limited", user, None),
            "expired" => ("user_expired", user, None),
            "disabled" => ("user_disabled", user, by.as_ref()),
            "active" => ("user_enabled", user, by.as_ref()),
            _ => return None,
        },
        Event::UsageReset { user, by } => ("data_usage_reset", user, Some(by)),
        Event::ResetByNext { user } => ("data_reset_by_next", user, None),
        Event::SubRevoked { user, by } => ("subscription_revoked", user, Some(by)),
        Event::UsagePercent { user, .. } => ("reached_usage_percent", user, None),
        Event::DaysLeft { user, .. } => ("reached_days_left", user, None),
        Event::Login { .. } => return None,
    };
    let t = now();
    let mut p = json!({"enqueued_at": t, "send_at": t, "tries": 0, "username": user["username"], "action": action});
    if !matches!(event, Event::Deleted { .. }) {
        p["user"] = json!({"username": user["username"], "status": user["status"],
            "data_limit": user["data_limit"], "expire": user["expire"], "used_traffic": user["used_traffic"],
            "data_limit_reset_strategy": user["data_limit_reset_strategy"],
            "admin": {"username": user["admin"]["username"]}});
    }
    match event {
        Event::UsagePercent { percent, .. } => p["used_percent"] = json!(percent),
        Event::DaysLeft { days, .. } => p["days_left"] = json!(days),
        Event::Status { .. } if action == "user_disabled" => p["reason"] = Value::Null,
        _ => {}
    }
    match action {
        "user_limited"
        | "user_expired"
        | "data_reset_by_next"
        | "reached_usage_percent"
        | "reached_days_left" => {}
        _ => p["by"] = by.map(|a| json!({"username": a["username"], "is_sudo": a["is_sudo"]})).unwrap_or(Value::Null),
    }
    Some(p)
}

struct Queued {
    body: Value,
    due: Instant,
}

struct Inner {
    cfg: Config,
    http: reqwest::Client,
    queue: Mutex<VecDeque<Queued>>,
    discord: mpsc::Sender<(String, Value)>,
}

#[derive(Clone)]
pub struct Notify(Arc<Inner>);

impl Notify {
    /// Start the sender tasks. Must run inside a Tokio runtime with rustls'
    /// crypto provider installed (the panel does both).
    pub fn start(cfg: Config) -> Notify {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            // A redirect must not carry the secret somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client");
        let (tx, rx) = mpsc::channel(1000);
        let n = Notify(Arc::new(Inner {
            cfg,
            http: http.clone(),
            queue: Mutex::default(),
            discord: tx,
        }));
        tokio::spawn(discord_sender(http, rx));
        if !n.0.cfg.webhooks.is_empty() {
            let me = n.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(me.0.cfg.interval);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tick.tick().await;
                    me.send_webhooks(false).await;
                }
            });
        }
        n
    }

    pub fn config(&self) -> &Config {
        &self.0.cfg
    }

    pub fn emit(&self, event: Event) {
        let c = &self.0.cfg;
        if !enabled(c, &event) {
            return;
        }
        if !c.webhooks.is_empty() {
            if let Some(body) = payload(&event) {
                let mut q = self.0.queue.lock().unwrap_or_else(|e| e.into_inner());
                if q.len() >= QUEUE_CAP {
                    q.pop_front();
                }
                q.push_back(Queued {
                    body,
                    due: Instant::now(),
                });
            }
        }
        if let Some(message) = discord::message(&event) {
            let owner = match &event {
                Event::Created { user, .. }
                | Event::Updated { user, .. }
                | Event::Deleted { user, .. }
                | Event::Status { user, .. }
                | Event::UsageReset { user, .. }
                | Event::ResetByNext { user }
                | Event::SubRevoked { user, .. } => user["admin"]["discord_webhook"].as_str(),
                _ => None,
            };
            // Admin-set addresses may only point at Discord.
            let owner = owner.filter(|u| valid_discord_url(u));
            for url in c.discord.as_deref().filter(|u| valid_discord_url(u)).into_iter().chain(owner).take(2) {
                if self
                    .0
                    .discord
                    .try_send((url.to_string(), message.clone()))
                    .is_err()
                {
                    tracing::warn!("discord queue is full, a notification was dropped");
                }
            }
        }
    }

    /// One delivery round. `all` also sends entries waiting for a retry.
    async fn send_webhooks(&self, all: bool) {
        let inner = &self.0;
        loop {
            let batch: Vec<Queued> = {
                let mut q = inner.queue.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                let (mut due, rest): (VecDeque<Queued>, VecDeque<Queued>) =
                    q.drain(..).partition(|e| all || e.due <= now);
                *q = rest;
                let later = due.split_off(due.len().min(BATCH));
                q.extend(later);
                due.into()
            };
            if batch.is_empty() {
                return;
            }
            let body: Vec<&Value> = batch.iter().map(|e| &e.body).collect();
            let mut delivered = false;
            for address in &inner.cfg.webhooks {
                let mut req = inner.http.post(address).json(&body);
                if let Some(secret) = &inner.cfg.secret {
                    req = req.header("x-webhook-secret", secret);
                }
                match req.send().await {
                    Ok(r) if r.status().is_success() => delivered = true,
                    // Addresses can hold tokens, so they are not logged.
                    Ok(r) => tracing::warn!("webhook answered {}", r.status()),
                    Err(e) => tracing::warn!("webhook failed: {}", e.without_url()),
                }
            }
            if delivered {
                continue;
            }
            let due = Instant::now() + inner.cfg.retry_after;
            let mut q = inner.queue.lock().unwrap_or_else(|e| e.into_inner());
            for mut e in batch {
                let tries = e.body["tries"].as_u64().unwrap_or(0) + 1;
                if tries > inner.cfg.retries as u64 || q.len() >= QUEUE_CAP {
                    continue;
                }
                e.body["tries"] = json!(tries);
                e.body["send_at"] = json!(now() + inner.cfg.retry_after.as_secs_f64());
                e.due = due;
                q.push_back(e);
            }
            return;
        }
    }

    /// Try to deliver everything queued, for shutdown.
    pub async fn flush(&self) {
        let _ = tokio::time::timeout(Duration::from_secs(10), self.send_webhooks(true)).await;
    }
}

async fn discord_sender(http: reqwest::Client, mut rx: mpsc::Receiver<(String, Value)>) {
    while let Some((url, body)) = rx.recv().await {
        for attempt in 0..3 {
            match http.post(&url).json(&body).send().await {
                Ok(r) if r.status().as_u16() == 429 && attempt < 2 => {
                    let wait = r
                        .json::<Value>()
                        .await
                        .ok()
                        .and_then(|v| v["retry_after"].as_f64())
                        .unwrap_or(1.0);
                    tokio::time::sleep(Duration::from_secs_f64(wait.clamp(0.1, 30.0))).await;
                    continue;
                }
                Ok(r) if !r.status().is_success() => {
                    tracing::warn!("discord answered {}", r.status())
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("discord failed: {}", e.without_url()),
            }
            break;
        }
    }
}

#[cfg(test)]
mod strict_discord {
    use super::*;
    #[test]
    fn accepts_only_discord_endpoint() {
        assert!(valid_discord_url("https://discord.com/api/webhooks/123/Synthetic_test-token"));
        for invalid in ["https://discord.com.invalid/api/webhooks/123/token", "https://discord.com@else.invalid/api/webhooks/123/token", "https://discord.com:443/api/webhooks/123/token", "https://discord.com/api/webhooks/123/token?x=1", "https://discord.com/api/webhooks/123/../x", "https://discord.com/api/webhooks/123/%2Fx", "https://discord.com/api/webhooks/123/token#x", "http://discord.com/api/webhooks/123/token"] {
            assert!(!valid_discord_url(invalid));
        }
    }
    #[test]
    fn webhook_payload_does_not_include_credentials() {
        let payload = payload(&Event::Created { user: json!({"username":"fixture", "proxies":{"vless":{"id":"private-marker"}}, "links":["private-marker"], "subscription_url":"private-marker", "note":"private-marker", "admin":{"username":"owner", "discord_webhook":"private-marker"}}), by: json!({"username":"owner", "discord_webhook":"private-marker"}) }).unwrap();
        assert!(!payload.to_string().contains("private-marker"));
    }
}
