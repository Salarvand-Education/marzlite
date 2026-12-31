//! Drives a real Xray (server and client) on loopback. Needs `XRAY_BIN` (25.6.8) and
//! `openssl`; skipped when `XRAY_BIN` is unset.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use xray_ctl::{Account, Core, Error, XrayApi};

const UUID_A: &str = "11111111-1111-4111-8111-111111111111";
const UUID_B: &str = "22222222-2222-4222-8222-222222222222";
const A: &str = "1.alice";
const B: &str = "2.bob";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Kill(std::process::Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn vless(email: &str, uuid: &str) -> Account {
    Account {
        email: email.into(),
        protocol: "vless".into(),
        settings: json!({"id": uuid, "flow": ""}),
    }
}

fn with_api(mut inbounds: Vec<Value>, api_port: u16) -> String {
    inbounds.insert(
        0,
        json!({"tag": "API_INBOUND", "listen": "127.0.0.1", "port": api_port,
        "protocol": "dokodemo-door", "settings": {"address": "127.0.0.1"}}),
    );
    json!({
        "log": {"loglevel": "warning"},
        "api": {"tag": "API", "services": ["HandlerService", "StatsService", "LoggerService"]},
        "stats": {},
        "policy": {"levels": {"0": {"statsUserUplink": true, "statsUserDownlink": true}},
                   "system": {"statsOutboundUplink": true, "statsOutboundDownlink": true}},
        "inbounds": inbounds,
        "outbounds": [{"protocol": "freedom", "tag": "DIRECT"}],
        "routing": {"rules": [{"type": "field", "inboundTag": ["API_INBOUND"], "outboundTag": "API"}]}
    })
    .to_string()
}

async fn echo_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

async fn socks_connect(socks: u16, target: u16) -> std::io::Result<TcpStream> {
    let mut s = TcpStream::connect(("127.0.0.1", socks)).await?;
    s.write_all(&[5, 1, 0]).await?;
    let mut hello = [0; 2];
    s.read_exact(&mut hello).await?;
    let mut req = vec![5, 1, 0, 1, 127, 0, 0, 1];
    req.extend(target.to_be_bytes());
    s.write_all(&req).await?;
    let mut reply = [0; 10];
    s.read_exact(&mut reply).await?;
    Ok(s)
}

/// True when `size` bytes make the round trip through the tunnel.
async fn roundtrip(s: &mut TcpStream, size: usize) -> bool {
    let data = vec![b'x'; size];
    let mut back = vec![0; size];
    let work = async {
        let (mut r, mut w) = s.split();
        let (a, b) = tokio::join!(w.write_all(&data), r.read_exact(&mut back));
        a.is_ok() && b.is_ok()
    };
    tokio::time::timeout(Duration::from_secs(4), work)
        .await
        .unwrap_or(false)
        && back == data
}

async fn can_connect(socks: u16, target: u16) -> bool {
    match socks_connect(socks, target).await {
        Ok(mut s) => roundtrip(&mut s, 2048).await,
        Err(_) => false,
    }
}

fn openssl_and_keys(dir: &Path, bin: &str) -> (PathBuf, PathBuf, String, String, u16, Kill) {
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    let ok = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
        ])
        .args([
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
        ])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(ok.success());
    let out = Command::new(bin).arg("x25519").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let value = |p: &str| {
        let line = text.lines().find(|l| l.starts_with(p)).unwrap();
        line.split(':').nth(1).unwrap().trim().to_string()
    };
    // REALITY borrows the handshake of a real TLS 1.3 server.
    let dest = free_port();
    let tls = Command::new("openssl")
        .args([
            "s_server",
            "-quiet",
            "-tls1_3",
            "-www",
            "-alpn",
            "h2,http/1.1",
            "-accept",
        ])
        .arg(format!("127.0.0.1:{dest}"))
        .arg("-cert")
        .arg(&cert)
        .arg("-key")
        .arg(&key)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    (
        cert,
        key,
        value("Private"),
        value("Public"),
        dest,
        Kill(tls),
    )
}

fn client_outbound(server: &Value, port: u16, uuid: &str, public_key: &str, tag: &str) -> Value {
    let ss = &server["streamSettings"];
    let mut c = json!({"network": ss["network"], "security": ss["security"]});
    match ss["security"].as_str().unwrap() {
        "tls" => c["tlsSettings"] = json!({"serverName": "localhost", "allowInsecure": true}),
        "reality" => {
            c["realitySettings"] = json!({"serverName": "localhost", "publicKey": public_key,
            "shortId": "0123abcd", "fingerprint": "chrome"})
        }
        _ => {}
    }
    for k in ["xhttpSettings", "wsSettings", "httpupgradeSettings"] {
        if let Some(s) = ss.get(k) {
            c[k] = json!({"host": "localhost", "path": "/test-path"});
            // The server rejects padding outside its range, so the client must match.
            for copied in ["mode", "xPaddingBytes"] {
                if let Some(v) = s.get(copied) {
                    c[k][copied] = v.clone();
                }
            }
        }
    }
    if ss["tcpSettings"]["header"]["type"] == "http" {
        c["tcpSettings"] = json!({"header": {"type": "http",
            "request": {"path": ["/test-path"], "headers": {"Host": ["localhost"]}}}});
    }
    json!({"tag": tag, "protocol": "vless", "streamSettings": c, "settings": {"vnext": [
        {"address": "127.0.0.1", "port": port, "users": [{"id": uuid, "encryption": "none"}]}]}})
}

