//! Opt-in notification delivery. Event snapshots never generate client credentials.
use crate::db::{one, RowExt};
use crate::engine::Engine;
use crate::p;
use crate::users::User;
use marzlite_notify::{system_admin, Config, Event, Notify};
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

static HUB: OnceLock<(Notify, bool)> = OnceLock::new();

pub fn init(env_file: Option<&str>) {
    let mut env = env_file.and_then(|f| std::fs::read_to_string(f).ok())
        .map(|t| crate::config::parse_env(&t)).unwrap_or_default();
    env.extend(std::env::vars());
    if env.get("MARZLITE_NOTIFICATIONS_ENABLED").map(String::as_str) != Some("1") { return; }
    let mut cfg = Config::from_env(&env);
    // Generic destinations are supplied only by the system operator, never the API.
    cfg.webhooks.retain(|u| u.starts_with("https://"));
    cfg.discord = cfg.discord.filter(|u| marzlite_notify::valid_discord_url(u));
    let owner_discord = env.get("MARZLITE_OWNER_DISCORD_ENABLED").map(String::as_str) == Some("1");
    if !cfg.webhooks.is_empty() || cfg.discord.is_some() || owner_discord {
        let _ = HUB.set((Notify::start(cfg), owner_discord));
    }
}

pub fn snapshot(app: &Engine, u: &User) -> Option<Value> {
    let (hub, owner_discord) = HUB.get()?;
    let owner = u.row.i("admin_id").and_then(|id| {
        let mut c = app.db.conn().ok()?;
        one(&mut c, "SELECT username,discord_webhook FROM admins WHERE id=?", p![id]).ok().flatten()
    });
    let owner_url = owner.as_ref().and_then(|r| r.s("discord_webhook"))
        .filter(|u| *owner_discord && marzlite_notify::valid_discord_url(u));
    if owner_url.is_none() && hub.config().webhooks.is_empty() && hub.config().discord.is_none() { return None; }
    let proxies: Map<String, Value> = u.proxies.iter().map(|p| (p.protocol.clone(), Value::Null)).collect();
    Some(json!({"username": u.username(), "status": u.status(), "expire": u.row.v("expire"),
        "data_limit": u.row.v("data_limit"), "used_traffic": u.row.v("used_traffic"),
        "data_limit_reset_strategy": u.row.v("data_limit_reset_strategy"), "proxies": proxies,
        "admin": {"username": owner.as_ref().and_then(|r| r.s("username")), "discord_webhook":owner_url}}))
}

fn emit(app: &Engine, u: &User, event: impl FnOnce(Value) -> Event) {
    if let (Some((hub, _)), Some(user)) = (HUB.get(), snapshot(app, u)) { hub.emit(event(user)); }
}
pub fn created(app: &Engine, u: &User, by: &Value) { crate::tg::created(app, u, by); emit(app, u, |user| Event::Created { user, by: by.clone() }); }
pub fn updated(app: &Engine, u: &User, old: &str, by: &Value) {
    crate::tg::updated(app, u, by);
    emit(app, u, |user| Event::Updated { user, by: by.clone() });
    if u.status() != old { status(app, u, Some(by)); }
}
pub fn status(app: &Engine, u: &User, by: Option<&Value>) { crate::tg::status_changed(app, u); emit(app, u, |user| Event::Status { user, by: by.cloned() }); }
pub fn deleted(user: Option<Value>, by: Option<&Value>) {
    if let (Some((hub, _)), Some(user)) = (HUB.get(), user) { hub.emit(Event::Deleted { user, by: by.cloned().unwrap_or_else(system_admin) }); }
}
pub fn usage_reset(app: &Engine, u: &User, by: &Value) { crate::tg::usage_reset(app, u, by); emit(app, u, |user| Event::UsageReset { user, by: by.clone() }); }
pub fn sub_revoked(app: &Engine, u: &User, by: &Value) { crate::tg::sub_revoked(app, u, by); emit(app, u, |user| Event::SubRevoked { user, by: by.clone() }); }
pub fn reset_by_next(app: &Engine, u: &User) { crate::tg::auto_reset(app, u); emit(app, u, |user| Event::ResetByNext { user }); }
