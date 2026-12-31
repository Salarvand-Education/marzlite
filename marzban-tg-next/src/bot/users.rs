//! Viewing users, single-user actions and bulk actions.
use super::{keyboards, now, Action, Bot, Ctx, Session, Step, LINE};
use crate::api::Keyboard;
use crate::format::{self, esc, limit, size, GB};
use crate::panel::{Status, Template, User, UserChange};

impl Bot {
    pub(super) async fn system(&self, cx: &Ctx) -> anyhow::Result<()> {
        let i = self.panel.system_info().await?;
        let users = self.panel.all_users().await?;
        let count = |st| users.iter().filter(|u| u.status == st).count();
        let (active, hold) = (count(Status::Active), count(Status::OnHold));
        let text = format!(
            "🎛 <b>CPU Cores</b>: <code>{}</code>\n🖥 <b>CPU Usage</b>: <code>{:.1}%</code>\n{LINE}\n\
             📊 <b>Total Memory</b>: <code>{}</code>\n📈 <b>In Use Memory</b>: <code>{}</code>\n\
             📉 <b>Free Memory</b>: <code>{}</code>\n{LINE}\n⬇️ <b>Download Usage</b>: <code>{}</code>\n\
             ⬆️ <b>Upload Usage</b>: <code>{}</code>\n↕️ <b>Total Usage</b>: <code>{}</code>\n{LINE}\n\
             👥 <b>Total Users</b>: <code>{}</code>\n🟢 <b>Active Users</b>: <code>{active}</code>\n\
             🟣 <b>OnHold Users</b>: <code>{hold}</code>\n🔴 <b>Deactivate Users</b>: <code>{}</code>\n{LINE}\n\
             ⏫ <b>Upload Speed</b>: <code>{}/s</code>\n⏬ <b>Download Speed</b>: <code>{}/s</code>",
            i.cpu_cores,
            i.cpu_percent,
            size(i.mem_total),
            size(i.mem_used),
            size(i.mem_free),
            size(i.downlink),
            size(i.uplink),
            size(i.uplink + i.downlink),
            users.len(),
            users.len() - active - hold,
            size(i.up_speed),
            size(i.down_speed),
        );
        self.show(cx, &text, Some(&keyboards::main_menu())).await
    }

    pub(super) async fn users(&self, cx: &Ctx, page: usize) -> anyhow::Result<()> {
        let page = page.clamp(1, 1_000_000);
        let (users, total) = self.panel.users_page((page - 1) * 10, 10).await?;
        let pages = total.div_ceil(10);
        let text = format!("👥 Users: (Page {page}/{pages})\n✅ Active\n❌ Disabled\n🕰 Expired\n🪫 Limited\n🔌 OnHold");
        self.show(cx, &text, Some(&keyboards::user_list(&users, page, pages)))
            .await
    }

    async fn find(&self, cx: &Ctx, name: &str) -> anyhow::Result<Option<User>> {
        let user = self.panel.user(name).await?;
        if user.is_none() {
            self.alert(cx, "❌ User not found.").await?;
        }
        Ok(user)
    }

    pub(super) async fn show_user(
        &self,
        cx: &Ctx,
        u: &User,
        page: Option<usize>,
    ) -> anyhow::Result<()> {
        let kb = keyboards::user_menu(&u.username, u.status, page);
        self.show(cx, &format::user_info(u, now()), Some(&kb)).await
    }

    pub(super) async fn user(&self, cx: &Ctx, name: &str, page: usize) -> anyhow::Result<()> {
        match self.find(cx, name).await? {
            Some(u) => self.show_user(cx, &u, Some(page)).await,
            None => Ok(()),
        }
    }

