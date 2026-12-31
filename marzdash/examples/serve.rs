//! Preview the dashboard without the rest of the panel: `cargo run --example serve`.
#[tokio::main]
async fn main() {
    let addr = std::env::var("ADDR").unwrap_or_else(|_| "127.0.0.1:8899".into());
    let path = std::env::var("DASHBOARD_PATH").unwrap_or_else(|_| "/dashboard/".into());
    let app: axum::Router = marzdash::router(&path);
    let l = tokio::net::TcpListener::bind(&addr).await.expect("bind");
    println!("http://{addr}{path}");
    axum::serve(l, app).await.expect("serve");
}
