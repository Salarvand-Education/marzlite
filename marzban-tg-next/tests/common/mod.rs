//! A fake Telegram Bot API and an in-memory panel.
#![allow(dead_code)]
use async_trait::async_trait;
use axum::body::Bytes;
use axum::extract::{FromRequest, Multipart, Path, Request, State};
use axum::routing::post;
use axum::{Json, Router};
use marzlite_tg::config::{parse_env, Token};
use marzlite_tg::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

pub const TOKEN: &str = "123:TEST-SECRET";
pub const ADMIN: i64 = 1000;
pub const CHANNEL: i64 = -100500;

#[derive(Clone, Debug)]
pub struct Call {
    pub method: String,
    /// JSON body, or the multipart text fields.
    pub body: Value,
    pub file: Option<(String, Vec<u8>)>,
}

impl Call {
    pub fn text(&self) -> &str {
        self.body["text"]
            .as_str()
            .or_else(|| self.body["caption"].as_str())
            .unwrap_or("")
    }
    pub fn chat(&self) -> i64 {
        let c = &self.body["chat_id"];
        c.as_i64().or_else(|| c.as_str()?.parse().ok()).unwrap_or(0)
    }
}

#[derive(Default)]
pub struct MockState {
    pub calls: Vec<Call>,
    pub updates: VecDeque<Value>,
    /// Raw replies to use instead of success, per method.
    pub replies: VecDeque<(String, Value)>,
    next_id: i64,
}

#[derive(Clone)]
pub struct MockTelegram {
    pub url: String,
    pub state: Arc<Mutex<MockState>>,
}

async fn handle(
    State(state): State<Arc<Mutex<MockState>>>,
    Path((bot, method)): Path<(String, String)>,
    req: Request,
) -> Json<Value> {
    if bot != format!("bot{TOKEN}") {
        return Json(json!({"ok": false, "error_code": 401, "description": "Unauthorized"}));
    }
    let multipart = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/"));
    let mut body = json!({});
    let mut file = None;
    if multipart {
        let mut mp = Multipart::from_request(req, &()).await.unwrap();
        while let Some(field) = mp.next_field().await.unwrap() {
            let name = field.name().unwrap().to_string();
            match field.file_name().map(String::from) {
                Some(f) => file = Some((f, field.bytes().await.unwrap().to_vec())),
                None => body[name] = json!(field.text().await.unwrap()),
            }
        }
    } else {
        let bytes = Bytes::from_request(req, &()).await.unwrap();
        body = serde_json::from_slice(&bytes).unwrap_or(json!({}));
    }
    let mut s = state.lock().unwrap();
    s.calls.push(Call {
        method: method.clone(),
        body,
        file,
    });
    if let Some(i) = s.replies.iter().position(|r| r.0 == method) {
        return Json(s.replies.remove(i).unwrap().1);
    }
    if method == "getUpdates" {
        let u: Vec<Value> = s.updates.drain(..).collect();
        return Json(json!({"ok": true, "result": u}));
    }
    s.next_id += 1;
    Json(json!({"ok": true, "result": {"message_id": s.next_id}}))
}

impl MockTelegram {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(MockState::default()));
        let app = Router::new()
            .route("/{bot}/{method}", post(handle))
            .layer(axum::extract::DefaultBodyLimit::disable())
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        MockTelegram { url, state }
    }
    /// Calls since the last `take`.
    pub fn take(&self) -> Vec<Call> {
        std::mem::take(&mut self.state.lock().unwrap().calls)
    }
    pub fn config(&self, channel: bool) -> TelegramConfig {
        let mut env = format!("TELEGRAM_API_TOKEN = \"{TOKEN}\"\nTELEGRAM_ADMIN_ID={ADMIN}\nTELEGRAM_DEFAULT_VLESS_FLOW=xtls-rprx-vision\n");
        if channel {
            env.push_str(&format!("TELEGRAM_LOGGER_CHANNEL_ID={CHANNEL}\n"));
        }
        let mut cfg = TelegramConfig::from_env(&parse_env(&env)).unwrap().unwrap();
        cfg.api_base = self.url.clone();
        cfg
    }
    pub fn backup_config(&self) -> BackupConfig {
        BackupConfig {
            token: Token::new(TOKEN),
            chat_id: ADMIN,
            schedule: "0 * * * *".parse().unwrap(),
            proxy_url: None,
            api_base: self.url.clone(),
        }
    }
}

