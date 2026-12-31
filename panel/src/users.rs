//! User and admin data operations (port of the parts of Marzban's crud.py).
use crate::db::{enqueue_existing, enqueue_xray, exec, lock_proxy_writes, now_str, one, rows, ts, Conn, Db, Row, RowExt, TxOpts};
use crate::p;
use mysql::prelude::Queryable;
use crate::xray_config::XrayConfig;
use anyhow::Result;
use serde_json::{json, Map, Value};

/// API error with an HTTP status.
#[derive(Debug)]
pub struct ApiError(pub u16, pub String);
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for ApiError {}
pub fn bad<T>(code: u16, msg: impl Into<String>) -> Result<T> {
    Err(ApiError(code, msg.into()).into())
}

#[derive(Debug)]
pub struct ValidationError(pub Value);
impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("validation failed") }
}
impl std::error::Error for ValidationError {}
pub fn invalid<T>(key: &str, msg: impl Into<String>) -> Result<T> {
    Err(ValidationError(json!({key:msg.into()})).into())
}

#[derive(Clone)]
pub struct Proxy {
    pub id: i64,
    /// Lowercase protocol name.
    pub protocol: String,
    pub settings: Map<String, Value>,
    pub excluded: Vec<String>,
}

#[derive(Clone)]
pub struct User {
    pub row: Row,
    pub proxies: Vec<Proxy>,
}

impl User {
    pub fn id(&self) -> i64 {
        self.row.i("id").unwrap()
    }
    pub fn username(&self) -> &str {
        self.row.s("username").unwrap_or("")
    }
    pub fn status(&self) -> &str {
        self.row.s("status").unwrap_or("")
    }
    pub fn email(&self) -> String {
        format!("{}.{}", self.id(), self.username())
    }
    pub fn is_live(&self) -> bool {
        matches!(self.status(), "active" | "on_hold")
    }
    pub fn proxies_map(&self) -> Map<String, Value> {
        self.proxies.iter().map(|p| (p.protocol.clone(), Value::Object(p.settings.clone()))).collect()
    }
    /// protocol -> inbound tags this user is allowed on.
    pub fn inbounds_map(&self, x: &XrayConfig) -> Map<String, Value> {
        self.proxies
            .iter()
            .map(|p| {
                let tags: Vec<String> = x.tags_for(&p.protocol).into_iter().filter(|t| !p.excluded.contains(t)).collect();
                (p.protocol.clone(), json!(tags))
            })
            .collect()
    }
}

/// Protocol name as stored in the proxies table.
pub fn db_type(p: &str) -> &'static str {
    match p {
        "vmess" => "VMess",
        "vless" => "VLESS",
        "trojan" => "Trojan",
        _ => "Shadowsocks",
    }
}

fn load_proxy(r: &Row) -> Proxy {
    Proxy {
        id: r.i("id").unwrap(),
        protocol: r.s("type").unwrap_or("").to_lowercase(),
        settings: r.s("settings").and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default(),
        excluded: vec![],
    }
}

/// Load users matching `where_sql` (a full clause, may include ORDER/LIMIT) with their proxies.
pub fn load<Q: Queryable>(c: &mut Q, where_sql: &str, p: crate::db::Params) -> Result<Vec<User>> {
    let urows = rows(c, &format!("SELECT users.* FROM users {where_sql}"), p)?;
    if urows.is_empty() {
        return Ok(vec![]);
    }
    let ids = urows.iter().map(|r| r.i("id").unwrap().to_string()).collect::<Vec<_>>().join(",");
    let prow = rows(c, &format!("SELECT * FROM proxies WHERE user_id IN ({ids}) ORDER BY id"), p![])?;
    let ex = rows(c, &format!("SELECT e.* FROM exclude_inbounds_association e JOIN proxies p ON p.id=e.proxy_id WHERE p.user_id IN ({ids})"), p![])?;
    let mut excl: std::collections::HashMap<i64, Vec<String>> = Default::default();
    for e in ex {
        excl.entry(e.i("proxy_id").unwrap_or(0)).or_default().push(e.s("inbound_tag").unwrap_or("").to_string());
    }
    let mut by_user: std::collections::HashMap<i64, Vec<Proxy>> = Default::default();
    for r in prow {
        let mut p = load_proxy(&r);
        p.excluded = excl.remove(&p.id).unwrap_or_default();
        by_user.entry(r.i("user_id").unwrap_or(0)).or_default().push(p);
    }
    Ok(urows.into_iter().map(|row| User { proxies: by_user.remove(&row.i("id").unwrap()).unwrap_or_default(), row }).collect())
}

pub fn get<Q: Queryable>(c: &mut Q, username: &str) -> Result<Option<User>> {
    Ok(load(c, "WHERE username=?", p![username])?.pop())
}

