//! `marzban-cli` for the Rust panel: `admin`, `user` and `subscription`
//! commands with Marzban 0.8.4's names and flags.
mod core;
mod term;

pub use crate::core::*;
pub use clap::Parser;
pub use term::{Term, Terminal};

use anyhow::{bail, Context};
use clap::{Subcommand, ValueEnum};
use std::io::Write;
use std::path::PathBuf;

/// Password for non-interactive `admin create` / `admin reset-password`.
pub const PASSWORD_ENV: &str = "MARZBAN_ADMIN_PASSWORD";

#[derive(Parser)]
#[command(name = "marzban-cli", arg_required_else_help = true)]
pub struct Cli {
    #[command(subcommand)]
    command: Group,
}

#[derive(Subcommand)]
enum Group {
    /// Manage admins
    #[command(subcommand)]
    Admin(AdminCmd),
    /// List users and change their owner
    #[command(subcommand)]
    User(UserCmd),
    /// Subscription links and configs
    #[command(subcommand)]
    Subscription(SubCmd),
}

#[derive(Subcommand)]
enum AdminCmd {
    /// Show admins
    List {
        #[arg(short, long)]
        offset: Option<usize>,
        #[arg(short, long)]
        limit: Option<usize>,
        /// Search by username
        #[arg(short, long)]
        username: Option<String>,
    },
    /// Create an admin. Password: prompted, or MARZBAN_ADMIN_PASSWORD
    Create {
        #[arg(short, long)]
        username: Option<String>,
        #[arg(long, overrides_with = "no_sudo")]
        sudo: bool,
        #[arg(long)]
        no_sudo: bool,
        /// 0 for none
        #[arg(long, visible_alias = "tg")]
        telegram_id: Option<String>,
        #[arg(long, visible_alias = "dc")]
        discord_webhook: Option<String>,
    },
    /// Edit an admin interactively (Enter keeps a value)
    Update {
        #[arg(short, long)]
        username: Option<String>,
    },
    /// Set a new password and sign the admin out. Prompted, or MARZBAN_ADMIN_PASSWORD
    ResetPassword {
        #[arg(short, long)]
        username: Option<String>,
    },
    /// Delete an admin
    Delete {
        #[arg(short, long)]
        username: Option<String>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Create or sync the sudo admin from SUDO_USERNAME / SUDO_PASSWORD
    ImportFromEnv {
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum UserCmd {
    /// Show users
    List {
        #[arg(short, long)]
        offset: Option<usize>,
        #[arg(short, long)]
        limit: Option<usize>,
        #[arg(short, long)]
        username: Vec<String>,
        /// Search by username or note
        #[arg(short, long)]
        search: Option<String>,
        #[arg(long)]
        status: Option<StatusArg>,
        #[arg(long, visible_alias = "owner")]
        admin: Vec<String>,
    },
    /// Transfer a user to another admin
    SetOwner {
        #[arg(short, long)]
        username: Option<String>,
        #[arg(long, visible_alias = "owner")]
        admin: Option<String>,
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum SubCmd {
    /// Print a user's subscription link
    GetLink {
        #[arg(short, long)]
        username: Option<String>,
    },
    /// Generate a subscription config
    GetConfig {
        #[arg(short, long)]
        username: Option<String>,
        #[arg(short, long)]
        format: Option<FormatArg>,
        /// Write to a file (readable only by you)
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        base64: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum StatusArg {
    Active,
    Disabled,
    Limited,
    Expired,
    #[value(name = "on_hold")]
    OnHold,
}

#[derive(Clone, Copy, ValueEnum)]
enum FormatArg {
    V2ray,
    Clash,
}

/// Run a parsed command and exit. `env` holds the panel's `.env` (for
/// `import-from-env`). Parse first (`Cli::parse_from`), so `--help` and typos
/// don't need a database.
pub fn execute(cli: Cli, core: &mut dyn Core, env: &std::collections::HashMap<String, String>) -> ! {
    match run(cli, core, &mut Terminal, env) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            eprintln!("{}", safe(&format!("{e:#}")));
            std::process::exit(1)
        }
    }
}

/// Strip control characters, so stored text cannot drive the terminal.
fn safe(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}

fn size(bytes: i64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = bytes.max(0) as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.2} {}", UNITS[i])
}

fn date(ts: Option<i64>, format: &str) -> String {
    ts.and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|d| d.with_timezone(&chrono::Local).format(format).to_string())
        .unwrap_or_else(|| "-".into())
}

fn table(term: &mut dyn Term, head: &[&str], rows: Vec<Vec<String>>) {
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .map(|r| r.iter().map(|c| safe(c).replace('\n', " ")).collect())
        .collect();
    let mut width: Vec<usize> = head.iter().map(|h| h.chars().count()).collect();
    for r in &rows {
        for (w, c) in width.iter_mut().zip(r) {
            *w = (*w).max(c.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let s: Vec<String> = cells
            .iter()
            .zip(&width)
            .map(|(c, &w)| format!("{c:<w$}"))
            .collect();
        s.join("  ").trim_end().to_string()
    };
    term.say(&line(head.to_vec()));
    for r in &rows {
        term.say(&line(r.iter().map(String::as_str).collect()));
    }
}

/// A value from a flag, else asked for.
fn required(term: &mut dyn Term, given: Option<String>, label: &str) -> anyhow::Result<String> {
    let v = match given {
        Some(v) => v,
        None => term.ask(&format!("{label}: "))?,
    };
    let v = v.trim().to_string();
    if v.is_empty() {
        bail!("{label} is required");
    }
    Ok(v)
}

fn confirm(term: &mut dyn Term, question: &str, default: bool) -> anyhow::Result<bool> {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        match term
            .ask(&format!("{question} {hint}: "))?
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => term.say("Please answer y or n."),
        }
    }
}

/// `0` or empty clears.
fn telegram_id(s: &str) -> anyhow::Result<Option<i64>> {
    let s = s.trim();
    if s.is_empty() || s == "0" {
        return Ok(None);
    }
    s.parse()
        .ok()
        .filter(|&v: &i64| v > 0)
        .map(Some)
        .context("Telegram ID must be a positive integer")
}

fn webhook(s: &str) -> anyhow::Result<Option<String>> {
    let s = s.trim();
    if s.is_empty() || s == "0" {
        return Ok(None);
    }
    if !s.starts_with("https://discord.com/api/webhooks/") {
        bail!("Discord webhook must start with 'https://discord.com/api/webhooks/'");
    }
    Ok(Some(s.to_string()))
}

/// From the environment, else typed twice without echo.
fn new_password(term: &mut dyn Term) -> anyhow::Result<String> {
    if let Some(p) = term.env_password() {
        return Ok(p);
    }
    let p = term.secret("Password: ")?;
    if p.is_empty() {
        bail!("Password is required");
    }
    if term.secret("Repeat for confirmation: ")? != p {
        bail!("The two entered values do not match");
    }
    Ok(p)
}

fn existing(core: &mut dyn Core, username: &str) -> anyhow::Result<Admin> {
    core.admin(username)?
        .with_context(|| format!("There's no admin with username \"{username}\"!"))
}

pub fn run(
    cli: Cli,
    core: &mut dyn Core,
    term: &mut dyn Term,
    env: &std::collections::HashMap<String, String>,
) -> anyhow::Result<()> {
    match cli.command {
        Group::Admin(c) => admin(c, core, term, env),
        Group::User(c) => user(c, core, term),
        Group::Subscription(c) => subscription(c, core, term),
    }
}

fn admin(
    c: AdminCmd,
    core: &mut dyn Core,
    term: &mut dyn Term,
    env: &std::collections::HashMap<String, String>,
) -> anyhow::Result<()> {
    match c {
        AdminCmd::List {
            offset,
            limit,
            username,
        } => {
            let rows = core
                .admins(offset, limit, username.as_deref())?
                .into_iter()
                .map(|a| {
                    vec![
                        a.username,
                        size(a.usage),
                        size(a.reset_usage),
                        size(a.users_usage),
                        if a.is_sudo { "yes" } else { "no" }.into(),
                        date(a.created_at, "%d %B %Y, %H:%M:%S"),
                        a.telegram_id
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "-".into()),
                        // The webhook URL is a credential: only say whether it is set.
                        if a.discord_webhook.is_some() {
                            "set"
                        } else {
                            "-"
                        }
                        .into(),
                    ]
                })
                .collect();
            let head = [
                "Username",
                "Usage",
                "Reseted usage",
                "Users Usage",
                "Is sudo",
                "Created at",
                "Telegram ID",
                "Discord Webhook",
            ];
            table(term, &head, rows);
        }
        AdminCmd::Create {
            username,
            sudo,
            no_sudo,
            telegram_id: tg,
            discord_webhook,
        } => {
            let username = required(term, username, "Username")?;
            // Scripted use (password from the environment) never prompts.
            let ask = term.env_password().is_none();
            if core.admin(&username)?.is_some() {
                bail!("Admin \"{username}\" already exists!");
            }
            let is_sudo = if sudo || no_sudo || !ask {
                sudo
            } else {
                confirm(term, "Is sudo", false)?
            };
            let password = new_password(term)?;
            let tg = match tg {
                Some(v) => v,
                None if ask => term.ask("Telegram ID (empty for none): ")?,
                None => String::new(),
            };
            let dc = match discord_webhook {
                Some(v) => v,
                None if ask => term.ask("Discord webhook (empty for none): ")?,
                None => String::new(),
            };
            core.create_admin(NewAdmin {
                username: username.clone(),
                password,
                is_sudo,
                telegram_id: telegram_id(&tg)?,
                discord_webhook: webhook(&dc)?,
            })?;
            term.say(&format!(
                "Admin \"{}\" created successfully.",
                safe(&username)
            ));
        }
        AdminCmd::Update { username } => {
            let username = required(term, username, "Username")?;
            let a = existing(core, &username)?;
            term.say(&format!(
                "Editing \"{}\". Just press \"Enter\" to leave each field unchanged.",
                safe(&username)
            ));
            let is_sudo = confirm(term, "Is sudo", a.is_sudo)?;
            let password = term.secret("New password: ")?;
            if !password.is_empty() && term.secret("Repeat for confirmation: ")? != password {
                bail!("The two entered values do not match");
            }
            let tg = term.ask("Telegram ID (Enter 0 to clear current value): ")?;
            let dc = term.ask("Discord webhook (Enter 0 to clear current value): ")?;
            let change = AdminChange {
                password: (!password.is_empty()).then_some(password),
                is_sudo: (is_sudo != a.is_sudo).then_some(is_sudo),
                telegram_id: if tg.trim().is_empty() {
                    None
                } else {
                    Some(telegram_id(&tg)?)
                },
                discord_webhook: if dc.trim().is_empty() {
                    None
                } else {
                    Some(webhook(&dc)?)
                },
            };
            core.update_admin(&username, change)?;
            term.say(&format!(
                "Admin \"{}\" updated successfully.",
                safe(&username)
            ));
        }
        AdminCmd::ResetPassword { username } => {
            let username = required(term, username, "Username")?;
            existing(core, &username)?;
            let password = new_password(term)?;
            core.update_admin(
                &username,
                AdminChange {
                    password: Some(password),
                    ..Default::default()
                },
            )?;
            term.say(&format!("Password of \"{}\" changed.", safe(&username)));
        }
        AdminCmd::Delete { username, yes } => {
            let username = required(term, username, "Username")?;
            existing(core, &username)?;
            if !yes
                && !confirm(
                    term,
                    &format!("Are you sure about deleting \"{}\"?", safe(&username)),
                    false,
                )?
            {
                bail!("Operation aborted!");
            }
            core.delete_admin(&username)?;
            term.say(&format!("\"{}\" deleted successfully.", safe(&username)));
        }
        AdminCmd::ImportFromEnv { yes } => {
            let get = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
            let (Some(username), Some(password)) = (get("SUDO_USERNAME"), get("SUDO_PASSWORD"))
            else {
                bail!("Make sure both SUDO_USERNAME and SUDO_PASSWORD are set in the env file or environment.");
            };
            if core.admin(&username)?.is_some() {
                let q = format!(
                    "Admin \"{}\" already exists. Do you want to sync it with env?",
                    safe(&username)
                );
                if !yes && !confirm(term, &q, false)? {
                    bail!("Aborted.");
                }
                let change = AdminChange {
                    password: Some(password),
                    is_sudo: Some(true),
                    ..Default::default()
                };
                core.update_admin(&username, change)?;
            } else {
                core.create_admin(NewAdmin {
                    username: username.clone(),
                    password,
                    is_sudo: true,
                    ..Default::default()
                })?;
            }
            let n = core.adopt_orphans(&username)?;
            let name = safe(&username);
            term.say(&format!(
                "Admin \"{name}\" imported successfully.\n{n} users' admin_id set to the {name}'s id.\n\
                 You must delete SUDO_USERNAME and SUDO_PASSWORD from your env file now."
            ));
        }
    }
    Ok(())
}

fn user(c: UserCmd, core: &mut dyn Core, term: &mut dyn Term) -> anyhow::Result<()> {
    match c {
        UserCmd::List {
            offset,
            limit,
            username,
            search,
            status,
            admin,
        } => {
            let filter = UserFilter {
                offset,
                limit,
                usernames: username,
                search,
                status: status.map(|s| {
                    match s {
                        StatusArg::Active => "active",
                        StatusArg::Disabled => "disabled",
                        StatusArg::Limited => "limited",
                        StatusArg::Expired => "expired",
                        StatusArg::OnHold => "on_hold",
                    }
                    .to_string()
                }),
                admins: admin,
            };
            let rows = core
                .users(&filter)?
                .into_iter()
                .map(|u| {
                    vec![
                        u.id.to_string(),
                        u.username,
                        u.status,
                        size(u.used_traffic),
                        u.data_limit
                            .filter(|&l| l > 0)
                            .map(size)
                            .unwrap_or_else(|| "Unlimited".into()),
                        u.reset_strategy,
                        date(u.expire, "%d %B %Y"),
                        u.owner.unwrap_or_default(),
                    ]
                })
                .collect();
            let head = [
                "ID",
                "Username",
                "Status",
                "Used traffic",
                "Data limit",
                "Reset strategy",
                "Expires at",
                "Owner",
            ];
            table(term, &head, rows);
        }
        UserCmd::SetOwner {
            username,
            admin,
            yes,
        } => {
            let username = required(term, username, "Username")?;
            let admin = required(term, admin, "Admin")?;
            let u = core
                .user(&username)?
                .with_context(|| format!("User \"{username}\" not found."))?;
            core.admin(&admin)?
                .with_context(|| format!("Admin \"{admin}\" not found."))?;
            if let Some(current) = &u.owner {
                let q = format!(
                    "{}'s current owner is \"{}\". Are you sure about transferring its ownership to \"{}\"?",
                    safe(&username),
                    safe(current),
                    safe(&admin)
                );
                if !yes && !confirm(term, &q, false)? {
                    bail!("Aborted.");
                }
            }
            core.set_owner(&username, &admin)?;
            term.say(&format!(
                "{}'s owner successfully set to \"{}\".",
                safe(&username),
                safe(&admin)
            ));
        }
    }
    Ok(())
}

fn subscription(c: SubCmd, core: &mut dyn Core, term: &mut dyn Term) -> anyhow::Result<()> {
    let find = |core: &mut dyn Core, term: &mut dyn Term, username| -> anyhow::Result<String> {
        let username = required(term, username, "Username")?;
        core.user(&username)?
            .with_context(|| format!("User \"{username}\" not found!"))?;
        Ok(username)
    };
    match c {
        SubCmd::GetLink { username } => {
            let username = find(core, term, username)?;
            let url = core.subscription_url(&username)?;
            term.say(&safe(&url));
        }
        SubCmd::GetConfig {
            username,
            format,
            output,
            base64,
        } => {
            let username = find(core, term, username)?;
            let format = match format {
                Some(FormatArg::V2ray) => ConfigFormat::V2ray,
                Some(FormatArg::Clash) => ConfigFormat::Clash,
                None => match term.ask("Format (v2ray, clash): ")?.trim() {
                    "v2ray" => ConfigFormat::V2ray,
                    "clash" => ConfigFormat::Clash,
                    _ => bail!("Format must be v2ray or clash"),
                },
            };
            let config = core.subscription_config(&username, format, base64)?;
            match output {
                // The file holds the user's keys.
                Some(path) => {
                    let mut o = std::fs::OpenOptions::new();
                    o.write(true).create(true).truncate(true);
                    #[cfg(unix)]
                    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
                    o.open(&path)
                        .and_then(|mut f| f.write_all(config.as_bytes()))
                        .with_context(|| format!("could not write {}", path.display()))?;
                    term.say(&format!("Saved to \"{}\".", path.display()));
                }
                None => term.say(&safe(&config)),
            }
        }
    }
    Ok(())
}
