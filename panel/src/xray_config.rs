//! Parse the Xray JSON config, derive per-inbound client settings and build the
//! runtime config (port of Marzban's app/xray/config.py).
use crate::config::Config;
use anyhow::{anyhow, bail, Result};
use base64::{engine::general_purpose as b64, Engine};
use serde_json::{json, Map, Value};

pub const PROTOCOLS: [&str; 4] = ["vmess", "vless", "trojan", "shadowsocks"];

#[derive(Clone)]
pub struct XrayConfig {
    /// Config as written on disk, with empty client lists and the API added.
    pub base: Value,
    /// Client-facing settings per inbound tag, in config order.
    pub inbounds: Map<String, Value>,
    pub api_socket: String,
}

/// Remove // and /* */ comments and trailing commas (Marzban accepts both).
pub fn strip_comments(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    while i < c.len() {
        let ch = c[i];
        if in_str {
            out.push(ch);
            if ch == '\\' && i + 1 < c.len() {
                out.push(c[i + 1]);
                i += 1;
            } else if ch == '"' {
                in_str = false;
            }
        } else if ch == '"' {
            in_str = true;
            out.push(ch);
        } else if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else if ch == '}' || ch == ']' {
            let t = out.trim_end().len();
            if out[..t].ends_with(',') {
                out.truncate(t - 1);
            }
            out.push(ch);
        } else {
            out.push(ch);
        }
        i += 1;
    }
    out
}

pub fn reality_public_key(private: &str) -> Result<String> {
    let raw = b64::URL_SAFE_NO_PAD.decode(private.trim_end_matches('='))?;
    let raw: [u8; 32] = raw.try_into().map_err(|_| anyhow!("reality privateKey must be 32 bytes"))?;
    let secret = x25519_dalek::StaticSecret::from(raw);
    Ok(b64::URL_SAFE_NO_PAD.encode(x25519_dalek::PublicKey::from(&secret).as_bytes()))
}

fn cert_sans(pem: &[u8]) -> Vec<Value> {
    let mut out = Vec::new();
    let Ok((_, p)) = x509_parser::pem::parse_x509_pem(pem) else { return out };
    let Ok(cert) = p.parse_x509() else { return out };
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for n in &san.value.general_names {
            if let x509_parser::extensions::GeneralName::DNSName(d) = n {
                out.push(json!(d));
            }
        }
    }
    out
}

fn get<'a>(v: &'a Value, k: &str) -> Value {
    v.get(k).cloned().unwrap_or(Value::Null)
}
fn get_or(v: &Value, k: &str, d: Value) -> Value {
    v.get(k).cloned().unwrap_or(d)
}
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
    }
}

impl XrayConfig {
    pub fn parse(text: &str, cfg: &Config, api_socket: &str) -> Result<Self> {
        let mut base: Value = serde_json::from_str(&strip_comments(text))?;
        let inbounds_arr = base.get("inbounds").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if inbounds_arr.is_empty() {
            bail!("config doesn't have inbounds");
        }
        if base.get("outbounds").and_then(|v| v.as_array()).map_or(true, |a| a.is_empty()) {
            bail!("config doesn't have outbounds");
        }
        for o in base["outbounds"].as_array().unwrap() {
            if o.get("tag").and_then(|t| t.as_str()).unwrap_or("").is_empty() {
                bail!("all outbounds must have a unique tag");
            }
        }
        let fallback = inbounds_arr.iter().find(|i| i["tag"] == cfg.fallbacks_tag.as_str()).cloned();
        let mut inbounds = Map::new();
        for inbound in base["inbounds"].as_array_mut().unwrap() {
            let tag = inbound.get("tag").and_then(|t| t.as_str()).unwrap_or("").to_string();
            if tag.is_empty() {
                bail!("all inbounds must have a unique tag");
            }
            if tag.contains(',') {
                bail!("character «,» is not allowed in inbound tag");
            }
            let protocol = inbound["protocol"].as_str().unwrap_or("").to_string();
            if !PROTOCOLS.contains(&protocol.as_str()) || cfg.xray_exclude_tags.contains(&tag) {
                continue;
            }
            if !truthy(&inbound["settings"]) {
                inbound["settings"] = json!({});
            }
            if !truthy(&inbound["settings"]["clients"]) {
                inbound["settings"]["clients"] = json!([]);
            }
            let s = Self::resolve(inbound, &tag, &protocol, fallback.as_ref())?;
            inbounds.insert(tag, Value::Object(s));
        }
        let mut me = XrayConfig { base, inbounds, api_socket: api_socket.to_owned() };
        me.apply_api();
        me.block_local_targets();
        Ok(me)
    }

