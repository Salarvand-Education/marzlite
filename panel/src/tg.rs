//! Telegram bot, event reports and backup, on marzlite-tg. Both are off unless
//! `MARZLITE_TELEGRAM_ENABLED=1` / `MARZLITE_BACKUP_ENABLED=1`: the Marzban
//! `.env` already holds a live token, so its keys alone must not start anything.
use crate::db::{one, rows, ts, Row, RowExt};
use crate::engine::Engine;
use crate::p;
use crate::users::{self, ApiError, OwnerCheck, User, ValidationError};
use async_trait::async_trait;
use marzlite_tg as tg;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

static NOTIFIER: OnceLock<tg::Notifier> = OnceLock::new();
type Env = HashMap<String, String>;

fn env(file: Option<&str>) -> Env {
    let mut m = file.and_then(|f| std::fs::read_to_string(f).ok()).map(|t| crate::config::parse_env(&t)).unwrap_or_default();
    m.extend(std::env::vars());
    m
}

fn on(env: &Env, key: &str) -> bool {
    env.get(key).map(String::as_str) == Some("1")
}

/// `http://127.0.0.1:PORT`, the only override accepted (local fake Telegram).
fn loopback(url: &str) -> bool {
    url.strip_prefix("http://127.0.0.1:").map(|r| r.trim_end_matches('/')).is_some_and(|p| p.parse::<u16>().is_ok())
}

/// Which API to talk to. `None` = do not start: a fixture run (`--no-xray`, often
/// on a restored copy with the live token) may only reach a loopback fake.
fn api_base(env: &Env, fixture: bool) -> Option<Option<String>> {
    match env.get("MARZLITE_TELEGRAM_API_BASE") {
        Some(u) if loopback(u) => Some(Some(u.trim_end_matches('/').to_string())),
        Some(_) => {
            tracing::warn!("MARZLITE_TELEGRAM_API_BASE must be http://127.0.0.1:PORT; Telegram left off");
            None
        }
        None if fixture => {
            tracing::warn!("--no-xray: Telegram left off unless MARZLITE_TELEGRAM_API_BASE points to a loopback fake");
            None
        }
        None => Some(None),
    }
}

/// Start whatever is switched on. A bad Telegram setting never stops the panel.
pub fn start(app: Arc<Engine>, env_file: Option<&str>, fixture: bool) {
    let env = env(env_file);
    let (bot, backup) = (on(&env, "MARZLITE_TELEGRAM_ENABLED"), on(&env, "MARZLITE_BACKUP_ENABLED"));
    if !bot && !backup {
        return;
    }
    let Some(base) = api_base(&env, fixture) else { return };
    if bot {
        if let Err(e) = start_bot(app, &env, base.clone()) {
            tracing::error!("telegram bot not started: {e:#}");
        }
    }
    if backup {
        if let Err(e) = start_backup(&env, base) {
            tracing::error!("telegram backup not started: {e:#}");
        }
    }
}

fn start_bot(app: Arc<Engine>, env: &Env, base: Option<String>) -> anyhow::Result<()> {
    let Some(mut cfg) = tg::TelegramConfig::from_env(env)? else {
        anyhow::bail!("TELEGRAM_API_TOKEN is not set");
    };
    if let Some(b) = base {
        cfg.api_base = b;
        cfg.proxy_url = None;
    }
    anyhow::ensure!(cfg.admin_ids.iter().any(|id| *id > 0), "Telegram needs a configured private admin ID");
    let _ = NOTIFIER.set(tg::Notifier::new(cfg.clone())?);
    let bot = tg::Bot::new(cfg, Arc::new(CorePanel(app)))?;
    tokio::spawn(async move { bot.run().await });
    Ok(())
}

