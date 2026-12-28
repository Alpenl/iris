//! Page actions are shared by docked, floating and detached Files panels.
use super::menu::{self, Menu, item};
use crate::ui::kit::modal::{ModalCallback, ModalShellSpec, modal_shell};
use crate::ui::{
    WindowShell,
    kit::{Button, ellipsis_text, hstack, stable_element_id, text_label, tip, vstack},
    state::{BrowsePage, BuiltinDialog},
    views::model_listener,
};
use crate::{assets::Icon, theme::ThemeTokens};
use gpui::{AnyElement, IntoElement, WindowId};
use gpui::{App, Context, Div, Entity, ParentElement, Styled, Window, prelude::FluentBuilder, px};
use iris_app::{DirParent, DirRow};
use iris_core::library::{SortBy, SortOrder};
use std::rc::Rc;

pub(in crate::ui) fn files_controls(model: &Entity<WindowShell>, cx: &App) -> Option<Div> {
    let m = model.read(cx);
    if m.effective_browse_page() != BrowsePage::Location {
        return None;
    }
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let sort = menu::popup(
        model,
        Menu::Sort,
        Button::compact_icon("sb-sort", Icon::Sort, t)
            .tooltip(tip(loc.pick("排序与视图", "Sort and View"), None)),
        cx,
        || sort_menu(model, cx),
    );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let sort = crate::ui::controls::anchor_wrap(m.chrome.probes.photo_sort.clone(), sort);
    Some(
        hstack(2.)
            .flex_none()
            .child(
                Button::compact_icon("sb-search", Icon::Search, t)
                    .selected(m.text_inputs.search_open)
                    .tooltip(tip(loc.pick("搜索", "Search"), m.key_hint("toggle_search")))
                    .on_click(model_listener(model, |s, _, w, cx| s.toggle_search(w, cx))),
            )
            .child(sort),
    )
}

fn sort_menu(model: &Entity<WindowShell>, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let cat = m.catalog();
    let current = cat.active_sort();
    let generation = cat.dir_generation();
    let mut choices = vstack(0.);
    if cat.visible_source().is_some() {
        let (by, order) = current.unwrap_or((SortBy::Name, SortOrder::Asc));
        let mut rows = vec![
            (loc.pick("默认顺序", "Default"), None),
            (loc.pick("名称", "Name"), Some((SortBy::Name, order))),
            (
                loc.pick("修改时间", "Modified"),
                Some((SortBy::Modified, order)),
            ),
            (loc.pick("大小", "Size"), Some((SortBy::Size, order))),
        ];
        if cat.supports_capture_sort() {
            rows.push((
                loc.pick("拍摄时间", "Date Taken"),
                Some((SortBy::DateTaken, order)),
            ));
        }
        let split = rows.len();
        rows.extend([
            (loc.pick("升序", "Ascending"), Some((by, SortOrder::Asc))),
            (loc.pick("降序", "Descending"), Some((by, SortOrder::Desc))),
        ]);
        for (i, (label, value)) in rows.into_iter().enumerate() {
            let selected = value == current;
            choices = choices.child(
                item(
                    stable_element_id("sb-sort-item", (generation, label)),
                    label,
                    t,
                )
                .when(i == split, |b| b.border_t_1().border_color(t.line))
                .when(selected, |b| b.child(text_label("✓", t.text_sm, t.accent)))
                .on_click(model_listener(model, move |s, _, _, cx| {
                    if generation != s.catalog().dir_generation()
                        || s.catalog().visible_source().is_none()
                    {
                        return;
                    }
                    let (_, wb) = s.app.select_catalog_sort(value);
                    s.sync_favorite_scan_handle();
                    s.ensure_filmstrip_thumbnails(cx);
                    s.restore_directory_focus();
                    s.apply_workbench_changes(wb, None, cx);
                    s.notify_ui(cx);
                })),
            );
        }
    }
    for (large, label) in [
        (false, loc.pick("列表", "List")),
        (true, loc.pick("大封面", "Large Covers")),
    ] {
        choices = choices.child(
            item(("sb-density", usize::from(large)), label, t)
                .when(!large, |b| b.border_t_1().border_color(t.line))
                .when(
                    m.settings().sidebar_row_density.is_comfortable() == large,
                    |b| b.child(text_label("✓", t.text_sm, t.accent)),
                )
                .on_click(model_listener(model, move |s, _, w, cx| {
                    if s.settings().sidebar_row_density.is_comfortable() != large {
                        let (_, wb) = s.app.workbench_mut().toggle_sidebar_row_density();
                        s.apply_workbench_changes(wb, Some(w), cx);
                    }
                })),
        );
    }
    choices
}

