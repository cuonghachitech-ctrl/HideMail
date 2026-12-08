//! The profile editor's Fingerprint and Proxy tabs (`ProfileIdentity`): the
//! Hidemium profile a mail profile's accounts sign in through, the browser
//! they present, and the proxy they connect through. The core keeps them
//! with the profile and gives them to its accounts.

use super::*;
use hidemail_core::Core;
use hidemail_core::NetworkCheck;
use hidemail_core::ProxyPassword;
use hidemail_core::hidemium::{self, CoreVersions};
use hidemail_core::models::{ProfileFingerprint, ProfileProxy};
use hidemail_core::net::proxy::{ManualProxy, ProxyKind};
use slint::SharedString;

const PLATFORMS: [&str; 5] = ["win", "mac", "lin", "android", "ios"];
const BROWSERS: [&str; 9] = [
    "chrome", "edge", "opera", "brave", "firefox", "yandex", "operagx", "chromium", "safari",
];
/// Core versions offered while Hidemium can't be asked.
const FALLBACK_CORES: [&str; 5] = ["157", "156", "155", "153", "150"];

struct Env {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

thread_local! {
    static ENV: RefCell<Option<Env>> = const { RefCell::new(None) };
    /// The profile the editor shows, or empty for a new one.
    static EDITING: RefCell<String> = const { RefCell::new(String::new()) };
    /// The versions Hidemium offers, once it has said.
    static VERSIONS: RefCell<CoreVersions> = RefCell::new(CoreVersions::new());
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

fn index_of(list: &[&str], value: &str) -> i32 {
    list.iter()
        .position(|item| *item == value)
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or(0)
}

fn pick<'a>(list: &[&'a str], index: i32) -> &'a str {
    usize::try_from(index)
        .ok()
        .and_then(|index| list.get(index))
        .copied()
        .unwrap_or(list[0])
}

fn random(below: u64) -> u64 {
    use std::hash::BuildHasher;
    let seed = std::collections::hash_map::RandomState::new().hash_one(std::time::SystemTime::now());
    seed % below.max(1)
}

