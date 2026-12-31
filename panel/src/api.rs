//! REST API with Marzban's paths and response shapes.
use crate::auth;
use crate::db::{exec, now_str, one, rows, ts, Conn, Row, RowExt, TxOpts};
use crate::engine::Engine;
use crate::p;
use crate::users::{self, admin_json, admin_row, iso, ApiError, OwnerCheck, User};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, FromRequest, FromRequestParts, Multipart, Path, Request, State};
use axum::http::{header, request::Parts, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{json, Map, Value};
use mysql::prelude::Queryable;
use std::sync::Arc;

pub type App = Arc<Engine>;

pub struct Fail(anyhow::Error);
impl<E: Into<anyhow::Error>> From<E> for Fail {
    fn from(e: E) -> Self {
        Fail(e.into())
    }
}
impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        if let Some(e) = self.0.downcast_ref::<users::ValidationError>() {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail":e.0}))).into_response();
        }
        let (code, msg) = match self.0.downcast_ref::<ApiError>() {
            Some(e) => (StatusCode::from_u16(e.0).unwrap_or(StatusCode::BAD_REQUEST), e.1.clone()),
            None => {
                tracing::error!("internal error: {:#}", self.0);
                (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error".into())
            }
        };
        let mut r = (code, Json(json!({"detail": msg}))).into_response();
        if code == StatusCode::UNAUTHORIZED {
            r.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
        }
        r
    }
}
type Res = Result<Json<Value>, Fail>;
fn err<T>(code: u16, msg: &str) -> Result<T, Fail> {
    Err(Fail(ApiError(code, msg.into()).into()))
}

pub fn secret<Q: Queryable>(c: &mut Q) -> anyhow::Result<String> {
    Ok(one(c, "SELECT secret_key FROM jwt LIMIT 1", p![])?
        .and_then(|r| r.s("secret_key").map(String::from))
        .ok_or_else(|| anyhow::anyhow!("no jwt secret in database"))?)
}

pub struct Admin {
    pub username: String,
    pub sudo: bool,
    /// Row id; None for the env SUDOERS account.
    pub id: Option<i64>,
    pub json: Value,
}
impl Admin {
    fn owner_check(&self) -> OwnerCheck {
        if self.sudo { OwnerCheck::Any } else { OwnerCheck::Owner(self.id.unwrap_or(-1)) }
    }
    fn require_sudo(&self) -> Result<(), Fail> {
        if self.sudo { Ok(()) } else { err(403, "You're not allowed") }
    }
}

impl FromRequestParts<App> for Admin {
    type Rejection = Fail;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Fail> {
        let deny = || Fail(ApiError(401, "Not authenticated".into()).into());
        let token = parts.headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).filter(|t| t.len() <= 4096).ok_or_else(deny)?;
        authenticate(app.clone(), token.to_string()).await
    }
}

pub async fn authenticate(app: App, token: String) -> Result<Admin, Fail> {
    let deny = || Fail(ApiError(401, "Could not validate credentials".into()).into());
    if token.len() > 4096 { return Err(deny()); }
    let claims = auth::admin_claims(&token, chrono::Utc::now().timestamp()).ok_or_else(deny)?;
    let username = claims["sub"].as_str().filter(|s| !s.is_empty()).ok_or_else(deny)?.to_string();
    let generation = claims["generation"].as_str().ok_or_else(deny)?;
    let access = claims["access"].as_str().unwrap_or("");
    if access != "admin" && access != "sudo" {
        return Err(deny());
    }
    if let Some((user, password)) = app.cfg.sudo_user.as_ref() {
        if access == "sudo" && *user == username && same(generation, &auth::session_generation(user, None, password)) {
            return Ok(Admin { json: json!({"username": username, "is_sudo": true, "telegram_id": null, "discord_webhook": null, "users_usage": null}), username, sudo: true, id: None });
        }
    }
    let name = username.clone();
    let row = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<Row>> {
        admin_row(&mut app.db.conn()?, &name)
    }).await??.ok_or_else(deny)?;
    let hash = row.s("hashed_password").ok_or_else(deny)?;
    let id = row.i("id");
    if !same(generation, &auth::session_generation(&username, id, hash)) {
        return Err(deny());
    }
    Ok(Admin { sudo: row.b("is_sudo"), id, json: admin_json(&row), username })
}

