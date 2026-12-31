use super::{
    compat::{py_json, quote},
    text, truth, Node, SubSettings,
};
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use minijinja::{context, Environment};
use rand::{
    rngs::OsRng,
    seq::{IteratorRandom, SliceRandom},
};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

const EARLY: &str = "Sec-WebSocket-Protocol";
const EMAIL: &str = "https://gozargah.github.io/marzban/";
fn grpc_path(path: &str, multi: bool) -> String {
    if !path.starts_with('/') {
        return path.to_owned();
    }
    let (service, name) = path.rsplit_once('/').unwrap_or_default();
    let name = name.split('|').nth(usize::from(multi)).unwrap_or_default();
    if !multi && name == "Tun" {
        service.trim_start_matches('/').to_owned()
    } else {
        format!("{service}/{name}")
    }
}
fn copy(o: &mut Value, d: &str, v: &Value) {
    if truth(v) {
        o[d] = v.clone();
    }
}
fn copy_as(o: &mut Value, d: &str, i: &Value, k: &str) {
    copy(o, d, &i[k]);
}
fn extras(i: &Value, trojan: bool) -> Value {
    let mut o = json!({});
    for k in [
        "scMaxEachPostBytes",
        "scMaxConcurrentPosts",
        "scMinPostsIntervalMs",
        "xPaddingBytes",
        "noGRPCHeader",
    ] {
        if !i[k].is_null() {
            o[k] = i[k].clone();
        }
    }
    if !trojan && !i["scStreamUpServerSecs"].is_null() {
        o["scStreamUpServerSecs"] = i["scStreamUpServerSecs"].clone();
    }
    copy_as(&mut o, "keepAlivePeriod", i, "keepAlivePeriod");
    if trojan && !i["scStreamUpServerSecs"].is_null() {
        o["scStreamUpServerSecs"] = i["scStreamUpServerSecs"].clone();
    }
    for k in ["xmux", "downloadSettings"] {
        copy_as(&mut o, k, i, k);
    }
    o
}
fn string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        _ => v.to_string(),
    }
}
fn can_flow(net: &str, head: &str, tls: &str) -> bool {
    matches!(net, "tcp" | "raw" | "kcp") && head != "http" && matches!(tls, "tls" | "reality")
}
fn with_link_tls(o: &mut Value, i: &Value) {
    let tls = text(&i["tls"]);
    if !matches!(tls, "tls" | "reality") {
        return;
    }
    for k in ["sni", "fp"] {
        o[k] = json!(text(&i[k]));
    }
    if tls == "tls" {
        copy_as(o, "alpn", i, "alpn");
        copy_as(o, "fragment", i, "fragment_setting");
        if truth(&i["ais"]) {
            o["allowInsecure"] = json!(1);
        }
    } else {
        for k in ["pbk", "sid"] {
            o[k] = json!(text(&i[k]));
        }
        copy_as(o, "spx", i, "spx");
    }
}
pub(super) fn link(n: &Node<'_>) -> Option<String> {
    let (i, a) = (&n.i, n.auth);
    let (net, tls, head, host) = (
        text(&i["network"]),
        text(&i["tls"]),
        text(&i["header_type"]),
        text(&i["host"]),
    );
    let p = text(&i["protocol"]);
    let old = text(&i["path"]);
    let multi = truth(&i["multiMode"]);
    let path = if matches!(net, "grpc" | "gun") && old.starts_with('/') {
        quote(&grpc_path(old, multi), b"!*'()", false)
    } else {
        old.into()
    };
    let mode = if multi { "multi" } else { "gun" };
    let port = string(&i["port"]);
    let remark = quote(&n.name, b"/", false);
    match p {
        "shadowsocks" => Some(format!(
            "ss://{}@{}:{port}#{remark}",
            STANDARD.encode(format!(
                "{}:{}",
                a["method"].as_str()?,
                a["password"].as_str()?
            )),
            n.address
        )),
        "vmess" => {
            let mut o = json!({"add":n.address,"aid":"0","host":host,"id":a["id"].as_str()?,"net":net,"path":path,"port":i["port"],"ps":n.name,"scy":"auto","tls":tls,"type":head,"v":"2"});
            copy_as(&mut o, "fragment", i, "fragment_setting");
            with_link_tls(&mut o, i);
            match net {
                "grpc" => o["mode"] = json!(mode),
                "ws" => copy_as(&mut o, "heartbeatPeriod", i, "heartbeatPeriod"),
                "splithttp" | "xhttp" => {
                    o["type"] = json!(text(&i["mode"]));
                    let ex = extras(i, false);
                    if truth(&ex) {
                        o["extra"] = json!(py_json(&ex, None, false).replace(' ', ""));
                    }
                }
                _ => (),
            }
            Some(format!(
                "vmess://{}",
                STANDARD.encode(py_json(&o, None, true))
            ))
        }
        "vless" | "trojan" => {
            let mut o = json!({"security":tls,"type":net,"headerType":head});
            if can_flow(net, head, tls) {
                copy_as(&mut o, "flow", a, "flow");
            }
            match net {
                "grpc" => {
                    o["serviceName"] = json!(path);
                    o["authority"] = json!(host);
                    o["mode"] = json!(mode);
                }
                "quic" => {
                    o["key"] = json!(path);
                    o["quicSecurity"] = json!(host);
                }
                "kcp" => {
                    o["seed"] = json!(path);
                    o["host"] = json!(host);
                }
                _ => {
                    o["path"] = json!(path);
                    o["host"] = json!(host);
                    if net == "ws" {
                        copy_as(&mut o, "heartbeatPeriod", i, "heartbeatPeriod");
                    }
                    if matches!(net, "splithttp" | "xhttp") {
                        o["mode"] = json!(text(&i["mode"]));
                        let ex = extras(i, p == "trojan");
                        if truth(&ex) {
                            o["extra"] = json!(py_json(&ex, None, false).replace(' ', ""));
                        }
                    }
                }
            }
            with_link_tls(&mut o, i);
            let q = o
                .as_object()?
                .iter()
                .map(|(k, v)| format!("{}={}", quote(k, b"", true), quote(&string(v), b"", true)))
                .collect::<Vec<_>>()
                .join("&");
            let cred = if p == "vless" {
                a["id"].as_str()?.into()
            } else {
                quote(a["password"].as_str()?, b":", false)
            };
            Some(format!("{p}://{cred}@{}:{port}?{q}#{remark}", n.address))
        }
        _ => None,
    }
}
pub(super) fn outline(nodes: &[Node<'_>], reverse: bool) -> String {
    let mut o = Map::new();
    for n in nodes.iter().filter(|n| n.i["protocol"] == "shadowsocks") {
        o.extend(json!({"method":n.auth["method"],"password":n.auth["password"],"server":n.address,"server_port":n.i["port"],"tag":n.name}).as_object().cloned().unwrap_or_default());
    }
    let o = if reverse {
        o.into_iter().rev().collect()
    } else {
        o
    };
    py_json(&Value::Object(o), Some(0), false)
}
fn read_json(env: &Environment<'_>, name: &str) -> Result<Value> {
    Ok(serde_json::from_str(&env.get_template(name)?.render(())?)
        .with_context(|| format!("invalid JSON template: {name}"))?)
}
fn cast_port(v: &Value) -> Result<Value> {
    if let Some(p) = v.as_str() {
        let p = p
            .split(',')
            .choose(&mut OsRng)
            .ok_or_else(|| anyhow!("missing port"))?;
        Ok(json!(p.trim().parse::<i64>().context("invalid port")?))
    } else {
        Ok(v.clone())
    }
}
fn default_opts(s: &Value, k: &str, d: Value) -> Value {
    s.get(k).cloned().unwrap_or(d)
}
fn early(p: &str) -> Result<(&str, Option<i64>)> {
    if let Some((p, e)) = p.split_once("?ed=") {
        Ok((
            p,
            Some(e.parse().context("invalid WebSocket early data size")?),
        ))
    } else {
        Ok((p, None))
    }
}
fn unique(names: &mut HashSet<String>, s: &str) -> String {
    let mut name = s.to_owned();
    let mut i = 2;
    while !names.insert(name.clone()) {
        name = format!("{s} ({i})");
        i += 1;
    }
    name
}
fn ua(o: &mut Value, k: &str, list: &Value, wrap: bool) -> Result<()> {
    let v = list["list"]
        .as_array()
        .and_then(|a| a.choose(&mut OsRng))
        .ok_or_else(|| anyhow!("user agent template has no entries"))?;
    o[k] = if wrap { json!([v]) } else { v.clone() };
    Ok(())
}
fn alpn(i: &Value) -> Value {
    let s = text(&i["alpn"]);
    if s.is_empty() {
        Value::Null
    } else {
        json!(s.split(',').collect::<Vec<_>>())
    }
}
fn unsupported(net: &str, header: &str, meta: bool) -> bool {
    matches!(net, "kcp" | "splithttp" | "xhttp") || (meta && net == "quic" && header != "none")
}
fn clash(
    nodes: &[Node<'_>],
    s: &SubSettings,
    env: &Environment<'_>,
    mux: &Value,
    agents: &Value,
    reverse: bool,
    meta: bool,
) -> Result<String> {
    let settings: Value =
        serde_yaml_ng::from_str(&env.get_template("clash/settings.yml")?.render(())?)
            .context("invalid Clash settings YAML")?;
    let mut names = HashSet::new();
    let mut remarks = Vec::new();
    let mut proxies = Vec::new();
    for n in nodes {
        let i = &n.i;
        let a = n.auth;
        let (net, p, tls, head) = (
            text(&i["network"]),
            text(&i["protocol"]),
            text(&i["tls"]),
            text(&i["header_type"]),
        );
        if unsupported(net, head, meta) || (!meta && p == "vless") {
            continue;
        }
        let (net1, upgraded) = match net {
            "http" | "h2" | "h3" => ("h2", false),
            "raw" | "tcp" if head == "http" => ("http", false),
            "httpupgrade" => ("ws", true),
            _ => (net, false),
        };
        let p1 = if p == "shadowsocks" { "ss" } else { p };
        let name = unique(&mut names, &n.name);
        let mut node = json!({"name":name,"type":p1,"server":n.address,"port":i["port"],"network":net1,"udp":true});
        let host = text(&i["host"]);
        let path = grpc_path(text(&i["path"]), false);
        let path = if matches!(net, "grpc" | "gun") {
            path.as_str()
        } else {
            text(&i["path"])
        };
        let (path, ed) = early(path)?;
        if p1 != "ss" {
            if tls == "tls" || (meta && tls == "reality") {
                node["tls"] = json!(true);
                node[if p == "trojan" { "sni" } else { "servername" }] = i["sni"].clone();
                copy(&mut node, "alpn", &alpn(i));
                copy_as(&mut node, "skip-cert-verify", i, "ais");
            }
            let key = format!("{net1}-opts");
            let def = if net1 == "http" {
                json!({"headers":{}})
            } else {
                json!({})
            };
            let opts_key = match net1 {
                "raw" => "tcp-opts",
                "gun" => "grpc-opts",
                _ => &key,
            };
            let mut o = default_opts(&settings, opts_key, def);
            let random = truth(&i["random_user_agent"]);
            match net1 {
                "http" => {
                    if !path.is_empty() {
                        o["path"] = json!([path]);
                    }
                    if !host.is_empty() {
                        o["Host"] = json!(host);
                    }
                    if random {
                        ua(&mut o["header"], "User-Agent", agents, false)?;
                    }
                }
                "ws" => {
                    if (!host.is_empty() || random) && o.get("headers").is_none() {
                        o["headers"] = json!({});
                    }
                    if !path.is_empty() {
                        o["path"] = json!(path);
                    }
                    if !host.is_empty() {
                        o["headers"]["Host"] = json!(host);
                    }
                    if random {
                        ua(&mut o["headers"], "User-Agent", agents, false)?;
                    }
                    if let Some(ed) = ed.filter(|&e| e != 0 && !upgraded) {
                        o["max-early-data"] = json!(ed);
                        o["early-data-header-name"] = json!(EARLY);
                    }
                    if upgraded {
                        o["v2ray-http-upgrade"] = json!(true);
                        o["v2ray-http-upgrade-fast-open"] = json!(true);
                    }
                }
                "grpc" | "gun" => {
                    if !path.is_empty() {
                        o["grpc-service-name"] = json!(path);
                    }
                }
                "h2" => {
                    if !path.is_empty() {
                        o["path"] = json!(path);
                    }
                    if !host.is_empty() {
                        o["host"] = json!([host]);
                    }
                }
                "raw" | "tcp" => {
                    if !path.is_empty() {
                        o["path"] = json!([path]);
                    }
                    if !host.is_empty() {
                        o["headers"]["Host"] = json!(host);
                    }
                }
                _ => o = json!({}),
            }
            node[key] = o;
            if truth(&i["mux_enable"]) {
                node["smux"] = mux["clash"].clone();
            }
        }
        if meta {
            copy_as(&mut node, "client-fingerprint", i, "fp");
            if truth(&i["pbk"]) {
                node["reality-opts"] = json!({"public-key":i["pbk"],"short-id":i["sid"]});
            }
        }
        match p {
            "vmess" => {
                node["uuid"] = a["id"].clone();
                node["alterId"] = json!(0);
                node["cipher"] = json!("auto");
            }
            "vless" => {
                node["uuid"] = a["id"].clone();
                if matches!(net, "tcp" | "raw" | "kcp") && head != "http" && tls != "none" {
                    node["flow"] = a.get("flow").cloned().unwrap_or(json!(""));
                }
            }
            "trojan" => node["password"] = a["password"].clone(),
            "shadowsocks" => {
                node["password"] = a["password"].clone();
                node["cipher"] = a["method"].clone();
            }
            _ => continue,
        }
        proxies.push(node);
        remarks.push(name);
    }
    if reverse {
        proxies.reverse();
    }
    let conf = json!({"proxies":proxies,"proxy-groups":[],"rules":[]});
    let value = env
        .get_template(&s.clash_template)?
        .render(context! {conf=>conf,proxy_remarks=>remarks})?;
    let value: Value =
        serde_yaml_ng::from_str(&value).context("Clash template rendered invalid YAML")?;
    Ok(super::compat::yaml(&value, false))
}
fn singbox(
    nodes: &[Node<'_>],
    s: &SubSettings,
    env: &Environment<'_>,
    mux: &Value,
    agents: &Value,
    reverse: bool,
) -> Result<String> {
    let mut conf = read_json(env, &s.singbox_template)?;
    let o = conf["outbounds"]
        .as_array_mut()
        .ok_or_else(|| anyhow!("sing-box template needs outbounds array"))?;
    let settings = read_json(env, "singbox/settings.json")?;
    let mut names = HashSet::new();
    for n in nodes {
        let i = &n.i;
        let a = n.auth;
        let (net, p, tls, head) = (
            text(&i["network"]),
            text(&i["protocol"]),
            text(&i["tls"]),
            text(&i["header_type"]),
        );
        if unsupported(net, head, true) {
            continue;
        }
        let mut v = json!({"type":p,"tag":unique(&mut names,&n.name),"server":n.address,"server_port":cast_port(&i["port"])?});
        if matches!(net, "tcp" | "raw" | "kcp") && head != "http" {
            copy_as(&mut v, "flow", a, "flow");
        }
        let net1 = match net {
            "h2" | "h3" => "http",
            "raw" | "tcp" if head == "http" => "http",
            _ => net,
        };
        let host = text(&i["host"]);
        let path = text(&i["path"]);
        let grpc = grpc_path(path, false);
        if matches!(net1, "http" | "ws" | "quic" | "grpc" | "httpupgrade") {
            let (path, ed) = early(if net1 == "grpc" { grpc.as_str() } else { path })?;
            let mut t = match net1 {
                "http" => default_opts(
                    &settings,
                    "httpSettings",
                    json!({"idle_timeout":"15s","ping_timeout":"15s","method":"GET","headers":{}}),
                ),
                "ws" | "httpupgrade" => {
                    default_opts(&settings, &format!("{net1}Settings"), json!({"headers":{}}))
                }
                "grpc" => default_opts(&settings, "grpcSettings", json!({})),
                _ => json!({}),
            };
            let random = truth(&i["random_user_agent"]);
            match net1 {
                "http" | "ws" | "httpupgrade" => {
                    if t.get("headers").is_none() {
                        t["headers"] = json!({});
                    }
                    if net1 == "http" {
                        t["host"] = if host.is_empty() {
                            json!([])
                        } else {
                            json!([host])
                        };
                    }
                    if net1 == "httpupgrade" {
                        t["host"] = json!(host);
                    }
                    if !path.is_empty() {
                        t["path"] = json!(path);
                    }
                    if net1 == "ws" {
                        if !host.is_empty() {
                            t["headers"]["Host"] = json!(host);
                        }
                        if let Some(ed) = ed {
                            t["max_early_data"] = json!(ed);
                            t["early_data_header_name"] = json!(EARLY);
                        }
                    }
                    if random {
                        ua(&mut t["headers"], "User-Agent", agents, false)?;
                    }
                }
                "grpc" if !path.is_empty() => t["service_name"] = json!(path),
                _ => (),
            }
            t["type"] = json!(net1);
            v["transport"] = t;
        }
        if matches!(tls, "tls" | "reality") {
            let mut t = json!({"enabled":true,"server_name":i["sni"]});
            if tls == "tls" {
                copy_as(&mut t, "insecure", i, "ais");
            } else {
                t["reality"] = json!({"enabled":true});
                copy_as(&mut t["reality"], "public_key", i, "pbk");
                copy_as(&mut t["reality"], "short_id", i, "sid");
            }
            if truth(&i["fp"]) {
                t["utls"] = json!({"enabled":true,"fingerprint":i["fp"]});
            }
            if matches!(net, "h2" | "h3") {
                t["alpn"] = json!([net]);
            } else {
                copy(&mut t, "alpn", &alpn(i));
            }
            v["tls"] = t;
        }
        v["multiplex"] = mux["sing-box"].clone();
        if truth(&v["multiplex"]["enabled"]) {
            v["multiplex"]["enabled"] = i["mux_enable"].clone();
        }
        match p {
            "vmess" | "vless" => v["uuid"] = a["id"].clone(),
            "trojan" => v["password"] = a["password"].clone(),
            "shadowsocks" => {
                v["password"] = a["password"].clone();
                v["method"] = a["method"].clone();
            }
            _ => (),
        }
        o.push(v);
    }
    let tags = |selector: bool| {
        o.iter()
            .filter(|n| {
                matches!(
                    text(&n["type"]),
                    "vmess"
                        | "vless"
                        | "trojan"
                        | "shadowsocks"
                        | "hysteria2"
                        | "tuic"
                        | "http"
                        | "ssh"
                ) || (selector && n["type"] == "urltest")
            })
            .map(|n| n["tag"].clone())
            .collect::<Vec<_>>()
    };
    let (urltags, selecttags) = (tags(false), tags(true));
    for n in o.iter_mut() {
        match text(&n["type"]) {
            "urltest" => n["outbounds"] = json!(urltags),
            "selector" => n["outbounds"] = json!(selecttags),
            _ => (),
        }
    }
    if reverse {
        o.reverse();
    }
    Ok(py_json(&conf, Some(4), false))
}
fn dialer(i: &Value) -> Result<Option<Value>> {
    let mut s = json!({});
    if truth(&i["fragment_setting"]) {
        let fields: Vec<_> = text(&i["fragment_setting"]).split(',').collect();
        let [length, interval, packets] = fields.as_slice() else {
            bail!("invalid fragment setting")
        };
        s["fragment"] = json!({"packets":packets,"length":length,"interval":interval});
    }
    if truth(&i["noise_setting"]) {
        let values = text(&i["noise_setting"])
            .split('&')
            .filter_map(|e| {
                let (tp, delay) = e.split_once(',')?;
                let (ty, packet) = tp.split_once(':')?;
                if packet.contains(':') || delay.contains(',') {
                    return None;
                }
                Some(json!({"type":ty,"packet":packet,"delay":delay}))
            })
            .collect::<Vec<_>>();
        s["noises"] = json!(values);
    }
    Ok(truth(&s).then(|| json!({"tag":"dialer","protocol":"freedom","settings":s})))
}
fn transport(i: &Value, s: &Value, agents: &Value, grpc_agents: &Value) -> Result<Value> {
    let (net, head, tls, host, path) = (
        text(&i["network"]),
        text(&i["header_type"]),
        text(&i["tls"]),
        text(&i["host"]),
        text(&i["path"]),
    );
    let random = truth(&i["random_user_agent"]);
    let multi = truth(&i["multiMode"]);
    let mut o;
    match net {
        "ws" | "httpupgrade" => {
            o = default_opts(s, &format!("{net}Settings"), json!({}));
            if o.get("headers").is_none() {
                o["headers"] = json!({});
            }
            copy(&mut o, "path", &i["path"]);
            copy(&mut o, "host", &i["host"]);
            if random {
                ua(&mut o["headers"], "User-Agent", agents, false)?;
            }
            if net == "ws" {
                copy_as(&mut o, "heartbeatPeriod", i, "heartbeatPeriod");
            }
        }
        "grpc" => {
            o = default_opts(
                s,
                "grpcSettings",
                json!({"idle_timeout":60,"health_check_timeout":20,"permit_without_stream":false,"initial_windows_size":35538}),
            );
            o["multiMode"] = json!(multi);
            let path = grpc_path(path, multi);
            if !path.is_empty() {
                o["serviceName"] = json!(path);
            }
            if !host.is_empty() {
                o["authority"] = json!(host);
            }
            if random {
                ua(&mut o, "user_agent", grpc_agents, false)?;
            }
        }
        "h2" | "h3" | "http" => {
            o = default_opts(s, &format!("{net}Settings"), json!({"header":{}}));
            if o.get("header").is_none() {
                o["header"] = json!({});
            }
            o["path"] = json!(path);
            o["host"] = if host.is_empty() {
                json!([])
            } else {
                json!([host])
            };
            if random {
                ua(&mut o["headers"], "User-Agent", agents, true)?;
            }
        }
        "raw" | "tcp" if tls != "reality" => {
            o = if head == "http" {
                default_opts(
                    s,
                    "tcphttpSettings",
                    json!({"header":{"request":{"headers":{"Accept-Encoding":["gzip","deflate"],"Connection":["keep-alive"],"Pragma":"no-cache"},"method":"GET","version":"1.1"}}}),
                )
            } else {
                default_opts(
                    s,
                    "tcpSettings",
                    default_opts(s, "rawSettings", json!({"header":{"type":"none"}})),
                )
            };
            if o.get("header").is_none() {
                o["header"] = json!({});
            }
            if !head.is_empty() {
                o["header"]["type"] = json!(head);
            }
            if !path.is_empty() {
                o["header"]["request"]["path"] = json!([path]);
            }
            if !host.is_empty() {
                o["header"]["request"]["headers"]["Host"] = json!([host]);
            }
            if random {
                ua(
                    &mut o["header"]["request"]["headers"],
                    "User-Agent",
                    agents,
                    true,
                )?;
            }
        }
        "kcp" => {
            o = default_opts(
                s,
                "kcpSettings",
                json!({"header":{"type":"none"},"mtu":1350,"tti":50,"uplinkCapacity":12,"downlinkCapacity":100,"congestion":false,"readBufferSize":2,"writeBufferSize":2}),
            );
            if o.get("header").is_none() {
                o["header"] = json!({"type":"none"});
            }
            if !path.is_empty() {
                o["seed"] = json!(path);
            }
            if !head.is_empty() {
                o["header"]["type"] = json!(head);
            }
            if !host.is_empty() {
                o["header"]["domain"] = json!(host);
            }
        }
        "quic" => {
            o = default_opts(
                s,
                "quicSettings",
                json!({"security":"none","header":{"type":"none"},"key":""}),
            );
            if o.get("header").is_none() {
                o["header"] = json!({"type":"none"});
            }
            if !path.is_empty() {
                o["key"] = json!(path);
            }
            if !host.is_empty() {
                o["security"] = json!(host);
            }
            if !head.is_empty() {
                o["header"]["type"] = json!(head);
            }
        }
        "splithttp" | "xhttp" => {
            o = default_opts(s, "splithttpSettings", json!({}));
            o["mode"] = i.get("mode").cloned().unwrap_or(json!("auto"));
            copy_as(&mut o, "path", i, "path");
            copy_as(&mut o, "host", i, "host");
            if random {
                ua(&mut o["headers"], "User-Agent", agents, false)?;
            }
            copy(&mut o, "extra", &extras(i, false));
        }
        _ => o = json!({}),
    }
    Ok(o)
}
fn v2json(
    nodes: &[Node<'_>],
    s: &SubSettings,
    env: &Environment<'_>,
    mux: &Value,
    agents: &Value,
    reverse: bool,
) -> Result<String> {
    let grpc_agents = read_json(env, &s.grpc_user_agent_template)?;
    let settings = read_json(env, &s.v2ray_settings_template)?;
    let base = read_json(env, &s.v2ray_template)?;
    let tail = base["outbounds"]
        .as_array()
        .ok_or_else(|| anyhow!("V2Ray template needs outbounds array"))?;
    let mut out = Vec::new();
    for n in nodes {
        let i = &n.i;
        let p = text(&i["protocol"]);
        let a = n.auth;
        let (net, tls, head) = (
            text(&i["network"]),
            text(&i["tls"]),
            text(&i["header_type"]),
        );
        let port = cast_port(&i["port"])?;
        let auth = match p {
            "vmess" => {
                json!({"vnext":[{"address":n.address,"port":port,"users":[{"id":a["id"],"alterId":0,"email":EMAIL,"security":"auto"}]}]})
            }
            "vless" => {
                let flow = if can_flow(net, head, tls) {
                    a.get("flow").cloned().unwrap_or(json!(""))
                } else {
                    Value::Null
                };
                json!({"vnext":[{"address":n.address,"port":port,"users":[{"id":a["id"],"security":"auto","encryption":"none","email":EMAIL,"alterId":0,"flow":flow}]}]})
            }
            "trojan" => {
                json!({"servers":[{"address":n.address,"port":port,"password":a["password"],"email":EMAIL}]})
            }
            "shadowsocks" => {
                json!({"servers":[{"address":n.address,"port":port,"password":a["password"],"email":EMAIL,"method":a["method"],"uot":false}]})
            }
            _ => continue,
        };
        let mut stream = json!({"network":net});
        if !tls.is_empty() && tls != "none" {
            stream["security"] = json!(tls);
            stream[format!("{tls}Settings")] = match tls {
                "tls" => {
                    let mut t = json!({"serverName":i["sni"],"allowInsecure":if truth(&i["ais"]){i["ais"].clone()}else{json!(false)}});
                    copy_as(&mut t, "fingerprint", i, "fp");
                    copy(&mut t, "alpn", &alpn(i));
                    t["show"] = json!(false);
                    t
                }
                "reality" => {
                    let mut t = json!({"serverName":i["sni"]});
                    copy_as(&mut t, "fingerprint", i, "fp");
                    t["show"] = json!(false);
                    for (d, k) in [("publicKey", "pbk"), ("shortId", "sid"), ("spiderX", "spx")] {
                        copy_as(&mut t, d, i, k);
                    }
                    t
                }
                _ => Value::Null,
            };
        }
        let transport = transport(i, &settings, agents, &grpc_agents)?;
        copy(&mut stream, &format!("{net}Settings"), &transport);
        let dialer = dialer(i)?;
        if dialer.is_some() {
            stream["sockopt"] = json!({"dialerProxy":"dialer"});
        }
        let mut main = json!({"tag":"proxy","protocol":p,"settings":auth,"streamSettings":stream});
        if truth(&i["mux_enable"]) {
            main["mux"] = mux["v2ray"].clone();
            main["mux"]["enabled"] = json!(true);
        }
        let mut c = base.clone();
        c["remarks"] = json!(n.name);
        c["outbounds"] = Value::Array(
            std::iter::once(main)
                .chain(dialer)
                .chain(tail.iter().cloned())
                .collect(),
        );
        out.push(c);
    }
    if reverse {
        out.reverse();
    }
    Ok(py_json(&Value::Array(out), Some(4), false))
}
pub(super) fn render(
    f: &str,
    nodes: &[Node<'_>],
    s: &SubSettings,
    reverse: bool,
) -> Result<String> {
    let env = super::template::env(s);
    let mux = read_json(&env, &s.mux_template)?;
    let ua = read_json(&env, &s.user_agent_template)?;
    match f {
        "clash" | "clash-meta" => clash(nodes, s, &env, &mux, &ua, reverse, f == "clash-meta"),
        "sing-box" => singbox(nodes, s, &env, &mux, &ua, reverse),
        "v2ray-json" => v2json(nodes, s, &env, &mux, &ua, reverse),
        _ => bail!("unsupported format"),
    }
}
