use std::collections::HashMap;
use std::time::Duration;

/// Marzban's notification settings, same names and defaults.
#[derive(Clone)]
pub struct Config {
    /// `WEBHOOK_ADDRESS`, comma separated.
    pub webhooks: Vec<String>,
    /// `WEBHOOK_SECRET`, sent as `x-webhook-secret`.
    pub secret: Option<String>,
    /// `DISCORD_WEBHOOK_URL` (admins can also have their own).
    pub discord: Option<String>,
    /// `RECURRENT_NOTIFICATIONS_TIMEOUT` between retries.
    pub retry_after: Duration,
    /// `NUMBER_OF_RECURRENT_NOTIFICATIONS`: retries after the first try.
    pub retries: u32,
    /// `JOB_SEND_NOTIFICATIONS_INTERVAL`.
    pub interval: Duration,
    pub status_change: bool,
    pub user_created: bool,
    pub user_updated: bool,
    pub user_deleted: bool,
    pub usage_reset: bool,
    pub sub_revoked: bool,
    pub usage_percent_reached: bool,
    pub days_left_reached: bool,
    pub login: bool,
    /// `LOGIN_NOTIFY_WHITE_LIST`: successful logins from these IPs are not reported.
    pub login_white_list: Vec<String>,
    /// `NOTIFY_REACHED_USAGE_PERCENT`, default 80.
    pub usage_percents: Vec<i64>,
    /// `NOTIFY_DAYS_LEFT`, default 3.
    pub days_left: Vec<i64>,
}

impl Config {
    pub fn from_env(env: &HashMap<String, String>) -> Config {
        let get = |k: &str| env.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
        let flag = |k: &str| {
            get(k).is_none_or(|v| {
                matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
            })
        };
        let number = |k: &str, d: u64| get(k).and_then(|v| v.parse().ok()).unwrap_or(d);
        let list = |k: &str, d: &str| -> Vec<String> {
            // An explicitly empty value means "none", not the default.
            let v = env.get(k).map(String::as_str).unwrap_or(d);
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        };
        let numbers = |k: &str, d: &str| list(k, d).iter().filter_map(|v| v.parse().ok()).collect();
        Config {
            webhooks: list("WEBHOOK_ADDRESS", ""),
            secret: get("WEBHOOK_SECRET").map(String::from),
            discord: get("DISCORD_WEBHOOK_URL").map(String::from),
            retry_after: Duration::from_secs(number("RECURRENT_NOTIFICATIONS_TIMEOUT", 180)),
            retries: number("NUMBER_OF_RECURRENT_NOTIFICATIONS", 3) as u32,
            interval: Duration::from_secs(number("JOB_SEND_NOTIFICATIONS_INTERVAL", 30).max(1)),
            status_change: flag("NOTIFY_STATUS_CHANGE"),
            user_created: flag("NOTIFY_USER_CREATED"),
            user_updated: flag("NOTIFY_USER_UPDATED"),
            user_deleted: flag("NOTIFY_USER_DELETED"),
            usage_reset: flag("NOTIFY_USER_DATA_USED_RESET"),
            sub_revoked: flag("NOTIFY_USER_SUB_REVOKED"),
            usage_percent_reached: flag("NOTIFY_IF_DATA_USAGE_PERCENT_REACHED"),
            days_left_reached: flag("NOTIFY_IF_DAYS_LEFT_REACHED"),
            login: flag("NOTIFY_LOGIN"),
            login_white_list: list("LOGIN_NOTIFY_WHITE_LIST", ""),
            usage_percents: numbers("NOTIFY_REACHED_USAGE_PERCENT", "80"),
            days_left: numbers("NOTIFY_DAYS_LEFT", "3"),
        }
    }
}
