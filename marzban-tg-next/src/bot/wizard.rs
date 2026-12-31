//! Create and edit flows: username, count, limit, status, expiry, inbounds.
use super::{keyboards, now, Action, Bot, Ctx, Session, Step};
use crate::api::Keyboard;
use crate::format::{self, esc, limit, Span};
use crate::panel::{Inbounds, NewUser, Status, Template, User, UserChange};
use rand::Rng;

const MAX_BULK: u64 = 200;
const USERNAME_HELP: &str =
    "Username only can be 3 to 32 characters and contain a-z, A-Z, 0-9, and underscores in between.";

#[derive(Clone, Debug, Default)]
pub(crate) struct Draft {
    /// Set when editing an existing user.
    editing: Option<String>,
    bulk: bool,
    count: u64,
    template: Option<Template>,
    username: String,
    status: Status,
    data_limit: Option<i64>,
    expire: Option<i64>,
    hold_duration: Option<i64>,
    hold_timeout: Option<i64>,
    inbounds: Inbounds,
    /// All server inbounds, in button order.
    available: Vec<(String, Vec<String>)>,
    // What the admin changed while editing.
    changed_data: bool,
    changed_expiry: bool,
    changed_timeout: bool,
    changed_inbounds: bool,
}

impl Draft {
    fn from_user(u: &User) -> Draft {
        Draft {
            editing: Some(u.username.clone()),
            username: u.username.clone(),
            status: u.status,
            data_limit: u.data_limit,
            expire: u.expire,
            hold_duration: u.on_hold_expire_duration,
            hold_timeout: u.on_hold_timeout,
            inbounds: u.inbounds.clone(),
            count: 1,
            ..Default::default()
        }
    }

    fn change(&self, flow: Option<String>) -> UserChange {
        let hold = self.status == Status::OnHold;
        UserChange {
            data_limit: self.changed_data.then_some(self.data_limit),
            expire: (self.changed_expiry && !hold).then_some(self.expire),
            on_hold_expire_duration: self.hold_duration.filter(|_| self.changed_expiry && hold),
            on_hold_timeout: self.changed_timeout.then_some(self.hold_timeout),
            inbounds: self.changed_inbounds.then(|| self.inbounds.clone()),
            vless_flow: flow.filter(|_| self.changed_inbounds),
            ..Default::default()
        }
    }
}

impl Bot {
    async fn ask_username(&self, cx: &Ctx, s: &mut Session) -> anyhow::Result<()> {
        let text = format!("👤 Enter username:\n⚠️ {USERNAME_HELP}");
        let id = self
            .api
            .send(cx.chat, &text, Some(&keyboards::random_username()))
            .await?;
        s.junk.push(id);
        s.step = Some(Step::Username);
        Ok(())
    }

