mod common;
use common::*;
use marzlite_tg::backup::{build, Backup, BackupPlan};
use marzlite_tg::config::{parse_env, BackupConfig, TelegramConfig};
use marzlite_tg::cron::Schedule;
use marzlite_tg::Database;
use std::io::{Cursor, Read};
use std::path::Path;

fn fixture(root: &Path) -> BackupPlan {
    let (app, data) = (root.join("opt/marzban"), root.join("var/lib/marzban"));
    for d in [
        app.clone(),
        data.join("certs/a"),
        data.join("xray-core"),
        data.join("mysql"),
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(app.join(".env"), "X=1").unwrap();
    std::fs::write(data.join("xray_config.json"), "{}").unwrap();
    std::fs::write(data.join("certs/a/fullchain.pem"), "cert").unwrap();
    std::fs::write(data.join("xray-core/xray"), "binary").unwrap();
    std::fs::write(data.join("mysql/ibdata"), "raw").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&data, data.join("loop")).unwrap();
    let mut plan = BackupPlan::marzban(&app, &data, Database::Sqlite(data.join("db.sqlite3")));
    plan.server_label = "test".into();
    plan
}

fn db_path(plan: &BackupPlan) -> std::path::PathBuf {
    match &plan.database {
        Database::Sqlite(p) => p.clone(),
        Database::Mysql(_) => panic!("not sqlite"),
    }
}

fn open_zip(bytes: Vec<u8>) -> zip::ZipArchive<Cursor<Vec<u8>>> {
    zip::ZipArchive::new(Cursor::new(bytes)).unwrap()
}

#[tokio::test]
async fn sends_a_consistent_archive_even_in_parts() {
    let dir = tempfile::tempdir().unwrap();
    let mut plan = fixture(dir.path());
    // A live WAL database with an uncommitted write in flight.
    let db = rusqlite::Connection::open(db_path(&plan)).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE u(n); INSERT INTO u VALUES (1); BEGIN; INSERT INTO u VALUES (2);")
        .unwrap();
    plan.part_size = 300;
    let tg = MockTelegram::start().await;
    let done = Backup::new(tg.backup_config(), plan)
        .unwrap()
        .run_once()
        .await
        .unwrap();
    assert_eq!((done.files, done.skipped.len()), (4, 0));
    let calls = tg.take();
    assert!(calls.len() > 2);
    assert!(calls
        .iter()
        .all(|c| c.method == "sendDocument" && c.chat() == ADMIN));
    assert!(calls[0].file.as_ref().unwrap().0.ends_with(".zip.001"));
    let joined: Vec<u8> = calls
        .iter()
        .flat_map(|c| c.file.clone().unwrap().1)
        .collect();
    let mut z = open_zip(joined);
    let mut names: Vec<String> = z.file_names().map(String::from).collect();
    names.sort();
    let ends: Vec<bool> = [
        "opt/marzban/.env",
        "certs/a/fullchain.pem",
        "var/lib/marzban/db.sqlite3",
        "xray_config.json",
    ]
    .iter()
    .map(|w| names.iter().any(|n| n.ends_with(w)))
    .collect();
    assert!(ends.iter().all(|&e| e) && names.len() == 4, "{names:?}");
    let mut bytes = Vec::new();
    let name = names.iter().find(|n| n.ends_with("db.sqlite3")).unwrap();
    z.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
    let copy = dir.path().join("restored.db");
    std::fs::write(&copy, bytes).unwrap();
    let n: i64 = rusqlite::Connection::open(copy)
        .unwrap()
        .query_row("SELECT count(*) FROM u", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "only committed rows");
}

#[tokio::test]
async fn failure_is_reported_to_the_chat() {
    let dir = tempfile::tempdir().unwrap();
    let plan = fixture(dir.path()); // no database file
    let tg = MockTelegram::start().await;
    assert!(Backup::new(tg.backup_config(), plan)
        .unwrap()
        .run_once()
        .await
        .is_err());
    let c = tg.take();
    assert_eq!(c.len(), 1);
    assert!(c[0].text().contains("Backup failed"));
}

#[tokio::test]
async fn errors_never_contain_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let plan = fixture(dir.path());
    rusqlite::Connection::open(db_path(&plan))
        .unwrap()
        .execute_batch("CREATE TABLE t(x)")
        .unwrap();
    let tg = MockTelegram::start().await;
    let mut cfg = tg.backup_config();
    cfg.api_base = "http://127.0.0.1:1".into();
    assert!(!format!("{cfg:?}").contains("SECRET"));
    let e = Backup::new(cfg, plan)
        .unwrap()
        .run_once()
        .await
        .unwrap_err();
    assert!(!format!("{e:#} {e:?}").contains("SECRET"), "{e:?}");
}

