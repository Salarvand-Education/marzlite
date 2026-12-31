//! `marzban-cli`: the `marzlite-cli` commands on the panel's own data code.
//! Run as `marzlite cli ...` or through a link named `marzban-cli`.
use crate::db::{exec, now_str, one, rows, Conn, Db, Params, Row, RowExt, Sql, TxOpts};
use crate::engine::{Engine, NoXray};
use crate::p;
use crate::users::{self, admin_row};
use crate::xray_config::XrayConfig;
use anyhow::{bail, Context, Result};
use marzlite_cli::{self as cli, Parser as _};
use mysql::prelude::Queryable;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

const DEFAULT_ENV: &str = "/opt/marzban/.env";

/// `args` start after `cli`: `[--env FILE] <group> <command> ...`.
pub fn main(mut args: Vec<String>) -> Result<()> {
    let mut env_file = std::path::Path::new(DEFAULT_ENV).exists().then(|| DEFAULT_ENV.to_string());
    if args.first().map(String::as_str) == Some("--env") {
        args.remove(0);
        if args.is_empty() {
            bail!("--env needs a file");
        }
        env_file = Some(args.remove(0));
    }
    args.insert(0, "marzban-cli".into());
    let command = cli::Cli::parse_from(args);
    let mut env = match &env_file {
        Some(f) => crate::config::parse_env(&std::fs::read_to_string(f).with_context(|| format!("reading {f}"))?),
        None => HashMap::new(),
    };
    env.extend(std::env::vars());
    let cfg = crate::config::Config::from_map(&env);
    let db = Db::open(&cfg.db_url).context("cannot connect to the database")?;
    let mut core = CliCore { db, cfg, engine: None };
    cli::execute(command, &mut core, &env)
}

struct CliCore {
    db: Db,
    cfg: crate::config::Config,
    /// Only the subscription commands need the Xray config.
    engine: Option<Engine>,
}

impl CliCore {
    fn engine(&mut self) -> Result<&Engine> {
        if self.engine.is_none() {
            let path = &self.cfg.xray_json;
            let text = std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?;
            // The API port only matters to a running Xray; nothing is started here.
            let xcfg = XrayConfig::parse(&text, &self.cfg, "")?;
            self.engine = Some(Engine {
                db: self.db.clone(),
                xcfg: RwLock::new(Arc::new(xcfg)),
                xray: Box::new(NoXray),
                cfg: self.cfg.clone(),
                xray_apply: tokio::sync::Mutex::new(()),
            });
        }
        Ok(self.engine.as_ref().unwrap())
    }

    fn admin_id(c: &mut Conn, username: &str) -> Result<i64> {
        admin_row(c, username)?.and_then(|r| r.i("id")).context("admin not found")
    }
}

fn params(v: Vec<Sql>) -> Params {
    if v.is_empty() {
        p![]
    } else {
        Params::Positional(v)
    }
}

/// `LIMIT` clause; MySQL needs a limit to take an offset.
fn page(offset: Option<usize>, limit: Option<usize>) -> String {
    match (offset, limit) {
        (None, None) => String::new(),
        (o, l) => format!(" LIMIT {} OFFSET {}", l.map_or(u32::MAX as usize, |l| l), o.unwrap_or(0)),
    }
}

fn sum<Q: Queryable>(c: &mut Q, sql: &str, id: i64) -> Result<i64> {
    Ok(one(c, sql, p![id])?.and_then(|r| r.i("n")).unwrap_or(0))
}

fn admin(c: &mut Conn, r: &Row) -> Result<cli::Admin> {
    let id = r.i("id").context("admin without id")?;
    Ok(cli::Admin {
        username: r.s("username").unwrap_or("").to_string(),
        is_sudo: r.b("is_sudo"),
        telegram_id: r.i("telegram_id").filter(|v| *v != 0),
        discord_webhook: r.s("discord_webhook").filter(|v| !v.is_empty()).map(String::from),
        created_at: r.s("created_at").and_then(crate::db::ts),
        usage: sum(c, "SELECT CAST(COALESCE(SUM(used_traffic),0) AS SIGNED) AS n FROM users WHERE admin_id=?", id)?,
        reset_usage: sum(c, "SELECT CAST(COALESCE(SUM(l.used_traffic_at_reset),0) AS SIGNED) AS n FROM user_usage_logs l JOIN users u ON u.id=l.user_id WHERE u.admin_id=?", id)?,
        users_usage: r.i("users_usage").unwrap_or(0),
    })
}