    fn resolve(inbound: &Value, tag: &str, protocol: &str, fallback: Option<&Value>) -> Result<Map<String, Value>> {
        let mut s = json!({"tag":tag,"protocol":protocol,"port":null,"network":"tcp","tls":"none","sni":[],"host":[],"path":"","header_type":"","is_fallback":false})
            .as_object().unwrap().clone();
        let mut is_fallback = false;
        match inbound.get("port") {
            Some(p) => s["port"] = p.clone(),
            None => {
                if let Some(f) = fallback {
                    s["port"] = f.get("port").cloned().ok_or_else(|| anyhow!("fallbacks inbound doesn't have port"))?;
                    s["is_fallback"] = json!(true);
                    is_fallback = true;
                }
            }
        }
        let Some(stream) = inbound.get("streamSettings").filter(|v| truthy(v)) else { return Ok(s) };
        let net = stream.get("network").and_then(|v| v.as_str()).unwrap_or("tcp").to_string();
        let empty = json!({});
        let ns = stream.get(format!("{net}Settings")).unwrap_or(&empty);
        let mut security = stream.get("security").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut tls = stream.get(format!("{security}Settings")).unwrap_or(&empty).clone();
        if is_fallback {
            let fs = fallback.and_then(|f| f.get("streamSettings")).cloned().unwrap_or(json!({}));
            security = fs.get("security").and_then(|v| v.as_str()).unwrap_or("").to_string();
            tls = get_or(&fs, &format!("{security}Settings"), json!({}));
        }
        s.insert("network".into(), json!(net));
        if security == "tls" {
            s["tls"] = json!("tls");
            let mut sni = Vec::new();
            for c in tls.get("certificates").and_then(|v| v.as_array()).unwrap_or(&vec![]) {
                if let Some(f) = c.get("certificateFile").and_then(|v| v.as_str()).filter(|f| !f.is_empty()) {
                    match std::fs::read(f) {
                        Ok(pem) => sni.extend(cert_sans(&pem)),
                        Err(e) => bail!("inbound {tag}: cannot read certificate {f}: {e}"),
                    }
                }
                let inline = match c.get("certificate") {
                    Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("\n"),
                    Some(Value::String(x)) => x.clone(),
                    _ => String::new(),
                };
                if !inline.is_empty() {
                    sni.extend(cert_sans(inline.as_bytes()));
                }
            }
            s["sni"] = Value::Array(sni);
        } else if security == "reality" {
            s.insert("fp".into(), json!("chrome"));
            s["tls"] = json!("reality");
            s["sni"] = get_or(&tls, "serverNames", json!([]));
            let pvk = tls.get("privateKey").and_then(|v| v.as_str()).filter(|v| !v.is_empty())
                .ok_or_else(|| anyhow!("You need to provide privateKey in realitySettings of {tag}"))?;
            s.insert("pbk".into(), json!(reality_public_key(pvk)?));
            let sids = get(&tls, "shortIds");
            if sids.as_array().map_or(true, |a| a.is_empty()) {
                bail!("You need to define at least one shortID in realitySettings of {tag}");
            }
            s.insert("sids".into(), sids);
            s.insert("spx".into(), get(&tls, "SpiderX"));
        }
        let text = |v: Value| -> Value { if v.is_null() { json!("") } else { v } };
        match net.as_str() {
            "tcp" | "raw" => {
                let header = get_or(ns, "header", json!({}));
                let request = get_or(&header, "request", json!({}));
                let path = get(&request, "path");
                let host = get(&get_or(&request, "headers", json!({})), "Host");
                s["header_type"] = get_or(&header, "type", json!(""));
                if path.is_string() || host.is_string() {
                    bail!("Settings of {tag} for path and host must be list, not str");
                }
                if let Some(p) = path.as_array().and_then(|a| a.first()) {
                    s["path"] = p.clone();
                }
                if host.as_array().map_or(false, |a| !a.is_empty()) {
                    s["host"] = host;
                }
            }
            "ws" => {
                let path = get_or(ns, "path", json!(""));
                let mut host = get_or(ns, "host", json!(""));
                if !truthy(&host) {
                    host = get(&get_or(ns, "headers", json!({})), "Host");
                }
                s["header_type"] = json!("");
                if path.is_array() || host.is_array() {
                    bail!("Settings of {tag} for path and host must be str, not list");
                }
                if path.is_string() {
                    s["path"] = path;
                }
                if host.is_string() {
                    s["host"] = json!([host]);
                }
                s.insert("heartbeatPeriod".into(), get_or(ns, "heartbeatPeriod", json!(0)));
            }
            "grpc" | "gun" => {
                s["header_type"] = json!("");
                s["path"] = get_or(ns, "serviceName", json!(""));
                s["host"] = json!([get_or(ns, "authority", json!(""))]);
                s.insert("multiMode".into(), get_or(ns, "multiMode", json!(false)));
            }
            "quic" => {
                s["header_type"] = get_or(&get_or(ns, "header", json!({})), "type", json!(""));
                s["path"] = get_or(ns, "key", json!(""));
                s["host"] = json!([get_or(ns, "security", json!(""))]);
            }
            "httpupgrade" => {
                s["path"] = get_or(ns, "path", json!(""));
                s["host"] = json!([get_or(ns, "host", json!(""))]);
            }
            "splithttp" | "xhttp" => {
                s["path"] = get_or(ns, "path", json!(""));
                s["host"] = json!([get_or(ns, "host", json!(""))]);
                for k in ["scMaxEachPostBytes", "scMaxConcurrentPosts", "scMinPostsIntervalMs", "xPaddingBytes", "noGRPCHeader"] {
                    s.insert(k.into(), get(ns, k));
                }
                s.insert("xmux".into(), get_or(ns, "xmux", json!({})));
                s.insert("downloadSettings".into(), get_or(ns, "downloadSettings", json!({})));
                s.insert("mode".into(), get_or(ns, "mode", json!("auto")));
                s.insert("keepAlivePeriod".into(), get_or(ns, "keepAlivePeriod", json!(0)));
                s.insert("scStreamUpServerSecs".into(), get(ns, "scStreamUpServerSecs"));
            }
            "kcp" => {
                let header = get_or(ns, "header", json!({}));
                s["header_type"] = get_or(&header, "type", json!(""));
                s["host"] = text(get(&header, "domain"));
                s["path"] = get_or(ns, "seed", json!(""));
            }
            "http" | "h2" | "h3" => {
                let h = get_or(stream, "httpSettings", json!({}));
                let mut host = get(&h, "host");
                if !truthy(&host) {
                    host = get_or(&h, "Host", json!(""));
                }
                s["host"] = host;
                s["path"] = get_or(&h, "path", json!(""));
            }
            _ => {
                s["path"] = get_or(ns, "path", json!(""));
                let mut host = get(ns, "host");
                if !truthy(&host) {
                    host = get(ns, "Host");
                }
                if host.is_string() && truthy(&host) {
                    s["host"] = host;
                } else if let Some(h) = host.as_array().and_then(|a| a.first()) {
                    s["host"] = h.clone();
                }
            }
        }
        Ok(s)
    }

