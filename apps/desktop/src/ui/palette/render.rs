use super::{
    Desktop, Item, Page, Palette, Row,
    catalog::{Candidate, Held, section},
};
use crate::ui::{
    controls::command_button,
    kit::{self, Appearance, BannerTone, ControlState, Glyph, IconSize},
};
use gpui::{
    AnyElement, Context, Div, FontWeight, MouseButton, Pixels, Role, SharedString, Stateful,
    Window, div, prelude::*, px, relative,
};
use iris_app::shortcuts::Command;

fn palette_row_id(item: Item, index: usize) -> SharedString {
    match item {
        Item::Run(cmd) => format!("palette-{}", cmd.id()).into(),
        Item::Page(Page::Editor(_, cmd)) => format!("binding-{}", cmd.id()).into(),
        Item::Scheme(scheme) => format!("scheme-{}", scheme.id()).into(),
        Item::Page(Page::Gesture(_, gesture)) => format!("gesture-{}", gesture.id()).into(),
        Item::AssignGesture(Some(action)) => format!("gesture-assign-{}", action.id()).into(),
        Item::AssignGesture(None) => "gesture-clear".into(),
        Item::Feedback => "palette-feedback".into(),
        Item::LocalRecording(_) => "palette-local-recording".into(),
        Item::Playback(edit) => edit.id().into(),
        Item::FolderSkip(edit) => edit.id().into(),
        Item::Reference(mode) if mode.preview() => "palette-silent-preview".into(),
        Item::Reference(_) => "palette-reference".into(),
        Item::Resume(choice) => format!("resume-choice-{}", choice.position().as_nanos()).into(),
        Item::TimeMarkers => "palette-time-markers".into(),
        Item::Notes => "palette-notes".into(),
        Item::PhotoMarks => "palette-photo-marks".into(),
        Item::Plugins => "palette-plugins".into(),
        Item::Sources => "palette-sources".into(),
        Item::Feed => "palette-feed".into(),
        Item::Page(Page::Appearance) => "palette-appearance".into(),
        Item::Page(Page::Decode) => "palette-video-decode".into(),
        Item::Page(Page::Color) => "palette-video-color".into(),
        Item::Adjust(change) => format!("appearance-{}", change.id()).into(),
        Item::Page(Page::Repairs) => "palette-repairs".into(),
        Item::Repair(index) => format!("repair-{index}").into(),
        Item::Maintenance(topic) => topic.id().into(),
        Item::Page(Page::Maintenance) => "palette-maintenance".into(),
        Item::Page(Page::Guide) => "palette-guide".into(),
        Item::Page(Page::Account) => "palette-account".into(),
        #[cfg(feature = "devtools")]
        Item::Page(Page::AccountTrial) => "palette-account-trial".into(),
        #[cfg(feature = "devtools")]
        Item::Trial(choice) => choice.id().into(),
        _ => format!("palette-row-{index}").into(),
    }
}

/// Rows of the palette are taller than a list row, since each stands alone.
pub(super) fn row_height(t: kit::ThemeTokens) -> Pixels {
    px((f32::from(t.row_h) + 8.).round())
}

