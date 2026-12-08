//! Settings → Network: the proxy connections go through (#250).
//!
//! The app's choice is kept in Settings and each account's in its connection
//! settings, with passwords in the keyring. They're handed to `net::proxy`,
//! which every connection asks as it opens, so a change applies to the next
//! connection; open ones are closed and opened again.

use crate::Core;
use crate::accounts::credentials::{self, Slot};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::{
    AccountConfig, ConnectionSecurity, MailProfile, MailProtocol, ProfileFingerprint, ProfileProxy,
    Provider, RotatingGateway, Settings,
};
use crate::net::proxy::{
    self, AccountOverride, AccountProxy, AppProxy, Bypass, Manual, ManualProxy, Owner, ProxyError,
    ProxyKind, ProxyMode, ProxySettings,
};
use std::time::Duration;

/// The keyring owner of the app's own secrets.
const APP: i64 = 0;

/// The keyring owner of the rotating gateway's password: below the app's,
/// above every mail profile's.
const GATEWAY: i64 = -999_999;

/// How a mail profile's proxy is doing, for the Profiles screen.
#[derive(Debug)]
pub struct ProfileHealth {
    /// Connecting through the proxy to the account's mail server, or `None`
    /// for a profile on the app's proxy.
    pub check: Option<NetworkCheck>,
    /// How long that connection took.
    pub latency_ms: Option<u64>,
    /// What Hidemium says of the linked profile's proxy.
    pub hidemium: crate::hidemium::ProxyState,
    /// When the rotating gateway's package runs out, for a profile on it.
    pub gateway_expires_on: String,
}

/// A new session name for the rotating gateway.
fn new_session() -> String {
    format!("{:012x}", rand::random::<u64>() & 0xffff_ffff_ffff)
}

/// The proxy chosen for the account being added, as Settings stores it,
/// with its password.
fn setup_choice() -> std::sync::MutexGuard<'static, Option<(AccountProxy, Option<String>)>> {
    static CHOICE: std::sync::Mutex<Option<(AccountProxy, Option<String>)>> =
        std::sync::Mutex::new(None);
    CHOICE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The app's proxy settings, as Settings shows them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkSettings {
    pub proxy: ProxySettings,
    /// A password is saved for the manual proxy.
    pub password_saved: bool,
}

/// One account's proxy choice, as its settings show it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountNetwork {
    pub proxy: AccountProxy,
    /// A password is saved for the account's own proxy.
    pub password_saved: bool,
}

/// What trying the route of an account's mail came to.
#[derive(Debug)]
pub enum NetworkCheck {
    /// This server answered through the route.
    Answered(String),
    /// No account has a server to try.
    NoServer,
    /// The proxy failed, and said why.
    Proxy(ProxyError),
    /// The connection failed past the proxy, or without one.
    Failed(String),
}

/// How long a check may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// What to do with a saved proxy password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyPassword {
    /// Keep the one saved, if any.
    Keep,
    /// Save this one in its place.
    Set(String),
    /// Forget the one saved.
    Remove,
}

impl Core {
    /// The app's proxy settings.
    pub async fn network_settings(&self) -> Result<NetworkSettings> {
        let proxy = self
            .db
            .read(|conn| Ok(repo::settings::get(conn)?.proxy))
            .await?;
        let password_saved = self.saved_proxy_password(APP).await?.is_some();
        Ok(NetworkSettings {
            proxy,
            password_saved,
        })
    }

    /// Save how the app's connections reach their servers. Connections of
    /// the app, and of the accounts that follow it, open again through the
    /// new route.
    pub async fn set_network_settings(
        &self,
        proxy: ProxySettings,
        password: ProxyPassword,
    ) -> Result<()> {
        let proxy = checked_settings(proxy)?;
        self.store_proxy_password(APP, &proxy.manual, password)
            .await?;
        // Saving asks to try the proxy now, even one that turned the sign-in
        // down a moment ago.
        proxy::try_refused_proxies_again();
        let stored = proxy.clone();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut settings = repo::settings::get(&tx)?;
                settings.proxy = stored;
                repo::settings::set(&tx, &settings)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        let before = proxy::generation();
        self.apply_app_proxy(&proxy).await;
        if proxy::generation() != before {
            let following = self
                .list_account_configs()
                .await?
                .into_iter()
                .filter(|config| config.settings.connection.proxy == AccountProxy::App)
                .map(|config| config.id)
                .collect::<Vec<_>>();
            self.reopen_connections(&following).await;
        }
        Ok(())
    }