#[tokio::test(flavor = "multi_thread")]
async fn users_change_at_runtime_without_dropping_anyone() {
    let Ok(bin) = std::env::var("XRAY_BIN") else {
        eprintln!("XRAY_BIN unset, skipping");
        return;
    };
    let dir = std::env::temp_dir().join(format!("xray-ctl-it-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (cert, key, private, public, dest, _tls) = openssl_and_keys(&dir, &bin);

    let fixture = include_str!("fixtures/inbounds.json")
        .replace("__CERT__", cert.to_str().unwrap())
        .replace("__KEY__", key.to_str().unwrap())
        .replace("__PVK__", &private)
        .replace("__DEST__", &format!("127.0.0.1:{dest}"));
    let mut inbounds: Vec<Value> = serde_json::from_str(&fixture).unwrap();
    let mut tags = Vec::new();
    let mut ports = Vec::new();
    for i in &mut inbounds {
        let port = free_port();
        i["port"] = json!(port);
        i["listen"] = json!("127.0.0.1");
        tags.push(i["tag"].as_str().unwrap().to_string());
        ports.push(port);
    }
    let (mut socks, mut outs, mut rules, mut socks_ports) = (vec![], vec![], vec![], vec![]);
    for (n, server) in inbounds.iter().enumerate() {
        let mut pair = [0; 2];
        for (u, uuid) in [UUID_A, UUID_B].iter().enumerate() {
            let (port, tag) = (free_port(), format!("{n}-{u}"));
            pair[u] = port;
            socks.push(
                json!({"tag": tag, "listen": "127.0.0.1", "port": port, "protocol": "socks"}),
            );
            outs.push(client_outbound(server, ports[n], uuid, &public, &tag));
            rules.push(json!({"type": "field", "inboundTag": [tag], "outboundTag": tag}));
        }
        socks_ports.push(pair);
    }

    let api_port = free_port();
    let core = Core::new(&bin, Path::new(&bin).parent().unwrap());
    assert_eq!(core.version().as_deref(), Some("25.6.8"));
    core.start(with_api(inbounds, api_port))
        .await
        .expect("server start");
    assert!(core.started());

    let client_cfg = dir.join("client.json");
    let cfg = json!({"log": {"loglevel": "none"}, "inbounds": socks, "outbounds": outs, "routing": {"rules": rules}});
    std::fs::write(&client_cfg, cfg.to_string()).unwrap();
    let _client = Kill(
        Command::new(&bin)
            .args(["run", "-c"])
            .arg(&client_cfg)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    let echo = echo_server().await;
    let api = XrayApi::new(api_port);

    // Alice: unknown before add_user, works after, on every inbound type.
    let mut alice = Vec::new();
    for (n, tag) in tags.iter().enumerate() {
        assert!(
            !can_connect(socks_ports[n][0], echo).await,
            "{tag}: connected before add"
        );
        api.add_user(tag, &vless(A, UUID_A)).await.expect(tag);
        let mut s = socks_connect(socks_ports[n][0], echo).await.unwrap();
        assert!(roundtrip(&mut s, 100_000).await, "{tag}: no traffic");
        alice.push(s);
    }
    println!("OK runtime add carries traffic on {} inbounds", tags.len());

    // A stream that must survive everything below.
    let stop = Arc::new(AtomicBool::new(false));
    let rounds = Arc::new(AtomicU64::new(0));
    let mut streams = Vec::new();
    for mut s in alice {
        let (stop, rounds) = (stop.clone(), rounds.clone());
        streams.push(tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                if !roundtrip(&mut s, 1024).await {
                    return false;
                }
                rounds.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            true
        }));
    }

    let mut bob = Vec::new();
    for (n, tag) in tags.iter().enumerate() {
        api.add_user(tag, &vless(B, UUID_B)).await.expect(tag);
        assert!(matches!(
            api.add_user(tag, &vless(B, UUID_B)).await,
            Err(Error::EmailExists)
        ));
        let mut s = socks_connect(socks_ports[n][1], echo).await.unwrap();
        assert!(roundtrip(&mut s, 100_000).await, "{tag}: bob no traffic");
        bob.push(s);
    }

    let stats = api.user_stats(true).await.unwrap();
    let of = |e: &str| stats.iter().find(|(n, _)| n == e).map_or(0, |(_, v)| *v);
    assert!(
        of(B) >= 2 * 100_000 * tags.len() as u64,
        "bob counted {}",
        of(B)
    );
    assert!(of(A) >= of(B));
    let again = api.user_stats(true).await.unwrap();
    assert!(
        again.iter().all(|(n, v)| n != B || *v < 50_000),
        "reset did not zero: {again:?}"
    );
    let (up, down) = api.outbound_stats(true).await.unwrap();
    assert!(up > 0 && down > 0);
    println!(
        "OK stats: alice={} bob={} outbound up={up} down={down}",
        of(A),
        of(B)
    );

    let mut survivors = 0;
    for (n, tag) in tags.iter().enumerate() {
        api.remove_user(tag, B).await.expect(tag);
        assert!(matches!(
            api.remove_user(tag, B).await,
            Err(Error::EmailNotFound)
        ));
        assert_eq!(
            api.list_users(tag).await.unwrap(),
            vec![A.to_string()],
            "{tag}"
        );
        assert!(
            !can_connect(socks_ports[n][1], echo).await,
            "{tag}: bob still connects"
        );
        survivors += usize::from(roundtrip(&mut bob[n], 1024).await);
    }
    println!(
        "removed user: new connections refused; {survivors}/{} already-open still pass data",
        tags.len()
    );

    // Churn many users while Alice keeps streaming.
    let before = rounds.load(Ordering::SeqCst);
    for i in 0..300u32 {
        let account = vless(
            &format!("{}.u{i}", i + 10),
            &format!("00000000-0000-4000-8000-{i:012}"),
        );
        for tag in &tags {
            api.add_user(tag, &account).await.unwrap();
        }
        if i % 2 == 0 {
            for tag in &tags {
                api.remove_user(tag, &account.email).await.unwrap();
            }
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    stop.store(true, Ordering::SeqCst);
    for (n, s) in streams.into_iter().enumerate() {
        assert!(s.await.unwrap(), "{}: long-lived stream broke", tags[n]);
    }
    assert!(rounds.load(Ordering::SeqCst) > before);
    assert_eq!(
        core.recent_logs()
            .iter()
            .filter(|l| l.contains("25.6.8 started"))
            .count(),
        1
    );
    println!(
        "OK {} inbound streams survived {} add/remove calls, one Xray start",
        tags.len(),
        300 * tags.len() * 3 / 2
    );

    assert!(matches!(
        api.add_user("nope", &vless(A, UUID_A)).await,
        Err(Error::TagNotFound)
    ));
    assert!(matches!(
        api.list_users("nope").await,
        Err(Error::TagNotFound)
    ));
    core.stop().await;
    assert!(!core.started());
    assert!(matches!(
        api.user_stats(false).await,
        Err(Error::Unreachable(_))
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn other_protocols_and_core_lifecycle() {
    let Ok(bin) = std::env::var("XRAY_BIN") else {
        return;
    };
    let api_port = free_port();
    let inbound = |p: &str, settings: Value| {
        json!({"tag": p, "protocol": p, "listen": "127.0.0.1",
        "port": free_port(), "settings": settings})
    };
    let config = with_api(
        vec![
            inbound("vmess", json!({"clients": []})),
            inbound("trojan", json!({"clients": []})),
            inbound("shadowsocks", json!({"clients": [], "network": "tcp,udp"})),
        ],
        api_port,
    );
    let core = Core::new(&bin, Path::new(&bin).parent().unwrap());
    let mut logs = core.subscribe_logs();
    core.start(config.clone()).await.unwrap();
    assert!(logs.recv().await.is_ok());
    assert!(core.start(config.clone()).await.is_err(), "double start");
    let api = XrayApi::new(api_port);
    for (p, settings) in [
        ("vmess", json!({"id": UUID_A})),
        ("trojan", json!({"password": "pw", "flow": ""})),
        (
            "shadowsocks",
            json!({"password": "pw", "method": "aes-256-gcm"}),
        ),
    ] {
        let account = Account {
            email: A.into(),
            protocol: p.into(),
            settings,
        };
        api.add_user(p, &account).await.expect(p);
        assert!(
            matches!(api.add_user(p, &account).await, Err(Error::EmailExists)),
            "{p} dup"
        );
        api.remove_user(p, A).await.expect(p);
        assert!(
            matches!(api.remove_user(p, A).await, Err(Error::EmailNotFound)),
            "{p} gone"
        );
    }
    core.restart(config).await.unwrap();
    assert!(core.started());
    assert!(api.uptime().await.unwrap() < 5);
    core.stop().await;
    let err = core.start("{ not json".into()).await.unwrap_err();
    assert!(!core.started());
    println!("OK bad config reported: {err}");
}
