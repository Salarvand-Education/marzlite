use super::{compat, readable, SubSettings, SubUser};
use anyhow::Result;
use chrono::{DateTime, Utc};
use minijinja::{
    context, path_loader,
    value::{Object, Rest},
    Environment, Error, ErrorKind, Value,
};
use serde_json::{json, Value as Json};
use std::sync::Arc;

const DEFAULTS: &[(&str, &str)] = &[
    (
        "clash/default.yml",
        include_str!("../templates/clash/default.yml"),
    ),
    (
        "clash/settings.yml",
        include_str!("../templates/clash/settings.yml"),
    ),
    (
        "singbox/default.json",
        include_str!("../templates/singbox/default.json"),
    ),
    (
        "singbox/settings.json",
        include_str!("../templates/singbox/settings.json"),
    ),
    (
        "v2ray/default.json",
        include_str!("../templates/v2ray/default.json"),
    ),
    (
        "v2ray/settings.json",
        include_str!("../templates/v2ray/settings.json"),
    ),
    (
        "user_agent/default.json",
        include_str!("../templates/user_agent/default.json"),
    ),
    (
        "user_agent/grpc.json",
        include_str!("../templates/user_agent/grpc.json"),
    ),
    (
        "mux/default.json",
        include_str!("../templates/mux/default.json"),
    ),
    (
        "subscription/index.html",
        include_str!("../templates/subscription/index.html"),
    ),
    (
        "home/index.html",
        include_str!("../templates/home/index.html"),
    ),
];
fn subset(v: Json, keys: Rest<String>, include: bool) -> Json {
    match v {
        Json::Object(m) => Json::Object(
            m.into_iter()
                .filter(|(k, _)| keys.contains(k) == include)
                .collect(),
        ),
        _ => v,
    }
}
#[derive(Debug)]
struct Now(f64);
impl Object for Now {
    fn call_method(
        self: &Arc<Self>,
        _: &minijinja::State,
        name: &str,
        _: &[Value],
    ) -> std::result::Result<Value, Error> {
        if name == "timestamp" {
            Ok(Value::from(self.0))
        } else {
            Err(Error::new(
                ErrorKind::UnknownMethod,
                "unsupported datetime method",
            ))
        }
    }
}
pub(super) fn env(s: &SubSettings) -> Environment<'static> {
    let mut env = Environment::new();
    let root = s.templates_dir.clone();
    env.set_loader(move |name| {
        if !root.is_empty() {
            if let Some(s) = path_loader(&root)(name)? {
                return Ok(Some(s.replace("\r\n", "\n").replace('\r', "\n")));
            }
        }
        Ok(DEFAULTS
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, s)| s.replace("\r\n", "\n").replace('\r', "\n")))
    });
    env.set_auto_escape_callback(|_| minijinja::AutoEscape::None);
    env.set_unknown_method_callback(|_, value, method, args| {
        if value.kind() != minijinja::value::ValueKind::Map || method != "get" || !(1..=2).contains(&args.len()) {
            return Err(Error::from(ErrorKind::UnknownMethod));
        }
        let result = value.get_item(&args[0])?;
        Ok(if result.is_undefined() { args.get(1).cloned().unwrap_or(Value::from(())) } else { result })
    });
    env.add_filter("except", |v: Value, k: Rest<String>| {
        Value::from_serialize(subset(
            serde_json::to_value(v).unwrap_or(Json::Null),
            k,
            false,
        ))
    });
    env.add_filter("only", |v: Value, k: Rest<String>| {
        Value::from_serialize(subset(
            serde_json::to_value(v).unwrap_or(Json::Null),
            k,
            true,
        ))
    });
    env.add_filter("yaml", |v: Value| {
        if v.is_true() {
            compat::yaml(&serde_json::to_value(v).unwrap_or(Json::Null), true)
        } else {
            String::new()
        }
    });
    env.add_filter("bytesformat", readable);
    env.add_filter("datetime", |n: i64| {
        DateTime::from_timestamp(n, 0)
            .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
            .ok_or_else(|| Error::new(ErrorKind::InvalidOperation, "invalid timestamp"))
    });
    env.add_function("now", || {
        let now = Utc::now();
        Value::from_object(Now(now.timestamp_micros() as f64 / 1e6))
    });
    env
}
fn page_literal(s: &str) -> String {
    // The legacy page embeds these values in a JavaScript string, not as HTML text.
    // Preserve common output; encode significant delimiters and control characters.
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '<' => o.push_str("\\u003c"),
            '"' => o.push_str("\\u0022"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\u{2028}' => o.push_str("\\u2028"),
            '\u{2029}' => o.push_str("\\u2029"),
            '\\' => o.push_str("\\u005c"),
            _ => o.push(c),
        }
    }
    o
}
pub fn render_page(
    s: &SubSettings,
    u: &SubUser,
    links: &[String],
    subscription_url: &str,
) -> Result<String> {
    if !u
        .username
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
        || !matches!(
            u.status.as_str(),
            "active" | "disabled" | "limited" | "expired" | "on_hold"
        )
        || !matches!(
            u.data_limit_reset_strategy.as_str(),
            "no_reset" | "day" | "week" | "month" | "year"
        )
    {
        anyhow::bail!("subscription page received an invalid display field");
    }
    let env = env(s);
    let user = json!({"username": u.username,"status":{"value":u.status},"used_traffic":u.used_traffic,"data_limit":u.data_limit,"expire":u.expire,
        "data_limit_reset_strategy":{"value":u.data_limit_reset_strategy},"links":page_literal(&compat::py_list(links)),"subscription_url":page_literal(subscription_url)});
    Ok(env
        .get_template(&s.sub_page_template)?
        .render(context! {user=>user})?)
}
pub fn render_home(s: &SubSettings) -> Result<String> {
    Ok(env(s).get_template(&s.home_page_template)?.render(())?)
}

/// Render only the caller's audited template, with HTML escaping and no loader.
/// The panel separately pins the file's exact digest and sets its response CSP.
pub fn render_audited_html(source: &str, u: &SubUser, links: &[String], subscription_url: &str) -> Result<String> {
    let mut env = env(&SubSettings::default());
    env.set_loader(|_| Ok(None));
    env.set_auto_escape_callback(|_| minijinja::AutoEscape::Html);
    let template = env.template_from_str(source)?;
    let user = json!({"username": u.username,"status":{"value":u.status},"used_traffic":u.used_traffic,
        "data_limit":u.data_limit,"expire":u.expire,"data_limit_reset_strategy":{"value":u.data_limit_reset_strategy},
        "links":links,"subscription_url":subscription_url});
    Ok(template.render(context! {user=>user})?)
}