pub fn admin_row<Q: Queryable>(c: &mut Q, username: &str) -> Result<Option<Row>> {
    one(c, "SELECT * FROM admins WHERE username=?", p![username])
}
pub fn admin_json(a: &Row) -> Value {
    json!({"username": a.v("username"), "is_sudo": a.b("is_sudo"), "telegram_id": a.v("telegram_id"),
           "discord_webhook": a.v("discord_webhook"), "users_usage": a.v("users_usage")})
}

pub fn iso(v: Value) -> Value {
    match v.as_str() {
        Some(s) => {
            let s = s.replace(' ', "T");
            json!(s.strip_suffix(".000000").unwrap_or(&s))
        }
        None => Value::Null,
    }
}

pub fn valid_username(u: &str) -> bool {
    let re = regex::Regex::new(r"^[a-zA-Z0-9\-_@.]{3,32}$").unwrap();
    re.is_match(u)
}

fn random_password() -> String {
    use base64::Engine;
    let b: [u8; 16] = rand::random();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

const FLOWS: [&str; 2] = ["", "xtls-rprx-vision"];
const SS_METHODS: [&str; 3] = ["aes-128-gcm", "aes-256-gcm", "chacha20-ietf-poly1305"];

/// Fill defaults and validate proxy settings the way Marzban's models do.
pub fn normalize_settings(protocol: &str, input: &Value) -> Result<Map<String, Value>> {
    let text = |k: &str| input.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let uuid = || -> Result<String> {
        match text("id") {
            Some(s) => Ok(uuid::Uuid::parse_str(s).map_err(|_| ApiError(422, "invalid UUID".into()))?.to_string()),
            None => Ok(uuid::Uuid::new_v4().to_string()),
        }
    };
    let flow = || -> Result<String> {
        let f = input.get("flow").and_then(|v| v.as_str()).unwrap_or("");
        if !FLOWS.contains(&f) {
            return bad(422, format!("invalid flow {f}"));
        }
        Ok(f.to_string())
    };
    let password = || text("password").map(String::from).unwrap_or_else(random_password);
    let v = match protocol {
        "vmess" => json!({"id": uuid()?}),
        "vless" => json!({"id": uuid()?, "flow": flow()?}),
        "trojan" => json!({"password": password(), "flow": flow()?}),
        "shadowsocks" => {
            let m = text("method").unwrap_or("chacha20-ietf-poly1305");
            if !SS_METHODS.contains(&m) {
                return bad(422, format!("invalid method {m}"));
            }
            json!({"password": password(), "method": m})
        }
        _ => return bad(422, format!("unknown proxy type {protocol}")),
    };
    Ok(v.as_object().unwrap().clone())
}

/// The old MySQL DEFAULT_FLOW trigger: new VLESS proxies with an empty flow get vision.
fn default_flow(protocol: &str, s: &mut Map<String, Value>) {
    if protocol == "vless" && s.get("flow").and_then(|f| f.as_str()) == Some("") {
        s.insert("flow".into(), json!("xtls-rprx-vision"));
    }
}

/// Xray indexes users by UUID, so a key shared with another user would misbill
/// traffic and break the other account. Reject it.
fn ensure_unique<Q: Queryable>(c: &mut Q, user_id: i64, protocol: &str, s: &Map<String, Value>) -> Result<()> {
    let (key, path) = match s.get("id").and_then(|v| v.as_str()) {
        Some(v) => (v.to_string(), "$.id"),
        None => (s.get("password").and_then(|v| v.as_str()).unwrap_or("").to_string(), "$.password"),
    };
    let sql = format!("SELECT id FROM proxies WHERE type=? AND user_id<>? AND LOWER(JSON_UNQUOTE(JSON_EXTRACT(settings,'{path}')))=LOWER(?) LIMIT 1");
    if one(c, &sql, p![db_type(protocol), user_id, key])?.is_some() {
        return bad(409, "This id or password is already used by another user");
    }
    Ok(())
}

fn set_excluded<Q: Queryable>(c: &mut Q, proxy_id: i64, tags: &[String]) -> Result<()> {
    exec(c, "DELETE FROM exclude_inbounds_association WHERE proxy_id=?", p![proxy_id])?;
    for t in tags {
        ensure_inbound(c, t)?;
        exec(c, "INSERT INTO exclude_inbounds_association(proxy_id,inbound_tag) VALUES(?,?)", p![proxy_id, t])?;
    }
    Ok(())
}

/// Make sure an inbound tag exists, with Marzban's default host when new.
pub fn ensure_inbound<Q: Queryable>(c: &mut Q, tag: &str) -> Result<()> {
    if one(c, "SELECT id FROM inbounds WHERE tag=?", p![tag])?.is_none() {
        exec(c, "INSERT INTO inbounds(tag) VALUES(?)", p![tag])?;
        exec(c, "INSERT INTO hosts(remark,address,inbound_tag,security,alpn,fingerprint,mux_enable,random_user_agent,use_sni_as_host,is_disabled) VALUES('🚀 Marz ({USERNAME}) [{PROTOCOL} - {TRANSPORT}]','{SERVER_IP}',?,'inbound_default','none','none',0,0,0,0)", p![tag])?;
    }
    Ok(())
}

fn int_field(body: &Value, k: &str) -> Result<Option<i64>> {
    match body.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(n.as_i64().or_else(|| n.as_f64().map(|f| f as i64))),
        _ if k == "data_limit" => invalid(k, "Value error, data_limit must be an integer or a float, not a string"),
        _ => invalid(k, "Input should be a valid number"),
    }
}
fn str_field<'a>(body: &'a Value, k: &str) -> Option<&'a str> {
    body.get(k).and_then(|v| v.as_str())
}
fn datetime_field(body: &Value, k: &str) -> Result<Option<String>> {
    match body.get(k) {
        Some(Value::String(s)) if !s.is_empty() => {
            let t = chrono::DateTime::parse_from_rfc3339(s)
                .map(|d| d.naive_utc())
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f"))
                .map_err(|_| ApiError(422, format!("invalid {k}")))?;
            Ok(Some(t.format("%Y-%m-%d %H:%M:%S%.6f").to_string()))
        }
        Some(Value::Number(n)) => Ok(n.as_i64().filter(|x| *x > 0).and_then(|x| chrono::DateTime::from_timestamp(x, 0)).map(|d| d.format("%Y-%m-%d %H:%M:%S%.6f").to_string())),
        _ => Ok(None),
    }
}