/// What a row shows at its end: the shortcut of a command, or a value.
fn row_value(page: Page, row: &Candidate, hint: &SharedString, a: Appearance) -> Option<Div> {
    let t = a.tokens();
    if matches!(row.item, Item::Run(_) | Item::Page(Page::Editor(..))) {
        // A command names one key. Its editor lists them all, along with
        // those that no longer reach it.
        let editing = matches!(page, Page::Keys(_));
        let shown = if editing { usize::MAX } else { 1 };
        let keys = &row.shortcuts.keys;
        let keys = keys[..keys.len().min(shown)].join("  ");
        let held = row
            .shortcuts
            .held
            .as_ref()
            .filter(|(held, _)| editing || *held != Held::Navigation);
        return (!keys.is_empty() || held.is_some()).then(|| {
            kit::hstack(10.)
                .flex_none()
                .whitespace_nowrap()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .when(!keys.is_empty(), |v| {
                    v.child(div().font_family(a.mono()).child(keys))
                })
                .children(held.map(|(held, text)| {
                    div()
                        .when(*held == Held::Conflict, |v| v.text_color(t.danger))
                        .child(text.clone())
                }))
        });
    }
    let swatch = (row.item == Item::Adjust(kit::Change::Theme)).then(|| {
        let info = a.theme_info();
        kit::theme_swatch(info.window, info.accent, false, t)
    });
    (!hint.is_empty()).then(|| {
        kit::hstack(8.)
            .flex_shrink_1()
            .min_w_0()
            .children(swatch)
            .child(
                kit::ellipsis_text(hint.clone())
                    .text_size(t.text_sm)
                    .text_color(t.text_dim),
            )
    })
}

