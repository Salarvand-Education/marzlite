mod common;
use common::*;
use marzlite_tg::format::GB;
use marzlite_tg::*;
use serde_json::{json, Value};
use std::sync::Arc;

struct T {
    tg: MockTelegram,
    panel: Arc<MockPanel>,
    bot: Bot,
}

async fn setup(users: Vec<User>) -> T {
    let tg = MockTelegram::start().await;
    let panel = MockPanel::with(users);
    let bot = Bot::new(tg.config(true), panel.clone()).unwrap();
    T { tg, panel, bot }
}

fn message(from: i64, text: &str) -> Value {
    json!({"update_id": 1, "message": {"message_id": 50, "chat": {"id": from}, "from": {"id": from, "first_name": "A<b>"}, "text": text}})
}
fn press(from: i64, data: &str) -> Value {
    json!({"update_id": 1, "callback_query": {"id": "cb", "data": data, "from": {"id": from, "first_name": "A"},
           "message": {"message_id": 7, "chat": {"id": from}}}})
}

impl T {
    async fn say(&self, text: &str) -> Vec<Call> {
        self.bot.handle_update(&message(ADMIN, text)).await;
        self.tg.take()
    }
    async fn tap(&self, data: &str) -> Vec<Call> {
        self.bot.handle_update(&press(ADMIN, data)).await;
        self.tg.take()
    }
}

/// `callback_data` of the first button whose label contains `label`, latest message first.
fn button(calls: &[Call], label: &str) -> String {
    for c in calls.iter().rev() {
        let kb = &c.body["reply_markup"]["inline_keyboard"];
        for b in kb
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|r| r.as_array().unwrap())
        {
            if b["text"].as_str().unwrap().contains(label) {
                return b["callback_data"].as_str().unwrap().to_string();
            }
        }
    }
    panic!("no button {label} in {calls:#?}");
}

fn saw(calls: &[Call], needle: &str) -> bool {
    calls.iter().any(|c| c.text().contains(needle))
}

#[tokio::test]
async fn strangers_get_only_usage() {
    let t = setup(vec![user("alice")]).await;
    for u in [
        message(5, "/start"),
        message(5, "/user alice"),
        press(5, "delete:alice"),
        press(5, "ok:1"),
    ] {
        t.bot.handle_update(&u).await;
    }
    assert!(t.tg.take().is_empty());
    t.bot.handle_update(&message(5, "/usage alice")).await;
    let c = t.tg.take();
    assert!(
        saw(&c, "alice") && !saw(&c, "example.test"),
        "usage must not leak links: {c:?}"
    );
    assert!(t.panel.actions().is_empty());
}

#[tokio::test]
async fn start_search_and_list() {
    let t = setup((0..23).map(|i| user(&format!("u{i:02}"))).collect()).await;
    let c = t.say("/start@some_bot").await;
    assert!(saw(&c, "A&lt;b&gt;"), "names are escaped");
    assert_eq!(button(&c, "System Info"), "system");
    let c = t.tap("users:3").await;
    assert!(saw(&c, "Page 3/3"));
    assert_eq!(button(&c, "Previous"), "users:2");
    let c = t.say("/user u01 ghost").await;
    assert!(saw(&c, "u01") && saw(&c, "not found"));
    let c = t.tap("system").await;
    assert!(saw(&c, "Total Users</b>: <code>23"));
}

#[tokio::test]
async fn create_user_step_by_step() {
    let t = setup(vec![user("taken")]).await;
    t.tap("add").await;
    assert!(saw(&t.say("a!").await, "3 to 32"));
    assert!(saw(&t.say("taken").await, "already exists"));
    assert!(saw(&t.say("bob_1").await, "Data Limit"));
    assert!(saw(&t.say("abc").await, "must be a number"));
    let c = t.say("5").await;
    assert_eq!(button(&c, "active"), "status:active");
    t.tap("status:active").await;
    assert!(saw(&t.say("2000-01-01").await, "greater than today"));
    let c = t.say("30d").await;
    let done = button(&c, "Done");
    assert!(saw(&t.tap(&done).await, "No inbounds selected"));
    let c = t.tap("system").await; // wander off and the draft is still there
    drop(c);
    let c = t.tap("proto:1").await; // vless, all its inbounds
    let done = button(&c, "Done");
    let c = t.tap(&done).await;
    let new = t.panel.last_new.lock().unwrap().clone().unwrap();
    assert_eq!(new.username, "bob_1");
    assert_eq!(new.data_limit, Some(5 * GB));
    assert!(new.expire.is_some());
    assert_eq!(new.inbounds["vless"], ["REALITY", "WS"]);
    assert_eq!(new.vless_flow.as_deref(), Some("xtls-rprx-vision"));
    assert!(c
        .iter()
        .any(|c| c.chat() == CHANNEL && c.text().contains("#Created #From_Bot")));
    t.tap(&done).await;
    assert_eq!(t.panel.actions(), ["create bob_1"], "Done works once");
}

