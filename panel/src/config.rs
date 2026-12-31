//! Settings read from the same `.env` variables Marzban uses.
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub tls_cert: Option<String>,
    pub tls_key: Option<String>,
    pub db_url: String,
    pub xray_json: String,
    pub xray_bin: String,
    pub xray_assets: String,
    pub xray_exclude_tags: Vec<String>,
    pub fallbacks_tag: String,
    pub sub_prefix: String,
    pub sub_path: String,
    pub dashboard_path: String,
    pub templates_dir: String,
    pub sub_page_template: String,
    pub audited_sub_html_path: Option<String>,
    pub home_page_template: String,
    pub clash_template: String,
    pub singbox_template: String,
    pub v2ray_template: String,
    pub v2ray_settings_template: String,
    pub mux_template: String,
    pub user_agent_template: String,
    pub grpc_user_agent_template: String,
    pub jwt_minutes: i64,
    pub sudo_user: Option<(String, String)>,
    pub sub_title: String,
    pub sub_support_url: String,
    pub sub_update_interval: String,
    pub custom_json_default: bool,
    pub custom_json: HashMap<String, bool>,
    pub autodelete_days: i64,
    pub autodelete_limited: bool,
    pub record_interval: u64,
    pub review_interval: u64,
    pub external_config: String,
    pub status_texts: HashMap<&'static str, String>,
    pub server_ip: String,
    pub server_ipv6: String,
    pub bill_current_usage_on_delete: bool,
}

pub fn parse_env(text: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let mut v = v.trim();
        if let Some(q) = v.chars().next().filter(|c| *c == '"' || *c == '\'') {
            v = v[1..].split(q).next().unwrap_or("");
        } else if let Some(p) = v.find(" #") {
            v = v[..p].trim_end();
        }
        m.insert(k.trim().to_string(), v.to_string());
    }
    m
}

