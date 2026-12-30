use super::{Desktop, Item, Page, Palette, Row};
use crate::ui::{controls::command_button, kit};
use gpui::{AnyElement, Context, MouseButton, Role, Window, div, prelude::*, px, rgb, rgba};

impl Desktop {
    pub(in crate::ui) fn palette_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let p = self.appearance.colors();
        let label = self.appearance.label("命令面板", "Commands");
        let keys = self.keymap.keys(
            iris_app::shortcuts::Command::OpenPalette,
            self.shortcut_content(),
        );
        command_button(
            "open-palette",
            label,
            &self.palette_focus,
            cx,
            |view, window, cx| view.begin_palette(false, window, cx),
        )
        .when(!keys.is_empty(), |v| v.aria_description(keys.join("、")))
        .flex_none()
        .px(px(6.))
        .py(px(3.))
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .hover(|v| v.bg(rgb(p.hover)))
        .focus_visible(|v| v.border_color(rgb(p.accent)))
        .child(label)
    }

    fn palette_row(
        &self,
        row: &Row,
        index: usize,
        selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let result = &row.result;
        if let Item::Color(choice) = result.item {
            return self.color_row(choice, &row.focus, selected, cx);
        }
        let id = match result.item {
            Item::Run(cmd) => format!("palette-{}", cmd.id()),
            Item::Page(Page::Editor(_, cmd)) => format!("binding-{}", cmd.id()),
            Item::Scheme(scheme) => format!("scheme-{}", scheme.id()),
            Item::Page(Page::Gesture(_, gesture)) => format!("gesture-{}", gesture.id()),
            Item::AssignGesture(Some(action)) => format!("gesture-assign-{}", action.id()),
            Item::AssignGesture(None) => "gesture-clear".into(),
            Item::Feedback => "palette-feedback".into(),
            Item::LocalRecording(_) => "palette-local-recording".into(),
            Item::Playback(edit) => edit.id().into(),
            Item::FolderSkip(edit) => edit.id().into(),
            Item::Reference(mode) if mode.preview() => "palette-silent-preview".into(),
            Item::Reference(_) => "palette-reference".into(),
            Item::Resume(choice) => format!("resume-choice-{}", choice.position().as_nanos()),
            Item::TimeMarkers => "palette-time-markers".into(),
            Item::Notes => "palette-notes".into(),
            Item::PhotoMarks => "palette-photo-marks".into(),
            Item::Plugins => "palette-plugins".into(),
            Item::Sources => "palette-sources".into(),
            Item::Feed => "palette-feed".into(),
            Item::Page(Page::Appearance) => "palette-appearance".into(),
            Item::Page(Page::Decode) => "palette-video-decode".into(),
            Item::Page(Page::Color) => "palette-video-color".into(),
            Item::Adjust(change) => format!("appearance-{}", change.id()),
            Item::Page(Page::Repairs) => "palette-repairs".into(),
            Item::Repair(index) => format!("repair-{index}"),
            Item::Maintenance(topic) => topic.id().into(),
            Item::Page(Page::Maintenance) => "palette-maintenance".into(),
            Item::Page(Page::Guide) => "palette-guide".into(),
            Item::Page(Page::Account) => "palette-account".into(),
            #[cfg(feature = "devtools")]
            Item::Page(Page::AccountTrial) => "palette-account-trial".into(),
            #[cfg(feature = "devtools")]
            Item::Trial(choice) => choice.id().into(),
            _ => format!("palette-row-{index}"),
        };
        let origin = row.focus.clone();
        kit::row(
            self.appearance,
            match result.item {
                Item::Decode(choice) => self.decode_row(choice),
                _ => kit::Row {
                    id: id.into(),
                    name: result.name.clone().into(),
                    hint: result.hint.clone().into(),
                    state: kit::ControlState::default(),
                },
            },
            &row.focus,
            cx,
            move |view, window, cx| view.activate_row(&origin, window, cx),
        )
        .when(selected, |v| v.bg(rgb(self.appearance.colors().selected)))
        .into_any_element()
    }

    fn page_tip(&self, panel: &Palette, cx: &Context<Self>) -> Option<String> {
        let a = self.appearance;
        let text = match panel.page {
            Page::Repairs => a.label(
                "选择一项核对后再应用。未执行任何插件。返回即释放资料锁。",
                "Review one change before applying. No plugin has run. Go back to release the profile lock."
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
                return (self.palette_menu(cx).permits(Item::Page(Page::AccountTrial))
                    && trial.owns(profile.profile_id(),profile.session_id()))
                    .then(||trial.summary(a.english(),std::time::Instant::now()));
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
                    a.label("该项尚未分配可用的快捷键。","No shortcut is assigned. ").to_owned()
                } else if a.english() {
                    format!("Assigned to {}. ", keys.join(", "))
                } else {
                    format!("当前快捷键为 {}。", keys.join("、"))
                };
                return Some(hint + a.label(
                    "Tab 和 F6 保留给焦点导航。",
                    "Tab and F6 are reserved for navigation.",
                ));
            }
            Page::Commands => return None,
        };
        Some(text.to_owned())
    }

    fn palette_content(&self, panel: &Palette, window: &Window, cx: &Context<Self>) -> AnyElement {
        let a = self.appearance;
        let p = a.colors();
        let label = if panel.nav.history.is_empty() {
            a.label("关闭", "Close")
        } else {
            a.label("返回", "Back")
        };
        let origin = panel.back.clone();
        let back = command_button(
            "palette-back",
            label,
            &panel.back,
            cx,
            move |view, window, cx| view.back_palette(&origin, window, cx),
        )
        .px(px(10.))
        .py(px(3.))
        .border_1()
        .border_color(rgb(p.line))
        .cursor_pointer()
        .hover(|v| v.bg(rgb(p.hover)))
        .focus_visible(|v| v.border_color(rgb(p.accent)))
        .child(label);
        let search = panel.field.read(cx).focus.is_focused(window);
        let short = f32::from(window.viewport_size().height) < 360.;
        let first = self.first_row(panel);
        let status = panel
            .status
            .or((!panel.invalid && panel.rows.is_empty())
                .then_some(a.label("没有匹配的命令", "No matching commands")))
            .or_else(|| self.video_status(panel));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .child(div().flex_1().truncate().child(panel.page.title(a)))
                    .child(back),
            )
            .child(panel.field.clone())
            .when_some(self.page_tip(panel, cx), |v, tip| {
                v.child(
                    div()
                        .id("palette-tip")
                        .role(Role::Label)
                        .aria_value(tip.clone())
                        .text_size(px(a.metrics().small))
                        .flex_none()
                        .text_color(rgb(p.muted))
                        .when(short, |v| v.truncate())
                        .child(tip),
                )
            })
            .when_some(status, |v, text| {
                v.child(
                    div()
                        .id("palette-status")
                        .accessibility_id("palette-status")
                        .role(Role::Status)
                        .aria_label(text)
                        .text_color(rgb(p.muted))
                        .child(text),
                )
            })
            .child(
                div()
                    .id("palette-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&panel.scroll)
                    .flex()
                    .flex_col()
                    .children(panel.rows.iter().enumerate().map(|(i, row)| {
                        let selected = (search && Some(i) == first) || row.focus.is_focused(window);
                        self.palette_row(row, i, selected, cx)
                    })),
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
        let p = a.colors();
        let bounds = kit::panel_bounds(viewport.width.into(), viewport.height.into());
        let origin = panel.back.clone();
        let (title, content) = match &panel.prompt {
            Some(prompt) => (prompt.title.to_owned(), self.prompt_content(prompt, cx)),
            None => (panel.page.title(a), self.palette_content(panel, window, cx)),
        };
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .pt(px(bounds.top))
            .occlude()
            .bg(rgba(p.scrim))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| view.back_palette(&origin, window, cx)),
            )
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id(("palette", panel.field.entity_id()))
                    .role(Role::Dialog)
                    .aria_label(title)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(bounds.width))
                    .h(px(bounds.height))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .p(px(12.))
                    .border_1()
                    .border_color(rgb(p.line))
                    .bg(rgb(p.panel))
                    .text_color(rgb(p.text))
                    .child(content),
            )
    }
}