/// Same hash as the API: bcrypt, cost 12, `$2b$`.
fn hash(password: &str) -> Result<String> {
    Ok(bcrypt::hash_with_result(password, 12)?.format_for_version(bcrypt::Version::TwoB))
}

impl cli::Core for CliCore {
    fn admins(&mut self, offset: Option<usize>, limit: Option<usize>, username: Option<&str>) -> Result<Vec<cli::Admin>> {
        let mut c = self.db.conn()?;
        let mut sql = "SELECT * FROM admins".to_string();
        let mut args = vec![];
        if let Some(u) = username {
            sql += " WHERE LOWER(username) LIKE LOWER(?)";
            args.push(Sql::from(format!("%{u}%")));
        }
        sql += " ORDER BY id";
        sql += &page(offset, limit);
        rows(&mut c, &sql, params(args))?.iter().map(|r| admin(&mut c, r)).collect()
    }

    fn admin(&mut self, username: &str) -> Result<Option<cli::Admin>> {
        let mut c = self.db.conn()?;
        match admin_row(&mut c, username)? {
            Some(r) => Ok(Some(admin(&mut c, &r)?)),
            None => Ok(None),
        }
    }

    fn create_admin(&mut self, new: cli::NewAdmin) -> Result<()> {
        if new.username.is_empty() || new.username.len() > 34 {
            bail!("username must be 1 to 34 characters");
        }
        let h = hash(&new.password)?;
        let mut c = self.db.conn()?;
        exec(&mut c, "INSERT INTO admins(username,hashed_password,created_at,is_sudo,telegram_id,discord_webhook,users_usage) VALUES(?,?,?,?,?,?,0)",
            p![new.username, h, now_str(), new.is_sudo, new.telegram_id, new.discord_webhook])?;
        Ok(())
    }

    fn update_admin(&mut self, username: &str, change: cli::AdminChange) -> Result<()> {
        let h = change.password.as_deref().map(hash).transpose()?;
        let mut c = self.db.conn()?;
        let id = Self::admin_id(&mut c, username)?;
        let mut tx = c.start_transaction(TxOpts::default())?;
        if let Some(h) = h {
            // As the API does: tokens issued before this moment stop working.
            exec(&mut tx, "UPDATE admins SET hashed_password=?, password_reset_at=? WHERE id=?", p![h, now_str(), id])?;
        }
        if let Some(sudo) = change.is_sudo {
            exec(&mut tx, "UPDATE admins SET is_sudo=? WHERE id=?", p![sudo, id])?;
        }
        if let Some(t) = change.telegram_id {
            exec(&mut tx, "UPDATE admins SET telegram_id=? WHERE id=?", p![t, id])?;
        }
        if let Some(w) = change.discord_webhook {
            exec(&mut tx, "UPDATE admins SET discord_webhook=? WHERE id=?", p![w, id])?;
        }
        tx.commit()?;
        Ok(())
    }

    fn delete_admin(&mut self, username: &str) -> Result<()> {
        let mut c = self.db.conn()?;
        let id = Self::admin_id(&mut c, username)?;
        let mut tx = c.start_transaction(TxOpts::default())?;
        exec(&mut tx, "UPDATE users SET admin_id=NULL WHERE admin_id=?", p![id])?;
        exec(&mut tx, "UPDATE admin_usage_logs SET admin_id=NULL WHERE admin_id=?", p![id])?;
        exec(&mut tx, "DELETE FROM admins WHERE id=?", p![id])?;
        tx.commit()?;
        Ok(())
    }

