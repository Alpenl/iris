//! Data rules for the two sidebar pages, 播放列表 (playlist) and 浏览 (browse).
//!
//! The GPUI layer renders these; everything that decides *what* shows lives here so it
//! can be tested without a window.

use iris_api::CommandSpec;
use iris_api::v2::source::{PlaylistEntry, SourceDescriptor};
use iris_core::catalog::{CatalogItem, QueueItem};
use iris_core::media_uri::MediaUri;
use iris_core::store::Store;

use crate::catalog::CatalogController;
pub use crate::catalog::default_sidebar_mode;
use crate::plugins::PluginController;

/// Effective watch progress ratio (`0.0..=1.0`) for a playlist item, preferring real `Store`
/// progress records (`watched_ratio` / `progress_ratio`) and falling back to plugin metadata
/// (`SourceEntry::watched_ratio`).
pub fn effective_watched_ratio(
    store: &Store,
    uri: &MediaUri,
    entry_watched_ratio: Option<f32>,
) -> Option<f32> {
    store
        .watched_ratio(uri)
        .or_else(|| store.progress_ratio(uri))
        .or(entry_watched_ratio)
        .filter(|r| r.is_finite() && *r > 0.0)
        .map(|r| r.clamp(0.0, 1.0))
}

/// Returns whether a playlist row / episode number grid cell should render as watched:
/// `true` when it precedes `anchor` OR has real watch progress (`watched_ratio > 0.0`),
/// while never dimming the currently active `anchor` cell.
pub fn is_row_watched(row_index: usize, anchor: Option<usize>, watched_ratio: Option<f32>) -> bool {
    if anchor == Some(row_index) {
        return false;
    }
    anchor.is_some_and(|a| row_index < a) || watched_ratio.is_some_and(|r| r.is_finite() && r > 0.0)
}

/// Above this many entries a sequence-style playlist renders as a number grid.
pub const NUMBER_GRID_MIN_ENTRIES: usize = 30;
/// Number grid columns.
pub const NUMBER_GRID_COLUMNS: usize = 6;
/// Number grid segment size (one titled block per 30 entries).
pub const NUMBER_GRID_SEGMENT: usize = 30;

/// Tab label of a source inside its plugin's location: the text after the last
/// 「 · 」 in `name`, or the whole name when there is none.
pub fn source_tab_label(name: &str) -> &str {
    match name.rfind(" · ") {
        Some(at) => {
            let tail = name[at + " · ".len()..].trim();
            if tail.is_empty() { name } else { tail }
        }
        None => name,
    }
}

/// One recent / continue-watching item surfaced on the 浏览 home and empty-state UI.
#[derive(Clone, Debug, PartialEq)]
pub struct BrowseRecentItem {
    pub uri: MediaUri,
    pub title: Option<String>,
    pub display_name: String,
    pub progress_ratio: Option<f32>,
}

/// Returns up to `limit` recent / continue-watching items for the 浏览 home and empty-state UI.
/// Always returns an empty list when `privacy_mode` is enabled (without modifying `Store` on disk).
pub fn browse_home_recent_items(
    catalog: &CatalogController,
    privacy_mode: bool,
    limit: usize,
) -> Vec<BrowseRecentItem> {
    if privacy_mode || limit == 0 {
        return Vec::new();
    }
    let store = catalog.store();
    store
        .recent()
        .iter()
        .take(limit)
        .map(|uri| BrowseRecentItem {
            uri: uri.clone(),
            title: store.recent_title(uri).map(str::to_owned),
            display_name: store.recent_display_name(uri),
            progress_ratio: store.progress_ratio(uri),
        })
        .collect()
}

/// Whether a media source represents an independent user-managed location
/// (e.g. a WebDAV server) promoted directly into Browse Home 「位置」 rather
/// than folded under its plugin's group.
pub fn is_standalone_location_source(desc: &SourceDescriptor) -> bool {
    desc.configurable || desc.removable
}