/// Query string as ordered pairs (keys may repeat).
pub struct Query(Vec<(String, String)>);
impl Query {
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
    }
    fn all(&self, k: &str) -> Vec<String> {
        self.0.iter().filter(|(a, v)| a == k && !v.is_empty()).map(|(_, v)| v.clone()).collect()
    }
}
impl<S: Send + Sync> FromRequestParts<S> for Query {
    type Rejection = Fail;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Fail> {
        Ok(Query(serde_urlencoded::from_str(parts.uri.query().unwrap_or("")).unwrap_or_default()))
    }
}

struct LoginForm {
    username: String,
    password: String,
}
impl<S: Send + Sync> FromRequest<S> for LoginForm {
    type Rejection = Fail;
    async fn from_request(req: Request, s: &S) -> Result<Self, Fail> {
        let multipart = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map_or(false, |v| v.starts_with("multipart/"));
        let mut f = Map::new();
        if multipart {
            let mut m = Multipart::from_request(req, s).await.map_err(|e| ApiError(422, e.to_string()))?;
            while let Some(field) = m.next_field().await.map_err(|e| ApiError(422, e.to_string()))? {
                let name = field.name().unwrap_or("").to_string();
                f.insert(name, json!(field.text().await.map_err(|e| ApiError(422, e.to_string()))?));
            }
        } else {
            let b = Bytes::from_request(req, s).await.map_err(|e| ApiError(422, e.to_string()))?;
            for (k, v) in serde_urlencoded::from_bytes::<Vec<(String, String)>>(&b).unwrap_or_default() {
                f.insert(k, json!(v));
            }
        }
        let g = |k: &str| f.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut missing = Map::new();
        for key in ["username", "password"] {
            if g(key).is_empty() { missing.insert(key.into(), json!("Field required")); }
        }
        if !missing.is_empty() { return Err(users::ValidationError(Value::Object(missing)).into()); }
        Ok(LoginForm { username: g("username"), password: g("password") })
    }
}

/// Account for attempts before starting work. Only the real socket peer is trusted.
static ATTEMPTS: std::sync::Mutex<Vec<(std::net::IpAddr, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());
static LOGIN_WORK: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));

fn same(a: &str, b: &str) -> bool {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;
    bool::from(Sha256::digest(a.as_bytes()).ct_eq(&Sha256::digest(b.as_bytes())))
}

async fn login(State(app): State<App>, ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>, form: LoginForm) -> Res {
    let Ok(permit) = LOGIN_WORK.clone().try_acquire_owned() else {
        return err(429, "Login busy, try again shortly");
    };
    {
        let now = std::time::Instant::now();
        let mut attempts = ATTEMPTS.lock().unwrap();
        attempts.retain(|(_, t)| now.duration_since(*t).as_secs() < 300);
        if attempts.iter().filter(|(ip, _)| *ip == peer.ip()).count() >= 10 || attempts.len() >= 300 {
            return err(429, "Too many login attempts, try again in a few minutes");
        }
        attempts.push((peer.ip(), now));
    }
    if form.username.len() > 136 || form.password.len() > 4096 {
        return err(401, "Incorrect username or password");
    }
    let login_name = form.username.chars().take(64).collect::<String>();
    let token = tokio::task::spawn_blocking(move || -> Result<String, Fail> {
        // Hold the permit even if the caller disconnects; MySQL and bcrypt are blocking.
        let _permit = permit;
        let now = chrono::Utc::now().timestamp();
        if let Some((u, p)) = app.cfg.sudo_user.as_ref() {
            if *u == form.username && !form.password.is_empty() && same(p, &form.password) {
                return Ok(auth::admin_token(u, true, auth::session_generation(u, None, p), now, app.cfg.jwt_minutes));
            }
        }
        let row = admin_row(&mut app.db.conn()?, &form.username)?;
        const DUMMY: &str = "$2b$12$C6UzMDM.H6dfI/f/IKcEeO7ZnyyGZDtXTvBS8a0Ek0FaDRGJ0vQ4W";
        let hash = row.as_ref().and_then(|r| r.s("hashed_password")).unwrap_or(DUMMY);
        let matches = bcrypt::verify(form.password, hash).unwrap_or(false);
        let Some(row) = row.filter(|r| matches && r.s("hashed_password").is_some()) else {
            return err(401, "Incorrect username or password");
        };
        let username = row.s("username").unwrap_or("");
        let generation = auth::session_generation(username, row.i("id"), row.s("hashed_password").unwrap_or(DUMMY));
        Ok(auth::admin_token(username, row.b("is_sudo"), generation, now, app.cfg.jwt_minutes))
    }).await?;
    crate::tg::login(&login_name, peer.ip(), token.is_ok());
    let token = token?;
    Ok(Json(json!({"access_token": token, "token_type": "bearer"})))
}

