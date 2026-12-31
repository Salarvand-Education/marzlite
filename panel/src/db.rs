//! MySQL access. The panel works directly on Marzban's own database and schema.
use anyhow::{anyhow, Result};
use mysql::consts::ColumnType;
use mysql::prelude::Queryable;
use serde_json::{Map, Value};

pub type Row = Map<String, Value>;
pub use mysql::{Params, PooledConn as Conn, TxOpts, Value as Sql};

#[macro_export]
macro_rules! p {
    () => { $crate::db::Params::Empty };
    ($($v:expr),+ $(,)?) => { $crate::db::Params::Positional(vec![$($crate::db::Sql::from($v)),+]) };
}

#[derive(Clone)]
pub struct Db(mysql::Pool);

impl Db {
    /// Accepts Marzban's `SQLALCHEMY_DATABASE_URL` (mysql+pymysql://user:pass@host/db).
    pub fn open(url: &str) -> Result<Self> {
        let rest = url.split_once("://").ok_or_else(|| anyhow!("bad database URL"))?;
        if !rest.0.starts_with("mysql") && !rest.0.starts_with("mariadb") {
            return Err(anyhow!("only MySQL is supported"));
        }
        let (auth, loc) = rest.1.rsplit_once('@').ok_or_else(|| anyhow!("database URL has no user"))?;
        let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
        let (host, db) = loc.split_once('/').ok_or_else(|| anyhow!("database URL has no database"))?;
        let db = db.split('?').next().unwrap_or(db);
        let (host, port) = host.split_once(':').unwrap_or((host, "3306"));
        let dec = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
        let opts = mysql::OptsBuilder::new()
            .ip_or_hostname(Some(host.to_string()))
            .tcp_port(port.parse()?)
            .user(Some(dec(user)))
            .pass(Some(dec(pass)))
            .db_name(Some(db.to_string()))
            .prefer_socket(false)
            .tcp_connect_timeout(Some(std::time::Duration::from_secs(3)))
            .read_timeout(Some(std::time::Duration::from_secs(5)))
            .write_timeout(Some(std::time::Duration::from_secs(5)))
            .pool_opts(mysql::PoolOpts::default().with_constraints(mysql::PoolConstraints::new(1, 8).unwrap()));
        Ok(Db(mysql::Pool::new(opts)?))
    }
    pub fn conn(&self) -> Result<Conn> {
        Ok(self.0.try_get_conn(std::time::Duration::from_secs(2))?)
    }
}

/// Keep user data, ownership and proxy credentials on one committed version.
pub fn read_snapshot() -> TxOpts {
    TxOpts::default()
        .set_isolation_level(Some(mysql::IsolationLevel::RepeatableRead))
        .set_access_mode(Some(mysql::AccessMode::ReadOnly))
        .set_with_consistent_snapshot(true)
}

