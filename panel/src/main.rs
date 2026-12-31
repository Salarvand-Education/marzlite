mod api;
mod auth;
mod billing;
mod logs;
mod cli;
mod config;
mod db;
mod engine;
mod events;
mod sub;
mod system;
mod templates;
mod tg;
mod users;
mod xray_adapter;
mod xray_config;

use anyhow::{Context, Result};
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};

fn main() -> Result<()> {
    tracing_subscriber::fmt().with_target(false).init();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let linked = std::env::args().next().is_some_and(|a| a.ends_with("marzban-cli"));
    if linked || args.first().map(String::as_str) == Some("cli") {
        if !linked {
            args.remove(0);
        }
        return cli::main(args);
    }
    if args.first().map(String::as_str) != Some("serve") {
        eprintln!("usage: marzlite serve [--env FILE] [--no-xray]\n       marzlite cli [--env FILE] <admin|user|subscription> ...");
        std::process::exit(2);
    }
    let env = args.iter().position(|a| a == "--env").and_then(|i| args.get(i + 1)).map(String::as_str);
    let cfg = config::Config::load(env)?;
    billing::set_bill_current_usage_on_delete(cfg.bill_current_usage_on_delete);
    let _ = rustls::crypto::ring::default_provider().install_default();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .enable_all()
        .build()?
        .block_on(serve(cfg, args.iter().any(|a| a == "--no-xray"), env))
}

async fn serve(cfg: config::Config, no_xray: bool, env_file: Option<&str>) -> Result<()> {
    if no_xray {
        let loopback = cfg.host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
        anyhow::ensure!(loopback || cfg.tls_cert.is_none(), "--no-xray is for local fixture testing only");
        tracing::warn!("--no-xray is a test stub; use a scratch database only; queued changes are not acknowledged");
    } else {
        events::init(env_file);
    }
    sub::init_audited_page(cfg.audited_sub_html_path.as_deref());
    let database = db::Db::open(&cfg.db_url)?;
    api::secret(&mut database.conn()?).context("cannot read the Marzban database")?;
    if cfg.server_ip.is_empty() || cfg.server_ipv6.is_empty() {
        use crate::db::RowExt;
        let placeholders = db::one(&mut database.conn()?,
            "SELECT COALESCE(SUM(LOCATE('{SERVER_IP}',address)>0),0) AS v4, COALESCE(SUM(LOCATE('{SERVER_IPV6}',address)>0),0) AS v6 FROM hosts WHERE COALESCE(is_disabled,0)=0", p![])?;
        if placeholders.as_ref().is_some_and(|r| (cfg.server_ip.is_empty() && r.i("v4").unwrap_or(0)>0) || (cfg.server_ipv6.is_empty() && r.i("v6").unwrap_or(0)>0)) {
            tracing::warn!("some hosts use unconfigured server address placeholders; set SERVER_IP/SERVER_IPV6 or use explicit host addresses");
        }
    }
    db::init_xray_queue(&database).context("cannot prepare the durable Xray reconciliation queue")?;
    db::init_subscription_state(&database).context("cannot prepare subscription account state")?;
    // Private directory: only this user can reach the Xray management API.
    let api_dir = std::env::temp_dir().join(format!("marzlite-{:016x}", rand::random::<u64>()));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&api_dir)
        .context("cannot create the private Xray API directory")?;
    let api_socket = api_dir.join("api.sock").to_string_lossy().into_owned();
    let text = std::fs::read_to_string(&cfg.xray_json).with_context(|| format!("reading {}", cfg.xray_json))?;
    let xcfg = xray_config::XrayConfig::parse(&text, &cfg, &api_socket)?;
    let core: Box<dyn engine::XrayControl> = if no_xray {
        Box::new(engine::NoXray)
    } else {
        Box::new(xray_adapter::XrayCtl::new(&cfg.xray_bin, &cfg.xray_assets, &api_socket))
    };
    let engine = Arc::new(engine::Engine {
        db: database,
        xcfg: RwLock::new(Arc::new(xcfg)),
        xray: core,
        cfg: cfg.clone(),
        xray_apply: tokio::sync::Mutex::new(()),
    });
    engine.clone().start().await?;
    tg::start(engine.clone(), env_file, no_xray);
    let stop = engine.clone();
    tokio::spawn(async move {
        // take Xray down with the panel
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal handler");
        tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        let _ = stop.record_usage().await;
        stop.xray.stop().await;
        let _ = std::fs::remove_dir_all(&api_dir);
        std::process::exit(0);
    });
    let app = api::router(engine).merge(marzdash::router(&cfg.dashboard_path));
    let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port).parse()?;
    match (&cfg.tls_cert, &cfg.tls_key) {
        (Some(cert), Some(key)) => {
            let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
            let (reload, cert, key) = (tls.clone(), cert.clone(), key.clone());
            tokio::spawn(async move {
                // pick up renewed certificates without a restart
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                    if let Err(e) = reload.reload_from_pem_file(&cert, &key).await {
                        tracing::warn!("certificate reload failed: {e}");
                    }
                }
            });
            tracing::info!("listening on https://{addr}");
            axum_server::bind_rustls(addr, tls).serve(app.into_make_service_with_connect_info::<SocketAddr>()).await?;
        }
        _ => {
            // Like Marzban, never expose a plain HTTP panel to the network.
            let local = SocketAddr::from(([127, 0, 0, 1], cfg.port));
            tracing::warn!("no TLS certificate configured, listening on http://{local} only");
            axum_server::bind(local).serve(app.into_make_service_with_connect_info::<SocketAddr>()).await?;
        }
    }
    Ok(())
}
