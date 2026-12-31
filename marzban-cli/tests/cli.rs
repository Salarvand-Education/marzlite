use clap::Parser;
use marzlite_cli::*;
use std::collections::{HashMap, VecDeque};

#[derive(Default)]
struct Mem {
    admins: Vec<Admin>,
    users: Vec<User>,
    log: Vec<String>,
    change: Option<AdminChange>,
    new: Option<NewAdmin>,
}

impl Core for Mem {
    fn admins(
        &mut self,
        _: Option<usize>,
        _: Option<usize>,
        _: Option<&str>,
    ) -> anyhow::Result<Vec<Admin>> {
        Ok(self.admins.clone())
    }
    fn admin(&mut self, u: &str) -> anyhow::Result<Option<Admin>> {
        Ok(self.admins.iter().find(|a| a.username == u).cloned())
    }
    fn create_admin(&mut self, n: NewAdmin) -> anyhow::Result<()> {
        self.log.push(format!("create {}", n.username));
        self.admins.push(Admin {
            username: n.username.clone(),
            is_sudo: n.is_sudo,
            ..Default::default()
        });
        self.new = Some(n);
        Ok(())
    }
    fn update_admin(&mut self, u: &str, c: AdminChange) -> anyhow::Result<()> {
        self.log.push(format!("update {u}"));
        self.change = Some(c);
        Ok(())
    }
    fn delete_admin(&mut self, u: &str) -> anyhow::Result<()> {
        self.log.push(format!("delete {u}"));
        Ok(())
    }
    fn users(&mut self, f: &UserFilter) -> anyhow::Result<Vec<User>> {
        self.log
            .push(format!("users {:?} {:?}", f.status, f.admins));
        Ok(self.users.clone())
    }
    fn user(&mut self, u: &str) -> anyhow::Result<Option<User>> {
        Ok(self.users.iter().find(|x| x.username == u).cloned())
    }
    fn set_owner(&mut self, u: &str, a: &str) -> anyhow::Result<()> {
        self.log.push(format!("owner {u} {a}"));
        Ok(())
    }
    fn adopt_orphans(&mut self, a: &str) -> anyhow::Result<u64> {
        self.log.push(format!("adopt {a}"));
        Ok(2)
    }
    fn subscription_url(&mut self, u: &str) -> anyhow::Result<String> {
        Ok(format!("https://x.test/sub/{u}"))
    }
    fn subscription_config(&mut self, _: &str, _: ConfigFormat, _: bool) -> anyhow::Result<String> {
        Ok("CONFIG".into())
    }
}

#[derive(Default)]
struct Script {
    input: VecDeque<String>,
    env: Option<String>,
    out: String,
}

impl Term for Script {
    fn say(&mut self, l: &str) {
        self.out.push_str(l);
        self.out.push('\n');
    }
    fn ask(&mut self, _: &str) -> anyhow::Result<String> {
        self.input
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("no input"))
    }
    fn secret(&mut self, p: &str) -> anyhow::Result<String> {
        self.ask(p)
    }
    fn env_password(&mut self) -> Option<String> {
        self.env.clone()
    }
}

fn go(
    core: &mut Mem,
    args: &str,
    input: &[&str],
    env_pw: Option<&str>,
) -> (Script, anyhow::Result<()>) {
    let cli =
        Cli::try_parse_from(std::iter::once("marzban-cli").chain(args.split_whitespace())).unwrap();
    let mut t = Script {
        input: input.iter().map(|s| s.to_string()).collect(),
        env: env_pw.map(String::from),
        ..Default::default()
    };
    let env = HashMap::from([
        ("SUDO_USERNAME".into(), "root".into()),
        ("SUDO_PASSWORD".into(), "s3cret".into()),
    ]);
    let r = run(cli, core, &mut t, &env);
    (t, r)
}

fn with_admin() -> Mem {
    Mem {
        admins: vec![Admin {
            username: "boss".into(),
            is_sudo: true,
            discord_webhook: Some("https://discord.com/api/webhooks/SECRET".into()),
            ..Default::default()
        }],
        users: vec![User {
            id: 1,
            username: "u1".into(),
            owner: Some("boss".into()),
            status: "active".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn create_interactive_and_scripted() {
    let mut m = with_admin();
    let (t, r) = go(
        &mut m,
        "admin create",
        &["neo", "y", "pw1", "pw1", "42", ""],
        None,
    );
    r.unwrap();
    let n = m.new.take().unwrap();
    assert_eq!(
        (n.is_sudo, n.telegram_id, n.password.as_str()),
        (true, Some(42), "pw1")
    );
    assert!(!t.out.contains("pw1"));
    go(&mut m, "admin create -u bot --sudo", &[], Some("envpw"))
        .1
        .unwrap();
    assert!(m.new.as_ref().unwrap().is_sudo);
    assert!(
        go(&mut m, "admin create -u x", &["n", "a", "b"], None)
            .1
            .is_err(),
        "passwords differ"
    );
    assert!(
        go(&mut m, "admin create -u boss", &[], Some("p"))
            .1
            .is_err(),
        "duplicate"
    );
    assert!(go(&mut m, "admin create -u y --tg=-5", &[], Some("p"))
        .1
        .is_err());
    assert_eq!(m.log, ["create neo", "create bot"]);
}

#[test]
fn update_reset_delete() {
    let mut m = with_admin();
    go(&mut m, "admin update -u boss", &["", "", "0", ""], None)
        .1
        .unwrap();
    let c = m.change.take().unwrap();
    assert!(c.password.is_none() && c.is_sudo.is_none() && c.discord_webhook.is_none());
    assert_eq!(c.telegram_id, Some(None));
    go(
        &mut m,
        "admin reset-password -u boss",
        &["new", "new"],
        None,
    )
    .1
    .unwrap();
    assert_eq!(m.change.take().unwrap().password.as_deref(), Some("new"));
    assert!(go(&mut m, "admin reset-password -u ghost", &[], Some("p"))
        .1
        .is_err());
    assert!(
        go(&mut m, "admin delete -u boss", &[""], None).1.is_err(),
        "default is no"
    );
    go(&mut m, "admin delete -u boss -y", &[], None).1.unwrap();
    assert_eq!(m.log, ["update boss", "update boss", "delete boss"]);
}

#[test]
fn import_owner_lists_and_subscription() {
    let mut m = with_admin();
    let (t, r) = go(&mut m, "admin import-from-env", &[], None);
    r.unwrap();
    assert!(t.out.contains("2 users") && !t.out.contains("s3cret"));
    let (t, _) = go(&mut m, "admin list", &[], None);
    assert!(t.out.contains("boss") && !t.out.contains("SECRET"));
    assert!(
        go(&mut m, "user set-owner -u u1 --owner root", &["n"], None)
            .1
            .is_err()
    );
    go(&mut m, "user set-owner -u u1 --admin root -y", &[], None)
        .1
        .unwrap();
    let (t, _) = go(&mut m, "user list --status on_hold --owner boss", &[], None);
    assert!(t.out.contains("Unlimited"));
    assert_eq!(
        go(&mut m, "subscription get-link -u u1", &[], None).0.out,
        "https://x.test/sub/u1\n"
    );
    assert!(go(&mut m, "subscription get-link -u nobody", &[], None)
        .1
        .is_err());
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("c.json");
    go(
        &mut m,
        &format!("subscription get-config -u u1 -f clash -o {}", f.display()),
        &[],
        None,
    )
    .1
    .unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "CONFIG");
    assert!(m
        .log
        .iter()
        .any(|l| l == "users Some(\"on_hold\") [\"boss\"]"));
}