/// Marzban's UserResponse.
pub fn user_json<Q: Queryable>(app: &Engine, c: &mut Q, u: &User, key: &str) -> anyhow::Result<Value> {
    user_json_with_subscription(app, c, u, key, None)
}

pub fn user_json_with_subscription<Q: Queryable>(app: &Engine, c: &mut Q, u: &User, key: &str, existing: Option<String>) -> anyhow::Result<Value> {
    let x = app.xcfg();
    let r = &u.row;
    let used = r.i("used_traffic").unwrap_or(0);
    let admin = match r.i("admin_id") {
        Some(id) => one(c, "SELECT * FROM admins WHERE id=?", p![id])?.map(|a| admin_json(&a)),
        None => None,
    };
    let next = one(c, "SELECT data_limit,expire,add_remaining_traffic,fire_on_either FROM next_plans WHERE user_id=?", p![u.id()])?
        .map(|n| json!({"data_limit": n.v("data_limit"), "expire": n.v("expire"), "add_remaining_traffic": n.b("add_remaining_traffic"), "fire_on_either": n.b("fire_on_either")}));
    let excluded: Map<String, Value> = u.proxies.iter().map(|p| {
        let v: Vec<String> = x.tags_for(&p.protocol).into_iter().filter(|t| p.excluded.contains(t)).collect();
        (p.protocol.clone(), json!(v))
    }).collect();
    let url = existing.unwrap_or_else(|| {
        let prefix = app.cfg.sub_prefix.replace('*', &format!("{:016x}", rand::random::<u64>()));
        let generation = r.s("sub_revoked_at").and_then(ts).unwrap_or(0);
        let token = auth::bound_sub_token(u.username(), u.id(), generation, users::created_ts(u), key, chrono::Utc::now().timestamp());
        format!("{prefix}/{}/{token}", app.cfg.sub_path)
    });
    Ok(json!({
        "proxies": u.proxies_map(),
        "expire": r.v("expire"),
        "data_limit": r.v("data_limit"),
        "data_limit_reset_strategy": r.v("data_limit_reset_strategy"),
        "inbounds": u.inbounds_map(&x),
        "note": r.v("note"),
        "sub_updated_at": iso(r.v("sub_updated_at")),
        "sub_last_user_agent": r.v("sub_last_user_agent"),
        "online_at": iso(r.v("online_at")),
        "on_hold_expire_duration": r.v("on_hold_expire_duration"),
        "on_hold_timeout": iso(r.v("on_hold_timeout")),
        "auto_delete_in_days": r.v("auto_delete_in_days"),
        "next_plan": next,
        "username": r.v("username"),
        "status": r.v("status"),
        "used_traffic": used,
        "lifetime_used_traffic": users::lifetime_usage(c, u.id(), used),
        "created_at": iso(r.v("created_at")),
        "links": crate::sub::links(app, &crate::sub::hosts(app, c)?, u),
        "subscription_url": url,
        "excluded_inbounds": excluded,
        "admin": admin,
    }))
}

fn respond(app: &Engine, u: &User) -> Res {
    let mut c = app.db.conn()?;
    let key = secret(&mut c)?;
    Ok(Json(user_json(app, &mut c, u, &key)?))
}

/// Load a user the admin is allowed to manage.
fn owned(app: &Engine, admin: &Admin, username: &str) -> Result<User, Fail> {
    let mut c = app.db.conn()?;
    let mut tx = c.start_transaction(crate::db::read_snapshot())?;
    let u = users::get(&mut tx, username)?;
    tx.commit()?;
    let Some(u) = u else { return err(404, "User not found") };
    if !admin.sudo && (admin.id.is_none() || u.row.i("admin_id") != admin.id) {
        return err(403, "You're not allowed");
    }
    Ok(u)
}
async fn enforce(work: impl std::future::Future<Output = anyhow::Result<()>>) -> Result<(), Fail> {
    if work.await.is_err() {
        tracing::warn!("database updated, Xray enforcement remains queued");
        return err(503, "Change saved; Xray enforcement is pending and will retry");
    }
    Ok(())
}