/// An entry in Browse Home 「位置」 contributed by media-source plugins:
/// either an independent user-managed location (e.g. a WebDAV server) or
/// a plugin whose non-configurable sources fold into one location with tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseLocation<'a> {
    /// One standalone server/location promoted directly into 「位置」.
    Standalone {
        plugin_id: &'a str,
        plugin_name: &'a str,
        source: &'a SourceDescriptor,
    },
    /// One plugin's sources folded into a single 「位置」 entry.
    PluginGroup(PluginLocation<'a>),
}

impl<'a> BrowseLocation<'a> {
    pub fn plugin_id(&self) -> &'a str {
        match self {
            Self::Standalone { plugin_id, .. } => plugin_id,
            Self::PluginGroup(group) => group.plugin_id,
        }
    }
}

/// Organizes `(plugin_id, plugin_name, source)` triples into Browse Home 「位置」
/// entries, promoting configurable/removable sources (such as WebDAV servers) to
/// top-level entries while folding multi-tab plugin sources by `plugin_id`.
pub fn browse_locations<'a>(
    sources: &[(&'a str, &'a str, &'a SourceDescriptor)],
) -> Vec<BrowseLocation<'a>> {
    let mut out: Vec<BrowseLocation<'a>> = Vec::new();
    for &(pid, pname, desc) in sources {
        if is_standalone_location_source(desc) {
            out.push(BrowseLocation::Standalone {
                plugin_id: pid,
                plugin_name: pname,
                source: desc,
            });
        } else if let Some(BrowseLocation::PluginGroup(loc)) = out
            .iter_mut()
            .find(|entry| matches!(entry, BrowseLocation::PluginGroup(g) if g.plugin_id == pid))
        {
            loc.sources.push(desc);
        } else {
            out.push(BrowseLocation::PluginGroup(PluginLocation {
                plugin_id: pid,
                plugin_name: pname,
                icon: desc.icon.as_deref(),
                sources: vec![desc],
            }));
        }
    }
    out
}

/// Actionable inline recovery path for a failed plugin source browse request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceErrorRecovery {
    /// Credentials were rejected (401/403 / bad password/token): primary CTA opens
    /// Edit focused directly on the secret field.
    UpdateCredentials,
    /// Endpoint/path/protocol configuration issue (e.g. Digest auth, 404, quota):
    /// offers Edit Settings alongside Retry.
    EditSettings,
    /// Transient / network / timeout / consent failure: primary CTA retries.
    Retry,
}

/// Classifies a plugin source error message into its primary inline recovery action.
pub fn classify_source_error(message: &str, configurable: bool) -> SourceErrorRecovery {
    if !configurable {
        return SourceErrorRecovery::Retry;
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("digest") {
        return SourceErrorRecovery::EditSettings;
    }
    if message.contains("用户名或密码")
        || message.contains("认证失败")
        || message.contains("密码或令牌")
        || lower.contains("unauthorized")
        || lower.contains("auth failed")
        || lower.contains("401")
        || lower.contains("403")
    {
        return SourceErrorRecovery::UpdateCredentials;
    }
    if message.contains("从哪个文件夹开始")
        || message.contains("检查地址")
        || message.contains("地址要以")
        || message.contains("找不到这个目录")
        || message.contains("跳转到了别处")
    {
        return SourceErrorRecovery::EditSettings;
    }
    SourceErrorRecovery::Retry
}

/// One plugin's sources folded into a single 位置 entry on the browse home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLocation<'a> {
    pub plugin_id: &'a str,
    pub plugin_name: &'a str,
    /// Icon of the plugin's first source.
    pub icon: Option<&'a str>,
    /// Sources in manifest order.
    pub sources: Vec<&'a SourceDescriptor>,
}