fn check_tags(x: &XrayConfig, inbounds: Option<&Map<String, Value>>) -> Result<()> {
    for tags in inbounds.iter().flat_map(|m| m.values()) {
        for t in tags.as_array().into_iter().flatten() {
            let t = t.as_str().unwrap_or("");
            if !x.inbounds.contains_key(t) {
                return invalid("inbounds", format!("Value error, Inbound {t} doesn't exist"));
            }
        }
    }
    Ok(())
}

fn excluded_for(x: &XrayConfig, protocol: &str, selected: &Value) -> Vec<String> {
    let sel: Vec<&str> = selected.as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
    x.tags_for(protocol).into_iter().filter(|t| !sel.contains(&t.as_str())).collect()
}

const STRATEGIES: [&str; 5] = ["no_reset", "day", "week", "month", "year"];

fn save_next_plan<Q: Queryable>(c: &mut Q, user_id: i64, v: &Value) -> Result<()> {
    exec(c, "DELETE FROM next_plans WHERE user_id=?", p![user_id])?;
    if v.is_object() {
        exec(c, "INSERT INTO next_plans(user_id,data_limit,expire,add_remaining_traffic,fire_on_either) VALUES(?,?,?,?,?)",
            p![user_id, int_field(v, "data_limit")?.unwrap_or(0), int_field(v, "expire")?,
                v["add_remaining_traffic"].as_bool().unwrap_or(false), v["fire_on_either"].as_bool().unwrap_or(true)])?;
    }
    Ok(())
}