#[tokio::test]
async fn bulk_from_template_on_hold() {
    let t = setup(vec![]).await;
    t.panel.templates.lock().unwrap().push(Template {
        id: 3,
        name: "month".into(),
        data_limit: Some(10 * GB),
        expire_duration: Some(30 * 86_400),
        username_prefix: Some("vip_".into()),
        ..Default::default()
    });
    t.tap("tpl_bulk").await;
    t.tap("tpl:3").await;
    t.say("sam08").await;
    assert!(saw(&t.say("9999").await, "between 1 and 200"));
    t.say("3").await;
    let c = t.tap("status:onhold").await;
    t.tap(&button(&c, "Done")).await;
    assert_eq!(
        t.panel.actions(),
        ["create vip_sam08", "create vip_sam09", "create vip_sam10"]
    );
    let new = t.panel.last_new.lock().unwrap().clone().unwrap();
    assert_eq!(new.status, Status::OnHold);
    assert_eq!(new.on_hold_expire_duration, Some(30 * 86_400));
    assert_eq!(new.expire, None);
    assert_eq!(
        new.inbounds,
        inbounds(),
        "empty template inbounds means all"
    );
}

#[tokio::test]
async fn destructive_buttons_work_once_and_expire() {
    let t = setup(vec![user("alice"), user("bob")]).await;
    let c = t.tap("delete:alice").await;
    assert!(t.panel.actions().is_empty(), "asks first");
    let first = button(&c, "Yes");
    let second = button(&t.tap("delete:bob").await, "Yes");
    assert!(
        saw(&t.tap(&first).await, "expired"),
        "a newer question voids the old one"
    );
    t.tap(&second).await;
    t.tap(&second).await;
    assert_eq!(t.panel.actions(), ["delete bob"]);
}

#[tokio::test]
async fn single_user_actions() {
    let t = setup(vec![user("alice")]).await;
    for cmd in ["suspend", "activate", "reset", "revoke"] {
        let c = t.tap(&format!("{cmd}:alice")).await;
        t.tap(&button(&c, "Yes")).await;
    }
    assert_eq!(
        t.panel.actions(),
        [
            "modify alice",
            "modify alice",
            "reset alice",
            "revoke alice"
        ]
    );
    assert_eq!(t.panel.get("alice").unwrap().status, Status::Active);
    let c = t.tap("restart").await;
    t.tap(&button(&c, "Yes")).await;
    assert_eq!(t.panel.actions().last().unwrap(), "restart");
}

#[tokio::test]
async fn edit_changes_only_what_was_edited_and_note_saves() {
    let mut u = user("alice");
    u.data_limit = Some(GB);
    u.expire = Some(4_000_000_000);
    let t = setup(vec![u]).await;
    t.tap("edit:alice").await;
    t.tap("ed:data").await;
    let c = t.say("2.5").await;
    t.tap(&button(&c, "Done")).await;
    let change = t.panel.last_change.lock().unwrap().clone().unwrap();
    assert_eq!(change.data_limit, Some(Some(GB * 5 / 2)));
    assert!(change.expire.is_none() && change.inbounds.is_none() && change.status.is_none());

    t.tap("note:alice").await;
    let c = t.say("paid <cash>").await;
    assert_eq!(
        t.panel.get("alice").unwrap().note.as_deref(),
        Some("paid <cash>")
    );
    assert!(saw(&c, "paid &lt;cash&gt;"));

    // A pressed button abandons the prompt: later text is not taken as input.
    t.tap("note:alice").await;
    t.tap("users:1").await;
    t.say("oops").await;
    assert_eq!(
        t.panel.get("alice").unwrap().note.as_deref(),
        Some("paid <cash>")
    );
}

#[tokio::test]
async fn charge_adds_leftover_or_resets() {
    let mut u = user("alice");
    u.data_limit = Some(10 * GB);
    u.used_traffic = 4 * GB;
    u.expire = Some(4_000_000_000);
    let t = setup(vec![u]).await;
    t.panel.templates.lock().unwrap().push(Template {
        id: 1,
        name: "m".into(),
        data_limit: Some(20 * GB),
        expire_duration: Some(100),
        ..Default::default()
    });
    let c = t.tap("chg:1:alice").await;
    t.tap(&button(&c, "Add to current")).await;
    let a = t.panel.get("alice").unwrap();
    assert_eq!(
        (a.data_limit, a.expire, a.used_traffic),
        (Some(26 * GB), Some(4_000_000_100), 0)
    );
    let c = t.tap("chg:1:alice").await;
    t.tap(&button(&c, "Reset")).await;
    assert_eq!(t.panel.get("alice").unwrap().data_limit, Some(20 * GB));
}