    /// One account's proxy choice.
    pub async fn account_network(&self, account_id: i64) -> Result<AccountNetwork> {
        let config = self.account_config(account_id).await?;
        let password_saved = matches!(config.settings.connection.proxy, AccountProxy::Own(_))
            && self.saved_proxy_password(account_id).await?.is_some();
        Ok(AccountNetwork {
            proxy: config.settings.connection.proxy,
            password_saved,
        })
    }

    /// Choose whether an account follows the app's proxy, connects without
    /// one, or has its own. Its connections open again through the new route.
    pub async fn set_account_network(
        &self,
        account_id: i64,
        proxy: AccountProxy,
        password: ProxyPassword,
    ) -> Result<()> {
        if self
            .save_account_network(account_id, proxy, password)
            .await?
        {
            self.reopen_connections(&[account_id]).await;
        }
        Ok(())
    }

    /// Store and apply an account's choice without touching its
    /// connections. Says whether the route in force changed.
    async fn save_account_network(
        &self,
        account_id: i64,
        proxy: AccountProxy,
        password: ProxyPassword,
    ) -> Result<bool> {
        let proxy = match proxy {
            AccountProxy::Own(manual) => AccountProxy::Own(checked_manual(manual)?),
            other => other,
        };
        proxy::try_refused_proxies_again();
        match &proxy {
            AccountProxy::Own(manual) => {
                self.store_proxy_password(account_id, manual, password)
                    .await?;
            }
            // Its password has no use any more.
            AccountProxy::App | AccountProxy::Direct => {
                self.forget_proxy_password(account_id).await?;
            }
        }
        let stored = proxy.clone();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                config.settings.connection.proxy = stored;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        let before = proxy::generation();
        self.apply_account_proxy(account_id, &proxy).await;
        Ok(proxy::generation() != before)
    }

    /// Choose the proxy of the account being added: its sign-in, server
    /// checks and discovery go through it, and the account keeps it once
    /// added. `AccountProxy::App` follows the app's proxy, as before. The
    /// password stays in memory until the account is saved.
    pub fn set_setup_proxy(&self, proxy: AccountProxy, password: Option<String>) -> Result<()> {
        let proxy = match proxy {
            AccountProxy::Own(manual) => AccountProxy::Own(checked_manual(manual)?),
            other => other,
        };
        let password = password.filter(|password| !password.is_empty());
        let choice = match &proxy {
            AccountProxy::App => None,
            AccountProxy::Direct => Some(AccountOverride::Direct),
            AccountProxy::Own(manual) => {
                Some(AccountOverride::Own(Manual::new(manual, password.clone())))
            }
        };
        proxy::try_refused_proxies_again();
        proxy::set_setup(choice);
        *setup_choice() = match proxy {
            AccountProxy::App => None,
            proxy => Some((proxy, password)),
        };
        Ok(())
    }

    /// Give a newly added account the proxy chosen while it was set up, before
    /// its first connection opens.
    pub(crate) async fn keep_setup_proxy(&self, account_id: i64) -> Result<()> {
        proxy::set_setup_user_agent(None);
        let Some((proxy, password)) = setup_choice().clone() else {
            return Ok(());
        };
        let password = password.map_or(ProxyPassword::Keep, ProxyPassword::Set);
        self.save_account_network(account_id, proxy, password)
            .await?;
        // The next account added chooses its own: sharing one route would
        // tie the two together.
        *setup_choice() = None;
        proxy::set_setup(None);
        Ok(())
    }

    /// Whether a password is saved for a mail profile's proxy.
    pub async fn mail_profile_password_saved(&self, profile_id: &str) -> Result<bool> {
        Ok(self
            .saved_proxy_password(profile_owner(profile_id))
            .await?
            .is_some())
    }