    pub(super) async fn search(&self, cx: &Ctx, args: &str) -> anyhow::Result<()> {
        if args.is_empty() {
            let help = "❌ You must pass some usernames\n\n<b>Usage:</b> <code>/user username1 username2</code>";
            return self.api.send(cx.chat, help, None).await.map(drop);
        }
        for name in args.split_whitespace().take(10) {
            match self.panel.user(name).await? {
                Some(u) => self.show_user(cx, &u, None).await?,
                None => {
                    let text = format!("❌ User «{}» not found.", esc(name));
                    self.api.send(cx.chat, &text, None).await?;
                }
            }
        }
        Ok(())
    }

    /// Public, as in Marzban: anyone who knows a username can see its usage.
    pub(super) async fn usage(&self, cx: &Ctx, args: &str) -> anyhow::Result<()> {
        let text = match args.split_whitespace().next() {
            None => "Usage: <code>/usage username</code>".to_string(),
            Some(name) => match self.panel.user(name).await {
                Ok(Some(u)) => format::usage(&u, now()),
                Ok(None) => "No user found with this username".into(),
                // Don't show internal errors to strangers.
                Err(e) => {
                    tracing::warn!("/usage failed: {e:#}");
                    "Something went wrong, try again later.".into()
                }
            },
        };
        self.api.send(cx.chat, &text, None).await.map(drop)
    }

    pub(super) async fn links(&self, cx: &Ctx, name: &str) -> anyhow::Result<()> {
        let Some(u) = self.find(cx, name).await? else {
            return Ok(());
        };
        let mut text = format!("<code>{}</code>\n\n", esc(&u.subscription_url));
        let mut cut = false;
        for link in &u.links {
            let block = format!("\n<code>{}</code>", esc(link));
            if text.len() + block.len() > 4000 {
                cut = true;
                break;
            }
            text.push_str(&block);
        }
        if cut {
            text.push_str("\n\n<b>... full list in the file below</b>");
        }
        self.show(cx, &text, Some(&keyboards::links(&u.username)))
            .await?;
        if cut {
            let file = format!("{}_links.txt", u.username);
            self.api
                .send_document(cx.chat, &file, u.links.join("\n").as_bytes(), "")
                .await?;
        }
        Ok(())
    }

    pub(super) async fn qr_configs(&self, cx: &Ctx, name: &str) -> anyhow::Result<()> {
        let Some(u) = self.find(cx, name).await? else {
            return Ok(());
        };
        for link in &u.links {
            let caption = format!("<code>{}</code>", esc(link));
            let caption = if caption.len() <= 1024 {
                caption
            } else {
                String::new()
            };
            match qr_png(link) {
                Ok(png) => self.api.send_photo(cx.chat, &png, &caption, None).await?,
                Err(_) => self.alert(cx, "A link is too long for a QR code.").await?,
            }
        }
        Ok(())
    }

    pub(super) async fn qr_sub(&self, cx: &Ctx, name: &str) -> anyhow::Result<()> {
        let Some(u) = self.find(cx, name).await? else {
            return Ok(());
        };
        let kb = u.subscription_url.starts_with("http").then(|| {
            Keyboard::default().row([("🚀 Subscription Page", u.subscription_url.clone())])
        });
        let png = qr_png(&u.subscription_url)?;
        self.api
            .send_photo(cx.chat, &png, &format::qr_caption(&u, now()), kb.as_ref())
            .await
    }

    pub(super) async fn ask_note(
        &self,
        cx: &Ctx,
        s: &mut Session,
        name: &str,
    ) -> anyhow::Result<()> {
        let Some(u) = self.find(cx, name).await? else {
            return Ok(());
        };
        let text = format!(
            "<b>📝 Current Note:</b> <code>{}</code>\n\nSend new Note for <code>{}</code>",
            esc(&format::clip(u.note.as_deref().unwrap_or("-"), 500)),
            esc(&u.username)
        );
        let back = format!("user:{}", u.username);
        self.prompt(cx, s, Step::Note(u.username), &text, &back)
            .await
    }