/// Folds `(plugin_id, plugin_name, source)` triples into one location per plugin,
/// keeping plugin first-appearance order and each plugin's source order.
pub fn group_sources_by_plugin<'a>(
    sources: &[(&'a str, &'a str, &'a SourceDescriptor)],
) -> Vec<PluginLocation<'a>> {
    let mut out: Vec<PluginLocation<'a>> = Vec::new();
    for &(pid, pname, desc) in sources {
        if let Some(loc) = out.iter_mut().find(|l| l.plugin_id == pid) {
            loc.sources.push(desc);
        } else {
            out.push(PluginLocation {
                plugin_id: pid,
                plugin_name: pname,
                icon: desc.icon.as_deref(),
                sources: vec![desc],
            });
        }
    }
    out
}

/// A plugin command shown in the playlist page's action button row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionButton {
    pub command_id: String,
    pub label: String,
}

/// The current item's plugin commands that opted into the context menu, in manifest
/// order, labelled with the 「插件名：」 prefix removed from the title.
pub fn plugin_action_buttons(
    commands: &[(&str, &str, &CommandSpec)],
    plugin_id: &str,
) -> Vec<ActionButton> {
    commands
        .iter()
        .filter(|(pid, _, c)| *pid == plugin_id && c.context_menu)
        .map(|(_, pname, c)| ActionButton {
            command_id: c.id.clone(),
            label: strip_plugin_prefix(&c.title, pname).to_owned(),
        })
        .collect()
}

fn strip_plugin_prefix<'a>(title: &'a str, plugin_name: &str) -> &'a str {
    let Some(rest) = title.strip_prefix(plugin_name) else {
        return title;
    };
    let rest = rest.trim_start();
    let stripped = rest
        .strip_prefix('：')
        .or_else(|| rest.strip_prefix(':'))
        .map(str::trim_start);
    match stripped {
        Some(label) if !label.is_empty() => label,
        _ => title,
    }
}

/// Episode number of a sequence-style title: pure digits, 第 N 集 / 第 N 话 / 第 N 話, or PN.
pub fn episode_number(title: &str) -> Option<u32> {
    let t = title.trim();
    let digits = |s: &str| -> Option<u32> {
        let s = s.trim();
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    if let Some(n) = digits(t) {
        return Some(n);
    }
    if let Some(rest) = t.strip_prefix('P').or_else(|| t.strip_prefix('p')) {
        return digits(rest);
    }
    let rest = t.strip_prefix('第')?;
    let rest = rest
        .strip_suffix('集')
        .or_else(|| rest.strip_suffix('话'))
        .or_else(|| rest.strip_suffix('話'))?;
    digits(rest)
}

/// Whether a list renders as a number grid: more than 30 entries, all sequence-style.
pub fn wants_number_grid<'a>(titles: impl ExactSizeIterator<Item = &'a str>) -> bool {
    titles.len() > NUMBER_GRID_MIN_ENTRIES && {
        let mut titles = titles;
        titles.all(|t| episode_number(t).is_some())
    }
}

/// What clicking a playlist-page row opens.
#[derive(Clone, Debug, PartialEq)]
pub enum PlaylistTarget {
    /// An entry of the live plugin playlist.
    PluginEntry {
        plugin_id: String,
        entry: PlaylistEntry,
    },
    /// An item of the catalog list `Next` follows.
    Catalog(CatalogItem),
}

/// One row of the source list (接下来 / 已播放 / number grid cell).
#[derive(Clone, Debug, PartialEq)]
pub struct PlaylistRow {
    pub title: String,
    pub target: PlaylistTarget,
    /// Watch progress ratio (`0.0..=1.0`) from `Store` or plugin `SourceEntry::watched_ratio`.
    pub watched_ratio: Option<f32>,
    /// True when this item is considered watched (anchor precedes it, or real watch progress).
    pub watched: bool,
}

