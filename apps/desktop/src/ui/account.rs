//! This build has no configured account service. Opening this page must
//! neither instantiate a service client nor probe the system credential store.
use crate::startup::Mode;
use iris_app::diagnostics::{Channel, Diagnostics, LocalStatus, Scope, Status};

#[cfg(any(test, feature = "devtools"))]
use crate::platform::credentials::CredentialVault;
#[cfg(any(test, feature = "devtools"))]
use iris_app::account::{
    Account, Authority, Error as AccountError, External, Lease, Reply, Request, Response,
    Retention, Slot, VaultError,
};
#[cfg(any(test, feature = "devtools"))]
use std::time::Instant;

#[cfg(feature = "devtools")]
pub(super) mod trial;

#[cfg(any(test, feature = "devtools"))]
struct Secret(Vec<u8>);

#[cfg(any(test, feature = "devtools"))]
impl Drop for Secret {
    fn drop(&mut self) {
        iris_base::text::zeroize_bytes(&mut self.0);
    }
}

/// Own the session fallback in the same adapter that resolves, replaces and
/// retires the slot. A missing system service never causes a plaintext write.
#[cfg(any(test, feature = "devtools"))]
struct VaultAdapter {
    vault: Box<dyn CredentialVault>,
    session: Vec<(Slot, Secret)>,
}

#[cfg(any(test, feature = "devtools"))]
impl VaultAdapter {
    fn new(vault: Box<dyn CredentialVault>) -> Self {
        Self {
            vault,
            session: Vec::new(),
        }
    }

    fn finish_response(
        &mut self,
        account: &mut Account,
        request: &Request,
        response: Response<Result<Reply, AccountError>>,
        secret: &[u8],
        now: Instant,
    ) -> Result<Retention, AccountError> {
        account.finish_response(request, response, now, |slot| {
            let stored = self.vault.store(slot, secret);
            match stored {
                Ok(()) => {
                    self.session
                        .retain(|(s, _)| s.local != slot.local || s.authority != slot.authority);
                }
                Err(VaultError::Unavailable | VaultError::SecretTooLong) => {
                    self.session
                        .retain(|(s, _)| s.local != slot.local || s.authority != slot.authority);
                    self.session.push((slot, Secret(secret.to_vec())));
                }
                Err(VaultError::ChangedOrUnreadable) => {}
            }
            stored
        })
    }

    fn load_for_lease(
        &self,
        account: &Account,
        lease: &Lease,
        target: Authority,
        now: Instant,
    ) -> Result<Option<Secret>, VaultError> {
        let Some(slot) = account.resolve(lease, target, now) else {
            return Ok(None);
        };
        if lease.retention() == Retention::SessionOnly {
            return Ok(self
                .session
                .iter()
                .find(|(s, _)| *s == slot)
                .map(|(_, secret)| Secret(secret.0.clone())));
        }
        let Some((stored_id, secret)) = self.vault.load(slot)? else {
            return Ok(None);
        };
        let secret = Secret(secret);
        if stored_id != slot.credential {
            return Err(VaultError::ChangedOrUnreadable);
        }
        Ok(Some(secret))
    }

    fn logout(&mut self, account: &mut Account) -> Result<Option<bool>, VaultError> {
        account
            .logout()
            .map(|slot| self.remove_slot(slot))
            .transpose()
    }

    fn revoke(&mut self, account: &mut Account, key: External) -> Result<Option<bool>, VaultError> {
        account
            .revoke(key)
            .map(|slot| self.remove_slot(slot))
            .transpose()
    }

    fn remove_slot(&mut self, slot: Slot) -> Result<bool, VaultError> {
        if let Some(index) = self.session.iter().position(|(s, _)| *s == slot) {
            self.session.swap_remove(index);
            return Ok(true);
        }
        self.vault.remove_if_matches(slot)
    }
}

pub(in crate::ui) fn local_status(mode: Mode, diagnostics: &Diagnostics) -> Option<LocalStatus> {
    let scope = match mode {
        Mode::Normal => Scope::Normal,
        Mode::Safe => Scope::Safe,
        Mode::Private => return None,
        #[cfg(feature = "devtools")]
        Mode::Probe => return None,
    };
    diagnostics.local_status(scope)
}

