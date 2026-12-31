//! Standalone backup, for system cron or as a service.
use marzlite_tg::{backup, config, BackupConfig, Database};
use std::path::PathBuf;

const HELP: &str =
    "marzlite-backup [--once] [--out FILE] [--env FILE] [--app-dir DIR] [--data-dir DIR] 

  (no flag)  send on BACKUP_CRON_SCHEDULE until stopped
  --once     send one backup now and exit (use this from system cron)
  --out      only write the zip to FILE; nothing is sent

Defaults: --env /opt/marzban/.env --app-dir /opt/marzban --data-dir /var/lib/marzban
The database comes from SQLALCHEMY_DATABASE_URL (MySQL is dumped, SQLite copied).
MySQL in Docker: BACKUP_MYSQL_CONTAINER (default marzban-mysql-1, `none` = local mysqldump).";

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().init();
    let (mut once, mut out) = (false, None);
    let mut env_file = PathBuf::from("/opt/marzban/.env");
    let mut app_dir = PathBuf::from("/opt/marzban");
    let mut data_dir = PathBuf::from("/var/lib/marzban");
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || {
            args.next()
                .map(PathBuf::from)
                .ok_or_else(|| anyhow::anyhow!("{a} needs a value"))
        };
        match a.as_str() {
            "--once" => once = true,
            "--out" => out = Some(value()?),
            "--env" => env_file = value()?,
            "--app-dir" => app_dir = value()?,
            "--data-dir" => data_dir = value()?,
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            _ => anyhow::bail!("unknown argument {a}\n{HELP}"),
        }
    }
    let env = config::load_env(&env_file)?;
    let compose = std::fs::read_to_string(app_dir.join("docker-compose.yml")).unwrap_or_default();
    let database = Database::from_env(&env, &compose)?;
    let plan = backup::BackupPlan::marzban(&app_dir, &data_dir, database);
    if let Some(out) = out {
        let a = backup::build(&plan, &out)?;
        println!(
            "{} files written to {}, {} skipped",
            a.files,
            out.display(),
            a.skipped.len()
        );
        return Ok(());
    }
    let Some(cfg) = BackupConfig::from_env(&env)? else {
        anyhow::bail!("BACKUP_SERVICE_ENABLED is not true");
    };
    let service = backup::Backup::new(cfg, plan)?;
    if once {
        service.run_once().await?;
        Ok(())
    } else {
        service.run().await
    }
}