#[derive(Default)]
pub struct MockPanel {
    pub users: Mutex<Vec<User>>,
    pub templates: Mutex<Vec<Template>>,
    /// Every mutating call, in order.
    pub log: Mutex<Vec<String>>,
    pub last_new: Mutex<Option<NewUser>>,
    pub last_change: Mutex<Option<UserChange>>,
}

pub fn inbounds() -> Inbounds {
    BTreeMap::from([
        ("shadowsocks".to_string(), vec!["SS".to_string()]),
        (
            "vless".to_string(),
            vec!["REALITY".to_string(), "WS".to_string()],
        ),
    ])
}

pub fn user(name: &str) -> User {
    User {
        username: name.into(),
        inbounds: BTreeMap::from([("vless".to_string(), vec!["WS".to_string()])]),
        subscription_url: format!("https://example.test/sub/{name}"),
        links: vec![format!("vless://id@example.test:443?type=ws#{name}")],
        ..Default::default()
    }
}

impl MockPanel {
    pub fn with(users: Vec<User>) -> Arc<Self> {
        Arc::new(MockPanel {
            users: Mutex::new(users),
            ..Default::default()
        })
    }
    pub fn get(&self, name: &str) -> Option<User> {
        self.users
            .lock()
            .unwrap()
            .iter()
            .find(|u| u.username == name)
            .cloned()
    }
    fn update(&self, name: &str, f: impl FnOnce(&mut User)) -> anyhow::Result<User> {
        let mut users = self.users.lock().unwrap();
        let u = users
            .iter_mut()
            .find(|u| u.username == name)
            .ok_or_else(|| anyhow::anyhow!("not found"))?;
        f(u);
        Ok(u.clone())
    }
    fn note(&self, s: String) {
        self.log.lock().unwrap().push(s);
    }
    pub fn actions(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

#[async_trait]
impl Panel for MockPanel {
    async fn system_info(&self) -> anyhow::Result<SystemInfo> {
        Ok(SystemInfo {
            cpu_cores: 2,
            ..Default::default()
        })
    }
    async fn inbounds(&self) -> anyhow::Result<Inbounds> {
        Ok(inbounds())
    }
    async fn users_page(&self, offset: usize, limit: usize) -> anyhow::Result<(Vec<User>, usize)> {
        let u = self.users.lock().unwrap();
        Ok((
            u.iter().skip(offset).take(limit).cloned().collect(),
            u.len(),
        ))
    }
    async fn all_users(&self) -> anyhow::Result<Vec<User>> {
        Ok(self.users.lock().unwrap().clone())
    }
    async fn user(&self, username: &str) -> anyhow::Result<Option<User>> {
        Ok(self.get(username))
    }
    async fn create_user(&self, new: NewUser) -> anyhow::Result<User> {
        anyhow::ensure!(self.get(&new.username).is_none(), "exists");
        let mut u = user(&new.username);
        u.status = new.status;
        u.data_limit = new.data_limit;
        u.expire = new.expire;
        u.on_hold_expire_duration = new.on_hold_expire_duration;
        u.inbounds = new.inbounds.clone();
        self.note(format!("create {}", new.username));
        *self.last_new.lock().unwrap() = Some(new);
        self.users.lock().unwrap().push(u.clone());
        Ok(u)
    }
    async fn modify_user(&self, username: &str, c: UserChange) -> anyhow::Result<User> {
        self.note(format!("modify {username}"));
        *self.last_change.lock().unwrap() = Some(c.clone());
        self.update(username, |u| {
            if let Some(v) = c.status {
                u.status = v;
            }
            if let Some(v) = c.data_limit {
                u.data_limit = v;
            }
            if let Some(v) = c.expire {
                u.expire = v;
            }
            if let Some(v) = c.note {
                u.note = Some(v);
            }
            if let Some(v) = c.inbounds {
                u.inbounds = v;
            }
        })
    }
    async fn delete_user(&self, username: &str) -> anyhow::Result<()> {
        self.note(format!("delete {username}"));
        self.users
            .lock()
            .unwrap()
            .retain(|u| u.username != username);
        Ok(())
    }
    async fn reset_usage(&self, username: &str) -> anyhow::Result<User> {
        self.note(format!("reset {username}"));
        self.update(username, |u| u.used_traffic = 0)
    }
    async fn revoke_subscription(&self, username: &str) -> anyhow::Result<User> {
        self.note(format!("revoke {username}"));
        self.update(username, |_| ())
    }
    async fn templates(&self) -> anyhow::Result<Vec<Template>> {
        Ok(self.templates.lock().unwrap().clone())
    }
    async fn restart_core(&self) -> anyhow::Result<()> {
        self.note("restart".into());
        Ok(())
    }
}
