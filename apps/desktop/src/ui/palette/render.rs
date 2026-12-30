use super::{Desktop, Item, Page, Palette, Row, catalog::scheme_name};
use crate::ui::{
    controls::command_button,
    kit::{
        self, Appearance, BadgeTone, BannerTone, ButtonSize, ButtonStyle, ButtonVariant,
        ControlState, Glyph, IconSize,
    },
};
use gpui::{
    AnyElement, Context, FontWeight, MouseButton, Role, SharedString, Window, div, prelude::*, px,
    relative, rgba,
};
use iris_app::shortcuts::{Command, Group};

fn split_shortcut_hint(hint: &str) -> (Vec<String>, Option<String>) {
    let mut keys = Vec::new();
    let mut notes = Vec::new();
    for part in hint.split(" · ").map(str::trim).filter(|s| !s.is_empty()) {
        if is_shortcut_note(part) {
            notes.push(part);
        } else {
            keys.push(part.to_owned());
        }
    }
    let note = (!notes.is_empty()).then(|| notes.join(" · "));
    (keys, note)
}

fn is_shortcut_note(part: &str) -> bool {
    part.contains("用于导航")
        || part.contains("now navigates")
        || part.contains("待确认")
        || part.contains("pending")
        || part.contains("冲突")
        || part.contains("conflict")
}

fn category_badge(item: Item, a: Appearance) -> &'static str {
    match item {
        Item::Run(cmd) => match cmd.group() {
            Group::Playback => a.label("播放", "Playback"),
            Group::AudioSub => a.label("音字幕", "Audio & Subs"),
            Group::View => a.label("画面", "View"),
            Group::Photo => a.label("照片", "Photo"),
            Group::Files => a.label("文件", "Files"),
            Group::Window => a.label("窗口", "Window"),
        },
        Item::Speed => a.label("播放", "Playback"),
        Item::Audio => a.label("音频", "Audio"),
        Item::Page(Page::Decode | Page::Color) | Item::Decode(_) | Item::Color(_) => {
            a.label("视频", "Video")
        }
        Item::Page(Page::Appearance) | Item::Adjust(_) => a.label("外观", "Appearance"),
        Item::Page(Page::Schemes | Page::Keys(_) | Page::Gesture(..) | Page::Editor(..))
        | Item::Scheme(_)
        | Item::AssignGesture(_)
        | Item::Record { .. }
        | Item::Reset
        | Item::Disable
        | Item::Import(_)
        | Item::Export(_) => a.label("快捷键", "Shortcuts"),
        Item::Page(Page::Settings | Page::Commands) | Item::Playback(_) => {
            a.label("设置", "Settings")
        }
        Item::Page(Page::Account) => a.label("账号", "Account"),
        #[cfg(feature = "devtools")]
        Item::Page(Page::AccountTrial) | Item::Trial(_) => a.label("演练", "Exercise"),
        Item::Page(Page::Guide) | Item::Feedback => a.label("帮助", "Help"),
        Item::Page(Page::Maintenance) | Item::Maintenance(_) => a.label("资料", "Profile"),
        Item::Page(Page::Repairs) | Item::Repair(_) => a.label("安全", "Safety"),
        // Keep short ("诊断", never "本机诊断") so Account page UIA notice regex matches once.
        Item::LocalRecording(_) => a.label("诊断", "Diagnostics"),
        Item::FolderSkip(_) => a.label("片头尾", "Skip"),
        Item::Reference(_) => a.label("参考窗", "Reference"),
        Item::Notes => a.label("笔记", "Notes"),
        Item::TimeMarkers => a.label("标记", "Marker"),
        Item::Resume(_) => a.label("续播", "Resume"),
        Item::PhotoMarks => a.label("照片", "Photo"),
        Item::Plugins => a.label("插件", "Plugins"),
        Item::Sources => a.label("网络", "Network"),
        Item::Feed => a.label("信息流", "Feed"),
    }
}

fn show_category_badges(page: Page) -> bool {
    matches!(
        page,
        Page::Commands | Page::Settings | Page::Guide | Page::Account
    )
}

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