    pub(super) async fn wizard_button(
        &self,
        cx: &Ctx,
        s: &mut Session,
        cmd: &str,
        arg: &str,
    ) -> anyhow::Result<()> {
        match cmd {
            "add" | "bulk" => {
                self.cleanup(cx.chat, s).await;
                s.draft = Some(Draft {
                    bulk: cmd == "bulk",
                    count: 1,
                    ..Default::default()
                });
                s.confirm.clear();
                let _ = self.api.delete(cx.chat, cx.message).await;
                self.ask_username(cx, s).await
            }
            "tpl_add" | "tpl_bulk" => {
                let templates = self.panel.templates().await?;
                if templates.is_empty() {
                    return self.alert(cx, "You don't have any User Templates!").await;
                }
                s.draft = Some(Draft {
                    bulk: cmd == "tpl_bulk",
                    count: 1,
                    ..Default::default()
                });
                let mut kb = Keyboard(
                    templates
                        .chunks(2)
                        .map(|c| {
                            c.iter()
                                .map(|t| (t.name.clone(), format!("tpl:{}", t.id)))
                                .collect()
                        })
                        .collect(),
                );
                kb = kb.row([("🔙 Back", "cancel".into())]);
                self.show(
                    cx,
                    "<b>Select a Template to create user from</b>:",
                    Some(&kb),
                )
                .await
            }
            "edit" => {
                let Some(u) = self.panel.user(arg).await? else {
                    return self.alert(cx, "❌ User not found.").await;
                };
                self.cleanup(cx.chat, s).await;
                s.step = None;
                s.draft = Some(Draft::from_user(&u));
                self.show_editor(cx, s).await
            }
            _ => {
                let Some(draft) = s.draft.as_mut() else {
                    return self
                        .alert(cx, "This menu has expired. Please start again with /start.")
                        .await;
                };
                match cmd {
                    "tpl" => {
                        let id: i64 = arg.parse().unwrap_or(0);
                        let Some(t) = self
                            .panel
                            .templates()
                            .await?
                            .into_iter()
                            .find(|t| t.id == id)
                        else {
                            return self.alert(cx, "Template not found!").await;
                        };
                        draft.data_limit = t.data_limit;
                        draft.inbounds = t.inbounds.clone();
                        let info = template_info(&t);
                        draft.template = Some(t);
                        self.show(cx, &info, None).await?;
                        self.ask_username(cx, s).await
                    }
                    "random" if matches!(s.step, Some(Step::Username)) => {
                        let name = loop {
                            let name = {
                                let mut rng = rand::thread_rng();
                                let mut name = String::from(rng.gen_range('a'..='z'));
                                name.extend((0..7).map(|_| {
                                    rng.sample(rand::distributions::Alphanumeric) as char
                                }));
                                affix(draft.template.as_ref(), &name)
                            };
                            if self.panel.user(&name).await?.is_none() {
                                break name;
                            }
                        };
                        self.set_username(cx, s, name).await
                    }
                    "status" => {
                        draft.status = if arg == "onhold" {
                            Status::OnHold
                        } else {
                            Status::Active
                        };
                        let _ = self.api.delete(cx.chat, cx.message).await;
                        if let Some(t) = &draft.template {
                            let duration = t.expire_duration.unwrap_or(0);
                            if draft.status == Status::OnHold {
                                draft.hold_duration = Some(duration);
                                draft.expire = None;
                            } else {
                                draft.expire = Some(format::end_of_today(now()) + duration);
                            }
                            return self.show_editor(cx, s).await;
                        }
                        let text = if draft.status == Status::OnHold {
                            "⬆️ Enter Expire Days\nUse <code>3d</code> or <code>2m</code>, or a number of days:"
                        } else {
                            "⬆️ Enter Expire Date (YYYY-MM-DD)\nor <code>3d</code> / <code>2m</code>\n⚠️ Send 0 for never expire."
                        };
                        self.prompt(cx, s, Step::Expiry, text, "cancel").await
                    }
                    "ed" => {
                        let back = format!("user:{}", draft.username);
                        let (step, text) = match arg {
                            "data" => (Step::DataLimit, "📶 Enter Data Limit (GB):\n⚠️ Send 0 for unlimited."),
                            "expire" if draft.status == Status::OnHold => (
                                Step::Expiry,
                                "📅 Enter on-hold expire duration like below:\n<code>3d</code> for 3 days\n<code>2m</code> for 2 months",
                            ),
                            "expire" => (
                                Step::Expiry,
                                "📅 Enter expire date like below:\n<code>3d</code> for 3 days\n<code>2m</code> for 2 months\n\
                                 or date as (YYYY-MM-DD)\n⚠️ Send 0 for never expire.",
                            ),
                            _ => (
                                Step::HoldTimeout,
                                "📅 Enter Timeout for on hold\n<code>3d</code> for 3 days\n<code>2m</code> for 2 months\n\
                                 or date as (YYYY-MM-DD)\n⚠️ Send 0 for never expire.",
                            ),
                        };
                        self.prompt(cx, s, step, text, &back).await
                    }
                    "proto" | "in" => {
                        if draft.template.is_some() && draft.editing.is_none() {
                            return Ok(());
                        }
                        let mut parts = arg
                            .split('.')
                            .map(|p| p.parse::<usize>().unwrap_or(usize::MAX));
                        let p = parts.next().unwrap_or(usize::MAX);
                        let Some((protocol, tags)) = draft.available.get(p).cloned() else {
                            return Ok(());
                        };
                        if cmd == "proto" {
                            if draft.inbounds.remove(&protocol).is_none() {
                                draft.inbounds.insert(protocol, tags);
                            }
                        } else if let Some(tag) = parts.next().and_then(|i| tags.get(i)) {
                            let list = draft.inbounds.entry(protocol.clone()).or_default();
                            match list.iter().position(|t| t == tag) {
                                Some(i) => {
                                    list.remove(i);
                                }
                                None => list.push(tag.clone()),
                            }
                            if list.is_empty() {
                                draft.inbounds.remove(&protocol);
                            }
                        }
                        draft.changed_inbounds = true;
                        self.show_editor(cx, s).await
                    }
                    "help" => self.alert(cx, "Press the (✏️ Edit) button to edit").await,
                    _ => Ok(()),
                }
            }
        }
    }