pub fn create(db: &Db, x: &XrayConfig, body: &Value, admin_id: Option<i64>) -> Result<User> {
    let username = str_field(body, "username").unwrap_or("");
    if !valid_username(username) {
        return invalid("username", "Value error, Username only can be 3 to 32 characters and contain a-z, 0-9, and underscores in between.");
    }
    let proxies = body["proxies"].as_object().filter(|m| !m.is_empty()).ok_or_else(|| ValidationError(json!({"proxies":"Value error, Each user needs at least one proxy"})))?;
    let inbounds = body["inbounds"].as_object();
    check_tags(x, inbounds)?;
    let status = str_field(body, "status").unwrap_or("active");
    if !matches!(status, "active" | "on_hold") {
        return invalid("status", "Input should be 'active' or 'on_hold'");
    }
    let expire = int_field(body, "expire")?.filter(|v| *v != 0);
    let hold = int_field(body, "on_hold_expire_duration")?.filter(|v| *v != 0);
    if status == "on_hold" && hold.is_none() {
        return invalid("status", "Value error, User cannot be on hold without a valid on_hold_expire_duration.");
    }
    if status == "on_hold" && expire.is_some() {
        return bad(422, "User cannot be on hold with specified expire.");
    }
    let limit = int_field(body, "data_limit")?;
    if limit.map_or(false, |v| v < 0) {
        return invalid("data_limit", "Input should be greater than or equal to 0");
    }
    let strategy = str_field(body, "data_limit_reset_strategy").unwrap_or("no_reset");
    if !STRATEGIES.contains(&strategy) {
        return bad(422, "invalid data_limit_reset_strategy");
    }
    let note = str_field(body, "note");
    if note.map_or(false, |n| n.chars().count() > 500) {
        return invalid("note", "Value error, User's note can be a maximum of 500 character");
    }
    let mut c = db.conn()?;
    let mut tx = c.start_transaction(TxOpts::default())?;
    lock_proxy_writes(&mut tx)?;
    if one(&mut tx, "SELECT id FROM users WHERE username=?", p![username])?.is_some() {
        return bad(409, "User already exists");
    }
    let (_, id) = exec(&mut tx,
        "INSERT INTO users(username,status,used_traffic,data_limit,expire,created_at,admin_id,data_limit_reset_strategy,note,on_hold_expire_duration,on_hold_timeout,auto_delete_in_days) VALUES(?,?,0,?,?,?,?,?,?,?,?,?)",
        p![username, status, limit.filter(|v| *v != 0), expire, now_str(), admin_id, strategy, note, hold,
            datetime_field(body, "on_hold_timeout")?, int_field(body, "auto_delete_in_days")?],
    )?;
    let id = id as i64;
    crate::db::require_bound_sub(&mut tx, id)?;
    for (protocol, settings) in proxies {
        if x.tags_for(protocol).is_empty() {
            return bad(400, format!("Protocol {protocol} is disabled on your server"));
        }
        let mut s = normalize_settings(protocol, settings)?;
        default_flow(protocol, &mut s);
        ensure_unique(&mut tx, id, protocol, &s)?;
        let (_, pid) = exec(&mut tx, "INSERT INTO proxies(user_id,type,settings) VALUES(?,?,?)", p![id, db_type(protocol), Value::Object(s).to_string()])?;
        let pid = pid as i64;
        let selected = inbounds.and_then(|m| m.get(protocol)).filter(|v| v.as_array().map_or(false, |a| !a.is_empty()));
        if body.get("inbounds").is_none() {
            set_excluded(&mut tx, pid, &x.tags_for(protocol))?;
        } else if let Some(sel) = selected {
            set_excluded(&mut tx, pid, &excluded_for(x, protocol, sel))?;
        }
    }
    save_next_plan(&mut tx, id, &body["next_plan"])?;
    enqueue_xray(&mut tx, id, username)?;
    let result = by_id(&mut tx, id)?;
    tx.commit()?;
    Ok(result)
}

#[derive(Clone, Copy)]
pub enum OwnerCheck {
    Any,
    Owner(i64),
}
pub fn by_id<Q: Queryable>(c: &mut Q, id: i64) -> Result<User> {
    load(c, "WHERE id=?", p![id])?.pop().ok_or_else(|| ApiError(404, "User not found".into()).into())
}

fn check_owner<Q: Queryable>(c: &mut Q, id: i64, owner: OwnerCheck) -> Result<()> {
    let Some(r) = one(c, "SELECT admin_id FROM users WHERE id=? FOR UPDATE", p![id])? else {
        return bad(404, "User not found");
    };
    if let OwnerCheck::Owner(expected) = owner {
        if r.i("admin_id") != Some(expected) { return bad(403, "You're not allowed"); }
    }
    Ok(())
}