    pub(super) async fn save_note(
        &self,
        cx: &Ctx,
        s: &mut Session,
        name: &str,
        note: &str,
    ) -> anyhow::Result<()> {
        if note.chars().count() > 500 {
            return self
                .retry(cx, s, "Note can not be more than 500 characters.")
                .await;
        }
        s.step = None;
        let old = self
            .panel
            .user(name)
            .await?
            .and_then(|u| u.note)
            .unwrap_or_default();
        let change = UserChange {
            note: Some(note.to_string()),
            ..Default::default()
        };
        let u = self.panel.modify_user(name, change).await?;
        self.cleanup(cx.chat, s).await;
        self.show_user(cx, &u, None).await?;
        let body = format!(
            "<b>Username :</b> <code>{}</code>\n<b>Last Note :</b> <code>{}</code>\n<b>New Note :</b> <code>{}</code>",
            esc(name),
            esc(&old),
            esc(note)
        );
        self.log(cx, "📝 <b>#Edit_Note #From_Bot</b>", &body).await;
        Ok(())
    }

    pub(super) async fn edit_all(&self, cx: &Ctx) -> anyhow::Result<()> {
        let users = self.panel.all_users().await?;
        let count = |st| users.iter().filter(|u| u.status == st).count();
        let text = format!(
            "👥 <b>Total Users</b>: <code>{}</code>\n✅ <b>Active Users</b>: <code>{}</code>\n\
             ❌ <b>Disabled Users</b>: <code>{}</code>\n🕰 <b>Expired Users</b>: <code>{}</code>\n\
             🪫 <b>Limited Users</b>: <code>{}</code>\n🔌 <b>OnHold Users</b>: <code>{}</code>",
            users.len(),
            count(Status::Active),
            count(Status::Disabled),
            count(Status::Expired),
            count(Status::Limited),
            count(Status::OnHold),
        );
        self.show(cx, &text, Some(&keyboards::edit_all_menu()))
            .await
    }

    pub(super) async fn inbound_menu(
        &self,
        cx: &Ctx,
        s: &mut Session,
        add: bool,
    ) -> anyhow::Result<()> {
        s.tags = self
            .panel
            .inbounds()
            .await?
            .into_values()
            .flatten()
            .collect();
        s.tags_add = add;
        let mut kb = Keyboard(
            s.tags
                .iter()
                .enumerate()
                .map(|(i, t)| vec![(t.clone(), format!("inb:{i}"))])
                .collect(),
        );
        kb = kb.row([("🔙 Back", "cancel".into())]);
        let text = format!(
            "Select inbound to <b>{}</b> from all users",
            if add { "Add" } else { "Remove" }
        );
        self.show(cx, &text, Some(&kb)).await
    }

    async fn templates_or_alert(&self, cx: &Ctx) -> anyhow::Result<Vec<Template>> {
        let t = self.panel.templates().await?;
        if t.is_empty() {
            self.alert(cx, "You don't have any User Templates!").await?;
        }
        Ok(t)
    }

    pub(super) async fn charge_menu(&self, cx: &Ctx, name: &str) -> anyhow::Result<()> {
        let templates = self.templates_or_alert(cx).await?;
        if templates.is_empty() {
            return Ok(());
        }
        let Some(u) = self.find(cx, name).await? else {
            return Ok(());
        };
        let mut kb = Keyboard(
            templates
                .chunks(2)
                .map(|c| {
                    c.iter()
                        .map(|t| (t.name.clone(), format!("chg:{}:{}", t.id, u.username)))
                        .collect()
                })
                .collect(),
        );
        kb = kb.row([("🔙 Back", format!("user:{}", u.username))]);
        let text = format!(
            "{}\n\n🔢 Select <b>User Template</b> to charge:",
            format::user_info(&u, now())
        );
        self.show(cx, &text, Some(&kb)).await
    }

    async fn template(&self, cx: &Ctx, id: i64) -> anyhow::Result<Option<Template>> {
        let t = self
            .panel
            .templates()
            .await?
            .into_iter()
            .find(|t| t.id == id);
        if t.is_none() {
            self.alert(cx, "Template not found!").await?;
        }
        Ok(t)
    }

