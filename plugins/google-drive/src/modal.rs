//! Declarative `ModalBuilder` views and form input helpers for multi-account
//! management (`gdrive.manage`) and 4-mode OAuth 2.0 login (`gdrive.account`).

use std::collections::BTreeMap;

use iris_plugin_sdk::{
    api::{ButtonSpec, Color, PluginModal, Widget, v2::HostCommand},
    ui::{self, ModalBuilder, button_spec},
};
use url::Url;

use crate::api::SCOPE_DRIVE_FILE;
use crate::auth::{AuthDraft, POLL_DEVICE_ACTION_ID};
use crate::config::{AccountRecord, MAX_ACCOUNTS, RootPreference, clean_descriptor_text};

pub const MANAGE_MODAL_ID: &str = "gdrive.manage";
pub const ACCOUNT_MODAL_ID: &str = "gdrive.account";

pub const ACTION_OPEN_ADD_ACCOUNT: &str = "open_add_account";
pub const ACTION_CLOSE_MANAGE: &str = "close_manage";
pub const ACTION_SWITCH_MODE: &str = "switch_mode";
pub const ACTION_SWITCH_TOKEN_KIND: &str = "switch_token_kind";
pub const ACTION_COPY_LOOPBACK_URL: &str = "copy_loopback_url";
pub const ACTION_COPY_PASTE_URL: &str = "copy_paste_url";
pub const ACTION_COPY_DEVICE_CODE: &str = "copy_device_code";
pub const ACTION_RESET_PASTE_PKCE: &str = "reset_paste_pkce";
pub const ACTION_RESET_DEVICE_FLOW: &str = "reset_device_flow";
pub const ACTION_POLL_DEVICE_NOW: &str = "poll_device_now";
pub const ACTION_CANCEL_AUTH_FLOW: &str = "cancel_auth_flow";

pub const PREFIX_CONFIGURE_ACCOUNT: &str = "configure.";
pub const PREFIX_REMOVE_ACCOUNT: &str = "remove.";

pub fn toast(msg: impl Into<String>) -> Vec<HostCommand> {
    vec![ui::toast(msg)]
}

pub fn build_manage_modal(accounts: &[AccountRecord]) -> PluginModal {
    let mut builder = ModalBuilder::new(MANAGE_MODAL_ID, "管理 Google Drive 账号")
        .width(560.0)
        .max_height(640.0)
        .hide_footer(true)
        .subtitle("支持最多 24 个 Google 账号同时在线；每个账号在侧边栏作为独立云端数据源显示")
        .stat(
            "已登录账号",
            format!("{} / {MAX_ACCOUNTS}", accounts.len()),
            true,
        );

    if accounts.is_empty() {
        builder = builder.card(
            Some("暂无已登录账号".into()),
            vec![Widget::Label {
                text: "点击下方「添加新 Google 账号…」可通过桌面一键 PKCE、手动粘贴回调、TV 设备验证码或 Refresh/rclone 令牌登录。".into(),
                muted: true,
                mono: false,
                color: None,
                size: None,
                bold: false,
            }],
            false,
        );
    } else {
        builder = builder.divider();
        for acct in accounts {
            let email_part = if acct.email.trim().is_empty() {
                "未知邮箱"
            } else {
                acct.email.as_str()
            };
            let abuse_tag = if acct.acknowledge_abuse {
                " · 允许风险文件"
            } else {
                ""
            };
            let subtitle = format!(
                "{email_part} · 默认目录：{}{abuse_tag}",
                acct.default_root.label()
            );
            let (badge, badge_color) = if acct.needs_reauth {
                ("需重新登录".to_string(), Color::Hex("#F87171".into()))
            } else {
                (acct.auth_mode.badge_label().to_string(), Color::Accent)
            };
            let remove_btn = ButtonSpec {
                label: "移除".into(),
                action_id: format!("{PREFIX_REMOVE_ACCOUNT}{}", acct.account_id),
                icon: Some("minus".into()),
                accent: false,
                color: None,
                disabled: false,
                tooltip: Some("移除该账号并清理本地凭据库密钥".into()),
            };
            builder = builder.widget(Widget::ListItem {
                id: format!("item.{}", acct.account_id),
                title: acct.display_name.clone(),
                subtitle: Some(subtitle),
                badge: Some(badge),
                active: !acct.needs_reauth,
                action_id: format!("{PREFIX_CONFIGURE_ACCOUNT}{}", acct.account_id),
                thumbnail: None,
                badge_color: Some(badge_color),
                secondary_action: Some(remove_btn),
            });
        }
    }

    let mut add_btn = ButtonSpec {
        label: "添加新 Google 账号…".into(),
        action_id: ACTION_OPEN_ADD_ACCOUNT.into(),
        icon: Some("plus".into()),
        accent: true,
        color: None,
        disabled: accounts.len() >= MAX_ACCOUNTS,
        tooltip: (accounts.len() >= MAX_ACCOUNTS)
            .then(|| format!("已达到 {MAX_ACCOUNTS} 个账号上限")),
    };
    if accounts.len() >= MAX_ACCOUNTS {
        add_btn.accent = false;
    }
    let close_btn = button_spec("关闭", ACTION_CLOSE_MANAGE, false);

    builder
        .divider()
        .button_group(vec![add_btn, close_btn])
        .build()
}

