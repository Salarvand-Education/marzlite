//! The admin bot: long polling, menus and the create/edit wizards.
pub mod keyboards;
mod users;
mod wizard;

use crate::api::{ApiError, BotApi, Keyboard};
use crate::config::TelegramConfig;
use crate::format::{self, esc};
use crate::panel::{Panel, Status};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

pub(crate) const LINE: &str = "➖➖➖➖➖➖➖➖➖";

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Something that waits for a "Yes". Each button works once and dies when a
/// newer question replaces it or the bot restarts, so an old message in the
/// chat history can't repeat a bulk change.
#[derive(Clone, Debug)]
pub(crate) enum Action {
    Restart,
    Delete(String),
    Suspend(String),
    Activate(String),
    ResetUsage(String),
    Revoke(String),
    DeleteByStatus(Status),
    AddData(i64),
    AddTime(i64),
    Inbound {
        tag: String,
        add: bool,
    },
    Charge {
        username: String,
        template: i64,
        reset: bool,
    },
    SaveDraft,
}

/// Text the bot is waiting for.
#[derive(Clone, Debug)]
pub(crate) enum Step {
    Username,
    BulkCount,
    DataLimit,
    Expiry,
    HoldTimeout,
    Note(String),
    AllData,
    AllTime,
}

#[derive(Default)]
pub(crate) struct Session {
    pub step: Option<Step>,
    pub draft: Option<wizard::Draft>,
    pub confirm: HashMap<u64, Action>,
    /// Prompts and replies to delete once the step is done.
    pub junk: Vec<i64>,
    /// Inbound tags behind the index buttons of the inbound menu.
    pub tags: Vec<String>,
    pub tags_add: bool,
}

/// Who is talking and where.
#[derive(Clone, Debug)]
pub(crate) struct Ctx {
    pub chat: i64,
    pub from: i64,
    pub from_name: String,
    /// The message carrying the pressed button, or the incoming message.
    pub message: i64,
    /// Set for button presses.
    pub callback: Option<String>,
}

impl Ctx {
    pub fn by(&self) -> String {
        format!(
            "<b>By :</b> <a href=\"tg://user?id={}\">{}</a>",
            self.from,
            esc(&self.from_name)
        )
    }
}

pub struct Bot {
    pub(crate) api: BotApi,
    pub(crate) cfg: TelegramConfig,
    pub(crate) panel: Arc<dyn Panel>,
    sessions: Mutex<HashMap<i64, Session>>,
}

impl Bot {
    pub fn new(cfg: TelegramConfig, panel: Arc<dyn Panel>) -> anyhow::Result<Self> {
        let api = BotApi::new(&cfg.api_base, cfg.token.clone(), cfg.proxy_url.as_deref())?;
        Ok(Bot {
            api,
            cfg,
            panel,
            sessions: Mutex::default(),
        })
    }

    /// Long-poll forever. Stop it by dropping the future (abort the task).
    /// Updates sent while the bot was down are discarded.
    ///
    /// Only one poller per token is allowed: running this while the Python
    /// panel's bot still runs gives "409 Conflict".
    pub async fn run(&self) {
        if let Err(e) = self.api.drop_pending().await {
            tracing::warn!("telegram: could not drop old updates: {e}");
        }
        let mut offset = 0;
        let mut backoff = 1;
        loop {
            match self.api.get_updates(offset, 50).await {
                Ok(updates) => {
                    backoff = 1;
                    for u in updates {
                        offset = offset.max(u["update_id"].as_i64().unwrap_or(0) + 1);
                        self.handle_update(&u).await;
                    }
                }
                Err(e) => {
                    tracing::warn!("telegram polling failed: {e}");
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(60);
                }
            }
        }
    }