pub(super) fn location_bar(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let cat = m.catalog();
    let generation = cat.dir_generation();
    let exclusive = m.app.exclusive_sidebar_plugin().is_some();
    let mut bar = hstack(4.);
    if let Some(DirRow::Up(parent)) = cat.row_at(0) {
        let parent = parent.clone();
        bar = bar.child(
            Button::compact_icon(stable_element_id("sb-up", generation), Icon::ArrowUp, t)
                .tooltip(tip(loc.pick("上一级", "Parent Folder"), Some("⌫".into())))
                .on_click(model_listener(model, move |s, _, _, cx| {
                    if s.catalog().dir_generation() == generation
                        && s.catalog().row_at(0) == Some(DirRow::Up(&parent))
                    {
                        s.open_directory_parent(&parent, cx);
                    }
                })),
        );
    } else if !exclusive {
        bar = bar.child(super::home_crumb(model, loc, t));
    }
    let title = cat.sidebar_header_title();
    let trigger = Button::ghost("sb-folder-switcher", t)
        .w_full()
        .justify_start()
        .gap(px(5.))
        .aria_label(title.clone())
        .child(
            ellipsis_text(title)
                .min_w_0()
                .text_size(t.text_sm)
                .text_color(t.text),
        )
        .child(text_label("▾", t.text_xs, t.text_dim));
    bar.child(
        menu::popup(model, Menu::Location, trigger, cx, || {
            let mut choices = vstack(0.);
            if !exclusive {
                choices = choices.child(item("sb-home", loc.pick("首页", "Home"), t).on_click(
                    model_listener(model, |s, _, _, cx| {
                        s.show_browse_page(BrowsePage::Home, cx)
                    }),
                ));
            }
            let mut parents = Vec::new();
            if let Some(path) = cat.visible_directory_path() {
                for path in path
                    .ancestors()
                    .skip(1)
                    .filter(|p| !p.as_os_str().is_empty())
                {
                    let name = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .into_owned();
                    parents.push((name, DirParent::Local(path.to_owned())));
                }
                parents.reverse();
            } else if let Some(ps) = cat.visible_plugin_source() {
                let target = |folder_id| DirParent::Plugin {
                    plugin_id: ps.plugin_id.clone(),
                    source_id: ps.source_id.clone(),
                    folder_id,
                };
                if ps.folder_id.is_some() && !ps.breadcrumbs.iter().any(|c| c.folder_id.is_none()) {
                    parents.push((ps.source_name.clone(), target(None)));
                }
                for crumb in &ps.breadcrumbs {
                    if crumb.folder_id != ps.folder_id && !crumb.label.is_empty() {
                        parents.push((crumb.label.clone(), target(crumb.folder_id.clone())));
                    }
                }
            }
            for (index, (label, parent)) in parents.into_iter().enumerate() {
                choices = choices.child(
                    item(
                        stable_element_id("sb-ancestor", (generation, index)),
                        label,
                        t,
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        if s.catalog().dir_generation() == generation {
                            s.open_directory_parent(&parent, cx);
                        }
                    })),
                );
            }
            choices = choices.child(
                hstack(6.)
                    .px(px(9.))
                    .h(t.control_h_md)
                    .child(
                        ellipsis_text(cat.sidebar_header_title())
                            .flex_1()
                            .text_size(t.text_sm)
                            .text_color(t.accent),
                    )
                    .child(text_label("✓", t.text_sm, t.accent)),
            );
            if !exclusive {
                let pinned = cat.current_location_bookmark();
                if cat.visible_directory_path().is_some() || cat.visible_plugin_source().is_some() {
                    let bookmark = pinned.cloned();
                    let label = if pinned.is_some() {
                        loc.pick("移除书签", "Remove Bookmark")
                    } else {
                        loc.pick("固定为书签", "Add Bookmark")
                    };
                    choices = choices.child(
                        item(
                            stable_element_id("sb-pin", (generation, &bookmark)),
                            label,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |s, _, _, cx| {
                                if s.catalog().dir_generation() == generation {
                                    s.toggle_current_location_bookmark(bookmark.as_ref(), cx);
                                }
                            },
                        )),
                    );
                }
                for bookmark in cat.bookmarks().iter().filter(|b| Some(*b) != pinned) {
                    let bm = bookmark.clone();
                    choices = choices.child(
                        item(stable_element_id("sb-bookmark", &bm), bm.name.clone(), t).on_click(
                            model_listener(model, move |s, _, _, cx| {
                                if s.catalog().bookmarks().contains(&bm) {
                                    s.open_bookmark(&bm, cx);
                                }
                            }),
                        ),
                    );
                }
            }
            choices
        })
        .flex_1()
        .min_w_0(),
    )
}

