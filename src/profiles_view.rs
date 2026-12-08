//! The Profiles screen (`ProfilesUi`): each profile with its account,
//! Hidemium profile and proxy; how each proxy is doing; and the rotating
//! proxy gateway. See `docs/profiles.md`.

use super::*;
use chrono::{Local, NaiveDate, NaiveDateTime};
use hidemail_core::models::{MailProfile, ProfileProxy, RotatingGateway, Settings};
use hidemail_core::net::proxy::{ManualProxy, ProxyKind};
use hidemail_core::{Core, NetworkCheck, ProfileHealth, ProxyPassword};
use std::collections::HashMap;
use slint::SharedString;
use std::time::{Duration, Instant};

/// How long checks stay fresh before opening the screen checks again.
const FRESH: Duration = Duration::from_secs(10 * 60);

struct Env {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

/// What the screen knows of one profile's proxy.
#[derive(Clone, Default)]
struct Health {
    /// As `ProfileCardRow.status`.
    status: i32,
    text: String,
    expiry: String,
    /// As `ProfileCardRow.expiry-level`.
    level: i32,
}

thread_local! {
    static ENV: RefCell<Option<Env>> = const { RefCell::new(None) };
    static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
    static HEALTH: RefCell<HashMap<String, Health>> = RefCell::new(HashMap::new());
    static CHECKED_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn with_core(work: impl FnOnce(Arc<Core>, slint::Weak<AppWindow>, &tokio::runtime::Handle)) {
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(core) = env
            .state
            .borrow()
            .core
            .as_ref()
            .map(|core| core.file_core())
        else {
            return;
        };
        work(core, env.app.clone(), &env.runtime);
    });
}

fn say(app: &AppWindow, message: impl Into<SharedString>, failed: bool) {
    let ui = app.global::<ProfilesUi>();
    ui.set_status(message.into());
    ui.set_status_failed(failed);
}

fn kind_name(kind: ProxyKind) -> &'static str {
    match kind {
        ProxyKind::Http => "HTTP",
        ProxyKind::Socks5 => "SOCKS5",
        ProxyKind::Socks4a => "SOCKS4a",
    }
}

fn place(manual: &ManualProxy) -> String {
    format!("{} {}:{}", kind_name(manual.kind), manual.host, manual.port)
}

/// The proxy as the card shows it, never with its password.
fn proxy_label(profile: &MailProfile, settings: &Settings) -> String {
    match &profile.proxy {
        ProfileProxy::App => "the app's proxy (Settings → Network)".into(),
        ProfileProxy::Own(manual) => place(manual),
        ProfileProxy::Hidemium(manual) => format!("Hidemium's {}", place(manual)),
        ProfileProxy::Rotating { session } => match &settings.rotating_gateway {
            Some(gateway) if !gateway.host.is_empty() => format!(
                "rotating {}:{} · session {session}",
                gateway.host, gateway.port
            ),
            _ => format!("rotating gateway, not set up · session {session}"),
        },
    }
}

