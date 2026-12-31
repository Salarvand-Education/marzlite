//! Glue between the database and the running Xray: startup config, live user
//! changes and the background jobs. `XrayControl` is what the gRPC lane plugs into.
use crate::config::Config;
use crate::db::{enqueue_xray, exec, now_str, one, rows, Db, RowExt, TxOpts};
use crate::p;
use crate::users::{self, OwnerCheck, User};
use crate::xray_config::XrayConfig;
use anyhow::Result;
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock, RwLock};
use tokio::sync::broadcast;
use std::time::Duration;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub struct Account {
    pub email: String,
    pub protocol: String,
    pub settings: Value,
}

pub trait XrayControl: Send + Sync {
    fn start(&self, config_json: String) -> Fut<'_, Result<()>>;
    fn stop(&self) -> Fut<'_, ()>;
    fn started(&self) -> bool;
    fn test_stub(&self) -> bool { false }
    fn version(&self) -> Option<String>;
    fn add_user<'a>(&'a self, tag: &'a str, account: Account) -> Fut<'a, Result<()>>;
    fn remove_user<'a>(&'a self, tag: &'a str, email: &'a str) -> Fut<'a, Result<()>>;
    /// (email, uplink+downlink) since the previous call; counters are reset.
    fn user_stats(&self) -> Fut<'_, Result<Vec<(String, u64)>>>;
    /// (uplink, downlink) across outbounds; counters are reset.
    fn outbound_stats(&self) -> Fut<'_, Result<(u64, u64)>>;
    /// Buffered core log lines and a feed of the ones that follow.
    fn tail_logs(&self) -> (Vec<String>, broadcast::Receiver<String>);
}

/// Used with `--no-xray`: the panel runs without touching any core.
pub struct NoXray;
impl XrayControl for NoXray {
    fn start(&self, _: String) -> Fut<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn stop(&self) -> Fut<'_, ()> {
        Box::pin(async {})
    }
    fn started(&self) -> bool {
        false
    }
    fn test_stub(&self) -> bool { true }
    fn version(&self) -> Option<String> {
        None
    }
    fn add_user<'a>(&'a self, _: &'a str, _: Account) -> Fut<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn remove_user<'a>(&'a self, _: &'a str, _: &'a str) -> Fut<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn user_stats(&self) -> Fut<'_, Result<Vec<(String, u64)>>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn outbound_stats(&self) -> Fut<'_, Result<(u64, u64)>> {
        Box::pin(async { Ok((0, 0)) })
    }
    fn tail_logs(&self) -> (Vec<String>, broadcast::Receiver<String>) {
        // Nothing is ever sent; the static sender keeps sockets open.
        static SILENT: OnceLock<broadcast::Sender<String>> = OnceLock::new();
        (vec![], SILENT.get_or_init(|| broadcast::channel(1).0).subscribe())
    }
}

pub struct Engine {
    pub cfg: Config,
    pub db: Db,
    pub xcfg: RwLock<Arc<XrayConfig>>,
    pub xray: Box<dyn XrayControl>,
    pub xray_apply: tokio::sync::Mutex<()>,
}

impl Engine {
    pub fn xcfg(&self) -> Arc<XrayConfig> {
        self.xcfg.read().unwrap().clone()
    }

    /// Full Xray config with every active and on-hold user.
    pub fn startup_config(&self) -> Result<String> {
        self.runtime_config(&self.xcfg())
    }

    fn runtime_config(&self, x: &XrayConfig) -> Result<String> {
        let mut c = self.db.conn()?;
        let mut tx = c.start_transaction(crate::db::read_snapshot())?;
        let users = users::load(&mut tx, "WHERE status IN ('active','on_hold') ORDER BY id", p![])?;
        tx.commit()?;
        let mut clients: HashMap<String, Vec<Value>> = HashMap::new();
        for u in &users {
            for p in &u.proxies {
                for tag in x.tags_for(&p.protocol) {
                    if p.excluded.contains(&tag) {
                        continue;
                    }
                    let mut c = json!({"email": u.email()});
                    for (k, v) in &p.settings {
                        c[k] = v.clone();
                    }
                    if !x.flow_allowed(&tag) {
                        c.as_object_mut().unwrap().remove("flow");
                    }
                    clients.entry(tag).or_default().push(c);
                }
            }
        }
        let mut full = x.base.clone();
        for i in full["inbounds"].as_array_mut().unwrap() {
            if let Some(list) = i["tag"].as_str().and_then(|t| clients.remove(t)) {
                i["settings"]["clients"].as_array_mut().map(|a| a.extend(list));
            }
        }
        Ok(full.to_string())
    }