fn to_json(v: Sql, ty: ColumnType) -> Value {
    match v {
        Sql::NULL => Value::Null,
        Sql::Int(x) => Value::from(x),
        Sql::UInt(x) => Value::from(x),
        Sql::Float(x) => Value::from(x as f64),
        Sql::Double(x) => Value::from(x),
        Sql::Date(y, mo, d, h, mi, s, us) => Value::from(format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{us:06}")),
        Sql::Time(..) => Value::Null,
        Sql::Bytes(b) => {
            let s = String::from_utf8_lossy(&b).into_owned();
            match ty {
                ColumnType::MYSQL_TYPE_NEWDECIMAL | ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_LONGLONG => {
                    s.parse::<i64>().map(Value::from).unwrap_or_else(|_| Value::from(s))
                }
                _ => Value::from(s),
            }
        }
    }
}

/// Run a query and return rows as JSON objects keyed by column name.
pub fn rows<Q: Queryable>(c: &mut Q, sql: &str, p: Params) -> Result<Vec<Row>> {
    let found: Vec<mysql::Row> = c.exec(sql, p)?;
    Ok(found
        .into_iter()
        .map(|r| {
            let cols = r.columns();
            r.unwrap()
                .into_iter()
                .zip(cols.iter())
                .map(|(v, col)| (col.name_str().into_owned(), to_json(v, col.column_type())))
                .collect()
        })
        .collect())
}

pub fn one<Q: Queryable>(c: &mut Q, sql: &str, p: Params) -> Result<Option<Row>> {
    Ok(rows(c, sql, p)?.into_iter().next())
}

/// Execute and return (changed rows, last insert id).
pub fn exec<Q: Queryable>(c: &mut Q, sql: &str, p: Params) -> Result<(u64, u64)> {
    let r = c.exec_iter(sql, p)?;
    Ok((r.affected_rows(), r.last_insert_id().unwrap_or(0)))
}

/// A small sidecar table. It does not alter any Marzban table or trigger.
pub fn init_xray_queue(db: &Db) -> Result<()> {
    exec(&mut db.conn()?, "CREATE TABLE IF NOT EXISTS marzlite_xray_queue (user_id BIGINT PRIMARY KEY, email VARCHAR(96) NOT NULL, revision CHAR(36) NOT NULL, touched_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)) ENGINE=InnoDB", crate::p![])?;
    exec(&mut db.conn()?, "INSERT IGNORE INTO marzlite_xray_queue(user_id,email,revision) VALUES(0,'','')", crate::p![])?;
    Ok(())
}

/// Existing Marzban subscriptions have no immutable user ID. Accounts issued or
/// rotated by MarzLite keep a durable marker so they can never fall back to them.
pub fn init_subscription_state(db: &Db) -> Result<()> {
    exec(&mut db.conn()?, "CREATE TABLE IF NOT EXISTS marzlite_sub_bound_accounts (user_id BIGINT PRIMARY KEY) ENGINE=InnoDB", crate::p![])?;
    Ok(())
}

pub fn require_bound_sub<Q: Queryable>(c: &mut Q, id: i64) -> Result<()> {
    exec(c, "INSERT INTO marzlite_sub_bound_accounts(user_id) VALUES(?) ON DUPLICATE KEY UPDATE user_id=user_id", crate::p![id])?;
    Ok(())
}

pub fn lock_proxy_writes<Q: Queryable>(c: &mut Q) -> Result<()> {
    one(c, "SELECT user_id FROM marzlite_xray_queue WHERE user_id=0 FOR UPDATE", crate::p![])?
        .ok_or_else(|| anyhow!("proxy write lock is missing"))?;
    Ok(())
}

pub fn enqueue_xray<Q: Queryable>(c: &mut Q, id: i64, username: &str) -> Result<()> {
    let revision = uuid::Uuid::new_v4().to_string();
    exec(c, "INSERT INTO marzlite_xray_queue(user_id,email,revision) VALUES(?,?,?) ON DUPLICATE KEY UPDATE email=?, revision=?, touched_at=CURRENT_TIMESTAMP(6)",
        crate::p![id, format!("{id}.{username}"), &revision, format!("{id}.{username}"), &revision])?;
    Ok(())
}

pub fn enqueue_existing<Q: Queryable>(c: &mut Q, id: i64) -> Result<()> {
    let name = one(c, "SELECT username FROM users WHERE id=?", crate::p![id])?
        .and_then(|r| r.s("username").map(str::to_owned)).ok_or_else(|| anyhow!("user no longer exists"))?;
    enqueue_xray(c, id, &name)
}

pub trait RowExt {
    fn s(&self, k: &str) -> Option<&str>;
    fn i(&self, k: &str) -> Option<i64>;
    fn b(&self, k: &str) -> bool;
    fn v(&self, k: &str) -> Value;
}
impl RowExt for Row {
    fn s(&self, k: &str) -> Option<&str> {
        self.get(k).and_then(|v| v.as_str())
    }
    fn i(&self, k: &str) -> Option<i64> {
        self.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
    }
    fn b(&self, k: &str) -> bool {
        self.i(k).unwrap_or(0) != 0
    }
    fn v(&self, k: &str) -> Value {
        self.get(k).cloned().unwrap_or(Value::Null)
    }
}

pub fn now_str() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}
/// Parse a stored UTC datetime into a unix timestamp.
pub fn ts(s: &str) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(&s.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .map(|d| d.and_utc().timestamp())
}