/// How a check came out, as the card shows it.
fn health_of(result: &ProfileHealth) -> Health {
    let hidemium_dead = result.hidemium.status == "DIE";
    let (mut status, mut text) = match &result.check {
        None => (4, String::new()),
        Some(NetworkCheck::Answered(host)) => (
            2,
            match result.latency_ms {
                Some(ms) => format!("Reached {host} in {ms} ms."),
                None => format!("Reached {host}."),
            },
        ),
        Some(NetworkCheck::NoServer) => (0, String::new()),
        Some(NetworkCheck::Proxy(error)) => (3, error.to_string()),
        Some(NetworkCheck::Failed(detail)) => (3, detail.clone()),
    };
    if hidemium_dead {
        if status == 4 {
            status = 3;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str("Hidemium marks the browser's proxy dead.");
    }
    let today = Local::now().date_naive();
    let expires = NaiveDateTime::parse_from_str(&result.hidemium.expires_at, "%Y-%m-%d %H:%M:%S")
        .map(|at| at.date())
        .ok()
        .or_else(|| NaiveDate::parse_from_str(&result.gateway_expires_on, "%Y-%m-%d").ok());
    let mut level = 0;
    let mut expiry = String::new();
    if let Some(date) = expires {
        let days = (date - today).num_days();
        let shown = date.format("%Y-%m-%d");
        (level, expiry) = if days < 0 {
            (3, format!("Ran out on {shown}."))
        } else if days <= 3 {
            (2, format!("Runs out on {shown}, in {days} days."))
        } else {
            (1, format!("Runs out on {shown}."))
        };
    }
    if let (Some(left), Some(total)) = (result.hidemium.data_left_mb, result.hidemium.data_total_mb)
        && total > 0.0
    {
        if !expiry.is_empty() {
            expiry.push(' ');
        }
        expiry.push_str(&format!(
            "{:.2} GB of {:.2} GB data left.",
            left / 1000.0,
            total / 1000.0
        ));
        level = level.max(if left <= 0.0 {
            3
        } else if left / total < 0.1 {
            2
        } else {
            1
        });
    }
    Health {
        status,
        text,
        expiry,
        level,
    }
}

/// Show the profiles, with what the checks found.
fn rebuild(app: &AppWindow) {
    let Some(settings) = SETTINGS.with_borrow(Clone::clone) else {
        return;
    };
    let accounts: Vec<AccountRow> = app.get_connected_accounts().iter().collect();
    let health = HEALTH.with_borrow(Clone::clone);
    let rows: Vec<ProfileCardRow> = settings
        .mail_profiles
        .iter()
        .map(|profile| {
            let account = profile
                .account_ids
                .first()
                .and_then(|id| accounts.iter().find(|row| i64::from(row.id) == *id));
            let known = health.get(&profile.id).cloned().unwrap_or_else(|| Health {
                status: if profile.proxy.is_app() { 4 } else { 0 },
                ..Health::default()
            });
            ProfileCardRow {
                id: profile.id.as_str().into(),
                name: profile.name.as_str().into(),
                color: parse_marker_color(&profile.color)
                    .unwrap_or_else(|| slint::Color::from_rgb_u8(107, 114, 128)),
                account: account.map(|row| row.email.clone()).unwrap_or_default(),
                provider: account.map(|row| row.provider.clone()).unwrap_or_default(),
                account_count: i32::try_from(profile.account_ids.len()).unwrap_or(i32::MAX),
                hidemium: profile.fingerprint.hidemium_name.as_str().into(),
                linked: !profile.fingerprint.hidemium_uuid.is_empty(),
                proxy: proxy_label(profile, &settings).into(),
                rotating: matches!(profile.proxy, ProfileProxy::Rotating { .. }),
                status: known.status,
                status_text: known.text.into(),
                expiry: known.expiry.into(),
                expiry_level: known.level,
            }
        })
        .collect();
    let count = |test: &dyn Fn(&ProfileCardRow) -> bool| {
        i32::try_from(rows.iter().filter(|row| test(row)).count()).unwrap_or(i32::MAX)
    };
    let ui = app.global::<ProfilesUi>();
    ui.set_dead(count(&|row| row.status == 3));
    ui.set_expiring(count(&|row| row.expiry_level == 2));
    ui.set_expired(count(&|row| row.expiry_level == 3));
    ui.set_crowded(count(&|row| row.account_count > 1));
    ui.set_rows(ModelRc::new(VecModel::from(rows)));
}

fn show_gateway(app: &AppWindow, gateway: Option<&RotatingGateway>, password_saved: bool) {
    let ui = app.global::<ProfilesUi>();
    ui.set_gateway_set(gateway.is_some_and(|gateway| !gateway.host.is_empty()));
    ui.set_gateway_password_saved(password_saved);
    // What is being typed in stays.
    if ui.get_gateway_open() {
        return;
    }
    let gateway = gateway.cloned().unwrap_or_default();
    ui.set_gateway_kind_index(i32::from(gateway.kind == ProxyKind::Http));
    ui.set_gateway_host(gateway.host.into());
    ui.set_gateway_port(if gateway.port == 0 {
        SharedString::new()
    } else {
        gateway.port.to_string().into()
    });
    ui.set_gateway_user(gateway.user.into());
    ui.set_gateway_password(SharedString::new());
    ui.set_gateway_format(gateway.session_format.into());
    ui.set_gateway_expires(gateway.expires_on.into());
}

/// Read the profiles and the gateway again; check the proxies when the last
/// checks are old.
pub(super) fn refresh() {
    with_core(|core, weak, runtime| {
        runtime.spawn(async move {
            let settings = core.get_settings().await;
            let gateway = core.rotating_gateway().await;
            let _ = weak.upgrade_in_event_loop(move |app| {
                match settings {
                    Ok(settings) => SETTINGS.set(Some(settings)),
                    Err(error) => {
                        say(&app, format!("Could not read the profiles: {error}"), true);
                        return;
                    }
                }
                if let Ok((gateway, saved)) = &gateway {
                    show_gateway(&app, gateway.as_ref(), *saved);
                }
                rebuild(&app);
                let stale = CHECKED_AT
                    .get()
                    .is_none_or(|at| at.elapsed() > FRESH);
                if stale && app.get_active_view() == "profiles" {
                    check_all(&app);
                }
            });
        });
    });
}

/// Check one profile's proxy, showing it as checking meanwhile.
fn check(app: &AppWindow, profile_id: String) {
    HEALTH.with_borrow_mut(|health| {
        let entry = health.entry(profile_id.clone()).or_default();
        entry.status = 1;
    });
    rebuild(app);
    with_core(|core, weak, runtime| {
        runtime.spawn(async move {
            let result = core.check_profile(&profile_id).await;
            let _ = weak.upgrade_in_event_loop(move |app| {
                let health = match result {
                    Ok(result) => health_of(&result),
                    Err(error) => Health {
                        status: 3,
                        text: error.to_string(),
                        ..Health::default()
                    },
                };
                HEALTH.with_borrow_mut(|known| known.insert(profile_id, health));
                rebuild(&app);
            });
        });
    });
}

/// Check every profile, one after another.
fn check_all(app: &AppWindow) {
    let Some(settings) = SETTINGS.with_borrow(Clone::clone) else {
        return;
    };
    let ids: Vec<String> = settings
        .mail_profiles
        .iter()
        .map(|profile| profile.id.clone())
        .collect();
    if ids.is_empty() {
        return;
    }
    CHECKED_AT.set(Some(Instant::now()));
    let ui = app.global::<ProfilesUi>();
    ui.set_checking_all(true);
    HEALTH.with_borrow_mut(|health| {
        for id in &ids {
            health.entry(id.clone()).or_default().status = 1;
        }
    });
    rebuild(app);
    with_core(|core, weak, runtime| {
        runtime.spawn(async move {
            for id in ids {
                let result = core.check_profile(&id).await;
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let health = match result {
                        Ok(result) => health_of(&result),
                        Err(error) => Health {
                            status: 3,
                            text: error.to_string(),
                            ..Health::default()
                        },
                    };
                    HEALTH.with_borrow_mut(|known| known.insert(id, health));
                    rebuild(&app);
                });
            }
            let _ = weak.upgrade_in_event_loop(|app| {
                app.global::<ProfilesUi>().set_checking_all(false);
            });
        });
    });
}