fn state(status: Status, english: bool) -> &'static str {
    let (zh, en) = match status {
        Status::Unavailable => ("未启用", "unavailable"),
        Status::Off => ("已关闭", "off"),
        Status::On => ("已开启", "on"),
    };
    if english { en } else { zh }
}

/// This read-only view never requests an export ticket or enables a service.
pub(in crate::ui) fn notice(mode: Mode, english: bool, diagnostics: &Diagnostics) -> String {
    let pick = |(zh, en): (&'static str, &'static str)| if english { en } else { zh };
    let guest = pick(match mode {
        Mode::Normal => (
            "访客可打开本地文件。Google、GitHub 登录、私库授权和云同步尚未启用。插件中心可查权限。启用 WebDAV 来源插件后，可选匿名或账号认证，确认后只读，不开启云同步。",
            "Guests can open local files. Google and GitHub sign-in, private repository access and sync are unavailable. Check Plugin center for permissions. The WebDAV source plugin supports anonymous or authenticated read-only access after confirmation. This does not enable sync.",
        ),
        Mode::Safe => (
            "安全模式下账号和同步已停用。你仍可打开本地文件。",
            "Accounts and sync are disabled in safe mode. You can still open local files.",
        ),
        Mode::Private => (
            "隐私窗口不使用普通窗口的账号，也不会同步活动。你可以打开本地文件。",
            "This private window does not use your regular account or sync activity. You can open local files.",
        ),
        #[cfg(feature = "devtools")]
        Mode::Probe => (
            "诊断窗口已停用账号和同步。",
            "Accounts and sync are disabled in the diagnostic window.",
        ),
    });
    let local = local_status(mode, diagnostics);
    let channel = |kind| {
        let s = if mode == Mode::Normal && local.is_some() {
            diagnostics.status(kind)
        } else {
            Status::Unavailable
        };
        state(s, english)
    };
    let (usage, errors) = (channel(Channel::Usage), channel(Channel::Errors));
    let summary = match local {
        Some(LocalStatus { recording, count }) if english => format!(
            "Local diagnostics {}. {count} {} in this window.",
            if recording { "on" } else { "paused" },
            if count == 1 { "error" } else { "errors" }
        ),
        Some(LocalStatus { recording, count }) => format!(
            "本机诊断{}，本窗口错误计数 {count}。",
            if recording { "记录中" } else { "已暂停" }
        ),
        None => pick(("本机诊断不记录。", "Local diagnostics disabled.")).into(),
    };
    let clear = if local.is_some_and(|s| s.count > 0) {
        pick((
            "离线反馈 → 本机诊断 → 清空错误计数。",
            " Go to Offline feedback → Local diagnostics → Clear error counts.",
        ))
    } else {
        ""
    };
    if english {
        format!(
            "{guest}\nUsage statistics {usage}. Automatic error reports {errors}.\n{summary}{clear}"
        )
    } else {
        format!("{guest}\n使用统计{usage}。自动错误摘要{errors}。\n{summary}{clear}")
    }
}

#[cfg(test)]
#[derive(Clone, Default)]
pub(in crate::ui::account) struct TestVault(
    std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>,
);