    /// Save a mail profile's browser identity and proxy, and give them to
    /// its accounts: their connections open again through the profile's
    /// proxy, and their HTTP requests send its browser's User-Agent.
    ///
    /// A Hidemium proxy is read from the linked Hidemium profile now. A
    /// profile's own proxy is also given to the linked Hidemium profile, so
    /// its browser leaves from the same address as the mail.
    pub async fn set_mail_profile_identity(
        &self,
        profile_id: String,
        mut fingerprint: ProfileFingerprint,
        proxy: ProfileProxy,
        password: ProxyPassword,
    ) -> Result<Settings> {
        let owner = profile_owner(&profile_id);
        fingerprint.hidemium_uuid = fingerprint.hidemium_uuid.trim().to_owned();
        if fingerprint.user_agent.trim().is_empty() && !fingerprint.browser.is_empty() {
            fingerprint.user_agent = crate::hidemium::user_agent(&fingerprint);
        }
        if !fingerprint.hidemium_uuid.is_empty() {
            let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
            if let Some(other) = settings.mail_profiles.iter().find(|profile| {
                profile.id != profile_id
                    && profile.fingerprint.hidemium_uuid == fingerprint.hidemium_uuid
            }) {
                return Err(CoreError::Other(format!(
                    "The profile {} already uses this Hidemium profile. Each profile needs its own.",
                    other.name
                )));
            }
        }
        let (proxy, password) = match proxy {
            ProfileProxy::App => (ProfileProxy::App, ProxyPassword::Remove),
            ProfileProxy::Rotating { session } => {
                let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
                if settings
                    .rotating_gateway
                    .as_ref()
                    .is_none_or(|gateway| gateway.host.trim().is_empty() || gateway.port == 0)
                {
                    return Err(CoreError::Other(
                        "Enter the rotating proxy gateway on the Profiles screen first.".into(),
                    ));
                }
                let session = Some(session.trim().to_owned())
                    .filter(|session| !session.is_empty())
                    .unwrap_or_else(new_session);
                (ProfileProxy::Rotating { session }, ProxyPassword::Remove)
            }
            ProfileProxy::Own(manual) => (ProfileProxy::Own(checked_manual(manual)?), password),
            ProfileProxy::Hidemium(_) => {
                if fingerprint.hidemium_uuid.is_empty() {
                    return Err(CoreError::Other(
                        "Link a Hidemium profile to use its proxy.".into(),
                    ));
                }
                let detail = crate::hidemium::profile_detail(&fingerprint.hidemium_uuid).await?;
                let Some((manual, password)) = detail.proxy else {
                    return Err(CoreError::Other(if detail.proxy_kind.is_empty() {
                        "The Hidemium profile has no proxy.".into()
                    } else {
                        "Hidemium doesn't give the address of this proxy. Choose a SOCKS5 or HTTP proxy in Hidemium, or type it in here.".into()
                    }));
                };
                (
                    ProfileProxy::Hidemium(checked_manual(manual)?),
                    password.map_or(ProxyPassword::Remove, ProxyPassword::Set),
                )
            }
        };
        match &proxy {
            ProfileProxy::App | ProfileProxy::Rotating { .. } => {
                self.forget_proxy_password(owner).await?;
            }
            ProfileProxy::Own(manual) | ProfileProxy::Hidemium(manual) => {
                self.store_proxy_password(owner, manual, password).await?;
            }
        }
        let id = profile_id.clone();
        let settings = self
            .db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                let profile = settings
                    .mail_profiles
                    .iter_mut()
                    .find(|profile| profile.id == id)
                    .ok_or_else(|| CoreError::NotFound(format!("mail profile {id}")))?;
                profile.fingerprint = fingerprint;
                profile.proxy = proxy;
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await?;
        self.spread_profile_proxy(&settings, &profile_id).await?;
        Ok(settings)
    }

    /// Give a profile's proxy to its accounts, and to its Hidemium profile
    /// when the app chose the proxy, so the browser leaves from the same
    /// address as the mail.
    async fn spread_profile_proxy(&self, settings: &Settings, profile_id: &str) -> Result<()> {
        let Some(profile) = settings
            .mail_profiles
            .iter()
            .find(|profile| profile.id == profile_id)
        else {
            return Ok(());
        };
        let uuid = profile.fingerprint.hidemium_uuid.as_str();
        if !uuid.is_empty()
            && matches!(profile.proxy, ProfileProxy::Own(_) | ProfileProxy::Rotating { .. })
            && let Some((manual, password)) = self.resolved_proxy(settings, profile).await
            && let Err(error) =
                crate::hidemium::set_profile_proxy(uuid, &manual, password.as_deref()).await
        {
            tracing::warn!(%error, "could not give the Hidemium profile the proxy");
        }
        for account_id in profile.account_ids.clone() {
            self.apply_profile_identity(account_id, settings).await?;
        }
        Ok(())
    }

    /// The proxy a profile's accounts go through, with its password, or
    /// `None` on the app's proxy or a gateway not set up.
    async fn resolved_proxy(
        &self,
        settings: &Settings,
        profile: &MailProfile,
    ) -> Option<(ManualProxy, Option<String>)> {
        match &profile.proxy {
            ProfileProxy::App => None,
            ProfileProxy::Own(manual) | ProfileProxy::Hidemium(manual) => {
                let password = self
                    .proxy_password_for(profile_owner(&profile.id), manual)
                    .await;
                Some((manual.clone(), password))
            }
            ProfileProxy::Rotating { session } => {
                let gateway = settings.rotating_gateway.as_ref()?;
                if gateway.host.trim().is_empty() || gateway.port == 0 {
                    return None;
                }
                let manual = gateway.proxy_for(session);
                let password = self.proxy_password_for(GATEWAY, &manual).await;
                Some((manual, password))
            }
        }
    }