    /// Ask "add or reset", or only confirm a reset when there is nothing to keep.
    pub(super) async fn charge_preview(
        &self,
        cx: &Ctx,
        s: &mut Session,
        id: i64,
        name: &str,
    ) -> anyhow::Result<()> {
        let Some(t) = self.template(cx, id).await? else {
            return Ok(());
        };
        let Some(u) = self.find(cx, name).await? else {
            return Ok(());
        };
        let t_now = now();
        let has_limit = u.data_limit.is_some();
        let has_expiry = u.expire.is_some();
        let used_up = u.data_limit.is_some_and(|l| u.used_traffic > l);
        let expired = u.expire.is_some_and(|e| t_now > e);
        if has_limit == has_expiry && (!has_limit || used_up || expired) {
            let q = format!(
                "⚠️ Are you sure? This will reset <code>{}</code> to template <b>{}</b>.",
                esc(&u.username),
                esc(&t.name)
            );
            let action = Action::Charge {
                username: u.username.clone(),
                template: id,
                reset: true,
            };
            return self.ask(cx, s, &q, action).await;
        }
        let mut after = u.clone();
        let change = charge_change(&u, &t, false, t_now);
        after.status = Status::Active;
        after.used_traffic = 0;
        after.data_limit = change.data_limit.flatten();
        after.expire = change.expire.flatten();
        let text = format!(
            "‼️ <b>If add template <u>Data limit</u> and <u>Time</u> to the user, the user will be this</b>:\n\n{}\n\n\
             <b>Add template <u>Data limit</u> and <u>Time</u> to user or Reset to <u>Template default</u></b>⁉️",
            format::user_info(&after, t_now)
        );
        let (add, reset) = (rand::random::<u64>(), rand::random::<u64>());
        s.confirm.clear();
        for (nonce, reset) in [(add, false), (reset, true)] {
            s.confirm.insert(
                nonce,
                Action::Charge {
                    username: u.username.clone(),
                    template: id,
                    reset,
                },
            );
        }
        let kb = Keyboard::default()
            .row([
                ("🔰 Add to current", format!("ok:{add}")),
                ("♻️ Reset", format!("ok:{reset}")),
            ])
            .row([("Cancel", format!("user:{}", u.username))]);
        self.show(cx, &text, Some(&kb)).await
    }

    async fn charge(&self, cx: &Ctx, id: i64, name: &str, reset: bool) -> anyhow::Result<()> {
        let Some(t) = self.template(cx, id).await? else {
            return Ok(());
        };
        let Some(before) = self.find(cx, name).await? else {
            return Ok(());
        };
        // Computed from the usage before it is reset, so "add" keeps only what is left.
        let change = charge_change(&before, &t, reset, now());
        self.panel.reset_usage(name).await.map_err(|e| anyhow::anyhow!("Template charge paused at the reset step; no template changes applied. {e}"))?;
        let u = self.panel.modify_user(name, change).await?;
        self.show_user(cx, &u, None).await?;
        let body = format!(
            "<b>Template :</b> <code>{}</code>\n<b>Username :</b> <code>{}</code>\n{LINE}\n<u><b>Last status</b></u>\n\
             <b>├Traffic Limit :</b> <code>{}</code>\n<b>├Expire Date :</b> <code>{}</code>\n{LINE}\n\
             <u><b>New status</b></u>\n<b>├Traffic Limit :</b> <code>{}</code>\n<b>├Expire Date :</b> <code>{}</code>",
            esc(&t.name),
            esc(name),
            limit(before.data_limit),
            format::datetime(before.expire),
            limit(u.data_limit),
            format::datetime(u.expire),
        );
        let title = format!(
            "🔋 <b>#Charged #{} #From_Bot</b>",
            if reset { "Reset" } else { "Add" }
        );
        self.log(cx, &title, &body).await;
        Ok(())
    }