#[test]
fn zip_is_private_and_skips_itself() {
    let dir = tempfile::tempdir().unwrap();
    let plan = fixture(dir.path());
    rusqlite::Connection::open(db_path(&plan))
        .unwrap()
        .execute_batch("CREATE TABLE t(x)")
        .unwrap();
    let out = dir.path().join("var/lib/marzban/out.zip");
    assert_eq!(build(&plan, &out).unwrap().files, 4);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&out).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn settings_match_marzban_env() {
    let env = parse_env(
        "# c\nTELEGRAM_API_TOKEN = \"t\"\nTELEGRAM_ADMIN_ID=1, 2\nBACKUP_SERVICE_ENABLED=true\n\
         BACKUP_TELEGRAM_CHAT_ID=\"-5\"\nBACKUP_CRON_SCHEDULE=\"0 */1 * * *\"\n",
    );
    assert_eq!(
        TelegramConfig::from_env(&env).unwrap().unwrap().admin_ids,
        [1, 2]
    );
    let b = BackupConfig::from_env(&env).unwrap().unwrap();
    assert_eq!(b.chat_id, -5);
    assert_eq!(
        b.schedule.next_after(Default::default()),
        "0 * * * *"
            .parse::<Schedule>()
            .unwrap()
            .next_after(Default::default())
    );
    assert!(TelegramConfig::from_env(&parse_env("")).unwrap().is_none());
    assert!(BackupConfig::from_env(&parse_env("")).unwrap().is_none());
}

#[test]
fn cron_times() {
    let at = |s: &str| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
    let next = |e: &str, from: &str| e.parse::<Schedule>().unwrap().next_after(at(from));
    assert_eq!(
        next("0 */1 * * *", "2026-12-31 23:00:00"),
        Some(at("2027-01-01 00:00:00"))
    );
    assert_eq!(
        next("*/15 * * * *", "2026-01-01 10:14:59"),
        Some(at("2026-01-01 10:15:00"))
    );
    assert_eq!(
        next("30 6 * * 7", "2026-12-31 00:00:00"),
        Some(at("2027-01-03 06:30:00"))
    );
    assert_eq!(
        next("0 0 29 2 *", "2026-01-01 00:00:00"),
        Some(at("2028-02-29 00:00:00"))
    );
    assert_eq!(next("0 0 31 2 *", "2026-01-01 00:00:00"), None);
    for bad in ["", "60 * * * *", "* * * *", "*/0 * * * *", "5-1 * * * *"] {
        assert!(bad.parse::<Schedule>().is_err(), "{bad}");
    }
}

const MARZBAN_URL: &str = "mysql+pymysql://root:p%40ss-SECRET@127.0.0.1/marzban";

fn mysql(extra: &[(&str, &str)], compose: &str) -> marzlite_tg::MysqlDump {
    let mut env = parse_env(&format!("SQLALCHEMY_DATABASE_URL=\"{MARZBAN_URL}\""));
    env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    match Database::from_env(&env, compose).unwrap() {
        Database::Mysql(m) => m,
        Database::Sqlite(_) => panic!("not mysql"),
    }
}

#[test]
fn database_url_is_read_like_marzban() {
    let m = mysql(&[], "services:\n  mysql:\n    image: mysql:latest\n");
    assert_eq!(
        (m.user.as_str(), m.port, m.database.as_str()),
        ("root", 3306, "marzban")
    );
    assert_eq!(m.container.as_deref(), Some("marzban-mysql-1"));
    assert!(!format!("{m:?}").contains("SECRET"));
    assert_eq!(mysql(&[], "image: nginx").container, None);
    assert_eq!(
        mysql(&[("BACKUP_MYSQL_CONTAINER", "db")], "")
            .container
            .as_deref(),
        Some("db")
    );
    let e = Database::from_env(
        &parse_env("SQLALCHEMY_DATABASE_URL=postgres://u:SECRET@h/d"),
        "",
    )
    .unwrap_err();
    assert!(!e.to_string().contains("SECRET"));
}

/// A stand-in for `docker` that records its arguments.
#[cfg(unix)]
fn fake_docker(dir: &Path, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("docker");
    let script = format!(
        "#!/bin/sh\necho \"$@\" > '{}/args'\n{body}\n",
        dir.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn mysql_dump_lands_in_the_ac_lover_layout() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = mysql(&[("BACKUP_MYSQL_CONTAINER", "marzban-mysql-1")], "");
    m.program = fake_docker(
        dir.path(),
        "echo \"-- pw=$MYSQL_PWD\"; echo '-- Dump completed on now'",
    );
    let mut plan = fixture(dir.path());
    plan.database = Database::Mysql(m.clone());
    let out = dir.path().join("out.zip");
    build(&plan, &out).unwrap();
    let mut z = open_zip(std::fs::read(&out).unwrap());
    let name: String = z
        .file_names()
        .find(|n| n.ends_with("var/lib/marzban/mysql/db-backup/marzban.sql"))
        .unwrap()
        .into();
    let mut sql = String::new();
    z.by_name(&name).unwrap().read_to_string(&mut sql).unwrap();
    assert!(
        sql.contains("pw=p@ss-SECRET"),
        "password reaches mysqldump through the environment"
    );
    assert!(
        !z.file_names().any(|n| n.ends_with("ibdata")),
        "raw MySQL files stay out"
    );
    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    assert!(
        args.starts_with("exec -e MYSQL_PWD marzban-mysql-1 mysqldump --user=root")
            && !args.contains("SECRET")
    );

    // A failing or cut-off dump is an error, and never shows the password.
    for body in [
        "echo \"denied for $MYSQL_PWD\" >&2; exit 2",
        "echo 'CREATE TABLE half'",
    ] {
        m.program = fake_docker(dir.path(), body);
        plan.database = Database::Mysql(m.clone());
        let e = format!("{:#}", build(&plan, &out).unwrap_err());
        assert!(!e.contains("SECRET"), "{e}");
    }
}
