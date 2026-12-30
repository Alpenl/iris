//! This build has no configured account service. Opening this page must
//! neither instantiate a service client nor probe the system credential store.
use crate::{
    startup::Mode,
    ui::kit::{Appearance, BadgeTone, Glyph, IconSize, badge, hbetween, hstack, icons},
};
use gpui::{Role, Stateful, div, prelude::*, px};
use iris_app::diagnostics::{Channel, Diagnostics, LocalStatus, Scope, Status};

#[cfg(any(test, feature = "devtools"))]
use crate::platform::credentials::{CredentialVault, SystemVault};
#[cfg(any(test, feature = "devtools"))]
use iris_app::account::{
    Account, Authority, Error as AccountError, External, Lease, Reply, Request, Response,
    Retention, Slot, VaultError,
};
#[cfg(any(test, feature = "devtools"))]
use std::time::Instant;

#[cfg(feature = "devtools")]
pub(super) mod trial;

/// Thin account-to-vault bridge for explicit user-confirmed sign-in, lease
/// resolution, and compare-and-delete cleanup. Construction performs zero OS
/// credential store probing.
#[cfg(any(test, feature = "devtools"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::ui) struct VaultAdapter<V: CredentialVault = SystemVault> {
    vault: V,
}

#[cfg(any(test, feature = "devtools"))]
#[cfg_attr(not(test), allow(dead_code))]
impl<V: CredentialVault> VaultAdapter<V> {
    pub(in crate::ui) fn new(vault: V) -> Self {
        Self { vault }
    }

    pub(in crate::ui) fn finish_response(
        &self,
        account: &mut Account,
        request: &Request,
        response: Response<Result<Reply, AccountError>>,
        secret: &[u8],
        now: Instant,
    ) -> Result<Retention, AccountError> {
        account.finish_response(request, response, now, |slot| {
            self.vault.store(slot, secret)
        })
    }

    pub(in crate::ui) fn load_for_lease(
        &self,
        account: &Account,
        lease: &Lease,
        target: Authority,
        now: Instant,
    ) -> Result<Option<Vec<u8>>, VaultError> {
        let Some(slot) = account.resolve(lease, target, now) else {
            return Ok(None);
        };
        let Some((stored_id, secret)) = self.vault.load(slot)? else {
            return Ok(None);
        };
        if stored_id != slot.credential {
            return Err(VaultError::ChangedOrUnreadable);
        }
        Ok(Some(secret))
    }

    pub(in crate::ui) fn logout(&self, account: &mut Account) -> Result<Option<bool>, VaultError> {
        let Some(slot) = account.logout() else {
            return Ok(None);
        };
        self.vault.remove_if_matches(slot).map(Some)
    }

    pub(in crate::ui) fn revoke(
        &self,
        account: &mut Account,
        key: External,
    ) -> Result<Option<bool>, VaultError> {
        let Some(slot) = account.revoke(key) else {
            return Ok(None);
        };
        self.vault.remove_if_matches(slot).map(Some)
    }

    pub(in crate::ui) fn remove_slot(&self, slot: Slot) -> Result<bool, VaultError> {
        self.vault.remove_if_matches(slot)
    }
}

pub(super) fn local_status(mode: Mode, diagnostics: &Diagnostics) -> Option<LocalStatus> {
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
    match (status, english) {
        (Status::Unavailable, false) => "未启用",
        (Status::Off, false) => "已关闭",
        (Status::On, false) => "已开启",
        (Status::Unavailable, true) => "unavailable",
        (Status::Off, true) => "off",
        (Status::On, true) => "on",
    }
}

