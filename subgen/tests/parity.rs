use serde::Deserialize;
use serde_json::{Map, Value};
use std::path::PathBuf;
use subgen::{links, render, render_home, render_page, SubSettings, SubUser};
#[derive(Deserialize)]
struct Fixture {
    user: SubUser,
    settings: SubSettings,
    inbounds: Map<String, Value>,
    hosts: Map<String, Value>,
    url: String,
}
fn load() -> (PathBuf, Fixture) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut f: Fixture =
        serde_json::from_slice(&std::fs::read(dir.join("input.json")).unwrap()).unwrap();
    f.settings.templates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/templates")
        .display()
        .to_string();
    (dir, f)
}
fn compare(dir: &std::path::Path, k: &str, actual: String) {
    let expected = std::fs::read_to_string(dir.join(k)).unwrap();
    if expected != actual {
        let at = expected
            .bytes()
            .zip(actual.bytes())
            .position(|(a, b)| a != b)
            .unwrap_or(expected.len().min(actual.len()));
        let snippet = |s: &str| {
            String::from_utf8_lossy(&s.as_bytes()[at.saturating_sub(36)..(at + 65).min(s.len())])
                .to_string()
        };
        panic!(
            "{k}: mismatch at {at}, expected {:?}, got {:?}",
            snippet(&expected),
            snippet(&actual)
        );
    }
}
#[test]
fn clients() {
    let (dir, f) = load();
    let mut failures = 0;
    for reverse in [false, true] {
        for name in [
            "v2ray",
            "outline",
            "clash",
            "clash-meta",
            "sing-box",
            "v2ray-json",
        ] {
            let result = render(
                name,
                &f.inbounds,
                &f.hosts,
                &f.user,
                &f.settings,
                reverse,
                name == "v2ray",
            );
            let k = format!("{name}{}", if reverse { ".reverse" } else { "" });
            if std::panic::catch_unwind(|| compare(&dir, &k, result.unwrap())).is_err() {
                failures += 1;
            }
        }
    }
    assert_eq!(failures, 0);
}
#[test]
fn pages() {
    let (dir, f) = load();
    let l = links(&f.inbounds, &f.hosts, &f.user, &f.settings, false);
    compare(&dir, "home", render_home(&f.settings).unwrap());
    compare(
        &dir,
        "page",
        render_page(&f.settings, &f.user, &l, &f.url).unwrap(),
    );
}

#[test]
fn unrecognized_format_and_missing_template_fail() {
    let (_, mut f) = load();
    assert!(render(
        "unknown",
        &f.inbounds,
        &f.hosts,
        &f.user,
        &f.settings,
        false,
        false
    )
    .is_err());
    f.settings.clash_template = "does-not-exist.yml".into();
    assert!(render(
        "clash",
        &f.inbounds,
        &f.hosts,
        &f.user,
        &f.settings,
        false,
        false
    )
    .is_err());
}

#[test]
fn real_inbound_order_overrides_user_list_order_and_disabled_tags_can_be_omitted() {
    let (_, mut f) = load();
    f.hosts.remove("core-ws");
    let body = links(&f.inbounds, &f.hosts, &f.user, &f.settings, false);
    assert!(body[0].contains("type=raw"));
    assert!(body[1].contains("type=xhttp"));
    assert!(body[2].contains("type=httpupgrade"));
    assert!(!body.iter().any(|x| x.contains("type=ws")));
}

#[test]
fn runtime_fields_and_wildcards_stay_bounded() {
    let (_, mut f) = load();
    f.user.status = "active".into();
    f.user.expire = Some(946_684_800); // 2000-01-01T00:00:00Z
    f.hosts["core-ws"][0]["address"] = serde_json::json!(["*.example.test"]);
    let body = links(&f.inbounds, &f.hosts, &f.user, &f.settings, false);
    let salt = body[0]
        .split_once('@')
        .unwrap()
        .1
        .split_once('.')
        .unwrap()
        .0;
    assert_eq!(salt.len(), 16);
    assert!(salt.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(body[2].contains("%280/0%29"));
    let page = render_page(&f.settings, &f.user, &body, &f.url).unwrap();
    assert!(page.contains("2000-01-01 00:00:00"));
}
