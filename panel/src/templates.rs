//! User templates (Marzban's routers/user_template.py).
use crate::api::{Admin, App, Fail, Query};
use crate::db::{exec, one, rows, Conn, Row, RowExt, TxOpts};
use crate::p;
use crate::users::{ensure_inbound, ApiError};
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use mysql::prelude::Queryable;
use serde_json::{json, Map, Value};

type Res = Result<Json<Value>, Fail>;

fn fail(code: u16, m: &str) -> Fail {
    ApiError(code, m.into()).into()
}
fn sudo(a: &Admin) -> Result<(), Fail> {
    if a.sudo { Ok(()) } else { Err(fail(403, "You're not allowed")) }
}

fn view(app: &App, c: &mut Conn, t: &Row) -> anyhow::Result<Value> {
    let tags: Vec<String> = rows(c, "SELECT inbound_tag FROM template_inbounds_association WHERE user_template_id=?", p![t.i("id")])?
        .iter().filter_map(|r| r.s("inbound_tag").map(String::from)).collect();
    let mut inbounds: Map<String, Value> = Map::new();
    for (protocol, list) in app.xcfg().by_protocol() {
        let have: Vec<&Value> = list.as_array().into_iter().flatten().filter(|i| tags.iter().any(|x| i["tag"] == x.as_str())).map(|i| &i["tag"]).collect();
        if !have.is_empty() {
            inbounds.insert(protocol, json!(have));
        }
    }
    Ok(json!({"name": t.v("name"), "data_limit": t.v("data_limit"), "expire_duration": t.v("expire_duration"),
        "username_prefix": t.v("username_prefix"), "username_suffix": t.v("username_suffix"), "inbounds": inbounds, "id": t.v("id")}))
}

fn find(c: &mut Conn, id: i64) -> Result<Row, Fail> {
    one(c, "SELECT * FROM user_templates WHERE id=?", p![id])?.ok_or_else(|| fail(404, "User Template not found"))
}

fn nonnegative_int(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).or_else(|| {
        let n = v.as_f64()?;
        (n.fract() == 0.0 && n >= 0.0 && n < (i64::MAX as f64)).then_some(n as i64)
    }).filter(|n| *n >= 0)
}

fn validate(b: &Value) -> Result<(), Fail> {
    for k in ["data_limit", "expire_duration"] {
        if !b[k].is_null() && nonnegative_int(&b[k]).is_none() {
            return Err(fail(422, &format!("{k} can be 0 or greater")));
        }
    }
    if let Some(inbounds) = b.get("inbounds") {
        let Some(inbounds) = inbounds.as_object() else { return Err(fail(422, "inbounds must be an object")); };
        for (k, v) in inbounds {
            if !crate::xray_config::PROTOCOLS.contains(&k.as_str()) || !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)) {
                return Err(fail(422, "inbounds must map known protocols to lists of inbound names"));
            }
        }
    }
    for k in ["username_prefix", "username_suffix"] {
        if !b[k].is_null() && b[k].as_str().map_or(true, |s| s.is_empty() || s.chars().count() > 20) {
            return Err(fail(422, &format!("{k} must be 1 to 20 characters")));
        }
    }
    if b["name"].as_str().map_or(false, |n| n.chars().count() > 64) {
        return Err(fail(422, "name can be up to 64 characters"));
    }
    Ok(())
}

fn set_inbounds<Q: Queryable>(c: &mut Q, app: &App, id: i64, b: &Value) -> anyhow::Result<()> {
    exec(c, "DELETE FROM template_inbounds_association WHERE user_template_id=?", p![id])?;
    for tags in b["inbounds"].as_object().into_iter().flat_map(|m| m.values()) {
        for tag in tags.as_array().into_iter().flatten().filter_map(|t| t.as_str()) {
            if app.xcfg().inbounds.contains_key(tag) {
                ensure_inbound(c, tag)?;
                exec(c, "INSERT INTO template_inbounds_association(user_template_id,inbound_tag) VALUES(?,?)", p![id, tag])?;
            }
        }
    }
    Ok(())
}