async fn add_user(State(app): State<App>, admin: Admin, Json(body): Json<Value>) -> Res {
    let u = users::create(&app.db, &app.xcfg(), &body, admin.id)?;
    crate::events::created(&app, &u, &admin.json);
    enforce(app.sync_user(&u)).await?;
    respond(&app, &u)
}
async fn get_user(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    respond(&app, &owned(&app, &admin, &name)?)
}
async fn modify_user(State(app): State<App>, admin: Admin, Path(name): Path<String>, Json(body): Json<Value>) -> Res {
    let u = owned(&app, &admin, &name)?;
    let old_status = u.status().to_owned();
    let u = users::modify(&app.db, &app.xcfg(), &u, &body, admin.owner_check())?;
    crate::events::updated(&app, &u, &old_status, &admin.json);
    enforce(app.sync_user(&u)).await?;
    respond(&app, &u)
}
async fn delete_user(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    let u = owned(&app, &admin, &name)?;
    let snapshot = crate::events::snapshot(&app, &u);
    let telegram = crate::tg::before_delete(&app, &u);
    users::delete(&mut app.db.conn()?, u.id(), admin.owner_check())?;
    crate::events::deleted(snapshot, Some(&admin.json));
    crate::tg::deleted(telegram, Some(&admin.json));
    enforce(app.apply_pending(u.id())).await?;
    Ok(Json(json!({"detail": "User successfully deleted"})))
}
async fn reset_user(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    let u = owned(&app, &admin, &name)?;
    let u = users::reset_usage(&mut app.db.conn()?, u.id(), admin.owner_check())?;
    crate::events::usage_reset(&app, &u, &admin.json);
    enforce(app.sync_user(&u)).await?;
    respond(&app, &u)
}
async fn revoke_sub(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    let u = owned(&app, &admin, &name)?;
    let u = users::revoke_sub(&mut app.db.conn()?, &u, admin.owner_check())?;
    crate::events::sub_revoked(&app, &u, &admin.json);
    enforce(app.sync_user(&u)).await?;
    respond(&app, &u)
}
async fn active_next(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    let u = owned(&app, &admin, &name)?;
    let u = users::apply_next_plan(&mut app.db.conn()?, u.id(), admin.owner_check())?;
    crate::events::reset_by_next(&app, &u);
    enforce(app.sync_user(&u)).await?;
    respond(&app, &u)
}
async fn set_owner(State(app): State<App>, admin: Admin, q: Query, Path(name): Path<String>) -> Res {
    admin.require_sudo()?;
    let u = owned(&app, &admin, &name)?;
    let mut c = app.db.conn()?;
    let mut tx = c.start_transaction(TxOpts::default())?;
    let Some(a) = admin_row(&mut tx, q.get("admin_username").unwrap_or(""))? else { return err(404, "Admin not found") };
    exec(&mut tx, "UPDATE users SET admin_id=? WHERE id=?", p![a.i("id"), u.id()])?;
    let changed = users::by_id(&mut tx, u.id())?;
    tx.commit()?;
    drop(c);
    respond(&app, &changed)
}

/// WHERE clause for the admins whose users are visible.
fn admin_filter(admin: &Admin, requested: Vec<String>, params: &mut Vec<crate::db::Sql>) -> Option<String> {
    let names = if admin.sudo { requested } else { vec![admin.username.clone()] };
    if names.is_empty() {
        return None;
    }
    let marks = vec!["?"; names.len()].join(",");
    params.extend(names.into_iter().map(crate::db::Sql::from));
    Some(format!("admin_id IN (SELECT id FROM admins WHERE username IN ({marks}))"))
}
fn params_of(v: Vec<crate::db::Sql>) -> crate::db::Params {
    if v.is_empty() { p![] } else { crate::db::Params::Positional(v) }
}

