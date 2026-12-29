//! Account, private plugins and diagnostics in General settings.
use iris_app::account::AccountError;
use iris_core::locale::UiLocale;

pub(in crate::ui) fn error_label(loc: UiLocale, error: AccountError) -> &'static str {
    match error {
        AccountError::Unavailable => loc.pick("连接失败，请检查网络后重试。", "Could not connect. Check your network and try again."),
        AccountError::Expired => loc.pick("会话已过期，请重新登录。", "Session expired. Sign in again."),
        AccountError::Conflict => loc.pick("该身份已绑定其他账号，无法替换。", "This identity is already linked to another account."),
        AccountError::Vault => loc.pick("系统凭据库无法读写或记录已变更。请检查后重试。", "The system credential store is unavailable or the saved session changed. Retry after checking it."),
        AccountError::Denied => loc.pick("未授予访问权限。", "Access was denied."),
        AccountError::Timeout => loc.pick("授权超时，请重试。", "Authorization timed out. Try again."),
        AccountError::Cancelled => loc.pick("操作已取消。", "Cancelled."),
        AccountError::GithubAuthorization => loc.pick("请重新授权 GitHub 后刷新列表。", "Authorize GitHub again, then refresh the list."),
        AccountError::Limit => loc.pick("已达到查询上限，请减少授权仓库数量或稍后再试。", "Query limit reached. Select fewer repositories or try again later."),
        AccountError::LocalLogoutOnly => loc.pick("已在本机退出。服务端未确认撤销，会话将在到期后失效。", "Signed out locally. The server could not confirm revocation. The session will expire automatically."),
    }
}

l10n! {
    pub(in crate::ui), {
        enable_telemetry_hint => ("请在常规中开启遥测和错误摘要", "Enable telemetry and error summaries in General");
    }
}

l10n! {
    pub(in crate::ui), {
        checking => ("正在读取登录状态…", "Checking your session…");
        signing_out => ("正在退出…", "Signing out…");
        discovering => ("正在检查已授权仓库的最新版本…", "Checking the latest releases in selected repositories…");
        complete_in_browser => ("请在浏览器中完成授权，5 分钟内有效。", "Complete authorization in your browser within five minutes.");
        verifying => ("正在确认身份…", "Verifying your identity…");
        cancel => ("取消", "Cancel");
        sign_out => ("退出登录", "Sign out");
        retry => ("重试", "Retry");
        sign_in => ("登录 Iris", "Sign in to Iris");
        sign_in_hint => ("无需登录即可播放和安装公开插件。登录后可以绑定另一个账号。", "Playback and public plugins work without signing in. You can link another account after signing in.");
        google_login => ("用 Google 登录", "Sign in with Google");
        github_login => ("用 GitHub 登录", "Sign in with GitHub");
        google_link => ("绑定 Google", "Link Google");
        github_link => ("绑定 GitHub", "Link GitHub");
        link_hint => ("绑定后可用任一账号登录。若另一账号曾单独登录，将合并身份并退出其旧会话。", "After linking, either account can sign in. A separate account will be merged and its previous sessions signed out.");
        linked => ("已绑定，可使用任一账号登录。", "Linked. You can sign in with either account.");
        select_repositories => ("选择仓库", "Select repositories");
        refresh => ("刷新列表", "Refresh");
        authorize => ("授权 GitHub", "Authorize GitHub");
        private_plugins => ("我的私有插件", "My private plugins");
        private_plugins_hint => ("在 GitHub 为选定的个人或组织仓库授权只读访问，刷新后显示最新正式版中的 .irisplugin 包。安装需审核权限，更新时请重新安装。", "Give the GitHub App read access to selected personal or organization repositories. Refresh to find .irisplugin files in the latest stable releases. Review permissions on install and reinstall to update.");
        no_packages => ("没有找到符合条件的发行包，请检查仓库授权和发布文件。", "No matching packages. Check repository access and release assets.");
        install => ("安装", "Install");
        downloading => ("正在下载插件…", "Downloading a plugin…");
        safe_mode => ("安全模式下暂停登录和遥测。", "Account access and telemetry are paused in Safe Mode.");
        unconfigured => ("此构建未配置在线服务，无法登录，也不会发送遥测数据。", "This build has no service configured. Sign-in is unavailable and no telemetry is sent.");
        diagnostics => ("诊断", "Diagnostics");
        allow_telemetry => ("允许遥测", "Allow telemetry");
        telemetry_hint => ("每天用随机安装标识统计活跃安装数，附带版本、系统和处理器架构。与登录身份分开，关闭后停止发送。", "Count active installations daily using a random installation ID, app version, OS and CPU architecture. Reports are separate from your account. Turn off to stop sending.");
        error_summaries => ("上传错误摘要", "Share error summaries");
        error_hint => ("只发送错误类型、代码和次数。不上传文件名、播放地址、日志原文或账号信息。", "Send only error types, codes and counts. File names, media URLs, raw logs and account details are excluded.");
        enable_first => ("需先开启遥测", "Enable telemetry first");
        send_report => ("上传", "Upload");
        sending => ("正在上传…", "Sending…");
        no_errors => ("没有可上传的错误记录", "No errors to send");
        report_title => ("上传错误日志", "Upload Error Log");
        report_hint => ("手动发送本次运行最近 32 条脱敏错误，含级别、顺序和相对时间。报告保留 7 天，不含安装标识。可将编号提供给维护者。", "Send up to 32 recent errors from this session with severity, order and relative timing. Reports exclude the installation ID and expire in seven days. Share the report ID with a maintainer.");
        sent => ("已上传", "Sent");
        copy_id => ("复制编号", "Copy ID");
        failed => ("上传失败，请稍后重试。", "Could not send the report. Try again later.");
        private_mode => ("隐私模式已暂停遥测。", "Privacy mode has paused telemetry.");
    }
}