pub(in crate::ui) struct FileConfirmation {
    pub(super) owner: WindowId,
    epoch: u64,
    title: String,
    detail: &'static str,
    action: &'static str,
    submit: ModalCallback<WindowShell>,
}

pub(in crate::ui) fn confirm(
    s: &mut WindowShell,
    w: &mut Window,
    cx: &mut Context<WindowShell>,
    title: String,
    detail: &'static str,
    action: &'static str,
    run: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
) {
    s.panels.menu = None;
    s.panels.files_confirm = Some(Rc::new(FileConfirmation {
        owner: w.window_handle().window_id(),
        epoch: s.app.privacy_epoch(),
        title,
        detail,
        action,
        submit: Rc::new(run),
    }));
    s.focus.focus(w, cx);
    s.notify_ui(cx);
}

pub(in crate::ui) fn files_confirmation(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let request = m
        .panels
        .files_confirm
        .as_ref()
        .filter(|r| r.owner == window.window_handle().window_id())?;
    let t = ThemeTokens::of(cx);
    let size = window.viewport_size();
    let respond = |accept| -> ModalCallback<WindowShell> {
        let request = request.clone();
        Rc::new(move |s, w, cx| {
            if w.window_handle().window_id() != request.owner
                || !s
                    .panels
                    .files_confirm
                    .as_ref()
                    .is_some_and(|r| Rc::ptr_eq(&request, r))
            {
                return;
            }
            s.panels.files_confirm = None;
            if accept && request.epoch == s.app.privacy_epoch() {
                (request.submit)(s, w, cx);
            }
            s.notify_ui(cx);
        })
    };
    let spec = ModalShellSpec::dialog(
        "files-confirm",
        request.title.clone(),
        px(0.),
        (f32::from(size.width) - 20.).clamp(160., 400.),
        (f32::from(size.height) - 20.).max(120.),
        m.ui_locale().pick("取消", "Cancel"),
        request.action,
        gpui::div()
            .w_full()
            .text_size(t.text_sm)
            .text_color(t.text)
            .child(request.detail)
            .into_any_element(),
        respond(false),
        respond(true),
    )
    .with_submit_danger(true)
    .with_session_key(Rc::as_ptr(request));
    Some(modal_shell(model, spec, t, cx))
}

fn prune_missing(s: &mut WindowShell, _: &mut Window, cx: &mut Context<WindowShell>) {
    use crate::ui::{strings::settings, window_manager::WindowManager};
    let result = s.app.prune_missing_local_records();
    if !matches!(result, Ok(0)) {
        let wid = s.window_id;
        cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
    }
    s.notify_ui(cx);
    let loc = s.ui_locale();
    match result {
        Ok(n) => s.show_toast(settings::pruned_missing_toast(loc, n), cx),
        Err(_) => s.show_error_toast(settings::prune_missing_failed(loc), cx),
    }
}