    /// The rotating gateway, and whether its password is saved.
    pub async fn rotating_gateway(&self) -> Result<(Option<RotatingGateway>, bool)> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let saved = match &settings.rotating_gateway {
            Some(gateway) if !gateway.user.trim().is_empty() => {
                self.saved_proxy_password(GATEWAY).await.ok().flatten().is_some()
            }
            _ => false,
        };
        Ok((settings.rotating_gateway, saved))
    }

    /// Save the rotating gateway, or remove it with `None`. Profiles on it
    /// connect through the new one.
    pub async fn save_rotating_gateway(
        &self,
        gateway: Option<RotatingGateway>,
        password: ProxyPassword,
    ) -> Result<Settings> {
        let gateway = match gateway {
            Some(mut gateway) => {
                let checked = checked_manual(ManualProxy {
                    kind: gateway.kind,
                    host: gateway.host.clone(),
                    port: gateway.port,
                    user: gateway.user.clone(),
                    bypass: String::new(),
                })?;
                gateway.host = checked.host;
                gateway.user = checked.user;
                gateway.session_format = gateway.session_format.trim().to_owned();
                gateway.expires_on = gateway.expires_on.trim().to_owned();
                if !gateway.expires_on.is_empty()
                    && chrono::NaiveDate::parse_from_str(&gateway.expires_on, "%Y-%m-%d").is_err()
                {
                    return Err(CoreError::Other(
                        "Write the expiry date as YYYY-MM-DD, or leave it empty.".into(),
                    ));
                }
                let manual = gateway.proxy_for("x");
                self.store_proxy_password(GATEWAY, &manual, password).await?;
                Some(gateway)
            }
            None => {
                self.forget_proxy_password(GATEWAY).await?;
                None
            }
        };
        let settings = self
            .db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                settings.rotating_gateway = gateway;
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await?;
        let rotating: Vec<String> = settings
            .mail_profiles
            .iter()
            .filter(|profile| matches!(profile.proxy, ProfileProxy::Rotating { .. }))
            .map(|profile| profile.id.clone())
            .collect();
        for profile_id in rotating {
            self.spread_profile_proxy(&settings, &profile_id).await?;
        }
        Ok(settings)
    }

    /// Give a profile on the rotating gateway a new session, and with it a
    /// new address.
    pub async fn new_profile_session(&self, profile_id: String) -> Result<Settings> {
        let id = profile_id.clone();
        let settings = self
            .db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                let profile = settings
                    .mail_profiles
                    .iter_mut()
                    .find(|profile| profile.id == id)
                    .ok_or_else(|| CoreError::NotFound(format!("mail profile {id}")))?;
                let ProfileProxy::Rotating { session } = &mut profile.proxy else {
                    return Err(CoreError::Other(
                        "Only a profile on the rotating proxy gets a new address this way.".into(),
                    ));
                };
                *session = new_session();
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await?;
        proxy::try_refused_proxies_again();
        self.spread_profile_proxy(&settings, &profile_id).await?;
        Ok(settings)
    }

    /// Replace a profile's proxy with a live one from Hidemium's proxy
    /// manager that no other profile uses. Returns the proxy's place, as
    /// `host:port`.
    pub async fn replace_profile_proxy(&self, profile_id: String) -> Result<(Settings, String)> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let profile = settings
            .mail_profiles
            .iter()
            .find(|profile| profile.id == profile_id)
            .ok_or_else(|| CoreError::NotFound(format!("mail profile {profile_id}")))?
            .clone();
        let in_use: Vec<(String, u16, String)> = settings
            .mail_profiles
            .iter()
            .filter_map(|profile| match &profile.proxy {
                ProfileProxy::Own(manual) | ProfileProxy::Hidemium(manual) => {
                    Some((manual.host.clone(), manual.port, manual.user.clone()))
                }
                _ => None,
            })
            .collect();
        let candidates = crate::hidemium::saved_proxies().await?;
        let Some(choice) = candidates.into_iter().find(|candidate| {
            candidate.status == "LIVE"
                && !in_use.iter().any(|(host, port, user)| {
                    *host == candidate.proxy.host
                        && *port == candidate.proxy.port
                        && *user == candidate.proxy.user
                })
        }) else {
            return Err(CoreError::Other(
                "Hidemium's proxy manager has no live proxy that another profile doesn't use. Add proxies there, or use the rotating proxy.".into(),
            ));
        };
        let place = format!("{}:{}", choice.proxy.host, choice.proxy.port);
        let password = choice
            .password
            .map_or(ProxyPassword::Remove, ProxyPassword::Set);
        let settings = self
            .set_mail_profile_identity(
                profile_id,
                profile.fingerprint,
                ProfileProxy::Own(choice.proxy),
                password,
            )
            .await?;
        proxy::try_refused_proxies_again();
        Ok((settings, place))
    }

    /// How a saved profile's proxy is doing: connect through it to the mail
    /// server of the profile's account, and ask Hidemium about the linked
    /// profile's proxy.
    pub async fn check_profile(&self, profile_id: &str) -> Result<ProfileHealth> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let profile = settings
            .mail_profiles
            .iter()
            .find(|profile| profile.id == profile_id)
            .ok_or_else(|| CoreError::NotFound(format!("mail profile {profile_id}")))?;
        let configs = self.list_account_configs().await.unwrap_or_default();
        let (host, port) = profile
            .account_ids
            .first()
            .and_then(|id| configs.iter().find(|config| config.id == *id))
            .map(mail_server)
            .unwrap_or_else(|| ("imap.gmail.com".to_owned(), 993));
        let uuid = profile.fingerprint.hidemium_uuid.clone();
        let hidemium = if uuid.is_empty() {
            Default::default()
        } else {
            match crate::hidemium::profile_detail(&uuid).await {
                Ok(detail) => detail.proxy_state,
                Err(error) => {
                    tracing::debug!(%error, "could not ask Hidemium about the profile's proxy");
                    Default::default()
                }
            }
        };
        let gateway_expires_on = match (&profile.proxy, &settings.rotating_gateway) {
            (ProfileProxy::Rotating { .. }, Some(gateway)) => gateway.expires_on.clone(),
            _ => String::new(),
        };
        let resolved = self.resolved_proxy(&settings, profile).await;
        let (check, latency_ms) = match (&profile.proxy, resolved) {
            (ProfileProxy::App, _) => (None, None),
            (ProfileProxy::Rotating { .. }, None) => (
                Some(NetworkCheck::Failed(
                    "the rotating proxy gateway isn't set up".into(),
                )),
                None,
            ),
            (_, Some((manual, password))) => {
                let started = std::time::Instant::now();
                let check = check_through(&manual, password, &host, port).await;
                let latency = matches!(check, NetworkCheck::Answered(_))
                    .then(|| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
                (Some(check), latency)
            }
            (_, None) => (None, None),
        };
        Ok(ProfileHealth {
            check,
            latency_ms,
            hidemium,
            gateway_expires_on,
        })
    }

    /// Give an account the identity of the profile it's in: the profile's
    /// proxy, when it has one, and its browser's User-Agent.
    pub(crate) async fn apply_profile_identity(
        &self,
        account_id: i64,
        settings: &Settings,
    ) -> Result<()> {
        let profile = profile_of(settings, account_id);
        proxy::set_user_agent(
            account_id,
            profile.map(|profile| profile.fingerprint.user_agent.clone()),
        );
        let Some(profile) = profile else {
            return Ok(());
        };
        // On the app's proxy, the account keeps the proxy it has.
        let Some((manual, password)) = self.resolved_proxy(settings, profile).await else {
            return Ok(());
        };
        let password = password.map_or(ProxyPassword::Remove, ProxyPassword::Set);
        if self
            .save_account_network(account_id, AccountProxy::Own(manual), password)
            .await?
        {
            self.reopen_connections(&[account_id]).await;
        }
        Ok(())
    }

    /// Give every account the User-Agent of the profile it's in, or the
    /// app's.
    pub(crate) async fn refresh_profile_user_agents(&self, settings: &Settings) -> Result<()> {
        let configs = match self.list_account_configs().await {
            Ok(configs) => configs,
            Err(error) => {
                tracing::warn!(%error, "could not list accounts to give them their User-Agent");
                return Ok(());
            }
        };
        for config in configs {
            proxy::set_user_agent(
                config.id,
                profile_of(settings, config.id).map(|profile| profile.fingerprint.user_agent.clone()),
            );
        }
        Ok(())
    }

    /// Let the account about to be added sign in as a member of this profile:
    /// through its proxy, when it has one, and with its User-Agent. Returns
    /// the linked Hidemium profile to sign in through, if any.
    pub async fn set_setup_profile(&self, profile_id: Option<&str>) -> Result<Option<String>> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let Some(profile) = profile_id
            .and_then(|id| settings.mail_profiles.iter().find(|profile| profile.id == id))
        else {
            proxy::set_setup_user_agent(None);
            return Ok(None);
        };
        proxy::set_setup_user_agent(Some(profile.fingerprint.user_agent.clone()));
        if let Some((manual, password)) = self.resolved_proxy(&settings, profile).await {
            self.set_setup_proxy(AccountProxy::Own(manual), password)?;
        }
        Ok(Some(profile.fingerprint.hidemium_uuid.clone()).filter(|uuid| !uuid.is_empty()))
    }

    /// The Hidemium profile an account signs in through, if its profile has
    /// one.
    pub async fn account_hidemium_profile(&self, account_id: i64) -> Result<Option<String>> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        Ok(profile_of(&settings, account_id)
            .map(|profile| profile.fingerprint.hidemium_uuid.clone())
            .filter(|uuid| !uuid.is_empty()))
    }

    /// Try a mail profile's proxy before it's saved: connect through it to
    /// Gmail's IMAP server, without signing in. The password typed in goes
    /// first; without one, the profile's saved password is used.
    pub async fn check_profile_proxy(
        &self,
        profile_id: Option<String>,
        proxy: ProfileProxy,
        hidemium_uuid: String,
        password: Option<String>,
    ) -> Result<NetworkCheck> {
        let (manual, password) = match proxy {
            ProfileProxy::App => return self.check_network(None).await,
            ProfileProxy::Own(manual) => {
                let manual = checked_manual(manual)?;
                let password = match password.filter(|password| !password.is_empty()) {
                    Some(password) => Some(password),
                    None => match &profile_id {
                        Some(id) => self.proxy_password_for(profile_owner(id), &manual).await,
                        None => None,
                    },
                };
                (manual, password)
            }
            ProfileProxy::Rotating { session } => {
                let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
                let Some(gateway) = settings
                    .rotating_gateway
                    .filter(|gateway| !gateway.host.trim().is_empty() && gateway.port != 0)
                else {
                    return Err(CoreError::Other(
                        "Enter the rotating proxy gateway on the Profiles screen first.".into(),
                    ));
                };
                let session = Some(session).filter(|session| !session.trim().is_empty());
                let manual = gateway.proxy_for(session.as_deref().unwrap_or("check"));
                let password = self.proxy_password_for(GATEWAY, &manual).await;
                (manual, password)
            }
            ProfileProxy::Hidemium(_) => {
                let detail = crate::hidemium::profile_detail(hidemium_uuid.trim()).await?;
                let Some((manual, password)) = detail.proxy else {
                    return Err(CoreError::Other(if detail.proxy_kind.is_empty() {
                        "The Hidemium profile has no proxy.".into()
                    } else {
                        "Hidemium doesn't give the address of this proxy.".into()
                    }));
                };
                (checked_manual(manual)?, password)
            }
        };
        proxy::try_refused_proxies_again();
        Ok(check_through(&manual, password, "imap.gmail.com", 993).await)
    }

    pub(crate) async fn forget_mail_profile_secrets(&self, profile_id: &str) {
        if let Err(error) = self.forget_proxy_password(profile_owner(profile_id)).await {
            tracing::warn!(%error, "could not forget a mail profile's proxy password");
        }
    }

    /// Hand the saved proxy settings to the connections, before the first
    /// one opens.
    pub(crate) async fn load_proxy_settings(&self) -> Result<()> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        self.apply_app_proxy(&settings.proxy).await;
        for config in self.list_account_configs().await? {
            self.apply_account_proxy(config.id, &config.settings.connection.proxy)
                .await;
        }
        self.refresh_profile_user_agents(&settings).await
    }

    /// Try the route an account's mail takes now: open a connection to its
    /// incoming server, through the proxy if it has one, without signing in.
    /// `account_id` names the account; without it, the first account that
    /// follows the app's proxy is tried.
    pub async fn check_network(&self, account_id: Option<i64>) -> Result<NetworkCheck> {
        let configs = self.list_account_configs().await?;
        let config = match account_id {
            Some(id) => configs.into_iter().find(|config| config.id == id),
            None => configs
                .into_iter()
                .find(|config| config.settings.connection.proxy == AccountProxy::App),
        };
        let Some((scheme, host, port)) = config.as_ref().and_then(incoming_server) else {
            return Ok(NetworkCheck::NoServer);
        };
        let owner = config.map_or(Owner::App, |config| config.proxy_owner());
        let connected = tokio::time::timeout(
            CHECK_TIMEOUT,
            proxy::connect_for(owner, scheme, &host, port),
        )
        .await;
        Ok(match connected {
            Ok(Ok(_stream)) => NetworkCheck::Answered(host),
            Ok(Err(error)) => {
                let message = error.to_string();
                match error
                    .into_inner()
                    .map(|inner| inner.downcast::<ProxyError>())
                {
                    Some(Ok(proxy_error)) => NetworkCheck::Proxy(*proxy_error),
                    _ => NetworkCheck::Failed(message),
                }
            }
            Err(_) => NetworkCheck::Failed(format!("{host} didn't answer in time")),
        })
    }

    /// Stop using a removed account's proxy.
    pub(crate) fn forget_account_proxy(account_id: i64) {
        proxy::set_account(account_id, None);
    }

    async fn apply_app_proxy(&self, settings: &ProxySettings) {
        let app = match settings.mode {
            ProxyMode::System => AppProxy::System,
            ProxyMode::Direct => AppProxy::Direct,
            ProxyMode::Manual => {
                let password = self.proxy_password_for(APP, &settings.manual).await;
                AppProxy::Manual(Manual::new(&settings.manual, password))
            }
        };
        proxy::set_app(app);
    }

    async fn apply_account_proxy(&self, account_id: i64, choice: &AccountProxy) {
        let choice = match choice {
            AccountProxy::App => None,
            AccountProxy::Direct => Some(AccountOverride::Direct),
            AccountProxy::Own(manual) => {
                let password = self.proxy_password_for(account_id, manual).await;
                Some(AccountOverride::Own(Manual::new(manual, password)))
            }
        };
        proxy::set_account(account_id, choice);
    }

    /// The password of a proxy that asks for a user name. A keyring that
    /// can't be read leaves it out, so the proxy says it wants one.
    async fn proxy_password_for(&self, owner: i64, manual: &ManualProxy) -> Option<String> {
        if manual.user.trim().is_empty() {
            return None;
        }
        match self.saved_proxy_password(owner).await {
            Ok(password) => password,
            Err(error) => {
                tracing::warn!(owner, %error, "could not read the proxy password");
                None
            }
        }
    }

    async fn saved_proxy_password(&self, owner: i64) -> Result<Option<String>> {
        match credentials::load_async(self.credentials.clone(), owner, Slot::ProxyPassword).await {
            Ok(password) if !password.is_empty() => Ok(Some(password)),
            Ok(_) => Ok(None),
            Err(CoreError::CredentialStoreUnavailable(message)) => {
                Err(CoreError::CredentialStoreUnavailable(message))
            }
            Err(_) => Ok(None),
        }
    }

    async fn store_proxy_password(
        &self,
        owner: i64,
        manual: &ManualProxy,
        password: ProxyPassword,
    ) -> Result<()> {
        // A proxy without a user name takes no password.
        if manual.user.trim().is_empty() {
            return self.forget_proxy_password(owner).await;
        }
        match password {
            ProxyPassword::Keep => Ok(()),
            ProxyPassword::Remove => self.forget_proxy_password(owner).await,
            ProxyPassword::Set(password) if password.is_empty() => {
                self.forget_proxy_password(owner).await
            }
            ProxyPassword::Set(password) => {
                if manual.kind == ProxyKind::Socks5 && password.len() > 255 {
                    return Err(CoreError::Other(
                        "The password is longer than a SOCKS5 proxy accepts.".into(),
                    ));
                }
                credentials::store_async(
                    self.credentials.clone(),
                    owner,
                    Slot::ProxyPassword,
                    password,
                )
                .await
            }
        }
    }

    async fn forget_proxy_password(&self, owner: i64) -> Result<()> {
        match credentials::delete_async(self.credentials.clone(), owner, Slot::ProxyPassword).await
        {
            Ok(()) => Ok(()),
            Err(CoreError::CredentialStoreUnavailable(message)) => {
                Err(CoreError::CredentialStoreUnavailable(message))
            }
            // Nothing was saved.
            Err(_) => Ok(()),
        }
    }

    async fn account_config(&self, account_id: i64) -> Result<AccountConfig> {
        self.db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))
    }

    /// Close and reopen the connections of these accounts, so they take the
    /// route chosen now. HTTP clients shared between requests are built again
    /// on their next request.
    async fn reopen_connections(&self, accounts: &[i64]) {
        for &account_id in accounts {
            self.restart_actor(account_id).await;
        }
        for (account_id, handle) in self.cal_handles.read().await.iter() {
            if accounts.contains(account_id) {
                handle.nudge();
            }
        }
        for (account_id, handle) in self.card_handles.read().await.iter() {
            if accounts.contains(account_id) {
                handle.nudge();
            }
        }
    }
}