fn new_ip(profile_id: String) {
    with_core(|core, weak, runtime| {
        runtime.spawn(async move {
            let result = core.new_profile_session(profile_id.clone()).await;
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(settings) => {
                    SETTINGS.set(Some(settings));
                    say(&app, "The profile has a new session on the rotating gateway.", false);
                    check(&app, profile_id);
                }
                Err(error) => say(&app, format!("Could not get a new address: {error}"), true),
            });
        });
    });
}

fn replace(profile_id: String) {
    with_core(|core, weak, runtime| {
        if let Some(app) = weak.upgrade() {
            say(&app, "Looking for a live proxy in Hidemium…", false);
        }
        runtime.spawn(async move {
            let result = core.replace_profile_proxy(profile_id.clone()).await;
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok((settings, place)) => {
                    SETTINGS.set(Some(settings));
                    say(
                        &app,
                        format!("The profile now uses {place} from Hidemium's proxy manager."),
                        false,
                    );
                    check(&app, profile_id);
                }
                Err(error) => say(&app, format!("Could not replace the proxy: {error}"), true),
            });
        });
    });
}

fn save_gateway(app: &AppWindow) {
    let ui = app.global::<ProfilesUi>();
    let Some(port) = ui
        .get_gateway_port()
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
    else {
        say(app, "Enter the gateway's server and port.", true);
        return;
    };
    let gateway = RotatingGateway {
        kind: if ui.get_gateway_kind_index() == 1 {
            ProxyKind::Http
        } else {
            ProxyKind::Socks5
        },
        host: ui.get_gateway_host().trim().to_owned(),
        port,
        user: ui.get_gateway_user().trim().to_owned(),
        session_format: ui.get_gateway_format().trim().to_owned(),
        expires_on: ui.get_gateway_expires().trim().to_owned(),
    };
    let typed = ui.get_gateway_password().to_string();
    let password = if typed.is_empty() {
        ProxyPassword::Keep
    } else {
        ProxyPassword::Set(typed)
    };
    with_core(|core, weak, runtime| {
        runtime.spawn(async move {
            let result = core.save_rotating_gateway(Some(gateway), password).await;
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(settings) => {
                    SETTINGS.set(Some(settings));
                    let ui = app.global::<ProfilesUi>();
                    ui.set_gateway_open(false);
                    ui.set_gateway_password(SharedString::new());
                    say(&app, "Gateway saved. Profiles on the rotating proxy use it now.", false);
                    CHECKED_AT.set(None);
                    refresh();
                }
                Err(error) => say(&app, format!("Could not save the gateway: {error}"), true),
            });
        });
    });
}

