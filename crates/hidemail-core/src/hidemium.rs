//! Hidemium's local API, which the Hidemium app serves on this computer.
//!
//! A mail profile can be linked to a Hidemium profile: its accounts sign in
//! through that browser, with its fingerprint and proxy, so the mail servers
//! see one identity per profile. Only the loopback address is ever reached,
//! never through a proxy.

use crate::error::{CoreError, Result};
use crate::models::ProfileFingerprint;
use crate::net::proxy::{ManualProxy, ProxyKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

/// Where the Hidemium app answers.
const BASE: &str = "http://127.0.0.1:2222";

/// A Hidemium profile as the profile editor lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HidemiumProfile {
    pub uuid: String,
    pub name: String,
    /// `win`, `mac`, `lin`, `android` or `ios`.
    pub os: String,
    pub browser: String,
    /// The browser core's major version.
    pub core_version: String,
    pub browser_version: String,
    /// The kind of its proxy, or empty for none: `HTTP`, `SOCKS5`, or
    /// `hidemium_proxy` for one of Hidemium's own, whose address isn't given.
    pub proxy_kind: String,
}

/// A Hidemium profile's fingerprint and proxy, read in full.
#[derive(Debug, Clone, Default)]
pub struct HidemiumDetail {
    pub fingerprint: ProfileFingerprint,
    /// Its proxy, with its password, when the address is given.
    pub proxy: Option<(ManualProxy, Option<String>)>,
    pub proxy_kind: String,
    /// How the proxy is doing.
    pub proxy_state: ProxyState,
}

/// What Hidemium knows of a profile's proxy: whether it answers, and for a
/// proxy package, when it runs out and how much data is left.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProxyState {
    /// `LIVE`, `DIE` or empty when unknown.
    pub status: String,
    /// When the package runs out, as `YYYY-MM-DD HH:MM:SS`, or empty.
    pub expires_at: String,
    pub data_left_mb: Option<f64>,
    pub data_total_mb: Option<f64>,
}

/// A proxy in Hidemium's proxy manager, with what signing in to it takes.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedProxy {
    pub uuid: String,
    pub proxy: ManualProxy,
    pub password: Option<String>,
    /// `LIVE`, `DIE` or empty.
    pub status: String,
    pub country: String,
}

/// The browser core versions Hidemium offers, by operating system.
pub type CoreVersions = BTreeMap<String, Vec<String>>;

/// The address of one of Hidemium's endpoints, with these query parameters.
fn endpoint(path: &str, query: &[(&str, &str)]) -> url::Url {
    let mut url = url::Url::parse(BASE)
        .and_then(|base| base.join(path))
        .expect("Hidemium's endpoints are valid addresses");
    url.query_pairs_mut().extend_pairs(query);
    url
}

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|error| CoreError::Network(error.to_string()))
}

fn unreachable(error: reqwest::Error) -> CoreError {
    if error.is_connect() {
        CoreError::Network("Hidemium isn't running. Open Hidemium and sign in, then try again.".into())
    } else {
        CoreError::Network(format!("Hidemium didn't answer: {error}"))
    }
}

async fn read(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|error| CoreError::Network(format!("Hidemium's answer can't be read: {error}")))?;
    if !status.is_success() || body.get("type").and_then(Value::as_str) == Some("error") {
        let message = ["message", "title", "content"]
            .iter()
            .find_map(|key| body.get(key).and_then(Value::as_str))
            .unwrap_or("the request was refused");
        return Err(CoreError::Other(format!("Hidemium: {message}")));
    }
    Ok(body)
}