    pub async fn restart(&self) -> Result<()> {
        let _guard = self.xray_apply.lock().await;
        let c = self.startup_config()?;
        self.xray.stop().await;
        self.xray.start(c).await
    }

    /// Validate the actual runtime config with Xray first. Do not make a file
    /// persistent until Xray really starts with it; restore the old runtime on failure.
    pub async fn configure(&self, next: XrayConfig, text: String) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        let _guard = self.xray_apply.lock().await;
        anyhow::ensure!(!self.xray.test_stub(), "cannot change Xray config in fixture mode");
        let path = std::fs::canonicalize(&self.cfg.xray_json)?;
        let original = std::fs::read(&path)?;
        let runtime = self.runtime_config(&next)?;
        let previous = self.startup_config()?;
        let check = async {
            use std::process::Stdio;
            let mut child = tokio::process::Command::new(&self.cfg.xray_bin)
                .args(["run", "-test", "-config", "stdin:"])
                .env("XRAY_LOCATION_ASSET", &self.cfg.xray_assets)
                .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
                .kill_on_drop(true).spawn()?;
            let mut input = child.stdin.take().ok_or_else(|| anyhow::anyhow!("missing validator input"))?;
            input.write_all(runtime.as_bytes()).await?;
            drop(input);
            anyhow::ensure!(child.wait().await?.success(), "Xray rejected the proposed config");
            Ok::<(), anyhow::Error>(())
        };
        if !matches!(tokio::time::timeout(Duration::from_secs(15), check).await, Ok(Ok(()))) {
            return Err(users::ApiError(400, "Xray rejected the proposed config; running config unchanged".into()).into());
        }
        let stage = path.with_file_name(format!(".marzlite-config-{}.pending", uuid::Uuid::new_v4()));
        let staged = async {
            let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&stage).await?;
            file.write_all(text.as_bytes()).await?;
            file.sync_all().await
        }.await;
        if let Err(e) = staged {
            let _ = tokio::fs::remove_file(&stage).await;
            return Err(e.into());
        }
        self.xray.stop().await;
        let activated = async {
            self.xray.start(runtime).await?;
            anyhow::ensure!(self.xray.started(), "new Xray did not stay running");
            anyhow::ensure!(tokio::fs::read(&path).await? == original, "config file changed during staging");
            tokio::fs::rename(&stage, &path).await?;
            Ok::<(), anyhow::Error>(())
        }.await;
        if activated.is_err() {
            let _ = tokio::fs::remove_file(&stage).await;
            self.xray.stop().await;
            if self.xray.start(previous).await.is_err() {
                tracing::error!("Xray config change failed and restoring the old runtime failed; health job will retry");
                return Err(users::ApiError(503, "Config not saved; Xray recovery pending".into()).into());
            }
            return Err(users::ApiError(409, "Config not saved; previous Xray runtime restored".into()).into());
        }
        *self.xcfg.write().unwrap() = Arc::new(next);
        Ok(())
    }

    fn accounts(&self, u: &User) -> Vec<(String, Account)> {
        let x = self.xcfg();
        let mut out = vec![];
        for p in &u.proxies {
            for tag in x.tags_for(&p.protocol) {
                if p.excluded.contains(&tag) {
                    continue;
                }
                let mut s = p.settings.clone();
                if !x.flow_allowed(&tag) {
                    s.remove("flow");
                }
                out.push((tag, Account { email: u.email(), protocol: p.protocol.clone(), settings: Value::Object(s) }));
            }
        }
        out
    }

    pub async fn sync_user(&self, u: &User) -> Result<()> {
        self.apply_pending(u.id()).await
    }

    // Serialise reconciliation and always read current DB state, not a stale
    // response snapshot. Commit acknowledgements only clear their own revision.
    pub async fn apply_pending(&self, id: i64) -> Result<()> {
        // A local contract test can simulate success, but cannot acknowledge real enforcement.
        if self.xray.test_stub() { return Ok(()); }
        let _guard = self.xray_apply.lock().await;
        let (email, revision, user) = {
            let mut c = self.db.conn()?;
            let mut tx = c.start_transaction(crate::db::read_snapshot())?;
            let Some(q) = one(&mut tx, "SELECT email,revision FROM marzlite_xray_queue WHERE user_id=?", p![id])? else { return Ok(()) };
            let email = q.s("email").unwrap_or("").to_string();
            let revision = q.s("revision").unwrap_or("").to_string();
            let user = users::load(&mut tx, "WHERE id=?", p![id])?.pop();
            tx.commit()?;
            (email, revision, user)
        };
        let tags: Vec<String> = self.xcfg().inbounds.keys().cloned().collect();
        let email_ref = &email;
        let removals = stream::iter(tags.into_iter()).map(|tag| async move {
            tokio::time::timeout(Duration::from_secs(4), self.xray.remove_user(&tag, email_ref)).await
        }).buffer_unordered(8).collect::<Vec<_>>().await;
        let failures = removals.iter().filter(|r| !matches!(r, Ok(Ok(())))).count();
        if failures > 0 { anyhow::bail!("Xray removal failed on {failures} inbounds"); }
        if let Some(u) = user.filter(|u| u.is_live()) {
            let adds = stream::iter(self.accounts(&u)).map(|(tag, account)| async move {
                tokio::time::timeout(Duration::from_secs(4), self.xray.add_user(&tag, account)).await
            }).buffer_unordered(8).collect::<Vec<_>>().await;
            let failures = adds.iter().filter(|r| !matches!(r, Ok(Ok(())))).count();
            if failures > 0 { anyhow::bail!("Xray add failed on {failures} inbounds"); }
        }
        if exec(&mut self.db.conn()?, "DELETE FROM marzlite_xray_queue WHERE user_id=? AND revision=?", p![id, revision])?.0 == 0 {
            anyhow::bail!("a newer Xray change is queued");
        }
        Ok(())
    }

    async fn retry_pending(&self) -> Result<()> {
        if self.xray.test_stub() { return Ok(()); }
        let ids: Vec<_> = rows(&mut self.db.conn()?, "SELECT user_id FROM marzlite_xray_queue WHERE user_id>0 ORDER BY touched_at LIMIT 100", p![])?
            .into_iter().filter_map(|r| r.i("user_id")).collect();
        for id in ids {
            if self.apply_pending(id).await.is_err() {
                tracing::warn!(user_id=id, "Xray reconciliation pending");
                exec(&mut self.db.conn()?, "UPDATE marzlite_xray_queue SET touched_at=CURRENT_TIMESTAMP(6) WHERE user_id=?", p![id])?;
            }
        }
        Ok(())
    }

    pub async fn record_usage(&self) -> Result<()> {
        let stats = self.xray.user_stats().await?;
        let mut per_user: HashMap<i64, i64> = HashMap::new();
        for (email, v) in stats {
            if let Some(id) = email.split('.').next().and_then(|s| s.parse().ok()) {
                *per_user.entry(id).or_default() += v as i64;
            }
        }
        per_user.retain(|_, v| *v > 0);
        if per_user.is_empty() {
            return Ok(());
        }
        let hour = chrono::Utc::now().format("%Y-%m-%d %H:00:00").to_string();
        let now = now_str();
        let mut c = self.db.conn()?;
        let mut tx = c.start_transaction(TxOpts::default())?;
        for (id, v) in per_user {
            if exec(&mut tx, "UPDATE users SET used_traffic=COALESCE(used_traffic,0)+?, online_at=? WHERE id=?", p![v, &now, id])?.0 == 0 {
                continue;
            }
            exec(&mut tx, "UPDATE admins SET users_usage=users_usage+? WHERE id=(SELECT admin_id FROM users WHERE id=?)", p![v, id])?;
            if exec(&mut tx, "UPDATE node_user_usages SET used_traffic=used_traffic+? WHERE user_id=? AND node_id IS NULL AND created_at=?", p![v, id, &hour])?.0 == 0 {
                exec(&mut tx, "INSERT INTO node_user_usages(created_at,user_id,node_id,used_traffic) VALUES(?,?,NULL,?)", p![&hour, id, v])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub async fn record_node_usage(&self) -> Result<()> {
        let (up, down) = self.xray.outbound_stats().await?;
        if up == 0 && down == 0 {
            return Ok(());
        }
        let (up, down) = (up as i64, down as i64);
        let hour = chrono::Utc::now().format("%Y-%m-%d %H:00:00").to_string();
        let mut c = self.db.conn()?;
        exec(&mut c, "UPDATE `system` SET uplink=uplink+?, downlink=downlink+?", p![up, down])?;
        if exec(&mut c, "UPDATE node_usages SET uplink=uplink+?, downlink=downlink+? WHERE node_id IS NULL AND created_at=?", p![up, down, &hour])?.0 == 0 {
            exec(&mut c, "INSERT INTO node_usages(created_at,node_id,uplink,downlink) VALUES(?,NULL,?,?)", p![&hour, up, down])?;
        }
        Ok(())
    }

    /// Limit/expire active users and activate on-hold users who connected.
    pub async fn review(&self) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        let mut removed: Vec<i64> = vec![];
        let mut added: Vec<User> = vec![];
        {
            let mut c = self.db.conn()?;
            let due = rows(&mut c,
                "SELECT u.id, u.username, (COALESCE(u.data_limit,0)>0 AND COALESCE(u.used_traffic,0)>=u.data_limit) AS lim, (COALESCE(u.expire,0)>0 AND u.expire<=?) AS exp, n.fire_on_either AS fire FROM users u LEFT JOIN next_plans n ON n.user_id=u.id WHERE u.status='active' AND ((COALESCE(u.data_limit,0)>0 AND COALESCE(u.used_traffic,0)>=u.data_limit) OR (COALESCE(u.expire,0)>0 AND u.expire<=?))",
                p![now, now])?;
            for r in due {
                let id = r.i("id").unwrap();
                let (lim, exp) = (r.b("lim"), r.b("exp"));
                if r.i("fire").is_some() && (r.b("fire") || (lim && exp)) {
                    match users::apply_due_next_plan(&mut c, id, now) {
                        Ok(Some(u)) => { crate::events::reset_by_next(self, &u); added.push(u); continue; }
                        Ok(None) => {}
                        Err(_) => tracing::warn!("next plan failed for user {id}; checking current limits"),
                    }
                }
                let mut tx = c.start_transaction(TxOpts::default())?;
                let changed = exec(&mut tx, "UPDATE users SET status=IF(COALESCE(data_limit,0)>0 AND COALESCE(used_traffic,0)>=data_limit,'limited','expired'), last_status_change=? WHERE id=? AND status='active' AND ((COALESCE(data_limit,0)>0 AND COALESCE(used_traffic,0)>=data_limit) OR (COALESCE(expire,0)>0 AND expire<=?))", p![now_str(), id, now])?.0;
                if changed > 0 {
                    enqueue_xray(&mut tx, id, r.s("username").unwrap_or(""))?;
                    removed.push(id);
                }
                tx.commit()?;
                if changed > 0 { crate::tg::status_changed_id(self, id); }
            }
            for u in users::load(&mut c, "WHERE status='on_hold'", p![])? {
                let base = u.row.s("edit_at").or_else(|| u.row.s("created_at")).and_then(crate::db::ts).unwrap_or(0);
                let online = u.row.s("online_at").and_then(crate::db::ts).map_or(false, |o| base <= o);
                let timeout = u.row.s("on_hold_timeout").and_then(crate::db::ts).map_or(false, |t| t <= now);
                if online || timeout {
                    let hold = u.row.i("on_hold_expire_duration").unwrap_or(0);
                    let Some(expiry) = now.checked_add(hold) else { continue };
                    let changed = exec(&mut c, "UPDATE users SET status='active', expire=?, on_hold_expire_duration=NULL, on_hold_timeout=NULL, last_status_change=? WHERE id=? AND status='on_hold' AND on_hold_expire_duration <=> ? AND ((online_at IS NOT NULL AND online_at>=COALESCE(edit_at,created_at)) OR on_hold_timeout<=?)",
                        p![expiry, now_str(), u.id(), u.row.i("on_hold_expire_duration"), now_str()])?.0;
                    if changed > 0 { crate::tg::status_changed_id(self, u.id()); }
                }
            }
        }
        for id in removed {
            self.apply_pending(id).await?;
        }
        for u in added {
            self.sync_user(&u).await?;
        }
        Ok(())
    }

    /// Periodic traffic reset by strategy.
    pub async fn reset_by_strategy(&self) -> Result<()> {
        let mut back: Vec<User> = vec![];
        {
            let mut c = self.db.conn()?;
            let due = rows(&mut c,
                "SELECT u.id, u.status, u.data_limit_reset_strategy AS s, COALESCE((SELECT MAX(reset_at) FROM user_usage_logs l WHERE l.user_id=u.id), u.created_at) AS last FROM users u WHERE u.status IN ('active','limited') AND u.data_limit_reset_strategy<>'no_reset'", p![])?;
            let now = chrono::Utc::now().timestamp();
            for r in due {
                let days = match r.s("s") { Some("day") => 1, Some("week") => 7, Some("month") => 30, Some("year") => 365, _ => continue };
                let last = r.s("last").and_then(crate::db::ts).unwrap_or(now);
                if (now - last) / 86400 < days {
                    continue;
                }
                let id = r.i("id").unwrap();
                match users::reset_usage(&mut c, id, OwnerCheck::Any) {
                    Ok(u) if r.s("status") == Some("limited") => back.push(u),
                    Ok(_) => {}
                    Err(e) => tracing::warn!("reset for user {id}: {e}"),
                }
            }
        }
        for u in back {
            self.sync_user(&u).await?;
        }
        Ok(())
    }

    pub async fn auto_delete(&self) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        let mut c = self.db.conn()?;
        let statuses = if self.cfg.autodelete_limited { "('expired','limited')" } else { "('expired')" };
        let list = rows(&mut c, &format!("SELECT id, last_status_change, auto_delete_in_days AS d FROM users WHERE status IN {statuses}"), p![])?;
        for r in list {
            let days = r.i("d").unwrap_or(self.cfg.autodelete_days);
            let Some(since) = r.s("last_status_change").and_then(crate::db::ts) else { continue };
            if days >= 0 && days.checked_mul(86400).and_then(|d| since.checked_add(d)).is_some_and(|t| t <= now) {
                let id = r.i("id").unwrap();
                let telegram = crate::tg::before_delete_id(self, id);
                if users::delete_guarded(&mut c, id, OwnerCheck::Any, users::DeleteGuard::AutoDelete {
                    now, days:self.cfg.autodelete_days, include_limited:self.cfg.autodelete_limited,
                })? { crate::tg::deleted(telegram, None); }
            }
        }
        Ok(())
    }

    /// Start the core and all periodic jobs.
    pub async fn start(self: Arc<Self>) -> Result<()> {
        let me = self;
        let config = me.startup_config()?;
        if let Err(e) = me.xray.start(config).await {
            tracing::error!("xray did not start: {e}");
        }
        macro_rules! every {
            ($secs:expr, $name:ident) => {{
                let e = Arc::clone(&me);
                let secs: u64 = $secs;
                tokio::spawn(async move {
                    let mut t = tokio::time::interval(Duration::from_secs(secs));
                    t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    t.tick().await;
                    loop {
                        t.tick().await;
                        if let Err(err) = e.$name().await {
                            tracing::warn!(concat!(stringify!($name), ": {}"), err);
                        }
                    }
                });
            }};
        }
        every!(me.cfg.record_interval, record_usage);
        every!(30, record_node_usage);
        every!(me.cfg.review_interval, review);
        every!(3600, reset_by_strategy);
        every!(21600, auto_delete);
        every!(10, health);
        every!(5, retry_pending);
        Ok(())
    }

    async fn health(&self) -> Result<()> {
        if !self.xray.test_stub() && !self.xray.started() {
            self.restart().await?;
        }
        Ok(())
    }
}