    pub(super) async fn wizard_text(
        &self,
        cx: &Ctx,
        s: &mut Session,
        step: Step,
        text: &str,
    ) -> anyhow::Result<()> {
        let Some(draft) = s.draft.as_mut() else {
            s.step = None;
            return Ok(());
        };
        let t_now = now();
        match step {
            Step::Username => {
                let name = affix(draft.template.as_ref(), text);
                if !format::valid_username(&name) {
                    return self.retry(cx, s, USERNAME_HELP).await;
                }
                if self.panel.user(&name).await?.is_some() {
                    return self.retry(cx, s, "Username already exists.").await;
                }
                s.junk.push(cx.message);
                self.set_username(cx, s, name).await
            }
            Step::BulkCount => match text.parse::<u64>() {
                Ok(n) if (1..=MAX_BULK).contains(&n) => {
                    draft.count = n;
                    s.junk.push(cx.message);
                    self.after_count(cx, s).await
                }
                _ => {
                    self.retry(
                        cx,
                        s,
                        &format!("Bulk number must be between 1 and {MAX_BULK}."),
                    )
                    .await
                }
            },
            Step::DataLimit => {
                let Some(v) = format::parse_gb(text, false) else {
                    return self
                        .retry(cx, s, "Data limit must be a number, 0 or more.")
                        .await;
                };
                draft.data_limit = (v > 0).then_some(v);
                draft.changed_data = true;
                s.junk.push(cx.message);
                s.step = None;
                self.cleanup(cx.chat, s).await;
                if s.draft.as_ref().is_some_and(|d| d.editing.is_some()) {
                    self.show_editor(cx, s).await
                } else {
                    let text = "⚡ Select User Status:\nOn Hold: Expiration starts after the first connection\n\
                                Active: Expiration starts from now";
                    self.api
                        .send(cx.chat, text, Some(&keyboards::status_select()))
                        .await
                        .map(drop)
                }
            }
            Step::Expiry => {
                if draft.status == Status::OnHold {
                    let span = Span::parse(text).or_else(|| {
                        text.parse()
                            .ok()
                            .filter(|&n| n > 0 && n < 1000)
                            .map(Span::Days)
                    });
                    let Some(span) = span else {
                        return self
                            .retry(cx, s, "Expire days is required, like 30d or 2m.")
                            .await;
                    };
                    draft.hold_duration = Some(span.seconds());
                } else {
                    match format::parse_expiry(text, t_now) {
                        Ok(v) => draft.expire = v,
                        Err(e) => return self.retry(cx, s, e).await,
                    }
                }
                draft.changed_expiry = true;
                s.junk.push(cx.message);
                s.step = None;
                let ask_timeout = draft.status == Status::OnHold && draft.editing.is_none();
                self.cleanup(cx.chat, s).await;
                if ask_timeout {
                    let text = "⬆️ Enter timeout (YYYY-MM-DD)\nor <code>3d</code> / <code>2m</code>\n⚠️ Send 0 for never timeout.";
                    self.prompt(cx, s, Step::HoldTimeout, text, "cancel").await
                } else {
                    self.show_editor(cx, s).await
                }
            }
            Step::HoldTimeout => {
                match format::parse_expiry(text, t_now) {
                    Ok(v) => draft.hold_timeout = v,
                    Err(e) => return self.retry(cx, s, e).await,
                }
                draft.changed_timeout = true;
                s.junk.push(cx.message);
                s.step = None;
                self.cleanup(cx.chat, s).await;
                self.show_editor(cx, s).await
            }
            Step::Note(_) | Step::AllData | Step::AllTime => Ok(()),
        }
    }

