//! Reseller billing: the delete hook and `/api/billing`. Logic is in marzlite-billing.
use crate::api::{Admin, App, Fail};
use crate::users::ApiError;
use axum::extract::{Path, RawQuery, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use std::sync::atomic::{AtomicBool, Ordering};

static BILL_ON_DELETE: AtomicBool = AtomicBool::new(false);

/// `BILL_CURRENT_USAGE_ON_DELETE`, off unless set.
pub fn set_bill_current_usage_on_delete(on: bool) {
    BILL_ON_DELETE.store(on, Ordering::Relaxed);
}

/// Runs first inside `users::delete`'s transaction.
pub fn before_delete<Q: mysql::prelude::Queryable>(tx: &mut Q, user_id: i64) -> anyhow::Result<()> {
    if BILL_ON_DELETE.load(Ordering::Relaxed) {
        marzlite_billing::record_current_usage(tx, user_id)?;
    }
    Ok(())
}

fn fail(code: u16, msg: &str) -> Fail {
    ApiError(code, msg.into()).into()
}

/// `name` None: sudo gets every admin, a reseller gets only themselves.
fn build(app: &App, admin: &Admin, name: Option<&str>, query: Option<&str>) -> Result<Response, Fail> {
    let target = match name {
        Some(n) if !admin.sudo && n != admin.username => return Err(fail(403, "You're not allowed")),
        Some(n) => Some(n),
        None if admin.sudo => None,
        None => Some(admin.username.as_str()),
    };
    let mut c = app.db.conn()?;
    let id = if !admin.sudo {
        Some(admin.id.ok_or_else(|| fail(403, "You're not allowed"))?)
    } else { match target {
        Some(n) => {
            let row = crate::db::one(&mut c, "SELECT id FROM admins WHERE username=?", crate::p![n])?;
            Some(row.and_then(|r| r["id"].as_i64()).ok_or_else(|| fail(404, "Admin not found"))?)
        }
        None => None,
    }};
    let report = marzlite_billing::report(c.as_mut(), id)?;
    Ok(if query.is_some_and(|q| q.split('&').any(|p| p == "format=csv")) {
        let head = [(CONTENT_TYPE, "text/csv; charset=utf-8"), (CONTENT_DISPOSITION, "attachment; filename=\"billing.csv\"")];
        let report = if name.is_some() { report } else { report.summary() };
        (head, report.to_csv()).into_response()
    } else if name.is_some() {
        Json(report).into_response()
    } else {
        Json(report.summary()).into_response()
    })
}

async fn all(State(app): State<App>, admin: Admin, RawQuery(q): RawQuery) -> Result<Response, Fail> {
    build(&app, &admin, None, q.as_deref())
}
async fn one_admin(State(app): State<App>, admin: Admin, Path(name): Path<String>, RawQuery(q): RawQuery) -> Result<Response, Fail> {
    build(&app, &admin, Some(&name), q.as_deref())
}

pub fn router() -> Router<App> {
    Router::new().route("/api/billing", get(all)).route("/api/billing/{admin}", get(one_admin))
}
