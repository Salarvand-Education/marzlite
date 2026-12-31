//! Settings, read from the same `.env` keys Marzban uses.
use std::collections::HashMap;
use std::fmt;
use std::path::Path;

/// A bot token. Never printed by `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(pub(crate) String);

impl Token {
    pub fn new(s: impl Into<String>) -> Self {
        Token(s.into())
    }
}
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(***)")
    }
}

/// Parse `.env` text (`KEY = "value"`, `#` comments).
pub fn parse_env(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim().trim_start_matches("export ").trim();
        let v = v.trim();
        let v = match v.chars().next() {
            Some(q @ ('"' | '\'')) => v[1..].split(q).next().unwrap_or(""),
            _ => v.split(" #").next().unwrap_or("").trim_end(),
        };
        out.insert(k.to_string(), v.to_string());
    }
    out
}

/// The `.env` file, overridden by process environment variables.
pub fn load_env(path: &Path) -> anyhow::Result<HashMap<String, String>> {
    let mut map = parse_env(&std::fs::read_to_string(path)?);
    map.extend(std::env::vars());
    Ok(map)
}

fn get<'a>(env: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    env.get(key).map(|s| s.trim()).filter(|s| !s.is_empty())
}

fn flag(env: &HashMap<String, String>, key: &str, default: bool) -> bool {
    match get(env, key) {
        Some(v) => matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        None => default,
    }
}

fn ids(env: &HashMap<String, String>, key: &str) -> anyhow::Result<Vec<i64>> {
    get(env, key)
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse()
                .map_err(|_| anyhow::anyhow!("{key} must be numeric ids separated by commas"))
        })
        .collect()
}

/// Which events get reported (Marzban's `NOTIFY_*`, all on by default).
#[derive(Clone, Debug)]
pub struct Notify {
    pub status_change: bool,
    pub user_created: bool,
    pub user_updated: bool,
    pub user_deleted: bool,
    pub usage_reset: bool,
    pub sub_revoked: bool,
    pub login: bool,
}

#[derive(Clone, Debug)]
pub struct TelegramConfig {
    pub token: Token,
    pub admin_ids: Vec<i64>,
    pub logger_channel: Option<i64>,
    pub proxy_url: Option<String>,
    pub default_vless_flow: Option<String>,
    pub notify: Notify,
    pub api_base: String,
}

impl TelegramConfig {
    /// `None` when `TELEGRAM_API_TOKEN` is unset (bot disabled).
    pub fn from_env(env: &HashMap<String, String>) -> anyhow::Result<Option<Self>> {
        let Some(token) = get(env, "TELEGRAM_API_TOKEN") else {
            return Ok(None);
        };
        let channel = ids(env, "TELEGRAM_LOGGER_CHANNEL_ID")?;
        Ok(Some(TelegramConfig {
            token: Token::new(token),
            admin_ids: ids(env, "TELEGRAM_ADMIN_ID")?,
            logger_channel: channel.first().copied().filter(|&c| c != 0),
            proxy_url: get(env, "TELEGRAM_PROXY_URL").map(String::from),
            default_vless_flow: get(env, "TELEGRAM_DEFAULT_VLESS_FLOW").map(String::from),
            notify: Notify {
                status_change: flag(env, "NOTIFY_STATUS_CHANGE", true),
                user_created: flag(env, "NOTIFY_USER_CREATED", true),
                user_updated: flag(env, "NOTIFY_USER_UPDATED", true),
                user_deleted: flag(env, "NOTIFY_USER_DELETED", true),
                usage_reset: flag(env, "NOTIFY_USER_DATA_USED_RESET", true),
                sub_revoked: flag(env, "NOTIFY_USER_SUB_REVOKED", true),
                login: flag(env, "NOTIFY_LOGIN", true),
            },
            api_base: crate::api::DEFAULT_BASE.into(),
        }))
    }
}

#[derive(Clone, Debug)]
pub struct BackupConfig {
    pub token: Token,
    pub chat_id: i64,
    pub schedule: crate::cron::Schedule,
    pub proxy_url: Option<String>,
    pub api_base: String,
}

impl BackupConfig {
    /// `None` when `BACKUP_SERVICE_ENABLED` is not true. The token falls back to
    /// the admin bot's, the chat to the first admin, the schedule to hourly.
    pub fn from_env(env: &HashMap<String, String>) -> anyhow::Result<Option<Self>> {
        if !flag(env, "BACKUP_SERVICE_ENABLED", false) {
            return Ok(None);
        }
        let token = get(env, "BACKUP_TELEGRAM_BOT_KEY")
            .or_else(|| get(env, "TELEGRAM_API_TOKEN"))
            .ok_or_else(|| anyhow::anyhow!("backup is enabled but no bot token is set"))?;
        let chat_id = match ids(env, "BACKUP_TELEGRAM_CHAT_ID")?.first() {
            Some(&c) => c,
            None => *ids(env, "TELEGRAM_ADMIN_ID")?
                .first()
                .ok_or_else(|| anyhow::anyhow!("backup is enabled but no chat id is set"))?,
        };
        Ok(Some(BackupConfig {
            token: Token::new(token),
            chat_id,
            schedule: get(env, "BACKUP_CRON_SCHEDULE")
                .unwrap_or("0 * * * *")
                .parse()?,
            proxy_url: get(env, "TELEGRAM_PROXY_URL").map(String::from),
            api_base: crate::api::DEFAULT_BASE.into(),
        }))
    }
}