    async fn set_username(&self, cx: &Ctx, s: &mut Session, name: String) -> anyhow::Result<()> {
        if !format::valid_username(&name) {
            return self.retry(cx, s, USERNAME_HELP).await;
        }
        let Some(draft) = s.draft.as_mut() else {
            return Ok(());
        };
        draft.username = name;
        let bulk = draft.bulk;
        s.step = None;
        self.cleanup(cx.chat, s).await;
        if bulk {
            self.prompt(cx, s, Step::BulkCount, "how many do you want?", "cancel")
                .await
        } else {
            self.after_count(cx, s).await
        }
    }

    async fn after_count(&self, cx: &Ctx, s: &mut Session) -> anyhow::Result<()> {
        s.step = None;
        self.cleanup(cx.chat, s).await;
        let Some(draft) = s.draft.as_mut() else {
            return Ok(());
        };
        match &draft.template {
            None => {
                self.prompt(
                    cx,
                    s,
                    Step::DataLimit,
                    "⬆️ Enter Data Limit (GB):\n⚠️ Send 0 for unlimited.",
                    "cancel",
                )
                .await
            }
            Some(t) if t.expire_duration.is_some() => {
                let text = "⚡ Select User Status:\nOn Hold: Expiration starts after the first connection\n\
                            Active: Expiration starts from now";
                self.api
                    .send(cx.chat, text, Some(&keyboards::status_select()))
                    .await
                    .map(drop)
            }
            Some(_) => {
                draft.status = Status::Active;
                self.show_editor(cx, s).await
            }
        }
    }