fn chevron(selected: bool, a: Appearance, t: kit::ThemeTokens) -> impl IntoElement {
    div()
        .flex_none()
        .font_family(a.mono())
        .text_size(t.text_md)
        .text_color(if selected { t.accent } else { t.text_dim })
        .child("›")
}

impl Desktop {
    pub(in crate::ui) fn palette_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let open = self.palette.is_some();
        let label = a.label("命令面板", "Commands");
        let keys = self
            .keymap
            .keys(Command::OpenPalette, self.shortcut_content());
        let icon_color = if open { t.accent } else { t.text_dim };
        command_button(
            "open-palette",
            label,
            &self.palette_focus,
            cx,
            |view, window, cx| view.begin_palette(false, window, cx),
        )
        .when(!keys.is_empty(), |v| v.aria_description(keys.join("、")))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .h(t.icon_hit)
        .min_w(t.icon_hit)
        .px(px(6.))
        .rounded(t.r_sm)
        .border_1()
        .border_color(if open { t.line_strong } else { rgba(0) })
        .when(open, |v| v.bg(t.selected))
        .group(kit::GHOST_GROUP)
        .cursor_pointer()
        .text_size(t.text_sm)
        .text_color(if open { t.text } else { t.text_muted })
        .hover(move |v| v.bg(t.hover).text_color(t.text))
        .active(move |v| v.bg(t.selected).text_color(t.text))
        .focus_visible(move |v| v.border_color(t.accent).bg(t.hover).text_color(t.text))
        .child(if open {
            kit::icons::render(Glyph::Command, IconSize::Sm, icon_color, t)
        } else {
            kit::icon_on_ghost(Glyph::Command, IconSize::Sm, icon_color, t)
        })
        .child(label)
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
            .focus_visible(move |s| s.border_color(t.accent))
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

        let show_aria_hint = !hint.is_empty() && hint.as_ref() != "›";
        let toggled_on = state.selected == Some(true);
        let subtitle: Option<SharedString> = if !enabled && !hint.is_empty() {
            Some(hint.clone())
        } else {
            match result.item {
                Item::Reference(_) | Item::Page(Page::Account) if !hint.is_empty() => {
                    Some(hint.clone())
                }
                Item::Maintenance(_) if hint.chars().count() > 14 => Some(hint.clone()),
                _ => None,
            }
        };

        let mut trailing = div().flex_none().flex().items_center().gap(px(6.));
        if show_category_badges(page) {
            trailing = trailing.child(
                kit::badge_pill(category_badge(result.item, a), selected, t)
                    .when(selected, |d| d.bg(t.surface)),
            );
        }
        match result.item {
            Item::Run(_) => {
                let (keys, note) = split_shortcut_hint(&hint);
                if !keys.is_empty() || note.is_some() {
                    trailing = trailing.child(crate::ui::shortcuts::keycap_pills(
                        &keys,
                        note.as_deref(),
                        t,
                    ));
                }
            }
            Item::Page(Page::Editor(..)) => {
                let (keys, note) = split_shortcut_hint(&hint);
                if !keys.is_empty() || note.is_some() {
                    trailing = trailing.child(crate::ui::shortcuts::keycap_pills(
                        &keys,
                        note.as_deref(),
                        t,
                    ));
                }
                trailing = trailing.child(chevron(selected, a, t));
            }
            Item::Page(Page::Gesture(scope, gesture)) => {
                let assigned = self.keymap.gesture(scope, gesture).is_some();
                trailing = trailing
                    .child(crate::ui::shortcuts::gesture_badge(
                        &hint, assigned, false, t,
                    ))
                    .child(chevron(selected, a, t));
            }
            Item::AssignGesture(action) => {
                let current = matches!(
                    page,
                    Page::Gesture(scope, gesture) if self.keymap.gesture(scope, gesture) == action
                );
                if current && !hint.is_empty() {
                    trailing =
                        trailing.child(crate::ui::shortcuts::gesture_badge(&hint, true, true, t));
                }
            }
            Item::Scheme(scheme) => {
                if scheme == self.keymap.scheme() && !hint.is_empty() {
                    trailing = trailing
                        .child(
                            kit::badge_pill(hint.clone(), true, t)
                                .when(selected, |d| d.bg(t.surface)),
                        )
                        .child(kit::icons::render(Glyph::Check, IconSize::Sm, t.accent, t));
                }
            }
            Item::Decode(_) => {
                if toggled_on && !hint.is_empty() {
                    trailing = trailing
                        .child(
                            kit::badge_pill(hint.clone(), true, t)
                                .when(selected, |d| d.bg(t.surface)),
                        )
                        .child(kit::icons::render(Glyph::Check, IconSize::Sm, t.accent, t));
                }
            }
            Item::Adjust(_) => {
                if !hint.is_empty() {
                    trailing = trailing.child(
                        kit::badge(
                            hint.clone(),
                            if selected {
                                BadgeTone::Accent
                            } else {
                                BadgeTone::Neutral
                            },
                            t,
                        )
                        .when(selected, |d| d.bg(t.surface)),
                    );
                }
            }
            Item::Page(Page::Schemes) => {
                if !hint.is_empty() {
                    trailing = trailing.child(
                        kit::badge(hint.clone(), BadgeTone::Neutral, t)
                            .when(selected, |d| d.bg(t.surface)),
                    );
                }
                trailing = trailing.child(chevron(selected, a, t));
            }
            Item::Page(_) => {
                trailing = trailing.child(chevron(selected, a, t));
            }
            _ => {
                if subtitle.is_none() && !hint.is_empty() && hint.as_ref() != "›" {
                    trailing = trailing.child(
                        div()
                            .max_w(px(180.))
                            .truncate()
                            .text_size(t.text_xs)
                            .text_color(if selected { t.text_muted } else { t.text_dim })
                            .child(hint.clone()),
                    );
                }
            }
        }

