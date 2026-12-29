//! This build has no configured account service. Opening this page must
//! neither instantiate a service client nor probe the system credential store.
use crate::startup::Mode;

pub(super) fn notice(mode: Mode, english: bool) -> &'static str {
    match (mode, english) {
        (Mode::Normal, false) => {
            "访客模式。登录和云同步尚未启用。无需登录即可打开本地文件或预览离线反馈。"
        }
        (Mode::Normal, true) => {
            "Guest mode. Sign-in and cloud sync are unavailable. Open local files or preview feedback without signing in."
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
        assert!(notice(Mode::Normal, false).contains("访客"));
        assert!(notice(Mode::Normal, true).contains("unavailable"));
        assert!(notice(Mode::Safe, false).contains("已停用"));
        assert!(notice(Mode::Safe, true).contains("local files"));
        #[cfg(feature = "devtools")]
        {
            assert!(notice(Mode::Private, false).contains("不会同步"));
            assert!(notice(Mode::Probe, true).contains("disabled"));
        }
    }
}
