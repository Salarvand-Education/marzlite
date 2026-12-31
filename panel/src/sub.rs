//! Subscription endpoints (port of Marzban's routers/subscription.py) on top of `subgen`.
use crate::api::{secret, App, Fail, Query};
use crate::db::{exec, now_str, rows, ts, Conn, RowExt};
use crate::engine::Engine;
use crate::p;
use crate::users::{self, ApiError, User};
use axum::extract::{OriginalUri, Path, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine as _;
use regex::Regex;
use mysql::prelude::Queryable;
use serde_json::{json, Map, Value};
use subgen::{SubSettings, SubUser};

pub fn settings(app: &Engine) -> SubSettings {
    let c = &app.cfg;
    SubSettings {
        status_texts: c.status_texts.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
        server_ip: c.server_ip.clone(),
        server_ipv6: c.server_ipv6.clone(),
        external_config: c.external_config.clone(),
        templates_dir: c.templates_dir.clone(),
        clash_template: c.clash_template.clone(),
        singbox_template: c.singbox_template.clone(),
        v2ray_template: c.v2ray_template.clone(),
        v2ray_settings_template: c.v2ray_settings_template.clone(),
        mux_template: c.mux_template.clone(),
        user_agent_template: c.user_agent_template.clone(),
        grpc_user_agent_template: c.grpc_user_agent_template.clone(),
        sub_page_template: c.sub_page_template.clone(),
        home_page_template: c.home_page_template.clone(),
    }
}

/// Enabled hosts per inbound tag, in the shape Marzban builds in app/xray.
pub fn hosts<Q: Queryable>(app: &Engine, c: &mut Q) -> anyhow::Result<Map<String, Value>> {
    let mut out: Map<String, Value> = app.xcfg().inbounds.keys().map(|k| (k.clone(), json!([]))).collect();
    for h in rows(c, "SELECT * FROM hosts WHERE COALESCE(is_disabled,0)=0 ORDER BY id", p![])? {
        let Some(list) = h.s("inbound_tag").and_then(|t| out.get_mut(t)) else { continue };
        let split = |k: &str| -> Vec<String> { h.s(k).filter(|v| !v.is_empty()).map(|v| v.split(',').map(|i| i.trim().to_string()).collect()).unwrap_or_default() };
        let enumv = |k: &str| match h.s(k) { Some("none") | None => "".to_string(), Some(v) => v.to_string() };
        list.as_array_mut().unwrap().push(json!({
            "remark": h.v("remark"), "address": split("address"), "port": h.v("port"),
            "path": h.s("path").filter(|p| !p.is_empty()), "sni": split("sni"), "host": split("host"),
            "alpn": enumv("alpn"), "fingerprint": enumv("fingerprint"),
            "tls": match h.s("security") { Some("inbound_default") | None => Value::Null, Some(v) => json!(v) },
            "allowinsecure": if h.v("allowinsecure").is_null() { Value::Null } else { json!(h.b("allowinsecure")) },
            "mux_enable": h.b("mux_enable"), "fragment_setting": h.v("fragment_setting"), "noise_setting": h.v("noise_setting"),
            "random_user_agent": h.b("random_user_agent"), "use_sni_as_host": h.b("use_sni_as_host")
        }));
    }
    Ok(out)
}

pub fn sub_user(app: &Engine, u: &User) -> SubUser {
    let r = &u.row;
    SubUser {
        username: u.username().to_string(),
        status: u.status().to_string(),
        used_traffic: r.i("used_traffic").unwrap_or(0),
        data_limit: r.i("data_limit"),
        expire: r.i("expire"),
        on_hold_expire_duration: r.i("on_hold_expire_duration"),
        data_limit_reset_strategy: r.s("data_limit_reset_strategy").unwrap_or("no_reset").to_string(),
        proxies: u.proxies_map(),
        inbounds: u.inbounds_map(&app.xcfg()),
    }
}

pub fn links(app: &Engine, hosts: &Map<String, Value>, u: &User) -> Vec<String> {
    subgen::links(&app.xcfg().inbounds, hosts, &sub_user(app, u), &settings(app), false)
}

/// Resolve a subscription token to its user, honouring re-creation and revocation.
fn validated(c: &mut Conn, token: &str) -> Result<User, Fail> {
    let mut tx = c.start_transaction(crate::db::read_snapshot())?;
    let u = validated_in_snapshot(&mut tx, token)?;
    tx.commit()?;
    Ok(u)
}

fn validated_in_snapshot(c: &mut mysql::Transaction<'_>, token: &str) -> Result<User, Fail> {
    let deny = || Fail::from(ApiError(404, "Not Found".into()));
    if token.len() > 4096 { return Err(deny()); }
    let now = chrono::Utc::now().timestamp();
    let (name, at, bound) = crate::auth::sub_identity(token, &secret(c)?, now).ok_or_else(deny)?;
    let u = users::get(c, &name)?.ok_or_else(deny)?;
    let revoked = u.row.s("sub_revoked_at").and_then(ts).unwrap_or(0);
    let migrated_legacy = bound.is_none() && crate::db::one(c,
        "SELECT user_id FROM marzlite_sub_bound_accounts WHERE user_id=?", p![u.id()])?.is_none();
    if !valid_generation(bound, at, u.id(), users::created_ts(&u), revoked, migrated_legacy) {
        return Err(deny());
    }
    Ok(u)
}

fn valid_generation(bound: Option<(i64, i64)>, at: i64, id: i64, created: i64, revoked: i64, migrated_legacy: bool) -> bool {
    match bound {
        Some(pair) => pair == (id, revoked),
        // Match the stock whole-second comparison only on accounts not yet
        // created or rotated by this implementation.
        None => migrated_legacy && at >= created.max(revoked),
    }
}

#[cfg(test)]
mod tests {
    use super::valid_generation;
    #[test]
    fn immediate_rotation_and_recreation() {
        let now = 100;
        assert!(valid_generation(Some((1, 0)), now, 1, now, 0, false));
        assert!(!valid_generation(Some((1, 0)), now, 1, now, now, false));
        assert!(!valid_generation(Some((1, 0)), now, 2, now, 0, false));
        assert!(!valid_generation(Some((1, now)), now, 1, now, now + 1, false));
        assert!(valid_generation(None, now, 2, now, 0, true));
        assert!(valid_generation(None, now, 2, now - 10, now, true));
        assert!(!valid_generation(None, now - 1, 2, now - 10, now, true));
        assert!(!valid_generation(None, now + 1, 2, now, 0, false));
        assert!(!valid_generation(None, now + 1, 1, now - 10, now, false));
    }

    #[test]
    #[ignore = "requires isolated loopback MySQL subscription test schema"]
    fn concurrent_rotation_never_returns_replacement_creds_for_old_link() -> anyhow::Result<()> {
        use crate::db::{exec, Db};
        use crate::p;
        use mysql::prelude::Queryable;
        let url = std::env::var("MARZLITE_SUB_TEST_DB")?;
        assert!(url.split_once('@').is_some_and(|(_, dest)| dest.starts_with("127.0.0.1:") && dest.ends_with("/marzlite_sub_regression")));
        let db = Db::open(&url)?;
        let mut writer = db.conn()?;
        for table in ["jwt", "users", "proxies", "exclude_inbounds_association", "marzlite_sub_bound_accounts"] {
            writer.query_drop(format!("DROP TABLE IF EXISTS {table}"))?;
        }
        writer.query_drop("CREATE TABLE jwt (secret_key VARCHAR(64)) ENGINE=InnoDB")?;
        writer.query_drop("CREATE TABLE users (id BIGINT PRIMARY KEY, username VARCHAR(64), created_at DATETIME, sub_revoked_at DATETIME NULL) ENGINE=InnoDB")?;
        writer.query_drop("CREATE TABLE proxies (id BIGINT PRIMARY KEY,user_id BIGINT,type VARCHAR(16),settings TEXT) ENGINE=InnoDB")?;
        writer.query_drop("CREATE TABLE exclude_inbounds_association (proxy_id BIGINT,inbound_tag VARCHAR(64)) ENGINE=InnoDB")?;
        crate::db::init_subscription_state(&db)?;
        let secret = "synthetic-fixture";
        exec(&mut writer, "INSERT INTO jwt VALUES (?)", p![secret])?;
        writer.query_drop("INSERT INTO users VALUES (1,'fixture','2020-01-01 00:00:00',NULL)")?;
        exec(&mut writer, "INSERT INTO proxies VALUES (1,1,'VLESS',?)", p![r#"{"id":"old"}"#])?;
        let now = chrono::Utc::now().timestamp();
        let old_token = crate::auth::bound_sub_token("fixture",1,0,1577836800,secret,now);
        let mut reader = db.conn()?;
        let migrated_fresh = crate::auth::create_sub_token("fixture", secret, 1577836800);
        assert!(super::validated(&mut reader, &migrated_fresh).is_ok());
        writer.query_drop("UPDATE users SET sub_revoked_at='2020-01-01 00:00:01' WHERE id=1")?;
        let migrated_rotated = crate::auth::create_sub_token("fixture", secret, 1577836801);
        assert!(super::validated(&mut reader, &migrated_rotated).is_ok());
        writer.query_drop("UPDATE users SET sub_revoked_at=NULL WHERE id=1")?;
        let mut in_flight = reader.start_transaction(crate::db::read_snapshot())?;
        // Pause the old request after it has entered its snapshot but before
        // reading the credential rows. Commit a replacement on a separate connection.
        assert!(crate::db::one(&mut in_flight, "SELECT id FROM users WHERE id=1", p![])?.is_some());
        let mut rotation = writer.start_transaction(crate::db::TxOpts::default())?;
        exec(&mut rotation, "UPDATE users SET sub_revoked_at='2020-01-02 00:00:00' WHERE id=1", p![])?;
        exec(&mut rotation, "UPDATE proxies SET settings=? WHERE id=1", p![r#"{"id":"replacement"}"#])?;
        crate::db::require_bound_sub(&mut rotation, 1)?;
        rotation.commit()?;
        let observed = super::validated_in_snapshot(&mut in_flight, &old_token).map_err(|_| anyhow::anyhow!("old snapshot must see old credentials"))?;
        assert_eq!(observed.proxies[0].settings["id"], "old");
        in_flight.commit()?;
        assert!(super::validated(&mut reader, &old_token).is_err());
        let boundary_legacy = crate::auth::create_sub_token("fixture", secret, 1577923200);
        assert!(super::validated(&mut reader, &boundary_legacy).is_err());
        let new_token = crate::auth::bound_sub_token("fixture",1,1577923200,1577836800,secret,now);
        let observed = super::validated(&mut reader, &new_token).map_err(|_| anyhow::anyhow!("new token must read replacement"))?;
        assert_eq!(observed.proxies[0].settings["id"], "replacement");
        Ok(())
    }

}

fn format_info(format: &str) -> (&'static str, bool) {
    match format {
        "clash" | "clash-meta" => ("text/yaml", false),
        "v2ray" => ("text/plain", true),
        _ => ("application/json", false),
    }
}

/// Pick the output format from the client's User-Agent: (format, reverse).
fn negotiate(app: &Engine, ua: &str) -> (&'static str, bool) {
    let cfg = &app.cfg;
    let custom = |k: &str| cfg.custom_json_default || cfg.custom_json.get(k).copied().unwrap_or(false);
    let is = |re: &str| Regex::new(re).unwrap().is_match(ua);
    let version = |re: &str| -> Option<Vec<u32>> {
        Regex::new(re).unwrap().captures(ua).map(|c| c[1].split('.').map(|x| x.parse().unwrap_or(0)).collect())
    };
    if is(r"^([Cc]lash-verge|[Cc]lash[-\.]?[Mm]eta|[Ff][Ll][Cc]lash|[Mm]ihomo)") {
        return ("clash-meta", false);
    }
    if is(r"^([Cc]lash|[Ss]tash)") {
        return ("clash", false);
    }
    if is(r"(?i)^(?:(?:SFA|SFI|SFM|SFT|Karing|HiddifyNext)|.*sing[-b]?ox.*)") {
        return ("sing-box", false);
    }
    if is(r"^(SS|SSR|SSD|SSS|Outline|Shadowsocks|SSconf)") {
        return ("outline", false);
    }
    if custom("V2RAYN") {
        if let Some(v) = version(r"^v2rayN/(\d+\.\d+)") {
            return if v >= vec![6, 40] { ("v2ray-json", false) } else { ("v2ray", false) };
        }
    }
    if custom("V2RAYNG") {
        if let Some(v) = version(r"^v2rayNG/(\d+\.\d+\.\d+)") {
            return if v >= vec![1, 8, 29] { ("v2ray-json", false) } else if v >= vec![1, 8, 18] { ("v2ray-json", true) } else { ("v2ray", false) };
        }
    }
    if is(r"^[Ss]treisand") {
        return if custom("STREISAND") { ("v2ray-json", false) } else { ("v2ray", false) };
    }
    if custom("HAPP") {
        if let Some(v) = version(r"^Happ/(\d+\.\d+\.\d+)") {
            return if v >= vec![1, 11, 0] { ("v2ray-json", false) } else { ("v2ray", false) };
        }
    }
    if custom("NPVTUNNEL") && ua.contains("ktor-client") {
        return ("v2ray-json", false);
    }
    ("v2ray", false)
}

fn output(app: &Engine, c: &mut Conn, u: &User, format: &str, reverse: bool, url: &str) -> Result<Response, Fail> {
    let (media, b64) = format_info(format);
    let h = hosts(app, c)?;
    let body = subgen::render(format, &app.xcfg().inbounds, &h, &sub_user(app, u), &settings(app), reverse, b64)?;
    let r = &u.row;
    let title = base64::engine::general_purpose::STANDARD.encode(&app.cfg.sub_title);
    let mut res = ([(header::CONTENT_TYPE, format!("{media}; charset=utf-8"))], body).into_response();
    let pairs = [
        ("content-disposition", format!("attachment; filename=\"{}\"", u.username())),
        ("profile-web-page-url", url.to_string()),
        ("support-url", app.cfg.sub_support_url.clone()),
        ("profile-title", format!("base64:{title}")),
        ("profile-update-interval", app.cfg.sub_update_interval.clone()),
        ("subscription-userinfo", format!("upload=0; download={}; total={}; expire={}", r.i("used_traffic").unwrap_or(0), r.i("data_limit").unwrap_or(0), r.i("expire").unwrap_or(0))),
    ];
    for (k, v) in pairs {
        if let Ok(v) = HeaderValue::from_bytes(v.as_bytes()) {
            res.headers_mut().insert(HeaderName::from_static(k), v);
        }
    }
    Ok(res)
}

fn full_url(app: &Engine, headers: &HeaderMap, uri: &axum::http::Uri) -> String {
    let scheme = if app.cfg.tls_cert.is_some() { "https" } else { "http" };
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    format!("{scheme}://{host}{uri}")
}

fn subscription_path(app: &Engine, token: &str) -> String {
    format!("/{}/{token}", app.cfg.sub_path)
}

fn absolute_subscription(app: &Engine, headers: &HeaderMap, token: &str) -> String {
    let path = subscription_path(app, token);
    let configured = app.cfg.sub_prefix.replace('*', &format!("{:016x}", rand::random::<u64>()));
    if let Ok(uri) = configured.parse::<axum::http::Uri>() {
        if matches!(uri.scheme_str(), Some("http" | "https")) && uri.authority().is_some_and(|a| !a.as_str().contains('@')) && uri.query().is_none() {
            return format!("{}{path}", configured.trim_end_matches('/'));
        }
    }
    // The request holder already has this exact bearer. Do not trust forwarding
    // headers or issue another credential. Set a configured prefix at an ingress.
    if let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()).and_then(|h| h.parse::<axum::http::uri::Authority>().ok()).filter(|h| !h.as_str().contains('@')) {
        let scheme = if app.cfg.tls_cert.is_some() { "https" } else { "http" };
        return format!("{scheme}://{host}{path}");
    }
    path
}

fn html_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn safe_page(u: &User, links: &[String], subscription_url: &str) -> Response {
    use std::fmt::Write;
    let mut html = String::from("<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content='width=device-width, initial-scale=1'><title>Subscription</title><main>");
    let r = &u.row;
    let _ = write!(html, "<h1>{}</h1><p>Status: {}</p><p>Traffic used: {} bytes</p><h2>Subscription</h2><p><code>{}</code></p><h2>Connection links</h2><ol>",
        html_text(u.username()), html_text(u.status()), r.i("used_traffic").unwrap_or(0), html_text(subscription_url));
    for link in links { let _ = write!(html, "<li><input readonly size=56 aria-label='Connection link' value=\"{}\"></li>", html_text(link)); }
    html.push_str("</ol></main></html>");
    let mut response = Html(html).into_response();
    response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"));
    response
}

const AUDITED_SHA256: &str = "d6bd2d54d152fba30ea68dfe0d4a3eedcc43f9d46c8263915545900b228cf5fd";
const AUDITED_CSP: &str = "default-src 'none'; script-src 'sha256-21aLYGGqtwRJQmkjuZjDqGb1whgffTqJxsaldhXhmzE='; style-src 'unsafe-inline' https://cdn.jsdelivr.net; font-src https://cdn.jsdelivr.net data:; img-src data: https://4kwallpapers.com https://raw.githubusercontent.com; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
static AUDITED_HTML: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn init_audited_page(path: Option<&str>) {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let Some(path) = path else { return; };
    let load = || -> anyhow::Result<String> {
        let mut buf = String::new();
        std::fs::File::open(path)?.take(600_000).read_to_string(&mut buf)?;
        anyhow::ensure!(format!("{:x}", Sha256::digest(buf.as_bytes())) == AUDITED_SHA256, "template digest mismatch");
        Ok(buf)
    };
    match load() {
        Ok(text) => { let _ = AUDITED_HTML.set(text); }
        Err(_) => tracing::warn!("audited subscription template unavailable or changed; using built-in page"),
    }
}

// Keep the old layout readable even when its external stylesheet or image is blocked.
const AUDITED_FALLBACK_STYLE: &str = r#"<style>
html,body,#page-container { background-color:#111827; }
#QrModal { position:absolute; width:1px; height:1px; opacity:0; pointer-events:none; }
#QrModal:not(:checked) + .modal { display:none; }
#QrModal:checked + .modal { position:fixed; inset:0; z-index:1000; display:grid; place-items:center; }
#QrModal:checked + .modal .modal-box { z-index:1; padding:1.25rem; border-radius:1rem; background:#fff; color:#111827; text-align:center; }
#QrModal:checked + .modal .modal-backdrop { position:absolute; inset:0; background:rgba(15,23,42,.65); color:transparent; cursor:pointer; }
a[href="https://t.me/yourID"] { display:none !important; }
</style></head>"#;

fn subscription_page(app: &Engine, u: &User, links: &[String], url: &str) -> Response {
    if let Some(html) = AUDITED_HTML.get() {
        if let Ok(page) = subgen::render_audited_html(html, &sub_user(app, u), links, url) {
            let mut page = page.replacen("</head>", AUDITED_FALLBACK_STYLE, 1);
            let support = &app.cfg.sub_support_url;
            let verified = support.parse::<axum::http::Uri>().ok().filter(|uri| {
                uri.scheme_str() == Some("https") && uri.authority().is_some_and(|a| !a.as_str().contains('@'))
                    && support != "https://t.me/yourID" && support.trim_end_matches('/') != "https://t.me"
            });
            if verified.is_some() {
                page = page.replacen(r#"href="https://t.me/yourID""#, &format!(r#"href="{}""#, html_text(support)), 1);
            }
            let mut res = Html(page).into_response();
            res.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(AUDITED_CSP));
            return res;
        }
        tracing::warn!("audited subscription template failed to render; using built-in page");
    }
    safe_page(u, links, url)
}

async fn auto(State(app): State<App>, OriginalUri(uri): OriginalUri, headers: HeaderMap, Path(token): Path<String>) -> Result<Response, Fail> {
    let mut c = app.db.conn()?;
    let u = validated(&mut c, &token)?;
    let text = |k: header::HeaderName| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if text(header::ACCEPT).contains("text/html") {
        let h = hosts(&app, &mut c)?;
        // A bearer subscription can read its own page, never mint another credential.
        let url = subscription_path(&app, &token);
        return Ok(subscription_page(&app, &u, &links(&app, &h, &u), &url));
    }
    let ua = text(header::USER_AGENT);
    let agent: String = ua.chars().take(512).collect();
    exec(&mut c, "UPDATE users SET sub_updated_at=?, sub_last_user_agent=? WHERE id=? AND sub_revoked_at <=> ?", p![now_str(), agent, u.id(), u.row.s("sub_revoked_at")])?;
    let (format, reverse) = negotiate(&app, &ua);
    output(&app, &mut c, &u, format, reverse, &full_url(&app, &headers, &uri))
}

async fn by_type(State(app): State<App>, OriginalUri(uri): OriginalUri, headers: HeaderMap, Path((token, kind)): Path<(String, String)>) -> Result<Response, Fail> {
    if !["sing-box", "clash-meta", "clash", "outline", "v2ray", "v2ray-json"].contains(&kind.as_str()) {
        return Err(ApiError(422, "unknown client type".into()).into());
    }
    let mut c = app.db.conn()?;
    let u = validated(&mut c, &token)?;
    output(&app, &mut c, &u, &kind, false, &full_url(&app, &headers, &uri))
}

async fn info(State(app): State<App>, headers: HeaderMap, Path(token): Path<String>) -> Result<Json<Value>, Fail> {
    let mut c = app.db.conn()?;
    let u = validated(&mut c, &token)?;
    let key = secret(&mut c)?;
    let mut v = crate::api::user_json_with_subscription(&app, &mut c, &u, &key, Some(absolute_subscription(&app, &headers, &token)))?;
    for k in ["admin", "excluded_inbounds", "note", "inbounds", "auto_delete_in_days"] {
        v.as_object_mut().unwrap().remove(k);
    }
    Ok(Json(v))
}

async fn usage(State(app): State<App>, Path(token): Path<String>, q: Query) -> Result<Json<Value>, Fail> {
    let mut c = app.db.conn()?;
    let u = validated(&mut c, &token)?;
    let (a, b) = crate::api::date_range(&q)?;
    let usages = crate::api::usage(&mut c, "user_id=?", p![a, b, u.id()])?;
    Ok(Json(json!({"username": u.username(), "usages": usages})))
}

async fn home() -> Html<&'static str> {
    // Never give unaudited custom scripts the same origin as panel credentials.
    Html("<!doctype html><html lang=en><meta charset=utf-8><title>MarzLite</title><h1>MarzLite</h1></html>")
}

pub fn router(sub_path: &str) -> Router<App> {
    let base = format!("/{sub_path}/{{token}}");
    Router::new()
        .route("/", get(home))
        .route(&base, get(auto))
        .route(&format!("{base}/"), get(auto))
        .route(&format!("{base}/info"), get(info))
        .route(&format!("{base}/usage"), get(usage))
        .route(&format!("{base}/{{client_type}}"), get(by_type))
}
