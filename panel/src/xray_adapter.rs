//! Plugs the `xray-ctl` crate into the engine.
use crate::engine::{Account, Fut, XrayControl};
use anyhow::Result;
use std::sync::Arc;
use tokio::sync::broadcast;
use xray_ctl::{Core, XrayApi};

pub struct XrayCtl {
    core: Arc<Core>,
    api: XrayApi,
    socket: String,
}

impl XrayCtl {
    /// Must be called inside the Tokio runtime.
    pub fn new(bin: &str, assets: &str, socket: &str) -> Self {
        XrayCtl { core: Core::new(bin, assets), api: XrayApi::unix(socket), socket: socket.to_owned() }
    }
}

impl XrayControl for XrayCtl {
    fn start(&self, config_json: String) -> Fut<'_, Result<()>> {
        Box::pin(async move {
            // A killed core leaves its socket file behind and cannot bind over it.
            if !self.core.started() {
                let _ = std::fs::remove_file(&self.socket);
            }
            Ok(self.core.start(config_json).await?)
        })
    }
    fn stop(&self) -> Fut<'_, ()> {
        Box::pin(self.core.stop())
    }
    fn started(&self) -> bool {
        self.core.started()
    }
    fn version(&self) -> Option<String> {
        self.core.version()
    }
    fn add_user<'a>(&'a self, tag: &'a str, a: Account) -> Fut<'a, Result<()>> {
        Box::pin(async move {
            let a = xray_ctl::Account { email: a.email, protocol: a.protocol, settings: a.settings };
            Ok(self.api.add_user(tag, &a).await?)
        })
    }
    fn remove_user<'a>(&'a self, tag: &'a str, email: &'a str) -> Fut<'a, Result<()>> {
        Box::pin(async move {
            match self.api.remove_user(tag, email).await {
                Ok(()) | Err(xray_ctl::Error::EmailNotFound) => Ok(()),
                Err(error) => Err(error.into()),
            }
        })
    }
    fn user_stats(&self) -> Fut<'_, Result<Vec<(String, u64)>>> {
        Box::pin(async move { Ok(self.api.user_stats(true).await?) })
    }
    fn outbound_stats(&self) -> Fut<'_, Result<(u64, u64)>> {
        Box::pin(async move { Ok(self.api.outbound_stats(true).await?) })
    }
    fn tail_logs(&self) -> (Vec<String>, broadcast::Receiver<String>) {
        self.core.tail_logs()
    }
}