async fn list_users(State(app): State<App>, admin: Admin, q: Query) -> Res {
    let mut cond = vec![];
    let mut params: Vec<crate::db::Sql> = vec![];
    if let Some(s) = q.get("search") {
        cond.push("(LOWER(username) LIKE LOWER(?) OR LOWER(note) LIKE LOWER(?))".to_string());
        params.push(format!("%{s}%").into());
        params.push(format!("%{s}%").into());
    }
    let names = q.all("username");
    if !names.is_empty() {
        cond.push(format!("username IN ({})", vec!["?"; names.len()].join(",")));
        params.extend(names.into_iter().map(crate::db::Sql::from));
    }
    let statuses = q.all("status");
    if statuses.iter().any(|s| !["active", "disabled", "limited", "expired", "on_hold"].contains(&s.as_str())) {
        return users::invalid("status", "Input should be 'active', 'disabled', 'limited', 'expired' or 'on_hold'").map_err(Fail::from);
    }
    if !statuses.is_empty() {
        let placeholders = vec!["?"; statuses.len()].join(",");
        cond.push(format!("status IN ({placeholders})"));
        params.extend(statuses.into_iter().map(crate::db::Sql::from));
    }
    if let Some(c) = admin_filter(&admin, q.all("admin"), &mut params) {
        cond.push(c);
    }
    let w = if cond.is_empty() { String::new() } else { format!("WHERE {}", cond.join(" AND ")) };
    let mut order = vec![];
    for o in q.get("sort").unwrap_or("").split(',').filter(|s| !s.is_empty()) {
        let (desc, col) = match o.strip_prefix('-') { Some(c) => (" DESC", c), None => ("", o) };
        if !["username", "used_traffic", "data_limit", "expire", "created_at"].contains(&col) {
            return Err(ApiError(400, format!("{o:?} is not a valid sort option")).into());
        }
        order.push(format!("{col}{desc}"));
    }
    let mut tail = w.clone();
    if !order.is_empty() {
        tail += &format!(" ORDER BY {}", order.join(","));
    }
    let limit: Option<u64> = q.get("limit").and_then(|v| v.parse().ok()).filter(|v| *v > 0);
    let offset: u64 = q.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
    if limit.is_some() || offset > 0 {
        tail += &format!(" LIMIT {} OFFSET {offset}", limit.unwrap_or(u32::MAX as u64));
    }
    let mut c = app.db.conn()?;
    let mut tx = c.start_transaction(crate::db::read_snapshot())?;
    let total = one(&mut tx, &format!("SELECT COUNT(*) AS n FROM users {w}"), params_of(params.clone()))?.and_then(|r| r.i("n")).unwrap_or(0);
    let list = users::load(&mut tx, &tail, params_of(params))?;
    let key = secret(&mut tx)?;
    let mut out = vec![];
    for u in &list {
        out.push(user_json(&app, &mut tx, u, &key)?);
    }
    tx.commit()?;
    Ok(Json(json!({"users": out, "total": total})))
}

async fn reset_all(State(app): State<App>, admin: Admin) -> Res {
    admin.require_sudo()?;
    // Never interpret an environment-only sudo with no DB owner as a wildcard.
    let Some(admin_id) = admin.id else { return err(403, "A database admin account is required to bulk reset users"); };
    let db = app.db.clone();
    let ids = tokio::task::spawn_blocking(move || users::reset_owned_usage(&mut db.conn()?, admin_id)).await??;
    let mut pending = 0;
    for id in ids {
        if app.apply_pending(id).await.is_err() { pending += 1; }
    }
    if pending > 0 {
        return Err(ApiError(503, format!("Bulk reset saved; {pending} users awaiting Xray")).into());
    }
    Ok(Json(json!({"detail": "Users successfully reset."})))
}

fn expired_window(q: &Query) -> Result<(i64, i64), Fail> {
    let parse = |k: &str| -> Result<Option<i64>, Fail> {
        match q.get(k) {
            None => Ok(None),
            Some(s) => match chrono::DateTime::parse_from_rfc3339(s).map(|d| d.timestamp()).ok().or_else(|| ts(s)) {
                Some(t) => Ok(Some(t)),
                None => err(400, "Invalid date range or format"),
            },
        }
    };
    let after = parse("expired_after")?.unwrap_or(0);
    let before = parse("expired_before")?.unwrap_or_else(|| chrono::Utc::now().timestamp());
    if after > before { return err(400, "Start date must be before end date"); }
    Ok((after, before))
}
fn expired_list(app: &Engine, admin: &Admin, (after, before): (i64, i64)) -> Result<Vec<(i64, String)>, Fail> {
    let mine = if admin.sudo { String::new() } else { format!(" AND admin_id={}", admin.id.unwrap_or(-1)) };
    Ok(rows(&mut app.db.conn()?, &format!("SELECT id,username FROM users WHERE status IN ('expired','limited') AND expire>0 AND expire BETWEEN ? AND ?{mine}"), p![after, before])?
        .iter().map(|r| (r.i("id").unwrap(), r.s("username").unwrap_or("").to_string())).collect())
}
async fn get_expired(State(app): State<App>, admin: Admin, q: Query) -> Res {
    Ok(Json(json!(expired_list(&app, &admin, expired_window(&q)?)?.into_iter().map(|x| x.1).collect::<Vec<_>>())))
}
async fn delete_expired(State(app): State<App>, admin: Admin, q: Query) -> Res {
    let (after, before) = expired_window(&q)?;
    let list = expired_list(&app, &admin, (after, before))?;
    let mut removed = Vec::new();
    let mut pending = 0;
    for (id, name) in list {
        let telegram = crate::tg::before_delete_id(&app, id);
        if users::delete_guarded(&mut app.db.conn()?, id, admin.owner_check(), users::DeleteGuard::ExpiredWindow { after, before })? {
            crate::tg::deleted(telegram, Some(&admin.json));
            removed.push(name);
            if app.apply_pending(id).await.is_err() { pending += 1; }
        }
    }
    if removed.is_empty() { return err(404, "No expired users found in the specified date range"); }
    if pending > 0 {
        return Err(ApiError(503, format!("Users deleted; {pending} removals awaiting Xray")).into());
    }
    Ok(Json(json!(removed)))
}

