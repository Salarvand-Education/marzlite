use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use marzlite_notify::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Log = Arc<Mutex<Vec<(String, Option<String>, Value)>>>;

/// `/bad` always fails; `/limit` rate-limits the first request.
async fn server() -> (String, Log) {
    let log: Log = Default::default();
    let l = log.clone();
    let app = Router::new().route(
        "/{name}",
        post(
            move |axum::extract::Path(name): axum::extract::Path<String>,
                  h: HeaderMap,
                  Json(body): Json<Value>| {
                let log = l.clone();
                async move {
                    let secret = h
                        .get("x-webhook-secret")
                        .map(|v| v.to_str().unwrap().to_string());
                    let mut log = log.lock().unwrap();
                    let first = !log.iter().any(|e| e.0 == name);
                    log.push((name.clone(), secret, body));
                    match name.as_str() {
                        "bad" => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({}))),
                        "limit" if first => (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({"retry_after": 0.1})),
                        ),
                        _ => (StatusCode::OK, Json(json!({}))),
                    }
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, log)
}

fn config(pairs: &[(&str, String)]) -> Config {
    let env: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    Config::from_env(&env)
}

fn user(status: &str) -> Value {
    json!({"username": "ali_1", "status": status, "data_limit": 1073741824, "expire": null, "proxies": {"vless": {}},
           "admin": {"username": "boss", "discord_webhook": "http://169.254.169.254/x"}})
}

async fn wait() {
    tokio::time::sleep(Duration::from_millis(400)).await;
}

#[test]
fn defaults_match_marzban() {
    let c = Config::from_env(&HashMap::new());
    assert_eq!(
        (c.retries, c.retry_after.as_secs(), c.interval.as_secs()),
        (3, 180, 30)
    );
    assert_eq!((c.usage_percents, c.days_left), (vec![80], vec![3]));
    assert!(c.user_created && c.login && c.webhooks.is_empty() && c.discord.is_none());
    let c = config(&[
        ("NOTIFY_REACHED_USAGE_PERCENT", "50, 90".into()),
        ("NOTIFY_DAYS_LEFT", "".into()),
    ]);
    assert_eq!((c.usage_percents, c.days_left), (vec![50, 90], vec![]));
}

#[test]
fn payloads_have_marzbans_shape() {
    let by = json!({"username": "boss"});
    let p = payload(&Event::Created {
        user: user("active"),
        by: by.clone(),
    })
    .unwrap();
    assert_eq!(
        (
            p["action"].as_str(),
            p["username"].as_str(),
            p["by"]["username"].as_str()
        ),
        (Some("user_created"), Some("ali_1"), Some("boss"))
    );
    assert!(p["user"].is_object() && p["tries"] == 0 && p["enqueued_at"].is_f64());
    let p = payload(&Event::Deleted {
        user: user("active"),
        by,
    })
    .unwrap();
    assert!(p.get("user").is_none());
    let p = payload(&Event::Status {
        user: user("limited"),
        by: None,
    })
    .unwrap();
    assert_eq!(p["action"], "user_limited");
    assert!(p.get("by").is_none());
    let p = payload(&Event::UsagePercent {
        user: user("active"),
        percent: 81.5,
    })
    .unwrap();
    assert_eq!(
        (p["action"].as_str(), p["used_percent"].as_f64()),
        (Some("reached_usage_percent"), Some(81.5))
    );
    assert!(payload(&Event::Login {
        username: "a".into(),
        client_ip: "1".into(),
        success: true
    })
    .is_none());
}

#[tokio::test]
async fn batches_with_secret_and_one_good_address_is_enough() {
    let (url, log) = server().await;
    let n = Notify::start(config(&[
        ("WEBHOOK_ADDRESS", format!("{url}/bad,{url}/ok")),
        ("WEBHOOK_SECRET", "s3".into()),
        ("NOTIFY_USER_UPDATED", "False".into()),
        ("JOB_SEND_NOTIFICATIONS_INTERVAL", "3600".into()),
    ]));
    wait().await;
    let by = json!({"username": "boss"});
    n.emit(Event::Created {
        user: user("active"),
        by: by.clone(),
    });
    n.emit(Event::Updated {
        user: user("active"),
        by: by.clone(),
    });
    n.emit(Event::SubRevoked {
        user: user("active"),
        by,
    });
    n.flush().await;
    n.flush().await;
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2, "one request per address, nothing resent");
    let ok = log.iter().find(|e| e.0 == "ok").unwrap();
    assert_eq!(ok.1.as_deref(), Some("s3"));
    let actions: Vec<&str> =
        ok.2.as_array()
            .unwrap()
            .iter()
            .map(|v| v["action"].as_str().unwrap())
            .collect();
    assert_eq!(actions, ["user_created", "subscription_revoked"]);
}

#[tokio::test]
async fn failed_delivery_is_retried_then_dropped() {
    let (url, log) = server().await;
    let n = Notify::start(config(&[
        ("WEBHOOK_ADDRESS", format!("{url}/bad")),
        ("NUMBER_OF_RECURRENT_NOTIFICATIONS", "2".into()),
        ("JOB_SEND_NOTIFICATIONS_INTERVAL", "3600".into()),
    ]));
    wait().await;
    n.emit(Event::ResetByNext {
        user: user("active"),
    });
    for _ in 0..5 {
        n.flush().await;
    }
    let tries: Vec<u64> = log
        .lock()
        .unwrap()
        .iter()
        .map(|e| e.2[0]["tries"].as_u64().unwrap())
        .collect();
    assert_eq!(tries, [0, 1, 2]);
}

#[tokio::test]
async fn discord_does_not_send_to_non_discord_addresses() {
    let (url, log) = server().await;
    let n = Notify::start(config(&[
        ("DISCORD_WEBHOOK_URL", format!("{url}/limit")),
        ("LOGIN_NOTIFY_WHITE_LIST", "10.0.0.1".into()),
    ]));
    n.emit(Event::Login {
        username: "root".into(),
        client_ip: "10.0.0.1".into(),
        success: true,
    });
    n.emit(Event::Login {
        username: "ro*ot".into(),
        client_ip: "203.0.113.5".into(),
        success: false,
    });
    n.emit(Event::Status {
        user: user("expired"),
        by: None,
    });
    n.emit(Event::DaysLeft {
        user: user("active"),
        days: 2,
    });
    wait().await;
    let log = log.lock().unwrap();
    assert!(log.is_empty(), "neither global nor owner Discord accepts loopback addresses");
}
