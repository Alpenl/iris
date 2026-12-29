//! Menus belong to the document, including in a detached window.
use super::*;
use crate::ui::kit::{form::toggle, text_buffer::markdown::FORMATS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::plugin_ui::panels) enum Menu {
    Notes,
    More,
    Appearance,
    Layout,
    Navigate,
    Formats,
    Image,
}

impl Menu {
    fn more(self) -> bool {
        matches!(
            self,
            Self::More | Self::Appearance | Self::Navigate | Self::Layout
        )
    }
}

impl WindowShell {
    pub(in crate::ui::plugin_ui::panels) fn set_note_menu(
        &mut self,
        id: Id,
        next: Option<Menu>,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.panels.docs.get_mut(&id) else {
            return;
        };
        if doc.orphan {
            return;
        }
        doc.menu = next;
        if next == Some(Menu::Notes) {
            self.load_history(id, cx);
        }
        self.drop_hidden_field();
        self.notify_ui(cx);
    }

    fn toggle_preview(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.panels.docs.get_mut(&id) else {
            return;
        };
        if d.caption_target.is_some()
            || d.info.markdown.is_none()
            || d.orphan
            || d.tab() != reading::Tab::Body
            || self.text_inputs.form_fields[&d.key].marked_range.is_some()
        {
            return;
        }
        d.menu = None;
        d.preview.show = !d.preview.show;
        if d.preview.show {
            if let Some(area) = self
                .text_inputs
                .form_fields
                .get_mut(&d.key)
                .and_then(|f| f.area.as_mut())
            {
                area.searching = false;
            }
            if self
                .text_inputs
                .active_form_key()
                .is_some_and(|k| d.owns_editor_field(k) || d.search_keys().iter().any(|s| s == k))
            {
                self.text_inputs.clear_active_form();
                self.focus.focus(w, cx);
            }
        } else {
            let key = d.key.clone();
            self.focus_form_field(key, None, false, w, cx);
        }
        self.notify_ui(cx);
    }
}

pub(super) fn header(
    mut row: gpui::Div,
    model: &Entity<WindowShell>,
    d: &Document,
    cx: &App,
) -> gpui::Div {
    let s = model.read(cx);
    let loc = s.ui_locale();
    let t = ThemeTokens::of(cx);
    let id = d.info.id;
    if d.info.local.is_some() {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            let detached = s
                .panels
                .deck
                .get(Mounted(id))
                .is_some_and(|p| p.mode == Placement::Detached);
            row = d.controls.header(row, detached);
        }
        if !s.page_lists_notes(id) {
            let expanded = d.menu == Some(Menu::Notes);
            let next = (!expanded).then_some(Menu::Notes);
            let label = loc.pick("切换笔记", "Switch notes");
            let page = s.panels.page.shows(Mounted(id)) == Some(true);
            row = row.child(
                note_control!(d, "switch", Button::ghost(("note-switch", id.0), t))
                    .h(t.control_h_sm)
                    .min_w_0()
                    .px(px(5.))
                    .selected(expanded)
                    .aria_label(label)
                    .aria_expanded(expanded)
                    .when(page, |v| {
                        v.flex_1().justify_start().gap(px(4.)).child(
                            ellipsis_text(s.panel_title(Mounted(id)).unwrap_or_default())
                                .min_w_0()
                                .text_color(t.text),
                        )
                    })
                    .tooltip(tip(label, None))
                    .child(if expanded { "▴" } else { "▾" })
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.set_note_menu(id, next, cx)
                    })),
            );
        }
        if !d.preview.show
            && d.revision(s) != 0
            && (s.playback_view().is_loaded()
                || d.tab() == reading::Tab::Transcript
                || !d.notebook.lines.is_empty())
        {
            for (tab, label) in [
                (reading::Tab::Body, loc.pick("正文", "Body")),
                (reading::Tab::Transcript, loc.pick("转写", "Transcript")),
            ] {
                row = row.child(
                    note_control!(
                        d,
                        format!("{tab:?}"),
                        tool(format!("note-{}-{tab:?}", id.0), label, tab == d.tab(), t)
                    )
                    .px(px(5.))
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.select_note_tab(id, tab, cx)
                    })),
                );
            }
        }
    }
    if d.info.markdown.is_none()
        || (d.revision(s) == 0
            && (s.panels.page.shows(Mounted(id)) != Some(true) || s.page_picture_shown().is_none()))
    {
        return row;
    }
    if d.preview.show {
        row = row
            .child(
                div()
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(loc.pick("预览", "Preview")),
            )
            .child(
                note_control!(
                    d,
                    "edit",
                    Button::text(
                        ("edit", id.0),
                        if matches!(d.info.content, Content::ReadOnly { .. }) {
                            loc.pick("返回原文", "Back to source")
                        } else {
                            loc.pick("返回编辑", "Edit")
                        },
                        ButtonVariant::Secondary,
                        ButtonSize::Xs,
                        t,
                    )
                )
                .on_click(model_listener(model, move |s, _, w, cx| {
                    s.toggle_preview(id, w, cx)
                })),
            );
    }
    let expanded = d.menu.is_some_and(Menu::more);
    let next = (!expanded).then_some(Menu::More);
    row.child(
        note_control!(
            d,
            "more",
            Button::compact_icon(("note-more", id.0), Icon::More, t)
        )
        .selected(expanded)
        .tooltip(tip(loc.pick("更多", "More"), None))
        .on_click(model_listener(model, move |s, _, _, cx| {
            s.set_note_menu(id, next, cx)
        })),
    )
}

