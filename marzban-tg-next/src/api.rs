//! A small Telegram Bot API client. The token is part of every URL, so URLs
//! are stripped from all errors.
use crate::config::Token;
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};
use std::time::Duration;

pub const DEFAULT_BASE: &str = "https://api.telegram.org";

#[derive(Debug)]
pub struct ApiError {
    pub code: i64,
    pub description: String,
}
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "telegram error {}: {}", self.code, self.description)
    }
}
impl std::error::Error for ApiError {}

#[derive(Clone)]
pub struct BotApi {
    http: reqwest::Client,
    base: String,
    token: Token,
}

enum Body<'a> {
    Json(&'a Value),
    File {
        fields: &'a [(&'a str, String)],
        field: &'static str,
        name: &'a str,
        data: &'a [u8],
    },
}

/// An inline keyboard: rows of `(label, callback_data)`; data starting with
/// `http` becomes a URL button.
#[derive(Clone, Debug, Default)]
pub struct Keyboard(pub Vec<Vec<(String, String)>>);

impl Keyboard {
    pub fn row<const N: usize>(mut self, buttons: [(&str, String); N]) -> Self {
        self.0.push(
            buttons
                .into_iter()
                .map(|(t, d)| (t.to_string(), d))
                .collect(),
        );
        self
    }
    pub fn to_json(&self) -> Value {
        let rows: Vec<Vec<Value>> = self
            .0
            .iter()
            .map(|r| {
                r.iter()
                    .map(|(t, d)| {
                        if d.starts_with("http://") || d.starts_with("https://") {
                            json!({"text": t, "url": d})
                        } else {
                            json!({"text": t, "callback_data": d})
                        }
                    })
                    .collect()
            })
            .collect();
        json!({ "inline_keyboard": rows })
    }
}

impl BotApi {
    pub fn new(base: &str, token: Token, proxy: Option<&str>) -> anyhow::Result<Self> {
        let mut b = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120));
        if let Some(p) = proxy {
            b = b.proxy(
                reqwest::Proxy::all(p)
                    .map_err(|_| anyhow::anyhow!("invalid TELEGRAM_PROXY_URL"))?,
            );
        }
        Ok(BotApi {
            http: b.build()?,
            base: base.trim_end_matches('/').to_string(),
            token,
        })
    }

    async fn call(&self, method: &str, body: Body<'_>) -> anyhow::Result<Value> {
        let url = format!("{}/bot{}/{}", self.base, self.token.0, method);
        for attempt in 0.. {
            let req = match &body {
                Body::Json(v) => self.http.post(&url).json(v),
                Body::File {
                    fields,
                    field,
                    name,
                    data,
                } => {
                    let mut form = Form::new();
                    for (k, v) in fields.iter() {
                        form = form.text(k.to_string(), v.clone());
                    }
                    form = form.part(
                        *field,
                        Part::bytes(data.to_vec()).file_name(name.to_string()),
                    );
                    self.http.post(&url).multipart(form)
                }
            };
            let res: Value = req
                .send()
                .await
                .map_err(reqwest::Error::without_url)?
                .json()
                .await
                .map_err(reqwest::Error::without_url)?;
            if res["ok"].as_bool() == Some(true) {
                return Ok(res["result"].clone());
            }
            // Flood control: wait as told, a few times.
            if let Some(wait) = res["parameters"]["retry_after"].as_u64() {
                if attempt < 3 && wait <= 60 {
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    continue;
                }
            }
            return Err(ApiError {
                code: res["error_code"].as_i64().unwrap_or(0),
                description: res["description"].as_str().unwrap_or("unknown").to_string(),
            }
            .into());
        }
        unreachable!()
    }

    async fn json(&self, method: &str, v: Value) -> anyhow::Result<Value> {
        self.call(method, Body::Json(&v)).await
    }

    pub async fn get_updates(&self, offset: i64, timeout: u64) -> anyhow::Result<Vec<Value>> {
        let r = self
            .json(
                "getUpdates",
                json!({"offset": offset, "timeout": timeout, "allowed_updates": ["message", "callback_query"]}),
            )
            .await?;
        Ok(r.as_array().cloned().unwrap_or_default())
    }

    /// Drop updates queued while the bot was down.
    pub async fn drop_pending(&self) -> anyhow::Result<()> {
        self.json("deleteWebhook", json!({"drop_pending_updates": true}))
            .await
            .map(drop)
    }

    /// Send HTML text; returns the message id.
    pub async fn send(&self, chat: i64, text: &str, kb: Option<&Keyboard>) -> anyhow::Result<i64> {
        let mut v = json!({"chat_id": chat, "text": text, "parse_mode": "HTML"});
        if let Some(k) = kb {
            v["reply_markup"] = k.to_json();
        }
        Ok(self.json("sendMessage", v).await?["message_id"]
            .as_i64()
            .unwrap_or(0))
    }

    pub async fn edit(
        &self,
        chat: i64,
        message: i64,
        text: &str,
        kb: Option<&Keyboard>,
    ) -> anyhow::Result<()> {
        let mut v =
            json!({"chat_id": chat, "message_id": message, "text": text, "parse_mode": "HTML"});
        if let Some(k) = kb {
            v["reply_markup"] = k.to_json();
        }
        self.json("editMessageText", v).await.map(drop)
    }

    pub async fn delete(&self, chat: i64, message: i64) -> anyhow::Result<()> {
        self.json(
            "deleteMessage",
            json!({"chat_id": chat, "message_id": message}),
        )
        .await
        .map(drop)
    }

    pub async fn answer_callback(&self, id: &str, text: &str, alert: bool) -> anyhow::Result<()> {
        self.json(
            "answerCallbackQuery",
            json!({"callback_query_id": id, "text": text, "show_alert": alert}),
        )
        .await
        .map(drop)
    }

    pub async fn send_photo(
        &self,
        chat: i64,
        png: &[u8],
        caption: &str,
        kb: Option<&Keyboard>,
    ) -> anyhow::Result<()> {
        let mut fields = vec![
            ("chat_id", chat.to_string()),
            ("caption", caption.to_string()),
            ("parse_mode", "HTML".into()),
        ];
        if let Some(k) = kb {
            fields.push(("reply_markup", k.to_json().to_string()));
        }
        self.call(
            "sendPhoto",
            Body::File {
                fields: &fields,
                field: "photo",
                name: "qr.png",
                data: png,
            },
        )
        .await
        .map(drop)
    }

    pub async fn send_document(
        &self,
        chat: i64,
        name: &str,
        data: &[u8],
        caption: &str,
    ) -> anyhow::Result<()> {
        let fields = [
            ("chat_id", chat.to_string()),
            ("caption", caption.to_string()),
            ("parse_mode", "HTML".into()),
        ];
        self.call(
            "sendDocument",
            Body::File {
                fields: &fields,
                field: "document",
                name,
                data,
            },
        )
        .await
        .map(drop)
    }
}