pub(in crate::ui) fn files_options(model: &Entity<WindowShell>, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let page = m.effective_browse_page();
    let mut options = vstack(0.);
    if !matches!(page, BrowsePage::Home | BrowsePage::Location) {
        return options;
    }
    if m.app.exclusive_sidebar_plugin().is_none() {
        options = options
            .child(
                item("sb-open-file", loc.pick("打开文件…", "Open File…"), t)
                    .on_click(model_listener(model, |s, _, w, cx| s.open_file(w, cx))),
            )
            .child(
                item("sb-open-folder", loc.pick("打开文件夹…", "Open Folder…"), t)
                    .on_click(model_listener(model, |s, _, w, cx| s.open_folder(w, cx))),
            );
    }
    if page == BrowsePage::Home {
        options = options.child(
            item("sb-rescan", loc.pick("重新扫描插件", "Rescan Plugins"), t)
                .on_click(model_listener(model, |s, _, _, cx| s.reload_plugins(cx))),
        );
        if !m.settings().privacy_mode {
            let prune = item(
                "sb-prune",
                loc.pick("清理失效记录…", "Remove Missing Items…"),
                t,
            )
            .text_color(t.danger)
            .on_click(model_listener(model, move |s, _, w, cx| {
                let warning = loc.pick(
                    "未连接的硬盘或网络盘上的文件也可能被视为失效。此操作无法撤销。",
                    "Files on disconnected drives may count as missing. This cannot be undone.",
                );
                confirm(
                    s,
                    w,
                    cx,
                    loc.pick("清理失效记录？", "Remove missing items?").into(),
                    warning,
                    loc.pick("清理", "Remove"),
                    prune_missing,
                );
            }));
            let clear = item(
                "sb-clear-recent",
                loc.pick("清空最近记录…", "Clear Recent Items…"),
                t,
            )
            .text_color(t.danger)
            .on_click(model_listener(model, move |s, _, w, cx| {
                let warning = loc.pick(
                    "同时清空系统最近打开记录。保留收藏和播放进度。",
                    "Also clears system recent documents. Favorites and progress are kept.",
                );
                confirm(
                    s,
                    w,
                    cx,
                    loc.pick("清空最近记录？", "Clear recent items?").into(),
                    warning,
                    loc.pick("清空", "Clear"),
                    |s, _, cx| s.clear_recent_and_os_history(cx),
                );
            }));
            options = options.child(prune).child(clear);
        }
        return options;
    }
    let cat = m.catalog();
    let generation = cat.dir_generation();
    if m.app.exclusive_sidebar_plugin().is_none() {
        options = options.child(
            item("sb-url", loc.pick("打开网址…", "Open URL…"), t)
                .on_click(model_listener(model, |s, _, w, cx| {
                    s.open_builtin_dialog(BuiltinDialog::OpenUrl, w, cx)
                })),
        );
    }
    if cat.visible_directory_path().is_some() || cat.visible_plugin_source().is_some() {
        options = options.child(item("sb-refresh", loc.pick("刷新", "Refresh"), t).on_click(
            model_listener(model, |s, _, w, cx| {
                s.dispatch_action_id("refresh_directory", w, cx);
            }),
        ));
    }
    if cat.playable_count() > 0 {
        options = options.child(
            item("sb-append", loc.pick("全部加入队列", "Add All to Queue"), t).on_click(
                model_listener(model, move |s, _, w, cx| {
                    if s.catalog().dir_generation() != generation {
                        return;
                    }
                    let n = s.app.extend_queue_from_catalog();
                    s.broadcast_queue_changed_now(Some(w), cx);
                    s.notify_ui(cx);
                    s.show_queue_update(
                        format!("{} · {n}", loc.pick("已加入队列", "Added to Queue")),
                        cx,
                    );
                }),
            ),
        );
    }
    if let Some(path) = cat.visible_directory_path() {
        let path = path.to_owned();
        options = options.child(
            item(
                "sb-reveal",
                crate::platform::reveal_in_file_manager_label(loc),
                t,
            )
            .on_click(model_listener(model, move |_, _, _, cx| {
                cx.reveal_path(&path)
            })),
        );
    }
    if let Some(ps) = cat.visible_plugin_source() {
        let sources = m.plugins().browsable_media_sources();
        let source = sources
            .iter()
            .find(|s| s.plugin_id == ps.plugin_id && s.id == ps.source_id);
        if source.is_some_and(|s| s.configurable) {
            let (pid, sid, name) = (
                ps.plugin_id.clone(),
                ps.source_id.clone(),
                ps.source_name.clone(),
            );
            options = options.child(
                item("sb-source-edit", loc.pick("编辑来源…", "Edit Source…"), t).on_click(
                    model_listener(model, move |s, _, w, cx| {
                        s.open_inline_source_edit(&pid, &sid, &name, None, w, cx)
                    }),
                ),
            );
        }
        if m.plugins()
            .window()
            .sidebar_panels()
            .iter()
            .any(|(p, _)| *p == ps.plugin_id)
        {
            let pid = ps.plugin_id.clone();
            options = options.child(
                item(
                    "sb-source-settings",
                    loc.pick("插件设置", "Plugin Settings"),
                    t,
                )
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.show_browse_page(BrowsePage::PluginPanel(pid.clone()), cx)
                })),
            );
        }
        if source.is_some_and(|s| s.removable) {
            let (pid, sid) = (ps.plugin_id.clone(), ps.source_id.clone());
            options = options.child(
                item(
                    stable_element_id("sb-remove-source", (&pid, &sid, generation)),
                    loc.pick("移除来源…", "Remove Source…"),
                    t,
                )
                .text_color(t.danger)
                .on_click(model_listener(model, move |s, _, w, cx| {
                    if s.catalog().dir_generation() == generation {
                        s.manage_plugin_source(
                            &pid,
                            &sid,
                            iris_api::SourceManageAction::Remove,
                            w,
                            cx,
                        );
                    }
                })),
            );
        }
    }
    options
}
