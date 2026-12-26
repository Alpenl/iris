//! Process-wide, opt-in account. Only display data crosses into the UI.
//! Jobs run serially on the caller's background executor, never while rendering.
mod oauth;
#[cfg(test)]
mod tests;

use std::time::{Duration, SystemTime};

use iris_base::rt::CancelToken;
use iris_core::vault::CredentialVault;
use iris_plugin_host::{PrivatePlugin, PrivatePluginError, list_private_plugins};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;

pub use oauth::{BrowserLogin, Grant};

use crate::service::{self, Service};
use crate::{AppModel, PluginBatchOutcome, SessionPort};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Google,
    Github,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Restore,
    Login(Provider),
    Link(Provider),
    AuthorizeGithub,
    Discover,
    Logout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountError {
    Unavailable,
    Expired,
    Conflict,
    Vault,
    Denied,
    Timeout,
    Cancelled,
    GithubAuthorization,
    Limit,
    LocalLogoutOnly,
}

impl From<service::Error> for AccountError {
    fn from(error: service::Error) -> Self {
        match error {
            service::Error::Unauthorized => Self::Expired,
            service::Error::Conflict => Self::Conflict,
            service::Error::Unavailable => Self::Unavailable,
        }
    }
}

#[derive(Deserialize)]
pub struct Profile {
    pub google: Option<String>,
    pub github: Option<String>,
    github_app: String,
}

impl Profile {
    fn valid(&self) -> bool {
        (self.google.is_some() || self.github.is_some())
            && self.google.as_ref().is_none_or(|s| {
                !s.trim().is_empty()
                    && s.chars().count() <= 64
                    && !s
                        .chars()
                        .any(|c| c.is_control() || iris_core::text::is_bidi_format(c))
            })
            && self.github.as_ref().is_none_or(|s| slug(s))
            && slug(&self.github_app)
    }

    pub fn repository_settings_url(&self) -> String {
        format!(
            "https://github.com/apps/{}/installations/new",
            self.github_app
        )
    }
}

fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Credentials {
    session: String,
    github: Option<GithubGrant>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct GithubGrant {
    token: String,
    expires_at: SystemTime,
}

impl GithubGrant {
    fn remaining(&self) -> Option<Duration> {
        self.expires_at
            .duration_since(SystemTime::now())
            .ok()
            .filter(|d| !d.is_zero() && *d <= Duration::from_secs(28_800))
    }
}

fn valid_id(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

impl Credentials {
    fn valid(&self) -> bool {
        valid_id(&self.session)
            && self.github.as_ref().is_none_or(|grant| {
                let t = &grant.token;
                t.starts_with("ghu_")
                    && t.len() > 4
                    && t.len() <= 1024
                    && t.bytes().all(|c| c.is_ascii_graphic())
            })
    }

    fn active_github(&self) -> Option<&GithubGrant> {
        self.github.as_ref().filter(|g| g.remaining().is_some())
    }
}

enum State {
    Unchecked,
    Guest,
    SignedIn(Profile, Credentials),
}

pub struct Account {
    service: Service,
    vault: CredentialVault,
    state: State,
    session_cancel: CancelToken,
    pending: Option<(Action, CancelToken)>,
    exchanging: bool,
    error: Option<AccountError>,
    plugins: Option<Vec<PrivatePlugin>>,
}

impl Account {
    pub fn configured() -> Option<Self> {
        Some(Self::new(Service::configured()?, CredentialVault::system()))
    }

    fn new(service: Service, vault: CredentialVault) -> Self {
        Self {
            service,
            vault,
            state: State::Unchecked,
            session_cancel: CancelToken::new(),
            pending: None,
            exchanging: false,
            error: None,
            plugins: None,
        }
    }

    pub fn unchecked(&self) -> bool {
        matches!(self.state, State::Unchecked)
    }

    pub fn profile(&self) -> Option<&Profile> {
        match &self.state {
            State::SignedIn(profile, _) => Some(profile),
            _ => None,
        }
    }

    pub fn github_access_remaining(&self) -> Option<Duration> {
        let State::SignedIn(_, credentials) = &self.state else {
            return None;
        };
        credentials.github.as_ref()?.remaining()
    }

    pub fn github_authorized(&self) -> bool {
        self.github_access_remaining().is_some()
    }

    pub fn plugins(&self) -> Option<&[PrivatePlugin]> {
        self.github_access_remaining()?;
        self.plugins.as_deref()
    }

    pub fn error(&self) -> Option<AccountError> {
        self.error
    }

    pub fn pending(&self) -> Option<Action> {
        self.pending.as_ref().map(|(action, _)| *action)
    }

    pub fn cancellable(&self) -> bool {
        !self.exchanging
            && matches!(
                self.pending(),
                Some(
                    Action::Login(_) | Action::Link(_) | Action::AuthorizeGithub | Action::Discover
                )
            )
    }

    pub fn cancel(&self) {
        if self.cancellable()
            && let Some((_, cancel)) = &self.pending
        {
            cancel.cancel();
        }
    }

    pub fn shutdown(&self) {
        self.session_cancel.cancel();
        if let Some((_, cancel)) = &self.pending {
            cancel.cancel();
        }
    }

    pub fn begin(&mut self, action: Action) -> Option<AccountJob> {
        if self.pending.is_some() {
            return None;
        }
        // A stale "sign in" button in a second window must never turn into "link".
        let allowed = match action {
            // Reopening the account page also checks for expiry or revocation
            // after an account merge on another device.
            Action::Restore => !matches!(self.state, State::Guest),
            Action::Login(_) => matches!(self.state, State::Guest),
            Action::Link(Provider::Google) => self.profile().is_some_and(|p| p.google.is_none()),
            Action::Link(Provider::Github) => self.profile().is_some_and(|p| p.github.is_none()),
            Action::AuthorizeGithub => self.profile()?.github.is_some(),
            Action::Discover => self.github_authorized(),
            Action::Logout => !matches!(self.state, State::Guest),
        };
        if !allowed {
            return None;
        }
        let credentials = match &self.state {
            State::SignedIn(_, credentials) => Some(credentials.clone()),
            _ => None,
        };
        let cancel = CancelToken::new();
        self.pending = Some((action, cancel.clone()));
        self.error = None;
        if matches!(
            action,
            Action::Logout | Action::Discover | Action::AuthorizeGithub
        ) {
            self.plugins = None;
        }
        if action == Action::Logout {
            self.session_cancel.cancel();
        }
        Some(AccountJob {
            service: self.service.clone(),
            vault: self.vault.clone(),
            action,
            credentials,
            cancel,
        })
    }

    /// Once the browser grants access the server may commit an account link.
    /// Stop offering cancellation before the exchange is sent.
    pub fn begin_exchange(&mut self, grant: &Grant) -> bool {
        if self.exchanging
            || !self.pending.as_ref().is_some_and(|(_, cancel)| {
                !cancel.is_cancelled() && cancel.same_token(&grant.job.cancel)
            })
        {
            return false;
        }
        self.exchanging = true;
        true
    }

    pub fn finish(&mut self, result: Result<Completion, AccountError>) {
        let Some((action, cancel)) = self.pending.take() else {
            return;
        };
        self.exchanging = false;
        // Expiry may already have removed credentials on the background worker.
        // Keep that decision even if Cancel raced the last HTTP response.
        if cancel.is_cancelled()
            && !matches!(
                &result,
                Ok(Completion(Change::Guest(_)))
                    | Err(AccountError::GithubAuthorization | AccountError::Vault)
            )
        {
            return;
        }
        match result.map(|c| c.0) {
            Ok(Change::SignedIn(profile, credentials)) => {
                // Linking Google leaves the active GitHub grant and its downloads intact.
                if !matches!(&self.state, State::SignedIn(previous, current)
                    if *current == credentials && previous.github == profile.github)
                {
                    self.invalidate_plugins();
                }
                self.state = State::SignedIn(profile, credentials);
            }
            Ok(Change::Guest(error)) => {
                self.invalidate_plugins();
                self.state = State::Guest;
                self.error = error;
            }
            Ok(Change::Plugins(plugins)) => self.plugins = Some(plugins),
            Err(error) => {
                if error == AccountError::GithubAuthorization {
                    self.invalidate_plugins();
                    if let State::SignedIn(_, credentials) = &mut self.state {
                        credentials.github = None;
                    }
                }
                if action == Action::Logout || error == AccountError::Vault {
                    self.invalidate_plugins();
                    self.state = State::Unchecked;
                }
                self.error = Some(error);
            }
        }
    }

    fn invalidate_plugins(&mut self) {
        self.session_cancel.cancel();
        self.session_cancel = CancelToken::new();
        self.plugins = None;
    }

    pub fn install<S: SessionPort>(
        &self,
        app: &mut AppModel<S>,
        plugin: &PrivatePlugin,
    ) -> Result<PluginBatchOutcome, String> {
        if self.pending.is_none()
            && self
                .plugins()
                .is_some_and(|plugins| plugins.contains(plugin))
            && let State::SignedIn(_, credentials) = &self.state
            && let Some(grant) = credentials.active_github()
        {
            return app.install_private_plugin(
                plugin.clone(),
                grant.token.clone(),
                self.session_cancel.clone(),
            );
        }
        Err(app
            .active_ui_locale()
            .pick("请刷新私有插件列表", "Refresh the private plugin list")
            .into())
    }
}

pub struct AccountJob {
    service: Service,
    vault: CredentialVault,
    action: Action,
    credentials: Option<Credentials>,
    cancel: CancelToken,
}

pub enum Step {
    Browser(Box<BrowserLogin>),
    Done(Completion),
}

pub struct Completion(Change);

enum Change {
    Guest(Option<AccountError>),
    SignedIn(Profile, Credentials),
    Plugins(Vec<PrivatePlugin>),
}

impl AccountJob {
    fn read(&self) -> Result<Option<Credentials>, AccountError> {
        let Some(secret) = self
            .vault
            .try_get_secret("iris:account", &self.service.origin())
            .map_err(|_| AccountError::Vault)?
        else {
            return Ok(None);
        };
        let value: Credentials = serde_json::from_str(&secret).map_err(|_| AccountError::Vault)?;
        value
            .valid()
            .then_some(Some(value))
            .ok_or(AccountError::Vault)
    }

    fn save(&self, new: Option<&Credentials>) -> Result<(), AccountError> {
        if self.read()? != self.credentials {
            return Err(AccountError::Vault);
        }
        let data = new
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| AccountError::Vault)?;
        self.vault
            .set_secret("iris:account", &self.service.origin(), data.as_deref())
            .map_err(|_| AccountError::Vault)
    }

    fn request<T: DeserializeOwned>(
        &self,
        path: &str,
        body: serde_json::Value,
    ) -> Result<T, AccountError> {
        let session = self.credentials.as_ref().map(|c| c.session.as_str());
        let result = self
            .service
            .post(path, session, body.to_string().as_bytes(), &self.cancel)?;
        serde_json::from_slice(&result).map_err(|_| AccountError::Unavailable)
    }

    fn profile(&self) -> Result<Profile, AccountError> {
        let profile: Profile = self.request("/v1/auth/me", json!({}))?;
        profile
            .valid()
            .then_some(profile)
            .ok_or(AccountError::Unavailable)
    }

    pub fn run(mut self) -> Result<Step, AccountError> {
        if matches!(self.action, Action::Restore | Action::Logout) && self.credentials.is_none() {
            self.credentials = self.read()?;
            if self.credentials.is_none() {
                return Ok(Step::Done(Completion(Change::Guest(None))));
            }
        }
        let change = match self.action {
            Action::Restore => self.restore(),
            Action::Logout => {
                self.save(None)?;
                let warning = match self.request::<serde_json::Value>("/v1/auth/logout", json!({}))
                {
                    Ok(_) | Err(AccountError::Expired) => None,
                    Err(_) => Some(AccountError::LocalLogoutOnly),
                };
                Ok(Change::Guest(warning))
            }
            Action::Discover => self.discover(),
            Action::Login(p) | Action::Link(p) => return self.start_login(p),
            Action::AuthorizeGithub => return self.start_login(Provider::Github),
        };
        self.complete(change).map(Step::Done)
    }

    fn complete(&self, change: Result<Change, AccountError>) -> Result<Completion, AccountError> {
        if matches!(change, Err(AccountError::Expired)) && self.credentials.is_some() {
            self.save(None)?;
            return Ok(Completion(Change::Guest(Some(AccountError::Expired))));
        }
        if matches!(change, Err(AccountError::GithubAuthorization))
            && let Some(mut credentials) = self.credentials.clone()
        {
            credentials.github = None;
            self.save(Some(&credentials))?;
        }
        change.map(Completion)
    }

    fn restore(&self) -> Result<Change, AccountError> {
        let profile = self.profile()?;
        let mut credentials = self.credentials.clone().ok_or(AccountError::Vault)?;
        // GitHub access expires well before the Iris session. Forget only the
        // expired grant, preserving the linked identity and the Iris sign-in.
        if credentials.github.is_some()
            && (credentials.active_github().is_none() || profile.github.is_none())
        {
            credentials.github = None;
            self.save(Some(&credentials))?;
        }
        Ok(Change::SignedIn(profile, credentials))
    }

    fn discover(&self) -> Result<Change, AccountError> {
        let login = self
            .profile()?
            .github
            .ok_or(AccountError::GithubAuthorization)?;
        let grant = self
            .credentials
            .as_ref()
            .and_then(Credentials::active_github)
            .ok_or(AccountError::GithubAuthorization)?;
        list_private_plugins(&grant.token, &login, &self.cancel)
            .map(Change::Plugins)
            .map_err(|error| match error {
                PrivatePluginError::Unauthorized => AccountError::GithubAuthorization,
                PrivatePluginError::Unavailable => AccountError::Unavailable,
                PrivatePluginError::Limit => AccountError::Limit,
                PrivatePluginError::Cancelled => AccountError::Cancelled,
            })
    }
}