/// Connect through a proxy to `host`:`port`, without signing in.
async fn check_through(
    manual: &ManualProxy,
    password: Option<String>,
    host: &str,
    port: u16,
) -> NetworkCheck {
    let server = Manual::new(manual, password).server;
    let connected = tokio::time::timeout(
        CHECK_TIMEOUT,
        proxy::connect(&proxy::Route::Proxy(server), host, port),
    )
    .await;
    match connected {
        Ok(Ok(_stream)) => NetworkCheck::Answered(host.into()),
        Ok(Err(error)) => {
            let message = error.to_string();
            match error
                .into_inner()
                .map(|inner| inner.downcast::<ProxyError>())
            {
                Some(Ok(proxy_error)) => NetworkCheck::Proxy(*proxy_error),
                _ => NetworkCheck::Failed(message),
            }
        }
        Err(_) => NetworkCheck::Failed(format!("{host} didn't answer in time")),
    }
}

/// The mail server an account's mail comes from, for checking its proxy.
fn mail_server(config: &AccountConfig) -> (String, u16) {
    match config.provider {
        Provider::Gmail => ("imap.gmail.com".into(), 993),
        Provider::Microsoft => ("outlook.office365.com".into(), 993),
        Provider::Generic => incoming_server(config)
            .map(|(_, host, port)| (host, port))
            .filter(|(host, _)| !host.is_empty())
            .unwrap_or_else(|| ("imap.gmail.com".into(), 993)),
    }
}