fn start_backup(env: &Env, base: Option<String>) -> anyhow::Result<()> {
    let Some(dest) = env.get("BACKUP_TELEGRAM_CHAT_ID").and_then(|v| v.trim().parse::<i64>().ok()).filter(|id| *id != 0) else {
        anyhow::bail!("an explicit BACKUP_TELEGRAM_CHAT_ID is required for the secret-bearing archive");
    };
    let Some(mut cfg) = tg::BackupConfig::from_env(env)? else {
        anyhow::bail!("BACKUP_SERVICE_ENABLED is not true");
    };
    if let Some(b) = base {
        cfg.api_base = b;
        cfg.proxy_url = None;
    }
    anyhow::ensure!(cfg.chat_id == dest, "backup destination mismatch");
    let dir = |k: &str, d: &str| std::path::PathBuf::from(env.get(k).map(String::as_str).unwrap_or(d));
    let app_dir = dir("MARZLITE_BACKUP_APP_DIR", "/opt/marzban");
    let data_dir = dir("MARZLITE_BACKUP_DATA_DIR", "/var/lib/marzban");
    let compose = std::fs::read_to_string(app_dir.join("docker-compose.yml")).unwrap_or_default();
    let database = tg::Database::from_env(env, &compose)?;
    let service = tg::backup::Backup::new(cfg, tg::backup::BackupPlan::marzban(&app_dir, &data_dir, database))?;
    tokio::spawn(async move { service.run().await });
    Ok(())
}

// ---- row mapping ----

fn status(s: &str) -> tg::Status {
    match s {
        "disabled" => tg::Status::Disabled,
        "limited" => tg::Status::Limited,
        "expired" => tg::Status::Expired,
        "on_hold" => tg::Status::OnHold,
        _ => tg::Status::Active,
    }
}

fn time(r: &Row, k: &str) -> Option<i64> {
    r.s(k).and_then(ts)
}

fn positive(r: &Row, k: &str) -> Option<i64> {
    r.i(k).filter(|v| *v > 0)
}

/// Everything but links and the subscription URL (no credentials).
fn basic(app: &Engine, u: &User, admins: &HashMap<i64, Row>) -> tg::User {
    let x = app.xcfg();
    let r = &u.row;
    let admin = r.i("admin_id").and_then(|id| admins.get(&id));
    tg::User {
        username: u.username().to_string(),
        status: status(u.status()),
        used_traffic: r.i("used_traffic").unwrap_or(0),
        data_limit: positive(r, "data_limit"),
        expire: positive(r, "expire"),
        on_hold_expire_duration: r.i("on_hold_expire_duration"),
        on_hold_timeout: time(r, "on_hold_timeout"),
        note: r.s("note").map(String::from),
        online_at: time(r, "online_at"),
        sub_updated_at: time(r, "sub_updated_at"),
        sub_last_user_agent: r.s("sub_last_user_agent").map(String::from),
        admin: admin.and_then(|a| a.s("username")).map(String::from),
        admin_telegram_id: admin.and_then(|a| positive(a, "telegram_id")),
        inbounds: u.proxies.iter()
            .map(|p| (p.protocol.clone(), x.tags_for(&p.protocol).into_iter().filter(|t| !p.excluded.contains(t)).collect()))
            .collect(),
        subscription_url: String::new(),
        links: vec![],
    }
}

fn admins<Q: mysql::prelude::Queryable>(c: &mut Q) -> anyhow::Result<HashMap<i64, Row>> {
    Ok(rows(c, "SELECT id,username,telegram_id FROM admins", p![])?.into_iter().filter_map(|r| r.i("id").map(|i| (i, r))).collect())
}

