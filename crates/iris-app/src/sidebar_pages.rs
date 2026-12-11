//! Data rules for the two sidebar pages, 播放列表 (playlist) and 浏览 (browse).
//!
//! The GPUI layer renders these; everything that decides *what* shows lives here so it
//! can be tested without a window.

use iris_api::CommandSpec;
use iris_api::v2::source::{PlaylistEntry, SourceDescriptor};
use iris_core::catalog::{CatalogItem, QueueItem};
use iris_core::media_uri::MediaUri;

use crate::catalog::CatalogController;
use crate::plugins::PluginController;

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
            page.source_title = pname;
            page.source_rows = plugins
                .playlist()
                .iter()
                .map(|e| PlaylistRow {
                    title: e.title.clone(),
                    target: PlaylistTarget::PluginEntry {
                        plugin_id: pid.to_owned(),
                        entry: e.clone(),
                    },
                })
                .collect();
            page.anchor = Some(ix);
        } else if let Some((title, items, pos)) = catalog.play_source_view(anchor_uri)
            && (pos.is_some() || anchor_uri.is_none() || playing_queue_item)
        {
            page.source_title = Some(title.to_owned());
            page.source_rows = items
                .iter()
                .map(|it| PlaylistRow {
                    title: it.name.clone(),
                    target: PlaylistTarget::Catalog(it.clone()),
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
}