/// The profile an account is in.
fn profile_of(settings: &Settings, account_id: i64) -> Option<&MailProfile> {
    settings
        .mail_profiles
        .iter()
        .find(|profile| profile.account_ids.contains(&account_id))
}

/// The keyring owner of a mail profile's proxy password: a number no
/// account has, as accounts' are positive and the app's is 0.
fn profile_owner(profile_id: &str) -> i64 {
    // FNV-1a, which stays the same from one run to the next.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in profile_id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    -1_000_000 - i64::try_from(hash % 1_000_000_000_000_000).unwrap_or(0)
}

/// Where an account's mail comes from, as a connection opens it: the
/// scheme the system's settings know it by, the server and the port.
fn incoming_server(config: &AccountConfig) -> Option<(&'static str, String, u16)> {
    let encrypted = config.settings.connection.incoming_security == ConnectionSecurity::Tls;
    match config.mail_protocol {
        MailProtocol::Imap => Some((
            if encrypted { "imaps" } else { "imap" },
            config.incoming_host.clone(),
            config.incoming_port,
        )),
        MailProtocol::Pop3 => Some((
            if encrypted { "pop3s" } else { "pop3" },
            config.incoming_host.clone(),
            config.incoming_port,
        )),
        MailProtocol::Jmap => {
            let url = url::Url::parse(&config.jmap_url).ok()?;
            Some((
                "https",
                url.host_str()?.to_owned(),
                url.port_or_known_default()?,
            ))
        }
        MailProtocol::Gmail => Some(("https", "gmail.googleapis.com".into(), 443)),
        MailProtocol::Local => None,
    }
}

