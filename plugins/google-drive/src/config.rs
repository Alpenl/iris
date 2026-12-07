//! Multi-account data model, 2048-byte vault guard, `SourceDescriptor` mapping,
//! and strict 1-in-flight serial `StorageQueue` for `State*` / `Secret*` operations.

use std::collections::{BTreeSet, VecDeque};

use iris_plugin_sdk::{
    api::{
        is_valid_id,
        v2::{
            ErrorCode, Id,
            source::SourceDescriptor,
            task::{CredentialBucket, Task},
        },
    },
    client::Host,
};
use serde::{Deserialize, Serialize};

pub const STATE_KEY_ACCOUNTS: &str = "accounts";
pub const ACCOUNTS_SCHEMA: u32 = 1;
pub const MAX_ACCOUNTS: usize = 24;
pub const MAX_STATE_BYTES: usize = 48 * 1024;
pub const MAX_SECRET_BYTES: usize = 2048;

pub const BROWSE_MIN_TTL_SECS: u64 = 300;
pub const RESOLVE_MIN_TTL_SECS: u64 = 2700;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    DesktopLoopback,
    DesktopPaste,
    DeviceCode,
    RefreshToken,
    AccessToken,
}

impl AuthMode {
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::DesktopLoopback => "PKCE 一键",
            Self::DesktopPaste => "PKCE 粘贴",
            Self::DeviceCode => "设备码",
            Self::RefreshToken => "刷新令牌",
            Self::AccessToken => "临时令牌",
        }
    }

    pub const fn modal_mode_key(self) -> &'static str {
        match self {
            Self::DesktopLoopback => "desktop_loopback",
            Self::DesktopPaste => "desktop_paste",
            Self::DeviceCode => "device_code",
            Self::RefreshToken | Self::AccessToken => "token_import",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RootPreference {
    #[default]
    Hub,
    MyDrive,
    SharedWithMe,
    Starred,
    SharedDrives,
    Folder {
        id: String,
    },
}

impl RootPreference {
    pub fn from_select_key(key: &str) -> Self {
        match key {
            "mydrive" => Self::MyDrive,
            "shared" => Self::SharedWithMe,
            "starred" => Self::Starred,
            "drives" => Self::SharedDrives,
            _ => Self::Hub,
        }
    }

    pub fn select_key(&self) -> &'static str {
        match self {
            Self::Hub => "hub",
            Self::MyDrive => "mydrive",
            Self::SharedWithMe => "shared",
            Self::Starred => "starred",
            Self::SharedDrives => "drives",
            Self::Folder { .. } => "hub",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Hub => "全部位置",
            Self::MyDrive => "我的云端硬盘",
            Self::SharedWithMe => "与我共享",
            Self::Starred => "已加星标",
            Self::SharedDrives => "共享云端硬盘",
            Self::Folder { .. } => "指定目录",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    pub account_id: String,
    pub email: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
    pub client_id: String,
    pub auth_mode: AuthMode,
    #[serde(default)]
    pub default_root: RootPreference,
    #[serde(default)]
    pub acknowledge_abuse: bool,
    pub credential_key: String,
    #[serde(default)]
    pub needs_reauth: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountsState {
    pub schema: u32,
    pub accounts: Vec<AccountRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSecret {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_epoch: Option<u64>,
}

impl AccountSecret {
    /// Serializes `AccountSecret` for `SecretWrite`, enforcing the host's hard `<= 2048` byte
    /// per-secret cap. If a large Google `access_token` pushes the JSON over `2048` bytes while
    /// `refresh_token` is present, drops `access_token` and `expires_at_epoch` from the persisted
    /// vault blob (retaining them in guest memory `TokenCache`).
    pub fn encode_for_vault(&self) -> Result<String, ErrorCode> {
        let full = serde_json::to_string(self).map_err(|_| ErrorCode::Internal)?;
        if full.len() <= MAX_SECRET_BYTES {
            return Ok(full);
        }
        if self.refresh_token.is_some() {
            let trimmed = Self {
                client_secret: self.client_secret.clone(),
                refresh_token: self.refresh_token.clone(),
                access_token: None,
                expires_at_epoch: None,
            };
            let compact = serde_json::to_string(&trimmed).map_err(|_| ErrorCode::Internal)?;
            if compact.len() <= MAX_SECRET_BYTES {
                return Ok(compact);
            }
        }
        Err(ErrorCode::QuotaExceeded)
    }

    pub fn can_refresh(&self, client_id: &str) -> bool {
        !client_id.trim().is_empty()
            && self
                .refresh_token
                .as_deref()
                .is_some_and(|rt| !rt.trim().is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedToken {
    pub access_token: String,
    pub expires_at_epoch: Option<u64>,
}

impl CachedToken {
    pub fn is_fresh(&self, now_secs: u64, min_ttl_secs: u64, can_refresh: bool) -> bool {
        if self.access_token.is_empty() {
            return false;
        }
        match self.expires_at_epoch {
            Some(exp) if can_refresh => now_secs.saturating_add(min_ttl_secs) < exp,
            Some(exp) => now_secs < exp,
            None => true,
        }
    }
}

pub fn decode_accounts_state(raw: Option<&str>) -> Result<Vec<AccountRecord>, ErrorCode> {
    let Some(raw_str) = raw else {
        return Ok(Vec::new());
    };
    if raw_str.len() > MAX_STATE_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    let parsed: AccountsState =
        serde_json::from_str(raw_str).map_err(|_| ErrorCode::InvalidArgument)?;
    if parsed.schema != ACCOUNTS_SCHEMA || parsed.accounts.len() > MAX_ACCOUNTS {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut seen_ids = BTreeSet::new();
    let mut seen_cred_keys = BTreeSet::new();
    for acct in &parsed.accounts {
        if !is_valid_id(&acct.account_id)
            || !seen_ids.insert(acct.account_id.as_str())
            || !is_valid_id(&acct.credential_key)
            || !seen_cred_keys.insert(acct.credential_key.as_str())
            || acct.display_name.trim().is_empty()
            || acct.display_name.len() > 256
            || acct.display_name.chars().any(char::is_control)
            || acct.email.len() > 256
            || acct.email.chars().any(char::is_control)
            || acct.client_id.len() > 256
            || acct.client_id.chars().any(char::is_control)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        if let RootPreference::Folder { id } = &acct.default_root
            && !crate::api::is_valid_drive_id(id)
        {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    Ok(parsed.accounts)
}

pub fn encode_accounts_state(accounts: &[AccountRecord]) -> Result<String, ErrorCode> {
    if accounts.len() > MAX_ACCOUNTS {
        return Err(ErrorCode::QuotaExceeded);
    }
    let state = AccountsState {
        schema: ACCOUNTS_SCHEMA,
        accounts: accounts.to_vec(),
    };
    let encoded = serde_json::to_string(&state).map_err(|_| ErrorCode::Internal)?;
    if encoded.len() > MAX_STATE_BYTES {
        return Err(ErrorCode::QuotaExceeded);
    }
    decode_accounts_state(Some(&encoded))?;
    Ok(encoded)
}

pub fn clean_descriptor_text(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}') {
            continue;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

pub fn source_descriptors(accounts: &[AccountRecord]) -> Vec<SourceDescriptor> {
    accounts
        .iter()
        .map(|acct| {
            let name = clean_descriptor_text(acct.display_name.trim(), 256);
            let subtitle = clean_descriptor_text(acct.email.trim(), 256);
            SourceDescriptor {
                id: acct.account_id.clone(),
                name: if name.is_empty() {
                    acct.account_id.clone()
                } else {
                    name
                },
                subtitle: (!subtitle.is_empty()).then_some(subtitle),
                icon: Some("globe".into()),
                badge: Some("GDrive".into()),
                supports_search: true,
                requires_auth: acct.needs_reauth,
                auth_command_id: Some("add_account".into()),
                configurable: true,
                removable: true,
            }
        })
        .collect()
}

pub fn mint_account_id(
    existing: &[AccountRecord],
    nonce: &mut u64,
    host: &mut impl Host,
) -> Result<String, ErrorCode> {
    let mut entropy = [0u8; 16];
    host.random(&mut entropy)?;
    loop {
        let hex: String = entropy[..6].iter().map(|b| format!("{b:02x}")).collect();
        let candidate = format!("gdrive-{hex}");
        if is_valid_id(&candidate) && !existing.iter().any(|a| a.account_id == candidate) {
            return Ok(candidate);
        }
        *nonce = nonce.wrapping_add(1);
        let mix = nonce.to_le_bytes();
        for (dst, src) in entropy[..8].iter_mut().zip(mix) {
            *dst ^= src;
        }
    }
}

pub fn mint_credential_key(
    existing: &[AccountRecord],
    avoid_key: Option<&str>,
    nonce: &mut u64,
    host: &mut impl Host,
) -> Result<String, ErrorCode> {
    let mut entropy = [0u8; 16];
    host.random(&mut entropy)?;
    loop {
        let hex: String = entropy.iter().map(|b| format!("{b:02x}")).collect();
        let candidate = format!("cred.{hex}");
        let collides = avoid_key.is_some_and(|k| k == candidate)
            || existing.iter().any(|a| a.credential_key == candidate);
        if is_valid_id(&candidate) && !collides {
            return Ok(candidate);
        }
        *nonce = nonce.wrapping_add(1);
        let mix = nonce.to_le_bytes();
        for (dst, src) in entropy[8..16].iter_mut().zip(mix) {
            *dst ^= src;
        }
    }
}

#[derive(Clone, Debug)]
pub enum StoreStep {
    LoadAccounts,
    ReadSecret {
        account_id: String,
        credential_key: String,
    },
    UpsertSecret {
        window: Id,
        accounts: Vec<AccountRecord>,
        committed_account: AccountRecord,
        secret: AccountSecret,
        secret_json: String,
        new_key: String,
        old_key: Option<String>,
        close_modal: Option<String>,
        toast_msg: String,
    },
    UpsertState {
        window: Id,
        accounts: Vec<AccountRecord>,
        state_json: String,
        committed_account: AccountRecord,
        secret: AccountSecret,
        new_key: String,
        old_key: Option<String>,
        close_modal: Option<String>,
        toast_msg: String,
    },
    UpdatePrefsState {
        window: Id,
        accounts: Vec<AccountRecord>,
        state_json: String,
        close_modal: Option<String>,
        toast_msg: String,
    },
    RemoveState {
        window: Id,
        removed_id: String,
        accounts: Vec<AccountRecord>,
        state_json: String,
        old_key: Option<String>,
        refresh_manage_modal: bool,
    },
    RotateRefreshSecret {
        account_id: String,
        credential_key: String,
        secret: AccountSecret,
        secret_json: String,
    },
    DeleteSecret {
        key: String,
    },
}

impl StoreStep {
    pub fn to_task(&self) -> Task {
        match self {
            Self::LoadAccounts => Task::StateRead {
                key: STATE_KEY_ACCOUNTS.into(),
            },
            Self::ReadSecret { credential_key, .. } => Task::SecretRead {
                bucket: CredentialBucket::Plugin,
                key: credential_key.clone(),
            },
            Self::UpsertSecret {
                new_key,
                secret_json,
                ..
            } => Task::SecretWrite {
                bucket: CredentialBucket::Plugin,
                key: new_key.clone(),
                value: Some(secret_json.clone()),
            },
            Self::UpsertState { state_json, .. }
            | Self::UpdatePrefsState { state_json, .. }
            | Self::RemoveState { state_json, .. } => Task::StateWrite {
                key: STATE_KEY_ACCOUNTS.into(),
                value: Some(state_json.clone()),
            },
            Self::RotateRefreshSecret {
                credential_key,
                secret_json,
                ..
            } => Task::SecretWrite {
                bucket: CredentialBucket::Plugin,
                key: credential_key.clone(),
                value: Some(secret_json.clone()),
            },
            Self::DeleteSecret { key } => Task::SecretWrite {
                bucket: CredentialBucket::Plugin,
                key: key.clone(),
                value: None,
            },
        }
    }

    pub fn is_account_mutation(&self) -> bool {
        matches!(
            self,
            Self::UpsertSecret { .. }
                | Self::UpsertState { .. }
                | Self::UpdatePrefsState { .. }
                | Self::RemoveState { .. }
        )
    }
}

#[derive(Clone, Debug)]
pub struct InFlightStore {
    pub op_id: Id,
    pub submitted_scope: Option<Id>,
    pub step: StoreStep,
}

/// Strictly serialized 1-in-flight queue over `StorageExecutor` (`State*` and `Secret*`),
/// guaranteeing the host never rejects concurrent storage/vault requests with `Backpressure`.
#[derive(Default)]
pub struct StorageQueue {
    pub in_flight: Option<InFlightStore>,
    pub queue: VecDeque<StoreStep>,
}

impl StorageQueue {
    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn has_load_accounts(&self) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|f| matches!(f.step, StoreStep::LoadAccounts))
            || self
                .queue
                .iter()
                .any(|s| matches!(s, StoreStep::LoadAccounts))
    }

    pub fn has_secret_read(&self, account_id: &str) -> bool {
        self.in_flight.as_ref().is_some_and(
            |f| matches!(&f.step, StoreStep::ReadSecret { account_id: id, .. } if id == account_id),
        ) || self
            .queue
            .iter()
            .any(|s| matches!(s, StoreStep::ReadSecret { account_id: id, .. } if id == account_id))
    }

    pub fn has_pending_mutation(&self) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|f| f.step.is_account_mutation())
            || self.queue.iter().any(StoreStep::is_account_mutation)
    }

    pub fn enqueue_back(&mut self, step: StoreStep) {
        self.queue.push_back(step);
    }

    pub fn enqueue_front(&mut self, step: StoreStep) {
        self.queue.push_front(step);
    }

    pub fn ensure_load_accounts(&mut self, front: bool) {
        if !self.has_load_accounts() {
            if front {
                self.queue.push_front(StoreStep::LoadAccounts);
            } else {
                self.queue.push_back(StoreStep::LoadAccounts);
            }
        }
    }

    pub fn ensure_secret_read(&mut self, account_id: &str, credential_key: &str) {
        if !self.has_secret_read(account_id) {
            self.queue.push_back(StoreStep::ReadSecret {
                account_id: account_id.to_owned(),
                credential_key: credential_key.to_owned(),
            });
        }
    }

    /// Matches and claims an arriving `Completed` event if it belongs to `in_flight`.
    pub fn take_completed(&mut self, op_id: Id) -> Option<StoreStep> {
        let matches = self.in_flight.as_ref().is_some_and(|f| f.op_id == op_id);
        if matches {
            self.in_flight.take().map(|f| f.step)
        } else {
            None
        }
    }

    /// Submits at most 1 queued `State*` / `Secret*` task if none is currently in flight.
    pub fn pump(
        &mut self,
        current_scope: Option<Id>,
        host: &mut impl Host,
    ) -> Result<(), ErrorCode> {
        if self.in_flight.is_some() {
            return Ok(());
        }
        let Some(step) = self.queue.pop_front() else {
            return Ok(());
        };
        let task = step.to_task();
        match host.submit(&task) {
            Ok(op_id) => {
                self.in_flight = Some(InFlightStore {
                    op_id,
                    submitted_scope: current_scope,
                    step,
                });
                Ok(())
            }
            Err(err) => {
                self.queue.push_front(step);
                Err(err)
            }
        }
    }

    /// Reconciles in-flight or queued storage steps when `window`'s host scope is revoked/closed.
    /// Returns `true` if an unconfirmed `StateWrite` was interrupted and `loaded` must reset to `false`.
    pub fn on_lost_window_scope(&mut self, window: Id) -> bool {
        let mut lost_state_receipt = false;

        // Drop unstarted mutations initiated by a closed/revoked window before any vault write began.
        self.queue.retain(|step| match step {
            StoreStep::UpsertSecret { window: w, .. }
            | StoreStep::UpdatePrefsState { window: w, .. }
            | StoreStep::RemoveState { window: w, .. } => *w != window,
            _ => true,
        });

        if self
            .in_flight
            .as_ref()
            .is_some_and(|f| f.submitted_scope == Some(window))
            && let Some(interrupted) = self.in_flight.take()
        {
            match interrupted.step {
                StoreStep::LoadAccounts => {
                    self.ensure_load_accounts(true);
                }
                StoreStep::ReadSecret {
                    account_id,
                    credential_key,
                } => {
                    self.ensure_secret_read(&account_id, &credential_key);
                }
                StoreStep::UpsertSecret { new_key, .. } => {
                    self.enqueue_front(StoreStep::DeleteSecret { key: new_key });
                }
                StoreStep::UpsertState { .. }
                | StoreStep::UpdatePrefsState { .. }
                | StoreStep::RemoveState { .. } => {
                    // Atomic StateWrite may or may not have landed before revocation;
                    // retain both credential versions and force a fresh StateRead.
                    lost_state_receipt = true;
                    self.ensure_load_accounts(true);
                }
                StoreStep::DeleteSecret { key } => {
                    self.enqueue_back(StoreStep::DeleteSecret { key });
                }
                StoreStep::RotateRefreshSecret { .. } => {}
            }
        }
        lost_state_receipt
    }
}