fn remove_gateway() {
    with_core(|core, weak, runtime| {
        runtime.spawn(async move {
            let result = core
                .save_rotating_gateway(None, ProxyPassword::Remove)
                .await;
            let _ = weak.upgrade_in_event_loop(move |app| match result {
                Ok(settings) => {
                    SETTINGS.set(Some(settings));
                    let ui = app.global::<ProfilesUi>();
                    ui.set_gateway_open(false);
                    say(&app, "Gateway removed. Profiles on the rotating proxy can't connect until you set one up or change their proxy.", false);
                    refresh();
                }
                Err(error) => say(&app, format!("Could not remove the gateway: {error}"), true),
            });
        });
    });
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    ENV.set(Some(Env {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
    }));
    let ui = app.global::<ProfilesUi>();
    ui.on_refresh(refresh);
    let weak = app.as_weak();
    ui.on_check(move |profile_id| {
        if let Some(app) = weak.upgrade() {
            check(&app, profile_id.to_string());
        }
    });
    let weak = app.as_weak();
    ui.on_check_all(move || {
        if let Some(app) = weak.upgrade() {
            check_all(&app);
        }
    });
    ui.on_new_ip(|profile_id| new_ip(profile_id.to_string()));
    ui.on_replace(|profile_id| replace(profile_id.to_string()));
    let weak = app.as_weak();
    ui.on_delete(move |profile_id| {
        if let Some(app) = weak.upgrade() {
            app.invoke_delete_mail_profile(profile_id.clone());
            HEALTH.with_borrow_mut(|health| health.remove(profile_id.as_str()));
            refresh();
        }
    });
    let weak = app.as_weak();
    ui.on_save_gateway(move || {
        if let Some(app) = weak.upgrade() {
            save_gateway(&app);
        }
    });
    ui.on_remove_gateway(remove_gateway);
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidemail_core::hidemium::ProxyState;

    fn result(check: Option<NetworkCheck>, hidemium: ProxyState, gateway: &str) -> ProfileHealth {
        ProfileHealth {
            check,
            latency_ms: Some(120),
            hidemium,
            gateway_expires_on: gateway.into(),
        }
    }

    #[test]
    fn checks_become_card_states() {
        let live = health_of(&result(
            Some(NetworkCheck::Answered("imap.gmail.com".into())),
            ProxyState::default(),
            "",
        ));
        assert_eq!(live.status, 2);
        assert!(live.text.contains("120 ms"));

        let dead = health_of(&result(
            Some(NetworkCheck::Failed("refused".into())),
            ProxyState::default(),
            "",
        ));
        assert_eq!(dead.status, 3);

        // The app's proxy, with the browser's proxy dead in Hidemium.
        let browser_dead = health_of(&result(
            None,
            ProxyState {
                status: "DIE".into(),
                ..ProxyState::default()
            },
            "",
        ));
        assert_eq!(browser_dead.status, 3);

        let ran_out = health_of(&result(None, ProxyState::default(), "2000-01-01"));
        assert_eq!(ran_out.level, 3);

        let soon = (Local::now().date_naive() + chrono::Days::new(2)).format("%Y-%m-%d").to_string();
        assert_eq!(health_of(&result(None, ProxyState::default(), &soon)).level, 2);

        let low_data = health_of(&result(
            None,
            ProxyState {
                expires_at: "2999-01-01 00:00:00".into(),
                data_left_mb: Some(300.0),
                data_total_mb: Some(5000.0),
                ..ProxyState::default()
            },
            "",
        ));
        assert_eq!(low_data.level, 2);
        assert!(low_data.expiry.contains("0.30 GB of 5.00 GB"));
    }
}