pub fn date_range(q: &Query) -> Result<(String, String), Fail> {
    let now = chrono::Utc::now();
    let parse = |k: &str, default: chrono::DateTime<chrono::Utc>| -> Result<chrono::DateTime<chrono::Utc>, Fail> {
        let Some(s) = q.get(k) else { return Ok(default); };
        chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&chrono::Utc))
            .or_else(|| ts(s).and_then(|t| chrono::DateTime::from_timestamp(t, 0)))
            .or_else(|| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0,0,0)).map(|d| d.and_utc()))
            .ok_or_else(|| ApiError(400, "Invalid date range or format".into()).into())
    };
    let start = parse("start", now - chrono::Duration::days(30))?;
    let end = parse("end", now)?;
    if start > end { return err(400, "Start date must be before end date"); }
    let fmt = |v: chrono::DateTime<chrono::Utc>| v.format("%Y-%m-%d %H:%M:%S").to_string();
    Ok((fmt(start), fmt(end)))
}
pub fn usage(c: &mut Conn, filter: &str, params: crate::db::Params) -> anyhow::Result<Value> {
    let mut out = vec![json!({"node_id": null, "node_name": "Master", "used_traffic": 0})];
    for n in rows(c, "SELECT id,name FROM nodes", p![])? {
        out.push(json!({"node_id": n.v("id"), "node_name": n.v("name"), "used_traffic": 0}));
    }
    for r in rows(c, &format!("SELECT node_id, CAST(SUM(used_traffic) AS SIGNED) AS t FROM node_user_usages WHERE created_at BETWEEN ? AND ? AND {filter} GROUP BY node_id"), params)? {
        if let Some(e) = out.iter_mut().find(|e| e["node_id"] == r.v("node_id")) {
            e["used_traffic"] = json!(r.i("t").unwrap_or(0));
        }
    }
    Ok(Value::Array(out))
}
async fn user_usage(State(app): State<App>, admin: Admin, Path(name): Path<String>, q: Query) -> Res {
    let u = owned(&app, &admin, &name)?;
    let (a, b) = date_range(&q)?;
    let usages = usage(&mut app.db.conn()?, "user_id=?", p![a, b, u.id()])?;
    Ok(Json(json!({"username": name, "usages": usages})))
}
async fn users_usage(State(app): State<App>, admin: Admin, q: Query) -> Res {
    let (a, b) = date_range(&q)?;
    let mut params: Vec<crate::db::Sql> = vec![a.into(), b.into()];
    let filter = match admin_filter(&admin, q.all("admin"), &mut params) {
        Some(c) => format!("user_id IN (SELECT id FROM users WHERE {c})"),
        None => "user_id IN (SELECT id FROM users)".into(),
    };
    Ok(Json(json!({"usages": usage(&mut app.db.conn()?, &filter, params_of(params))?})))
}