    /// Process one Telegram update. Errors are logged and shown to the admin.
    pub async fn handle_update(&self, update: &Value) {
        let callback = update.get("callback_query");
        let (msg, from) = match callback {
            Some(c) => (&c["message"], &c["from"]),
            None => (&update["message"], &update["message"]["from"]),
        };
        let (Some(chat), Some(from_id)) = (msg["chat"]["id"].as_i64(), from["id"].as_i64()) else {
            return;
        };
        let name = [from["first_name"].as_str(), from["last_name"].as_str()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        let cx = Ctx {
            chat,
            from: from_id,
            from_name: name,
            message: msg["message_id"].as_i64().unwrap_or(0),
            callback: callback.and_then(|c| c["id"].as_str()).map(String::from),
        };
        let is_admin = self.cfg.admin_ids.contains(&from_id) && self.cfg.admin_ids.contains(&chat);

        let result = if let Some(c) = callback {
            if !is_admin {
                return;
            }
            let data = c["data"].as_str().unwrap_or("").to_string();
            let mut sessions = self.sessions.lock().await;
            let r = self
                .on_button(&cx, sessions.entry(chat).or_default(), &data)
                .await;
            // Stops the button's spinner; fails harmlessly if already answered.
            let _ = self
                .api
                .answer_callback(c["id"].as_str().unwrap_or(""), "", false)
                .await;
            r
        } else {
            let Some(text) = msg["text"].as_str() else {
                return;
            };
            let (command, args) = command(text);
            if command == Some("usage") {
                self.usage(&cx, args).await
            } else if !is_admin {
                return;
            } else {
                let mut sessions = self.sessions.lock().await;
                let s = sessions.entry(chat).or_default();
                match command {
                    Some("start" | "help") => self.start(&cx, s).await,
                    Some("user") => self.search(&cx, args).await,
                    _ => match s.step.clone() {
                        Some(step) => self.on_text(&cx, s, step, text.trim()).await,
                        None => Ok(()),
                    },
                }
            }
        };

        if let Err(e) = result {
            tracing::warn!("telegram update failed: {e:#}");
            if is_admin {
                let text = format!("❌ {}", esc(&format::clip(&e.to_string(), 500)));
                let _ = self
                    .api
                    .send(chat, &text, Some(&keyboards::main_menu()))
                    .await;
            }
        }
    }

    /// Edit the menu message on a button press, else send a new one.
    pub(crate) async fn show(
        &self,
        cx: &Ctx,
        text: &str,
        kb: Option<&Keyboard>,
    ) -> anyhow::Result<()> {
        if cx.callback.is_some() {
            match self.api.edit(cx.chat, cx.message, text, kb).await {
                Ok(()) => return Ok(()),
                // Same content already on screen.
                Err(e) if not_modified(&e) => return Ok(()),
                // E.g. the button sits under a photo: send a new message.
                Err(_) => {}
            }
        }
        self.api.send(cx.chat, text, kb).await.map(drop)
    }

    pub(crate) async fn alert(&self, cx: &Ctx, text: &str) -> anyhow::Result<()> {
        match &cx.callback {
            Some(id) => self.api.answer_callback(id, text, true).await,
            None => self.api.send(cx.chat, &esc(text), None).await.map(drop),
        }
    }

    /// Ask for typed input.
    pub(crate) async fn prompt(
        &self,
        cx: &Ctx,
        s: &mut Session,
        step: Step,
        text: &str,
        back: &str,
    ) -> anyhow::Result<()> {
        let id = self
            .api
            .send(cx.chat, text, Some(&keyboards::cancel(back.to_string())))
            .await?;
        s.junk.push(id);
        s.step = Some(step);
        Ok(())
    }

    /// Reject typed input and keep waiting.
    pub(crate) async fn retry(&self, cx: &Ctx, s: &mut Session, text: &str) -> anyhow::Result<()> {
        let id = self
            .api
            .send(cx.chat, &format!("❌ {}", esc(text)), None)
            .await?;
        s.junk.extend([id, cx.message]);
        Ok(())
    }

    pub(crate) async fn cleanup(&self, chat: i64, s: &mut Session) {
        for id in s.junk.drain(..) {
            let _ = self.api.delete(chat, id).await;
        }
    }

    pub(crate) async fn ask(
        &self,
        cx: &Ctx,
        s: &mut Session,
        text: &str,
        action: Action,
    ) -> anyhow::Result<()> {
        let nonce = rand::random::<u64>();
        s.confirm.clear();
        s.confirm.insert(nonce, action);
        self.show(cx, text, Some(&keyboards::confirm(nonce))).await
    }

    /// A `#From_Bot` line in the logger channel, if one is set.
    pub(crate) async fn log(&self, cx: &Ctx, title: &str, body: &str) {
        if let Some(channel) = self.cfg.logger_channel {
            let text = format!("{title}\n{LINE}\n{body}\n{LINE}\n{}", cx.by());
            if let Err(e) = self.api.send(channel, &text, None).await {
                tracing::warn!("telegram log failed: {e}");
            }
        }
    }

    async fn start(&self, cx: &Ctx, s: &mut Session) -> anyhow::Result<()> {
        self.cleanup(cx.chat, s).await;
        *s = Session::default();
        let text = format!(
            "<a href=\"tg://user?id={}\">{}</a> Welcome to Marzban Telegram-Bot Admin Panel.\n\
             Here you can manage your users and proxies.\nTo get started, use the buttons below.\n\
             Also, You can get and modify users by /user command.",
            cx.from,
            esc(&cx.from_name)
        );
        self.api
            .send(cx.chat, &text, Some(&keyboards::main_menu()))
            .await
            .map(drop)
    }

    async fn on_text(
        &self,
        cx: &Ctx,
        s: &mut Session,
        step: Step,
        text: &str,
    ) -> anyhow::Result<()> {
        match step {
            Step::Note(username) => self.save_note(cx, s, &username, text).await,
            Step::AllData => match format::parse_gb(text, true).filter(|&v| v != 0) {
                Some(delta) => {
                    s.step = None;
                    s.junk.push(cx.message);
                    self.cleanup(cx.chat, s).await;
                    let q = format!(
                        "⚠️ Are you sure? this will change Data limit of all users according to <b>{}{}</b>",
                        if delta > 0 { "+" } else { "" },
                        format::size(delta)
                    );
                    self.ask(cx, s, &q, Action::AddData(delta)).await
                }
                None => {
                    self.retry(cx, s, "Data limit must be a number and not zero.")
                        .await
                }
            },
            Step::AllTime => match text
                .parse::<i64>()
                .ok()
                .filter(|&d| d != 0 && d.abs() <= 36_500)
            {
                Some(days) => {
                    s.step = None;
                    s.junk.push(cx.message);
                    self.cleanup(cx.chat, s).await;
                    let q = format!("⚠️ Are you sure? this will change Expiry Time of all users according to <b>{days} Days</b>");
                    self.ask(cx, s, &q, Action::AddTime(days)).await
                }
                None => {
                    self.retry(cx, s, "Days must be as a number and not zero.")
                        .await
                }
            },
            step => self.wizard_text(cx, s, step, text).await,
        }
    }

    async fn on_button(&self, cx: &Ctx, s: &mut Session, data: &str) -> anyhow::Result<()> {
        let (cmd, arg) = data.split_once(':').unwrap_or((data, ""));
        // Pressing any other button abandons a pending text prompt.
        if cmd != "random" {
            s.step = None;
        }
        match cmd {
            "system" => self.system(cx).await,
            "cancel" => {
                self.cleanup(cx.chat, s).await;
                *s = Session::default();
                self.system(cx).await
            }
            "ok" => match arg.parse().ok().and_then(|n: u64| s.confirm.remove(&n)) {
                Some(action) => self.execute(cx, s, action).await,
                None => {
                    self.alert(
                        cx,
                        "This button has expired. Please start again with /start.",
                    )
                    .await
                }
            },
            "restart" => {
                self.ask(
                    cx,
                    s,
                    "⚠️ Are you sure? This will restart Xray core.",
                    Action::Restart,
                )
                .await
            }
            "users" => self.users(cx, arg.parse().unwrap_or(1)).await,
            "user" => {
                s.draft = None;
                let (name, page) = arg.split_once(':').unwrap_or((arg, "1"));
                self.user(cx, name, page.parse().unwrap_or(1)).await
            }
            "delete" | "suspend" | "activate" | "reset" | "revoke" => {
                let name = arg.to_string();
                let code = esc(arg);
                let (q, action) = match cmd {
                    "delete" => (
                        format!("This will delete user <code>{code}</code>."),
                        Action::Delete(name),
                    ),
                    "suspend" => (
                        format!("This will suspend user <code>{code}</code>."),
                        Action::Suspend(name),
                    ),
                    "activate" => (
                        format!("This will activate user <code>{code}</code>."),
                        Action::Activate(name),
                    ),
                    "reset" => (
                        format!("This will Reset Usage of user <code>{code}</code>."),
                        Action::ResetUsage(name),
                    ),
                    _ => (
                        format!(
                            "This will <b>Revoke Subscription</b> link for <code>{code}</code>‼️"
                        ),
                        Action::Revoke(name),
                    ),
                };
                self.ask(cx, s, &format!("⚠️ Are you sure? {q}"), action)
                    .await
            }
            "edit_all" => self.edit_all(cx).await,
            "del_expired" | "del_limited" => {
                let (status, word) = if cmd == "del_expired" {
                    (Status::Expired, "Expired")
                } else {
                    (Status::Limited, "Limited")
                };
                let q = format!("⚠️ Are you sure? This will <b>DELETE All {word} Users</b>‼️");
                self.ask(cx, s, &q, Action::DeleteByStatus(status)).await
            }
            "all_data" => {
                self.prompt(
                    cx,
                    s,
                    Step::AllData,
                    "🔋 Enter Data Limit to increase or decrease (GB):",
                    "cancel",
                )
                .await
            }
            "all_time" => {
                self.prompt(
                    cx,
                    s,
                    Step::AllTime,
                    "📅 Enter Days to increase or decrease expiry:",
                    "cancel",
                )
                .await
            }
            "in_add" | "in_rm" => self.inbound_menu(cx, s, cmd == "in_add").await,
            "inb" => match arg.parse().ok().and_then(|i: usize| s.tags.get(i).cloned()) {
                Some(tag) => {
                    let add = s.tags_add;
                    let q = format!(
                        "⚠️ Are you sure? This will <b>{} {} for All Users</b>‼️",
                        if add { "Add" } else { "Remove" },
                        esc(&tag)
                    );
                    self.ask(cx, s, &q, Action::Inbound { tag, add }).await
                }
                None => self.alert(cx, "This menu has expired.").await,
            },
            "note" => self.ask_note(cx, s, arg).await,
            "links" => self.links(cx, arg).await,
            "qr_cfg" => self.qr_configs(cx, arg).await,
            "qr_sub" => self.qr_sub(cx, arg).await,
            "charge" => self.charge_menu(cx, arg).await,
            "chg" => match arg
                .split_once(':')
                .and_then(|(id, n)| Some((id.parse().ok()?, n)))
            {
                Some((id, name)) => self.charge_preview(cx, s, id, name).await,
                None => Ok(()),
            },
            _ => self.wizard_button(cx, s, cmd, arg).await,
        }
    }
}

fn not_modified(e: &anyhow::Error) -> bool {
    e.downcast_ref::<ApiError>()
        .is_some_and(|a| a.description.contains("message is not modified"))
}

/// Split `/cmd@bot args`.
fn command(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text.trim().strip_prefix('/') else {
        return (None, "");
    };
    let (head, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    (Some(head.split('@').next().unwrap_or(head)), args.trim())
}