/// The core versions offered for a platform, newest first, as majors.
fn cores_for(platform: &str) -> Vec<String> {
    let mut majors = VERSIONS.with_borrow(|versions| {
        versions
            .get(platform)
            .into_iter()
            .flatten()
            .filter_map(|version| version.split('.').next())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    if majors.is_empty() {
        majors = FALLBACK_CORES.iter().map(|core| (*core).to_owned()).collect();
    }
    majors.sort_by_key(|major| std::cmp::Reverse(major.parse::<u32>().unwrap_or(0)));
    majors.dedup();
    majors
}

fn set_cores(ui: &ProfileIdentity, platform: &str, chosen: &str) {
    let cores = cores_for(platform);
    let index = cores.iter().position(|core| core == chosen).unwrap_or(0);
    let rows = cores
        .iter()
        .map(|core| SharedString::from(core.as_str()))
        .collect::<Vec<_>>();
    ui.set_core_versions(ModelRc::new(VecModel::from(rows)));
    ui.set_core_index(i32::try_from(index).unwrap_or(0));
}

fn chosen_core(ui: &ProfileIdentity) -> String {
    let index = usize::try_from(ui.get_core_index()).unwrap_or(0);
    ui.get_core_versions()
        .row_data(index)
        .map(|core| core.to_string())
        .unwrap_or_else(|| FALLBACK_CORES[0].to_owned())
}

/// A browser version of this core major, as such a browser has: one Hidemium
/// lists, or one numbered as Chrome's builds are.
fn shuffled_version(platform: &str, major: &str) -> String {
    let listed = VERSIONS.with_borrow(|versions| {
        versions
            .get(platform)
            .into_iter()
            .flatten()
            .filter(|version| version.split('.').count() == 4 && version.split('.').next() == Some(major))
            .cloned()
            .collect::<Vec<_>>()
    });
    if !listed.is_empty() {
        let index = usize::try_from(random(listed.len() as u64)).unwrap_or(0);
        return listed[index].clone();
    }
    let number = major.parse::<u64>().unwrap_or(150);
    // Chrome's build numbers grow by about 33 a release: 7871 for 150,
    // 8103 for 157.
    let build = (7871 + i64::try_from(number).unwrap_or(150).saturating_sub(150) * 33).max(1000)
        as u64
        + random(8);
    format!("{number}.0.{build}.{}", 20 + random(200))
}

/// The fingerprint the tab shows.
fn fingerprint(ui: &ProfileIdentity) -> ProfileFingerprint {
    let linked = ui.get_hidemium_mode() == 2;
    ProfileFingerprint {
        hidemium_uuid: if linked { ui.get_hidemium_uuid().to_string() } else { String::new() },
        hidemium_name: if linked { ui.get_hidemium_name().to_string() } else { String::new() },
        platform: pick(&PLATFORMS, ui.get_platform_index()).to_owned(),
        platform_version: ui.get_platform_version().trim().to_owned(),
        browser: pick(&BROWSERS, ui.get_browser_index()).to_owned(),
        core_version: chosen_core(ui),
        browser_version: ui.get_browser_version().trim().to_owned(),
        user_agent: ui.get_user_agent().trim().to_owned(),
    }
}

fn show_fingerprint(ui: &ProfileIdentity, fingerprint: &ProfileFingerprint) {
    let platform = if fingerprint.platform.is_empty() { "win" } else { &fingerprint.platform };
    ui.set_platform_index(index_of(&PLATFORMS, platform));
    ui.set_platform_version(fingerprint.platform_version.as_str().into());
    ui.set_browser_index(index_of(&BROWSERS, &fingerprint.browser));
    let major = fingerprint.core_version.split('.').next().unwrap_or_default();
    set_cores(ui, platform, major);
    ui.set_browser_version(fingerprint.browser_version.as_str().into());
    ui.set_user_agent(fingerprint.user_agent.as_str().into());
}

fn regenerate_user_agent(ui: &ProfileIdentity) {
    let mut fingerprint = fingerprint(ui);
    fingerprint.user_agent.clear();
    ui.set_user_agent(hidemium::user_agent(&fingerprint).into());
}

fn proxy_kind_index(kind: ProxyKind) -> i32 {
    i32::from(kind == ProxyKind::Http)
}

/// The proxy the tab shows, or why it can't be used.
fn proxy(ui: &ProfileIdentity) -> Result<ProfileProxy, String> {
    Ok(match ui.get_proxy_mode() {
        1 => ProfileProxy::Hidemium(ManualProxy::default()),
        3 => ProfileProxy::Rotating {
            session: ui.get_session().trim().to_owned(),
        },
        2 => {
            let port = ui
                .get_port()
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| "Enter the proxy's server and port.".to_owned())?;
            ProfileProxy::Own(ManualProxy {
                kind: if ui.get_kind_index() == 1 { ProxyKind::Http } else { ProxyKind::Socks5 },
                host: ui.get_host().trim().to_owned(),
                port,
                user: ui.get_user().trim().to_owned(),
                bypass: String::new(),
            })
        }
        _ => ProfileProxy::App,
    })
}

/// A profile holds one account: choosing one leaves the others out.
fn choose_member(app: &AppWindow, account_id: i32) {
    let members = app.get_profile_members();
    for index in 0..members.row_count() {
        if let Some(mut row) = members.row_data(index) {
            let checked = row.id == account_id && !row.checked;
            if row.checked != checked {
                row.checked = checked;
                members.set_row_data(index, row);
            }
        }
    }
    count_members(app);
}

fn count_members(app: &AppWindow) {
    let checked = app
        .get_profile_members()
        .iter()
        .filter(|member| member.checked)
        .count();
    app.global::<ProfileIdentity>()
        .set_members_checked(i32::try_from(checked).unwrap_or(i32::MAX));
}

/// Fill the tabs for a profile, or a new one for an empty id.
fn load(app: &AppWindow, profile_id: &str) {
    EDITING.set(profile_id.to_owned());
    count_members(app);
    let ui = app.global::<ProfileIdentity>();
    ui.set_hidemium_status(SharedString::new());
    ui.set_hidemium_profiles(ModelRc::new(VecModel::from(Vec::<HidemiumProfileRow>::new())));
    ui.set_hidemium_search(SharedString::new());
    ui.set_proxy_status(SharedString::new());
    ui.set_proxy_failed(false);
    ui.set_password(SharedString::new());
    ui.set_password_saved(false);
    // A new profile starts as a recent Chrome on Windows, with a Hidemium
    // profile of its own: it signs in only there.
    let new_profile = ProfileFingerprint {
        platform: "win".into(),
        browser: "chrome".into(),
        ..Default::default()
    };
    show_fingerprint(&ui, &new_profile);
    ui.set_hidemium_mode(1);
    ui.set_hidemium_uuid(SharedString::new());
    ui.set_hidemium_name(SharedString::new());
    ui.set_proxy_mode(0);
    ui.set_session(SharedString::new());
    ui.set_kind_index(0);
    ui.set_host(SharedString::new());
    ui.set_port(SharedString::new());
    ui.set_user(SharedString::new());
    let major = chosen_core(&ui);
    ui.set_browser_version(shuffled_version("win", &major).into());
    regenerate_user_agent(&ui);
    let profile_id = profile_id.to_owned();
    with_core(|core, weak, runtime| {
        runtime.spawn(async move {
            let versions = hidemium::core_versions().await.ok();
            let settings = core.get_settings().await.ok();
            let saved = if profile_id.is_empty() {
                false
            } else {
                core.mail_profile_password_saved(&profile_id).await.unwrap_or(false)
            };
            let _ = weak.upgrade_in_event_loop(move |app| {
                if EDITING.with_borrow(|editing| *editing != profile_id) {
                    return;
                }
                let ui = app.global::<ProfileIdentity>();
                if let Some(versions) = versions {
                    VERSIONS.set(versions);
                }
                let profile = settings.as_ref().and_then(|settings| {
                    settings
                        .mail_profiles
                        .iter()
                        .find(|profile| profile.id == profile_id)
                });
                let Some(profile) = profile else {
                    // The versions Hidemium offers, for the new profile.
                    let platform = pick(&PLATFORMS, ui.get_platform_index());
                    set_cores(&ui, platform, "");
                    let major = chosen_core(&ui);
                    ui.set_browser_version(shuffled_version(platform, &major).into());
                    regenerate_user_agent(&ui);
                    return;
                };
                if !profile.fingerprint.is_empty() {
                    show_fingerprint(&ui, &profile.fingerprint);
                }
                let linked = !profile.fingerprint.hidemium_uuid.is_empty();
                // A profile without one is offered a new one: it signs in only there.
                ui.set_hidemium_mode(if linked { 2 } else { 1 });
                ui.set_hidemium_uuid(profile.fingerprint.hidemium_uuid.as_str().into());
                ui.set_hidemium_name(profile.fingerprint.hidemium_name.as_str().into());
                match &profile.proxy {
                    ProfileProxy::App => ui.set_proxy_mode(0),
                    ProfileProxy::Hidemium(_) => ui.set_proxy_mode(1),
                    ProfileProxy::Rotating { session } => {
                        ui.set_proxy_mode(3);
                        ui.set_session(session.as_str().into());
                    }
                    ProfileProxy::Own(manual) => {
                        ui.set_proxy_mode(2);
                        ui.set_kind_index(proxy_kind_index(manual.kind));
                        ui.set_host(manual.host.as_str().into());
                        ui.set_port(manual.port.to_string().into());
                        ui.set_user(manual.user.as_str().into());
                    }
                }
                ui.set_password_saved(saved);
            });
        });
    });
}

fn search_hidemium(search: String) {
    with_core(|_core, weak, runtime| {
        if let Some(app) = weak.upgrade() {
            let ui = app.global::<ProfileIdentity>();
            ui.set_hidemium_busy(true);
            ui.set_hidemium_status("Asking Hidemium…".into());
        }
        runtime.spawn(async move {
            let listed = hidemium::list_profiles(search.trim()).await;
            let _ = weak.upgrade_in_event_loop(move |app| {
                let ui = app.global::<ProfileIdentity>();
                ui.set_hidemium_busy(false);
                match listed {
                    Ok(profiles) => {
                        ui.set_hidemium_status(if profiles.is_empty() {
                            "No Hidemium profile has that name.".into()
                        } else {
                            SharedString::new()
                        });
                        let rows = profiles
                            .into_iter()
                            .map(|profile| HidemiumProfileRow {
                                summary: profile_summary(&profile).into(),
                                uuid: profile.uuid.into(),
                                name: profile.name.into(),
                            })
                            .collect::<Vec<_>>();
                        ui.set_hidemium_profiles(ModelRc::new(VecModel::from(rows)));
                    }
                    Err(error) => ui.set_hidemium_status(error.to_string().into()),
                }
            });
        });
    });
}

fn profile_summary(profile: &hidemium::HidemiumProfile) -> String {
    let platform = match profile.os.as_str() {
        "win" => "Windows",
        "mac" => "macOS",
        "lin" => "Linux",
        "android" => "Android",
        "ios" => "iOS",
        other => other,
    };
    let mut summary = format!("{platform} · {} {}", profile.browser, profile.core_version);
    if !profile.browser_version.is_empty() {
        summary.push_str(&format!(" ({})", profile.browser_version));
    }
    match profile.proxy_kind.as_str() {
        "" => summary.push_str(" · no proxy"),
        kind => summary.push_str(&format!(" · {kind} proxy")),
    }
    summary
}

fn link_hidemium(uuid: String) {
    with_core(|_core, weak, runtime| {
        if let Some(app) = weak.upgrade() {
            app.global::<ProfileIdentity>()
                .set_hidemium_status("Reading the Hidemium profile…".into());
        }
        runtime.spawn(async move {
            let detail = hidemium::profile_detail(&uuid).await;
            let _ = weak.upgrade_in_event_loop(move |app| {
                let ui = app.global::<ProfileIdentity>();
                match detail {
                    Ok(detail) => {
                        let mut fingerprint = detail.fingerprint;
                        if fingerprint.user_agent.is_empty() {
                            fingerprint.user_agent = hidemium::user_agent(&fingerprint);
                        }
                        ui.set_hidemium_uuid(fingerprint.hidemium_uuid.as_str().into());
                        ui.set_hidemium_name(fingerprint.hidemium_name.as_str().into());
                        show_fingerprint(&ui, &fingerprint);
                        ui.set_hidemium_status(match detail.proxy_kind.as_str() {
                            "" => "This Hidemium profile has no proxy.".into(),
                            _ if detail.proxy.is_none() => {
                                "Hidemium doesn't give the address of this profile's proxy, so mail can't use it. Type one in on the Proxy tab.".into()
                            }
                            _ => SharedString::new(),
                        });
                        if detail.proxy.is_some() && ui.get_proxy_mode() == 0 {
                            ui.set_proxy_mode(1);
                        }
                    }
                    Err(error) => ui.set_hidemium_status(error.to_string().into()),
                }
            });
        });
    });
}

fn check_proxy(app: &AppWindow) {
    let ui = app.global::<ProfileIdentity>();
    let chosen = match proxy(&ui) {
        Ok(proxy) => proxy,
        Err(message) => {
            ui.set_proxy_failed(true);
            ui.set_proxy_status(message.into());
            return;
        }
    };
    let uuid = ui.get_hidemium_uuid().to_string();
    let password = Some(ui.get_password().to_string()).filter(|password| !password.is_empty());
    let profile_id = EDITING.with_borrow(|id| Some(id.clone()).filter(|id| !id.is_empty()));
    ui.set_proxy_checking(true);
    ui.set_proxy_failed(false);
    ui.set_proxy_status("Connecting through the proxy…".into());
    with_core(|core, weak, runtime| {
        runtime.spawn(async move {
            let checked = core
                .check_profile_proxy(profile_id, chosen, uuid, password)
                .await;
            let _ = weak.upgrade_in_event_loop(move |app| {
                let ui = app.global::<ProfileIdentity>();
                ui.set_proxy_checking(false);
                let (failed, message) = match checked {
                    Ok(NetworkCheck::Answered(host)) => {
                        (false, format!("The proxy works: {host} answered through it."))
                    }
                    Ok(NetworkCheck::NoServer) => {
                        (false, "No account follows the app's proxy to try it with.".to_owned())
                    }
                    Ok(NetworkCheck::Proxy(error)) => (true, error.to_string()),
                    Ok(NetworkCheck::Failed(detail)) => (true, detail),
                    Err(error) => (true, error.to_string()),
                };
                ui.set_proxy_failed(failed);
                ui.set_proxy_status(message.into());
            });
        });
    });
}

/// Save the tabs to the profile `profile_id` named `name`, making its
/// Hidemium profile first when asked to. Runs on the UI thread, as the
/// profile's name and color are saved.
pub(super) fn save(
    app: &AppWindow,
    core: &Arc<Core>,
    runtime: &tokio::runtime::Handle,
    profile_id: &str,
    name: &str,
) -> Result<(), String> {
    let ui = app.global::<ProfileIdentity>();
    let chosen_proxy = proxy(&ui)?;
    let mut fingerprint = fingerprint(&ui);
    if fingerprint.user_agent.is_empty() {
        fingerprint.user_agent = hidemium::user_agent(&fingerprint);
    }
    let typed = ui.get_password().to_string();
    let password = if !typed.is_empty() {
        ProxyPassword::Set(typed)
    } else if ui.get_password_saved() {
        ProxyPassword::Keep
    } else {
        ProxyPassword::Remove
    };
    if ui.get_hidemium_mode() == 1 {
        let uuid = runtime
            .block_on(hidemium::create_profile(name, &fingerprint, None))
            .map_err(|error| error.to_string())?;
        fingerprint.hidemium_uuid = uuid.clone();
        fingerprint.hidemium_name = name.to_owned();
        ui.set_hidemium_mode(2);
        ui.set_hidemium_uuid(uuid.into());
        ui.set_hidemium_name(name.into());
    }
    runtime
        .block_on(core.set_mail_profile_identity(
            profile_id.to_owned(),
            fingerprint,
            chosen_proxy,
            password,
        ))
        .map(drop)
        .map_err(|error| error.to_string())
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
    let ui = app.global::<ProfileIdentity>();
    let weak = app.as_weak();
    ui.on_load(move |profile_id| {
        if let Some(app) = weak.upgrade() {
            load(&app, profile_id.as_str());
        }
    });
    let weak = app.as_weak();
    ui.on_members_changed(move || {
        if let Some(app) = weak.upgrade() {
            count_members(&app);
        }
    });
    let weak = app.as_weak();
    ui.on_choose_member(move |account_id| {
        if let Some(app) = weak.upgrade() {
            choose_member(&app, account_id);
        }
    });
    ui.on_search_hidemium(|search| search_hidemium(search.to_string()));
    ui.on_link_hidemium(|uuid| link_hidemium(uuid.to_string()));
    let weak = app.as_weak();
    ui.on_platform_changed(move || {
        if let Some(app) = weak.upgrade() {
            let ui = app.global::<ProfileIdentity>();
            let platform = pick(&PLATFORMS, ui.get_platform_index());
            set_cores(&ui, platform, &chosen_core(&ui));
            ui.set_platform_version(SharedString::new());
            regenerate_user_agent(&ui);
        }
    });
    let weak = app.as_weak();
    let shuffle = move || {
        if let Some(app) = weak.upgrade() {
            let ui = app.global::<ProfileIdentity>();
            let platform = pick(&PLATFORMS, ui.get_platform_index());
            ui.set_browser_version(shuffled_version(platform, &chosen_core(&ui)).into());
            regenerate_user_agent(&ui);
        }
    };
    ui.on_core_changed(shuffle.clone());
    ui.on_shuffle_version(shuffle);
    let weak = app.as_weak();
    ui.on_regenerate_user_agent(move || {
        if let Some(app) = weak.upgrade() {
            regenerate_user_agent(&app.global::<ProfileIdentity>());
        }
    });
    let weak = app.as_weak();
    ui.on_check_proxy(move || {
        if let Some(app) = weak.upgrade() {
            check_proxy(&app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffled_versions_keep_the_core_major() {
        let version = shuffled_version("win", "150");
        assert!(version.starts_with("150.0."), "{version}");
        assert_eq!(version.split('.').count(), 4);
    }
}