pub(super) fn overlay(
    model: &Entity<WindowShell>,
    d: &Document,
    w: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let shell = model.read(cx);
    let id = d.info.id;
    let t = ThemeTokens::of(cx);
    let field = shell.text_inputs.form_fields.get(&d.key)?;
    let slash = (d.tab() == reading::Tab::Body
        && d.caption_target.is_none()
        && !d.searching(shell)
        && !d.preview.show
        && shell.text_inputs.active_form_key() == Some(&d.key))
    .then(|| field.slash_menu())
    .flatten();
    let menu = d.menu.or(slash.map(|_| Menu::Formats))?;
    let inner = match menu {
        Menu::Notes => reading::history_list(model, d, w, cx),
        Menu::Formats => formats(model, d, field, slash, cx),
        Menu::Image => selection::image_menu(model, d, field, cx)?,
        _ => more(model, d, menu, cx),
    };
    let bottom = matches!(menu, Menu::Formats | Menu::Image);
    let mut popup = vstack(0.)
        .id(("note-popup", id.0))
        .absolute()
        .when_else(bottom, |v| v.bottom_0(), |v| v.top_0())
        .when_else(
            matches!(menu, Menu::Formats | Menu::Notes),
            |v| v.left_0(),
            |v| v.right_0(),
        )
        .w(px(if menu == Menu::Notes { 300. } else { 246. }))
        .max_w_full()
        .max_h_full()
        .bg(t.panel)
        .border_1()
        .border_color(t.line_strong)
        .shadow_md()
        .text_color(t.text)
        .text_size(t.text_sm)
        .occlude()
        .when_else(
            menu == Menu::Notes,
            |v| v.h(px(344.)).overflow_hidden(),
            |v| v.overflow_y_scroll(),
        )
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(inner);
    if d.menu.is_some() {
        popup = popup.on_mouse_down_out(model_listener(model, move |s, _, _, cx| {
            if s.panels.docs.get(&id).is_some_and(|d| d.menu == Some(menu)) {
                s.set_note_menu(id, None, cx);
            }
        }));
    }
    Some(popup.into_any_element())
}

fn formats(
    model: &Entity<WindowShell>,
    d: &Document,
    input: &TextInputState,
    slash: Option<usize>,
    cx: &App,
) -> AnyElement {
    let t = ThemeTokens::of(cx);
    let loc = model.read(cx).ui_locale();
    let id = d.info.id;
    let version = input.area.as_ref().unwrap().version();
    let mut list = vstack(0.).w_full().flex_none().py(px(4.));
    for (i, (syntax, action, zh, en)) in FORMATS.into_iter().enumerate() {
        let range = input.selected_range.clone();
        list = list
            .when(matches!(i, 3 | 7), |v| {
                v.child(div().w_full().h(px(1.)).my(px(3.)).bg(t.line))
            })
            .child(
                note_control!(
                    d,
                    format!("format-{i}"),
                    Button::ghost(format!("md-{}-{i}", id.0), t)
                )
                .h(px(29.))
                .w_full()
                .justify_start()
                .selected(slash == Some(i))
                .child(
                    div()
                        .w(px(48.))
                        .text_center()
                        .text_color(t.text_dim)
                        .child(syntax),
                )
                .child(loc.pick(zh, en))
                .on_click(model_listener(model, move |s, _, w, cx| {
                    let Some(d) = s.panels.docs.get_mut(&id) else {
                        return;
                    };
                    let key = d.key.clone();
                    let Some(input) = s.text_inputs.form_fields.get_mut(&key) else {
                        return;
                    };
                    if d.orphan
                        || d.preview.show
                        || d.tab() != reading::Tab::Body
                        || input.marked_range.is_some()
                        || input.selected_range != range
                        || input.area.as_ref().is_none_or(|a| a.version() != version)
                    {
                        return;
                    }
                    d.menu = None;
                    input.format_markdown(action);
                    s.focus_form_field(key, None, false, w, cx);
                    w.notify_text_input_changed(&s.text_inputs.form_focus);
                    s.document_edited(cx);
                    s.notify_ui(cx);
                })),
            );
    }
    list.into_any_element()
}

