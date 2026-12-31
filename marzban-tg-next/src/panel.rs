//! The one interface the panel core implements for the bot.
use async_trait::async_trait;
use std::collections::BTreeMap;

/// `protocol -> inbound tags`, e.g. `vless -> ["VLESS TCP REALITY"]`.
pub type Inbounds = BTreeMap<String, Vec<String>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Active,
    Disabled,
    Limited,
    Expired,
    OnHold,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Active => "active",
            Status::Disabled => "disabled",
            Status::Limited => "limited",
            Status::Expired => "expired",
            Status::OnHold => "on_hold",
        }
    }
}

/// A user as the bot shows it. Byte counts are bytes; times are unix seconds (UTC).
#[derive(Clone, Debug, Default)]
pub struct User {
    pub username: String,
    pub status: Status,
    pub used_traffic: i64,
    /// `None` = unlimited.
    pub data_limit: Option<i64>,
    /// `None` = never.
    pub expire: Option<i64>,
    pub on_hold_expire_duration: Option<i64>,
    pub on_hold_timeout: Option<i64>,
    pub note: Option<String>,
    pub online_at: Option<i64>,
    pub sub_updated_at: Option<i64>,
    pub sub_last_user_agent: Option<String>,
    /// Owning admin's username and Telegram id.
    pub admin: Option<String>,
    pub admin_telegram_id: Option<i64>,
    pub inbounds: Inbounds,
    pub subscription_url: String,
    pub links: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Template {
    pub id: i64,
    pub name: String,
    pub data_limit: Option<i64>,
    /// Seconds.
    pub expire_duration: Option<i64>,
    pub username_prefix: Option<String>,
    pub username_suffix: Option<String>,
    pub inbounds: Inbounds,
}

#[derive(Clone, Debug, Default)]
pub struct SystemInfo {
    pub cpu_cores: usize,
    pub cpu_percent: f64,
    pub mem_total: i64,
    pub mem_used: i64,
    pub mem_free: i64,
    pub uplink: i64,
    pub downlink: i64,
    pub up_speed: i64,
    pub down_speed: i64,
}

#[derive(Clone, Debug, Default)]
pub struct NewUser {
    pub username: String,
    /// `Active` or `OnHold`.
    pub status: Status,
    pub data_limit: Option<i64>,
    pub expire: Option<i64>,
    pub on_hold_expire_duration: Option<i64>,
    pub on_hold_timeout: Option<i64>,
    pub inbounds: Inbounds,
    /// Flow for new VLESS proxies (`TELEGRAM_DEFAULT_VLESS_FLOW`).
    pub vless_flow: Option<String>,
}

/// Partial update. Outer `None` = leave as is; inner `None` = clear.
#[derive(Clone, Debug, Default)]
pub struct UserChange {
    pub status: Option<Status>,
    pub data_limit: Option<Option<i64>>,
    pub expire: Option<Option<i64>>,
    pub on_hold_expire_duration: Option<i64>,
    pub on_hold_timeout: Option<Option<i64>>,
    pub note: Option<String>,
    /// Replaces the user's protocols and inbounds. Keep the settings (UUIDs,
    /// passwords) of protocols that stay; create them for new ones.
    pub inbounds: Option<Inbounds>,
    pub vless_flow: Option<String>,
}

/// Implemented by the panel core.
///
/// Contract:
/// * Each mutating call does what the matching REST endpoint does, including
///   syncing Xray and nodes.
/// * It must **not** call [`crate::Notifier`]: the bot sends its own
///   `#From_Bot` log lines, as Marzban does.
/// * Errors are shown to the admin, so keep secrets out of them.
#[async_trait]
pub trait Panel: Send + Sync + 'static {
    async fn system_info(&self) -> anyhow::Result<SystemInfo>;
    /// Inbounds configured in Xray.
    async fn inbounds(&self) -> anyhow::Result<Inbounds>;
    /// Newest first. Returns the page and the total user count. `users_page`
    /// and `all_users` may leave `links` empty; `user` and the mutating calls
    /// must fill it.
    async fn users_page(&self, offset: usize, limit: usize) -> anyhow::Result<(Vec<User>, usize)>;
    async fn all_users(&self) -> anyhow::Result<Vec<User>>;
    async fn user(&self, username: &str) -> anyhow::Result<Option<User>>;
    async fn create_user(&self, new: NewUser) -> anyhow::Result<User>;
    async fn modify_user(&self, username: &str, change: UserChange) -> anyhow::Result<User>;
    async fn delete_user(&self, username: &str) -> anyhow::Result<()>;
    async fn reset_usage(&self, username: &str) -> anyhow::Result<User>;
    async fn revoke_subscription(&self, username: &str) -> anyhow::Result<User>;
    async fn templates(&self) -> anyhow::Result<Vec<Template>>;
    async fn restart_core(&self) -> anyhow::Result<()>;
}
