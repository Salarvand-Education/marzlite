//! Marzban-compatible subscription presentation. Authentication and token issuance
//! belong to the caller. This crate makes no network requests or database writes.
mod clients;
mod compat;
mod template;
pub use template::render_audited_html;
use anyhow::{bail, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Datelike, Utc};
use rand::{rngs::OsRng, seq::SliceRandom, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fmt::Write;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SubSettings {
    pub status_texts: HashMap<String, String>,
    pub server_ip: String,
    pub server_ipv6: String,
    pub external_config: String,
    pub templates_dir: String,
    pub clash_template: String,
    pub singbox_template: String,
    pub v2ray_template: String,
    pub v2ray_settings_template: String,
    pub mux_template: String,
    pub user_agent_template: String,
    pub grpc_user_agent_template: String,
    pub sub_page_template: String,
    pub home_page_template: String,
}
impl Default for SubSettings {
    fn default() -> Self {
        Self {
            status_texts: [
                ("active", "Active"),
                ("expired", "Expired"),
                ("limited", "Limited"),
                ("disabled", "Disabled"),
                ("on_hold", "On-Hold"),
            ]
            .into_iter()
            .map(|(key, text)| (key.into(), text.into()))
            .collect(),
            server_ip: "127.0.0.1".into(),
            server_ipv6: "[::1]".into(),
            external_config: String::new(),
            templates_dir: String::new(),
            clash_template: "clash/default.yml".into(),
            singbox_template: "singbox/default.json".into(),
            v2ray_template: "v2ray/default.json".into(),
            v2ray_settings_template: "v2ray/settings.json".into(),
            mux_template: "mux/default.json".into(),
            user_agent_template: "user_agent/default.json".into(),
            grpc_user_agent_template: "user_agent/grpc.json".into(),
            sub_page_template: "subscription/index.html".into(),
            home_page_template: "home/index.html".into(),
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SubUser {
    pub username: String,
    pub status: String,
    pub used_traffic: i64,
    pub data_limit: Option<i64>,
    pub expire: Option<i64>,
    pub on_hold_expire_duration: Option<i64>,
    pub data_limit_reset_strategy: String,
    pub proxies: Map<String, Value>,
    pub inbounds: Map<String, Value>,
}

struct Node<'a> {
    name: String,
    address: String,
    i: Value,
    auth: &'a Value,
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Array(a) => !a.is_empty(),
    }
}
fn fallback<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if truth(a) {
        a
    } else {
        b
    }
}
fn pick(v: &Value) -> &str {
    match v {
        Value::Array(a) => a.choose(&mut OsRng).map(text).unwrap_or(""),
        Value::String(s) => s
            .char_indices()
            .collect::<Vec<_>>()
            .choose(&mut OsRng)
            .map(|&(p, c)| &s[p..p + c.len_utf8()])
            .unwrap_or(""),
        _ => "",
    }
}
fn pick_host(v: &Value) -> String {
    let s = pick(v);
    if !s.contains('*') {
        return s.to_owned();
    }
    let mut salt = [0; 8];
    OsRng.fill_bytes(&mut salt);
    let salt = salt.iter().fold(String::with_capacity(16), |mut a, b| {
        let _ = write!(a, "{b:02x}");
        a
    });
    s.replace('*', &salt)
}
fn render_pattern(pattern: &str, vars: &HashMap<&str, String>) -> String {
    let mut it = pattern.chars().peekable();
    let mut out = String::new();
    while let Some(c) = it.next() {
        if c == '{' || c == '}' {
            if it.peek() == Some(&c) {
                it.next();
                out.push(c);
                continue;
            }
            if c == '{' {
                let mut field = String::new();
                for d in it.by_ref() {
                    if d == '}' {
                        break;
                    }
                    field.push(d);
                }
                let (key, style) = field.split_once(':').unwrap_or((&field, ""));
                let value = vars.get(key).map(String::as_str).unwrap_or("<missing>");
                if let Ok(width) = style.parse::<usize>() {
                    let width = width.min(256);
                    if style.starts_with('0') && value.parse::<i64>().is_ok() {
                        out.push_str(&format!("{:0>width$}", value));
                    } else {
                        out.push_str(&format!("{value:>width$}"));
                    }
                } else {
                    out.push_str(value);
                }
                continue;
            }
        }
        out.push(c);
    }
    out
}
fn readable(n: i64) -> String {
    if n <= 0 {
        return "0 B".into();
    }
    let i = ((63 - (n as u64).leading_zeros()) / 10) as usize;
    let q = n as f64 / (1u64 << (i * 10)) as f64;
    format!(
        "{} {}",
        compat::round2(q),
        ["B", "KB", "MB", "GB", "TB", "PB", "EB"][i]
    )
}
fn duration(t: i64) -> String {
    if t <= 0 {
        return "∞".into();
    }
    let (mo, d, h, m, s) = (
        t / 2_592_000,
        t / 86_400 % 30,
        t / 3600 % 24,
        t / 60 % 60,
        t % 60,
    );
    [
        (mo, "m", true),
        (d, "d", true),
        (h, "h", d < 7),
        (m, "m", mo == 0 && d == 0),
        (s, "s", mo == 0 && d == 0),
    ]
    .into_iter()
    .filter_map(|(n, u, show)| (n > 0 && show).then(|| format!("{n}{u}")))
    .collect::<Vec<_>>()
    .join(" ")
}
fn jalali(d: DateTime<Utc>) -> String {
    let y = i64::from(d.year()) - 1600;
    let mut n = 365 * y + (y + 3).div_euclid(4) - (y + 99).div_euclid(100)
        + (y + 399).div_euclid(400)
        + i64::from(d.ordinal0())
        - 79;
    let mut year = 979 + 33 * n.div_euclid(12053);
    n = n.rem_euclid(12053);
    year += 4 * (n / 1461);
    n %= 1461;
    if n >= 366 {
        n -= 1;
        year += n / 365;
        n %= 365;
    }
    let (month, day) = if n < 186 {
        (1 + n / 31, 1 + n % 31)
    } else {
        (7 + (n - 186) / 30, 1 + (n - 186) % 30)
    };
    format!("{year:04}-{month:02}-{day:02}")
}
fn format_vars<'a>(u: &SubUser, s: &SubSettings, now: DateTime<Utc>) -> HashMap<&'a str, String> {
    let (mut days, mut time, mut expires, mut persian) = (
        "∞".to_owned(),
        "∞".to_owned(),
        "∞".to_owned(),
        "∞".to_owned(),
    );
    if u.status == "on_hold" {
        if let Some(n) = u.on_hold_expire_duration.filter(|&n| n >= 0) {
            days = (n / 86_400).to_string();
            time = duration(n);
            expires = "-".into();
            persian = "-".into();
        }
    } else if let Some(exp) = u
        .expire
        .filter(|&e| e >= 0)
        .and_then(|x| DateTime::from_timestamp(x, 0))
    {
        expires = exp.format("%Y-%m-%d").to_string();
        persian = jalali(exp);
        if now < exp {
            days = ((exp - now).num_seconds() / 86_400 + 1).to_string();
            time = duration(exp.timestamp() - now.timestamp());
        } else {
            days = "0".into();
            time = "0".into();
        }
    }
    let mut vars = HashMap::from([
        ("SERVER_IP", s.server_ip.clone()),
        ("SERVER_IPV6", s.server_ipv6.clone()),
        ("USERNAME", u.username.clone()),
        ("DAYS_LEFT", days),
        ("TIME_LEFT", time),
        ("EXPIRE_DATE", expires),
        ("JALALI_EXPIRE_DATE", persian),
        ("DATA_USAGE", readable(u.used_traffic)),
        (
            "STATUS_EMOJI",
            match u.status.as_str() {
                "active" => "✅",
                "expired" => "⌛️",
                "limited" => "🪫",
                "disabled" => "❌",
                "on_hold" => "🔌",
                _ => "",
            }
            .into(),
        ),
    ]);
    let (limit, left, pct) = match u.data_limit.filter(|&n| n != 0) {
        Some(n) => (
            readable(n),
            readable(n.saturating_sub(u.used_traffic)),
            compat::round2((u.used_traffic as f64 / n as f64) * 100.0),
        ),
        None => ("∞".into(), "∞".into(), "∞".into()),
    };
    vars.extend([
        ("DATA_LIMIT", limit),
        ("DATA_LEFT", left),
        ("USAGE_PERCENTAGE", pct),
    ]);
    vars.insert(
        "STATUS_TEXT",
        render_pattern(
            s.status_texts
                .get(&u.status)
                .map(String::as_str)
                .unwrap_or(""),
            &vars,
        ),
    );
    vars
}
fn nodes<'a>(
    ins: &Map<String, Value>,
    hosts: &Map<String, Value>,
    u: &'a SubUser,
    s: &SubSettings,
) -> Vec<Node<'a>> {
    let mut vars = format_vars(u, s, Utc::now());
    let mut selected = Vec::new();
    for (p, tags) in &u.inbounds {
        let Some(tags) = tags.as_array() else {
            continue;
        };
        let Some(auth) = u.proxies.get(p) else {
            continue;
        };
        for t in tags {
            if let Some((n, tag, i)) = t.as_str().and_then(|t| {
                ins.iter()
                    .enumerate()
                    .find(|(_, (k, _))| k.as_str() == t)
                    .map(|(n, (t, i))| (n, t, i))
            }) {
                selected.push((n, p, tag, i, auth));
            }
        }
    }
    selected.sort_by_key(|n| n.0);
    let mut out = Vec::new();
    for (_, p, tag, i, auth) in selected {
        let Some(items) = hosts.get(tag).and_then(Value::as_array) else {
            continue;
        };
        vars.insert(
            "PROTOCOL",
            match p.as_str() {
                "vmess" => "VMess",
                "vless" => "VLESS",
                "trojan" => "Trojan",
                "shadowsocks" => "Shadowsocks",
                _ => p,
            }
            .into(),
        );
        vars.insert("TRANSPORT", text(&i["network"]).into());
        for h in items {
            let mut i = i.clone();
            if truth(&i["sids"]) {
                i["sid"] = json!(pick(&i["sids"]));
            } else if !truth(&i["sid"]) {
                i["sid"] = json!("");
            }
            let sni = pick_host(fallback(&h["sni"], &i["sni"]));
            let host = pick_host(fallback(&h["host"], &i["host"]));
            i["sni"] = json!(sni);
            i["host"] = if truth(&h["use_sni_as_host"]) && !sni.is_empty() {
                json!(sni)
            } else {
                json!(host)
            };
            i["port"] = fallback(&h["port"], &i["port"]).clone();
            if !h["tls"].is_null() {
                i["tls"] = h["tls"].clone();
            }
            i["path"] = json!(render_pattern(
                text(if h["path"].is_null() {
                    &i["path"]
                } else {
                    &h["path"]
                }),
                &vars
            ));
            i["fp"] = fallback(&h["fingerprint"], &i["fp"]).clone();
            i["ais"] = fallback(&h["allowinsecure"], &i["allowinsecure"]).clone();
            for k in [
                "alpn",
                "mux_enable",
                "fragment_setting",
                "noise_setting",
                "random_user_agent",
            ] {
                i[k] = h[k].clone();
            }
            let address = render_pattern(&pick_host(&h["address"]), &vars);
            if address.trim().is_empty() || address.contains("<missing>") { continue; }
            out.push(Node {
                name: render_pattern(text(&h["remark"]), &vars),
                address,
                i,
                auth,
            });
        }
    }
    out
}
pub fn links(
    inbounds: &Map<String, Value>,
    hosts: &Map<String, Value>,
    user: &SubUser,
    settings: &SubSettings,
    reverse: bool,
) -> Vec<String> {
    let mut v: Vec<_> = nodes(inbounds, hosts, user, settings)
        .iter()
        .filter_map(clients::link)
        .collect();
    if !settings.external_config.is_empty() {
        v.push(settings.external_config.clone());
    }
    if reverse {
        v.reverse();
    }
    v
}
pub fn render(
    format: &str,
    inbounds: &Map<String, Value>,
    hosts: &Map<String, Value>,
    user: &SubUser,
    settings: &SubSettings,
    reverse: bool,
    as_base64: bool,
) -> Result<String> {
    let body = match format {
        "v2ray" => links(inbounds, hosts, user, settings, reverse).join("\n"),
        "outline" => clients::outline(&nodes(inbounds, hosts, user, settings), reverse),
        "clash" | "clash-meta" | "sing-box" | "v2ray-json" => clients::render(
            format,
            &nodes(inbounds, hosts, user, settings),
            settings,
            reverse,
        )?,
        _ => bail!("unsupported subscription format"),
    };
    Ok(if as_base64 {
        STANDARD.encode(body)
    } else {
        body
    })
}
pub use template::{render_home, render_page};
