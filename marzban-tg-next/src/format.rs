//! Text formatting and input parsing, matching Marzban's bot.
use crate::panel::{Status, User};
use chrono::{DateTime, Local, Months, NaiveDate, TimeZone};

pub const GB: i64 = 1024 * 1024 * 1024;
const DAY: i64 = 86_400;

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Cut to at most `max` characters.
pub fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

pub fn size(bytes: i64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = bytes.unsigned_abs() as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{}{:.2} {}", if bytes < 0 { "-" } else { "" }, v, UNITS[i])
}

pub fn limit(v: Option<i64>) -> String {
    v.filter(|&v| v > 0)
        .map(size)
        .unwrap_or_else(|| "Unlimited".into())
}

fn local(ts: i64) -> Option<DateTime<Local>> {
    Local.timestamp_opt(ts, 0).single()
}

pub fn date(ts: Option<i64>) -> String {
    ts.and_then(local)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "Never".into())
}

pub fn datetime(ts: Option<i64>) -> String {
    ts.and_then(local)
        .map(|d| d.format("%H:%M:%S %Y-%m-%d").to_string())
        .unwrap_or_else(|| "Never".into())
}

pub fn relative(ts: i64, now: i64) -> String {
    let d = (ts - now).abs();
    let (n, unit) = if d >= DAY {
        (d / DAY, "days")
    } else if d >= 3600 {
        (d / 3600, "hours")
    } else if d >= 60 {
        (d / 60, "minutes")
    } else {
        return if ts < now {
            "just now".into()
        } else {
            "very soon".into()
        };
    };
    if ts < now {
        format!("about <code>{n}</code> {unit} ago")
    } else {
        format!("in about <code>{n}</code> {unit}")
    }
}

pub fn status_icon(s: Status) -> &'static str {
    match s {
        Status::Active => "✅",
        Status::Disabled => "❌",
        Status::Limited => "🪫",
        Status::Expired => "🕰",
        Status::OnHold => "🔌",
    }
}

fn summary(u: &User, now: i64) -> String {
    let left = u
        .data_limit
        .map(|l| size(l - u.used_traffic))
        .unwrap_or_else(|| "-".into());
    let expiry = if u.status == Status::OnHold {
        format!(
            "⏰ <b>On Hold Duration:</b> <code>{} days</code> (auto start at <code>{}</code>)",
            u.on_hold_expire_duration.unwrap_or(0) / DAY,
            u.on_hold_timeout
                .map(|t| date(Some(t)))
                .unwrap_or_else(|| "-".into())
        )
    } else {
        format!(
            "📅 <b>Expiry Date:</b> <code>{}</code> ({})",
            date(u.expire),
            u.expire
                .map(|e| relative(e, now))
                .unwrap_or_else(|| "-".into())
        )
    };
    format!(
        "{} <b>Status:</b> <code>{}</code>\n\n🔤 <b>Username:</b> <code>{}</code>\n\n\
         🔋 <b>Data limit:</b> <code>{}</code>\n📶 <b>Data Used:</b> <code>{}</code> (<code>{left}</code> left)\n{expiry}",
        status_icon(u.status),
        u.status.as_str(),
        esc(&u.username),
        limit(u.data_limit),
        size(u.used_traffic),
    )
}

fn sub_line(u: &User) -> String {
    let url = esc(&u.subscription_url);
    format!("🚀 <b><a href=\"{url}\">Subscription</a>:</b> <code>{url}</code>")
}

pub fn user_info(u: &User, now: i64) -> String {
    let ago = |t: Option<i64>| t.map(|t| relative(t, now)).unwrap_or_else(|| "-".into());
    format!(
        "{}\n\n🔌 <b>Online at:</b> {}\n🔄 <b>Subscription updated at:</b> {}\n\
         📱 <b>Subscription last agent:</b> <blockquote>{}</blockquote>\n\n\
         📝 <b>Note:</b> <blockquote expandable>{}</blockquote>\n👨‍💻 <b>Admin:</b> <code>{}</code>\n{}",
        summary(u, now),
        ago(u.online_at),
        ago(u.sub_updated_at),
        esc(&clip(u.sub_last_user_agent.as_deref().unwrap_or("-"), 200)),
        esc(&clip(u.note.as_deref().filter(|n| !n.is_empty()).unwrap_or("empty"), 500)),
        esc(u.admin.as_deref().unwrap_or("-")),
        sub_line(u)
    )
}

