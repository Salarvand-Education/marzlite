use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use prost::Message;
use serde_json::Value;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Request, Status};

use crate::proto::{
    common,
    handler::{
        handler_service_client::HandlerServiceClient, AddUserOperation, AlterInboundRequest,
        GetInboundUserRequest, RemoveUserOperation,
    },
    stats::{stats_service_client::StatsServiceClient, QueryStatsRequest, SysStatsRequest},
};

const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REPLY: usize = 64 * 1024 * 1024;

/// One user on one inbound.
#[derive(Debug, Clone)]
pub struct Account {
    /// `"{id}.{username}"`, Marzban's identity. Traffic is counted under it.
    pub email: String,
    /// `vless`, `vmess`, `trojan` or `shadowsocks`.
    pub protocol: String,
    /// The user's proxy settings object: `{"id","flow"}`, `{"id"}`, `{"password"}` or
    /// `{"password","method"}`. Sent as given: drop `flow` yourself where the inbound
    /// cannot use it.
    pub settings: Value,
}

#[derive(Debug)]
pub enum Error {
    /// This inbound already has a user with that email.
    EmailExists,
    /// This inbound has no user with that email.
    EmailNotFound,
    /// The running Xray has no inbound with that tag.
    TagNotFound,
    /// Xray is down, restarting or not answering in time.
    Unreachable(String),
    /// The [`Account`] cannot be encoded.
    InvalidAccount(String),
    /// Anything else Xray said.
    Api(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::EmailExists => f.write_str("user already exists on this inbound"),
            Error::EmailNotFound => f.write_str("user not found on this inbound"),
            Error::TagNotFound => f.write_str("no such inbound"),
            Error::Unreachable(m) => write!(f, "Xray API unreachable: {m}"),
            Error::InvalidAccount(m) => write!(f, "invalid account: {m}"),
            Error::Api(m) => write!(f, "Xray API error: {m}"),
        }
    }
}

impl std::error::Error for Error {}

/// Cheap to clone. Reconnects by itself after an Xray restart.
#[derive(Debug, Clone)]
pub struct XrayApi {
    handler: HandlerServiceClient<Channel>,
    stats: StatsServiceClient<Channel>,
}

impl XrayApi {
    /// Lazy plaintext channel to `127.0.0.1:port`. Must be called inside a Tokio runtime.
    pub fn new(port: u16) -> Self {
        let channel = Endpoint::from_shared(format!("http://127.0.0.1:{port}"))
            .expect("a loopback URL is always valid")
            .connect_timeout(Duration::from_secs(3))
            .connect_lazy();
        Self::with_channel(channel)
    }