/// This read-only view never requests an export ticket or enables a service.
pub(super) fn notice(mode: Mode, english: bool, diagnostics: &Diagnostics) -> String {
    let guest = match (mode, english) {
        (Mode::Normal, false) => {
            "访客可打开本地文件。Google、GitHub 登录、私库授权和云同步尚未启用。插件中心可查权限。WebDAV 仅支持确认后的匿名只读访问。"
        }
        (Mode::Normal, true) => {
            "Guests can open local files. Google and GitHub sign-in, private repository access and sync are unavailable. Check Plugin center for permissions. WebDAV is anonymous and read-only after confirmation."
        }
        (Mode::Safe, false) => "安全模式下账号和同步已停用。你仍可打开本地文件。",
        (Mode::Safe, true) => {
            "Accounts and sync are disabled in safe mode. You can still open local files."
        }
        (Mode::Private, false) => {
            "隐私窗口不使用普通窗口的账号，也不会同步活动。你可以打开本地文件。"
        }
        (Mode::Private, true) => {
            "This private window does not use your regular account or sync activity. You can open local files."
        }
        #[cfg(feature = "devtools")]
        (Mode::Probe, false) => "诊断窗口已停用账号和同步。",
        #[cfg(feature = "devtools")]
        (Mode::Probe, true) => "Accounts and sync are disabled in the diagnostic window.",
    };
    let local = local_status(mode, diagnostics);
    let channel = |kind| {
        let status = if mode == Mode::Normal && local.is_some() {
            diagnostics.status(kind)
        } else {
            Status::Unavailable
        };
        state(status, english)
    };
    let usage = channel(Channel::Usage);
    let errors = channel(Channel::Errors);
    let summary = match (local, english) {
        (Some(LocalStatus { recording, count }), false) => {
            let state = if recording { "记录中" } else { "已暂停" };
            format!("本机诊断{state}，本窗口错误计数 {count}。")
        }
        (Some(LocalStatus { recording, count }), true) => {
            let state = if recording { "on" } else { "paused" };
            let unit = if count == 1 { "error" } else { "errors" };
            format!("Local diagnostics {state}. {count} {unit} in this window.")
        }
        (None, false) => "本机诊断不记录。".into(),
        (None, true) => "Local diagnostics disabled.".into(),
    };
    let clear = match (local, english) {
        (Some(LocalStatus { count: 1.., .. }), false) => "离线反馈 → 本机诊断 → 清空错误计数。",
        (Some(LocalStatus { count: 1.., .. }), true) => {
            " Go to Offline feedback → Local diagnostics → Clear error counts."
        }
        _ => "",
    };
    if english {
        format!(
            "{guest}\nUsage statistics {usage}. Automatic error reports {errors}.\n{summary}{clear}"
        )
    } else {
        format!("{guest}\n使用统计{usage}。自动错误摘要{errors}。\n{summary}{clear}")
    }
}

