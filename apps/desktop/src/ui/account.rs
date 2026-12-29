//! This build has no configured account service. Opening this page must
//! neither instantiate a service client nor probe the system credential store.
use crate::startup::Mode;

pub(super) fn notice(mode: Mode, english: bool) -> &'static str {
    match (mode, english) {
        (Mode::Normal, false) => {
            "访客模式可直接打开本地文件。Google 和 GitHub 登录、私库授权和云同步尚未启用。可在插件中心查看权限。WebDAV 仅支持确认后的匿名只读访问。"
        }
        (Mode::Normal, true) => {
            "Guest mode. Open local files without signing in. Google and GitHub sign-in, private repository access and cloud sync are unavailable. Review permissions in Plugin center. WebDAV is anonymous and read-only after confirmation."
        }
        (Mode::Safe, false) => "安全模式下账号和同步已停用。你仍可打开本地文件。",
        (Mode::Safe, true) => {
            "Accounts and sync are disabled in safe mode. You can still open local files."
        }
        #[cfg(feature = "devtools")]
        (Mode::Private, false) => {
            "隐私窗口不使用普通窗口的账号，也不会同步活动。你可以打开本地文件。"
        }
        #[cfg(feature = "devtools")]
        (Mode::Private, true) => {
            "This private window does not use your regular account or sync activity. You can open local files."
        }
        #[cfg(feature = "devtools")]
        (Mode::Probe, false) => "诊断窗口已停用账号和同步。",
        #[cfg(feature = "devtools")]
        (Mode::Probe, true) => "Accounts and sync are disabled in the diagnostic window.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_use_is_not_conditioned_on_sign_in() {
        let zh = notice(Mode::Normal, false);
        let en = notice(Mode::Normal, true);
        for text in [
            "访客",
            "本地文件",
            "私库授权",
            "尚未启用",
            "插件中心",
            "确认后的匿名只读",
        ] {
            assert!(zh.contains(text));
        }
        for text in [
            "Guest",
            "local files",
            "private repository",
            "unavailable",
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
        for mode in [
            Mode::Safe,
            #[cfg(feature = "devtools")]
            Mode::Private,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            for english in [false, true] {
                for name in ["Google", "GitHub", "WebDAV", "插件中心", "Plugin center"] {
                    assert!(!notice(mode, english).contains(name));
                }
            }
        }
        assert!(notice(Mode::Safe, false).contains("已停用"));
        assert!(notice(Mode::Safe, true).contains("local files"));
        #[cfg(feature = "devtools")]
        {
            assert!(notice(Mode::Private, false).contains("不会同步"));
            assert!(notice(Mode::Private, true).contains("does not use your regular account"));
            assert!(notice(Mode::Probe, false).contains("已停用"));
            assert!(notice(Mode::Probe, true).contains("disabled"));
        }
    }
}