pub fn modify(db: &Db, x: &XrayConfig, user: &User, body: &Value, owner: OwnerCheck) -> Result<User> {
    let inbounds = body["inbounds"].as_object();
    check_tags(x, inbounds)?;
    let id = user.id();
    let mut c = db.conn()?;
    let mut tx = c.start_transaction(TxOpts::default())?;
    lock_proxy_writes(&mut tx)?;
    check_owner(&mut tx, id, owner)?;
    let user = load(&mut tx, "WHERE id=?", p![user.id()])?.pop().ok_or_else(|| ApiError(404, "User not found".into()))?;
    if let Some(proxies) = body["proxies"].as_object().filter(|m| !m.is_empty()) {
        for (protocol, settings) in proxies {
            if x.tags_for(protocol).is_empty() {
                return bad(400, format!("Protocol {protocol} is disabled on your server"));
            }
            let existing = user.proxies.iter().find(|p| &p.protocol == protocol);
            // Fields left out keep their current value so a partial edit never rotates a key.
            let mut merged = existing.map(|p| p.settings.clone()).unwrap_or_default();
            for (k, v) in settings.as_object().into_iter().flatten() {
                merged.insert(k.clone(), v.clone());
            }
            let mut s = normalize_settings(protocol, &Value::Object(merged))?;
            ensure_unique(&mut tx, id, protocol, &s)?;
            match existing {
                Some(p) => {
                    exec(&mut tx, "UPDATE proxies SET settings=? WHERE id=?", p![Value::Object(s).to_string(), p.id])?;
                }
                None => {
                    default_flow(protocol, &mut s);
                    exec(&mut tx, "INSERT INTO proxies(user_id,type,settings) VALUES(?,?,?)", p![id, db_type(protocol), Value::Object(s).to_string()])?;
                }
            }
        }
        for p in user.proxies.iter().filter(|p| !proxies.contains_key(&p.protocol)) {
            exec(&mut tx, "DELETE FROM exclude_inbounds_association WHERE proxy_id=?", p![p.id])?;
            exec(&mut tx, "DELETE FROM proxies WHERE id=?", p![p.id])?;
        }
    }
    for (protocol, sel) in inbounds.into_iter().flatten() {
        let pid: Option<i64> = one(&mut tx, "SELECT id FROM proxies WHERE user_id=? AND lower(type)=?", p![id, protocol])?.and_then(|r| r.i("id"));
        if let Some(pid) = pid {
            set_excluded(&mut tx, pid, &excluded_for(x, protocol, sel))?;
        }
    }
    let used = user.row.i("used_traffic").unwrap_or(0);
    let mut status = user.status().to_string();
    if let Some(s) = str_field(body, "status") {
        if !matches!(s, "active" | "disabled" | "on_hold") {
            return bad(422, "invalid status");
        }
        if s == "on_hold" && int_field(body, "on_hold_expire_duration")?.unwrap_or(0) == 0 {
            return invalid("status", "Value error, User cannot be on hold without a valid on_hold_expire_duration.");
        }
        if s == "on_hold" && int_field(body, "expire")?.unwrap_or(0) != 0 {
            return bad(422, "User cannot be on hold with specified expire.");
        }
        status = s.to_string();
    }
    if let Some(limit) = int_field(body, "data_limit")? {
        if limit < 0 {
            return invalid("data_limit", "Input should be greater than or equal to 0");
        }
        exec(&mut tx, "UPDATE users SET data_limit=? WHERE id=?", p![Some(limit).filter(|v| *v != 0), id])?;
        if !matches!(status.as_str(), "expired" | "disabled") {
            if limit == 0 || used < limit {
                if status != "on_hold" {
                    status = "active".into();
                }
            } else {
                status = "limited".into();
            }
        }
    }
    if let Some(expire) = int_field(body, "expire")? {
        exec(&mut tx, "UPDATE users SET expire=? WHERE id=?", p![Some(expire).filter(|v| *v != 0), id])?;
        if matches!(status.as_str(), "active" | "expired") {
            status = if expire == 0 || expire > chrono::Utc::now().timestamp() { "active".into() } else { "expired".into() };
        }
    }
    if status != user.status() {
        exec(&mut tx, "UPDATE users SET status=?, last_status_change=? WHERE id=?", p![status, now_str(), id])?;
    }
    if let Some(n) = str_field(body, "note") {
        if n.chars().count() > 500 {
            return invalid("note", "Value error, User's note can be a maximum of 500 character");
        }
        exec(&mut tx, "UPDATE users SET note=? WHERE id=?", p![Some(n).filter(|v| !v.is_empty()), id])?;
    }
    if let Some(s) = str_field(body, "data_limit_reset_strategy") {
        if !STRATEGIES.contains(&s) {
            return bad(422, "invalid data_limit_reset_strategy");
        }
        exec(&mut tx, "UPDATE users SET data_limit_reset_strategy=? WHERE id=?", p![s, id])?;
    }
    if let Some(t) = datetime_field(body, "on_hold_timeout")? {
        exec(&mut tx, "UPDATE users SET on_hold_timeout=? WHERE id=?", p![t, id])?;
    }
    if let Some(d) = int_field(body, "on_hold_expire_duration")?.filter(|v| *v != 0) {
        exec(&mut tx, "UPDATE users SET on_hold_expire_duration=? WHERE id=?", p![d, id])?;
    }
    if let Some(d) = int_field(body, "auto_delete_in_days")? {
        exec(&mut tx, "UPDATE users SET auto_delete_in_days=? WHERE id=?", p![d, id])?;
    }
    // Marzban clears the next plan when an edit carries none.
    if body.get("next_plan").is_some() {
        save_next_plan(&mut tx, id, &body["next_plan"])?;
    }
    exec(&mut tx, "UPDATE users SET edit_at=? WHERE id=?", p![now_str(), id])?;
    enqueue_existing(&mut tx, id)?;
    let result = by_id(&mut tx, id)?;
    tx.commit()?;
    Ok(result)
}

#[derive(Clone, Copy)]
pub enum DeleteGuard {
    Always,
    ExpiredWindow { after: i64, before: i64 },
    AutoDelete { now: i64, days: i64, include_limited: bool },
}

/// Delete a user. Setting `user_id` to NULL on usage logs preserves the
/// original trigger accounting. Guarded sweeps re-check eligibility under lock.
pub fn delete(c: &mut Conn, id: i64, owner: OwnerCheck) -> Result<()> {
    delete_guarded(c, id, owner, DeleteGuard::Always).map(|_| ())
}