    fn apply_api(&mut self) {
        // A unix socket, not a loopback port: clients of the proxy cannot dial it.
        let listen = self.api_socket.clone();
        let api_inbound = json!({"listen":listen,"protocol":"dokodemo-door",
            "settings":{"address":"127.0.0.1","network":"unix"},"tag":"API_INBOUND"});
        let base = self.base.as_object_mut().unwrap();
        if let Some(api) = base.get_mut("api").and_then(Value::as_object_mut) {
            api.remove("listen");
        }
        if let Some(i) = base["inbounds"].as_array_mut().unwrap().iter_mut().find(|i| i["tag"] == "API_INBOUND") {
            *i = api_inbound;
            return;
        }
        base.insert("api".into(), json!({"services":["HandlerService","StatsService","LoggerService"],"tag":"API"}));
        base.insert("stats".into(), json!({}));
        let forced = json!({"levels":{"0":{"statsUserUplink":true,"statsUserDownlink":true}},
            "system":{"statsInboundDownlink":false,"statsInboundUplink":false,"statsOutboundDownlink":true,"statsOutboundUplink":true}});
        match base.get_mut("policy").filter(|p| truthy(p)) {
            Some(p) => merge(p, &forced),
            None => {
                base.insert("policy".into(), forced);
            }
        }
        base["inbounds"].as_array_mut().unwrap().insert(0, api_inbound);
        let rule = json!({"inboundTag":["API_INBOUND"],"outboundTag":"API","type":"field"});
        let routing = base.entry("routing").or_insert_with(|| json!({}));
        if !routing["rules"].is_array() {
            routing["rules"] = json!([]);
        }
        routing["rules"].as_array_mut().unwrap().insert(0, rule);
    }

