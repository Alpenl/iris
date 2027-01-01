use super::{Choice, Client, Error, Instant, Methods, Outcome, Provider, repository, source};

macro_rules! define_trial_choices {
    ($count:literal; $( $variant:ident => ($id:literal, $zh:literal, $en:literal) ),+ $(,)?) => {
        impl Choice {
            pub(in crate::ui) const ALL: [Self; $count] = [ $( Self::$variant ),+ ];
            pub(in crate::ui) fn names(self) -> (&'static str, &'static str) {
                match self { $( Self::$variant => ($zh, $en) ),+ }
            }
            pub(in crate::ui) fn id(self) -> &'static str {
                match self { $( Self::$variant => $id ),+ }
            }
        }
    };
}

define_trial_choices! { 13;
    Google => ("trial-google", "模拟登录 A · Google", "Simulate sign-in A · Google"),
    GitHub => ("trial-github", "模拟登录 B · GitHub", "Simulate sign-in B · GitHub"),
    SignOut => ("trial-logout", "退出模拟账号", "Sign out of mock account"),
    CancelLogin => ("trial-cancel", "取消一次 A 登录，保留回执", "Cancel sign-in A and hold reply"),
    ReturnLogin => ("trial-login-reply", "送回旧登录回执", "Deliver late sign-in reply"),
    SendEdit => ("trial-edit", "发送一条模拟收藏修改", "Send one mock favorite change"),
    ReturnEdit => ("trial-edit-reply", "送回收藏回执", "Deliver favorite reply"),
    Bind => ("trial-link", "尝试绑定同邮箱的另一账号", "Try linking a different account with the same email"),
    Remove => ("trial-unlink", "尝试移除最后一种登录方式", "Try removing the last sign-in method"),
    GrantRepo => ("trial-repository", "授权模拟私库", "Allow mock private repository"),
    RevokeRepo => ("trial-revoke-repository", "撤回私库授权", "Revoke repository access"),
    GrantSource => ("trial-source", "授权模拟来源", "Allow mock source"),
    RevokeSource => ("trial-revoke-source", "撤回来源授权", "Revoke source access"),
}

impl Outcome {
    pub(in crate::ui) fn text(self, english: bool) -> &'static str {
        let (zh, en) = match self {
            Self::SystemStored => (
                "模拟授权已写入系统凭据库。",
                "Mock access saved in the system credential store.",
            ),
            Self::SessionOnly => (
                "模拟授权仅限本次演练。",
                "Mock access lasts only for this exercise.",
            ),
            Self::SignedOut => (
                "已退出，未确认的修改留在原账号。",
                "Signed out. Unconfirmed edits stay with their owner.",
            ),
            Self::Revoked => ("已撤回所选模拟授权。", "Selected mock access revoked."),
            Self::LoginHeld => (
                "登录已取消。可切换账号再送回旧回执。",
                "Sign-in canceled. Switch accounts before delivering the old reply.",
            ),
            Self::EditHeld => (
                "修改待确认。可先退出再送回回执。",
                "Change pending. You can sign out before delivering the reply.",
            ),
            Self::Committed => ("模拟收藏已确认。", "Mock favorite confirmed."),
            Self::Rejected(Error::Stale | Error::Expired) => (
                "已拒收失效的回执或操作。",
                "Stale reply or action rejected.",
            ),
            Self::Rejected(Error::LastProvider) => {
                ("须保留一种登录方式。", "Keep at least one sign-in method.")
            }
            Self::Rejected(Error::OwnedElsewhere) => (
                "登录方式属于另一账号，未合并。",
                "That method belongs to another account. No merge was made.",
            ),
            Self::Rejected(_) => ("模拟操作未完成。", "Mock action failed."),
        };
        if english { en } else { zh }
    }
}

impl Client {
    pub(in crate::ui) fn summary(&self, english: bool, now: Instant) -> String {
        let name = match self.account.identity(now).map(|identity| identity.methods) {
            Some(Methods::Only(Provider::Google)) => "A · Google",
            Some(Methods::Only(Provider::GitHub)) => "B · GitHub",
            _ if english => "Guest",
            _ => "访客",
        };
        let pending = match (self.account.pending_count(now), english) {
            (Some(count), true) => format!(" · {count} pending"),
            (Some(count), false) => format!(" · 待确认 {count}"),
            (None, _) => String::new(),
        };
        let state = |enabled| match (enabled, english) {
            (true, false) => "已授权",
            (false, false) => "未授权",
            (true, true) => "on",
            (false, true) => "off",
        };
        let repo = state(self.granted(repository(), now));
        let source = state(self.granted(source(), now));
        let calls = self.service.calls;
        if english {
            format!(
                "Offline simulation. Leaving clears all changes.\n{name}{pending} · Mock requests {calls}\nRepository {repo} · Source {source}"
            )
        } else {
            format!(
                "仅在本机模拟，离开演练即清空。\n{name}{pending} · 模拟请求 {calls}\n私库{repo} · 来源{source}"
            )
        }
    }
}