pub fn delete_guarded(c: &mut Conn, id: i64, owner: OwnerCheck, guard: DeleteGuard) -> Result<bool> {
    let mut tx = c.start_transaction(TxOpts::default())?;
    let Some(r) = one(&mut tx, "SELECT admin_id,status,expire,last_status_change,auto_delete_in_days FROM users WHERE id=? FOR UPDATE", p![id])? else {
        return if matches!(guard, DeleteGuard::Always) { bad(404, "User not found") } else { Ok(false) };
    };
    if let OwnerCheck::Owner(expected) = owner {
        if r.i("admin_id") != Some(expected) {
            return if matches!(guard, DeleteGuard::Always) { bad(403, "You're not allowed") } else { Ok(false) };
        }
    }
    let status = r.s("status").unwrap_or("");
    let eligible = match guard {
        DeleteGuard::Always => true,
        DeleteGuard::ExpiredWindow { after, before } => matches!(status, "expired" | "limited")
            && r.i("expire").is_some_and(|e| e > 0 && (after..=before).contains(&e)),
        DeleteGuard::AutoDelete { now, days, include_limited } => {
            let days = r.i("auto_delete_in_days").unwrap_or(days);
            (status == "expired" || (status == "limited" && include_limited)) && days >= 0
                && r.s("last_status_change").and_then(ts).and_then(|t| days.checked_mul(86400).and_then(|d| t.checked_add(d))).is_some_and(|end| end <= now)
        }
    };
    if !eligible { return Ok(false); }
    crate::billing::before_delete(&mut tx, id)?;
    exec(&mut tx, "UPDATE user_usage_logs SET user_id=NULL WHERE user_id=?", p![id])?;
    exec(&mut tx, "DELETE FROM exclude_inbounds_association WHERE proxy_id IN (SELECT id FROM proxies WHERE user_id=?)", p![id])?;
    for t in ["proxies", "next_plans", "node_user_usages", "notification_reminders"] {
        exec(&mut tx, &format!("DELETE FROM {t} WHERE user_id=?"), p![id])?;
    }
    enqueue_existing(&mut tx, id)?;
    exec(&mut tx, "DELETE FROM marzlite_sub_bound_accounts WHERE user_id=?", p![id])?;
    exec(&mut tx, "DELETE FROM users WHERE id=?", p![id])?;
    tx.commit()?;
    Ok(true)
}

/// The `admin_edit_permission` trigger rejects some resets with SQLSTATE 45000.
fn reset_error(e: anyhow::Error) -> anyhow::Error {
    if e.to_string().contains("Edit is not allowed") {
        ApiError(403, "Edit is not allowed.".into()).into()
    } else {
        e
    }
}

pub fn reset_usage(c: &mut Conn, id: i64, owner: OwnerCheck) -> Result<User> {
    let mut tx = c.start_transaction(TxOpts::default())?;
    check_owner(&mut tx, id, owner)?;
    exec(&mut tx, "INSERT INTO user_usage_logs(user_id,used_traffic_at_reset,reset_at) SELECT id,COALESCE(used_traffic,0),? FROM users WHERE id=?", p![now_str(), id])?;
    exec(&mut tx, "UPDATE users SET used_traffic=0, status=IF(status IN ('expired','disabled'),status,'active') WHERE id=?", p![id]).map_err(reset_error)?;
    exec(&mut tx, "DELETE FROM node_user_usages WHERE user_id=?", p![id])?;
    exec(&mut tx, "DELETE FROM next_plans WHERE user_id=?", p![id])?;
    enqueue_existing(&mut tx, id)?;
    let result = by_id(&mut tx, id)?;
    tx.commit()?;
    Ok(result)
}

/// Bulk reset is restricted to the authenticated DB admin's own users.
/// Unlike a single reset, it clears reset history and preserves on-hold status.
pub fn reset_owned_usage(c: &mut Conn, admin_id: i64) -> Result<Vec<i64>> {
    let mut tx = c.start_transaction(TxOpts::default())?;
    let admin = one(&mut tx, "SELECT is_sudo FROM admins WHERE id=? FOR UPDATE", p![admin_id])?;
    if !admin.is_some_and(|a| a.b("is_sudo")) {
        return bad(403, "You're not allowed");
    }
    let mut ids = Vec::new();
    for u in rows(&mut tx, "SELECT id,username FROM users WHERE admin_id=? ORDER BY id FOR UPDATE", p![admin_id])? {
        let id = u.i("id").ok_or_else(|| anyhow::anyhow!("missing user id"))?;
        for table in ["user_usage_logs", "node_user_usages", "next_plans"] {
            exec(&mut tx, &format!("DELETE FROM {table} WHERE user_id=?"), p![id])?;
        }
        exec(&mut tx, "UPDATE users SET used_traffic=0, status=IF(status IN ('on_hold','expired','disabled'),status,'active') WHERE id=? AND admin_id=?", p![id, admin_id]).map_err(reset_error)?;
        enqueue_xray(&mut tx, id, u.s("username").ok_or_else(|| anyhow::anyhow!("missing username"))?)?;
        ids.push(id);
    }
    tx.commit()?;
    Ok(ids)
}

