use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, Response, StatusCode},
    routing::get,
    Router,
};
use std::io::Read;
use tower::ServiceExt;

async fn call(path: &str, method: Method, headers: &[(&str, &str)]) -> Response<Body> {
    let mut b = Request::builder().uri(path).method(method);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let app: Router = marzdash::router("/dashboard/");
    app.oneshot(b.body(Body::empty()).unwrap()).await.unwrap()
}
async fn fetch(path: &str) -> Response<Body> {
    call(path, Method::GET, &[]).await
}
fn h(r: &Response<Body>, k: header::HeaderName) -> &str {
    r.headers()
        .get(k)
        .map(|v| v.to_str().unwrap())
        .unwrap_or("")
}
async fn body(r: Response<Body>) -> Vec<u8> {
    to_bytes(r.into_body(), usize::MAX).await.unwrap().to_vec()
}
fn hashed_js() -> String {
    marzdash::files()
        .find(|f| f.starts_with("statics/index.") && f.ends_with(".js"))
        .unwrap()
        .into()
}

#[tokio::test]
async fn index_is_served_and_revalidated() {
    let r = fetch("/dashboard/").await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(h(&r, header::CONTENT_TYPE), "text/html; charset=utf-8");
    assert_eq!(h(&r, header::CACHE_CONTROL), marzdash::CACHE_REVALIDATE);
    assert!(String::from_utf8(body(r).await)
        .unwrap()
        .contains("<div id=\"root\">"));
}

#[tokio::test]
async fn slashless_path_redirects() {
    let r = fetch("/dashboard").await;
    assert_eq!(r.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(h(&r, header::LOCATION), "/dashboard/");
}

#[tokio::test]
async fn every_link_in_index_resolves() {
    let html = String::from_utf8(body(fetch("/dashboard/").await).await).unwrap();
    let links: Vec<&str> = html
        .split('"')
        .filter(|s| s.starts_with("/statics/"))
        .collect();
    assert!(links.len() >= 5);
    for l in links {
        assert_eq!(fetch(l).await.status(), StatusCode::OK, "{l}");
    }
}

#[tokio::test]
async fn every_embedded_file_resolves_on_both_mounts() {
    for f in marzdash::files() {
        assert_eq!(
            fetch(&format!("/dashboard/{f}")).await.status(),
            StatusCode::OK,
            "{f}"
        );
        if f.starts_with("statics/") {
            let r = fetch(&format!("/{f}")).await;
            assert_eq!(r.status(), StatusCode::OK, "{f}");
            assert_ne!(
                h(&r, header::CONTENT_TYPE),
                "application/octet-stream",
                "{f}"
            );
        }
    }
    for lng in ["en", "fa", "ru", "zh"] {
        let r = fetch(&format!("/statics/locales/{lng}.json")).await;
        assert_eq!(h(&r, header::CONTENT_TYPE), "application/json");
        assert_eq!(h(&r, header::CACHE_CONTROL), marzdash::CACHE_REVALIDATE);
    }
}

#[tokio::test]
async fn hashed_assets_cache_forever_and_gzip_roundtrips() {
    let url = format!("/{}", hashed_js());
    let plain = fetch(&url).await;
    assert_eq!(h(&plain, header::CACHE_CONTROL), marzdash::CACHE_IMMUTABLE);
    assert_eq!(h(&plain, header::CONTENT_ENCODING), "");
    assert_eq!(h(&plain, header::VARY), "Accept-Encoding");
    let gz = call(&url, Method::GET, &[("accept-encoding", "br, gzip;q=0.8")]).await;
    assert_eq!(h(&gz, header::CONTENT_ENCODING), "gzip");
    assert_ne!(h(&gz, header::ETAG), h(&plain, header::ETAG));
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(&body(gz).await[..])
        .read_to_end(&mut out)
        .unwrap();
    // A stale .gz next to a newer file would fail here.
    assert_eq!(out, body(plain).await);
    let no = call(&url, Method::GET, &[("accept-encoding", "gzip;q=0")]).await;
    assert_eq!(h(&no, header::CONTENT_ENCODING), "");
}

#[tokio::test]
async fn etag_gives_304_and_head_has_no_body() {
    let tag = h(&fetch("/dashboard/").await, header::ETAG).to_string();
    let r = call("/dashboard/", Method::GET, &[("if-none-match", &tag)]).await;
    assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
    assert!(body(r).await.is_empty());
    let r = call("/dashboard/", Method::HEAD, &[]).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(body(r).await.is_empty());
}

#[tokio::test]
async fn misses_traversal_and_writes_are_refused() {
    for p in [
        "/statics/nope.js",
        "/dashboard/nope",
        "/statics/../Cargo.toml",
        "/statics/%2e%2e/%2e%2e/etc/passwd",
    ] {
        assert_eq!(fetch(p).await.status(), StatusCode::NOT_FOUND, "{p}");
    }
    let r = call("/dashboard/", Method::POST, &[]).await;
    assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn custom_and_root_paths_coexist_with_the_api() {
    for (cfg, url) in [("panel", "/panel/"), ("/a/b/", "/a/b/"), ("/", "/")] {
        let app: Router = Router::new()
            .route("/api/system", get(|| async { "api" }))
            .merge(marzdash::router(cfg));
        for p in [url, "/api/system", "/statics/locales/en.json"] {
            let r = app
                .clone()
                .oneshot(Request::get(p).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK, "{cfg} {p}");
        }
    }
}

#[test]
#[should_panic(expected = "overlaps")]
fn api_prefix_is_rejected() {
    let _: Router = marzdash::router("/api/");
}