    pub(super) async fn execute(
        &self,
        cx: &Ctx,
        s: &mut Session,
        action: Action,
    ) -> anyhow::Result<()> {
        let name_body = |n: &str| format!("<b>Username</b> : <code>{}</code>", esc(n));
        match action {
            Action::Restart => {
                self.show(cx, "🔄 Restarting XRay core...", None).await?;
                self.panel.restart_core().await?;
                self.show(
                    cx,
                    "✅ XRay core restarted successfully.",
                    Some(&keyboards::main_menu()),
                )
                .await
            }
            Action::Delete(name) => {
                self.panel.delete_user(&name).await?;
                self.show(cx, "✅ User deleted.", Some(&keyboards::main_menu()))
                    .await?;
                self.log(cx, "🗑 <b>#Deleted #From_Bot</b>", &name_body(&name))
                    .await;
                Ok(())
            }
            Action::Suspend(name) => {
                self.set_status(cx, &name, Status::Disabled, "❌ <b>#Disabled #From_Bot</b>")
                    .await
            }
            Action::Activate(name) => {
                self.set_status(cx, &name, Status::Active, "✅ <b>#Activated #From_Bot</b>")
                    .await
            }
            Action::ResetUsage(name) => {
                let u = self.panel.reset_usage(&name).await?;
                self.show_user(cx, &u, None).await?;
                self.log(cx, "🔁 <b>#Reset_usage #From_Bot</b>", &name_body(&name))
                    .await;
                Ok(())
            }
            Action::Revoke(name) => {
                let u = self.panel.revoke_subscription(&name).await?;
                self.show_user(cx, &u, None).await?;
                self.log(cx, "🚫 <b>#Revoke_sub #From_Bot</b>", &name_body(&name))
                    .await;
                Ok(())
            }
            Action::DeleteByStatus(status) => self.delete_by_status(cx, status).await,
            Action::AddData(delta) => self.add_data(cx, delta).await,
            Action::AddTime(days) => self.add_time(cx, days).await,
            Action::Inbound { tag, add } => self.change_inbound(cx, &tag, add).await,
            Action::Charge {
                username,
                template,
                reset,
            } => self.charge(cx, template, &username, reset).await,
            Action::SaveDraft => self.save_draft(cx, s).await,
        }
    }

    async fn set_status(
        &self,
        cx: &Ctx,
        name: &str,
        status: Status,
        title: &str,
    ) -> anyhow::Result<()> {
        let change = UserChange {
            status: Some(status),
            ..Default::default()
        };
        let u = self.panel.modify_user(name, change).await?;
        self.show_user(cx, &u, None).await?;
        self.log(
            cx,
            title,
            &format!("<b>Username</b> : <code>{}</code>", esc(name)),
        )
        .await;
        Ok(())
    }

    /// The list of affected users goes to the logger channel, or to the admin.
    async fn send_list(
        &self,
        cx: &Ctx,
        file: &str,
        users: &[User],
        caption: &str,
    ) -> anyhow::Result<()> {
        let mut out = String::from("USERNAME\tEXPIRY\tUSAGE/LIMIT\tSTATUS\n");
        for u in users {
            out.push_str(&format!(
                "{}\t{}\t{}/{}\t{}\n",
                u.username,
                format::datetime(u.expire),
                size(u.used_traffic),
                limit(u.data_limit),
                u.status.as_str()
            ));
        }
        let to = self.cfg.logger_channel.unwrap_or(cx.chat);
        self.api
            .send_document(to, file, out.as_bytes(), &format!("{caption}\n{}", cx.by()))
            .await
    }