pub fn apply_next_plan(c: &mut Conn, id: i64, owner: OwnerCheck) -> Result<User> {
    match apply_next_locked(c, id, owner, None)? {
        Some(user) => Ok(user),
        None => bad(404, "User doesn't have next plan"),
    }
}

pub fn apply_due_next_plan(c: &mut Conn, id: i64, now: i64) -> Result<Option<User>> {
    apply_next_locked(c, id, OwnerCheck::Any, Some(now))
}

fn apply_next_locked(c: &mut Conn, id: i64, owner: OwnerCheck, due_at: Option<i64>) -> Result<Option<User>> {
    let mut tx = c.start_transaction(TxOpts::default())?;
    check_owner(&mut tx, id, owner)?;
    let Some(plan) = one(&mut tx, "SELECT * FROM next_plans WHERE user_id=?", p![id])? else {
        return Ok(None);
    };
    let u = one(&mut tx, "SELECT * FROM users WHERE id=?", p![id])?.unwrap();
    if let Some(now) = due_at {
        let limit = u.i("data_limit").unwrap_or(0);
        let expiry = u.i("expire").unwrap_or(0);
        let reached_limit = limit > 0 && u.i("used_traffic").unwrap_or(0) >= limit;
        let expired = expiry > 0 && expiry <= now;
        let ready = if plan.b("fire_on_either") { reached_limit || expired } else { reached_limit && expired };
        if u.s("status") != Some("active") || !ready { return Ok(None); }
    }
    // Intentional difference from Marzban, which inverts this flag and fails on
    // users without a data limit: leftover traffic is added only when asked for.
    let left = (u.i("data_limit").unwrap_or(0) - u.i("used_traffic").unwrap_or(0)).max(0);
    let new = plan.i("data_limit").unwrap_or(0);
    let limit = if new == 0 { None } else { Some(new + if plan.b("add_remaining_traffic") { left } else { 0 }) };
    // A plan without a duration means no expiry, not "expired now".
    let expire = plan.i("expire").filter(|v| *v > 0).map(|v| chrono::Utc::now().timestamp() + v);
    exec(&mut tx, "INSERT INTO user_usage_logs(user_id,used_traffic_at_reset,reset_at) VALUES(?,?,?)", p![id, u.i("used_traffic").unwrap_or(0), now_str()])?;
    exec(&mut tx, "DELETE FROM node_user_usages WHERE user_id=?", p![id])?;
    exec(&mut tx, "UPDATE users SET status='active', data_limit=?, expire=?, used_traffic=0 WHERE id=?", p![limit, expire, id]).map_err(reset_error)?;
    exec(&mut tx, "DELETE FROM next_plans WHERE user_id=?", p![id])?;
    enqueue_existing(&mut tx, id)?;
    let result = by_id(&mut tx, id)?;
    tx.commit()?;
    Ok(Some(result))
}

pub fn revoke_sub(c: &mut Conn, user: &User, owner: OwnerCheck) -> Result<User> {
    let mut tx = c.start_transaction(TxOpts::default())?;
    lock_proxy_writes(&mut tx)?;
    check_owner(&mut tx, user.id(), owner)?;
    let user = load(&mut tx, "WHERE id=?", p![user.id()])?.pop().ok_or_else(|| ApiError(404, "User not found".into()))?;
    for p in &user.proxies {
        let mut s = p.settings.clone();
        if s.contains_key("id") {
            s.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
        }
        if s.contains_key("password") {
            s.insert("password".into(), json!(random_password()));
        }
        exec(&mut tx, "UPDATE proxies SET settings=? WHERE id=?", p![Value::Object(s).to_string(), p.id])?;
    }
    // Use a strictly increasing generation even if two rotations land in one second.
    exec(&mut tx, "UPDATE users SET sub_revoked_at=GREATEST(UTC_TIMESTAMP(), COALESCE(TIMESTAMPADD(SECOND,1,sub_revoked_at),UTC_TIMESTAMP())), edit_at=UTC_TIMESTAMP() WHERE id=?", p![user.id()])?;
    crate::db::require_bound_sub(&mut tx, user.id())?;
    enqueue_existing(&mut tx, user.id())?;
    let result = by_id(&mut tx, user.id())?;
    tx.commit()?;
    Ok(result)
}

pub fn lifetime_usage<Q: Queryable>(c: &mut Q, id: i64, used: i64) -> i64 {
    one(c, "SELECT CAST(COALESCE(SUM(used_traffic_at_reset),0) AS SIGNED) AS s FROM user_usage_logs WHERE user_id=?", p![id])
        .ok().flatten().and_then(|r| r.i("s")).unwrap_or(0) + used
}