// ---- admins ----
async fn current_admin(admin: Admin) -> Json<Value> {
    Json(admin.json)
}
async fn list_admins(State(app): State<App>, admin: Admin, q: Query) -> Res {
    admin.require_sudo()?;
    let mut sql = "SELECT * FROM admins".to_string();
    let mut params: Vec<crate::db::Sql> = vec![];
    if let Some(u) = q.get("username") {
        sql += " WHERE LOWER(username) LIKE LOWER(?)";
        params.push(format!("%{u}%").into());
    }
    if let Some(l) = q.get("limit").and_then(|v| v.parse::<u64>().ok()) {
        sql += &format!(" LIMIT {l} OFFSET {}", q.get("offset").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0));
    }
    Ok(Json(json!(rows(&mut app.db.conn()?, &sql, params_of(params))?.iter().map(admin_json).collect::<Vec<_>>())))
}
fn check_webhook(v: Option<&str>) -> Result<(), Fail> {
    if v.map_or(false, |v| !v.is_empty() && !marzlite_notify::valid_discord_url(v)) {
        return err(422, "Expected a valid HTTPS Discord webhook URL");
    }
    Ok(())
}
async fn hash(pw: String) -> Result<String, Fail> {
    Ok(tokio::task::spawn_blocking(move || bcrypt::hash_with_result(pw, 12).map(|h| h.format_for_version(bcrypt::Version::TwoB))).await??)
}
async fn create_admin(State(app): State<App>, admin: Admin, Json(b): Json<Value>) -> Res {
    admin.require_sudo()?;
    let (Some(u), Some(pw)) = (b["username"].as_str().filter(|s| !s.is_empty() && s.len() <= 34), b["password"].as_str().filter(|s| !s.is_empty())) else {
        return err(422, "username and password are required");
    };
    check_webhook(b["discord_webhook"].as_str())?;
    let h = hash(pw.to_string()).await?;
    let mut c = app.db.conn()?;
    if admin_row(&mut c, u)?.is_some() {
        return err(409, "Admin already exists");
    }
    exec(&mut c, "INSERT INTO admins(username,hashed_password,created_at,is_sudo,telegram_id,discord_webhook,users_usage) VALUES(?,?,?,?,?,?,0)",
        p![u, h, now_str(), b["is_sudo"].as_bool().unwrap_or(false), b["telegram_id"].as_i64().filter(|v| *v != 0), b["discord_webhook"].as_str().filter(|s| !s.is_empty())])?;
    Ok(Json(admin_json(&admin_row(&mut c, u)?.unwrap())))
}
fn target(app: &Engine, username: &str) -> Result<Row, Fail> {
    match admin_row(&mut app.db.conn()?, username)? {
        Some(a) => Ok(a),
        None => err(404, "Admin not found"),
    }
}
async fn modify_admin(State(app): State<App>, admin: Admin, Path(name): Path<String>, Json(b): Json<Value>) -> Res {
    admin.require_sudo()?;
    let a = target(&app, &name)?;
    if a.s("username") != Some(admin.username.as_str()) && a.b("is_sudo") {
        return err(403, "You're not allowed to edit another sudoer's account. Use marzban-cli instead.");
    }
    check_webhook(b["discord_webhook"].as_str())?;
    let id = a.i("id").unwrap();
    let h = match b["password"].as_str().filter(|s| !s.is_empty()) {
        Some(pw) => Some(hash(pw.to_string()).await?),
        None => None,
    };
    let mut c = app.db.conn()?;
    if b["is_sudo"].as_bool() == Some(true) {
        exec(&mut c, "UPDATE admins SET is_sudo=1 WHERE id=?", p![id])?;
    }
    if let Some(h) = h {
        exec(&mut c, "UPDATE admins SET hashed_password=?, password_reset_at=? WHERE id=?", p![h, now_str(), id])?;
    }
    if let Some(t) = b["telegram_id"].as_i64().filter(|v| *v != 0) {
        exec(&mut c, "UPDATE admins SET telegram_id=? WHERE id=?", p![t, id])?;
    }
    if let Some(w) = b["discord_webhook"].as_str().filter(|s| !s.is_empty()) {
        exec(&mut c, "UPDATE admins SET discord_webhook=? WHERE id=?", p![w, id])?;
    }
    Ok(Json(admin_json(&admin_row(&mut c, &name)?.unwrap())))
}
async fn remove_admin(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    admin.require_sudo()?;
    let a = target(&app, &name)?;
    if a.b("is_sudo") {
        return err(403, "You're not allowed to delete sudo accounts. Use marzban-cli instead.");
    }
    let id = a.i("id").unwrap();
    let mut c = app.db.conn()?;
    let mut tx = c.start_transaction(TxOpts::default())?;
    exec(&mut tx, "UPDATE users SET admin_id=NULL WHERE admin_id=?", p![id])?;
    exec(&mut tx, "UPDATE admin_usage_logs SET admin_id=NULL WHERE admin_id=?", p![id])?;
    exec(&mut tx, "DELETE FROM admins WHERE id=?", p![id])?;
    tx.commit()?;
    Ok(Json(json!({"detail": "Admin removed successfully"})))
}
async fn bulk_status(app: App, admin: Admin, name: String, disable: bool) -> Res {
    admin.require_sudo()?;
    let id = target(&app, &name)?.i("id").unwrap();
    let mut c = app.db.conn()?;
    let mut tx = c.start_transaction(TxOpts::default())?;
    let before = rows(&mut tx, if disable {
        "SELECT id,username FROM users WHERE admin_id=? AND status IN ('active','on_hold') ORDER BY id FOR UPDATE"
    } else {
        "SELECT id,username FROM users WHERE admin_id=? AND status='disabled' ORDER BY id FOR UPDATE"
    }, p![id])?;
    if disable {
        exec(&mut tx, "UPDATE users SET status='disabled', last_status_change=? WHERE admin_id=? AND status IN ('active','on_hold')", p![now_str(), id])?;
    } else {
        exec(&mut tx, "UPDATE users SET status='on_hold', last_status_change=? WHERE admin_id=? AND status='disabled' AND expire IS NULL AND on_hold_expire_duration IS NOT NULL AND online_at IS NULL", p![now_str(), id])?;
        exec(&mut tx, "UPDATE users SET status='active', last_status_change=? WHERE admin_id=? AND status='disabled'", p![now_str(), id])?;
    }
    let mut ids = Vec::with_capacity(before.len());
    for u in &before {
        let user_id = u.i("id").ok_or_else(|| anyhow::anyhow!("missing user id"))?;
        let username = u.s("username").ok_or_else(|| anyhow::anyhow!("missing username"))?;
        crate::db::enqueue_xray(&mut tx, user_id, username)?;
        ids.push(user_id);
    }
    tx.commit()?;
    drop(c);
    let mut pending = 0;
    for user_id in ids {
        if app.apply_pending(user_id).await.is_err() { pending += 1; }
    }
    if pending > 0 {
        return Err(ApiError(503, format!("Status changes saved; {pending} users awaiting Xray")).into());
    }
    Ok(Json(json!({"detail": if disable {"Users successfully disabled"} else {"Users successfully activated"}})))
}
async fn disable_users(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    bulk_status(app, admin, name, true).await
}
async fn activate_users(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    bulk_status(app, admin, name, false).await
}
async fn reset_admin_usage(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    admin.require_sudo()?;
    let a = target(&app, &name)?;
    let id = a.i("id").unwrap();
    let mut c = app.db.conn()?;
    if a.i("users_usage").unwrap_or(0) != 0 {
        exec(&mut c, "INSERT INTO admin_usage_logs(admin_id,used_traffic_at_reset,reset_at) VALUES(?,?,?)", p![id, a.i("users_usage"), now_str()])?;
        exec(&mut c, "UPDATE admins SET users_usage=0 WHERE id=?", p![id])?;
    }
    Ok(Json(admin_json(&admin_row(&mut c, &name)?.unwrap())))
}
async fn admin_usage(State(app): State<App>, admin: Admin, Path(name): Path<String>) -> Res {
    admin.require_sudo()?;
    Ok(Json(target(&app, &name)?.v("users_usage")))
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/api/admin/token", post(login))
        .route("/api/admin", get(current_admin).post(create_admin))
        .route("/api/admins", get(list_admins))
        .route("/api/admin/{username}", put(modify_admin).delete(remove_admin))
        .route("/api/admin/{username}/users/disable", post(disable_users))
        .route("/api/admin/{username}/users/activate", post(activate_users))
        .route("/api/admin/usage/reset/{username}", post(reset_admin_usage))
        .route("/api/admin/usage/{username}", get(admin_usage))
        .route("/api/user", post(add_user))
        .route("/api/user/{username}", get(get_user).put(modify_user).delete(delete_user))
        .route("/api/user/{username}/reset", post(reset_user))
        .route("/api/user/{username}/revoke_sub", post(revoke_sub))
        .route("/api/user/{username}/active-next", post(active_next))
        .route("/api/user/{username}/set-owner", put(set_owner))
        .route("/api/user/{username}/usage", get(user_usage))
        .route("/api/users", get(list_users))
        .route("/api/users/reset", post(reset_all))
        .route("/api/users/usage", get(users_usage))
        .route("/api/users/expired", get(get_expired).delete(delete_expired))
        .merge(crate::billing::router())
        .merge(crate::logs::router())
        .merge(crate::system::router())
        .merge(crate::templates::router())
        .merge(crate::sub::router(&app.cfg.sub_path))
        .fallback(|| async { (StatusCode::NOT_FOUND, Json(json!({"detail":"Not Found"}))) })
        .method_not_allowed_fallback(|| async { (StatusCode::METHOD_NOT_ALLOWED, Json(json!({"detail":"Method Not Allowed"}))) })
        .layer(axum::middleware::from_fn(private_headers))
        .with_state(app)
}

async fn private_headers(req: Request, next: axum::middleware::Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    res.headers_mut().insert(header::REFERRER_POLICY, header::HeaderValue::from_static("no-referrer"));
    res
}