fn text(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

/// Whether Hidemium keeps the profile on this computer rather than in its
/// cloud, which its API asks to be told.
fn is_local(uuid: &str) -> bool {
    uuid.starts_with("local-")
}

fn profile_row(item: &Value) -> Option<HidemiumProfile> {
    let uuid = text(item, "uuid");
    if uuid.is_empty() {
        return None;
    }
    let proxy_kind = item
        .get("proxy")
        .filter(|proxy| proxy.is_object())
        .map(|proxy| text(proxy, "type"))
        .unwrap_or_default();
    Some(HidemiumProfile {
        name: text(item, "name"),
        os: text(item, "os"),
        browser: text(item, "browser"),
        core_version: text(item, "version"),
        browser_version: text(item, "browser_version"),
        proxy_kind,
        uuid,
    })
}

/// The profiles Hidemium keeps, on this computer and in its cloud, whose
/// names contain `search`.
pub async fn list_profiles(search: &str) -> Result<Vec<HidemiumProfile>> {
    let http = client()?;
    let mut profiles = Vec::new();
    for local in [true, false] {
        let response = http
            .post(endpoint(&format!("/v1/browser/list"), &[("is_local", if local { "true" } else { "false" })]))
            .json(&json!({
                "orderName": 0, "orderLastOpen": 0, "page": 1, "limit": 100,
                "search": search, "status": "", "date_range": ["", ""], "folder_id": [],
            }))
            .send()
            .await
            .map_err(unreachable)?;
        // A team without cloud profiles may be refused the cloud list.
        let Ok(body) = read(response).await else {
            continue;
        };
        let content = body
            .pointer("/data/content")
            .or_else(|| body.get("content"))
            .and_then(Value::as_array);
        profiles.extend(content.into_iter().flatten().filter_map(profile_row));
    }
    profiles.dedup_by(|a, b| a.uuid == b.uuid);
    Ok(profiles)
}

/// One profile's fingerprint and proxy.
pub async fn profile_detail(uuid: &str) -> Result<HidemiumDetail> {
    let response = client()?
        .get(endpoint(&format!("/v2/browser/get-profile-by-uuid/{uuid}"), &[("is_local", if is_local(uuid) { "true" } else { "false" })]))
        .send()
        .await
        .map_err(unreachable)?;
    let body = read(response).await?;
    let content = body.get("content").unwrap_or(&body);
    let config = content.get("config").cloned().unwrap_or(Value::Null);
    let fingerprint = ProfileFingerprint {
        hidemium_uuid: uuid.to_owned(),
        hidemium_name: text(content, "name"),
        platform: text(&config, "os"),
        platform_version: text(&config, "osVersion"),
        browser: text(&config, "browser"),
        core_version: text(&config, "version"),
        browser_version: text(&config, "browserVersion"),
        user_agent: text(&config, "userAgent"),
    };
    let proxy_value = content.get("proxy").filter(|proxy| proxy.is_object());
    let proxy_kind = proxy_value.map(|proxy| text(proxy, "type")).unwrap_or_default();
    let proxy = proxy_value.and_then(manual_proxy);
    let proxy_state = proxy_value.map(proxy_state).unwrap_or_default();
    Ok(HidemiumDetail {
        fingerprint,
        proxy,
        proxy_kind,
        proxy_state,
    })
}

fn proxy_state(proxy: &Value) -> ProxyState {
    let package = proxy.get("proxy_config").filter(|package| package.is_object());
    let usage = package
        .and_then(|package| package.get("proxy_config"))
        .and_then(|config| config.get("usage"));
    let number = |key: &str| usage.and_then(|usage| usage.get(key)).and_then(Value::as_f64);
    ProxyState {
        status: text(proxy, "status").to_ascii_uppercase(),
        expires_at: package.map(|package| text(package, "expired_at")).unwrap_or_default(),
        data_left_mb: number("remaining_mb"),
        data_total_mb: number("total_mb"),
    }
}

/// The proxies in Hidemium's proxy manager that give their address.
pub async fn saved_proxies() -> Result<Vec<SavedProxy>> {
    let response = client()?
        .get(endpoint("/v1/proxy/list", &[]))
        .send()
        .await
        .map_err(unreachable)?;
    let body = read(response).await?;
    let data = body.get("data").unwrap_or(&body);
    let rows = data
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(rows
        .iter()
        .filter_map(|row| {
            let (proxy, password) = manual_proxy(row)?;
            Some(SavedProxy {
                uuid: text(row, "uuid"),
                proxy,
                password,
                status: text(row, "status").to_ascii_uppercase(),
                country: text(row, "country"),
            })
        })
        .collect())
}

/// A Hidemium proxy as the app keeps one, when its address is given.
fn manual_proxy(proxy: &Value) -> Option<(ManualProxy, Option<String>)> {
    let kind = match text(proxy, "type").to_ascii_uppercase().as_str() {
        "HTTP" | "HTTPS" => ProxyKind::Http,
        "SOCKS5" | "SOCKS" => ProxyKind::Socks5,
        _ => return None,
    };
    let host = text(proxy, "ip");
    let port = text(proxy, "port").parse().ok()?;
    if host.is_empty() || port == 0 {
        return None;
    }
    let password = Some(text(proxy, "pass")).filter(|pass| !pass.is_empty());
    Some((
        ManualProxy {
            kind,
            host,
            port,
            user: text(proxy, "user"),
            bypass: String::new(),
        },
        password,
    ))
}

/// The browser core versions Hidemium offers.
pub async fn core_versions() -> Result<CoreVersions> {
    let response = client()?
        .get(format!("{BASE}/v2/browser/get-list-version"))
        .send()
        .await
        .map_err(unreachable)?;
    let body = read(response).await?;
    let versions = body.get("content").or(body.get("data")).unwrap_or(&body);
    Ok(serde_json::from_value(versions.clone()).unwrap_or_default())
}

/// Create a Hidemium profile on this computer with this fingerprint, and
/// this proxy if any. Returns its uuid.
pub async fn create_profile(
    name: &str,
    fingerprint: &ProfileFingerprint,
    proxy: Option<(&ManualProxy, Option<&str>)>,
) -> Result<String> {
    let mut body = json!({
        "name": name,
        "os": fingerprint.platform,
        "osVersion": fingerprint.platform_version,
        "browser": fingerprint.browser,
        "version": fingerprint.core_version,
        "userAgent": fingerprint.user_agent,
        "canvas": true, "webGLImage": "true", "audioContext": "true",
        "webGLMetadata": "true", "clientRectsEnable": "true", "noiseFont": "true",
        "webGPUStatus": "true", "replaceBatteryState": "true",
    });
    if let Some((manual, password)) = proxy {
        body["proxy"] = Value::String(proxy_line(manual, password));
    }
    // On this computer first; a Hidemium without local storage turned on
    // keeps its profiles in the cloud, so the profile goes there instead.
    let created = match create_in(&body, true).await {
        Err(CoreError::Other(message)) if needs_cloud(&message) => create_in(&body, false).await?,
        created => created?,
    };
    let content = created.get("content").or(created.get("data")).unwrap_or(&created);
    let uuid = text(content, "uuid");
    if uuid.is_empty() {
        return Err(CoreError::Other("Hidemium didn't say which profile it created.".into()));
    }
    Ok(uuid)
}

async fn create_in(body: &Value, local: bool) -> Result<Value> {
    let response = client()?
        .post(endpoint("/create-profile-custom", &[("is_local", if local { "true" } else { "false" })]))
        .json(body)
        .send()
        .await
        .map_err(unreachable)?;
    read(response).await
}

/// Whether Hidemium refused a local profile because local storage is off.
fn needs_cloud(message: &str) -> bool {
    message.to_ascii_lowercase().contains("active local")
}

/// Give a Hidemium profile this proxy, so its browser leaves from the same
/// address as the mail.
pub async fn set_profile_proxy(uuid: &str, manual: &ManualProxy, password: Option<&str>) -> Result<()> {
    let response = client()?
        .post(endpoint(&format!("/v2/browser/proxy/update"), &[("is_local", if is_local(uuid) { "true" } else { "false" })]))
        .json(&json!({"browser_update": [{"uuid": uuid, "proxy": proxy_line(manual, password)}]}))
        .send()
        .await
        .map_err(unreachable)?;
    read(response).await.map(drop)
}

/// A proxy as Hidemium writes one: `KIND|host|port|user|password`.
fn proxy_line(manual: &ManualProxy, password: Option<&str>) -> String {
    let kind = match manual.kind {
        ProxyKind::Http => "HTTP",
        ProxyKind::Socks5 | ProxyKind::Socks4a => "SOCKS5",
    };
    let mut line = format!("{kind}|{}|{}", manual.host, manual.port);
    if !manual.user.is_empty() {
        line.push_str(&format!("|{}|{}", manual.user, password.unwrap_or_default()));
    }
    line
}

/// Open `url` in a new tab of the Hidemium profile's browser, starting the
/// browser first when it isn't running.
pub async fn open_url(uuid: &str, url: &str) -> Result<()> {
    let http = client()?;
    let response = http
        .get(endpoint(&format!("/openProfile"), &[("uuid", uuid)]))
        .send()
        .await
        .map_err(unreachable)?;
    let body = read(response).await?;
    let data = body.get("data").unwrap_or(&body);
    let port = data
        .get("remote_port")
        .and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
        .ok_or_else(|| CoreError::Other("Hidemium didn't start the profile's browser.".into()))?;
    // The browser takes a moment to answer once started, longer the first
    // time a cloud profile is opened on this computer.
    let target = new_tab_target(port, url);
    let mut last_error = None;
    for _ in 0..60 {
        match http
            .put(&target)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => return Ok(()),
            Ok(response) => last_error = Some(format!("the browser answered {}", response.status())),
            Err(error) => last_error = Some(error.to_string()),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(CoreError::Network(format!(
        "The Hidemium browser didn't open the page: {}",
        last_error.unwrap_or_default()
    )))
}

/// The DevTools address that opens `url` in a new tab. The browser takes
/// the page from the whole query and decodes it once, so the page is encoded
/// whole: left as it is, its own `&` and `%` would cut it short.
fn new_tab_target(port: u16, url: &str) -> String {
    let encoded = percent_encoding::utf8_percent_encode(url, percent_encoding::NON_ALPHANUMERIC);
    format!("http://127.0.0.1:{port}/json/new?{encoded}")
}

/// A User-Agent for this browser, operating system and version, as such a
/// browser sends.
pub fn user_agent(fingerprint: &ProfileFingerprint) -> String {
    let version = if fingerprint.browser_version.trim().is_empty() {
        format!("{}.0.0.0", fingerprint.core_version.trim().split('.').next().unwrap_or("150"))
    } else {
        fingerprint.browser_version.trim().to_owned()
    };
    let major = version.split('.').next().unwrap_or("150").to_owned();
    let platform = match fingerprint.platform.as_str() {
        "mac" => "Macintosh; Intel Mac OS X 10_15_7".to_owned(),
        "lin" => "X11; Linux x86_64".to_owned(),
        "android" => {
            let release = fingerprint
                .platform_version
                .trim()
                .trim_start_matches("Android")
                .trim();
            format!("Linux; Android {}; K", if release.is_empty() { "10" } else { release })
        }
        "ios" => {
            let release = fingerprint
                .platform_version
                .trim()
                .trim_start_matches("iOS")
                .trim()
                .replace('.', "_");
            format!(
                "iPhone; CPU iPhone OS {} like Mac OS X",
                if release.is_empty() { "18_0".to_owned() } else { release }
            )
        }
        _ => "Windows NT 10.0; Win64; x64".to_owned(),
    };
    let mobile = matches!(fingerprint.platform.as_str(), "android");
    if fingerprint.browser == "firefox" {
        return format!("Mozilla/5.0 ({platform}; rv:{major}.0) Gecko/20100101 Firefox/{major}.0");
    }
    if fingerprint.platform == "ios" {
        return format!(
            "Mozilla/5.0 ({platform}) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/{version} Mobile/15E148 Safari/604.1"
        );
    }
    let chrome = format!(
        "Mozilla/5.0 ({platform}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{version}{} Safari/537.36",
        if mobile { " Mobile" } else { "" }
    );
    match fingerprint.browser.as_str() {
        "edge" => format!("{chrome} Edg/{version}"),
        "opera" | "operagx" => format!("{chrome} OPR/{}.0.0.0", major.parse::<u32>().map_or(120, |m| m.saturating_sub(15))),
        "yandex" => format!("{chrome} YaBrowser/{}.1.0.0", major.parse::<u32>().map_or(25, |m| m / 6)),
        _ => chrome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_whole_sign_in_page_reaches_the_new_tab() {
        let url = "https://accounts.google.com/o/oauth2/v2/auth?client_id=a.b&redirect_uri=http%3A%2F%2F127.0.0.1%3A5%2Fcb&scope=x+y";
        let target = new_tab_target(40000, url);
        let query = target.split_once('?').unwrap().1;
        assert!(!query.contains('&'));
        let decoded = percent_encoding::percent_decode_str(query).decode_utf8().unwrap();
        assert_eq!(decoded, url);
    }

    #[test]
    fn a_hidemium_without_local_storage_creates_in_the_cloud() {
        assert!(needs_cloud("Hidemium: Please active local before create profile"));
        assert!(!needs_cloud("Hidemium: Profile limit reached"));
    }

    #[test]
    fn rotating_sessions_name_themselves_in_the_user_name() {
        let gateway = crate::models::RotatingGateway {
            kind: ProxyKind::Socks5,
            host: "gate.example.net".into(),
            port: 9000,
            user: "alice".into(),
            ..Default::default()
        };
        assert_eq!(gateway.user_for("abc"), "alice-session-abc");
        let custom = crate::models::RotatingGateway {
            session_format: "{user}-session-{session}-lifetime-30".into(),
            ..gateway.clone()
        };
        assert_eq!(custom.proxy_for("abc").user, "alice-session-abc-lifetime-30");
        assert_eq!(custom.proxy_for("abc").port, 9000);
        assert_eq!(proxy_line(&custom.proxy_for("x"), Some("pw")), "SOCKS5|gate.example.net|9000|alice-session-x-lifetime-30|pw");
    }

    #[test]
    fn user_agents_name_the_chosen_browser() {
        let windows_edge = ProfileFingerprint {
            platform: "win".into(),
            browser: "edge".into(),
            browser_version: "150.0.7871.46".into(),
            ..Default::default()
        };
        let agent = user_agent(&windows_edge);
        assert!(agent.contains("Windows NT 10.0"));
        assert!(agent.contains("Chrome/150.0.7871.46"));
        assert!(agent.ends_with("Edg/150.0.7871.46"));

        let android = ProfileFingerprint {
            platform: "android".into(),
            platform_version: "Android 13".into(),
            browser: "chrome".into(),
            core_version: "150".into(),
            ..Default::default()
        };
        let agent = user_agent(&android);
        assert!(agent.contains("Android 13"), "{agent}");
        assert!(agent.contains("Chrome/150.0.0.0 Mobile"), "{agent}");
    }

    #[test]
    fn hidemium_proxies_become_manual_ones() {
        let proxy = json!({"type": "SOCKS5", "ip": "203.0.113.7", "port": "9000", "user": "u", "pass": "p"});
        let (manual, password) = manual_proxy(&proxy).unwrap();
        assert_eq!(manual.kind, ProxyKind::Socks5);
        assert_eq!(manual.port, 9000);
        assert_eq!(password.as_deref(), Some("p"));
        assert_eq!(proxy_line(&manual, password.as_deref()), "SOCKS5|203.0.113.7|9000|u|p");
        // Hidemium's own proxies don't give their address.
        assert!(manual_proxy(&json!({"type": "hidemium_proxy"})).is_none());
    }
}