/// Short card used as a QR caption (Telegram captions are limited to 1024).
pub fn qr_caption(u: &User, now: i64) -> String {
    format!("{}\n{}", summary(u, now), sub_line(u))
}

/// The public `/usage` answer.
pub fn usage(u: &User, now: i64) -> String {
    format!(
        "┌─{} <b>Status:</b> <code>{}</code>\n│          └─<b>Username:</b> <code>{}</code>\n│\n\
         ├─🔋 <b>Data limit:</b> <code>{}</code>\n│          └─<b>Data Used:</b> <code>{}</code>\n│\n\
         └─📅 <b>Expiry Date:</b> <code>{}</code>\n            └─<b>Days left:</b> <code>{}</code>",
        status_icon(u.status),
        u.status.as_str(),
        esc(&u.username),
        limit(u.data_limit),
        size(u.used_traffic),
        date(u.expire),
        u.expire.map(|e| ((e - now).div_euclid(DAY)).to_string()).unwrap_or_else(|| "-".into()),
    )
}

/// 3 to 32 of `a-z A-Z 0-9 - _ @ .`
pub fn valid_username(s: &str) -> bool {
    (3..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_@.".contains(&b))
}

/// `user7` + 2 -> `user9`; `user` + 2 -> `user3`; index 0 is unchanged.
pub fn bulk_name(base: &str, i: u64) -> String {
    if i == 0 {
        return base.to_string();
    }
    let prefix = base.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = &base[prefix.len()..];
    match digits.parse::<u64>() {
        Ok(n) => format!("{prefix}{:0w$}", n.saturating_add(i), w = digits.len()),
        Err(_) => format!("{base}{}", i + 1),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    Days(u32),
    Months(u32),
}

impl Span {
    /// `3d`, `2m` (1 to 3 digits, not zero).
    pub fn parse(s: &str) -> Option<Span> {
        let s = s.trim();
        let unit = s.chars().last()?;
        let n = &s[..s.len() - unit.len_utf8()];
        if n.is_empty() || n.len() > 3 || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = n.parse().ok().filter(|&n| n > 0)?;
        match unit {
            'd' | 'D' => Some(Span::Days(n)),
            'm' | 'M' => Some(Span::Months(n)),
            _ => None,
        }
    }
    /// Length for on-hold durations (a month is 30 days).
    pub fn seconds(self) -> i64 {
        match self {
            Span::Days(n) => n as i64 * DAY,
            Span::Months(n) => n as i64 * 30 * DAY,
        }
    }
}

/// 23:59:59 local on the day of `now`.
pub fn end_of_today(now: i64) -> i64 {
    local(now)
        .and_then(|d| d.date_naive().and_hms_opt(23, 59, 59))
        .and_then(|d| Local.from_local_datetime(&d).earliest())
        .map(|d| d.timestamp())
        .unwrap_or(now)
}

/// An expiry typed by the admin: `0` (never), `3d`, `2m` or `YYYY-MM-DD`.
pub fn parse_expiry(s: &str, now: i64) -> Result<Option<i64>, &'static str> {
    const BAD: &str = "Date is not in any of valid formats.";
    let s = s.trim();
    if s == "0" {
        return Ok(None);
    }
    let today = end_of_today(now);
    let ts = match Span::parse(s) {
        Some(Span::Days(n)) => today + n as i64 * DAY,
        Some(Span::Months(n)) => local(today)
            .and_then(|d| d.checked_add_months(Months::new(n)))
            .ok_or(BAD)?
            .timestamp(),
        None => {
            let d = NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| BAD)?;
            let d = d.and_hms_opt(23, 59, 59).ok_or(BAD)?;
            Local
                .from_local_datetime(&d)
                .earliest()
                .ok_or(BAD)?
                .timestamp()
        }
    };
    if ts < today {
        return Err("Expire date must be greater than today.");
    }
    Ok(Some(ts))
}

/// Gigabytes typed by the admin. `allow_negative` for bulk changes.
pub fn parse_gb(s: &str, allow_negative: bool) -> Option<i64> {
    let v: f64 = s.trim().parse().ok()?;
    if !v.is_finite() || v.abs() > 1e7 || (v < 0.0 && !allow_negative) {
        return None;
    }
    Some((v * GB as f64) as i64)
}