pub fn build_account_modal(
    existing: Option<&AccountRecord>,
    draft: &AuthDraft,
    auth_in_flight: bool,
    now_ms: u64,
) -> PluginModal {
    let title = match existing {
        Some(acct) => format!("配置 Google Drive · {}", acct.display_name),
        None => "添加 Google Drive 账号".into(),
    };

    let mut mode_options: Vec<(&str, &str)> = Vec::with_capacity(5);
    if existing.is_some() {
        mode_options.push(("settings_only", "仅修改显示名称与目录偏好（保留当前登录）"));
    }
    mode_options.extend([
        (
            "desktop_loopback",
            "桌面浏览器一键授权 (Loopback PKCE · 推荐)",
        ),
        ("desktop_paste", "手动粘贴回调链接/授权码 (PKCE 无监听)"),
        ("device_code", "TV / 受限输入设备验证码 (Device Code)"),
        (
            "token_import",
            "直接导入令牌 (Refresh / rclone JSON / Access Token)",
        ),
    ]);

    let selected_mode = if mode_options.iter().any(|(k, _)| *k == draft.mode) {
        draft.mode.as_str()
    } else {
        "desktop_loopback"
    };

    let mut builder = ModalBuilder::new(ACCOUNT_MODAL_ID, title)
        .width(560.0)
        .max_height(680.0)
        .cancel_label("取消")
        .subtitle(match existing {
            Some(acct) if !acct.email.is_empty() => format!(
                "当前绑定账号：{} ({})",
                acct.email,
                acct.auth_mode.badge_label()
            ),
            _ => "使用您自己的 Google Cloud OAuth 2.0 客户端安全直连 Google Drive API v3".into(),
        });

    if let Some(msg) = draft.status_message.as_deref().filter(|s| !s.is_empty()) {
        builder = builder.card(
            Some("状态提示".into()),
            vec![Widget::Label {
                text: clean_descriptor_text(msg, 500),
                muted: false,
                mono: false,
                color: None,
                size: None,
                bold: false,
            }],
            true,
        );
    }

    builder = builder
        .select_pairs(
            "mode",
            Some(if existing.is_some() {
                "操作 / 登录模式".into()
            } else {
                "OAuth 2.0 登录模式".into()
            }),
            selected_mode,
            mode_options,
            Some(ACTION_SWITCH_MODE.into()),
        )
        .input(
            "display_name",
            "显示名称 / 备注（可选）",
            &draft.display_name,
            "留空将自动使用 Google 账号名称（同邮箱多别名可填写不同备注）",
        )
        .select_pairs(
            "default_root",
            Some("默认起始目录".into()),
            draft.default_root.select_key(),
            [
                ("hub", "全部位置导航页 (推荐)"),
                ("mydrive", "我的云端硬盘 (My Drive)"),
                ("shared", "与我共享 (Shared with me)"),
                ("starred", "已加星标 (Starred)"),
                ("drives", "共享云端硬盘 (Shared Drives)"),
            ],
            None,
        )
        .toggle(
            "acknowledge_abuse",
            "允许下载被 Google 标记风险的文件 (acknowledgeAbuse)",
            draft.acknowledge_abuse,
            None,
        )
        .divider();

    match selected_mode {
        "settings_only" => {
            if let Some(acct) = existing {
                builder = builder.stat(
                    "当前授权方式",
                    format!(
                        "{}{}",
                        acct.auth_mode.badge_label(),
                        if acct.needs_reauth {
                            "（凭证已失效，建议切换模式重新授权）"
                        } else {
                            "（有效）"
                        }
                    ),
                    !acct.needs_reauth,
                );
            }
            builder = builder
                .button("返回账号管理列表", "manage_accounts", None, false)
                .submit_label("保存设置");
        }
        "desktop_loopback" => {
            builder = builder
                .label(
                    "宿主将在本地启动一次性 127.0.0.1 随机端口 PKCE (S256) 监听并拉起系统浏览器，支持在 Google 账号选择器中自由登录多个不同账号。",
                    true,
                    false,
                )
                .input(
                    "client_id",
                    "OAuth Client ID（桌面应用 Desktop app）",
                    &draft.client_id,
                    "1234567890-abcdef.apps.googleusercontent.com",
                )
                .secret_input(
                    "client_secret",
                    "Client Secret",
                    if existing.is_some() {
                        "GOCSPX-...（桌面客户端必填；留空可复用同 Client ID 原密钥或用于公共客户端）"
                    } else {
                        "GOCSPX-...（Google 桌面应用客户端必填；iOS/UWP 公共客户端可留空）"
                    },
                );

            if let Some(auth_url) = draft
                .loopback_auth_url
                .as_deref()
                .filter(|u| is_valid_http_link(u))
            {
                builder = builder
                    .link(
                        "正在等待浏览器完成 Google 授权回调（若未自动弹出请点击打开）",
                        auth_url,
                        Some("打开 Google 授权页".into()),
                    )
                    .button_group(vec![
                        button_spec("复制授权链接", ACTION_COPY_LOOPBACK_URL, false),
                        button_spec("取消等待", ACTION_CANCEL_AUTH_FLOW, false),
                    ]);
            }

            builder = builder.submit_label(if auth_in_flight {
                "重新发起浏览器一键授权"
            } else {
                "打开浏览器一键授权"
            });
        }
        "desktop_paste" => {
            builder = builder
                .label(
                    "零端口监听 PKCE 模式：适合远程桌面、无默认浏览器或隔离浏览器环境。浏览器授权后将跳转至 http://127.0.0.1（显示无法连接属正常现象），直接复制地址栏完整链接粘贴到下方即可。",
                    true,
                    false,
                )
                .input(
                    "client_id",
                    "OAuth Client ID（桌面应用 Desktop app）",
                    &draft.client_id,
                    "1234567890-abcdef.apps.googleusercontent.com",
                )
                .secret_input(
                    "client_secret",
                    "Client Secret",
                    "GOCSPX-...（桌面客户端必填；第二次提交回调时若已填写过可留空）",
                );

            let ready_url = draft
                .paste_pkce
                .as_ref()
                .and_then(|p| p.auth_url.as_deref())
                .filter(|u| is_valid_http_link(u));
            if let Some(url) = ready_url {
                builder = builder
                    .link(
                        "第 1 步：在浏览器中打开此 PKCE 授权页并登录 Google 账号",
                        url,
                        Some("打开授权页".into()),
                    )
                    .button_group(vec![
                        button_spec("复制授权链接", ACTION_COPY_PASTE_URL, false),
                        button_spec("重新生成 PKCE 链接", ACTION_RESET_PASTE_PKCE, false),
                    ]);
            } else {
                builder = builder.label(
                    "提示：填写上方 Client ID 后，先留空回调输入框并点击底部按钮即可生成专属 PKCE 授权链接。",
                    true,
                    false,
                );
            }

            builder = builder
                .input(
                    "pasted_callback",
                    "第 2 步：粘贴浏览器跳转后的回调 URL 或授权码 (code)",
                    "",
                    "http://127.0.0.1/?state=...&code=4/0A... 或直接粘贴授权码",
                )
                .submit_label(if ready_url.is_some() {
                    "验证回调并登录"
                } else {
                    "生成授权链接 / 验证登录"
                });
        }
        "device_code" => {
            builder = builder
                .card(
                    Some("TV / 受限输入设备 Scope 说明".into()),
                    vec![Widget::Label {
                        text: format!(
                            "Google 设备验证码接口仅支持 {} 权限（无法申请 drive.readonly 完整网盘只读权限）；若需浏览网盘全部既有视频与文件夹，请优先使用「桌面浏览器一键授权」或「手动粘贴回调」模式。",
                            SCOPE_DRIVE_FILE
                        ),
                        muted: true,
                        mono: false,
                        color: None,
                        size: None,
                        bold: false,
                    }],
                    false,
                )
                .input(
                    "client_id",
                    "OAuth Client ID（TVs and Limited-Input devices）",
                    &draft.client_id,
                    "1234567890-tvclient.apps.googleusercontent.com",
                )
                .secret_input(
                    "client_secret",
                    "Client Secret",
                    "GOCSPX-...（TV 客户端密钥，若 Google Cloud 提供请填写）",
                )
                .input(
                    "device_scope",
                    "OAuth Scope（默认 drive.file）",
                    &draft.device_scope,
                    SCOPE_DRIVE_FILE,
                );

            if let Some(df) = &draft.device_flow {
                builder = builder
                    .divider()
                    .stat("设备验证码 (User Code)", &df.user_code, true);
                if is_valid_http_link(&df.verification_url) {
                    builder = builder.link(
                        "在手机或电脑浏览器打开 Google 设备验证页并输入上方验证码",
                        &df.verification_url,
                        Some("打开 Google 设备验证页".into()),
                    );
                }
                builder = builder
                    .progress("验证码剩余有效期", df.remaining_ratio(now_ms))
                    .button_group(vec![
                        button_spec("复制设备验证码", ACTION_COPY_DEVICE_CODE, true),
                        button_spec("立即检查授权", ACTION_POLL_DEVICE_NOW, false),
                        button_spec("重置设备码", ACTION_RESET_DEVICE_FLOW, false),
                    ]);

                if df.expired_or_denied.is_none() && now_ms < df.deadline_ms {
                    let interval = df.interval_ms.clamp(5_000, 60_000);
                    builder = builder.timer(interval, POLL_DEVICE_ACTION_ID);
                }
            }

            builder = builder.submit_label(if draft.device_flow.is_some() {
                "重新获取设备验证码"
            } else {
                "获取设备验证码"
            });
        }
        "token_import" => {
            let selected_kind = if draft.token_kind == "access_token" {
                "access_token"
            } else {
                "refresh_token"
            };
            builder = builder.select_pairs(
                "token_kind",
                Some("导入令牌类型".into()),
                selected_kind,
                [
                    (
                        "refresh_token",
                        "Refresh Token 或 rclone JSON（支持后台自动续期 · 推荐）",
                    ),
                    (
                        "access_token",
                        "临时 Access Token（约 1 小时有效，无需 Client ID）",
                    ),
                ],
                Some(ACTION_SWITCH_TOKEN_KIND.into()),
            );

            if selected_kind == "refresh_token" {
                builder = builder
                    .input(
                        "client_id",
                        "OAuth Client ID（若 JSON 中已包含 client_id 可留空）",
                        &draft.client_id,
                        "1234567890-abcdef.apps.googleusercontent.com",
                    )
                    .secret_input(
                        "client_secret",
                        "Client Secret",
                        "GOCSPX-...（若 JSON 中已包含或为公共客户端可留空）",
                    )
                    .secret_input(
                        "token_payload",
                        "Refresh Token 或 rclone token JSON",
                        "粘贴 1//0g... 或 {\"access_token\":\"...\",\"refresh_token\":\"...\"}",
                    );
            } else {
                builder = builder.secret_input(
                    "token_payload",
                    "临时 Access Token 或 JSON",
                    "粘贴 ya29....（支持自动剥离 Bearer 前缀，将在 1 小时后过期）",
                );
            }
            builder = builder.submit_label("验证并导入账号");
        }
        _ => {
            builder = builder.submit_label("确定");
        }
    }

    builder.build()
}