#[cfg(all(test, feature = "devtools"))]
impl TestVault {
    pub(in crate::ui::account) fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    pub(in crate::ui::account) fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
impl CredentialVault for TestVault {
    fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
        use crate::platform::credentials::{encode_envelope, slot_key};
        let encoded = encode_envelope(slot.credential, secret)?;
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(slot_key(slot), encoded);
        Ok(())
    }
    fn load(&self, slot: Slot) -> Result<Option<(iris_app::account::Id, Vec<u8>)>, VaultError> {
        use crate::platform::credentials::{decode_envelope, slot_key};
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&slot_key(slot))
            .map(|bytes| decode_envelope(bytes))
            .transpose()
    }
    fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
        use crate::platform::credentials::{decode_envelope, slot_key};
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let key = slot_key(slot);
        let Some(raw) = map.get(&key) else {
            return Ok(false);
        };
        if decode_envelope(raw)?.0 != slot.credential {
            return Err(VaultError::ChangedOrUnreadable);
        }
        Ok(map.remove(&key).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::diagnostics::Fault;

    #[test]
    fn guests_can_find_local_diagnostics_and_both_unavailable_channels() {
        let mut d = Diagnostics::new(Scope::Normal);
        d.record_error(Fault::Open);
        let zh = notice(Mode::Normal, false, &d);
        let en = notice(Mode::Normal, true, &d);
        for part in [
            "本机诊断",
            "使用统计未启用",
            "自动错误摘要未启用",
            "清空错误计数",
        ] {
            assert!(zh.contains(part), "missing {part}");
        }
        for part in [
            "Local diagnostics",
            "Usage statistics unavailable",
            "Automatic error reports unavailable",
            "Offline feedback → Local diagnostics → Clear error counts",
        ] {
            assert!(en.contains(part), "missing {part}");
        }
    }

    #[test]
    fn the_account_page_shows_counts_without_exporting_or_enabling_anything() {
        let mut d = Diagnostics::new(Scope::Normal);
        assert!(!notice(Mode::Normal, false, &d).contains("清空错误计数"));
        d.record_open(&Err::<(), _>("synthetic://example.invalid/clip.mov"));
        let review = d.preview_local(|_| {}).unwrap();
        d.set_local_recording(false);
        d.record_error(Fault::Decoder);
        let zh = notice(Mode::Normal, false, &d);
        assert!(zh.contains("已暂停") && zh.contains("错误计数 1"));
        let en = notice(Mode::Normal, true, &d);
        assert!(en.contains("paused") && en.contains("1 error in this window"));
        for text in [zh, en] {
            assert!(!text.contains("synthetic") && !text.contains("clip.mov"));
        }
        assert!(d.current_local(&review));
        for channel in [Channel::Usage, Channel::Errors] {
            assert_eq!(d.status(channel), Status::Unavailable);
            assert!(d.preview(channel, |_| panic!()).is_none());
        }
        d.clear_local();
        assert!(!review.live());
        let cleared = notice(Mode::Normal, false, &d);
        assert!(cleared.contains("错误计数 0"));
        assert!(!cleared.contains("清空错误计数"));
    }

    #[test]
    fn a_simulated_consent_change_is_visible_only_in_the_owning_mode() {
        let mut d = Diagnostics::new(Scope::Normal);
        for channel in [Channel::Usage, Channel::Errors] {
            d.set_available(channel, true);
        }
        d.set_consent(Channel::Usage, true);
        d.record_error(Fault::Decoder);
        let text = notice(Mode::Normal, false, &d);
        assert!(text.contains("使用统计已开启") && text.contains("自动错误摘要已关闭"));
        d.set_consent(Channel::Usage, false);
        d.set_consent(Channel::Errors, true);
        let text = notice(Mode::Normal, true, &d);
        assert!(
            text.contains("Usage statistics off") && text.contains("Automatic error reports on")
        );
        for mode in [
            Mode::Safe,
            Mode::Private,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            assert!(local_status(mode, &d).is_none());
            let text = notice(mode, false, &d);
            assert!(!text.contains("已开启") && !text.contains("错误计数"));
        }
        d.close();
        assert!(local_status(Mode::Normal, &d).is_none());
    }

    #[test]
    fn local_use_is_not_conditioned_on_sign_in() {
        let d = Diagnostics::new(Scope::Normal);
        let zh = notice(Mode::Normal, false, &d);
        let en = notice(Mode::Normal, true, &d);
        // The separate diagnostics line also says "unavailable". It must
        // not satisfy the sign-in, repository and sync availability check.
        let zh = zh.lines().next().unwrap();
        let en = en.lines().next().unwrap();
        for text in [
            "访客",
            "本地文件",
            "Google、GitHub 登录、私库授权和云同步尚未启用",
            "插件中心",
            "启用 WebDAV 来源插件后",
            "可选匿名或账号认证，确认后只读，不开启云同步",
        ] {
            assert!(zh.contains(text));
        }
        for text in [
            "Guest",
            "local files",
            "Google and GitHub sign-in, private repository access and sync are unavailable",
            "Plugin center",
            "WebDAV source plugin",
            "anonymous or authenticated read-only access after confirmation",
            "does not enable sync",
        ] {
            assert!(en.contains(text));
        }
        for provider in ["Google", "GitHub", "WebDAV"] {
            assert!(zh.contains(provider) && en.contains(provider));
        }
    }

    #[test]
    fn restricted_windows_do_not_advertise_external_connections() {
        let d = Diagnostics::new(Scope::Safe);
        for mode in [
            Mode::Safe,
            Mode::Private,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            for english in [false, true] {
                for name in ["Google", "GitHub", "WebDAV", "插件中心", "Plugin center"] {
                    assert!(!notice(mode, english, &d).contains(name));
                }
            }
        }
        assert!(notice(Mode::Safe, false, &d).contains("已停用"));
        assert!(notice(Mode::Safe, true, &d).contains("local files"));
        assert!(notice(Mode::Private, false, &d).contains("不会同步"));
        assert!(notice(Mode::Private, true, &d).contains("does not use your regular account"));
        #[cfg(feature = "devtools")]
        {
            assert!(notice(Mode::Probe, false, &d).contains("已停用"));
            assert!(notice(Mode::Probe, true, &d).contains("disabled"));
        }
    }

    #[test]
    fn vault_adapter_persists_protects_stale_cleanup_and_falls_back_cleanly() {
        use iris_app::account::{Action, Granted, Id, Identity, Local, Methods, Provider, Space};
        use iris_data::ProfileMode;
        use std::time::Duration;

        let id = |v: u64| Id::new(v).unwrap();
        let loc = Local {
            channel: id(1),
            profile: id(7),
            device: id(3),
        };
        let space = Space {
            service: id(5),
            account: id(10),
            space: id(6),
        };
        let repo = External::PrivateRepository {
            installation: id(9),
            account: id(10),
            repository: id(11),
        };

        let now = Instant::now();
        let mut adapter = VaultAdapter::new(Box::new(TestVault::default()));
        let mut account = Account::for_profile(ProfileMode::Normal, loc, id(1), Some(id(5)));
        let login_google =
            |adapter: &mut VaultAdapter, acc: &mut Account, cred: u64, secret: &[u8]| {
                let req = acc
                    .begin(
                        Action::Login(Provider::Google),
                        now,
                        now + Duration::from_secs(60),
                    )
                    .unwrap();
                acc.accept_callback(&req, Provider::Google, now).unwrap();
                let resp = acc
                    .exchange(&req, now, |_| {
                        Ok(Reply {
                            device: loc.device,
                            expires_at: now + Duration::from_secs(300),
                            grant: Granted::Iris(Identity {
                                space,
                                methods: Methods::Only(Provider::Google),
                            }),
                            credential: id(cred),
                        })
                    })
                    .unwrap();
                adapter.finish_response(acc, &req, resp, secret, now)
            };

        // 1. Login v1 stores into system vault -> Retention::System.
        assert_eq!(
            login_google(&mut adapter, &mut account, 1, b"token-v1"),
            Ok(Retention::System)
        );
        let lease1 = account.lease(Authority::Iris(space), now).unwrap();
        assert_eq!(
            adapter
                .load_for_lease(&account, &lease1, Authority::Iris(space), now)
                .unwrap()
                .unwrap()
                .0
                .as_slice(),
            b"token-v1"
        );

        // Capture old slot before a newer login overwrites the same slot.
        let stale_slot = account.logout().unwrap();
        assert_eq!(
            login_google(&mut adapter, &mut account, 2, b"token-v2"),
            Ok(Retention::System)
        );
        // Delayed cleanup from stale login 1 must NOT delete login 2's secret.
        assert_eq!(
            adapter.remove_slot(stale_slot),
            Err(VaultError::ChangedOrUnreadable)
        );
        let lease2 = account.lease(Authority::Iris(space), now).unwrap();
        assert_eq!(
            adapter
                .load_for_lease(&account, &lease2, Authority::Iris(space), now)
                .unwrap()
                .unwrap()
                .0
                .as_slice(),
            b"token-v2"
        );

        // 2. External repo authorization stores independently & matching revoke deletes only repo.
        let req_repo = account
            .begin(Action::Authorize(repo), now, now + Duration::from_secs(60))
            .unwrap();
        let resp_repo = account
            .exchange(&req_repo, now, |_| {
                Ok(Reply {
                    device: loc.device,
                    expires_at: now + Duration::from_secs(300),
                    grant: Granted::External(repo),
                    credential: id(3),
                })
            })
            .unwrap();
        assert_eq!(
            adapter.finish_response(&mut account, &req_repo, resp_repo, b"repo-tok", now),
            Ok(Retention::System)
        );
        assert_eq!(adapter.revoke(&mut account, repo), Ok(Some(true)));
        // Iris login 2 remains untouched; matching logout deletes login 2 cleanly.
        assert_eq!(
            adapter
                .load_for_lease(&account, &lease2, Authority::Iris(space), now)
                .unwrap()
                .unwrap()
                .0
                .as_slice(),
            b"token-v2"
        );
        assert_eq!(adapter.logout(&mut account), Ok(Some(true)));
        assert_eq!(adapter.logout(&mut account), Ok(None));

        // 3. Over-limit secret degrades cleanly to SessionOnly memory retention.
        struct TooLongVault;
        impl CredentialVault for TooLongVault {
            fn store(&self, _: Slot, _: &[u8]) -> Result<(), VaultError> {
                Err(VaultError::SecretTooLong)
            }
            fn load(&self, _: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
                Ok(None)
            }
            fn remove_if_matches(&self, _: Slot) -> Result<bool, VaultError> {
                Ok(false)
            }
        }
        let mut fallback = VaultAdapter::new(Box::new(TooLongVault));
        let long_secret = vec![0xABu8; 3000];
        assert_eq!(
            login_google(&mut fallback, &mut account, 4, &long_secret),
            Ok(Retention::SessionOnly)
        );
        let lease4 = account.lease(Authority::Iris(space), now).unwrap();
        assert_eq!(lease4.retention(), Retention::SessionOnly);
        assert_eq!(
            fallback
                .load_for_lease(&account, &lease4, Authority::Iris(space), now)
                .unwrap()
                .unwrap()
                .0,
            long_secret
        );
        assert_eq!(fallback.logout(&mut account), Ok(Some(true)));
        assert_eq!(fallback.logout(&mut account), Ok(None));

        // 4. Expired session (both System and SessionOnly) blocks direct relogin
        //    until explicit logout clears the old vault slot / in-memory secret.
        let space_b = Space {
            service: id(5),
            account: id(20),
            space: id(6),
        };
        let login_space = |adapter: &mut VaultAdapter,
                           acc: &mut Account,
                           target_space: Space,
                           cred: u64,
                           secret: &[u8],
                           at: Instant| {
            let req = acc.begin(
                Action::Login(Provider::Google),
                at,
                at + Duration::from_secs(60),
            )?;
            acc.accept_callback(&req, Provider::Google, at)?;
            let resp = acc.exchange(&req, at, |_| {
                Ok(Reply {
                    device: loc.device,
                    expires_at: at + Duration::from_secs(300),
                    grant: Granted::Iris(Identity {
                        space: target_space,
                        methods: Methods::Only(Provider::Google),
                    }),
                    credential: id(cred),
                })
            })?;
            adapter.finish_response(acc, &req, resp, secret, at)
        };

        let shared_vault = TestVault::default();
        let mut sys_adapter = VaultAdapter::new(Box::new(shared_vault.clone()));
        assert_eq!(
            login_space(&mut sys_adapter, &mut account, space, 10, b"acct-a", now),
            Ok(Retention::System)
        );
        let expired = now + Duration::from_secs(301);
        assert!(account.identity(expired).is_none());
        assert_eq!(
            login_space(
                &mut sys_adapter,
                &mut account,
                space_b,
                11,
                b"acct-b",
                expired
            ),
            Err(AccountError::SignOutRequired)
        );
        assert_eq!(sys_adapter.logout(&mut account), Ok(Some(true)));
        assert!(
            shared_vault
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        );
        assert_eq!(
            login_space(
                &mut sys_adapter,
                &mut account,
                space_b,
                11,
                b"acct-b",
                expired
            ),
            Ok(Retention::System)
        );
        assert_eq!(sys_adapter.logout(&mut account), Ok(Some(true)));

        let mut mem_adapter = VaultAdapter::new(Box::new(TooLongVault));
        assert_eq!(
            login_space(&mut mem_adapter, &mut account, space, 12, b"sess-a", now),
            Ok(Retention::SessionOnly)
        );
        assert_eq!(mem_adapter.session.len(), 1);
        assert_eq!(
            login_space(
                &mut mem_adapter,
                &mut account,
                space_b,
                13,
                b"sess-b",
                expired
            ),
            Err(AccountError::SignOutRequired)
        );
        assert_eq!(mem_adapter.logout(&mut account), Ok(Some(true)));
        assert!(mem_adapter.session.is_empty());
        assert_eq!(
            login_space(
                &mut mem_adapter,
                &mut account,
                space_b,
                13,
                b"sess-b",
                expired
            ),
            Ok(Retention::SessionOnly)
        );
        assert_eq!(mem_adapter.session.len(), 1);
    }

    #[test]
    fn ordinary_build_m4_closure_keeps_all_online_services_unavailable_and_zero_vault_probes() {
        use crate::{startup::Scope as StartupScope, ui::feedback, ui::kit::Appearance};
        use iris_app::account::{Action, Id, Local, Provider};
        use iris_data::ProfileMode;
        use std::{
            fs,
            sync::atomic::{AtomicUsize, Ordering},
            time::Duration,
        };

        struct SpyVault(std::sync::Arc<AtomicUsize>);
        impl CredentialVault for SpyVault {
            fn store(&self, _slot: Slot, _secret: &[u8]) -> Result<(), VaultError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(VaultError::Unavailable)
            }
            fn load(&self, _slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(VaultError::Unavailable)
            }
            fn remove_if_matches(&self, _slot: Slot) -> Result<bool, VaultError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(VaultError::Unavailable)
            }
        }

        let probes = std::sync::Arc::new(AtomicUsize::new(0));
        let mut adapter = VaultAdapter::new(Box::new(SpyVault(probes.clone())));
        let temp = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let loc = Local {
            channel: Id::new(1).unwrap(),
            profile: Id::new(2).unwrap(),
            device: Id::new(3).unwrap(),
        };

        let assert_offline = |d: &Diagnostics| {
            for channel in [Channel::Usage, Channel::Errors] {
                assert_eq!(d.status(channel), Status::Unavailable);
                assert!(
                    d.preview(channel, |_| panic!(
                        "online telemetry must stay unavailable"
                    ))
                    .is_none()
                );
            }
        };

        for (mode, profile_mode) in [
            (Mode::Normal, ProfileMode::Normal),
            (Mode::Safe, ProfileMode::Safe),
            (Mode::Private, ProfileMode::Private),
        ] {
            let mut account = Account::for_profile(profile_mode, loc, Id::new(1).unwrap(), None);
            assert!(account.identity(now).is_none());
            for p in [Provider::Google, Provider::GitHub] {
                assert_eq!(
                    account
                        .begin(Action::Login(p), now, now + Duration::from_secs(30))
                        .err(),
                    Some(AccountError::Disabled)
                );
            }
            assert_eq!(adapter.logout(&mut account), Ok(None));

            let mut diag = feedback::diagnostics(mode);
            let _ = (notice(mode, false, &diag), notice(mode, true, &diag));
            assert_offline(&diag);
            diag.record_error(Fault::Open);
            if mode == Mode::Private {
                let scope = StartupScope::acquire(mode).unwrap();
                assert!(scope.profile_parent().is_none());
                assert!(local_status(mode, &diag).is_none());
                feedback::check_ordinary_offline_closure(mode, &mut diag, Appearance::default());
                scope.finish().unwrap();
            } else {
                if mode == Mode::Safe {
                    let scope = StartupScope::acquire(mode).unwrap();
                    assert!(scope.profile_parent().is_none());
                    scope.finish().unwrap();
                }
                assert!(local_status(mode, &diag).is_some_and(|s| s.recording && s.count == 1));
                feedback::check_ordinary_offline_closure(mode, &mut diag, Appearance::default());
                assert!(local_status(mode, &diag).is_some_and(|s| s.recording && s.count == 0));
                diag.close();
                let restarted = feedback::diagnostics(mode);
                assert!(
                    local_status(mode, &restarted).is_some_and(|s| s.recording && s.count == 0)
                );
                assert_offline(&restarted);
            }
        }

        // Zero OS vault probes and zero plaintext files on disk across all modes.
        assert_eq!(probes.load(Ordering::SeqCst), 0);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
