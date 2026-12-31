//! System stats, inbounds, hosts and core endpoints.
use crate::api::{Admin, App};
use crate::db::{exec, one, rows, RowExt, TxOpts};
use crate::p;
use crate::users::{ensure_inbound, ApiError};
use crate::xray_config::XrayConfig;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};
use std::sync::Mutex;
use std::time::Instant;

type Res = Result<Json<Value>, crate::api::Fail>;

fn sudo(a: &Admin) -> Result<(), crate::api::Fail> {
    if a.sudo { Ok(()) } else { Err(ApiError(403, "You're not allowed".into()).into()) }
}

pub(crate) fn meminfo() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let f = |k: &str| s.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * 1024;
    (f("MemTotal:"), f("MemTotal:").saturating_sub(f("MemAvailable:")))
}
pub(crate) fn cpu() -> f64 {
    static LAST: Mutex<(u64, u64)> = Mutex::new((0, 0));
    let s = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let v: Vec<u64> = s.lines().next().unwrap_or("").split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    let (total, idle) = (v.iter().take(8).sum::<u64>(), v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0));
    let mut l = LAST.lock().unwrap();
    let (dt, di) = (total.saturating_sub(l.0), idle.saturating_sub(l.1));
    *l = (total, idle);
    if dt == 0 { 0.0 } else { ((dt - di.min(dt)) as f64 * 1000.0 / dt as f64).round() / 10.0 }
}
/// (incoming, outgoing) bytes per second since the previous call.
fn bandwidth() -> (u64, u64) {
    static LAST: Mutex<Option<(Instant, u64, u64)>> = Mutex::new(None);
    let s = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
    let (mut rx, mut tx) = (0u64, 0u64);
    for l in s.lines().skip(2) {
        let Some((name, rest)) = l.split_once(':') else { continue };
        if name.trim() == "lo" { continue; }
        let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        rx += v.first().copied().unwrap_or(0);
        tx += v.get(8).copied().unwrap_or(0);
    }
    let mut l = LAST.lock().unwrap();
    let out = match *l {
        Some((t, r, w)) => {
            let d = t.elapsed().as_secs_f64().max(0.5);
            ((rx.saturating_sub(r) as f64 / d) as u64, (tx.saturating_sub(w) as f64 / d) as u64)
        }
        None => (0, 0),
    };
    *l = Some((Instant::now(), rx, tx));
    out
}

async fn system(State(app): State<App>, admin: Admin) -> Res {
    let mut c = app.db.conn()?;
    let mine = if admin.sudo { String::new() } else { format!(" WHERE admin_id={}", admin.id.unwrap_or(-1)) };
    let mut counts: Map<String, Value> = Map::new();
    let mut total = 0;
    for r in rows(&mut c, &format!("SELECT status, COUNT(*) AS n FROM users{mine} GROUP BY status"), p![])? {
        total += r.i("n").unwrap_or(0);
        counts.insert(r.s("status").unwrap_or("").to_string(), r.v("n"));
    }
    let n = |k: &str| counts.get(k).cloned().unwrap_or(json!(0));
    let since = (chrono::Utc::now() - chrono::Duration::hours(24)).format("%Y-%m-%d %H:%M:%S").to_string();
    let online = one(&mut c, "SELECT COUNT(*) AS n FROM users WHERE online_at>=?", p![since])?.and_then(|r| r.i("n")).unwrap_or(0);
    let sys = one(&mut c, "SELECT uplink,downlink FROM `system` LIMIT 1", p![])?.unwrap_or_default();
    let (mt, mu) = meminfo();
    let (bin, bout) = bandwidth();
    Ok(Json(json!({"version": "0.8.4", "mem_total": mt, "mem_used": mu,
        "cpu_cores": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1), "cpu_usage": cpu(),
        "total_user": total, "online_users": online, "users_active": n("active"), "users_on_hold": n("on_hold"),
        "users_disabled": n("disabled"), "users_expired": n("expired"), "users_limited": n("limited"),
        "incoming_bandwidth": sys.v("uplink"), "outgoing_bandwidth": sys.v("downlink"),
        "incoming_bandwidth_speed": bin, "outgoing_bandwidth_speed": bout})))
}