    async fn delete_by_status(&self, cx: &Ctx, status: Status) -> anyhow::Result<()> {
        self.show(cx, "⏳ <b>In Progress...</b>", None).await?;
        let users: Vec<User> = self
            .panel
            .all_users()
            .await?
            .into_iter()
            .filter(|u| u.status == status)
            .collect();
        let total = users.len();
        let mut done = Vec::new();
        for u in users {
            match self.panel.delete_user(&u.username).await {
                Ok(()) => done.push(u),
                Err(e) => tracing::warn!("delete {} failed: {e:#}", u.username),
            }
        }
        let word = if status == Status::Expired {
            "Expired"
        } else {
            "Limited"
        };
        let text = format!(
            "✅ <code>{}</code>/<code>{total}</code> <b>{word} Users Deleted</b>",
            done.len()
        );
        self.show(cx, &text, Some(&keyboards::main_menu())).await?;
        if !done.is_empty() {
            let caption = format!(
                "🗑 <b>#Delete #{word} #From_Bot</b>\n<b>Count:</b> <code>{}</code>",
                done.len()
            );
            self.send_list(cx, "deleted_users.txt", &done, &caption)
                .await?;
        }
        Ok(())
    }

    async fn add_data(&self, cx: &Ctx, delta: i64) -> anyhow::Result<()> {
        self.show(cx, "⏳ <b>In Progress...</b>", None).await?;
        let users = self.panel.all_users().await?;
        let total = users.len();
        let (mut done, mut skipped) = (Vec::new(), 0);
        for u in users {
            let Some(old) = u.data_limit else { continue };
            if matches!(u.status, Status::Limited | Status::Expired) {
                continue;
            }
            // A limit of zero means unlimited, so never go that low.
            let new = old.saturating_add(delta);
            if new <= 0 {
                skipped += 1;
                continue;
            }
            let change = UserChange {
                data_limit: Some(Some(new)),
                ..Default::default()
            };
            match self.panel.modify_user(&u.username, change).await {
                Ok(u) => done.push(u),
                Err(e) => {
                    skipped += 1;
                    tracing::warn!("data change for {} failed: {e:#}", u.username)
                }
            }
        }
        let amount = format!("{}{}", if delta > 0 { "+" } else { "" }, size(delta));
        let mut text = format!(
            "✅ <b>{}/{total} Users</b> Data Limit according to <code>{amount}</code>",
            done.len()
        );
        if skipped > 0 {
            text.push_str(&format!(
                "\n⚠️ Not changed (would drop to zero, or failed): <code>{skipped}</code>"
            ));
        }
        self.show(cx, &text, Some(&keyboards::main_menu())).await?;
        let caption = format!(
            "📶 <b>#Traffic_Change #From_Bot</b>\n<b>According to:</b> <code>{amount}</code> ({:.2} GB)\n<b>Count:</b> <code>{}</code>",
            delta as f64 / GB as f64,
            done.len()
        );
        self.send_list(cx, "new_data_limit_users.txt", &done, &caption)
            .await
    }

    async fn add_time(&self, cx: &Ctx, days: i64) -> anyhow::Result<()> {
        self.show(cx, "⏳ <b>In Progress...</b>", None).await?;
        let users = self.panel.all_users().await?;
        let total = users.len();
        let mut done = Vec::new();
        for u in users {
            let Some(old) = u.expire else { continue };
            if matches!(u.status, Status::Limited | Status::Expired) {
                continue;
            }
            let new = old.saturating_add(days * 86_400).max(1);
            let change = UserChange {
                expire: Some(Some(new)),
                ..Default::default()
            };
            match self.panel.modify_user(&u.username, change).await {
                Ok(u) => done.push(u),
                Err(e) => tracing::warn!("expiry change for {} failed: {e:#}", u.username),
            }
        }
        let text = format!(
            "✅ <b>{}/{total} Users</b> Expiry Changes according to {days} Days",
            done.len()
        );
        self.show(cx, &text, Some(&keyboards::main_menu())).await?;
        let caption = format!(
            "📅 <b>#Expiry_Change #From_Bot</b>\n<b>According to:</b> <code>{days} Days</code>\n<b>Count:</b> <code>{}</code>",
            done.len()
        );
        self.send_list(cx, "new_expiry_users.txt", &done, &caption)
            .await
    }

