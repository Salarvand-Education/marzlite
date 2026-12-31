//! Zip the panel data and send it to a Telegram chat, on a cron schedule.
use crate::api::BotApi;
use crate::config::BackupConfig;
use crate::database::{Database, MysqlDump};
use crate::format::esc;
use anyhow::Context;
use chrono::Local;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zip::write::SimpleFileOptions;

/// Telegram bots can upload at most 50 MB.
pub const PART_SIZE: u64 = 49 * 1024 * 1024;

/// What goes into the archive. Paths are stored without the leading `/`, so
/// `unzip backup.zip -d /` puts them back.
#[derive(Clone, Debug)]
pub struct BackupPlan {
    /// Files or directories.
    pub paths: Vec<PathBuf>,
    /// The panel database. MySQL is dumped to
    /// `<data dir>/mysql/db-backup/<name>.sql` (the AC-Lover layout); SQLite
    /// gets a consistent snapshot under its own path.
    pub database: Database,
    /// Where the data lives; the MySQL dump is stored below it.
    pub data_dir: PathBuf,
    /// File or directory names to leave out, anywhere in the tree.
    pub exclude: Vec<String>,
    pub part_size: u64,
    /// Shown in the caption, e.g. the server's name or IP.
    pub server_label: String,
}

impl BackupPlan {
    /// Marzban's layout, as the AC-Lover script packs it: the app and data
    /// directories without the Xray binary and the raw MySQL files.
    pub fn marzban(app_dir: &Path, data_dir: &Path, database: Database) -> Self {
        let server_label = std::fs::read_to_string("/etc/hostname")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        BackupPlan {
            paths: vec![app_dir.to_path_buf(), data_dir.to_path_buf()],
            database,
            data_dir: data_dir.to_path_buf(),
            exclude: ["xray-core", "mysql", "backup"].map(String::from).to_vec(),
            part_size: PART_SIZE,
            server_label,
        }
    }
}

#[derive(Debug, Default)]
pub struct Archive {
    pub files: usize,
    /// Paths that could not be read (the backup still goes out).
    pub skipped: Vec<String>,
}

fn entry_name(path: &Path) -> String {
    let parts: Vec<_> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n.to_string_lossy()),
            _ => None,
        })
        .collect();
    parts.join("/")
}

/// Consistent copy of a database that is being written to.
fn snapshot(db: &Path, to: &Path) -> anyhow::Result<()> {
    use rusqlite::{Connection, OpenFlags};
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    c.busy_timeout(Duration::from_secs(30))?;
    c.execute(
        "VACUUM INTO ?1",
        [to.to_str().context("non UTF-8 temp path")?],
    )?;
    Ok(())
}

fn mysql_entry(plan: &BackupPlan, m: &MysqlDump) -> String {
    format!(
        "{}/mysql/db-backup/{}.sql",
        entry_name(&plan.data_dir),
        m.database
    )
}

/// Write the zip to `out`. A database that cannot be dumped is an error;
/// a missing optional file is ignored.
pub fn build(plan: &BackupPlan, out: &Path) -> anyhow::Result<Archive> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut zip = zip::ZipWriter::new(opts.open(out)?);
    let mut done = Archive::default();
    let tmp = tempfile::tempdir()?;
    let copy = tmp.path().join("database");
    // Live SQLite files are replaced by the snapshot.
    let mut live: Vec<PathBuf> = Vec::new();
    match &plan.database {
        Database::Mysql(m) => {
            m.dump(&copy)?;
            add_file(&mut zip, &copy, &mysql_entry(plan, m)).context("could not add the dump")?;
        }
        Database::Sqlite(db) => {
            snapshot(db, &copy).with_context(|| format!("could not snapshot {}", db.display()))?;
            add_file(&mut zip, &copy, &entry_name(db))
                .with_context(|| format!("could not add {}", db.display()))?;
            live.extend(["", "-wal", "-shm", "-journal"].map(|suffix| {
                let mut p = db.clone().into_os_string();
                p.push(suffix);
                PathBuf::from(p)
            }));
        }
    }
    done.files += 1;

    let mut stack: Vec<PathBuf> = plan.paths.iter().rev().cloned().collect();
    while let Some(path) = stack.pop() {
        if live.contains(&path) || path == out {
            continue;
        }
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                done.skipped.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        if meta.is_dir() {
            match std::fs::read_dir(&path) {
                Ok(entries) => {
                    let mut children: Vec<PathBuf> = entries
                        .filter_map(Result::ok)
                        .filter(|e| !plan.exclude.iter().any(|x| e.file_name() == x.as_str()))
                        .map(|e| e.path())
                        .collect();
                    children.sort();
                    stack.extend(children.into_iter().rev());
                }
                Err(e) => done.skipped.push(format!("{}: {e}", path.display())),
            }
        } else if path.is_file() {
            // Includes symlinks to files (certificates); linked directories
            // are not followed, so there are no loops.
            match File::open(&path) {
                Ok(_) => {
                    add_file(&mut zip, &path, &entry_name(&path))?;
                    done.files += 1;
                }
                Err(e) => done.skipped.push(format!("{}: {e}", path.display())),
            }
        }
    }
    zip.finish()?.flush()?;
    Ok(done)
}