/// The settings with a manual proxy that can be used, or why not.
fn checked_settings(mut settings: ProxySettings) -> Result<ProxySettings> {
    let manual = std::mem::take(&mut settings.manual);
    settings.manual = if settings.mode == ProxyMode::Manual {
        checked_manual(manual)?
    } else {
        // Kept for later, as typed, when it's not in use.
        manual
    };
    Ok(settings)
}

fn checked_manual(mut manual: ManualProxy) -> Result<ManualProxy> {
    let host = manual.host.trim();
    // An IPv6 address may come in brackets, as in a URL.
    manual.host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
        .to_owned();
    manual.user = manual.user.trim().to_owned();
    manual.bypass = manual.bypass.trim().to_owned();
    if manual.host.is_empty() || manual.port == 0 {
        return Err(CoreError::Other(
            "Enter the proxy's server and port.".into(),
        ));
    }
    proxy::check_server_name(&manual.host).map_err(|_| {
        CoreError::Other(format!("{} isn't a server name or address.", manual.host))
    })?;
    if manual.kind == ProxyKind::Socks4a {
        return Err(CoreError::Other("Choose a SOCKS5 or HTTP proxy.".into()));
    }
    if manual.kind == ProxyKind::Socks5 && manual.user.len() > 255 {
        return Err(CoreError::Other(
            "The user name is longer than a SOCKS5 proxy accepts.".into(),
        ));
    }
    let unreadable = Bypass::unreadable(&manual.bypass);
    if !unreadable.is_empty() {
        return Err(CoreError::Other(format!(
            "{} can't be read as server names or addresses.",
            unreadable.join(", ")
        )));
    }
    Ok(manual)
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;