fn more(model: &Entity<WindowShell>, d: &Document, menu: Menu, cx: &App) -> AnyElement {
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let t = ThemeTokens::of(cx);
    let id = d.info.id;
    let item = |key: &str, label: &'static str| {
        note_control!(
            d,
            key,
            tool(format!("note-{}-{key}", id.0), label, false, t)
        )
        .w_full()
        .justify_start()
        .px(px(14.))
        .h(px(30.))
    };
    let section = |target: Menu, label: &'static str| {
        let open = menu == target;
        item(&format!("{target:?}"), label)
            .child(div().flex_1())
            .child(if open { "⌄" } else { "›" })
            .on_click(model_listener(model, move |s, _, _, cx| {
                s.set_note_menu(id, Some(if open { Menu::More } else { target }), cx);
            }))
    };
    let mut list = vstack(1.).flex_none().w_full().p(px(4.));
    let editing = d.revision(shell) != 0
        && d.caption_target.is_none()
        && d.tab() == reading::Tab::Body
        && !d.preview.show
        && matches!(d.info.content, Content::Editor { .. });
    if editing {
        list = list.child(
            item("find", loc.pick("查找与替换", "Find and replace"))
                .child(div().flex_1())
                .child(
                    div()
                        .text_color(t.text_dim)
                        .child(if crate::platform::IS_MACOS {
                            "⌘F"
                        } else {
                            "Ctrl+F"
                        }),
                )
                .on_click(model_listener(model, move |s, _, w, cx| {
                    if let Some(d) = s.panels.docs.get_mut(&id) {
                        d.menu = None;
                        let key = d.key.clone();
                        s.open_note_find(&key, w, cx);
                    }
                })),
        );
    }
    if d.revision(shell) != 0
        && d.tab() == reading::Tab::Body
        && !d.preview.show
        && d.caption_target.is_none()
    {
        list = list.child(
            item("preview", loc.pick("预览", "Preview"))
                .on_click(model_listener(model, move |s, _, w, cx| {
                    s.toggle_preview(id, w, cx)
                })),
        );
    }
    if let Some(mount) = d
        .mount()
        .filter(|&m| primary(shell, m).is_some_and(|p| p.info.id == id))
    {
        if shell.panels.page.shows(Mounted(mount)) == Some(true) {
            if let Some(showing) = shell.page_picture_shown() {
                let label = if showing {
                    loc.pick("收起画面", "Hide picture")
                } else {
                    loc.pick("显示画面", "Show picture")
                };
                list = list.child(item("picture", label).on_click(model_listener(
                    model,
                    move |s, _, _, cx| {
                        s.set_note_menu(id, None, cx);
                        s.toggle_page_picture(cx)
                    },
                )));
            }
        } else if shell
            .panels
            .deck
            .get(Mounted(mount))
            .is_some_and(|p| p.mode != Placement::Detached)
        {
            list = list.child(
                item("expand", loc.pick("展开成大界面", "Expand to page")).on_click(
                    model_listener(model, move |s, _, _, cx| {
                        s.set_note_menu(id, None, cx);
                        s.expand_panel(mount, cx)
                    }),
                ),
            );
        }
    }
    if let Some(mount) = d.mount()
        && shell.panels.page.shows(Mounted(mount)) != Some(true)
        && primary(shell, mount).is_some_and(|doc| doc.info.id == id)
        && let Some(layout) = shell.panels.deck.get(Mounted(mount))
    {
        // Keep one title and one More button even in a narrow, tabbed panel.
        let visible = shell.visible_deck();
        if let Some(active) = visible
            .get(Mounted(mount))
            .filter(|p| p.mode == Placement::Docked)
        {
            let mut siblings = visible
                .entries
                .iter()
                .filter(|(key, p)| {
                    *key != Mounted(mount) && p.edge == active.edge && p.mode == Placement::Docked
                })
                .map(|(key, _)| *key)
                .collect::<Vec<_>>();
            siblings.sort_by_key(|key| key.tab_order());
            for sibling in siblings {
                if let Some(title) = shell.panel_title(sibling) {
                    list = list.child(
                        crate::ui::sidebar::menu::item(sibling.element("switch-panel"), title, t)
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                s.set_note_menu(id, None, cx);
                                s.activate_panel(sibling, cx)
                            })),
                    );
                }
            }
        }
        list = list.child(section(Menu::Layout, loc.pick("面板布局", "Panel layout")));
        if menu == Menu::Layout {
            list = list.child(
                placement_options(model, Mounted(mount), layout, cx)
                    .id(("document-layout", id.0))
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.set_note_menu(id, None, cx)
                    })),
            );
        }
    }
    if shell
        .note_access(id, iris_api::v2::Capability::ControlPlayback)
        .is_some()
    {
        list = list.child(section(
            Menu::Navigate,
            loc.pick("逐帧与逐句", "Frames and subtitles"),
        ));
        if menu == Menu::Navigate {
            for (key, label, frame, forward) in [
                ("back", loc.pick("上一帧", "Previous frame"), true, false),
                ("forward", loc.pick("下一帧", "Next frame"), true, true),
                (
                    "prev",
                    loc.pick("上一句字幕", "Previous subtitle"),
                    false,
                    false,
                ),
                ("next", loc.pick("下一句字幕", "Next subtitle"), false, true),
            ] {
                list = list.child(item(key, label).pl(px(24.)).on_click(model_listener(
                    model,
                    move |s, _, _, cx| {
                        if s.note_access(id, iris_api::v2::Capability::ControlPlayback)
                            .is_none()
                        {
                            return;
                        }
                        if frame {
                            s.frame_step(forward, cx);
                        } else {
                            s.seek_subtitle_cue(forward, cx);
                        }
                    },
                )));
            }
        }
    }
    if editing {
        list = list.child(section(Menu::Appearance, loc.pick("外观", "Appearance")));
        if menu == Menu::Appearance {
            list = list.child(appearance(model, d, cx));
        }
    }
    list.into_any_element()
}