pub fn created_ts(u: &User) -> i64 {
    u.row.s("created_at").and_then(ts).unwrap_or(0)
}

#[cfg(test)]
mod bulk_reset_regression {
    use super::*;

    #[test]
    #[ignore = "requires isolated loopback MySQL test schema"]
    fn resets_only_calling_owner_and_preserves_on_hold() -> Result<()> {
        let url = std::env::var("MARZLITE_RESET_TEST_DB")?;
        assert!(url.split_once('@').is_some_and(|(_, dest)| dest.starts_with("127.0.0.1:") && dest.ends_with("/marzlite_reset_regression")));
        let db = Db::open(&url)?;
        let mut c = db.conn()?;
        for table in ["users", "admins", "user_usage_logs", "node_user_usages", "next_plans", "marzlite_xray_queue", "proxies", "exclude_inbounds_association", "notification_reminders", "marzlite_sub_bound_accounts"] {
            c.query_drop(format!("DROP TABLE IF EXISTS {table}"))?;
        }
        c.query_drop("CREATE TABLE admins (id BIGINT PRIMARY KEY, is_sudo BOOL NOT NULL)")?;
        c.query_drop("CREATE TABLE users (id BIGINT PRIMARY KEY, admin_id BIGINT NULL, username VARCHAR(64), used_traffic BIGINT, status VARCHAR(16), expire BIGINT NULL, last_status_change DATETIME NULL, auto_delete_in_days INT NULL, INDEX(admin_id))")?;
        c.query_drop("INSERT INTO admins VALUES (10,1),(20,1),(30,0)")?;
        c.query_drop("INSERT INTO users(id,admin_id,username,used_traffic,status) VALUES (1,10,'hold',99,'on_hold'),(2,10,'limit',88,'limited'),(3,20,'other',77,'on_hold'),(4,NULL,'orphan',66,'limited'),(5,30,'regular',55,'limited')")?;
        for table in ["user_usage_logs", "node_user_usages", "next_plans"] {
            c.query_drop(format!("CREATE TABLE {table} (user_id BIGINT NULL, INDEX(user_id))"))?;
            c.query_drop(format!("INSERT INTO {table} VALUES (1),(2),(3),(4),(5)"))?;
        }
        crate::db::init_xray_queue(&db)?;
        crate::db::init_subscription_state(&db)?;
        assert!(reset_owned_usage(&mut c, 30).is_err());
        assert!(reset_owned_usage(&mut c, 99).is_err());
        assert_eq!(reset_owned_usage(&mut c, 10)?, vec![1, 2]);
        let got: Vec<(u64, u64, String)> = c.query("SELECT id,used_traffic,status FROM users ORDER BY id")?;
        assert_eq!(got, vec![(1,0,"on_hold".into()), (2,0,"active".into()), (3,77,"on_hold".into()), (4,66,"limited".into()), (5,55,"limited".into())]);
        for table in ["user_usage_logs", "node_user_usages", "next_plans"] {
            let remaining: Vec<u64> = c.query(format!("SELECT user_id FROM {table} ORDER BY user_id"))?;
            assert_eq!(remaining, vec![3, 4, 5]);
        }
        let queue: Vec<u64> = c.query("SELECT user_id FROM marzlite_xray_queue WHERE user_id>0 ORDER BY user_id")?;
        assert_eq!(queue, vec![1, 2]);
        c.query_drop("CREATE TABLE proxies (id BIGINT PRIMARY KEY,user_id BIGINT)")?;
        c.query_drop("CREATE TABLE exclude_inbounds_association (proxy_id BIGINT)")?;
        c.query_drop("CREATE TABLE notification_reminders (user_id BIGINT)")?;
        c.query_drop("UPDATE users SET expire=100, last_status_change='2026-01-01 00:00:00' WHERE id IN (2,3)")?;
        let guard = DeleteGuard::ExpiredWindow { after: 0, before: 200 };
        // The requested user was renewed or reassigned after a list query.
        assert!(!delete_guarded(&mut c, 2, OwnerCheck::Owner(10), guard)?);
        c.query_drop("UPDATE users SET status='expired' WHERE id=3")?;
        assert!(!delete_guarded(&mut c, 3, OwnerCheck::Owner(10), guard)?);
        let recent = DeleteGuard::AutoDelete { now:1767225700, days:2, include_limited:false };
        assert!(!delete_guarded(&mut c, 3, OwnerCheck::Any, recent)?);
        assert!(delete_guarded(&mut c, 3, OwnerCheck::Owner(20), guard)?);
        assert!(one(&mut c, "SELECT id FROM users WHERE id=3", p![])?.is_none());
        Ok(())
    }
}