impl Config {
    pub fn load(env_file: Option<&str>) -> anyhow::Result<Config> {
        let mut m = match env_file {
            Some(f) => parse_env(&std::fs::read_to_string(f)?),
            None => HashMap::new(),
        };
        m.extend(std::env::vars());
        Ok(Self::from_map(&m))
    }
    pub fn from_map(m: &HashMap<String, String>) -> Config {
        let g = |k: &str, d: &str| m.get(k).cloned().unwrap_or_else(|| d.to_string());
        let opt = |k: &str| m.get(k).cloned().filter(|v| !v.is_empty());
        let flag = |k: &str| matches!(g(k, "").to_lowercase().as_str(), "true" | "1" | "yes" | "on");
        let custom_json = ["V2RAYN", "V2RAYNG", "STREISAND", "HAPP", "NPVTUNNEL"]
            .iter()
            .map(|k| (k.to_string(), flag(&format!("USE_CUSTOM_JSON_FOR_{k}"))))
            .collect();
        let status_texts = [
            ("active", "ACTIVE_STATUS_TEXT", "Active"),
            ("expired", "EXPIRED_STATUS_TEXT", "Expired"),
            ("limited", "LIMITED_STATUS_TEXT", "Limited"),
            ("disabled", "DISABLED_STATUS_TEXT", "Disabled"),
            ("on_hold", "ONHOLD_STATUS_TEXT", "On-Hold"),
        ]
        .iter()
        .map(|(s, k, d)| (*s, g(k, d)))
        .collect();
        Config {
            host: g("UVICORN_HOST", "0.0.0.0"),
            port: g("UVICORN_PORT", "8000").parse().unwrap_or(8000),
            tls_cert: opt("UVICORN_SSL_CERTFILE"),
            tls_key: opt("UVICORN_SSL_KEYFILE"),
            db_url: g("SQLALCHEMY_DATABASE_URL", ""),
            xray_json: g("XRAY_JSON", "./xray_config.json"),
            xray_bin: g("XRAY_EXECUTABLE_PATH", "/usr/local/bin/xray"),
            xray_assets: g("XRAY_ASSETS_PATH", "/usr/local/share/xray"),
            xray_exclude_tags: g("XRAY_EXCLUDE_INBOUND_TAGS", "").split_whitespace().map(String::from).collect(),
            fallbacks_tag: opt("XRAY_FALLBACKS_INBOUND_TAG").unwrap_or_else(|| g("XRAY_FALLBACK_INBOUND_TAG", "")),
            sub_prefix: g("XRAY_SUBSCRIPTION_URL_PREFIX", "").trim_matches('/').to_string(),
            sub_path: g("XRAY_SUBSCRIPTION_PATH", "sub").trim_matches('/').to_string(),
            dashboard_path: g("DASHBOARD_PATH", "/dashboard/"),
            templates_dir: g("CUSTOM_TEMPLATES_DIRECTORY", "/var/lib/marzban/templates/"),
            sub_page_template: g("SUBSCRIPTION_PAGE_TEMPLATE", "subscription/index.html"),
            audited_sub_html_path: opt("MARZLITE_AUDITED_SUB_HTML"),
            home_page_template: g("HOME_PAGE_TEMPLATE", "home/index.html"),
            clash_template: g("CLASH_SUBSCRIPTION_TEMPLATE", "clash/default.yml"),
            singbox_template: g("SINGBOX_SUBSCRIPTION_TEMPLATE", "singbox/default.json"),
            v2ray_template: g("V2RAY_SUBSCRIPTION_TEMPLATE", "v2ray/default.json"),
            v2ray_settings_template: g("V2RAY_SETTINGS_TEMPLATE", "v2ray/settings.json"),
            mux_template: g("MUX_TEMPLATE", "mux/default.json"),
            user_agent_template: g("USER_AGENT_TEMPLATE", "user_agent/default.json"),
            grpc_user_agent_template: g("GRPC_USER_AGENT_TEMPLATE", "user_agent/grpc.json"),
            jwt_minutes: g("JWT_ACCESS_TOKEN_EXPIRE_MINUTES", "1440").parse().unwrap_or(1440),
            sudo_user: opt("SUDO_USERNAME").zip(opt("SUDO_PASSWORD")),
            sub_title: g("SUB_PROFILE_TITLE", "Subscription"),
            sub_support_url: g("SUB_SUPPORT_URL", "https://t.me/"),
            sub_update_interval: g("SUB_UPDATE_INTERVAL", "12"),
            custom_json_default: flag("USE_CUSTOM_JSON_DEFAULT"),
            custom_json,
            autodelete_days: g("USERS_AUTODELETE_DAYS", "-1").parse().unwrap_or(-1),
            autodelete_limited: flag("USER_AUTODELETE_INCLUDE_LIMITED_ACCOUNTS"),
            record_interval: g("JOB_RECORD_USER_USAGES_INTERVAL", "10").parse().unwrap_or(10).max(1),
            review_interval: g("JOB_REVIEW_USERS_INTERVAL", "10").parse().unwrap_or(10).max(1),
            external_config: g("EXTERNAL_CONFIG", ""),
            status_texts,
            server_ip: opt("SERVER_IP").unwrap_or_else(|| route_address(false).unwrap_or_default()),
            server_ipv6: opt("SERVER_IPV6").or_else(|| route_address(true)).map(|ip| {
                if ip.parse::<std::net::Ipv6Addr>().is_ok() { format!("[{ip}]") } else { ip }
            }).unwrap_or_default(),
            bill_current_usage_on_delete: flag("BILL_CURRENT_USAGE_ON_DELETE"),
        }
    }
}

/// Ask the local routing table which source IP it would choose, without sending
/// traffic. On private networks/NAT an operator must configure the public host.
fn route_address(v6: bool) -> Option<String> {
    use std::net::{UdpSocket, IpAddr};
    let sock = UdpSocket::bind(if v6 { "[::]:0" } else { "0.0.0.0:0" }).ok()?;
    sock.connect(if v6 { "[2001:4860:4860::8888]:443" } else { "8.8.8.8:443" }).ok()?;
    let ip = sock.local_addr().ok()?.ip();
    let usable = match ip {
        IpAddr::V4(x) => {
            let a = x.octets();
            !x.is_private() && !x.is_loopback() && !x.is_link_local() && !x.is_documentation()
                && !(a[0] == 100 && (64..=127).contains(&a[1]))
                && !(a[0] == 198 && (18..=19).contains(&a[1]))
                && a[0] != 0 && a[0] < 224
        }
        IpAddr::V6(x) => (x.segments()[0] & 0xe000 == 0x2000) && !(x.segments()[0] == 0x2001 && x.segments()[1] == 0x0db8),
    };
    usable.then(|| ip.to_string())
}