fn appearance(model: &Entity<WindowShell>, d: &Document, cx: &App) -> AnyElement {
    #[derive(Clone, Copy, Debug)]
    enum Mode {
        Focus,
        Dim,
        Center,
        Source,
    }
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let t = ThemeTokens::of(cx);
    let id = d.info.id;
    let a = shell.text_inputs.form_fields[&d.key].area.as_ref().unwrap();
    let zoom = |by: i8, label| {
        note_control!(
            d,
            if by > 0 { "zoom-in" } else { "zoom-out" },
            tool(format!("zoom-{}-{by}", id.0), label, false, t)
        )
        .disabled(!(-2..=6).contains(&(a.zoom + by)))
        .on_click(model_listener(model, move |s, _, _, cx| {
            if let Some(d) = s.panels.docs.get(&id)
                && let Some(a) = s
                    .text_inputs
                    .form_fields
                    .get_mut(&d.key)
                    .and_then(|f| f.area.as_mut())
            {
                a.zoom = (a.zoom + by).clamp(-2, 6);
                a.scroll.reveal.set(true);
                s.notify_ui(cx);
            }
        }))
    };
    let size = (f32::from(t.text_md) + f32::from(a.zoom) * 2.).max(10.);
    let mut rows = vstack(6.).p(px(10.)).w_full().child(
        hstack(6.)
            .w_full()
            .child(div().flex_1().child(loc.pick("字号", "Font size")))
            .child(zoom(-1, "−"))
            .child(format!("{size:.0}"))
            .child(zoom(1, "+")),
    );
    for (label, mode, on) in [
        (loc.pick("只看正文", "Body only"), Mode::Focus, d.focus_mode),
        (
            loc.pick("淡化其他段落", "Dim other paragraphs"),
            Mode::Dim,
            a.paragraph_focus,
        ),
        (
            loc.pick("光标保持居中", "Center cursor"),
            Mode::Center,
            a.typewriter,
        ),
        (
            loc.pick("显示源码", "Show source"),
            Mode::Source,
            a.source_mode,
        ),
    ] {
        rows = rows.child(
            hstack(4.)
                .w_full()
                .child(div().flex_1().child(label))
                .child(note_control!(
                    d,
                    format!("{mode:?}"),
                    toggle(
                        format!("view-{}-{mode:?}", id.0),
                        on,
                        t,
                        None,
                        model_listener(model, move |s, &next, _, cx| {
                            let Some(doc) = s.panels.docs.get_mut(&id) else {
                                return;
                            };
                            let Some(input) = s.text_inputs.form_fields.get_mut(&doc.key) else {
                                return;
                            };
                            if input.marked_range.is_some() {
                                return;
                            }
                            let Some(a) = input.area.as_mut() else { return };
                            match mode {
                                Mode::Source => {
                                    a.clear_frame_selection();
                                    a.source_mode = next;
                                }
                                Mode::Focus => doc.focus_mode = next,
                                Mode::Dim => a.paragraph_focus = next,
                                Mode::Center => a.typewriter = next,
                            }
                            a.scroll.reveal.set(true);
                            s.notify_ui(cx);
                        }),
                    )
                )),
        );
    }
    rows.into_any_element()
}
