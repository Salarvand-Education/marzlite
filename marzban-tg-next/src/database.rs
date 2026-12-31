//! Which database to put in the backup, and how to dump MySQL.
use anyhow::Context;
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DEFAULT_CONTAINER: &str = "marzban-mysql-1";

#[derive(Clone)]
pub struct MysqlDump {
    pub user: String,
    password: String,
    pub host: String,
    pub port: u16,
    pub database: String,
    /// Run `mysqldump` inside this container; `None` runs the host's.
    pub container: Option<String>,
    /// The program started: `docker` or `mysqldump`.
    pub program: PathBuf,
    pub timeout: Duration,
}

impl fmt::Debug for MysqlDump {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "MysqlDump({}@{}:{}/{}, {:?})",
            self.user, self.host, self.port, self.database, self.container
        )
    }
}

#[derive(Clone, Debug)]
pub enum Database {
    Mysql(MysqlDump),
    Sqlite(PathBuf),
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| {
                s.get(i + 1..i + 3)
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .flatten();
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Database {
    /// From `SQLALCHEMY_DATABASE_URL`, as Marzban reads it. For MySQL the
    /// container is `BACKUP_MYSQL_CONTAINER` (`none` = the host's `mysqldump`),
    /// else `marzban-mysql-1` when `compose` runs a MySQL image.
    pub fn from_env(env: &HashMap<String, String>, compose: &str) -> anyhow::Result<Database> {
        // Errors must not quote the URL: it holds the password.
        let url = env
            .get("SQLALCHEMY_DATABASE_URL")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        let url = url.context("SQLALCHEMY_DATABASE_URL is not set")?;
        let (scheme, rest) = url
            .split_once("://")
            .context("SQLALCHEMY_DATABASE_URL is not a URL")?;
        let engine = scheme.split('+').next().unwrap_or(scheme);
        if engine == "sqlite" {
            let path = rest.strip_prefix('/').context("unsupported SQLite URL")?;
            return Ok(Database::Sqlite(PathBuf::from(path)));
        }
        anyhow::ensure!(
            engine == "mysql" || engine == "mariadb",
            "unsupported database in SQLALCHEMY_DATABASE_URL"
        );
        let rest = rest.split('?').next().unwrap_or(rest);
        let (auth, location) = rest.rsplit_once('@').context("database URL has no user")?;
        let (user, password) = auth.split_once(':').unwrap_or((auth, ""));
        let (server, database) = location
            .split_once('/')
            .context("database URL has no database name")?;
        let (host, port) = match server.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().context("bad port in database URL")?),
            None => (server, 3306),
        };
        let database = percent_decode(database);
        anyhow::ensure!(
            !database.is_empty()
                && database
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "unsupported database name"
        );
        let mysql_image = compose.lines().any(|l| {
            let l = l.trim();
            l.starts_with("image:")
                && (l.contains("mysql:") || l.contains("mariadb:") || l.ends_with("mysql"))
        });
        let container = match env.get("BACKUP_MYSQL_CONTAINER").map(|s| s.trim()) {
            Some("" | "none") => None,
            Some(name) => Some(name.to_string()),
            None => mysql_image.then(|| DEFAULT_CONTAINER.to_string()),
        };
        Ok(Database::Mysql(MysqlDump {
            user: percent_decode(user),
            password: percent_decode(password),
            host: host.to_string(),
            port,
            database,
            program: if container.is_some() {
                "docker".into()
            } else {
                "mysqldump".into()
            },
            container,
            timeout: Duration::from_secs(600),
        }))
    }
}

impl MysqlDump {
    /// The password travels in `MYSQL_PWD`, never on the command line.
    fn command(&self) -> Command {
        let mut c = Command::new(&self.program);
        if let Some(container) = &self.container {
            c.args(["exec", "-e", "MYSQL_PWD", container, "mysqldump"]);
        } else {
            c.arg("--protocol=TCP")
                .arg(format!("--host={}", self.host))
                .arg(format!("--port={}", self.port));
        }
        c.arg(format!("--user={}", self.user))
            .args([
                "--single-transaction",
                "--routines",
                "--triggers",
                "--no-tablespaces",
            ])
            .args([
                "--set-gtid-purged=OFF",
                "--default-character-set=utf8mb4",
                "--databases",
                &self.database,
            ])
            .env("MYSQL_PWD", &self.password)
            .stdin(Stdio::null());
        c
    }

    /// Write the dump to `to`. Fails unless `mysqldump` succeeds and the file
    /// ends with its completion marker, so a cut-off dump is never sent.
    pub fn dump(&self, to: &Path) -> anyhow::Result<()> {
        let mut errors = tempfile::tempfile()?;
        let out = File::create(to)?;
        let mut child = self
            .command()
            .stdout(out)
            .stderr(errors.try_clone()?)
            .spawn()
            .with_context(|| format!("could not start {}", self.program.display()))?;
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if started.elapsed() > self.timeout {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("mysqldump timed out");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        if !status.success() {
            let mut text = String::new();
            errors.seek(SeekFrom::Start(0))?;
            errors.take(4096).read_to_string(&mut text).ok();
            if !self.password.is_empty() {
                text = text.replace(&self.password, "***");
            }
            anyhow::bail!("mysqldump failed ({status}): {}", text.trim());
        }
        let mut f = File::open(to)?;
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(200)))?;
        let mut tail = Vec::new();
        f.read_to_end(&mut tail)?;
        anyhow::ensure!(
            String::from_utf8_lossy(&tail).contains("-- Dump completed"),
            "mysqldump output is incomplete"
        );
        Ok(())
    }
}