/// Everything the 播放列表 page shows, in display order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaylistPage {
    /// Source name for the header (plugin name or captured view title).
    pub source_title: Option<String>,
    /// Plugin owning the current item; its context-menu commands form the action row.
    pub action_plugin: Option<String>,
    /// Every item of the source list.
    pub source_rows: Vec<PlaylistRow>,
    /// Index in `source_rows` of the source item playback is on (or returns to after
    /// the queue that cut in).
    pub anchor: Option<usize>,
    /// Whether the current item is a queued item cutting in on the source.
    pub playing_queue_item: bool,
    /// 你排的队列: queue index and item, without the item now playing.
    pub queue: Vec<(usize, QueueItem)>,
    /// Queued items already played after cutting in (oldest first).
    pub played_queue: Vec<QueueItem>,
    /// Render `source_rows` as a number grid.
    pub number_grid: bool,
}

impl PlaylistPage {
    /// 「第 n / N」 of the source, 1-based.
    pub fn position(&self) -> Option<(usize, usize)> {
        self.anchor.map(|ix| (ix + 1, self.source_rows.len()))
    }

    /// 接下来 · 来自来源: source rows after the anchor (all of them with no anchor).
    pub fn upcoming(&self) -> &[PlaylistRow] {
        match self.anchor {
            Some(ix) => self.source_rows.get(ix + 1..).unwrap_or(&[]),
            None => &self.source_rows,
        }
    }

    /// Source rows before the anchor (shown under 已播放).
    pub fn played_source(&self) -> &[PlaylistRow] {
        match self.anchor {
            Some(ix) => &self.source_rows[..ix.min(self.source_rows.len())],
            None => &[],
        }
    }

    /// Builds the page for `current` (the media now playing or loading).
    pub fn build(
        catalog: &CatalogController,
        plugins: &PluginController,
        current: Option<&MediaUri>,
    ) -> Self {
        let queue_items = catalog.queue().items();
        let playing_queue_item = current.is_some_and(|u| catalog.queue().contains(u));
        let anchor_uri = if playing_queue_item {
            catalog.queue_return_anchor().or(current)
        } else {
            current
        };
        let queue = queue_items
            .iter()
            .enumerate()
            .filter(|(_, q)| current != Some(&q.uri))
            .map(|(ix, q)| (ix, q.clone()))
            .collect();
        let action_plugin = match current {
            Some(MediaUri::Plugin { plugin_id, .. }) => Some(plugin_id.clone()),
            _ => plugins
                .active_stream_meta()
                .and_then(|m| m.plugin_id.clone()),
        };

        let mut page = PlaylistPage {
            action_plugin,
            playing_queue_item,
            queue,
            played_queue: catalog.queue_played().to_vec(),
            ..Default::default()
        };
        if let Some((pid, ix)) = plugins.playlist_position(anchor_uri) {
            let pname = plugins
                .media_sources()
                .into_iter()
                .find(|(p, _, _)| *p == pid)
                .map(|(_, name, _)| name.to_owned())
                .or_else(|| {
                    plugins
                        .commands()
                        .into_iter()
                        .find(|(p, _, _)| *p == pid)
                        .map(|(_, name, _)| name.to_owned())
                });
            let anchor = Some(ix);
            let store = catalog.store();
            page.source_title = pname;
            page.source_rows = plugins
                .playlist()
                .iter()
                .enumerate()
                .map(|(row_ix, e)| {
                    let uri = MediaUri::Plugin {
                        plugin_id: pid.to_owned(),
                        source_id: e.source_id.clone(),
                        entry_id: e.entry_id.clone(),
                    };
                    let entry_watched = plugins
                        .source_entry_for_plugin(pid, &e.source_id, &e.entry_id)
                        .and_then(|se| se.watched_ratio);
                    let watched_ratio = effective_watched_ratio(store, &uri, entry_watched);
                    let watched = is_row_watched(row_ix, anchor, watched_ratio);
                    PlaylistRow {
                        title: e.title.clone(),
                        target: PlaylistTarget::PluginEntry {
                            plugin_id: pid.to_owned(),
                            entry: e.clone(),
                        },
                        watched_ratio,
                        watched,
                    }
                })
                .collect();
            page.anchor = anchor;
        } else if let Some((title, items, pos)) = catalog.play_source_view(anchor_uri)
            && (pos.is_some() || anchor_uri.is_none() || playing_queue_item)
        {
            let store = catalog.store();
            page.source_title = Some(title.to_owned());
            page.source_rows = items
                .iter()
                .enumerate()
                .map(|(row_ix, it)| {
                    let entry_watched = match &it.uri {
                        MediaUri::Plugin {
                            plugin_id,
                            source_id,
                            entry_id,
                        } => plugins
                            .source_entry_for_plugin(plugin_id, source_id, entry_id)
                            .and_then(|se| se.watched_ratio),
                        _ => None,
                    };
                    let watched_ratio = effective_watched_ratio(store, &it.uri, entry_watched);
                    let watched = is_row_watched(row_ix, pos, watched_ratio);
                    PlaylistRow {
                        title: it.name.clone(),
                        target: PlaylistTarget::Catalog(it.clone()),
                        watched_ratio,
                        watched,
                    }
                })
                .collect();
            page.anchor = pos;
        }
        page.number_grid = wants_number_grid(page.source_rows.iter().map(|r| r.title.as_str()));
        page
    }
}

