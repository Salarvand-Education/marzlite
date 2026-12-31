//! The embeds Marzban posts to Discord.
use crate::Event;
use chrono::TimeZone;
use serde_json::{json, Value};

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn size(bytes: i64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = bytes.max(0) as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.2} {}", UNITS[i])
}

fn limit(u: &Value) -> String {
    u["data_limit"]
        .as_i64()
        .filter(|&v| v > 0)
        .map(size)
        .unwrap_or_else(|| "Unlimited".into())
}

fn expire(u: &Value) -> String {
    u["expire"]
        .as_i64()
        .filter(|&v| v > 0)
        .and_then(|t| chrono::Local.timestamp_opt(t, 0).single())
        .map(|d| d.format("%H:%M:%S %Y-%m-%d").to_string())
        .unwrap_or_else(|| "Never".into())
}

/// Stop usernames from being read as Markdown.
fn esc(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            if "\\*_~`|>".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect()
}

fn embed(title: &str, description: String, color: u32, footer: String) -> Value {
    let mut e = json!({"description": description, "color": color, "footer": {"text": footer}});
    if !title.is_empty() {
        e["title"] = json!(title);
    }
    // Nothing in a notification should ping anyone.
    json!({"content": "", "embeds": [e], "allowed_mentions": {"parse": []}})
}

/// `None` for events Marzban does not post to Discord.
pub fn message(event: &Event) -> Option<Value> {
    let belongs = |u: &Value| {
        format!(
            "Belongs To: {}",
            u["admin"]["username"].as_str().unwrap_or("None")
        )
    };
    let by_line = |u: &Value, by: &Value| format!("{}\nBy: {}", belongs(u), text(by, "username"));
    let name = |u: &Value| format!("**Username:** {}", esc(text(u, "username")));
    let details = |u: &Value| {
        let proxies: Vec<&str> = u["proxies"]
            .as_object()
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();
        format!(
            "{}\n**Traffic Limit:** {}\n**Expire Date:** {}\n**Proxies:** {}\n**Data Limit Reset Strategy:** {}\n**Has Next Plan:** {}",
            name(u),
            limit(u),
            expire(u),
            proxies.join(", "),
            text(u, "data_limit_reset_strategy"),
            if u["next_plan"].is_null() { "False" } else { "True" }
        )
    };
    Some(match event {
        Event::Created { user, by } => {
            embed(":new: Created", details(user), 0x00ff00, by_line(user, by))
        }
        Event::Updated { user, by } => embed(
            ":pencil2: Modified",
            details(user),
            0x00ffff,
            by_line(user, by),
        ),
        Event::Deleted { user, by } => embed(
            ":wastebasket: Deleted",
            name(user),
            0xff0000,
            by_line(user, by),
        ),
        Event::Status { user, .. } => {
            let (label, color) = match text(user, "status") {
                "active" => ("**:white_check_mark: Activated**", 0x9ae6b4),
                "disabled" => ("**:x: Disabled**", 0x424b59),
                "limited" => ("**:low_battery: #Limited**", 0xf8a7a8),
                "expired" => ("**:clock5: #Expired**", 0xfbd38d),
                _ => return None,
            };
            embed(
                "",
                format!("{label}\n----------------------\n{}", name(user)),
                color,
                belongs(user),
            )
        }
        Event::UsageReset { user, by } => {
            embed(":repeat: Reset", name(user), 0x00ffff, by_line(user, by))
        }
        Event::ResetByNext { user } => {
            let d = format!(
                "{}\n**Traffic Limit:** {}\n**Expire Date:** {}",
                name(user),
                limit(user),
                expire(user)
            );
            embed(":repeat: AutoReset", d, 0x00ffff, belongs(user))
        }
        Event::SubRevoked { user, by } => {
            embed(":repeat: Revoked", name(user), 0xff0000, by_line(user, by))
        }
        // Marzban also posted the typed password here. It is left out on purpose.
        Event::Login {
            username,
            client_ip,
            success,
        } => embed(
            ":repeat: Login",
            format!(
                "**Username:** {}\n**Client ip**: {}",
                esc(&username.chars().take(64).collect::<String>()),
                esc(client_ip)
            ),
            0xff0000,
            format!(
                "login status: {}",
                if *success {
                    "✅ Success"
                } else {
                    "❌ Failed"
                }
            ),
        ),
        Event::UsagePercent { .. } | Event::DaysLeft { .. } => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_never_contains_password_and_cannot_ping() {
        let v = message(&Event::Login { username: "ro*ot".into(), client_ip: "192.0.2.1".into(), success: false }).unwrap();
        assert!(v["embeds"][0]["description"].as_str().unwrap().contains(r"ro\*ot"));
        assert!(!v.to_string().contains("Password"));
        assert_eq!(v["allowed_mentions"]["parse"], json!([]));
    }
}