async fn inbounds(State(app): State<App>, _a: Admin) -> Res {
    let m: Map<String, Value> = app.xcfg().by_protocol().into_iter().map(|(k, v)| {
        let list: Vec<Value> = v.as_array().unwrap().iter()
            .map(|i| json!({"tag": i["tag"], "protocol": i["protocol"], "network": i["network"], "tls": i["tls"], "port": i["port"]}))
            .collect();
        (k, json!(list))
    }).collect();
    Ok(Json(Value::Object(m)))
}

fn hosts_of(app: &App) -> anyhow::Result<Value> {
    let mut c = app.db.conn()?;
    let mut out = Map::new();
    for tag in app.xcfg().inbounds.keys() {
        ensure_inbound(&mut c, tag)?;
        let list: Vec<Value> = rows(&mut c, "SELECT * FROM hosts WHERE inbound_tag=? ORDER BY id", p![tag])?.iter().map(|h| {
            let enumv = |k: &str| match h.s(k) { Some("none") | None => "".to_string(), Some(v) => v.to_string() };
            let ob = |k: &str| if h.v(k).is_null() { Value::Null } else { json!(h.b(k)) };
            json!({"remark": h.v("remark"), "address": h.v("address"), "port": h.v("port"), "sni": h.v("sni"), "host": h.v("host"), "path": h.v("path"),
                "security": h.v("security"), "alpn": enumv("alpn"), "fingerprint": enumv("fingerprint"), "allowinsecure": ob("allowinsecure"),
                "is_disabled": ob("is_disabled"), "mux_enable": ob("mux_enable"), "fragment_setting": h.v("fragment_setting"),
                "noise_setting": h.v("noise_setting"), "random_user_agent": ob("random_user_agent"), "use_sni_as_host": ob("use_sni_as_host")})
        }).collect();
        out.insert(tag.clone(), json!(list));
    }
    Ok(Value::Object(out))
}
async fn get_hosts(State(app): State<App>, a: Admin) -> Res {
    sudo(&a)?;
    Ok(Json(hosts_of(&app)?))
}

const ALPN: [&str; 6] = ["h3", "h2", "http/1.1", "h3,h2,http/1.1", "h3,h2", "h2,http/1.1"];
const FP: [&str; 10] = ["chrome", "firefox", "safari", "ios", "android", "edge", "360", "qq", "random", "randomized"];

async fn put_hosts(State(app): State<App>, a: Admin, Json(body): Json<Map<String, Value>>) -> Res {
    sudo(&a)?;
    let x = app.xcfg();
    let bad = |m: String| -> crate::api::Fail { ApiError(400, m).into() };
    for tag in body.keys() {
        if !x.inbounds.contains_key(tag) {
            return Err(bad(format!("Inbound {tag} doesn't exist")));
        }
    }
    let mut c = app.db.conn()?;
    let mut tx = c.start_transaction(TxOpts::default())?;
    for (tag, list) in &body {
        ensure_inbound(&mut tx, tag)?;
        exec(&mut tx, "DELETE FROM hosts WHERE inbound_tag=?", p![tag])?;
        for h in list.as_array().into_iter().flatten() {
            let s = |k: &str| h[k].as_str().map(String::from);
            let pick = |k: &str, allowed: &[&str]| -> Result<String, crate::api::Fail> {
                match h[k].as_str().unwrap_or("") {
                    "" | "none" => Ok("none".into()),
                    v if allowed.contains(&v) => Ok(v.into()),
                    v => Err(bad(format!("invalid {k} {v}"))),
                }
            };
            let security = s("security").unwrap_or_else(|| "inbound_default".into());
            if !["inbound_default", "none", "tls"].contains(&security.as_str()) {
                return Err(bad("invalid security".into()));
            }
            let (Some(remark), Some(address)) = (s("remark"), s("address")) else { return Err(bad("remark and address are required".into())) };
            exec(&mut tx, "INSERT INTO hosts(remark,address,port,inbound_tag,sni,host,security,alpn,fingerprint,allowinsecure,is_disabled,path,mux_enable,fragment_setting,random_user_agent,noise_setting,use_sni_as_host) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                p![remark, address, h["port"].as_i64(), tag, s("sni"), s("host"), security, pick("alpn", &ALPN)?, pick("fingerprint", &FP)?,
                    h["allowinsecure"].as_bool(), h["is_disabled"].as_bool().unwrap_or(false), s("path"), h["mux_enable"].as_bool().unwrap_or(false),
                    s("fragment_setting"), h["random_user_agent"].as_bool().unwrap_or(false), s("noise_setting"), h["use_sni_as_host"].as_bool().unwrap_or(false)])?;
        }
    }
    tx.commit()?;
    Ok(Json(hosts_of(&app)?))
}

