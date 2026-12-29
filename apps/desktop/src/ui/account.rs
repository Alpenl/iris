//! This build has no configured account service. Opening this page must
//! neither instantiate a service client nor probe the system credential store.
use crate::startup::Mode;
use iris_app::diagnostics::{Channel, Diagnostics, LocalStatus, Scope, Status};

#[cfg(feature = "devtools")]
pub(super) mod trial;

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
}