    fn users(&mut self, f: &cli::UserFilter) -> Result<Vec<cli::User>> {
        let mut c = self.db.conn()?;
        let marks = |n: usize| vec!["?"; n].join(",");
        let mut cond = vec![];
        let mut args: Vec<Sql> = vec![];
        if let Some(s) = &f.search {
            cond.push("(LOWER(u.username) LIKE LOWER(?) OR LOWER(u.note) LIKE LOWER(?))".to_string());
            args.extend([format!("%{s}%").into(), Sql::from(format!("%{s}%"))]);
        }
        if !f.usernames.is_empty() {
            cond.push(format!("u.username IN ({})", marks(f.usernames.len())));
            args.extend(f.usernames.iter().map(Sql::from));
        }
        if let Some(s) = &f.status {
            cond.push("u.status=?".into());
            args.push(s.into());
        }
        if !f.admins.is_empty() {
            cond.push(format!("a.username IN ({})", marks(f.admins.len())));
            args.extend(f.admins.iter().map(Sql::from));
        }
        let mut sql = "SELECT u.id, u.username, u.status, u.used_traffic, u.data_limit, u.data_limit_reset_strategy, u.expire, a.username AS owner FROM users u LEFT JOIN admins a ON a.id=u.admin_id".to_string();
        if !cond.is_empty() {
            sql += &format!(" WHERE {}", cond.join(" AND "));
        }
        sql += " ORDER BY u.id";
        sql += &page(f.offset, f.limit);
        Ok(rows(&mut c, &sql, params(args))?
            .iter()
            .map(|r| cli::User {
                id: r.i("id").unwrap_or(0),
                username: r.s("username").unwrap_or("").to_string(),
                status: r.s("status").unwrap_or("").to_string(),
                used_traffic: r.i("used_traffic").unwrap_or(0),
                data_limit: r.i("data_limit"),
                reset_strategy: r.s("data_limit_reset_strategy").unwrap_or("").to_string(),
                expire: r.i("expire").filter(|v| *v != 0),
                owner: r.s("owner").map(String::from),
            })
            .collect())
    }

    fn user(&mut self, username: &str) -> Result<Option<cli::User>> {
        let filter = cli::UserFilter { usernames: vec![username.to_string()], ..Default::default() };
        Ok(self.users(&filter)?.pop())
    }

    fn set_owner(&mut self, username: &str, admin: &str) -> Result<()> {
        let mut c = self.db.conn()?;
        let id = Self::admin_id(&mut c, admin)?;
        exec(&mut c, "UPDATE users SET admin_id=? WHERE username=?", p![id, username])?;
        Ok(())
    }

    fn adopt_orphans(&mut self, admin: &str) -> Result<u64> {
        let mut c = self.db.conn()?;
        let id = Self::admin_id(&mut c, admin)?;
        Ok(exec(&mut c, "UPDATE users SET admin_id=? WHERE admin_id IS NULL", p![id])?.0)
    }

    fn subscription_url(&mut self, username: &str) -> Result<String> {
        let engine = self.engine()?;
        let mut c = engine.db.conn()?;
        let u = users::get(&mut c, username)?.context("user not found")?;
        let key = crate::api::secret(&mut c)?;
        let json = crate::api::user_json(engine, &mut c, &u, &key)?;
        Ok(json["subscription_url"].as_str().unwrap_or("").to_string())
    }

    fn subscription_config(&mut self, username: &str, format: cli::ConfigFormat, base64: bool) -> Result<String> {
        let engine = self.engine()?;
        let mut c = engine.db.conn()?;
        let u = users::get(&mut c, username)?.context("user not found")?;
        let hosts = crate::sub::hosts(engine, &mut c)?;
        let format = match format {
            cli::ConfigFormat::V2ray => "v2ray",
            cli::ConfigFormat::Clash => "clash",
        };
        subgen::render(format, &engine.xcfg().inbounds, &hosts, &crate::sub::sub_user(engine, &u), &crate::sub::settings(engine), false, base64)
    }
}
