//! Five-field cron expressions (`min hour day month weekday`).
use chrono::{Datelike, Duration, NaiveDateTime, Timelike};
use std::str::FromStr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    minute: u64,
    hour: u64,
    day: u64,
    month: u64,
    weekday: u64,
    day_any: bool,
    weekday_any: bool,
}

fn field(s: &str, min: u32, max: u32) -> anyhow::Result<u64> {
    let bad = || anyhow::anyhow!("invalid cron field `{s}`");
    let mut bits = 0u64;
    for part in s.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().map_err(|_| bad())?),
            None => (part, 1),
        };
        let (a, b) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?)
        } else {
            let a: u32 = range.parse().map_err(|_| bad())?;
            (a, if part.contains('/') { max } else { a })
        };
        if step == 0 || a < min || b > max || a > b {
            return Err(bad());
        }
        for v in (a..=b).step_by(step as usize) {
            bits |= 1 << v;
        }
    }
    Ok(bits)
}

impl FromStr for Schedule {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<Self> {
        let f: Vec<&str> = s.split_whitespace().collect();
        anyhow::ensure!(f.len() == 5, "cron expression needs 5 fields, got `{s}`");
        let mut weekday = field(f[4], 0, 7)?;
        if weekday & (1 << 7) != 0 {
            weekday |= 1; // 7 is Sunday too
        }
        Ok(Schedule {
            minute: field(f[0], 0, 59)?,
            hour: field(f[1], 0, 23)?,
            day: field(f[2], 1, 31)?,
            month: field(f[3], 1, 12)?,
            weekday,
            day_any: f[2].starts_with('*'),
            weekday_any: f[4].starts_with('*'),
        })
    }
}

impl Schedule {
    fn day_matches(&self, t: NaiveDateTime) -> bool {
        let dom = self.day & (1 << t.day()) != 0;
        let dow = self.weekday & (1 << t.weekday().num_days_from_sunday()) != 0;
        // Standard cron: if both are restricted, either one matches.
        let day = if !self.day_any && !self.weekday_any {
            dom || dow
        } else {
            dom && dow
        };
        day && self.month & (1 << t.month()) != 0
    }

    /// The first matching minute strictly after `after`. `None` if the
    /// expression never matches (e.g. 31 February).
    pub fn next_after(&self, after: NaiveDateTime) -> Option<NaiveDateTime> {
        let mut t = after.with_second(0)?.with_nanosecond(0)? + Duration::minutes(1);
        let limit = after + Duration::days(366 * 5);
        while t < limit {
            if !self.day_matches(t) {
                t = t.date().succ_opt()?.and_hms_opt(0, 0, 0)?;
            } else if self.hour & (1 << t.hour()) == 0 {
                t = t.with_minute(0)? + Duration::hours(1);
            } else if self.minute & (1 << t.minute()) == 0 {
                t += Duration::minutes(1);
            } else {
                return Some(t);
            }
        }
        None
    }
}
