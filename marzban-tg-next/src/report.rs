//! Event reports, sent to the logger channel if set, else to every admin, and
//! also to the owning admin's Telegram. The panel core calls these after REST
//! API and background-job changes.
use crate::api::{BotApi, Keyboard};
use crate::bot::keyboards;
use crate::config::TelegramConfig;
use crate::format::{datetime, esc, limit};
use crate::panel::{Status, User};

const LINE: &str = "➖➖➖➖➖➖➖➖➖";

/// Who did it: an admin's username, or `system`.
#[derive(Clone, Debug)]
pub struct Actor(pub String);
impl Actor {
    pub fn system() -> Self {
        Actor("system".into())
    }
}

/// Cheap to clone. Sends are best-effort: failures are logged, never returned,
/// so a Telegram outage cannot break a panel request. Each call awaits Telegram,
/// so the core should `tokio::spawn` it.
#[derive(Clone)]
pub struct Notifier {
    api: BotApi,
    cfg: TelegramConfig,
}

impl Notifier {
    pub fn new(cfg: TelegramConfig) -> anyhow::Result<Self> {
        let api = BotApi::new(&cfg.api_base, cfg.token.clone(), cfg.proxy_url.as_deref())?;
        Ok(Notifier { api, cfg })
    }

    async fn send(&self, text: &str, owner: Option<i64>, kb: Option<Keyboard>) {
        let mut targets: Vec<(i64, Option<&Keyboard>)> = match self.cfg.logger_channel {
            Some(c) => vec![(c, None)],
            None => self
                .cfg
                .admin_ids
                .iter()
                .map(|&a| (a, kb.as_ref()))
                .collect(),
        };
        if let Some(o) = owner {
            if !targets.iter().any(|t| t.0 == o) {
                targets.push((o, None));
            }
        }
        for (chat, kb) in targets {
            if let Err(e) = self.api.send(chat, text, kb).await {
                tracing::warn!("telegram report to {chat} failed: {e}");
            }
        }
    }

    fn belongs(u: &User) -> String {
        format!(
            "<b>Belongs To :</b> <code>{}</code>",
            esc(u.admin.as_deref().unwrap_or("None"))
        )
    }

    fn details(u: &User, has_next_plan: bool, reset_strategy: &str) -> String {
        let protocols: Vec<&str> = u.inbounds.keys().map(String::as_str).collect();
        format!(
            "<b>Username :</b> <code>{}</code>\n<b>Traffic Limit :</b> <code>{}</code>\n\
             <b>Expire Date :</b> <code>{}</code>\n<b>Proxies :</b> <code>{}</code>\n\
             <b>Data Limit Reset Strategy :</b> <code>{}</code>\n<b>Has Next Plan :</b> <code>{}</code>",
            esc(&u.username),
            limit(u.data_limit),
            datetime(u.expire),
            esc(&protocols.join(", ")),
            esc(reset_strategy),
            if has_next_plan { "True" } else { "False" },
        )
    }

    async fn event(
        &self,
        title: &str,
        u: &User,
        body: String,
        by: Option<&Actor>,
        kb: Option<Keyboard>,
    ) {
        let mut text = format!("{title}\n{LINE}\n{body}\n{LINE}\n{}", Self::belongs(u));
        if let Some(by) = by {
            text.push_str(&format!("\n<b>By :</b> <b>#{}</b>", esc(&by.0)));
        }
        self.send(&text, u.admin_telegram_id, kb).await
    }

    fn name_line(u: &User) -> String {
        format!("<b>Username :</b> <code>{}</code>", esc(&u.username))
    }

    pub async fn user_created(
        &self,
        u: &User,
        by: &Actor,
        has_next_plan: bool,
        reset_strategy: &str,
    ) {
        if self.cfg.notify.user_created {
            let kb = keyboards::user_menu(&u.username, u.status, None);
            let body = Self::details(u, has_next_plan, reset_strategy);
            self.event("🆕 <b>#Created</b>", u, body, Some(by), Some(kb))
                .await
        }
    }

    pub async fn user_updated(
        &self,
        u: &User,
        by: &Actor,
        has_next_plan: bool,
        reset_strategy: &str,
    ) {
        if self.cfg.notify.user_updated {
            let kb = keyboards::user_menu(&u.username, u.status, None);
            let body = Self::details(u, has_next_plan, reset_strategy);
            self.event("✏️ <b>#Modified</b>", u, body, Some(by), Some(kb))
                .await
        }
    }

    pub async fn user_deleted(&self, u: &User, by: &Actor) {
        if self.cfg.notify.user_deleted {
            self.event("🗑 <b>#Deleted</b>", u, Self::name_line(u), Some(by), None)
                .await
        }
    }

    /// Reports `u.status`; on-hold is not reported.
    pub async fn status_changed(&self, u: &User) {
        let title = match u.status {
            Status::Active => "✅ <b>#Activated</b>",
            Status::Disabled => "❌ <b>#Disabled</b>",
            Status::Limited => "🪫 <b>#Limited</b>",
            Status::Expired => "🕔 <b>#Expired</b>",
            Status::OnHold => return,
        };
        if self.cfg.notify.status_change {
            self.event(title, u, Self::name_line(u), None, None).await
        }
    }

    pub async fn usage_reset(&self, u: &User, by: &Actor) {
        if self.cfg.notify.usage_reset {
            self.event("🔁 <b>#Reset</b>", u, Self::name_line(u), Some(by), None)
                .await
        }
    }

    /// A "next plan" was applied.
    pub async fn auto_reset(&self, u: &User) {
        if self.cfg.notify.usage_reset {
            let body = format!(
                "{}\n<b>Traffic Limit :</b> <code>{}</code>\n<b>Expire Date :</b> <code>{}</code>",
                Self::name_line(u),
                limit(u.data_limit),
                datetime(u.expire)
            );
            self.event("🔁 <b>#AutoReset</b>", u, body, None, None)
                .await
        }
    }

    pub async fn subscription_revoked(&self, u: &User, by: &Actor) {
        if self.cfg.notify.sub_revoked {
            self.event("🔁 <b>#Revoked</b>", u, Self::name_line(u), Some(by), None)
                .await
        }
    }

    /// Panel login attempt. Unlike Marzban, the typed password is never sent.
    pub async fn login(&self, username: &str, client_ip: &str, success: bool) {
        if self.cfg.notify.login {
            let text = format!(
                "🔐 <b>#Login</b>\n{LINE}\n<b>Username</b> : <code>{}</code>\n<b>Client ip </b>: <code>{}</code>\n\
                 {LINE}\n<b>login status </b>: <code>{}</code>",
                esc(&crate::format::clip(username, 64)),
                esc(client_ip),
                if success { "✅ success" } else { "❌ failed" }
            );
            self.send(&text, None, None).await
        }
    }
}