fn full(app: &Engine, u: &User) -> anyhow::Result<tg::User> {
    let mut c = app.db.conn()?;
    let mut out = basic(app, u, &admins(&mut c)?);
    let key = crate::api::secret(&mut c)?;
    let v = crate::api::user_json(app, &mut c, u, &key)?;
    out.subscription_url = v["subscription_url"].as_str().unwrap_or("").to_string();
    out.links = v["links"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect();
    Ok(out)
}

fn find(app: &Engine, username: &str) -> anyhow::Result<Option<User>> {
    let mut c = app.db.conn()?;
    let mut tx = c.start_transaction(crate::db::read_snapshot())?;
    let u = users::get(&mut tx, username)?;
    tx.commit()?;
    Ok(u)
}
fn need(app: &Engine, username: &str) -> anyhow::Result<User> {
    find(app, username)?.ok_or_else(|| anyhow::anyhow!("User not found"))
}

/// Errors are shown in the chat, so only the API's own messages pass through.
fn clean(e: anyhow::Error) -> anyhow::Error {
    if let Some(a) = e.downcast_ref::<ApiError>() {
        return anyhow::anyhow!("{}", a.1);
    }
    if let Some(v) = e.downcast_ref::<ValidationError>() {
        let text: Vec<&str> = v.0.as_object().into_iter().flat_map(|m| m.values()).filter_map(Value::as_str).collect();
        return anyhow::anyhow!("{}", text.join("; "));
    }
    tracing::error!("telegram bot database or core operation failed");
    anyhow::anyhow!("internal error, see the panel log")
}

/// The change is committed by now. If Xray refuses it stays queued and the
/// panel retries. Report the saved change and pending enforcement distinctly.
async fn enforce(app: &Engine, id: i64) -> anyhow::Result<()> {
    if app.apply_pending(id).await.is_err() {
        tracing::warn!(user_id = id, "telegram bot change saved; Xray enforcement is pending");
        anyhow::bail!("Change saved; Xray enforcement is pending and will retry. Do not repeat the action.");
    }
    Ok(())
}

// ---- the adapter ----

pub struct CorePanel(pub Arc<Engine>);

impl CorePanel {
    async fn done(&self, u: User) -> anyhow::Result<tg::User> {
        enforce(&self.0, u.id()).await?;
        full(&self.0, &u).map_err(clean)
    }

    fn page(&self, tail: &str) -> anyhow::Result<(Vec<tg::User>, usize)> {
        let app = &self.0;
        let mut c = app.db.conn()?;
        let mut tx = c.start_transaction(crate::db::read_snapshot())?;
        let total = one(&mut tx, "SELECT COUNT(*) AS n FROM users", p![])?.and_then(|r| r.i("n")).unwrap_or(0);
        let list = users::load(&mut tx, tail, p![])?;
        let who = admins(&mut tx)?;
        tx.commit()?;
        Ok((list.iter().map(|u| basic(app, u, &who)).collect(), total as usize))
    }

    fn system(&self) -> anyhow::Result<tg::SystemInfo> {
        let sys = one(&mut self.0.db.conn()?, "SELECT uplink,downlink FROM `system` LIMIT 1", p![])?.unwrap_or_default();
        let (total, used) = crate::system::meminfo();
        // Own counters, so asking the bot does not reset the dashboard's speed sample.
        static LAST: Mutex<Option<(Instant, u64, u64)>> = Mutex::new(None);
        let net = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
        let (mut rx, mut sent) = (0u64, 0u64);
        for (name, rest) in net.lines().skip(2).filter_map(|l| l.split_once(':')) {
            if name.trim() != "lo" {
                let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                rx += v.first().copied().unwrap_or(0);
                sent += v.get(8).copied().unwrap_or(0);
            }
        }
        let mut last = LAST.lock().unwrap();
        let (up_speed, down_speed) = last.map_or((0, 0), |(t, r, s)| {
            let d = t.elapsed().as_secs_f64().max(0.5);
            ((sent.saturating_sub(s) as f64 / d) as i64, (rx.saturating_sub(r) as f64 / d) as i64)
        });
        *last = Some((Instant::now(), rx, sent));
        Ok(tg::SystemInfo {
            cpu_cores: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            cpu_percent: crate::system::cpu(),
            mem_total: total as i64,
            mem_used: used as i64,
            mem_free: total.saturating_sub(used) as i64,
            uplink: sys.i("uplink").unwrap_or(0),
            downlink: sys.i("downlink").unwrap_or(0),
            up_speed,
            down_speed,
        })
    }

    fn template_list(&self) -> anyhow::Result<Vec<tg::Template>> {
        let mut c = self.0.db.conn()?;
        let x = self.0.xcfg();
        let links = rows(&mut c, "SELECT user_template_id,inbound_tag FROM template_inbounds_association", p![])?;
        let all = rows(&mut c, "SELECT * FROM user_templates ORDER BY id", p![])?;
        Ok(all.into_iter().filter_map(|t| {
            let id = t.i("id")?;
            let tags: Vec<&str> = links.iter().filter(|l| l.i("user_template_id") == Some(id)).filter_map(|l| l.s("inbound_tag")).collect();
            let inbounds = x.by_protocol().into_iter().filter_map(|(proto, list)| {
                let have: Vec<String> = list.as_array()?.iter().filter_map(|i| i["tag"].as_str()).filter(|t| tags.contains(t)).map(String::from).collect();
                (!have.is_empty()).then_some((proto, have))
            }).collect();
            Some(tg::Template {
                id,
                name: t.s("name").unwrap_or("").to_string(),
                data_limit: positive(&t, "data_limit"),
                expire_duration: positive(&t, "expire_duration"),
                username_prefix: t.s("username_prefix").map(String::from),
                username_suffix: t.s("username_suffix").map(String::from),
                inbounds,
            })
        }).collect())
    }
}

/// `proxies` for a create or edit. `{}` keeps an existing protocol's credentials.
fn proxies(inbounds: &tg::Inbounds, flow: Option<&str>, existing: &[&str]) -> Value {
    Value::Object(inbounds.keys().map(|p| {
        let new_vless = p == "vless" && !existing.contains(&"vless");
        let settings = match flow.filter(|_| new_vless) {
            Some(f) => json!({"flow": f}),
            None => json!({}),
        };
        (p.clone(), settings)
    }).collect())
}

#[async_trait]
impl tg::Panel for CorePanel {
    async fn system_info(&self) -> anyhow::Result<tg::SystemInfo> {
        self.system().map_err(clean)
    }
    async fn inbounds(&self) -> anyhow::Result<tg::Inbounds> {
        Ok(self.0.xcfg().by_protocol().into_iter().map(|(p, list)| {
            let tags = list.as_array().into_iter().flatten().filter_map(|i| i["tag"].as_str().map(String::from)).collect();
            (p, tags)
        }).collect())
    }
    async fn users_page(&self, offset: usize, limit: usize) -> anyhow::Result<(Vec<tg::User>, usize)> {
        self.page(&format!("ORDER BY created_at DESC, id DESC LIMIT {limit} OFFSET {offset}")).map_err(clean)
    }
    async fn all_users(&self) -> anyhow::Result<Vec<tg::User>> {
        self.page("ORDER BY created_at DESC, id DESC").map(|p| p.0).map_err(clean)
    }
    async fn user(&self, username: &str) -> anyhow::Result<Option<tg::User>> {
        match find(&self.0, username).map_err(clean)? {
            // MySQL compares names case-insensitively; show the stored spelling.
            Some(u) => full(&self.0, &u).map(Some).map_err(clean),
            None => Ok(None),
        }
    }
    async fn create_user(&self, new: tg::NewUser) -> anyhow::Result<tg::User> {
        let mut body = json!({
            "username": new.username,
            "status": new.status.as_str(),
            "data_limit": new.data_limit,
            "expire": new.expire,
            "on_hold_expire_duration": new.on_hold_expire_duration,
            "on_hold_timeout": new.on_hold_timeout,
            "proxies": proxies(&new.inbounds, new.vless_flow.as_deref(), &[]),
        });
        // Always sent: without it the panel excludes every inbound.
        body["inbounds"] = json!(new.inbounds);
        // Like Marzban's bot, the new user has no owning admin.
        let u = users::create(&self.0.db, &self.0.xcfg(), &body, None).map_err(clean)?;
        self.done(u).await
    }
    async fn modify_user(&self, username: &str, change: tg::UserChange) -> anyhow::Result<tg::User> {
        let current = need(&self.0, username)?;
        let mut body = Map::new();
        if let Some(s) = change.status {
            body.insert("status".into(), json!(s.as_str()));
        }
        if let Some(v) = change.data_limit {
            body.insert("data_limit".into(), json!(v.unwrap_or(0)));
        }
        if let Some(v) = change.expire {
            body.insert("expire".into(), json!(v.unwrap_or(0)));
        }
        let hold = change.on_hold_expire_duration.or_else(|| {
            current.row.i("on_hold_expire_duration").filter(|_| change.status == Some(tg::Status::OnHold))
        });
        if let Some(v) = hold {
            body.insert("on_hold_expire_duration".into(), json!(v));
        }
        if let Some(Some(t)) = change.on_hold_timeout {
            body.insert("on_hold_timeout".into(), json!(t));
        }
        if let Some(n) = change.note {
            body.insert("note".into(), json!(n));
        }
        if let Some(inbounds) = &change.inbounds {
            let have: Vec<&str> = current.proxies.iter().map(|p| p.protocol.as_str()).collect();
            body.insert("proxies".into(), proxies(inbounds, change.vless_flow.as_deref(), &have));
            body.insert("inbounds".into(), json!(inbounds));
        }
        let mut u = users::modify(&self.0.db, &self.0.xcfg(), &current, &Value::Object(body), OwnerCheck::Any).map_err(clean)?;
        if change.on_hold_timeout == Some(None) {
            // The API body cannot clear this field.
            let mut c = self.0.db.conn().map_err(clean)?;
            crate::db::exec(&mut c, "UPDATE users SET on_hold_timeout=NULL WHERE id=?", p![u.id()]).map_err(clean)?;
            u = users::by_id(&mut c, u.id()).map_err(clean)?;
        }
        self.done(u).await
    }
    async fn delete_user(&self, username: &str) -> anyhow::Result<()> {
        let id = need(&self.0, username)?.id();
        users::delete(&mut self.0.db.conn().map_err(clean)?, id, OwnerCheck::Any).map_err(clean)?;
        enforce(&self.0, id).await
    }
    async fn reset_usage(&self, username: &str) -> anyhow::Result<tg::User> {
        let id = need(&self.0, username)?.id();
        let u = users::reset_usage(&mut self.0.db.conn().map_err(clean)?, id, OwnerCheck::Any).map_err(clean)?;
        self.done(u).await
    }
    async fn revoke_subscription(&self, username: &str) -> anyhow::Result<tg::User> {
        let current = need(&self.0, username)?;
        let u = users::revoke_sub(&mut self.0.db.conn().map_err(clean)?, &current, OwnerCheck::Any).map_err(clean)?;
        self.done(u).await
    }
    async fn templates(&self) -> anyhow::Result<Vec<tg::Template>> {
        self.template_list().map_err(clean)
    }
    async fn restart_core(&self) -> anyhow::Result<()> {
        self.0.restart().await.map_err(clean)
    }
}

// ---- event reports (REST and background jobs; the bot logs its own actions) ----

struct Snapshot {
    user: tg::User,
    next_plan: bool,
    strategy: String,
}

fn snapshot_of(app: &Engine, u: &User) -> anyhow::Result<Snapshot> {
    let mut c = app.db.conn()?;
    let user = basic(app, u, &admins(&mut c)?);
    let next_plan = one(&mut c, "SELECT id FROM next_plans WHERE user_id=?", p![u.id()])?.is_some();
    Ok(Snapshot { user, next_plan, strategy: u.row.s("data_limit_reset_strategy").unwrap_or("no_reset").to_string() })
}

fn actor(by: Option<&Value>) -> tg::Actor {
    by.and_then(|b| b["username"].as_str()).map_or_else(tg::Actor::system, |n| tg::Actor(n.to_string()))
}

/// Send in the background; does nothing while the bot is off.
fn report<F, Fut>(app: &Engine, u: &User, send: F)
where
    F: FnOnce(tg::Notifier, Snapshot) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let Some(n) = NOTIFIER.get() else { return };
    match snapshot_of(app, u) {
        Ok(s) => {
            tokio::spawn(send(n.clone(), s));
        }
        Err(_) => tracing::warn!("telegram report skipped after snapshot error"),
    }
}

