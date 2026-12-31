//! Reseller (admin) billing report over Marzban's own tables. Read-only apart
//! from [`record_current_usage`], which runs inside the panel's delete
//! transaction when `BILL_CURRENT_USAGE_ON_DELETE` is on.
//!
//! Two independent figures per admin:
//! * **counter**: `admins.users_usage` (added to by usage recording) plus the
//!   values saved in `admin_usage_logs` by admin usage resets. Deleting or
//!   resetting a user never lowers it. Bill periods on the difference between
//!   two reports.
//! * **itemised**: per user, from `users`, `user_usage_logs` and
//!   `user_deletions`. A user deleted while the setting is off loses their
//!   current (un-reset) usage here.

use anyhow::Result;
use mysql::prelude::Queryable;
use mysql::{Conn, TxOpts};
use serde::Serialize;
use std::collections::BTreeMap;

/// Call first inside the delete transaction, only when the setting is on.
/// Locks the user row, so no traffic can be recorded between read and delete.
/// Earlier resets are not written here: Marzban's `save_user_traffic_reseted`
/// trigger records those, so nothing is counted twice.
pub fn record_current_usage<Q: Queryable>(tx: &mut Q, user_id: i64) -> Result<()> {
    let row: Option<(Option<i64>, Option<i64>)> =
        tx.exec_first("SELECT admin_id, used_traffic FROM users WHERE id=? FOR UPDATE", (user_id,))?;
    if let Some((admin_id, Some(used))) = row {
        if used > 0 {
            tx.exec_drop("INSERT INTO user_deletions (user_id, admin_id, used_traffic) VALUES (?,?,?)", (user_id, admin_id, used))?;
        }
    }
    Ok(())
}

/// All amounts are bytes.
#[derive(Debug, Default, Serialize, PartialEq)]
pub struct UserBill {
    pub user_id: i64,
    /// None for deleted users: Marzban keeps no name for them.
    pub username: Option<String>,
    pub deleted: bool,
    pub deleted_at: Option<String>,
    /// Usage not yet reset (live users only).
    pub current: i64,
    /// Usage from earlier resets.
    pub resets: i64,
    /// Current usage recorded at deletion time.
    pub at_delete: i64,
    pub total: i64,
}

#[derive(Debug, Default, Serialize)]
pub struct AdminBill {
    /// None for users with no owner.
    pub admin_id: Option<i64>,
    /// None when the admin account no longer exists.
    pub username: Option<String>,
    pub counter: i64,
    pub counter_since_reset: i64,
    pub counter_before_resets: i64,
    pub itemised: i64,
    pub live_users: usize,
    pub live_total: i64,
    pub deleted_users: usize,
    pub deleted_total: i64,
    pub users: Vec<UserBill>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    /// Database time the report was taken, UTC.
    pub generated_at: String,
    pub admins: Vec<AdminBill>,
}