fn name_taken(c: &mut Conn, name: &str, id: i64) -> anyhow::Result<bool> {
    Ok(one(c, "SELECT id FROM user_templates WHERE name=? AND id<>?", p![name, id])?.is_some())
}

async fn list(State(app): State<App>, _a: Admin, q: Query) -> Res {
    let mut c = app.db.conn()?;
    let num = |k: &str| q.get(k).and_then(|v| v.parse::<u64>().ok()).filter(|v| *v > 0);
    let sql = format!("SELECT * FROM user_templates ORDER BY id LIMIT {} OFFSET {}", num("limit").unwrap_or(u32::MAX as u64), num("offset").unwrap_or(0));
    let mut out = vec![];
    for t in rows(&mut c, &sql, p![])? {
        out.push(view(&app, &mut c, &t)?);
    }
    Ok(Json(json!(out)))
}

async fn read(State(app): State<App>, _a: Admin, Path(id): Path<i64>) -> Res {
    let mut c = app.db.conn()?;
    let t = find(&mut c, id)?;
    Ok(Json(view(&app, &mut c, &t)?))
}

async fn create(State(app): State<App>, a: Admin, Json(b): Json<Value>) -> Res {
    sudo(&a)?;
    validate(&b)?;
    let mut c = app.db.conn()?;
    let Some(name) = b["name"].as_str() else { return Err(fail(422, "name is required")) };
    if name_taken(&mut c, name, 0)? {
        return Err(fail(409, "Template by this name already exists"));
    }
    let mut tx = c.start_transaction(TxOpts::default())?;
    let (_, id) = exec(&mut tx, "INSERT INTO user_templates(name,data_limit,expire_duration,username_prefix,username_suffix) VALUES(?,?,?,?,?)",
        p![name, nonnegative_int(&b["data_limit"]).unwrap_or(0), nonnegative_int(&b["expire_duration"]).unwrap_or(0), b["username_prefix"].as_str(), b["username_suffix"].as_str()])?;
    set_inbounds(&mut tx, &app, id as i64, &b)?;
    tx.commit()?;
    let t = find(&mut c, id as i64)?;
    Ok(Json(view(&app, &mut c, &t)?))
}

async fn update(State(app): State<App>, a: Admin, Path(id): Path<i64>, Json(b): Json<Value>) -> Res {
    sudo(&a)?;
    validate(&b)?;
    let mut c = app.db.conn()?;
    find(&mut c, id)?;
    if let Some(name) = b["name"].as_str() {
        if name_taken(&mut c, name, id)? {
            return Err(fail(409, "Template by this name already exists"));
        }
    }
    let mut tx = c.start_transaction(TxOpts::default())?;
    exec(&mut tx, "UPDATE user_templates SET name=COALESCE(?,name), data_limit=COALESCE(?,data_limit), expire_duration=COALESCE(?,expire_duration), username_prefix=COALESCE(?,username_prefix), username_suffix=COALESCE(?,username_suffix) WHERE id=?",
        p![b["name"].as_str(), nonnegative_int(&b["data_limit"]), nonnegative_int(&b["expire_duration"]), b["username_prefix"].as_str(), b["username_suffix"].as_str(), id])?;
    if b["inbounds"].as_object().map_or(false, |m| !m.is_empty()) {
        set_inbounds(&mut tx, &app, id, &b)?;
    }
    tx.commit()?;
    let t = find(&mut c, id)?;
    Ok(Json(view(&app, &mut c, &t)?))
}

async fn remove(State(app): State<App>, a: Admin, Path(id): Path<i64>) -> Res {
    sudo(&a)?;
    let mut c = app.db.conn()?;
    find(&mut c, id)?;
    exec(&mut c, "DELETE FROM template_inbounds_association WHERE user_template_id=?", p![id])?;
    exec(&mut c, "DELETE FROM user_templates WHERE id=?", p![id])?;
    Ok(Json(Value::Null))
}

pub fn router() -> Router<App> {
    Router::new()
        .route("/api/user_template", get(list).post(create))
        .route("/api/user_template/{id}", get(read).put(update).delete(remove))
}