pub fn created(app: &Engine, u: &User, by: &Value) {
    let by = actor(Some(by));
    report(app, u, |n, s| async move { n.user_created(&s.user, &by, s.next_plan, &s.strategy).await });
}
pub fn updated(app: &Engine, u: &User, by: &Value) {
    let by = actor(Some(by));
    report(app, u, |n, s| async move { n.user_updated(&s.user, &by, s.next_plan, &s.strategy).await });
}
pub fn status_changed(app: &Engine, u: &User) {
    report(app, u, |n, s| async move { n.status_changed(&s.user).await });
}
pub fn usage_reset(app: &Engine, u: &User, by: &Value) {
    let by = actor(Some(by));
    report(app, u, |n, s| async move { n.usage_reset(&s.user, &by).await });
}
pub fn sub_revoked(app: &Engine, u: &User, by: &Value) {
    let by = actor(Some(by));
    report(app, u, |n, s| async move { n.subscription_revoked(&s.user, &by).await });
}
pub fn auto_reset(app: &Engine, u: &User) {
    report(app, u, |n, s| async move { n.auto_reset(&s.user).await });
}

/// Call before deleting; send with [`deleted`] once the delete committed.
pub fn before_delete(app: &Engine, u: &User) -> Option<tg::User> {
    NOTIFIER.get()?;
    snapshot_of(app, u).ok().map(|s| s.user)
}
pub fn before_delete_id(app: &Engine, id: i64) -> Option<tg::User> {
    NOTIFIER.get()?;
    let u = users::by_id(&mut app.db.conn().ok()?, id).ok()?;
    before_delete(app, &u)
}
pub fn deleted(user: Option<tg::User>, by: Option<&Value>) {
    if let (Some(n), Some(u)) = (NOTIFIER.get().cloned(), user) {
        let by = actor(by);
        tokio::spawn(async move { n.user_deleted(&u, &by).await });
    }
}
pub fn login(username: &str, ip: std::net::IpAddr, ok: bool) {
    if let Some(n) = NOTIFIER.get().cloned() {
        let (username, ip) = (username.to_string(), ip.to_string());
        tokio::spawn(async move { n.login(&username, &ip, ok).await });
    }
}