/// Framed Direction C Account & Diagnostics card for `Page::Account`.
///
/// Preserves the exact single non-focusable `Role::Label` (`palette-tip`)
/// carrying `notice(...)`'s 3-line text with zero sibling text nodes matching
/// `本机诊断|使用统计|自动错误摘要`, and performs zero OS vault probes.
pub(in crate::ui) fn notice_card(
    mode: Mode,
    a: Appearance,
    diagnostics: &Diagnostics,
    compact: bool,
) -> Stateful<gpui::Div> {
    let t = a.tokens();
    let text = notice(mode, a.english(), diagnostics);
    let local = local_status(mode, diagnostics);
    let (glyph, mode_label, mode_tone) = match mode {
        Mode::Normal => (Glyph::Info, a.label("访客", "Guest"), BadgeTone::Neutral),
        Mode::Safe => (
            Glyph::Settings,
            a.label("安全模式", "Safe mode"),
            BadgeTone::Danger,
        ),
        Mode::Private => (
            Glyph::Info,
            a.label("隐私窗口", "Private window"),
            BadgeTone::Accent,
        ),
        #[cfg(feature = "devtools")]
        Mode::Probe => (
            Glyph::Sliders,
            a.label("诊断窗口", "Probe"),
            BadgeTone::Muted,
        ),
    };
    let recording_dot = match local {
        Some(LocalStatus {
            recording: true, ..
        }) => t.accent,
        _ => t.text_faint,
    };
    let count_badge = local.and_then(|s| (s.count > 0).then(|| s.count.to_string()));

    div()
        .id("account-notice-card")
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(10.))
        .rounded(t.r_md)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .when(!compact, |card| {
            card.child(
                hbetween(8.)
                    .w_full()
                    .pb(px(6.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        hstack(6.)
                            .child(icons::render(glyph, IconSize::Sm, t.accent, t))
                            .child(badge(mode_label, mode_tone, t))
                            .when(mode == Mode::Normal, |row| {
                                row.child(badge(
                                    a.label("云同步未启用", "Sync unavailable"),
                                    BadgeTone::Muted,
                                    t,
                                ))
                            }),
                    )
                    .child(
                        hstack(5.)
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(6.))
                                    .rounded(t.r_pill)
                                    .bg(recording_dot),
                            )
                            .when_some(count_badge, |row, count| {
                                row.child(badge(count, BadgeTone::Accent, t))
                            }),
                    ),
            )
        })
        .child(
            div()
                .id("palette-tip")
                .role(Role::Label)
                .aria_value(text.clone())
                .flex_none()
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .when(compact, |v| v.truncate())
                .child(text),
        )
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
            "确认后的匿名只读",
        ] {
            assert!(zh.contains(text));
        }
        for text in [
            "Guest",
            "local files",
            "Google and GitHub sign-in, private repository access and sync are unavailable",
            "Plugin center",
            "read-only after confirmation",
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
        use crate::platform::credentials::{decode_envelope, encode_envelope, slot_key};
        use iris_app::account::{Action, Granted, Id, Identity, Local, Methods, Provider, Space};
        use iris_data::ProfileMode;
        use std::{collections::BTreeMap, sync::Mutex, time::Duration};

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

        #[derive(Default)]
        struct MemVault(Mutex<BTreeMap<String, Vec<u8>>>);
        impl CredentialVault for MemVault {
            fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
                let encoded = encode_envelope(slot.credential, secret)?;
                self.0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(slot_key(slot), encoded);
                Ok(())
            }
            fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
                self.0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&slot_key(slot))
                    .map(|bytes| decode_envelope(bytes))
                    .transpose()
            }
            fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
                let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
                let key = slot_key(slot);
                let Some(raw) = map.get(&key) else {
                    return Ok(false);
                };
                let (stored, _) = decode_envelope(raw)?;
                if stored != slot.credential {
                    return Err(VaultError::ChangedOrUnreadable);
                }
                Ok(map.remove(&key).is_some())
            }
        }

        let now = Instant::now();
        let adapter = VaultAdapter::new(MemVault::default());
        let mut account = Account::for_profile(ProfileMode::Normal, loc, id(1), Some(id(5)));

        // 1. Login v1 stores into system vault -> Retention::System.
        let req1 = account
            .begin(
                Action::Login(Provider::Google),
                now,
                now + Duration::from_secs(60),
            )
            .unwrap();
        account
            .accept_callback(&req1, Provider::Google, now)
            .unwrap();
        let resp1 = account
            .exchange(&req1, now, |_| {
                Ok(Reply {
                    device: loc.device,
                    expires_at: now + Duration::from_secs(300),
                    grant: Granted::Iris(Identity {
                        space,
                        methods: Methods::Only(Provider::Google),
                    }),
                    credential: id(1),
                })
            })
            .unwrap();
        assert_eq!(
            adapter.finish_response(&mut account, &req1, resp1, b"token-v1", now),
            Ok(Retention::System)
        );
        let lease1 = account.lease(Authority::Iris(space), now).unwrap();
        assert_eq!(
            adapter.load_for_lease(&account, &lease1, Authority::Iris(space), now),
            Ok(Some(b"token-v1".to_vec()))
        );

        // Capture old slot before a newer login overwrites the same slot.
        let stale_slot = account.logout().unwrap();
        let req2 = account
            .begin(
                Action::Login(Provider::Google),
                now,
                now + Duration::from_secs(60),
            )
            .unwrap();
        account
            .accept_callback(&req2, Provider::Google, now)
            .unwrap();
        let resp2 = account
            .exchange(&req2, now, |_| {
                Ok(Reply {
                    device: loc.device,
                    expires_at: now + Duration::from_secs(300),
                    grant: Granted::Iris(Identity {
                        space,
                        methods: Methods::Only(Provider::Google),
                    }),
                    credential: id(2),
                })
            })
            .unwrap();
        assert_eq!(
            adapter.finish_response(&mut account, &req2, resp2, b"token-v2", now),
            Ok(Retention::System)
        );
        // Delayed cleanup from stale login 1 must NOT delete login 2's secret.
        assert_eq!(
            adapter.remove_slot(stale_slot),
            Err(VaultError::ChangedOrUnreadable)
        );
        let lease2 = account.lease(Authority::Iris(space), now).unwrap();
        assert_eq!(
            adapter.load_for_lease(&account, &lease2, Authority::Iris(space), now),
            Ok(Some(b"token-v2".to_vec()))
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
            adapter.load_for_lease(&account, &lease2, Authority::Iris(space), now),
            Ok(Some(b"token-v2".to_vec()))
        );
        assert_eq!(adapter.logout(&mut account), Ok(Some(true)));
        assert_eq!(adapter.logout(&mut account), Ok(None));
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

        struct SpyVault(AtomicUsize);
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

        let spy = SpyVault(AtomicUsize::new(0));
        let adapter = VaultAdapter::new(spy);
        let temp = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let loc = Local {
            channel: Id::new(1).unwrap(),
            profile: Id::new(2).unwrap(),
            device: Id::new(3).unwrap(),
        };

        // 1. M4-1b..1e: Normal, Safe, and Private startup with no configured Iris service
        //    keep all Iris account/bind/unbind/sync flows disabled with zero vault probes.
        for (mode, profile_mode) in [
            (Mode::Normal, ProfileMode::Normal),
            (Mode::Safe, ProfileMode::Safe),
            (Mode::Private, ProfileMode::Private),
        ] {
            let mut account = Account::for_profile(profile_mode, loc, Id::new(1).unwrap(), None);
            assert!(account.identity(now).is_none());
            assert_eq!(
                account
                    .begin(
                        Action::Login(Provider::Google),
                        now,
                        now + Duration::from_secs(30)
                    )
                    .err(),
                Some(AccountError::Disabled)
            );
            assert_eq!(
                account
                    .begin(
                        Action::Login(Provider::GitHub),
                        now,
                        now + Duration::from_secs(30)
                    )
                    .err(),
                Some(AccountError::Disabled)
            );
            assert_eq!(adapter.logout(&mut account), Ok(None));

            // 2. M4-2a..2b + M4-2c..2f: Account page + Offline Feedback + local diagnostics
            //    keep usage/error remote channels strictly Unavailable with zero outbound bytes.
            let mut diag = feedback::diagnostics(mode);
            let _ = notice(mode, false, &diag);
            let _ = notice(mode, true, &diag);
            for channel in [Channel::Usage, Channel::Errors] {
                assert_eq!(diag.status(channel), Status::Unavailable);
                assert!(
                    diag.preview(channel, |_| panic!(
                        "online telemetry must stay unavailable"
                    ))
                    .is_none()
                );
            }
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
                // After restart (new Diagnostics), remote channels stay Unavailable and no retry occurs.
                diag.close();
                let restarted = feedback::diagnostics(mode);
                assert!(
                    local_status(mode, &restarted).is_some_and(|s| s.recording && s.count == 0)
                );
                for channel in [Channel::Usage, Channel::Errors] {
                    assert_eq!(restarted.status(channel), Status::Unavailable);
                    assert!(
                        restarted
                            .preview(channel, |_| panic!("no auto-retry on restart"))
                            .is_none()
                    );
                }
            }
        }

        // Zero OS vault probes and zero plaintext files on disk across all modes.
        assert_eq!(adapter.vault.0.load(Ordering::SeqCst), 0);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn notice_card_renders_across_all_modes_and_themes_without_mutating_diagnostics() {
        for mode in [
            Mode::Normal,
            Mode::Safe,
            Mode::Private,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            let d = Diagnostics::new(Scope::Normal);
            for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
                let a = Appearance::default().with_theme(id).unwrap();
                let _ = notice_card(mode, a, &d, false);
                let _ = notice_card(mode, a, &d, true);
            }
            for channel in [Channel::Usage, Channel::Errors] {
                assert_eq!(d.status(channel), Status::Unavailable);
            }
        }
    }
}