#[cfg(test)]
mod tests {
    use iris_core::catalog::SidebarMode;

    use super::*;

    fn src(id: &str, name: &str, icon: Option<&str>) -> SourceDescriptor {
        SourceDescriptor {
            id: id.into(),
            name: name.into(),
            subtitle: None,
            icon: icon.map(Into::into),
            badge: None,
            supports_search: false,
            requires_auth: false,
            auth_command_id: None,
            configurable: false,
            removable: false,
        }
    }

    fn cmd(id: &str, title: &str, context_menu: bool) -> CommandSpec {
        CommandSpec {
            id: id.into(),
            title: title.into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu,
        }
    }

    #[test]
    fn tab_label_is_text_after_last_separator() {
        assert_eq!(source_tab_label("哔哩哔哩 · 收藏"), "收藏");
        assert_eq!(source_tab_label("B站 · 我的 · 稍后再看"), "稍后再看");
        assert_eq!(source_tab_label("红果短剧"), "红果短剧");
        assert_eq!(source_tab_label("a·b"), "a·b");
        assert_eq!(source_tab_label("尾巴 · "), "尾巴 · ");
    }

    #[test]
    fn sources_fold_into_one_location_per_plugin_in_order() {
        let a1 = src("fav", "哔哩哔哩 · 收藏", Some("bilibili"));
        let b1 = src("drama", "红果短剧", Some("film"));
        let a2 = src("later", "哔哩哔哩 · 稍后再看", Some("clock"));
        let list = [
            ("bili", "哔哩哔哩", &a1),
            ("hg", "红果", &b1),
            ("bili", "哔哩哔哩", &a2),
        ];
        let groups = group_sources_by_plugin(&list);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].plugin_id, "bili");
        assert_eq!(groups[0].plugin_name, "哔哩哔哩");
        assert_eq!(groups[0].icon, Some("bilibili"));
        assert_eq!(
            groups[0]
                .sources
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["fav", "later"]
        );
        assert_eq!(groups[1].plugin_id, "hg");
        assert_eq!(groups[1].sources.len(), 1);
    }

    #[test]
    fn browse_locations_promotes_standalone_sources_and_groups_tabbed_plugins() {
        let mut nas_a = src("home-nas", "家里的 NAS", Some("globe"));
        nas_a.configurable = true;
        nas_a.removable = true;
        let mut nas_b = src("work-dav", "公司 Nextcloud", Some("globe"));
        nas_b.configurable = true;
        nas_b.removable = true;
        let bili_fav = src("fav", "哔哩哔哩 · 收藏", Some("bilibili"));
        let bili_later = src("later", "哔哩哔哩 · 稍后再看", Some("clock"));

        let list = [
            ("iris.webdav", "WebDAV 远程存储", &nas_a),
            ("bili", "哔哩哔哩", &bili_fav),
            ("iris.webdav", "WebDAV 远程存储", &nas_b),
            ("bili", "哔哩哔哩", &bili_later),
        ];
        let locs = browse_locations(&list);
        assert_eq!(locs.len(), 3);
        assert!(matches!(
            locs[0],
            BrowseLocation::Standalone {
                plugin_id: "iris.webdav",
                source,
                ..
            } if source.id == "home-nas" && source.name == "家里的 NAS"
        ));
        assert!(matches!(
            &locs[1],
            BrowseLocation::PluginGroup(g) if g.plugin_id == "bili" && g.sources.len() == 2
        ));
        assert!(matches!(
            locs[2],
            BrowseLocation::Standalone {
                plugin_id: "iris.webdav",
                source,
                ..
            } if source.id == "work-dav"
        ));
    }

    #[test]
    fn classify_source_error_routes_auth_config_and_transient_failures() {
        assert_eq!(
            classify_source_error(
                "服务器说用户名或密码不对。如果最近在 NAS 上改过密码，这里也要更新。",
                true
            ),
            SourceErrorRecovery::UpdateCredentials
        );
        assert_eq!(
            classify_source_error(
                "服务器要求用 Digest 方式登录，Iris 现在只支持账号密码（Basic）和令牌（Bearer）。",
                true
            ),
            SourceErrorRecovery::EditSettings
        );
        assert_eq!(
            classify_source_error(
                "这个文件夹里的东西太多，一次读不完。把「从哪个文件夹开始」改到更深一层再试。",
                true
            ),
            SourceErrorRecovery::EditSettings
        );
        assert_eq!(
            classify_source_error(
                "服务器太久没有回应。确认 NAS 开着、和这台电脑在同一网络，再重试。",
                true
            ),
            SourceErrorRecovery::Retry
        );
        assert_eq!(
            classify_source_error("服务器说用户名或密码不对。", false),
            SourceErrorRecovery::Retry
        );
    }

    #[test]
    fn action_buttons_keep_manifest_order_and_strip_plugin_prefix() {
        let c1 = cmd("like", "哔哩哔哩：点赞", true);
        let c2 = cmd("hidden", "哔哩哔哩：设置", false);
        let c3 = cmd("coin", "哔哩哔哩: 投币", true);
        let c4 = cmd("plain", "一键三连", true);
        let other = cmd("x", "别的插件：动作", true);
        let commands = [
            ("bili", "哔哩哔哩", &c1),
            ("bili", "哔哩哔哩", &c2),
            ("other", "别的插件", &other),
            ("bili", "哔哩哔哩", &c3),
            ("bili", "哔哩哔哩", &c4),
        ];
        let buttons = plugin_action_buttons(&commands, "bili");
        assert_eq!(
            buttons
                .iter()
                .map(|b| (b.command_id.as_str(), b.label.as_str()))
                .collect::<Vec<_>>(),
            [("like", "点赞"), ("coin", "投币"), ("plain", "一键三连")]
        );
        assert!(plugin_action_buttons(&commands, "none").is_empty());
        // A bare plugin name is not stripped down to nothing.
        assert_eq!(strip_plugin_prefix("哔哩哔哩：", "哔哩哔哩"), "哔哩哔哩：");
    }

    #[test]
    fn episode_numbers_cover_digits_chapter_and_part_forms() {
        assert_eq!(episode_number("12"), Some(12));
        assert_eq!(episode_number(" 007 "), Some(7));
        assert_eq!(episode_number("第 3 集"), Some(3));
        assert_eq!(episode_number("第45话"), Some(45));
        assert_eq!(episode_number("P8"), Some(8));
        assert_eq!(episode_number("p10"), Some(10));
        assert_eq!(episode_number("第3集 重逢"), None);
        assert_eq!(episode_number("Pilot"), None);
        assert_eq!(episode_number(""), None);
        assert_eq!(episode_number("第集"), None);
    }

    #[test]
    fn number_grid_needs_more_than_thirty_sequence_titles() {
        let thirty: Vec<String> = (1..=30).map(|n| format!("第{n}集")).collect();
        assert!(!wants_number_grid(thirty.iter().map(String::as_str)));
        let thirty_one: Vec<String> = (1..=31).map(|n| format!("第{n}集")).collect();
        assert!(wants_number_grid(thirty_one.iter().map(String::as_str)));
        let mut mixed = thirty_one.clone();
        mixed[5] = "花絮".into();
        assert!(!wants_number_grid(mixed.iter().map(String::as_str)));
        let parts: Vec<String> = (1..=40).map(|n| format!("P{n}")).collect();
        assert!(wants_number_grid(parts.iter().map(String::as_str)));
    }

    fn row(title: &str) -> PlaylistRow {
        PlaylistRow {
            title: title.into(),
            target: PlaylistTarget::Catalog(CatalogItem::from_local_entry(
                &iris_core::library::Entry {
                    path: title.into(),
                    name: title.into(),
                    kind: iris_core::library::Kind::Video,
                    size: 0,
                    modified_secs: 0,
                },
            )),
            watched_ratio: None,
            watched: false,
        }
    }

    #[test]
    fn page_splits_source_rows_around_the_anchor() {
        let page = PlaylistPage {
            source_rows: vec![row("a"), row("b"), row("c"), row("d")],
            anchor: Some(1),
            ..Default::default()
        };
        assert_eq!(page.position(), Some((2, 4)));
        assert_eq!(
            page.upcoming()
                .iter()
                .map(|r| r.title.as_str())
                .collect::<Vec<_>>(),
            ["c", "d"]
        );
        assert_eq!(
            page.played_source()
                .iter()
                .map(|r| r.title.as_str())
                .collect::<Vec<_>>(),
            ["a"]
        );
        let idle = PlaylistPage {
            source_rows: vec![row("a"), row("b")],
            ..Default::default()
        };
        assert_eq!(idle.position(), None);
        assert_eq!(idle.upcoming().len(), 2);
        assert!(idle.played_source().is_empty());
    }

    #[test]
    fn browse_home_recent_items_hides_history_when_privacy_mode_is_enabled() {
        let dir =
            std::env::temp_dir().join(format!("iris-sidebar-pages-privacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("episode.mkv");
        std::fs::write(&clip, b"data").unwrap();
        let data_dir = dir.join("data");
        let loc_file = data_dir.join("locations.json");
        let mut catalog = CatalogController::with_stores(
            iris_core::bookmarks::LocationStore::load_from(&loc_file),
            iris_core::store::Store::load_from_dir(&data_dir),
            iris_core::catalog::SidebarMode::Browse,
            iris_core::library::SortBy::Name,
            iris_core::library::SortOrder::Asc,
            std::time::Instant::now(),
        );
        let uri = MediaUri::Local(clip.clone());
        catalog.record_media_opened(Some(uri.clone()), true, None, false);
        assert!(catalog.record_progress(
            Some(crate::plugins::PlayerProgress::Local {
                path: clip,
                pos: 45.0,
                dur: 100.0,
                eof: false,
            }),
            true,
            false,
            false,
        ));

        let visible = browse_home_recent_items(&catalog, false, 20);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].uri, uri);
        assert!(visible[0].progress_ratio.is_some());

        // Privacy mode returns an empty list without mutating underlying Store history.
        assert!(browse_home_recent_items(&catalog, true, 20).is_empty());
        assert_eq!(catalog.store().recent().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_sidebar_mode_uses_playlist_when_media_active_and_browse_when_idle() {
        assert_eq!(default_sidebar_mode(true), SidebarMode::Playlist);
        assert_eq!(default_sidebar_mode(false), SidebarMode::Browse);
    }

    #[test]
    fn episode_watched_dimming_uses_store_progress_plugin_ratio_and_anchor() {
        use std::time::Instant;

        use iris_core::bookmarks::LocationStore;
        use iris_core::catalog::LocalDirectory;
        use iris_core::library::{Entry, Kind, SortBy, SortOrder};
        use iris_core::store::Store;
        use iris_core::vault::CredentialVault;
        use iris_plugin_host::PluginHost;

        let dir =
            std::env::temp_dir().join(format!("iris-sidebar-pages-watched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data_dir = dir.join("app-data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let uris: Vec<MediaUri> = (1..=4)
            .map(|n| MediaUri::Local(dir.join(format!("ep{n}.mp4"))))
            .collect();
        let entries: Vec<Entry> = (1..=4)
            .map(|n| Entry {
                path: dir.join(format!("ep{n}.mp4")),
                name: format!("第{n}集"),
                kind: Kind::Video,
                size: 0,
                modified_secs: 0,
            })
            .collect();

        let mut store = Store::load_from_dir(&data_dir);
        // ep2 (current anchor) has progress, ep3 has mid-video progress, ep4 is completed near-end
        // (where `Store::progress_ratio` returns None, but `Store::watched_ratio` keeps real ratio).
        store.remember(&uris[1], 40.0, 600.0, false);
        store.remember(&uris[2], 180.0, 600.0, false);
        store.remember(&uris[3], 100.0, 600.0, false);
        store.remember(&uris[3], 595.0, 600.0, false);
        assert!(store.progress_ratio(&uris[3]).is_none());
        assert!(store.watched_ratio(&uris[3]).is_some_and(|r| r > 0.95));

        // Pure helper fallback to plugin entry ratio when Store has no record.
        assert_eq!(
            effective_watched_ratio(&store, &uris[0], Some(0.6)),
            Some(0.6)
        );
        assert_eq!(effective_watched_ratio(&store, &uris[0], Some(0.0)), None);
        assert_eq!(
            effective_watched_ratio(&store, &uris[0], Some(f32::NAN)),
            None
        );
        assert!(is_row_watched(0, Some(1), None));
        assert!(!is_row_watched(1, Some(1), Some(0.9)));
        assert!(is_row_watched(2, Some(1), Some(0.3)));
        assert!(!is_row_watched(2, Some(1), None));

        // End-to-end `PlaylistPage::build`: anchor is ep2 (index 1).
        let now = Instant::now();
        let host = PluginHost::open_in(&data_dir, CredentialVault::in_memory(), &[], false)
            .expect("open test PluginHost");
        let (plugins, _wake_rx) = PluginController::open_window(host, &[], "graphite", vec![], now);
        let mut catalog = CatalogController::with_stores(
            LocationStore::load_from(&data_dir.join("locations.json")),
            store,
            SidebarMode::Playlist,
            SortBy::Name,
            SortOrder::Asc,
            now,
        );
        catalog.set_local_directory(
            LocalDirectory {
                folder: Some(dir.clone()),
                entries,
                subfolders: Vec::new(),
            },
            &plugins,
            Some(&uris[1]),
            uris[1].as_local_path(),
        );
        let page = PlaylistPage::build(&catalog, &plugins, Some(&uris[1]));
        assert_eq!(page.anchor, Some(1));
        assert_eq!(page.source_rows.len(), 4);
        // ep1: before anchor -> dimmed even without Store record.
        assert!(page.source_rows[0].watched);
        assert_eq!(page.source_rows[0].watched_ratio, None);
        // ep2: active anchor -> NEVER dimmed as watched even with Store progress.
        assert!(!page.source_rows[1].watched);
        assert!(page.source_rows[1].watched_ratio.is_some());
        // ep3: after anchor, mid-video Store progress -> dimmed + ratio populated.
        assert!(page.source_rows[2].watched);
        assert!((page.source_rows[2].watched_ratio.unwrap() - 0.3).abs() < 0.01);
        // ep4: after anchor, near-end Store completion -> dimmed + high ratio populated.
        assert!(page.source_rows[3].watched);
        assert!(page.source_rows[3].watched_ratio.unwrap() > 0.95);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