/// By id, for background jobs that only hold ids.
pub fn status_changed_id(app: &Engine, id: i64) {
    if NOTIFIER.get().is_some() {
        if let Some(u) = app.db.conn().ok().and_then(|mut c| users::by_id(&mut c, id).ok()) {
            status_changed(app, &u);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixtures_never_reach_real_telegram() {
        let mut e = Env::new();
        assert_eq!(api_base(&e, true), None);
        assert_eq!(api_base(&e, false), Some(None));
        for bad in ["https://api.telegram.org", "http://127.0.0.1:1@evil.test", "http://127.0.0.1:80/../x", "http://localhost:80"] {
            e.insert("MARZLITE_TELEGRAM_API_BASE".into(), bad.into());
            assert_eq!(api_base(&e, false), None, "{bad}");
        }
        e.insert("MARZLITE_TELEGRAM_API_BASE".into(), "http://127.0.0.1:8081".into());
        assert_eq!(api_base(&e, true), Some(Some("http://127.0.0.1:8081".into())));
    }

    #[test]
    fn edits_keep_existing_vless_credentials() {
        let mut i = tg::Inbounds::new();
        i.insert("vless".into(), vec!["a".into()]);
        assert_eq!(proxies(&i, Some("f"), &[]), json!({"vless": {"flow": "f"}}));
        assert_eq!(proxies(&i, Some("f"), &["vless"]), json!({"vless": {}}));
    }
}