fn add_file(zip: &mut zip::ZipWriter<File>, from: &Path, name: &str) -> anyhow::Result<()> {
    let mut f = File::open(from)?;
    let large = f.metadata()?.len() >= u32::MAX as u64;
    let opts = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(large)
        .unix_permissions(0o600);
    zip.start_file(name, opts)?;
    std::io::copy(&mut f, zip)?;
    Ok(())
}

pub struct Backup {
    cfg: BackupConfig,
    plan: BackupPlan,
    api: BotApi,
}

impl Backup {
    pub fn new(cfg: BackupConfig, plan: BackupPlan) -> anyhow::Result<Self> {
        anyhow::ensure!(plan.part_size > 0, "part size must be positive");
        let api = BotApi::new(&cfg.api_base, cfg.token.clone(), cfg.proxy_url.as_deref())?;
        Ok(Backup { cfg, plan, api })
    }

    /// Build the archive and send it, split into parts if needed. On failure an
    /// error message is sent to the same chat, and the error is returned.
    pub async fn run_once(&self) -> anyhow::Result<Archive> {
        let result = self.send_archive().await;
        if let Err(e) = &result {
            let text = format!(
                "⚠️ <b>Backup failed</b>\n<code>{}</code>",
                esc(&crate::format::clip(&format!("{e:#}"), 1000))
            );
            if let Err(e2) = self.api.send(self.cfg.chat_id, &text, None).await {
                tracing::error!("could not report backup failure: {e2}");
            }
        }
        result
    }

    async fn send_archive(&self) -> anyhow::Result<Archive> {
        let tmp = tempfile::tempdir()?;
        let out = tmp.path().join("backup.zip");
        let (plan, path) = (self.plan.clone(), out.clone());
        let done = tokio::task::spawn_blocking(move || build(&plan, &path)).await??;

        let now = Local::now();
        let base = format!("backup_{}.zip", now.format("%Y%m%d_%H%M%S"));
        let size = std::fs::metadata(&out)?.len();
        let parts = size.div_ceil(self.plan.part_size).max(1);
        let mut file = File::open(&out)?;
        for part in 1..=parts {
            let mut data = Vec::new();
            (&mut file)
                .take(self.plan.part_size)
                .read_to_end(&mut data)?;
            let name = if parts == 1 {
                base.clone()
            } else {
                format!("{base}.{part:03}")
            };
            let mut caption = format!(
                "📦 <b>Backup Information</b>\n🌐 <b>Server</b>: <code>{}</code>\n📁 <b>File</b>: <code>{name}</code>\n\
                 ⏰ <b>Time</b>: <code>{}</code>",
                esc(&self.plan.server_label),
                now.format("%Y-%m-%d %H:%M:%S %:z")
            );
            if parts > 1 {
                caption.push_str(&format!(
                    "\n🧩 Part {part}/{parts}. Join: <code>cat {base}.* &gt; {base}</code>"
                ));
            }
            if !done.skipped.is_empty() {
                caption.push_str(&format!(
                    "\n⚠️ {} files could not be read",
                    done.skipped.len()
                ));
            }
            self.api
                .send_document(self.cfg.chat_id, &name, &data, &caption)
                .await
                .with_context(|| format!("sending part {part}/{parts}"))?;
        }
        Ok(done)
    }

    /// Run at every time the schedule matches (server local time). Never
    /// returns unless the schedule can never match.
    pub async fn run(&self) -> anyhow::Result<()> {
        loop {
            let next = self
                .cfg
                .schedule
                .next_after(Local::now().naive_local())
                .context("BACKUP_CRON_SCHEDULE never matches")?;
            // Short sleeps, so a clock change cannot stall the schedule.
            loop {
                let left = (next - Local::now().naive_local()).num_milliseconds();
                if left <= 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(left.min(30_000) as u64)).await;
            }
            match self.run_once().await {
                Ok(a) => tracing::info!(
                    "backup sent ({} files, {} skipped)",
                    a.files,
                    a.skipped.len()
                ),
                Err(e) => tracing::error!("backup failed: {e:#}"),
            }
        }
    }
}