fn is_valid_http_link(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
}

/// Syncs common non-secret preference fields from a `ModalSubmit` map into `draft`
/// and validates lengths / control characters.
pub fn sync_draft_from_submit(
    draft: &mut AuthDraft,
    values: &BTreeMap<String, String>,
) -> Result<(), String> {
    if let Some(mode) = values
        .get("mode")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        draft.mode = mode.to_owned();
    }
    if let Some(tk) = values
        .get("token_kind")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        draft.token_kind = tk.to_owned();
    }
    if let Some(name) = values.get("display_name") {
        let trimmed = name.trim();
        if trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
            return Err("显示名称过长或包含非法控制字符".into());
        }
        draft.display_name = trimmed.to_owned();
    }
    if let Some(root_key) = values.get("default_root") {
        draft.default_root = RootPreference::from_select_key(root_key.trim());
    }
    if let Some(abuse) = values.get("acknowledge_abuse") {
        draft.acknowledge_abuse = matches!(abuse.trim(), "true" | "1" | "on");
    }
    if let Some(cid) = values.get("client_id") {
        let trimmed = cid.trim();
        if trimmed.len() > 256 || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("Client ID 格式无效（不能包含空格或控制字符，且不超过 256 字节）".into());
        }
        draft.client_id = trimmed.to_owned();
    }
    if let Some(csec) = values.get("client_secret") {
        let trimmed = csec.trim();
        if trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
            return Err("Client Secret 长度超限或包含控制字符".into());
        }
        if !trimmed.is_empty() {
            draft.client_secret = trimmed.to_owned();
        }
    }
    if let Some(scope) = values.get("device_scope") {
        let trimmed = scope.trim();
        if trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
            return Err("OAuth Scope 长度超限或包含非法字符".into());
        }
        draft.device_scope = if trimmed.is_empty() {
            SCOPE_DRIVE_FILE.into()
        } else {
            trimmed.to_owned()
        };
    }
    Ok(())
}

pub fn require_client_id(cid: &str) -> Result<String, String> {
    let trimmed = cid.trim();
    if trimmed.is_empty() {
        return Err("请填写 Google OAuth Client ID".into());
    }
    if trimmed.len() > 256 || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Client ID 格式无效（不能包含空白或控制字符）".into());
    }
    Ok(trimmed.to_owned())
}