#[tokio::test]
async fn bulk_actions() {
    let mut big = user("big");
    big.data_limit = Some(10 * GB);
    big.expire = Some(4_000_000_000);
    let mut small = user("small");
    small.data_limit = Some(GB);
    let mut old = user("old");
    old.status = Status::Expired;
    old.data_limit = Some(10 * GB);
    let t = setup(vec![big, small, old, user("free")]).await;

    t.tap("all_data").await;
    let c = t.say("-2").await;
    let c = t.tap(&button(&c, "Yes")).await;
    assert_eq!(t.panel.get("big").unwrap().data_limit, Some(8 * GB));
    assert_eq!(
        t.panel.get("small").unwrap().data_limit,
        Some(GB),
        "never drops to zero (= unlimited)"
    );
    assert_eq!(t.panel.get("free").unwrap().data_limit, None);
    let list = c.iter().find(|c| c.method == "sendDocument").unwrap();
    assert_eq!(list.chat(), CHANNEL);

    t.tap("all_time").await;
    let c = t.say("1").await;
    t.tap(&button(&c, "Yes")).await;
    assert_eq!(t.panel.get("big").unwrap().expire, Some(4_000_086_400));

    let c = t.tap("in_add").await;
    let c = t.tap(&button(&c, "REALITY")).await;
    t.tap(&button(&c, "Yes")).await;
    assert_eq!(
        t.panel.get("big").unwrap().inbounds["vless"],
        ["WS", "REALITY"]
    );
    let c = t.tap("in_rm").await;
    let c = t.tap(&button(&c, "WS")).await;
    t.tap(&button(&c, "Yes")).await;
    assert_eq!(t.panel.get("big").unwrap().inbounds["vless"], ["REALITY"]);

    let c = t.tap("del_expired").await;
    t.tap(&button(&c, "Yes")).await;
    assert!(t.panel.get("old").is_none() && t.panel.get("big").is_some());
}

#[tokio::test]
async fn links_and_qr_codes() {
    let t = setup(vec![user("alice")]).await;
    assert!(saw(&t.tap("links:alice").await, "vless://"));
    let c = t.tap("qr_sub:alice").await;
    let photo = c.iter().find(|c| c.method == "sendPhoto").unwrap();
    assert!(photo.file.as_ref().unwrap().1.starts_with(b"\x89PNG"));
    let c = t.tap("qr_cfg:alice").await;
    assert_eq!(c.iter().filter(|c| c.method == "sendPhoto").count(), 1);
}

#[tokio::test]
async fn reports_route_and_never_carry_passwords() {
    let tg = MockTelegram::start().await;
    let mut u = user("alice");
    u.admin = Some("boss".into());
    u.admin_telegram_id = Some(2222);
    let by = Actor("boss".into());

    let n = Notifier::new(tg.config(false)).unwrap();
    n.user_created(&u, &by, false, "no_reset").await;
    let c = tg.take();
    assert_eq!(c.iter().map(Call::chat).collect::<Vec<_>>(), [ADMIN, 2222]);
    assert_eq!(button(&c[..1], "Disable"), "suspend:alice");

    let mut cfg = tg.config(true);
    cfg.notify.user_deleted = false;
    let n = Notifier::new(cfg).unwrap();
    n.user_deleted(&u, &by).await;
    assert!(tg.take().is_empty());
    n.login("root<", "203.0.113.9", false).await;
    let c = tg.take();
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].chat(), CHANNEL);
    assert!(c[0].text().contains("root&lt;") && !c[0].text().contains("Password"));
}

#[tokio::test]
async fn polling_advances_offset_and_flood_wait_is_retried() {
    let t = setup(vec![]).await;
    t.tg.state
        .lock()
        .unwrap()
        .updates
        .push_back(message(ADMIN, "/start"));
    t.tg.state.lock().unwrap().replies.push_back((
        "sendMessage".into(),
        json!({"ok": false, "error_code": 429, "description": "Too Many Requests", "parameters": {"retry_after": 1}}),
    ));
    let _ = tokio::time::timeout(std::time::Duration::from_millis(1600), t.bot.run()).await;
    let c = t.tg.take();
    assert_eq!(c[0].method, "deleteWebhook");
    assert_eq!(c.iter().filter(|c| c.method == "sendMessage").count(), 2);
    assert!(c
        .iter()
        .any(|c| c.method == "getUpdates" && c.body["offset"] == 2));
}