async fn core(State(app): State<App>, _a: Admin) -> Res {
    Ok(Json(json!({"version": app.xray.version(), "started": app.xray.started(), "logs_websocket": "/api/core/logs"})))
}
async fn core_restart(State(app): State<App>, a: Admin) -> Res {
    sudo(&a)?;
    app.restart().await?;
    Ok(Json(json!({})))
}
async fn get_config(State(app): State<App>, a: Admin) -> Res {
    sudo(&a)?;
    let text = std::fs::read_to_string(&app.cfg.xray_json)?;
    Ok(Json(serde_json::from_str(&crate::xray_config::strip_comments(&text))?))
}
async fn put_config(State(app): State<App>, a: Admin, Json(body): Json<Value>) -> Res {
    sudo(&a)?;
    let text = serde_json::to_string_pretty(&body)?;
    let parsed = XrayConfig::parse(&text, &app.cfg, &app.xcfg().api_socket).map_err(|e| ApiError(400, e.to_string()))?;
    // Once accepted, finish the restore-or-commit sequence even if the client disconnects.
    tokio::spawn(async move { app.configure(parsed, text).await }).await??;
    Ok(Json(body))
}
// Nodes are not wired in yet, but the permissions already match Marzban's.
async fn nodes(a: Admin) -> Res {
    sudo(&a)?;
    Ok(Json(json!([])))
}
async fn node_settings(State(app): State<App>, a: Admin) -> Res {
    sudo(&a)?;
    let cert = one(&mut app.db.conn()?, "SELECT certificate FROM tls LIMIT 1", p![])?.map(|r| r.v("certificate"));
    Ok(Json(json!({"min_node_version": "v0.2.0", "certificate": cert})))
}
async fn nodes_usage(State(app): State<App>, a: Admin, q: crate::api::Query) -> Res {
    sudo(&a)?;
    let (start, end) = crate::api::date_range(&q)?;
    let mut c = app.db.conn()?;
    let mut out = vec![json!({"node_id": null, "node_name": "Master", "uplink": 0, "downlink": 0})];
    for n in rows(&mut c, "SELECT id,name FROM nodes", p![])? {
        out.push(json!({"node_id": n.v("id"), "node_name": n.v("name"), "uplink": 0, "downlink": 0}));
    }
    let sql = "SELECT node_id, CAST(SUM(uplink) AS SIGNED) AS up, CAST(SUM(downlink) AS SIGNED) AS down FROM node_usages WHERE created_at BETWEEN ? AND ? GROUP BY node_id";
    for r in rows(&mut c, sql, p![start, end])? {
        if let Some(e) = out.iter_mut().find(|e| e["node_id"] == r.v("node_id")) {
            e["uplink"] = json!(r.i("up").unwrap_or(0));
            e["downlink"] = json!(r.i("down").unwrap_or(0));
        }
    }
    Ok(Json(json!({"usages": out})))
}

async fn node_not_found(a: Admin, Path(_id): Path<i64>) -> Res {
    sudo(&a)?;
    Err(ApiError(404, "Node not found".into()).into())
}

pub fn router() -> Router<App> {
    Router::new()
        .route("/api/system", get(system))
        .route("/api/inbounds", get(inbounds))
        .route("/api/hosts", get(get_hosts).put(put_hosts))
        .route("/api/core", get(core))
        .route("/api/core/restart", post(core_restart))
        .route("/api/core/config", get(get_config).put(put_config))
        .route("/api/nodes", get(nodes))
        .route("/api/nodes/usage", get(nodes_usage))
        .route("/api/node/settings", get(node_settings))
        .route("/api/node/{id}", get(node_not_found))
}