    /// Keep proxy clients away from services that only listen on this host.
    /// Goes right after the API rule so no user rule can allow it first.
    fn block_local_targets(&mut self) {
        const BLOCK: &str = "MARZLITE_BLOCK_LOCAL";
        const PROXIES: [&str; 8] = ["vmess", "vless", "trojan", "shadowsocks", "socks", "http", "mixed", "wireguard"];
        let base = self.base.as_object_mut().unwrap();
        let tags: Vec<Value> = base["inbounds"].as_array().unwrap().iter()
            .filter(|i| i["protocol"].as_str().is_some_and(|p| PROXIES.contains(&p)))
            .map(|i| i["tag"].clone())
            .collect();
        if tags.is_empty() {
            return;
        }
        let outbounds = base["outbounds"].as_array_mut().unwrap();
        if !outbounds.iter().any(|o| o["tag"] == BLOCK) {
            // Last, so the default (first) outbound is unchanged.
            outbounds.push(json!({"protocol":"blackhole","tag":BLOCK}));
        }
        let routing = base.entry("routing").or_insert_with(|| json!({}));
        if !routing["rules"].is_array() {
            routing["rules"] = json!([]);
        }
        let rules = routing["rules"].as_array_mut().unwrap();
        let at = usize::from(rules.first().is_some_and(|r| r["outboundTag"] == "API"));
        rules.insert(at, json!({"type":"field","inboundTag":tags,"outboundTag":BLOCK,
            "ip":["127.0.0.0/8","0.0.0.0/8","::1/128","::/128"]}));
        rules.insert(at, json!({"type":"field","inboundTag":tags,"outboundTag":BLOCK,
            "domain":["domain:localhost"]}));
    }

    pub fn tags_for(&self, protocol: &str) -> Vec<String> {
        self.inbounds.iter().filter(|(_, v)| v["protocol"] == protocol).map(|(k, _)| k.clone()).collect()
    }

    /// Inbound settings grouped by protocol (the `/api/inbounds` shape).
    pub fn by_protocol(&self) -> Map<String, Value> {
        let mut m = Map::new();
        for v in self.inbounds.values() {
            let p = v["protocol"].as_str().unwrap().to_string();
            m.entry(p).or_insert_with(|| json!([])).as_array_mut().unwrap().push(v.clone());
        }
        m
    }

    /// Whether XTLS flow is valid on this inbound.
    pub fn flow_allowed(&self, tag: &str) -> bool {
        let Some(i) = self.inbounds.get(tag) else { return false };
        matches!(i["network"].as_str(), Some("tcp" | "raw" | "kcp"))
            && matches!(i["tls"].as_str(), Some("tls" | "reality"))
            && i["header_type"] != "http"
    }
}

fn merge(a: &mut Value, b: &Value) {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                match a.get_mut(k) {
                    Some(x) if x.is_object() && v.is_object() => merge(x, v),
                    _ => {
                        a.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (a, b) => *a = b.clone(),
    }
}

#[cfg(test)]
mod local_block_tests {
    use super::*;

    #[test]
    fn proxy_clients_cannot_reach_local_services() {
        let text = r#"{"inbounds":[{"tag":"s","listen":"127.0.0.1","port":18231,"protocol":"socks","settings":{}},
            {"tag":"v","port":18232,"protocol":"vless","settings":{"clients":[],"decryption":"none"}}],
            "outbounds":[{"protocol":"freedom","tag":"direct"}],
            "routing":{"rules":[{"type":"field","network":"tcp","outboundTag":"direct"}]}}"#;
        let cfg = crate::config::Config::from_map(&std::collections::HashMap::new());
        let socket = std::env::var("MARZLITE_TEST_API_SOCKET").unwrap_or_else(|_| "/tmp/unused.sock".into());
        let x = XrayConfig::parse(text, &cfg, &socket).unwrap();
        let base = &x.base;
        assert_eq!(base["outbounds"][0]["tag"], "direct");
        assert_eq!(base["routing"]["rules"][0]["outboundTag"], "API");
        for i in [1, 2] {
            assert_eq!(base["routing"]["rules"][i]["outboundTag"], "MARZLITE_BLOCK_LOCAL");
            assert_eq!(base["routing"]["rules"][i]["inboundTag"], serde_json::json!(["s", "v"]));
        }
        let api = &base["inbounds"][0];
        assert_eq!(api["listen"], socket.as_str());
        assert!(api.get("port").is_none());
        if let Ok(out) = std::env::var("MARZLITE_TEST_CONFIG_OUT") {
            std::fs::write(out, base.to_string()).unwrap();
        }
    }
}