impl Desktop {
    /// The leading title bar menu on Windows and Linux.
    pub(in crate::ui) fn menu_button(&self, cx: &Context<Self>) -> Stateful<Div> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let open = self.palette.is_some() && !self.palette_shows_settings();
        let label = a.label("命令面板", "Commands");
        let keys = self
            .keymap
            .keys(Command::OpenPalette, self.shortcut_content());
        let button = command_button(
            "open-palette",
            label,
            &self.menu_focus,
            cx,
            |view, window, cx| view.begin_palette(false, window, cx),
        )
        .when(!keys.is_empty(), |v| v.aria_description(keys.join("、")));
        kit::style_title_button(button, Glyph::Menu, open, t).tooltip(kit::tooltip_view(
            t,
            label,
            keys.into_iter().next().map(Into::into),
        ))
    }

    pub(in crate::ui) fn palette_shows_settings(&self) -> bool {
        self.palette
            .as_ref()
            .is_some_and(|palette| palette.page != Page::Commands)
    }

    fn palette_row(
        &self,
        page: Page,
        row: &Row,
        index: usize,
        selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let result = &row.result;
        if let Item::Color(choice) = result.item {
            return self.color_row(choice, &row.focus, selected, cx);
        }
        let a = self.appearance;
        let t = a.tokens();
        let (id, name, mut hint, state) = match result.item {
            Item::Decode(choice) => {
                let spec = self.decode_row(choice);
                (spec.id, spec.name, spec.hint, spec.state)
            }
            _ => (
                palette_row_id(result.item, index),
                SharedString::from(result.name.clone()),
                SharedString::from(result.hint.clone()),
                ControlState::default(),
            ),
        };
        let enabled = state.enabled();
        if !enabled {
            hint = state.reason().unwrap_or_default().into();
        }
        let origin = row.focus.clone();
        let button = if enabled {
            command_button(id, name.clone(), &row.focus, cx, move |view, window, cx| {
                view.activate_row(&origin, window, cx)
            })
            .cursor_pointer()
            .when(!selected, |v| v.hover(move |s| s.bg(t.hover)))
            .active(move |s| s.bg(t.selected))
        } else {
            let busy = state.busy.is_some();
            div()
                .id(&row.focus)
                .accessibility_id(id)
                .role(Role::Button)
                .aria_label(name.clone())
                .a11y_synthetic_children(move |tree| {
                    tree.parent_node().set_disabled();
                    if busy {
                        tree.parent_node().set_busy();
                    }
                })
        };

        // The choice in effect. The row under the keyboard is marked apart.
        let chosen = state.selected == Some(true)
            || match (page, result.item) {
                (_, Item::Scheme(scheme)) => scheme == self.keymap.scheme(),
                (Page::Gesture(scope, gesture), Item::AssignGesture(action)) => {
                    self.keymap.gesture(scope, gesture) == action
                }
                _ => false,
            };
        let value = if enabled && !chosen {
            row_value(page, result, &hint, a)
        } else {
            None
        };

        // Only real switches publish a toggle value. A highlighted command
        // remains an invocable button on Windows, independent of its focus.
        button
            .when_some(state.selected, |v, on| v.aria_toggled(on.into()))
            .when(!hint.is_empty(), |v| v.aria_description(hint.clone()))
            .relative()
            .w_full()
            .flex_none()
            .min_w_0()
            .min_h(row_height(t))
            .px(px(16.))
            .py(px(5.))
            .flex()
            .items_center()
            .gap(px(12.))
            .text_size(t.text_md)
            .text_color(if enabled { t.text } else { t.text_dim })
            .when(selected, |v| v.bg(t.selected))
            .when(!enabled, |v| v.opacity(0.55).cursor_default())
            .child(
                kit::vstack(2.)
                    .flex_1()
                    .min_w(relative(0.45))
                    .child(kit::ellipsis_text(name).w_full())
                    .when(!enabled && !hint.is_empty(), |v| {
                        v.child(
                            kit::ellipsis_text(hint)
                                .w_full()
                                .text_size(t.text_xs)
                                .text_color(t.text_dim),
                        )
                    }),
            )
            .children(value)
            .when(chosen, |v| {
                v.child(kit::icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
            })
            .when(matches!(result.item, Item::Page(_)), |v| {
                v.child(kit::menu_arrow(false, t))
            })
            .when(selected, |v| v.child(kit::active_accent_bar(t)))
            .into_any_element()
    }

    fn page_tip(&self, panel: &Palette, cx: &Context<Self>) -> Option<String> {
        let a = self.appearance;
        let text = match panel.page {
            Page::Repairs => a.label(
                "选择一项核对后再应用。未执行任何插件。返回即释放资料锁。",
                "Review one change before applying. No plugin has run. Go back to release the profile lock.",
            ),
            Page::Maintenance => self.maintenance_tip(cx),
            Page::Guide => a.label(
                "拖入文件或文件夹。播放时可用时间跳转代替拖动。Tab 遍历控件，F6 切换区域，Esc 返回。反馈可在本机预览和导出。",
                "Drop a file or folder. Use Jump to seek by time. Tab moves focus, F6 switches regions and Esc goes back. Feedback stays local.",
            ),
            Page::Settings if self.playback_choices(cx).is_some() => a.label(
                "短跳步长和同时播放会保存到资料，供普通窗口共用。外观和快捷键只影响本窗口。",
                "Regular windows share saved seek and simultaneous playback settings. Appearance and shortcuts stay in this window.",
            ),
            Page::Settings => a.label(
                "更改只影响本窗口。播放时可查看速度、音频、视频解码与色彩设置。",
                "This window only. Playback adds speed, audio, video decoding and color settings.",
            ),
            Page::Account => {
                return Some(crate::ui::account::notice(
                    self.mode,
                    a.english(),
                    &self.diagnostics,
                ));
            }
            #[cfg(feature = "devtools")]
            Page::AccountTrial => {
                let trial = panel.nav.trial.as_ref()?;
                let profile = self.profile.as_ref()?;
                return (self
                    .palette_menu(cx)
                    .permits(Item::Page(Page::AccountTrial))
                    && trial.owns(profile.profile_id(), profile.session_id()))
                .then(|| trial.summary(a.english(), std::time::Instant::now()));
            }
            Page::Decode => return Some(self.decode_tip()),
            Page::Color => a.label(
                "仅对当前视频轨道生效。点按滑轨或用左右键微调，按住 Shift 每次调整 10。",
                "This video track only. Click the track or use Left and Right. Hold Shift for steps of 10.",
            ),
            Page::Appearance => a.label(
                "选择一项即可切换。更改只影响当前窗口。",
                "Select a row to cycle its value in this window.",
            ),
            Page::Schemes => a.label(
                "完整导入会替换本窗口的全部键位和手势。普通资料会保存手势，键位请另行导出。",
                "Import replaces this window’s shortcuts and gestures. Regular profiles save gestures. Export to keep key assignments.",
            ),
            Page::Keys(_) => a.label(
                "导入和导出仅限此类别。普通资料会保存手势，键位请另行导出。",
                "Import and export apply to this category. Regular profiles save gestures. Export to keep key assignments.",
            ),
            Page::Gesture(_, _) => a.label(
                "手势用于媒体画面。单击和双击可同时设置，双击时只执行双击动作。",
                "Media gestures can include both single and double clicks. A double click runs only the double-click action.",
            ),
            Page::Editor(scope, command) => {
                let keys = self.keymap.keys(command, scope);
                let hint = if keys.is_empty() {
                    a.label("该项尚未分配可用的快捷键。", "No shortcut is assigned. ")
                        .to_owned()
                } else if a.english() {
                    format!("Assigned to {}. ", keys.join(", "))
                } else {
                    format!("当前快捷键为 {}。", keys.join("、"))
                };
                return Some(
                    hint + a.label(
                        "Tab 和 F6 保留给焦点导航。",
                        "Tab and F6 are reserved for navigation.",
                    ),
                );
            }
            Page::Commands => return None,
        };
        Some(text.to_owned())
    }

    /// One row holds the search, the title and the way out.
    fn palette_header(&self, panel: &Palette, cx: &Context<Self>) -> Div {
        let a = self.appearance;
        let t = a.tokens();
        // Nested pages lead back from the title. The first page closes.
        let closing = panel.nav.history.is_empty();
        let origin = panel.back.clone();
        let back = command_button(
            "palette-back",
            if closing {
                a.label("关闭", "Close")
            } else {
                a.label("返回", "Back")
            },
            &panel.back,
            cx,
            move |view, window, cx| view.back_palette(&origin, window, cx),
        );
        let (before, after) = if closing {
            let close = kit::style_icon_button(back, Glyph::Close, false, false, false, t);
            (None, Some(close))
        } else {
            (Some(kit::style_back_button(back, t)), None)
        };
        let field = |placeholder| {
            let field = panel.field.read(cx);
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .when(field.draft.text.is_empty(), |v| {
                    v.child(
                        div()
                            .absolute()
                            .left(px(3.))
                            .top_0()
                            .bottom_0()
                            .flex()
                            .items_center()
                            .whitespace_nowrap()
                            .text_color(t.text_dim)
                            .child(placeholder),
                    )
                })
                .child(panel.field.clone())
        };
        let header = div()
            .w_full()
            .flex_none()
            .py(px(10.))
            .pl(px(if closing { 16. } else { 8. }))
            .pr(px(if closing { 8. } else { 16. }))
            .flex()
            .items_center()
            .gap(t.sp_2)
            .border_b_1()
            .border_color(t.line)
            .children(before);
        if panel.page == Page::Commands {
            header
                .child(kit::icons::muted(Glyph::Search, IconSize::Md, t))
                .child(field(
                    a.label("搜索命令和设置", "Search commands and settings"),
                ))
        } else {
            header
                .child(
                    kit::ellipsis_text(panel.page.title(a))
                        .flex_1()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_lg),
                )
                .child(
                    kit::hstack(6.)
                        .flex_none()
                        .w(px((200. * t.ui_scale).round()))
                        .max_w(relative(0.45))
                        .h(t.control_h_md)
                        .px(px(8.))
                        .rounded(t.r_sm)
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line_strong)
                        .child(kit::icons::muted(Glyph::Search, IconSize::Sm, t))
                        .child(field(a.label("搜索", "Search"))),
                )
        }
        .children(after)
    }

    fn palette_content(&self, panel: &Palette, window: &Window, cx: &Context<Self>) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let search = panel.field.read(cx).focus.is_focused(window);
        let short = f32::from(window.viewport_size().height) < 360.;
        let first = self.first_row(panel);
        let status = panel
            .status
            .or((!panel.invalid && panel.rows.is_empty())
                .then_some(a.label("没有找到", "No results")))
            .or_else(|| self.video_status(panel));
        let status_tone = if panel.status.is_some() {
            BannerTone::Accent
        } else {
            BannerTone::Info
        };
        // Headings only guide browsing. A search has its own order.
        let browsing = panel.query.trim().is_empty();
        let mut above = None;
        let rows: Vec<_> = panel
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let heading = browsing
                    .then(|| section(panel.page, row.result.item, a))
                    .flatten()
                    .filter(|heading| above.replace(*heading) != Some(*heading));
                let selected = (search && Some(i) == first) || row.focus.is_focused(window);
                // The scroll handle counts these wrappers, one for each row.
                div()
                    .w_full()
                    .flex_none()
                    .when_some(heading, |v, heading| {
                        v.child(
                            kit::section_label(heading, t)
                                .px(px(16.))
                                .pt(px(if i == 0 { 6. } else { 14. }))
                                .pb(px(4.)),
                        )
                    })
                    .child(self.palette_row(panel.page, row, i, selected, cx))
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .flex_shrink_1()
            .min_h_0()
            .child(self.palette_header(panel, cx))
            .when_some(self.page_tip(panel, cx), |v, tip| {
                v.child(
                    div()
                        .id("palette-tip")
                        .role(Role::Label)
                        .aria_value(tip.clone())
                        .flex_none()
                        .px(px(16.))
                        .pt(px(10.))
                        .pb(px(2.))
                        .text_size(t.text_sm)
                        .line_height(relative(1.5))
                        .text_color(t.text_dim)
                        .when(short, |v| v.truncate())
                        .child(tip),
                )
            })
            .when_some(status, |v, text| {
                v.child(
                    div()
                        .flex_none()
                        .px(px(16.))
                        .pt(px(10.))
                        .pb(px(2.))
                        .child(kit::status_banner("palette-status", text, status_tone, t)),
                )
            })
            .child(
                div()
                    .id("palette-results")
                    .w_full()
                    .flex_shrink_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&panel.scroll)
                    .py(px(6.))
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .into_any_element()
    }

    pub(in crate::ui) fn palette_overlay(
        &self,
        panel: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let viewport = window.viewport_size();
        let a = self.appearance;
        // Confirmation stays on the host theme even if a workspace
        // temporarily overrides the main window's colors.
        let t = a.tokens();
        let scale = t.ui_scale.max(1.0);
        let avail_w = f32::from(viewport.width);
        let avail_h = f32::from(viewport.height);
        let avail_w = if avail_w.is_finite() {
            avail_w.max(0.)
        } else {
            0.
        };
        let avail_h = if avail_h.is_finite() {
            avail_h.max(0.)
        } else {
            0.
        };
        let margin = 12.;
        let top = (avail_h * 0.08).clamp(margin, 56.);
        let wide = if panel.prompt.is_some() { 480. } else { 560. };
        let width = (avail_w - 2. * margin).clamp(1., (wide * scale).round());
        let height = (avail_h - top - margin).clamp(1., (520. * scale).round());
        let origin = panel.back.clone();
        let (title, content) = match &panel.prompt {
            Some(prompt) => (prompt.title.to_owned(), self.prompt_content(prompt, cx)),
            None => (panel.page.title(a), self.palette_content(panel, window, cx)),
        };
        div()
            .id("palette-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(top))
            .pb(px(margin))
            .px(px(margin))
            .occlude()
            .bg(t.scrim)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| view.back_palette(&origin, window, cx)),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id(("palette", panel.field.entity_id()))
                    .role(Role::Dialog)
                    .aria_label(title)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .w(px(width))
                    .max_w(relative(1.))
                    .max_h(px(height))
                    .flex()
                    .flex_col()
                    .rounded(t.r_lg)
                    .overflow_hidden()
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.line_strong)
                    .shadow(t.elevation_shadow())
                    .font_family(a.font())
                    .text_size(t.text_md)
                    .text_color(t.text)
                    .child(content),
            )
    }
}
