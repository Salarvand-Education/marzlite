//! The interface the panel core implements for the CLI, so password hashing,
//! SQL and subscription links live in one place.

/// Byte counts are bytes, times are unix seconds (UTC).
#[derive(Clone, Debug, Default)]
pub struct Admin {
    pub username: String,
    pub is_sudo: bool,
    pub telegram_id: Option<i64>,
    pub discord_webhook: Option<String>,
    pub created_at: Option<i64>,
    /// Sum of `used_traffic` over the admin's users.
    pub usage: i64,
    /// Sum of the admin's users' traffic removed by usage resets.
    pub reset_usage: i64,
    /// The admin row's `users_usage` counter.
    pub users_usage: i64,
}

#[derive(Clone, Debug, Default)]
pub struct NewAdmin {
    pub username: String,
    pub password: String,
    pub is_sudo: bool,
    pub telegram_id: Option<i64>,
    pub discord_webhook: Option<String>,
}

/// `None` leaves a field as is; `Some(None)` clears it.
#[derive(Clone, Debug, Default)]
pub struct AdminChange {
    /// A new password. The core must hash it as the panel does and set
    /// `password_reset_at`, so tokens issued before stop working.
    pub password: Option<String>,
    pub is_sudo: Option<bool>,
    pub telegram_id: Option<Option<i64>>,
    pub discord_webhook: Option<Option<String>>,
}

#[derive(Clone, Debug, Default)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub status: String,
    pub used_traffic: i64,
    pub data_limit: Option<i64>,
    pub reset_strategy: String,
    pub expire: Option<i64>,
    pub owner: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct UserFilter {
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    /// Exact usernames; empty = all.
    pub usernames: Vec<String>,
    /// Substring of username or note.
    pub search: Option<String>,
    pub status: Option<String>,
    /// Owners; empty = all.
    pub admins: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigFormat {
    V2ray,
    Clash,
}

pub trait Core {
    /// `username` is a search substring, as in Marzban.
    fn admins(
        &mut self,
        offset: Option<usize>,
        limit: Option<usize>,
        username: Option<&str>,
    ) -> anyhow::Result<Vec<Admin>>;
    /// Exact match.
    fn admin(&mut self, username: &str) -> anyhow::Result<Option<Admin>>;
    fn create_admin(&mut self, new: NewAdmin) -> anyhow::Result<()>;
    fn update_admin(&mut self, username: &str, change: AdminChange) -> anyhow::Result<()>;
    fn delete_admin(&mut self, username: &str) -> anyhow::Result<()>;
    fn users(&mut self, filter: &UserFilter) -> anyhow::Result<Vec<User>>;
    /// Exact match.
    fn user(&mut self, username: &str) -> anyhow::Result<Option<User>>;
    fn set_owner(&mut self, username: &str, admin: &str) -> anyhow::Result<()>;
    /// Give every user without an owner to `admin`; returns how many.
    fn adopt_orphans(&mut self, admin: &str) -> anyhow::Result<u64>;
    fn subscription_url(&mut self, username: &str) -> anyhow::Result<String>;
    fn subscription_config(
        &mut self,
        username: &str,
        format: ConfigFormat,
        base64: bool,
    ) -> anyhow::Result<String>;
}