    /// Summary with inbound toggles and "Done".
    async fn show_editor(&self, cx: &Ctx, s: &mut Session) -> anyhow::Result<()> {
        let server = self.panel.inbounds().await?;
        let nonce = rand::random::<u64>();
        let Some(d) = s.draft.as_mut() else {
            return Ok(());
        };
        d.available = server.into_iter().collect();
        let editing = d.editing.is_some();
        let name = d.username.clone();

        let mut text = if editing {
            format!("📝 Editing user <code>{}</code>", esc(&name))
        } else {
            format!("📝 Creating user <code>{}</code>", esc(&name))
        };
        if d.count > 1 {
            text.push_str(&format!(
                " × {} (last: <code>{}</code>)",
                d.count,
                esc(&format::bulk_name(&name, d.count - 1))
            ));
        }
        text.push_str(&format!(
            "\n<b>Data limit:</b> <code>{}</code>",
            limit(d.data_limit)
        ));
        if d.status == Status::OnHold {
            text.push_str(&format!(
                "\n<b>On hold duration:</b> <code>{} days</code>\n<b>Auto enable at:</b> <code>{}</code>",
                d.hold_duration.unwrap_or(0) / 86_400,
                format::date(d.hold_timeout)
            ));
        } else {
            text.push_str(&format!(
                "\n<b>Expire date:</b> <code>{}</code>",
                format::date(d.expire)
            ));
        }

        let mut kb = Keyboard::default();
        if editing {
            kb = kb.row([
                ("✏️ Data limit", "ed:data".into()),
                ("✏️ Expiry", "ed:expire".into()),
            ]);
            if d.status == Status::OnHold {
                kb = kb.row([("🌀 Auto enable at", "ed:timeout".into())]);
            }
        }
        if editing || d.template.is_none() {
            for (p, (protocol, tags)) in d.available.iter().enumerate() {
                let selected = d.inbounds.get(protocol);
                let mark = if selected.is_some() { "✅" } else { "❌" };
                kb.0.push(vec![(
                    format!("🌐 {} {mark}", protocol.to_uppercase()),
                    format!("proto:{p}"),
                )]);
                if let Some(selected) = selected {
                    for (i, tag) in tags.iter().enumerate() {
                        let mark = if selected.contains(tag) { "✅" } else { "❌" };
                        kb.0.push(vec![(format!("«{tag}» {mark}"), format!("in:{p}.{i}"))]);
                    }
                }
            }
        } else {
            for (protocol, tags) in &d.inbounds {
                text.push_str(&format!(
                    "\n<b>{}:</b> {}",
                    esc(&protocol.to_uppercase()),
                    esc(&tags.join(", "))
                ));
            }
        }
        let back = if editing {
            format!("user:{name}")
        } else {
            "cancel".into()
        };
        kb = kb
            .row([("Done", format!("ok:{nonce}"))])
            .row([("Cancel", back)]);
        s.confirm.clear();
        s.confirm.insert(nonce, Action::SaveDraft);
        self.show(cx, &text, Some(&kb)).await
    }

    pub(super) async fn save_draft(&self, cx: &Ctx, s: &mut Session) -> anyhow::Result<()> {
        let Some(d) = s.draft.clone() else {
            return Ok(());
        };
        // Templates may leave inbounds empty, meaning "all of them".
        let inbounds = if d.inbounds.is_empty() && d.template.is_some() && d.editing.is_none() {
            self.panel.inbounds().await?
        } else {
            d.inbounds.clone()
        };
        if inbounds.is_empty() {
            // Put the editor back so the button works again.
            self.alert(cx, "❌ No inbounds selected.").await?;
            return self.show_editor(cx, s).await;
        }
        // Numbering can push a long name past the limit: check before creating any.
        if d.editing.is_none()
            && !format::valid_username(&format::bulk_name(&d.username, d.count.max(1) - 1))
        {
            anyhow::bail!("the numbered usernames would be too long; use a shorter name");
        }
        s.draft = None;
        s.step = None;
        let flow = self.cfg.default_vless_flow.clone();

        if let Some(name) = &d.editing {
            let before = self
                .panel
                .user(name)
                .await?
                .ok_or_else(|| anyhow::anyhow!("user no longer exists"))?;
            let u = self.panel.modify_user(name, d.change(flow)).await?;
            self.show_user(cx, &u, None).await?;
            self.log_edit(cx, &before, &u).await;
            return Ok(());
        }

        for (created, i) in (0..d.count.max(1)).enumerate() {
            let username = format::bulk_name(&d.username, i);
            let hold = d.status == Status::OnHold;
            let new = NewUser {
                username: username.clone(),
                status: d.status,
                data_limit: d.data_limit,
                expire: d.expire.filter(|_| !hold),
                on_hold_expire_duration: d.hold_duration.filter(|_| hold),
                on_hold_timeout: d.hold_timeout.filter(|_| hold),
                inbounds: inbounds.clone(),
                vless_flow: flow.clone(),
            };
            let u = match self.panel.create_user(new).await {
                Ok(u) => u,
                Err(e) => {
                    anyhow::bail!("stopped at {username} after creating {created}: {e}")
                }
            };
            if d.count > 1 {
                let kb = keyboards::user_menu(&u.username, u.status, None);
                self.api
                    .send(cx.chat, &format::user_info(&u, now()), Some(&kb))
                    .await?;
            } else {
                self.show_user(cx, &u, None).await?;
            }
            let expiry = if hold {
                format!(
                    "<b>On Hold Expire Duration :</b> <code>{} days</code>\n<b>On Hold Timeout :</b> <code>{}</code>",
                    d.hold_duration.unwrap_or(0) / 86_400,
                    format::datetime(d.hold_timeout)
                )
            } else {
                format!(
                    "<b>Expire Date :</b> <code>{}</code>",
                    format::datetime(u.expire)
                )
            };
            let protocols: Vec<&str> = inbounds.keys().map(String::as_str).collect();
            let body = format!(
                "<b>Username :</b> <code>{}</code>\n<b>Status :</b> <code>{}</code>\n<b>Traffic Limit :</b> <code>{}</code>\n\
                 {expiry}\n<b>Proxies :</b> <code>{}</code>",
                esc(&u.username),
                if hold { "On Hold" } else { "Active" },
                limit(u.data_limit),
                esc(&protocols.join(", "))
            );
            self.log(cx, "🆕 <b>#Created #From_Bot</b>", &body).await;
        }
        Ok(())
    }