    /// Lazy channel over a unix socket. Unlike a TCP listener, traffic proxied
    /// by the same Xray cannot be routed to it.
    pub fn unix(path: impl Into<std::path::PathBuf>) -> Self {
        let path = path.into();
        let channel = Endpoint::from_static("http://localhost")
            .connect_timeout(Duration::from_secs(3))
            .connect_with_connector_lazy(tower::service_fn(move |_| {
                let path = path.clone();
                async move {
                    let stream = tokio::net::UnixStream::connect(path).await?;
                    Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(stream))
                }
            }));
        Self::with_channel(channel)
    }

    /// Use a channel you built, for example a TLS one to a node.
    pub fn with_channel(channel: Channel) -> Self {
        Self {
            handler: HandlerServiceClient::new(channel.clone())
                .max_decoding_message_size(MAX_REPLY),
            stats: StatsServiceClient::new(channel).max_decoding_message_size(MAX_REPLY),
        }
    }

    /// Add a user to a running inbound. Nothing else is touched.
    pub async fn add_user(&self, tag: &str, account: &Account) -> Result<(), Error> {
        let typed_account = encode_account(account)?;
        // Xray's shadowsocks validator accepts duplicates silently, so check first.
        if account.protocol == "shadowsocks"
            && self
                .list_users(tag)
                .await?
                .iter()
                .any(|e| e.eq_ignore_ascii_case(&account.email))
        {
            return Err(Error::EmailExists);
        }
        let op = AddUserOperation {
            user: Some(common::User {
                level: 0,
                email: account.email.clone(),
                account: Some(typed_account),
            }),
        };
        self.alter(tag, "xray.app.proxyman.command.AddUserOperation", &op)
            .await
    }

    /// Refuse new connections for `email` on this inbound. Xray does **not** close the
    /// connections that user already has open.
    pub async fn remove_user(&self, tag: &str, email: &str) -> Result<(), Error> {
        let op = RemoveUserOperation {
            email: email.to_string(),
        };
        self.alter(tag, "xray.app.proxyman.command.RemoveUserOperation", &op)
            .await
    }

    /// Emails currently on an inbound.
    pub async fn list_users(&self, tag: &str) -> Result<Vec<String>, Error> {
        let req = request(GetInboundUserRequest {
            tag: tag.to_string(),
            email: String::new(),
        });
        let reply = self
            .handler
            .clone()
            .get_inbound_users(req)
            .await
            .map_err(classify)?;
        Ok(reply
            .into_inner()
            .users
            .into_iter()
            .map(|u| u.email)
            .collect())
    }

    /// `(email, uplink + downlink)` for every user with traffic. With `reset`, counters
    /// restart at zero, so persist the result before doing anything else with it.
    pub async fn user_stats(&self, reset: bool) -> Result<Vec<(String, u64)>, Error> {
        let mut total: BTreeMap<String, u64> = BTreeMap::new();
        for (name, _, value) in self.counters("user>>>", reset).await? {
            *total.entry(name).or_default() += value;
        }
        Ok(total.into_iter().filter(|(_, v)| *v > 0).collect())
    }

    /// `(uplink, downlink)` summed over all outbounds.
    pub async fn outbound_stats(&self, reset: bool) -> Result<(u64, u64), Error> {
        let (mut up, mut down) = (0, 0);
        for (_, direction, value) in self.counters("outbound>>>", reset).await? {
            match direction.as_str() {
                "uplink" => up += value,
                "downlink" => down += value,
                _ => {}
            }
        }
        Ok((up, down))
    }

    /// Seconds since Xray started.
    pub async fn uptime(&self) -> Result<u32, Error> {
        let reply = self
            .stats
            .clone()
            .get_sys_stats(request(SysStatsRequest {}))
            .await;
        Ok(reply.map_err(classify)?.into_inner().uptime)
    }

    async fn alter<M: Message>(&self, tag: &str, kind: &str, op: &M) -> Result<(), Error> {
        let req = request(AlterInboundRequest {
            tag: tag.to_string(),
            operation: Some(typed(kind, op)),
        });
        self.handler
            .clone()
            .alter_inbound(req)
            .await
            .map_err(classify)?;
        Ok(())
    }

    /// Counter names look like `user>>>NAME>>>traffic>>>uplink`.
    async fn counters(
        &self,
        pattern: &str,
        reset: bool,
    ) -> Result<Vec<(String, String, u64)>, Error> {
        let req = request(QueryStatsRequest {
            pattern: pattern.to_string(),
            reset,
        });
        let reply = self
            .stats
            .clone()
            .query_stats(req)
            .await
            .map_err(classify)?;
        Ok(reply
            .into_inner()
            .stat
            .into_iter()
            .filter_map(|s| {
                let mut parts = s.name.split(">>>").skip(1);
                let name = parts.next()?.to_string();
                let direction = parts.nth(1)?.to_string();
                Some((name, direction, u64::try_from(s.value).unwrap_or(0)))
            })
            .collect())
    }
}

fn request<T>(message: T) -> Request<T> {
    let mut r = Request::new(message);
    r.set_timeout(RPC_TIMEOUT);
    r
}

fn typed<M: Message>(kind: &str, m: &M) -> common::TypedMessage {
    common::TypedMessage {
        r#type: kind.to_string(),
        value: m.encode_to_vec(),
    }
}

fn encode_account(a: &Account) -> Result<common::TypedMessage, Error> {
    let field = |k: &str| {
        a.settings[k]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .ok_or_else(|| Error::InvalidAccount(format!("{} needs \"{k}\"", a.protocol)))
    };
    if a.email.is_empty() {
        return Err(Error::InvalidAccount("empty email".into()));
    }
    Ok(match a.protocol.as_str() {
        "vless" => typed(
            "xray.proxy.vless.Account",
            &common::VlessAccount {
                id: field("id")?,
                flow: a.settings["flow"].as_str().unwrap_or("").to_string(),
            },
        ),
        "vmess" => typed(
            "xray.proxy.vmess.Account",
            &common::VmessAccount { id: field("id")? },
        ),
        "trojan" => typed(
            "xray.proxy.trojan.Account",
            &common::TrojanAccount {
                password: field("password")?,
            },
        ),
        "shadowsocks" => {
            let cipher_type = match a.settings["method"]
                .as_str()
                .unwrap_or("chacha20-ietf-poly1305")
            {
                "aes-128-gcm" => 5,
                "aes-256-gcm" => 6,
                "chacha20-ietf-poly1305" | "chacha20-poly1305" => 7,
                m => return Err(Error::InvalidAccount(format!("unsupported method {m}"))),
            };
            typed(
                "xray.proxy.shadowsocks.Account",
                &common::ShadowsocksAccount {
                    password: field("password")?,
                    cipher_type,
                },
            )
        }
        p => return Err(Error::InvalidAccount(format!("unknown protocol {p}"))),
    })
}

/// Xray reports everything as gRPC `Unknown`, so the message text decides.
fn classify(s: Status) -> Error {
    let m = s.message();
    if m.contains("handler not found") {
        Error::TagNotFound
    } else if m.contains("already exists") {
        Error::EmailExists
    } else if m.contains("User ") && m.contains("not found") {
        Error::EmailNotFound
    } else if matches!(
        s.code(),
        Code::Unavailable | Code::DeadlineExceeded | Code::Cancelled
    ) || std::error::Error::source(&s).is_some()
    {
        Error::Unreachable(m.to_string())
    } else {
        Error::Api(m.to_string())
    }
}