    async fn change_inbound(&self, cx: &Ctx, tag: &str, add: bool) -> anyhow::Result<()> {
        self.show(cx, "⏳ <b>In Progress...</b>", None).await?;
        let all = self.panel.inbounds().await?;
        let protocol = all
            .iter()
            .find(|(_, tags)| tags.iter().any(|t| t == tag))
            .map(|(p, _)| p.clone())
            .ok_or_else(|| anyhow::anyhow!("inbound no longer exists"))?;
        let (mut changed, mut failed) = (0, 0);
        for u in self.panel.all_users().await? {
            let has = u.inbounds.values().flatten().any(|t| t == tag);
            if has == add {
                continue;
            }
            let mut inbounds = u.inbounds.clone();
            let list = inbounds.entry(protocol.clone()).or_default();
            if add {
                list.push(tag.to_string());
            } else {
                list.retain(|t| t != tag);
            }
            inbounds.retain(|_, l| !l.is_empty());
            // Never leave a user with no inbound at all.
            if inbounds.is_empty() {
                failed += 1;
                continue;
            }
            let change = UserChange {
                inbounds: Some(inbounds),
                vless_flow: self.cfg.default_vless_flow.clone(),
                ..Default::default()
            };
            match self.panel.modify_user(&u.username, change).await {
                Ok(_) => changed += 1,
                Err(e) => {
                    failed += 1;
                    tracing::warn!("inbound change for {} failed: {e:#}", u.username)
                }
            }
        }
        let word = if add { "Add" } else { "Remove" };
        let mut text = format!(
            "✅ <b>{word}</b> <code>{}</code>: <code>{changed}</code> users changed",
            esc(tag)
        );
        if failed > 0 {
            text.push_str(&format!("\nUnsuccessful: <code>{failed}</code>"));
        }
        self.show(cx, &text, Some(&keyboards::main_menu())).await?;
        let body = format!(
            "<b>Inbound:</b> <code>{}</code>\n<b>Count:</b> <code>{changed}</code>",
            esc(tag)
        );
        self.log(
            cx,
            &format!("✏️ <b>#Modified #Inbound_{word} #From_Bot</b>"),
            &body,
        )
        .await;
        Ok(())
    }
}

/// What charging a user with a template changes.
fn charge_change(u: &User, t: &Template, reset: bool, now: i64) -> UserChange {
    let today = format::end_of_today(now);
    let data_limit = match t.data_limit {
        Some(add) if !reset => Some(
            u.data_limit
                .map_or(add, |l| (l - u.used_traffic).max(0) + add),
        ),
        other => other,
    };
    // "Add" extends a running expiry; an expired or missing one starts today.
    let expire = t.expire_duration.map(|d| {
        let base = if reset {
            today
        } else {
            u.expire.unwrap_or(today)
        };
        base + d
    });
    UserChange {
        status: Some(Status::Active),
        data_limit: Some(data_limit),
        expire: Some(expire),
        ..Default::default()
    }
}

fn qr_png(data: &str) -> anyhow::Result<Vec<u8>> {
    let code = qrcode::QrCode::new(data.as_bytes())?;
    let (width, scale, border) = (code.width(), 6usize, 6usize);
    let side = (width + 2 * border) * scale;
    let colors = code.to_colors();
    let mut pixels = vec![255u8; side * side];
    for (i, c) in colors.iter().enumerate() {
        if *c == qrcode::Color::Dark {
            let (x, y) = ((i % width + border) * scale, (i / width + border) * scale);
            for row in y..y + scale {
                pixels[row * side + x..row * side + x + scale].fill(0);
            }
        }
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, side as u32, side as u32);
    enc.set_color(png::ColorType::Grayscale);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&pixels)?;
    Ok(out)
}