    async fn log_edit(&self, cx: &Ctx, before: &User, after: &User) {
        let name = format!("<b>Username :</b> <code>{}</code>", esc(&after.username));
        if before.data_limit != after.data_limit {
            let body = format!(
                "{name}\n<b>Last Traffic Limit :</b> <code>{}</code>\n<b>New Traffic Limit :</b> <code>{}</code>",
                limit(before.data_limit),
                limit(after.data_limit)
            );
            self.log(cx, "📶 <b>#Traffic_Change #From_Bot</b>", &body)
                .await;
        }
        if before.expire != after.expire {
            let body = format!(
                "{name}\n<b>Last Expire Date :</b> <code>{}</code>\n<b>New Expire Date :</b> <code>{}</code>",
                format::datetime(before.expire),
                format::datetime(after.expire)
            );
            self.log(cx, "📅 <b>#Expiry_Change #From_Bot</b>", &body)
                .await;
        }
        if before.inbounds != after.inbounds {
            let list = |i: &Inbounds| i.values().flatten().cloned().collect::<Vec<_>>().join(", ");
            let body = format!(
                "{name}\n<b>Last Proxies :</b> <code>{}</code>\n<b>New Proxies :</b> <code>{}</code>",
                esc(&list(&before.inbounds)),
                esc(&list(&after.inbounds))
            );
            self.log(cx, "⚙️ <b>#Inbounds_Change #From_Bot</b>", &body)
                .await;
        }
    }
}

/// Apply a template's username prefix and suffix.
fn affix(t: Option<&Template>, name: &str) -> String {
    let part = |f: fn(&Template) -> &Option<String>| t.and_then(|t| f(t).as_deref()).unwrap_or("");
    format!(
        "{}{name}{}",
        part(|t| &t.username_prefix),
        part(|t| &t.username_suffix)
    )
}

fn template_info(t: &Template) -> String {
    let protocols: String = t
        .inbounds
        .iter()
        .map(|(p, tags)| {
            format!(
                "\n├─ <b>{}</b>\n├───{}",
                esc(&p.to_uppercase()),
                esc(&tags.join(", "))
            )
        })
        .collect();
    let expire = t
        .expire_duration
        .map(|d| format::date(Some(now() + d)))
        .unwrap_or_else(|| "Never".into());
    format!(
        "📊 Template Info:\nID: <b>{}</b>\nData Limit: <b>{}</b>\nExpire Date: <b>{expire}</b>\n\
         Username Prefix: <b>{}</b>\nUsername Suffix: <b>{}</b>\nProtocols: {protocols}",
        t.id,
        limit(t.data_limit),
        esc(t.username_prefix.as_deref().unwrap_or("-")),
        esc(t.username_suffix.as_deref().unwrap_or("-")),
    )
}