        let leading_swatch = (result.item == Item::Adjust(kit::Change::Theme)).then(|| {
            let info = a.theme_info();
            kit::theme_swatch(info.window, info.accent, selected, t)
        });
        let row_min_h = px((f32::from(t.row_h) + 6.).round());

        // Only real switches publish a toggle value. A highlighted command
        // remains an invocable button on Windows, independent of its focus.
        button
            .when_some(state.selected, |v, on| {
                v.aria_toggled(on.into())
                    .when(on && !selected, |v| v.bg(t.selected))
            })
            .when(show_aria_hint, |v| v.aria_description(hint.clone()))
            .relative()
            .w_full()
            .flex_none()
            .min_w_0()
            .min_h(row_min_h)
            .px(px(10.))
            .py(px(6.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .rounded(t.r_sm)
            .border_1()
            .border_color(if selected { t.accent } else { rgba(0) })
            .when(selected, |v| v.bg(t.selected))
            .when(!enabled, |v| v.opacity(0.55).cursor_default())
            .text_color(if enabled { t.text } else { t.text_dim })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(t.sp_2)
                    .when_some(leading_swatch, |d, swatch| d.child(swatch))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                kit::ellipsis_text(name)
                                    .w_full()
                                    .text_size(t.text_md)
                                    .text_color(if enabled { t.text } else { t.text_dim }),
                            )
                            .when_some(subtitle, |d, sub| {
                                d.child(
                                    kit::ellipsis_text(sub)
                                        .w_full()
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim),
                                )
                            }),
                    ),
            )
            .child(trailing)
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
            Page::Account => return None,
            #[cfg(feature = "devtools")]
            Page::AccountTrial => return None,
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

    fn page_tip_section(
        &self,
        panel: &Palette,
        short: bool,
        a: Appearance,
        t: kit::ThemeTokens,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        match panel.page {
            Page::Account => Some(
                div()
                    .flex_none()
                    .px(px(10.))
                    .pt(px(8.))
                    .pb(px(2.))
                    .child(crate::ui::account::notice_card(
                        self.mode,
                        a,
                        &self.diagnostics,
                        short,
                    ))
                    .into_any_element(),
            ),
            #[cfg(feature = "devtools")]
            Page::AccountTrial => {
                let trial = panel.nav.trial.as_ref()?;
                let profile = self.profile.as_ref()?;
                (self
                    .palette_menu(cx)
                    .permits(Item::Page(Page::AccountTrial))
                    && trial.owns(profile.profile_id(), profile.session_id()))
                .then(|| {
                    div()
                        .flex_none()
                        .px(px(10.))
                        .pt(px(8.))
                        .pb(px(2.))
                        .child(crate::ui::account::trial::summary_card(
                            trial,
                            a,
                            std::time::Instant::now(),
                            short,
                        ))
                        .into_any_element()
                })
            }
            _ => self.page_tip(panel, cx).map(|tip| {
                div()
                    .flex_none()
                    .px(px(10.))
                    .pt(px(8.))
                    .pb(px(2.))
                    .child(
                        div()
                            .w_full()
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(t.r_sm)
                            .bg(t.bg)
                            .border_1()
                            .border_color(t.line)
                            .child(
                                div()
                                    .id("palette-tip")
                                    .role(Role::Label)
                                    .aria_value(tip.clone())
                                    .text_size(t.text_xs)
                                    .line_height(relative(1.45))
                                    .text_color(t.text_muted)
                                    .when(short, |v| v.truncate())
                                    .child(tip),
                            ),
                    )
                    .into_any_element()
            }),
        }
    }

    fn palette_content(&self, panel: &Palette, window: &Window, cx: &Context<Self>) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let closing = panel.nav.history.is_empty();
        let back_label = if closing {
            a.label("关闭", "Close")
        } else {
            a.label("返回", "Back")
        };
        let origin = panel.back.clone();
        let back = kit::style_button(
            command_button(
                "palette-back",
                back_label,
                &panel.back,
                cx,
                move |view, window, cx| view.back_palette(&origin, window, cx),
            ),
            ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Xs),
            t,
        )
        .border_color(t.line)
        .when(closing, |b| {
            b.child(kit::icon_on_ghost(
                Glyph::Close,
                IconSize::Sm,
                t.text_dim,
                t,
            ))
        })
        .child(back_label);

        let search = panel.field.read(cx).focus.is_focused(window);
        let short = f32::from(window.viewport_size().height) < 360.;
        let first = self.first_row(panel);
        let status = panel
            .status
            .or((!panel.invalid && panel.rows.is_empty())
                .then_some(a.label("没有匹配的命令", "No matching commands")))
            .or_else(|| self.video_status(panel));
        let status_tone = if panel.status.is_some() {
            BannerTone::Accent
        } else {
            BannerTone::Info
        };
        let count_badge = (!panel.invalid).then(|| {
            if a.english() {
                format!("{}", panel.rows.len())
            } else {
                format!("{} 项", panel.rows.len())
            }
        });
        let parent_crumb = panel.nav.history.last().map(|entry| entry.page.title(a));
        let search_glyph = if panel.page == Page::Commands {
            Glyph::Command
        } else {
            Glyph::Search
        };
        let search_glyph_size = if panel.page == Page::Commands {
            IconSize::Md
        } else {
            IconSize::Sm
        };
        let footer_context = match panel.page {
            Page::Commands
            | Page::Schemes
            | Page::Keys(_)
            | Page::Gesture(..)
            | Page::Editor(..) => Some(scheme_name(self.keymap.scheme()).to_owned()),
            Page::Appearance => Some(a.theme_info().display_name(a.english()).to_owned()),
            _ => None,
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .bg(t.bg)
                    .border_b_1()
                    .border_color(t.line)
                    .px(px(12.))
                    .pt(px(9.))
                    .pb(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(t.sp_2)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().size(px(6.)).flex_none().bg(t.accent))
                                    .when_some(parent_crumb, |d, parent| {
                                        d.child(
                                            kit::ellipsis_text(parent)
                                                .flex_shrink_1()
                                                .max_w(px(130.))
                                                .text_size(t.text_sm)
                                                .text_color(t.text_dim),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_size(t.text_xs)
                                                .text_color(t.text_faint)
                                                .child("/"),
                                        )
                                    })
                                    .child(
                                        kit::ellipsis_text(panel.page.title(a))
                                            .flex_1()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_size(t.text_md)
                                            .text_color(t.text),
                                    ),
                            )
                            .child(
                                kit::hstack(6.)
                                    .flex_none()
                                    .when_some(count_badge, |d, label| {
                                        d.child(kit::badge(label, BadgeTone::Muted, t))
                                    })
                                    .child(back),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_start()
                            .gap(t.sp_2)
                            .child(
                                div()
                                    .flex_none()
                                    .h(t.control_h_md + px(4.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(kit::icons::render(
                                        search_glyph,
                                        search_glyph_size,
                                        if search { t.accent } else { t.text_dim },
                                        t,
                                    )),
                            )
                            .child(div().flex_1().min_w_0().child(panel.field.clone())),
                    ),
            )
            .when(panel.page == Page::Schemes && !short, |v| {
                v.child(
                    div()
                        .flex_none()
                        .px(px(10.))
                        .pt(px(8.))
                        .child(crate::ui::shortcuts::scheme_strip(self.keymap.scheme(), t)),
                )
            })
            .when_some(self.page_tip_section(panel, short, a, t, cx), |v, tip| {
                v.child(tip)
            })
            .when_some(status, |v, text| {
                v.child(
                    div()
                        .flex_none()
                        .px(px(10.))
                        .pt(px(6.))
                        .child(kit::status_banner("palette-status", text, status_tone, t)),
                )
            })
            .child(
                div()
                    .id("palette-results")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&panel.scroll)
                    .p(px(6.))
                    .pb(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(panel.rows.iter().enumerate().map(|(i, row)| {
                        let selected = (search && Some(i) == first) || row.focus.is_focused(window);
                        self.palette_row(panel.page, row, i, selected, cx)
                    })),
            )
            .when(!short, |v| {
                v.child(
                    div()
                        .w_full()
                        .flex_none()
                        .px(px(12.))
                        .py(px(6.))
                        .bg(t.bg)
                        .border_t_1()
                        .border_color(t.line)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(t.sp_2)
                        .child(
                            kit::hstack(10.)
                                .child(kit::keycap_hint("↑↓", a.label("选择", "Select"), t))
                                .child(if panel.page == Page::Color {
                                    kit::keycap_hint("←→", a.label("微调", "Adjust"), t)
                                } else {
                                    kit::keycap_hint("↵", a.label("执行", "Run"), t)
                                })
                                .child(kit::keycap_hint("Tab", a.label("切换", "Next"), t))
                                .child(kit::keycap_hint("Esc", back_label, t)),
                        )
                        .when_some(footer_context, |d, ctx| {
                            d.child(
                                div()
                                    .flex_none()
                                    .font_family(a.mono())
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .whitespace_nowrap()
                                    .child(ctx),
                            )
                        }),
                )
            })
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
        let width = (avail_w - 2. * margin).clamp(1., (560. * scale).round());
        let height = (avail_h - top - margin).clamp(1., (440. * scale).round());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_hint_splits_keycaps_from_navigation_and_extension_notes() {
        assert_eq!(split_shortcut_hint("⌘O"), (vec!["⌘O".to_owned()], None));
        assert_eq!(
            split_shortcut_hint("Space · K"),
            (vec!["Space".to_owned(), "K".to_owned()], None)
        );
        assert_eq!(
            split_shortcut_hint("原 TAB 用于导航"),
            (Vec::<String>::new(), Some("原 TAB 用于导航".to_owned()))
        );
        assert_eq!(
            split_shortcut_hint("⌘B · TAB now navigates"),
            (vec!["⌘B".to_owned()], Some("TAB now navigates".to_owned()))
        );
        assert_eq!(
            split_shortcut_hint("快捷键待确认"),
            (Vec::<String>::new(), Some("快捷键待确认".to_owned()))
        );
        assert_eq!(split_shortcut_hint(""), (Vec::<String>::new(), None));
    }

    #[test]
    fn local_recording_badge_never_collides_with_account_notice_regex() {
        for english in [false, true] {
            let mut a = Appearance::default();
            if english {
                a.apply(kit::Change::Language);
            }
            let badge = category_badge(Item::LocalRecording(true), a);
            assert!(!badge.contains("本机诊断"));
            assert!(!badge.contains("使用统计"));
            assert!(!badge.contains("自动错误摘要"));
        }
    }
}
