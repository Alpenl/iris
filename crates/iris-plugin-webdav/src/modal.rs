//! Declarative connection modal builder and form submission validator for `iris.webdav`.

use std::collections::BTreeMap;

use iris_plugin_sdk::{
    api::{
        Color, FieldCondition, PluginModal, is_valid_id,
        v2::{HostCommand, source::SourceDescriptor},
        validate_single_line,
    },
    source::SourceSummariesBuilder,
    ui::{self, ModalBuilder},
};

use super::protocol::validate_stream_url;

use super::protocol::{WebDavAuth, WebDavConnection, normalize_dav_path};

pub(super) const ADD_MODAL_ID: &str = "webdav.add";
pub(super) const EDIT_MODAL_ID: &str = "webdav.edit";
pub(super) const TEST_ACTION_ID: &str = "test";
/// Provider-level summary key under which configured connections are published, so the
/// host can list them (e.g. "家庭 NAS") after a restart without waking this plugin.
pub(super) const SUMMARY_SOURCE_ID: &str = "webdav";
const CONNECTION_ICON: &str = "globe";

pub(super) fn toast(msg: impl Into<String>) -> Vec<HostCommand> {
    vec![ui::toast(msg)]
}

pub(super) fn is_bidi_control(ch: char) -> bool {
    matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

pub(super) fn clean_descriptor_text(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.chars() {
        if ch.is_control() || is_bidi_control(ch) {
            continue;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

pub(super) fn display_name(c: &WebDavConnection) -> String {
    let name = clean_descriptor_text(&c.name, 256);
    if name.trim().is_empty() {
        c.id.clone()
    } else {
        name
    }
}

/// Commands re-announcing every configured connection: full descriptors for the live
/// session plus opaque summaries (id, name, icon only — never endpoints or credentials).
pub(super) fn source_commands(servers: &[WebDavConnection]) -> Vec<HostCommand> {
    vec![
        HostCommand::SetSources {
            sources: source_descriptors(servers),
        },
        source_summaries(servers),
    ]
}

pub(super) fn source_summaries(servers: &[WebDavConnection]) -> HostCommand {
    servers
        .iter()
        .fold(SourceSummariesBuilder::new(SUMMARY_SOURCE_ID), |b, c| {
            b.entry(c.id.clone(), display_name(c), Some(CONNECTION_ICON.into()))
        })
        .into_command()
}

pub(super) fn source_descriptors(servers: &[WebDavConnection]) -> Vec<SourceDescriptor> {
    servers
        .iter()
        .map(|c| {
            let raw_subtitle = if c.base_path.is_empty() || c.base_path == "/" {
                c.endpoint.clone()
            } else {
                format!("{} · {}", c.endpoint, c.base_path)
            };
            let subtitle = clean_descriptor_text(&raw_subtitle, 256);
            SourceDescriptor {
                id: c.id.clone(),
                name: display_name(c),
                subtitle: (!subtitle.is_empty()).then_some(subtitle),
                icon: Some(CONNECTION_ICON.into()),
                badge: Some("WebDAV".into()),
                supports_search: true,
                requires_auth: false,
                auth_command_id: None,
                configurable: true,
                removable: true,
            }
        })
        .collect()
}

pub(super) fn allocate_id(servers: &[WebDavConnection], name: &str, endpoint: &str) -> String {
    let slug = |raw: &str| -> String {
        let mut out = String::new();
        for ch in raw.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
            } else if !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
            if out.len() >= 32 {
                break;
            }
        }
        out.trim_matches('-').to_string()
    };
    let mut base = slug(name);
    if base.is_empty() {
        let host = validate_stream_url(endpoint)
            .ok()
            .and_then(|u| u.host_str().map(String::from))
            .unwrap_or_default();
        base = slug(&host);
    }
    if base.is_empty() || !is_valid_id(&base) {
        base = "dav".into();
    }
    if !servers.iter().any(|s| s.id == base) {
        return base;
    }
    (2..10_000)
        .map(|i| format!("{base}-{i}"))
        .find(|cand| is_valid_id(cand) && !servers.iter().any(|s| &s.id == cand))
        .unwrap_or_else(|| format!("dav-{}", servers.len() + 1))
}

pub(super) fn build_modal(existing: Option<&WebDavConnection>, has_secret: bool) -> PluginModal {
    build_modal_with_probe(existing, has_secret, None)
}

pub(super) fn build_modal_with_probe(
    existing: Option<&WebDavConnection>,
    has_secret: bool,
    probe_items: Option<usize>,
) -> PluginModal {
    let (modal_id, title) = match existing {
        Some(c) => (
            EDIT_MODAL_ID,
            clean_descriptor_text(&format!("编辑 WebDAV · {}", display_name(c)), 256),
        ),
        None => (ADD_MODAL_ID, "添加 WebDAV".into()),
    };
    let (auth_key, username) = match existing.map(|c| &c.auth) {
        Some(WebDavAuth::Basic { username }) => ("basic", clean_descriptor_text(username, 256)),
        Some(WebDavAuth::Bearer) => ("token", String::new()),
        Some(WebDavAuth::None) => ("anonymous", String::new()),
        None => ("basic", String::new()),
    };
    let name_val = existing
        .map(|c| clean_descriptor_text(&c.name, 256))
        .unwrap_or_default();
    let endpoint_val = existing
        .map(|c| clean_descriptor_text(&c.endpoint, 4096))
        .unwrap_or_default();
    let base_val = existing
        .map(|c| {
            let cleaned = clean_descriptor_text(&c.base_path, 4096);
            if cleaned.is_empty() {
                "/".into()
            } else {
                cleaned
            }
        })
        .unwrap_or_else(|| "/".into());
    let sec_hint = if has_secret {
        "已保存，留空就沿用。改了地址、登录方式或用户名，要重新填一次。"
    } else {
        "存进系统钥匙串，不写进配置文件"
    };
    let mut builder = ModalBuilder::new(modal_id, title)
        .subtitle("NAS、Nextcloud、AList、dufs 这类 WebDAV 存储都可以。")
        .input("name", "名称", name_val, "例如：家里的 NAS")
        .input(
            "endpoint",
            "地址",
            endpoint_val,
            "https://nas.local:5006/dav",
        )
        .label("不要把账号密码写进地址里", true, false)
        .select_pairs(
            "auth",
            Some("登录方式".into()),
            auth_key,
            [
                ("basic", "账号密码"),
                ("token", "令牌"),
                ("anonymous", "不需要"),
            ],
            None,
        )
        .input_when(
            "username",
            "用户名",
            username,
            "输入用户名",
            FieldCondition::equals("auth", "basic"),
        )
        .secret_input_when(
            "password",
            "密码",
            "输入密码",
            FieldCondition::equals("auth", "basic"),
        )
        .secret_input_when(
            "token",
            "令牌",
            "输入访问令牌",
            FieldCondition::equals("auth", "token"),
        )
        .label_when(
            sec_hint,
            true,
            false,
            FieldCondition::equals_any("auth", ["basic", "token"]),
        )
        .input("base_path", "从哪个文件夹开始", base_val, "/Movies")
        .label("可留空，从根目录开始", true, false)
        .secondary_action(TEST_ACTION_ID, "测试连接")
        .submit_label("保存并连接")
        .cancel_label("取消");
    if let Some(count) = probe_items {
        builder = builder.status(
            format!("已连通 · {count} 项"),
            Some(Color::Hex("#34D399".into())),
        );
    }
    builder.build()
}

pub(super) struct ValidatedServer {
    pub conn: WebDavConnection,
    /// A newly supplied secret. Unchanged credentials retain their previous key.
    pub secret: Option<String>,
}

pub(super) fn validate_modal_submit(
    servers: &[WebDavConnection],
    modal_id: &str,
    editing_id: Option<&str>,
    values: &BTreeMap<String, String>,
) -> Result<ValidatedServer, String> {
    let edit = if modal_id == ADD_MODAL_ID {
        None
    } else if modal_id == EDIT_MODAL_ID {
        let id = editing_id
            .ok_or("未找到正在编辑的连接，它可能刚被移除。请关掉这个窗口重新打开编辑。")?;
        Some(
            servers
                .iter()
                .find(|s| s.id == id)
                .ok_or("这个位置已经被移除了。需要的话重新添加一次。")?,
        )
    } else {
        return Err("这个表单已经过期。请关掉它重新打开。".into());
    };
    if edit.is_none() && servers.len() >= 32 {
        return Err("最多只能添加 32 个 WebDAV 位置。先移除不用的再添加。".into());
    }
    let field = |key| values.get(key).map_or("", String::as_str);
    let name = field("name").trim();
    let endpoint = field("endpoint").trim();
    let username = field("username").trim();
    let (auth, secret) = match field("auth") {
        "anonymous" => (WebDavAuth::None, ""),
        "basic" => {
            if username.is_empty() {
                return Err("选了「账号密码」就要填用户名。填上用户名，或换一种登录方式。".into());
            }
            (
                WebDavAuth::Basic {
                    username: username.into(),
                },
                field("password"),
            )
        }
        "token" => (WebDavAuth::Bearer, field("token")),
        _ => return Err("请选择有效的登录方式。".into()),
    };
    let invalid_basic_user = matches!(auth, WebDavAuth::Basic { .. })
        && (validate_single_line(username, 256).is_err() || username.contains(':'));
    let invalid_secret =
        auth != WebDavAuth::None && (secret.len() > 2048 || secret.contains(['\r', '\n', '\0']));
    if name.is_empty()
        || validate_single_line(name, 256).is_err()
        || validate_single_line(endpoint, 4096).is_err()
        || validate_single_line(field("base_path"), 4096).is_err()
        || invalid_basic_user
        || invalid_secret
    {
        return Err(
            "名称、地址、用户名或凭据里有不支持的字符，或者太长了。检查一下再保存。".into(),
        );
    }
    let mut url = validate_stream_url(endpoint).map_err(
        |_| "地址要以 http:// 或 https:// 开头，而且不能带账号密码。账号密码请填在下面。",
    )?;
    url.set_query(None);
    url.set_fragment(None);
    let reuse = edit.is_some_and(|old| {
        old.auth == auth
            && super::config::secret_key(old).is_some()
            && url::Url::parse(&old.endpoint).is_ok_and(|u| u.origin() == url.origin())
    });
    if auth != WebDavAuth::None && secret.is_empty() && !reuse {
        return Err(match auth {
            WebDavAuth::Basic { .. } => {
                "还没填密码。新添加的位置，或改了地址、登录方式、用户名后，都要重新填一次。"
            }
            WebDavAuth::Bearer => {
                "还没填令牌。新添加的位置，或改了地址、登录方式后，都要重新填一次。"
            }
            WebDavAuth::None => unreachable!(),
        }
        .into());
    }
    let id = edit.map_or_else(
        || allocate_id(servers, name, url.as_str()),
        |old| old.id.clone(),
    );
    let credential_key = if reuse {
        edit.and_then(super::config::secret_key).map(str::to_owned)
    } else {
        None
    };
    let conn = WebDavConnection {
        id,
        name: name.into(),
        endpoint: url.into(),
        base_path: normalize_dav_path(field("base_path")),
        auth,
        credential_key,
    };
    conn.root_segments().map_err(
        |_| "「从哪个文件夹开始」不是有效的路径。写成 /Movies 这样，或留空从根目录开始。",
    )?;
    let secret = (conn.auth != WebDavAuth::None && !secret.is_empty()).then(|| secret.into());
    Ok(ValidatedServer { conn, secret })
}
