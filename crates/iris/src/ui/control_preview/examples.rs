//! Real kit elements. The canvases observe layout only, without hitboxes.

use gpui::{
    App, Canvas, Div, Entity, InteractiveElement, IntoElement, KeyUpEvent, MouseButton,
    MouseDownEvent, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, canvas, div, prelude::FluentBuilder, px,
};

use super::{AREA, FIELD, ITEMS, Page, Preview, TAB_KEYS, UiLocale, UiSize, WindowShell};
use crate::{
    assets::Icon,
    theme::{ThemeFonts, ThemeTokens},
    ui::{
        kit::{
            Button, ButtonSize, ButtonVariant, IconSize, badge_pill,
            copy::CopyButton,
            ellipsis_text,
            form::{checkbox, checkbox_row, segmented, toggle},
            hbetween, hstack, icon,
            list_row::with_kb_focus_ring,
            modal::{menu_panel, menu_row},
            section_label, surface_card,
            text_field::{AreaOptions, TextFieldSpec, render_text_area, render_text_field},
            tip_in, vstack,
        },
        model_listener,
    },
};

impl Preview {
    fn marker(&self, id: &'static str) -> Canvas<()> {
        let bounds = self.bounds.clone();
        canvas(
            move |rect, _, _| {
                bounds.borrow_mut().insert(id, rect);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    fn observed(&self, id: &'static str, element: impl IntoElement) -> Div {
        hstack(0.)
            .relative()
            .flex_none()
            .child(element)
            .child(self.marker(id))
    }

    pub(in crate::ui) fn render(
        &self,
        model: &Entity<WindowShell>,
        window: &Window,
        cx: &App,
    ) -> Stateful<Div> {
        let t = self.tokens();
        self.invalidate();
        let body = match self.page {
            Page::Buttons => self.buttons(model, t, cx),
            Page::Forms => self.forms(model, t),
            Page::Input => self.input(model, window, t, cx),
            Page::Feedback => self.feedback(model, t),
            Page::Content => self.content(model, window, t, cx),
        };
        div()
            .id("control-preview")
            .key_context("ControlPreview")
            .tab_group()
            .track_focus(&self.root_focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(t.window_bg)
            .font_family(ThemeFonts::of(cx).ui)
            .text_size(t.text_md)
            .text_color(t.text)
            .on_key_down(model_listener(model, WindowShell::preview_key))
            .on_mouse_down(
                MouseButton::Left,
                model_listener(model, |shell, ev: &MouseDownEvent, w, cx| {
                    if let Some(p) = &mut shell.control_preview
                        && p.menu.is_some()
                        && !p
                            .bounds
                            .borrow()
                            .get("menu")
                            .is_some_and(|b| b.contains(&ev.position))
                    {
                        p.dismiss_menu(w, cx);
                        shell.notify_ui(cx);
                    }
                }),
            )
            .child(self.header(model, t))
            .child(
                div()
                    .id("preview-scroll")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        vstack(12.)
                            .flex_none()
                            .w_full()
                            .max_w(px(800.))
                            .p(px(14.))
                            .child(self.appearance(model, t))
                            .child(body),
                    ),
            )
    }

    fn header(&self, model: &Entity<WindowShell>, t: ThemeTokens) -> Div {
        let l = self.locale;
        let reset = Button::compact_icon("preview-reset", Icon::Refresh, t)
            .tooltip(tip_in(
                t,
                l.pick("重置所有样例", "Reset all examples"),
                None,
            ))
            .on_click(model_listener(model, |s, _, w, cx| s.reset_preview(w, cx)));
        let close = Button::compact_icon("preview-close", Icon::Close, t)
            .tooltip(tip_in(
                t,
                l.pick("退出预览", "Exit preview"),
                Some("Esc".into()),
            ))
            .on_click(model_listener(model, |s, _, w, cx| s.close_preview(w, cx)));
        let tabs = segmented(
            "preview-pages",
            &[
                (l.pick("按钮", "Buttons"), Page::Buttons),
                (l.pick("表单", "Forms"), Page::Forms),
                (l.pick("输入与菜单", "Input"), Page::Input),
                (l.pick("复制反馈", "Feedback"), Page::Feedback),
                (l.pick("图文", "Content"), Page::Content),
            ],
            self.page,
            t,
            model,
            WindowShell::preview_page,
        )
        .w_full();
        vstack(6.)
            .flex_none()
            .px(px(14.))
            .py(px(6.))
            .bg(t.panel)
            .border_b_1()
            .border_color(t.line)
            .child(
                hbetween(8.)
                    .when(crate::platform::IS_MACOS, |d| d.pl(px(78.)))
                    .child(
                        ellipsis_text(l.pick("控件预览", "Control preview"))
                            .flex_1()
                            .text_size(t.text_lg),
                    )
                    .child(
                        hstack(6.)
                            .child(self.observed("reset", reset))
                            .child(self.observed("close", close)),
                    ),
            )
            .child(self.observed("pages", tabs).w_full().max_w(px(490.)))
    }

    fn appearance(&self, model: &Entity<WindowShell>, t: ThemeTokens) -> Div {
        let l = self.locale;
        let theme = segmented(
            "preview-theme",
            &[
                (l.pick("深色", "Dark"), "graphite"),
                (l.pick("浅色", "Light"), "paper"),
            ],
            self.theme,
            t,
            model,
            |s, value, _, cx| {
                if let Some(p) = &mut s.control_preview {
                    p.theme = value;
                    p.invalidate();
                    s.notify_ui(cx);
                }
            },
        );
        let size = segmented(
            "preview-size",
            &[
                ("S", UiSize::Small),
                ("M", UiSize::Standard),
                ("L", UiSize::Large),
                ("XL", UiSize::XLarge),
            ],
            self.size,
            t,
            model,
            |s, value, _, cx| {
                if let Some(p) = &mut s.control_preview {
                    p.size = value;
                    p.invalidate();
                    s.notify_ui(cx);
                }
            },
        );
        let locale = segmented(
            "preview-locale",
            &[("中文", UiLocale::ZhHans), ("English", UiLocale::En)],
            self.locale,
            t,
            model,
            |s, value, _, cx| {
                if let Some(p) = &mut s.control_preview {
                    p.locale = value;
                    p.invalidate();
                    s.notify_ui(cx);
                }
            },
        );
        hstack(8.)
            .flex_wrap()
            .child(self.observed("theme", theme.w_full()).w(px(142.)))
            .child(self.observed("size", size.w_full()).w(px(182.)))
            .child(self.observed("locale", locale.w_full()).w(px(160.)))
    }

    fn action(&self, model: &Entity<WindowShell>, id: &'static str, button: Button) -> Div {
        let index = TAB_KEYS
            .iter()
            .position(|&key| key == id)
            .expect("preview button id");
        self.observed(
            id,
            button
                .tab_index(index as isize)
                .on_click(model_listener(model, move |s, _, w, cx| {
                    s.preview_press(id, w, cx)
                })),
        )
    }

    fn change(
        model: &Entity<WindowShell>,
        id: &'static str,
    ) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        model_listener(model, move |s, value: &bool, _, cx| {
            if let Some(p) = &mut s.control_preview {
                p.samples.change(id, *value);
                p.invalidate();
                s.notify_ui(cx);
            }
        })
    }

    fn switch(
        &self,
        model: &Entity<WindowShell>,
        id: &'static str,
        on: bool,
        text: &'static str,
        t: ThemeTokens,
    ) -> Div {
        hstack(7.)
            .child(self.observed(id, toggle(id, on, t, None, Self::change(model, id))))
            .child(text)
    }

    fn buttons(&self, model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
        let l = self.locale;
        let s = &self.samples;
        let primary = Button::text(
            "primary",
            l.pick("应用", "Apply"),
            ButtonVariant::Primary,
            ButtonSize::Md,
            t,
        );
        let selected = Button::text(
            "selected",
            l.pick("已选中", "Selected"),
            ButtonVariant::Secondary,
            ButtonSize::Md,
            t,
        )
        .selected(true);
        let disabled = Button::text(
            "disabled",
            l.pick("已锁定", "Locked"),
            ButtonVariant::Secondary,
            ButtonSize::Md,
            t,
        )
        .selected(true)
        .disabled(true)
        .tooltip(tip_in(
            t,
            l.pick("只读模式下无法更改选项", "Read-only mode prevents changes"),
            None,
        ));
        let busy = Button::text(
            "busy_button",
            l.pick("处理中…", "Working…"),
            ButtonVariant::Primary,
            ButtonSize::Md,
            t,
        )
        .busy(true)
        .tooltip(tip_in(
            t,
            l.pick("请等待当前操作完成", "Wait for the current operation"),
            None,
        ));
        let star = Button::icon("icon", if s.icon { Icon::StarFill } else { Icon::Star }, t)
            .selected(s.icon)
            .accent_when_selected(true)
            .tooltip(tip_in(t, l.pick("切换收藏", "Toggle favorite"), None));
        let minus = Button::icon("zoom_out", Icon::Minus, t).disabled_with_tip(
            s.zoom_steps == -2,
            l.pick("已缩小到 50%", "Minimum zoom is 50%"),
            tip_in(t, l.pick("缩小", "Zoom out"), None),
        );
        let fit = Button::icon("fit", Icon::Fit, t)
            .selected(s.zoom_steps == 0)
            .disabled_with_tip(
                s.zoom_steps == 0,
                l.pick("已适应窗口", "Already fits the window"),
                tip_in(t, l.pick("适应窗口", "Fit to window"), None),
            );
        let plus = Button::icon("zoom_in", Icon::Plus, t).disabled_with_tip(
            s.zoom_steps == 2,
            l.pick("已放大到 150%", "Maximum zoom is 150%"),
            tip_in(t, l.pick("放大", "Zoom in"), None),
        );
        let submit = Button::text(
            "submit",
            if s.busy {
                l.pick("提交中…", "Submitting…")
            } else {
                l.pick("提交", "Submit")
            },
            ButtonVariant::Primary,
            ButtonSize::Md,
            t,
        )
        .busy(s.busy)
        .disabled_with_tip(
            !s.can_submit(),
            if s.busy {
                l.pick("请等待提交完成", "Submission in progress")
            } else {
                l.pick("请先通过校验", "Validation required")
            },
            tip_in(t, l.pick("提交样例", "Submit example"), None),
        );
        let counts = format!(
            "{} {}  ·  {} {}  ·  ★ {}",
            l.pick("应用", "Apply"),
            s.count("primary"),
            l.pick("已选中", "Selected"),
            s.count("selected"),
            s.count("icon")
        );
        vstack(10.)
            .child(
                surface_card(8., t)
                    .child(section_label(
                        l.pick(
                            "按钮状态 · Tab / Shift-Tab 移动焦点，回车或空格激活",
                            "Button states · Tab / Shift-Tab to move, Enter or Space to activate",
                        ),
                        t,
                    ))
                    .child(
                        hstack(8.)
                            .flex_wrap()
                            .child(self.action(model, "primary", primary))
                            .child(self.action(model, "selected", selected))
                            .child(self.action(model, "disabled", disabled))
                            .child(self.action(model, "busy_button", busy))
                            .child(self.action(model, "icon", star)),
                    )
                    .child(section_label(counts, t)),
            )
            .child(
                surface_card(8., t)
                    .child(section_label(
                        l.pick("照片缩放 · 50% 到 150%", "Photo zoom · 50% to 150%"),
                        t,
                    ))
                    .child(
                        hstack(8.)
                            .flex_wrap()
                            .child(self.action(model, "zoom_out", minus))
                            .child(self.action(model, "fit", fit))
                            .child(self.action(model, "zoom_in", plus))
                            .child(badge_pill(format!("{}%", s.zoom()), false, t, cx)),
                    ),
            )
            .child(
                surface_card(8., t)
                    .child(section_label(l.pick("提交条件", "Submission rules"), t))
                    .child(
                        hstack(16.)
                            .flex_wrap()
                            .child(self.switch(
                                model,
                                "valid",
                                s.valid,
                                l.pick("校验通过", "Valid"),
                                t,
                            ))
                            .child(self.switch(model, "busy", s.busy, l.pick("忙碌", "Busy"), t))
                            .child(self.action(model, "submit", submit))
                            .child(badge_pill(
                                format!("{} {}", l.pick("已提交", "Submitted"), s.submitted),
                                false,
                                t,
                                cx,
                            )),
                    ),
            )
    }

    fn forms(&self, model: &Entity<WindowShell>, t: ThemeTokens) -> Div {
        let l = self.locale;
        let s = &self.samples;
        let reason: Option<SharedString> = s
            .locked
            .then(|| l.pick("请先解除锁定", "Unlock these controls first").into());
        let switch = toggle(
            "toggle",
            s.toggle,
            t,
            reason.clone(),
            Self::change(model, "toggle"),
        );
        let check = checkbox(
            "checkbox",
            s.checkbox,
            l.pick(
                "下次打开此文件夹时，自动恢复上一次查看的照片和缩放比例",
                "Restore the last photo and its zoom level the next time this folder is opened",
            ),
            t,
            reason,
            Self::change(model, "checkbox"),
        );
        let row = hstack(9.)
            .id("row")
            .w_full()
            .p(px(10.))
            .rounded(t.radius_sm)
            .bg(t.window_bg)
            .hover(|style| style.bg(t.hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icon(Icon::Photo, IconSize::Md, t.text_dim, t))
            .child(ellipsis_text(l.pick("仅显示照片", "Photos only")).flex_1());
        let row = checkbox_row(row, s.row, t, Self::change(model, "row"));
        let segments = segmented(
            "preview-segments",
            &[("A", 0), ("B", 1), ("C", 2)],
            s.segment,
            t,
            model,
            |shell, index, _, cx| {
                if let Some(p) = &mut shell.control_preview {
                    p.record("segment");
                    p.samples.segment = index;
                    shell.notify_ui(cx);
                }
            },
        );
        vstack(10.)
            .child(
                surface_card(12., t)
                    .child(section_label(
                        l.pick("开关和复选框", "Switch and checkbox"),
                        t,
                    ))
                    .child(self.switch(
                        model,
                        "locked",
                        s.locked,
                        l.pick("锁定以下两项", "Lock next two controls"),
                        t,
                    ))
                    .child(
                        vstack(12.)
                            .id("form_parent")
                            .relative()
                            .w_full()
                            .on_click(model_listener(model, |shell, _, _, cx| {
                                if let Some(p) = &mut shell.control_preview {
                                    p.record("form_parent");
                                    shell.notify_ui(cx);
                                }
                            }))
                            .child(
                                hstack(7.)
                                    .child(self.observed("toggle", switch))
                                    .child(l.pick("自动播放", "Autoplay")),
                            )
                            .child(self.observed("checkbox", check).w_full())
                            .child(self.marker("form_parent")),
                    ),
            )
            .child(
                surface_card(8., t)
                    .child(section_label(
                        l.pick(
                            "整行可点 · 试试图标、文字和空白处",
                            "Click anywhere in the row, including the icon, text and empty space",
                        ),
                        t,
                    ))
                    .child(self.observed("row", row).w_full()),
            )
            .child(
                surface_card(8., t)
                    .child(section_label(l.pick("分段选择", "Segmented control"), t))
                    .child(
                        self.observed("segment", segments.w_full())
                            .w_full()
                            .max_w(px(360.)),
                    ),
            )
    }

    fn feedback(&self, model: &Entity<WindowShell>, t: ThemeTokens) -> Div {
        let l = self.locale;
        let mut items = [
            ("copy_a", l.pick("报告 A", "Report A"), &self.copied[0]),
            ("copy_b", l.pick("报告 B", "Report B"), &self.copied[1]),
        ];
        if self.samples.copy_reversed {
            items.reverse();
        }
        let swap = Button::text(
            "copy_swap",
            l.pick("交换顺序", "Swap rows"),
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            t,
        );
        surface_card(12., t)
            .child(section_label(
                l.pick(
                    "仅演示复制反馈，不会写入剪贴板。",
                    "Try the copy feedback without changing your clipboard.",
                ),
                t,
            ))
            .children(items.into_iter().map(|(id, title, probe)| {
                let button = CopyButton::new(
                    (id, self.copy_session),
                    l.pick("复制报告", "Copy report"),
                    l,
                    t,
                    model,
                    move |shell, cx| {
                        let Some(p) = &mut shell.control_preview else {
                            return false;
                        };
                        p.record(id);
                        let success = !p.samples.copy_fail;
                        shell.notify_ui(cx);
                        success
                    },
                )
                .observe_copied(probe.clone());
                hbetween(8.)
                    .w_full()
                    .child(title)
                    .child(self.observed(id, button))
            }))
            .child(
                hstack(16.)
                    .flex_wrap()
                    .child(self.action(model, "copy_swap", swap))
                    .child(self.switch(
                        model,
                        "copy_fail",
                        self.samples.copy_fail,
                        l.pick("模拟失败", "Simulate failure"),
                        t,
                    )),
            )
    }

    fn content(
        &self,
        model: &Entity<WindowShell>,
        window: &Window,
        t: ThemeTokens,
        cx: &App,
    ) -> Div {
        let l = self.locale;
        let spec = TextFieldSpec::form(
            AREA.into(),
            None,
            l.pick("输入多行文字…", "Type multiple lines…"),
            false,
            Some(std::rc::Rc::new(|shell, _, cx| {
                if let Some(preview) = &mut shell.control_preview {
                    preview.record("area_submit");
                    shell.notify_ui(cx);
                }
            })),
        );
        let field = render_text_area(
            model,
            spec,
            AreaOptions {
                owner: None,
                min_rows: 2,
                max_rows: 4,
                submit_keys: iris_api::content::SubmitKeys::CommandEnter,
            },
            window,
            cx,
        );
        let probes = self.bounds.clone();
        vstack(10.)
            .child(
                surface_card(8., t)
                    .child(section_label(
                        l.pick(
                            "回车换行 · ⌘/Ctrl + 回车模拟提交",
                            "Enter for a new line · ⌘/Ctrl + Enter for a test submission",
                        ),
                        t,
                    ))
                    .child(self.observed("area", field).w_full())
                    .child(format!(
                        "{} · {}",
                        l.pick("模拟提交次数", "Test submissions"),
                        self.samples.count("area_submit")
                    )),
            )
            .child(
                self.observed(
                    "rich_text",
                    crate::ui::plugin_ui::rich_text::preview(model, t, move |name, bounds| {
                        probes.borrow_mut().insert(name, bounds);
                    }),
                )
                .w_full(),
            )
    }

    fn input(&self, model: &Entity<WindowShell>, window: &Window, t: ThemeTokens, cx: &App) -> Div {
        let l = self.locale;
        let spec = TextFieldSpec::form(
            FIELD.into(),
            None,
            l.pick("输入一段示例文字…", "Type sample text here…"),
            false,
            None,
        );
        let field = render_text_field(model, spec, Some(window), cx);
        let trigger = Button::icon("menu", Icon::More, t)
            .selected(self.menu.is_some())
            .tooltip(tip_in(t, l.pick("选择媒体类型", "Choose media type"), None));
        let options = [
            (Icon::Photo, l.pick("照片", "Photos")),
            (Icon::Video, l.pick("视频", "Videos")),
            (Icon::Music, l.pick("音乐", "Music")),
        ];
        let selected = self.samples.choice;
        vstack(10.)
            .child(
                surface_card(8., t)
                    .child(section_label(
                        l.pick(
                            "临时草稿 · 重置或退出即清除，剪贴板已停用",
                            "Scratch field · Cleared on reset or exit. Clipboard disabled.",
                        ),
                        t,
                    ))
                    .child(self.observed("field", field).w_full()),
            )
            .child(
                surface_card(8., t)
                    .child(section_label(
                        l.pick(
                            "媒体菜单 · ↑ ↓ 移动，回车选择，Esc 关闭",
                            "Media menu · ↑ ↓ to move, Enter to choose, Esc to close",
                        ),
                        t,
                    ))
                    .child(
                        hstack(8.)
                            .child(self.action(model, "menu", trigger))
                            .child(options[selected].1),
                    )
                    .when_some(self.menu.as_ref(), |card, menu| {
                        let height = f32::from(t.row_h) * ITEMS.len() as f32 + 12.;
                        let panel = menu_panel("preview-menu", 260., height, &self.menu_scroll, t)
                            .top_0()
                            .left_0()
                            .max_w_full()
                            .track_focus(&self.menu_focus)
                            // Handle release on the panel so the same physical key
                            // cannot also re-open the newly focused trigger.
                            .on_key_up(model_listener(model, |shell, ev: &KeyUpEvent, w, cx| {
                                if matches!(ev.keystroke.key.as_str(), "enter" | "space")
                                    && !ev.keystroke.modifiers.modified()
                                    && let Some(p) = &mut shell.control_preview
                                    && let Some(index) = p.menu.as_ref().map(|menu| menu.index)
                                {
                                    p.choose(index, w, cx);
                                    cx.stop_propagation();
                                    shell.notify_ui(cx);
                                }
                            }))
                            .children(options.into_iter().enumerate().map(
                                |(i, (glyph, label))| {
                                    let row = menu_row(
                                        ITEMS[i],
                                        Some(glyph),
                                        label,
                                        None,
                                        selected == i,
                                        t,
                                        cx,
                                    );
                                    with_kb_focus_ring(row, menu.index == i, t)
                                        .relative()
                                        .child(self.marker(ITEMS[i]))
                                        .on_click(model_listener(model, move |shell, _, w, cx| {
                                            if let Some(p) = &mut shell.control_preview {
                                                p.choose(i, w, cx);
                                                shell.notify_ui(cx);
                                            }
                                        }))
                                },
                            ));
                        card.child(
                            div()
                                .relative()
                                .w_full()
                                .h(px(height))
                                .flex_none()
                                .child(panel),
                        )
                    }),
            )
    }
}
