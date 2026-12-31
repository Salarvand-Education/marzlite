//! Marzban's prebuilt dashboard, embedded in the binary.
//!
//! ```no_run
//! let app: axum::Router = axum::Router::new().merge(marzdash::router("/dashboard/"));
//! ```
//!
//! Routes (same layout as Marzban 0.8.4):
//! * `<dashboard_path>`: index.html. Without the trailing slash it redirects (307).
//! * `<dashboard_path>{file}`: any file of the build.
//! * `/statics/{file}`: JS, CSS, locales, icons. The build links to these with absolute paths.
//!
//! The API base (`/api/`) is fixed when the frontend is built, not here.

use std::{collections::HashMap, sync::OnceLock};

use axum::{
    extract::Path,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::get,
    Router,
};
use include_dir::{include_dir, Dir};
use sha2::{Digest, Sha256};

static ASSETS: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/assets");

/// Content-hashed file names never change content, so browsers may keep them for a year.
pub const CACHE_IMMUTABLE: &str = "public, max-age=31536000, immutable";
/// Everything else is revalidated with the ETag on every use.
pub const CACHE_REVALIDATE: &str = "no-cache";

struct Asset {
    body: &'static [u8],
    gzip: Option<&'static [u8]>,
    mime: &'static str,
    cache: &'static str,
    etag: String,
}

/// Build the dashboard router. `dashboard_path` is Marzban's `DASHBOARD_PATH`;
/// missing leading or trailing slashes are added.
///
/// # Panics
/// At startup, if the path contains router syntax or overlaps `/api` or `/statics`.
pub fn router<S: Clone + Send + Sync + 'static>(dashboard_path: &str) -> Router<S> {
    let base = normalize(dashboard_path);
    let mut r = Router::new().route(
        "/statics/{*file}",
        get(|Path(file): Path<String>, h: HeaderMap| async move {
            serve(&format!("statics/{file}"), &h)
        }),
    );
    r = r.route(
        &base,
        get(|h: HeaderMap| async move { serve("index.html", &h) }),
    );
    // At the root there is no slash-less form, and a catch-all would swallow other routes.
    if base != "/" {
        let target = base.clone();
        r = r
            .route(
                base.trim_end_matches('/'),
                get(move || {
                    let t = target.clone();
                    async move { Redirect::temporary(&t) }
                }),
            )
            .route(
                &format!("{base}{{*file}}"),
                get(|Path(file): Path<String>, h: HeaderMap| async move { serve(&file, &h) }),
            );
    }
    r
}

fn normalize(path: &str) -> String {
    let inner = path.trim().trim_matches('/');
    assert!(
        !inner.contains(['{', '}', '*', '?', '#']) && !inner.contains("//"),
        "DASHBOARD_PATH {path:?} is not a plain URL path"
    );
    let first = inner.split('/').next().unwrap_or("");
    assert!(
        first != "api" && first != "statics",
        "DASHBOARD_PATH {path:?} overlaps /api or /statics"
    );
    if inner.is_empty() {
        "/".into()
    } else {
        format!("/{inner}/")
    }
}

fn assets() -> &'static HashMap<String, Asset> {
    static MAP: OnceLock<HashMap<String, Asset>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut files = Vec::new();
        walk(&ASSETS, &mut files);
        let raw: HashMap<String, &'static [u8]> = files.into_iter().collect();
        raw.iter()
            .filter(|(name, _)| !name.ends_with(".gz"))
            .map(|(name, &body)| {
                let digest = Sha256::digest(body);
                let etag = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
                let asset = Asset {
                    body,
                    gzip: raw.get(&format!("{name}.gz")).copied(),
                    mime: mime(name),
                    cache: if is_hashed(name) {
                        CACHE_IMMUTABLE
                    } else {
                        CACHE_REVALIDATE
                    },
                    etag,
                };
                (name.clone(), asset)
            })
            .collect()
    })
}

fn walk(dir: &'static Dir<'static>, out: &mut Vec<(String, &'static [u8])>) {
    for f in dir.files() {
        out.push((f.path().to_string_lossy().replace('\\', "/"), f.contents()));
    }
    for d in dir.dirs() {
        walk(d, out);
    }
}

/// Vite names outputs `name.<8 hex>.ext`.
fn is_hashed(name: &str) -> bool {
    let file = name.rsplit('/').next().unwrap_or(name);
    let mut parts = file.rsplit('.').skip(1);
    parts
        .next()
        .is_some_and(|h| h.len() == 8 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        _ => "application/octet-stream",
    }
}

fn accepts_gzip(h: &HeaderMap) -> bool {
    h.get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|item| {
            let mut p = item.split(';').map(str::trim);
            let coding = p.next().unwrap_or("");
            let refused =
                p.any(|q| q.strip_prefix("q=").and_then(|q| q.parse::<f32>().ok()) == Some(0.0));
            coding.eq_ignore_ascii_case("gzip") && !refused
        })
}

fn etag_matches(h: &HeaderMap, etag: &str) -> bool {
    h.get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t) == etag)
}

fn serve(name: &str, req: &HeaderMap) -> Response {
    // Lookup is by exact key in the embedded map, so traversal cannot leave it.
    let Some(a) = assets().get(name) else {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    };
    let gz = a.gzip.filter(|_| accepts_gzip(req));
    let etag = format!("\"{}{}\"", a.etag, if gz.is_some() { "-gz" } else { "" });
    let mut out = HeaderMap::new();
    let mut set = |k: header::HeaderName, v: &str| {
        out.insert(k, v.parse().expect("static header value"));
    };
    set(header::ETAG, &etag);
    set(header::CACHE_CONTROL, a.cache);
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if a.gzip.is_some() {
        set(header::VARY, "Accept-Encoding");
    }
    if etag_matches(req, &etag) {
        return (StatusCode::NOT_MODIFIED, out).into_response();
    }
    out.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(a.mime),
    );
    if gz.is_some() {
        out.insert(
            header::CONTENT_ENCODING,
            header::HeaderValue::from_static("gzip"),
        );
    }
    (out, gz.unwrap_or(a.body)).into_response()
}

/// Names of the embedded files, for startup logs and tests.
pub fn files() -> impl Iterator<Item = &'static str> {
    assets().keys().map(String::as_str)
}