/// `only` limits the report to one admin id. Reads one consistent snapshot.
pub fn report(c: &mut Conn, only: Option<i64>) -> Result<Report> {
    let mut tx = c.start_transaction(TxOpts::default().set_with_consistent_snapshot(true))?;
    let generated_at: String = tx.query_first("SELECT CAST(UTC_TIMESTAMP() AS CHAR)")?.unwrap_or_default();
    let mut admins: BTreeMap<Option<i64>, AdminBill> = BTreeMap::new();
    let mut users: BTreeMap<(Option<i64>, i64), UserBill> = BTreeMap::new();
    let wanted = |id: Option<i64>| only.is_none() || only == id;

    let rows: Vec<(i64, String, i64, i64)> = tx.query(
        "SELECT a.id, a.username, CAST(COALESCE(a.users_usage,0) AS SIGNED), \
         CAST(COALESCE((SELECT SUM(used_traffic_at_reset) FROM admin_usage_logs l WHERE l.admin_id=a.id),0) AS SIGNED) \
         FROM admins a",
    )?;
    for (id, name, since, before) in rows {
        if wanted(Some(id)) {
            admins.insert(Some(id), AdminBill {
                admin_id: Some(id),
                username: Some(name),
                counter: since + before,
                counter_since_reset: since,
                counter_before_resets: before,
                ..Default::default()
            });
        }
    }

    let live: Vec<(i64, Option<i64>, String, i64, i64)> = tx.query(
        "SELECT u.id, u.admin_id, u.username, CAST(COALESCE(u.used_traffic,0) AS SIGNED), \
         CAST(COALESCE((SELECT SUM(used_traffic_at_reset) FROM user_usage_logs l WHERE l.user_id=u.id),0) AS SIGNED) \
         FROM users u",
    )?;
    for (id, admin, name, current, resets) in live {
        if wanted(admin) {
            users.insert((admin, id), UserBill { user_id: id, username: Some(name), current, resets, total: current + resets, ..Default::default() });
        }
    }

    let gone: Vec<(i64, Option<i64>, i64, i64, Option<String>)> = tx.query(
        "SELECT user_id, admin_id, CAST(COALESCE(SUM(used_traffic),0) AS SIGNED), \
         CAST(COALESCE(SUM(reseted_usage),0) AS SIGNED), CAST(MAX(deleted_at) AS CHAR) \
         FROM user_deletions WHERE user_id IS NOT NULL GROUP BY user_id, admin_id",
    )?;
    for (id, admin, at_delete, resets, when) in gone {
        if wanted(admin) {
            let u = users.entry((admin, id)).or_insert_with(|| UserBill { user_id: id, deleted: true, ..Default::default() });
            u.deleted_at = when;
            u.at_delete += at_delete;
            u.resets += resets;
            u.total += at_delete + resets;
        }
    }
    tx.commit()?;

    for ((admin, _), u) in users {
        let a = admins.entry(admin).or_insert_with(|| AdminBill { admin_id: admin, ..Default::default() });
        a.itemised += u.total;
        if u.deleted {
            a.deleted_users += 1;
            a.deleted_total += u.total;
        } else {
            a.live_users += 1;
            a.live_total += u.total;
        }
        a.users.push(u);
    }
    Ok(Report { generated_at, admins: admins.into_values().collect() })
}

/// Quote a CSV text cell and stop spreadsheets reading it as a formula.
fn cell(s: &str) -> String {
    let guard = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) { "'" } else { "" };
    format!("\"{guard}{}\"", s.replace('"', "\"\""))
}

impl Report {
    /// Drop per-user rows (the summary view).
    pub fn summary(mut self) -> Self {
        self.admins.iter_mut().for_each(|a| a.users.clear());
        self
    }

    /// One row per user, then one `total` row per admin carrying the counter.
    /// A total row's `user_id` column holds the admin id.
    pub fn to_csv(&self) -> String {
        let mut out = String::from("row,admin,user_id,username,deleted_at,current_bytes,reset_bytes,at_delete_bytes,total_bytes,counter_bytes,generated_at_utc\n");
        for a in &self.admins {
            let admin = cell(a.username.as_deref().unwrap_or(""));
            for u in &a.users {
                out += &format!(
                    "user,{admin},{},{},{},{},{},{},{},,{}\n",
                    u.user_id,
                    cell(u.username.as_deref().unwrap_or("")),
                    u.deleted_at.as_deref().unwrap_or(""),
                    u.current, u.resets, u.at_delete, u.total, self.generated_at
                );
            }
            let id = a.admin_id.map(|i| i.to_string()).unwrap_or_default();
            out += &format!("total,{admin},{id},,,,,,{},{},{}\n", a.itemised, a.counter, self.generated_at);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_is_safe_and_totals() {
        let r = Report {
            generated_at: "t".into(),
            admins: vec![AdminBill {
                username: Some("=a\"b".into()),
                itemised: 7,
                counter: 9,
                users: vec![UserBill { user_id: 1, current: 3, resets: 4, total: 7, ..Default::default() }],
                ..Default::default()
            }],
        };
        let csv = r.to_csv();
        assert!(csv.contains("user,\"'=a\"\"b\",1,\"\",,3,4,0,7,,t"));
        assert!(csv.contains("total,\"'=a\"\"b\",,,,,,,7,9,t"));
        assert!(r.summary().admins[0].users.is_empty());
    }
}
