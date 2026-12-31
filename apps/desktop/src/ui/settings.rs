//! Standalone Settings window.
//!
//! Strictly one-way dependencies (`settings -> {kit, input, iris_data::config}`):
//! the host owns persistence, window lifetime, and main-window navigation via
//! [`SettingsActions`], and pushes updated snapshots back through
//! [`SettingsWindow::sync`].

mod catalog;
mod preview;
#[cfg(test)]
mod tests;

pub(in crate::ui) use catalog::{Category, MainPanel};

use super::{
    input::{Purpose, SingleLine, forget_window_appearance, sync_window_appearance},
    kit::{
        self, Appearance, BannerTone, Glyph, IconSize, ThemeTokens, UiSize,
        form::{segmented_bar, style_segment, toggle},
        icons, scrollbar_geometry,
    },
};
use catalog::{ControlKind, NavSpec, SearchHit, SearchTarget, SettingId, SettingSpec};
use gpui::{
    AccessibleAction, AnyElement, App, Bounds, Context, Div, Entity, FontWeight, KeyDownEvent,
    MouseButton, RenderImage, Role, ScrollHandle, SharedString, Subscription, Task, Window, canvas,
    div, fill, point, prelude::*, px, size,
};
use iris_data::config::{Change, Preferences};
use std::{sync::Arc, time::Duration};

const CHEVRON_RIGHT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m6 3.5 4.5 4.5L6 12.5"/></svg>"#;
const CHEVRON_DOWN_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m3.5 6 4.5 4.5L12.5 6"/></svg>"#;

const SIDEBAR_WIDTH: f32 = 184.;
const HIGHLIGHT_DURATION: Duration = Duration::from_millis(1600);

/// Read-only snapshot pushed from the host window manager into [`SettingsWindow`].
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct SettingsState {
    pub preferences: Preferences,
    pub persisted: bool,
    pub notice: Option<SharedString>,
    pub alternate_mono: Option<&'static str>,
}

type SaveAction = Box<dyn Fn(Change, &mut Window, &mut App) + 'static>;
type OpenPanelAction = Box<dyn Fn(MainPanel, &mut Window, &mut App) + 'static>;

/// Host callbacks keeping `ui::settings` free of reverse imports to `ui::windows`.
pub(in crate::ui) struct SettingsActions {
    pub save: SaveAction,
    pub open_panel: OpenPanelAction,
}

/// Projects persisted [`Preferences`] into the kit [`Appearance`] token model.
pub(crate) fn appearance_from_preferences(
    prefs: &Preferences,
    alternate_mono: Option<&'static str>,
) -> Appearance {
    let size = match prefs.ui_size.as_str() {
        "small" => UiSize::Small,
        "large" => UiSize::Large,
        "xlarge" => UiSize::XLarge,
        _ => UiSize::Standard,
    };
    let base = Appearance::new(alternate_mono);
    base.with_theme(&prefs.theme)
        .unwrap_or(base)
        .with_size(size)
        .with_english(prefs.language == "en")
        .with_system_ui(prefs.ui_font == "system")
        .with_alternate_mono(prefs.mono_font == "system")
        .with_timeline_curve(prefs.timeline_style == "energy")
}

/// Pure jump/highlight transition state shared between view methods and unit tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct JumpState {
    category: Category,
    advanced_open: [bool; 3],
    highlight: Option<(SettingId, u64)>,
    next_gen: u64,
}

impl JumpState {
    fn select_category(&mut self, category: Category) {
        self.category = category;
        self.highlight = None;
    }

    fn toggle_advanced(&mut self, category: Category) {
        let slot = &mut self.advanced_open[category.index()];
        *slot = !*slot;
    }

    fn jump_to(&mut self, id: SettingId, category: Category, advanced: bool) -> (u64, usize) {
        self.category = category;
        if advanced {
            self.advanced_open[category.index()] = true;
        }
        self.next_gen = self.next_gen.wrapping_add(1);
        let epoch = self.next_gen;
        self.highlight = Some((id, epoch));
        (epoch, catalog::scroll_slot_for(id, category))
    }

    fn clear_if_gen(&mut self, epoch: u64) -> bool {
        if self.highlight.is_some_and(|(_, active)| active == epoch) {
            self.highlight = None;
            true
        } else {
            false
        }
    }

    fn highlighted(&self, id: SettingId) -> bool {
        self.highlight.is_some_and(|(active, _)| active == id)
    }
}

pub(in crate::ui) struct SettingsWindow {
    state: SettingsState,
    actions: SettingsActions,
    appearance: Appearance,
    nav: JumpState,
    search: Entity<SingleLine>,
    _search_watch: Subscription,
    query: String,
    scroll: ScrollHandle,
    preview_scene: Arc<RenderImage>,
    _highlight_task: Option<Task<()>>,
}

impl SettingsWindow {
    pub(in crate::ui) fn new(
        initial: SettingsState,
        actions: SettingsActions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let appearance = appearance_from_preferences(&initial.preferences, initial.alternate_mono);
        sync_window_appearance(window, appearance, cx);
        let english = appearance.english();
        let search = cx.new(|cx| SingleLine::new(Purpose::Search { english }, cx));
        let watch = cx.observe_in(&search, window, Self::on_search_changed);
        let preview_scene = preview::build_preview_scene();
        Self {
            state: initial,
            actions,
            appearance,
            nav: JumpState::default(),
            search,
            _search_watch: watch,
            query: String::new(),
            scroll: ScrollHandle::new(),
            preview_scene,
            _highlight_task: None,
        }
    }

    pub(in crate::ui) fn sync(
        &mut self,
        state: SettingsState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let appearance = appearance_from_preferences(&state.preferences, state.alternate_mono);
        let english_changed = appearance.english() != self.appearance.english();
        self.state = state;
        self.appearance = appearance;
        sync_window_appearance(window, self.appearance, cx);
        if english_changed {
            let english = self.appearance.english();
            self.search.update(cx, |input, cx| {
                input.draft.set_search_english(english);
                cx.notify();
            });
        }
        cx.notify();
    }

    pub(in crate::ui) fn select_category(&mut self, category: Category, cx: &mut Context<Self>) {
        self.nav.select_category(category);
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub(in crate::ui) fn forget_appearance(&self, window: &mut Window, cx: &mut App) {
        let _ = window.drop_image(self.preview_scene.clone());
        forget_window_appearance(window, cx);
    }

    #[cfg(feature = "devtools")]
    pub(in crate::ui) fn configure_snapshot(
        &mut self,
        category: Category,
        advanced: bool,
        query: Option<&str>,
        jump_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nav.select_category(category);
        self.nav.advanced_open[category.index()] = advanced;
        let text = query.unwrap_or("").to_owned();
        self.search.update(cx, |input, cx| {
            input.draft.text = text.clone();
            let end = text.len();
            input.draft.set_selection(end..end);
            input.draft.error = None;
            cx.notify();
        });
        self.query = text;
        self.scroll.set_offset(point(px(0.), px(0.)));
        if jump_first
            && let Some(hit) = catalog::search(&self.query, self.appearance.english())
                .into_iter()
                .next()
        {
            self.activate_search_hit(&hit, window, cx);
            return;
        }
        cx.notify();
    }

    fn on_search_changed(
        &mut self,
        search: Entity<SingleLine>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = search.read(cx).draft.text.clone();
        if next == self.query {
            return;
        }
        self.query = next;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.query.is_empty() && self.search.read(cx).draft.text.is_empty() {
            return;
        }
        self.query.clear();
        self.search.update(cx, |input, cx| {
            input.draft.text.clear();
            input.draft.mark = None;
            input.draft.set_selection(0..0);
            input.draft.error = None;
            window.notify_text_input_changed(&input.focus);
            cx.notify();
        });
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn emit_save(&self, change: Change, window: &mut Window, cx: &mut App) {
        (self.actions.save)(change, window, cx);
    }

    fn emit_panel(&self, panel: MainPanel, window: &mut Window, cx: &mut App) {
        (self.actions.open_panel)(panel, window, cx);
    }

    fn activate_search_hit(
        &mut self,
        hit: &SearchHit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match hit.target {
            SearchTarget::Link { panel, .. } => {
                self.emit_panel(panel, window, cx);
            }
            SearchTarget::Setting {
                id,
                category,
                advanced,
            } => {
                self.clear_search(window, cx);
                let (epoch, mut slot) = self.nav.jump_to(id, category, advanced);
                if self.has_notice() {
                    slot += 1;
                }
                self.scroll.scroll_to_item(slot);
                self._highlight_task = Some(cx.spawn(async move |weak, cx| {
                    cx.background_executor().timer(HIGHLIGHT_DURATION).await;
                    let _ = weak.update(cx, |this, cx| {
                        if this.nav.clear_if_gen(epoch) {
                            cx.notify();
                        }
                    });
                }));
                cx.notify();
            }
        }
    }

    fn handle_search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search.read(cx).draft.mark.is_some() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" if !self.query.is_empty() => {
                self.clear_search(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            "enter" if !self.query.trim().is_empty() => {
                if let Some(hit) = catalog::search(&self.query, self.appearance.english())
                    .into_iter()
                    .next()
                {
                    self.activate_search_hit(&hit, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }
            _ => {}
        }
    }

    fn has_notice(&self) -> bool {
        self.state.notice.is_some() || !self.state.persisted
    }

    fn render_sidebar(
        &self,
        t: ThemeTokens,
        english: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let searching = !self.query.trim().is_empty();
        let search_focused = self.search.read(cx).focus.is_focused(window);
        let show_placeholder = {
            let draft = &self.search.read(cx).draft;
            draft.text.is_empty() && draft.mark.is_none()
        };
        let placeholder = if english {
            "Search settings"
        } else {
            "搜索设置"
        };

        let clear_btn = (!self.query.is_empty()).then(|| {
            let entity = cx.entity().downgrade();
            kit::Button::compact_icon(
                "settings-search-clear",
                Glyph::Close,
                if english {
                    "Clear search"
                } else {
                    "清除搜索"
                },
                t,
            )
            .accessibility_id("settings-search-clear")
            .size(px(20.))
            .min_w(px(20.))
            .on_press(move |window, cx| {
                let _ = entity.update(cx, |this, cx| this.clear_search(window, cx));
            })
        });

        let search_box = div()
            .mx(px(10.))
            .mb(px(10.))
            .min_h(px(30.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(6.))
            .bg(t.bg)
            .border_1()
            .border_color(if search_focused {
                t.accent
            } else {
                t.line_strong
            })
            .on_key_down(cx.listener(Self::handle_search_key))
            .child(icons::render(Glyph::Search, IconSize::Sm, t.text_dim, t))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w(px(0.))
                    .when(show_placeholder, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .flex()
                                .items_center()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(placeholder),
                        )
                    })
                    .child(self.search.clone()),
            )
            .children(clear_btn);

        let category_rows = Category::ALL.into_iter().map(|cat| {
            let active = !searching && self.nav.category == cat;
            let glyph = match cat {
                Category::General => Glyph::Sliders,
                Category::Appearance => Glyph::PanelRight,
                Category::Playback => Glyph::Play,
            };
            let label = cat.label(english);
            let id = SharedString::from(format!("settings-tab-{}", cat.id()));
            let entity = cx.entity().downgrade();
            let entity_ax = entity.clone();
            div()
                .id(id.clone())
                .accessibility_id(id)
                .role(Role::Button)
                .aria_label(label)
                .aria_selected(active)
                .cursor_pointer()
                .flex_none()
                .h(px(34.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(10.))
                .border_l_2()
                .border_color(if active { t.accent } else { gpui::rgba(0) })
                .text_size(t.text_md)
                .when(active, |d| {
                    d.bg(t.selected)
                        .text_color(t.text)
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!active, |d| {
                    d.text_color(t.text_muted)
                        .hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .focus_visible(move |s| s.border_color(t.accent))
                .on_click(move |_, window, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.clear_search(window, cx);
                        this.select_category(cat, cx);
                    });
                })
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let _ = entity_ax.update(cx, |this, cx| {
                        this.clear_search(window, cx);
                        this.select_category(cat, cx);
                    });
                })
                .child(icons::render(
                    glyph,
                    IconSize::Md,
                    if active { t.text } else { t.text_dim },
                    t,
                ))
                .child(label)
        });

        div()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_none()
            .bg(t.bg)
            .border_r_1()
            .border_color(t.line)
            .py(px(10.))
            .flex()
            .flex_col()
            .child(search_box)
            .child(div().flex().flex_col().children(category_rows))
    }

    fn render_notice(&self, t: ThemeTokens, english: bool) -> Option<AnyElement> {
        let (msg, tone) = if let Some(notice) = &self.state.notice {
            (notice.clone(), BannerTone::Danger)
        } else if !self.state.persisted {
            let text = if english {
                "Privacy or temporary window: changes apply to this window only and are not saved."
            } else {
                "当前为隐私或临时窗口，设置仅对本窗口生效，不会保存到资料。"
            };
            (SharedString::from(text), BannerTone::Info)
        } else {
            return None;
        };
        let (bg, border) = match tone {
            BannerTone::Danger => (t.danger_tint, t.danger),
            BannerTone::Info | BannerTone::Accent => (t.bg, t.line),
        };
        Some(
            div()
                .w_full()
                .flex_none()
                .mb(px(12.))
                .px(px(10.))
                .py(px(7.))
                .bg(bg)
                .border_1()
                .border_color(border)
                .child(kit::status_banner("settings-notice", msg, tone, t))
                .into_any_element(),
        )
    }

    fn render_section_heading(
        &self,
        title: &'static str,
        first: bool,
        t: ThemeTokens,
    ) -> AnyElement {
        div()
            .w_full()
            .flex_none()
            .when(!first, |d| d.mt(px(22.)))
            .mb(px(4.))
            .text_size(t.text_sm)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.text_dim)
            .child(title)
            .into_any_element()
    }

    fn render_setting_row(
        &self,
        spec: &'static SettingSpec,
        t: ThemeTokens,
        english: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let prefs = &self.state.preferences;
        let highlighted = self.nav.highlighted(spec.id);
        let title = spec.title.get(english);
        let desc = spec.desc.map(|d| d.get(english));
        let can_reset = !catalog::is_default(spec.id, prefs);

        let reset_btn = can_reset.then(|| {
            let entity = cx.entity().downgrade();
            let id = spec.id;
            kit::Button::ghost(
                SharedString::from(format!("settings-reset-{}", id.id())),
                if english { "Reset" } else { "恢复默认" },
                t,
            )
            .accessibility_id(SharedString::from(format!("settings-reset-{}", id.id())))
            .h(t.control_h_md)
            .on_press(move |window, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.emit_save(catalog::reset_change(id), window, cx);
                });
            })
            .into_any_element()
        });

        let control: AnyElement = match spec.kind {
            ControlKind::Toggle => {
                let checked = catalog::toggle_value(spec.id, prefs);
                let entity = cx.entity().downgrade();
                let id = spec.id;
                toggle(
                    format!("settings-toggle-{}", id.id()),
                    title,
                    checked,
                    None,
                    None,
                    t,
                    move |next, window, cx| {
                        if let Some(change) = catalog::change_for_toggle(id, *next) {
                            let _ = entity.update(cx, |this, cx| {
                                this.emit_save(change.clone(), window, cx);
                            });
                        }
                    },
                )
                .into_any_element()
            }
            ControlKind::Segmented(options) => {
                let current = catalog::selected_index(spec.id, prefs);
                let no_alt_mono =
                    spec.id == SettingId::MonoFont && !self.appearance.has_alternate_mono();
                let entity = cx.entity().downgrade();
                let id = spec.id;
                segmented_bar(t)
                    .id(SharedString::from(format!("settings-seg-{}", id.id())))
                    .flex_none()
                    .role(Role::Group)
                    .aria_label(title)
                    .children(options.iter().enumerate().map(|(i, opt)| {
                        let active = i == current;
                        let disabled = no_alt_mono && i == 1;
                        let label = opt.label(english);
                        let seg_id = SharedString::from(format!("settings-{}-{i}", id.id()));
                        let entity_click = entity.clone();
                        let entity_ax = entity.clone();
                        let base = div()
                            .id(seg_id.clone())
                            .accessibility_id(seg_id)
                            .role(Role::Button)
                            .aria_label(label)
                            .aria_selected(active)
                            .when(disabled, |d| {
                                d.aria_description(if english {
                                    "No alternate system monospace font detected"
                                } else {
                                    "系统未检测到替代等宽字体"
                                })
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                            })
                            .when(!disabled, |d| {
                                d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(move |_, window, cx| {
                                        if !active
                                            && let Some(change) = catalog::change_for_segment(id, i)
                                        {
                                            let _ = entity_click.update(cx, |this, cx| {
                                                this.emit_save(change.clone(), window, cx);
                                            });
                                        }
                                    })
                                    .on_a11y_action(
                                        AccessibleAction::Click,
                                        move |_, window, cx| {
                                            if !active
                                                && let Some(change) =
                                                    catalog::change_for_segment(id, i)
                                            {
                                                let _ = entity_ax.update(cx, |this, cx| {
                                                    this.emit_save(change.clone(), window, cx);
                                                });
                                            }
                                        },
                                    )
                            })
                            .child(label);
                        style_segment(base, i, active, disabled, t)
                            .flex_none()
                            .h(t.control_h_md)
                            .px(px(11.))
                    }))
                    .into_any_element()
            }
        };

        div()
            .id(SharedString::from(format!("settings-row-{}", spec.id.id())))
            .relative()
            .w_full()
            .flex_none()
            .min_h(px(46.))
            .py(px(7.))
            .border_b_1()
            .border_color(t.line)
            .when(highlighted, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(-10.))
                        .right(px(-10.))
                        .bg(t.selected)
                        .border_l_2()
                        .border_color(t.accent),
                )
            })
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(150.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(t.text_md)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(title),
                    )
                    .when_some(desc, |d, text| {
                        d.child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(text),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .max_w_full()
                    .children(reset_btn)
                    .child(control),
            )
            .into_any_element()
    }

    fn render_nav_row(
        &self,
        link: &'static NavSpec,
        t: ThemeTokens,
        english: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let title = link.title.get(english);
        let desc = link.desc.get(english);
        let panel = link.panel;
        let id = SharedString::from(format!("settings-{}", panel.id()));
        let entity = cx.entity().downgrade();
        let entity_ax = entity.clone();
        div()
            .id(id.clone())
            .accessibility_id(id)
            .role(Role::Button)
            .aria_label(title)
            .aria_description(desc)
            .cursor_pointer()
            .w_full()
            .flex_none()
            .min_h(px(46.))
            .py(px(7.))
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .gap(px(12.))
            .hover(move |s| s.bg(t.hover))
            .active(move |s| s.bg(t.selected))
            .focus_visible(move |s| s.border_color(t.accent))
            .on_click(move |_, window, cx| {
                let _ = entity.update(cx, |this, cx| this.emit_panel(panel, window, cx));
            })
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                let _ = entity_ax.update(cx, |this, cx| this.emit_panel(panel, window, cx));
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(t.text_md)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(t.text_sm)
                            .text_color(t.text_dim)
                            .child(desc),
                    ),
            )
            .child(icons::render_bytes(CHEVRON_RIGHT_SVG, px(12.), t.text_dim))
            .into_any_element()
    }

    fn render_advanced_toggle(
        &self,
        category: Category,
        count: usize,
        expanded: bool,
        t: ThemeTokens,
        english: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let label = if english { "Advanced" } else { "高级" };
        let count_text = if english {
            format!("{count} items")
        } else {
            format!("{count} 项")
        };
        let entity = cx.entity().downgrade();
        let entity_ax = entity.clone();
        let chevron = if expanded {
            CHEVRON_DOWN_SVG
        } else {
            CHEVRON_RIGHT_SVG
        };
        div()
            .id(SharedString::from(format!(
                "settings-advanced-{}",
                category.id()
            )))
            .accessibility_id(SharedString::from(format!(
                "settings-advanced-{}",
                category.id()
            )))
            .role(Role::Button)
            .aria_label(format!("{label} {count_text}"))
            .aria_expanded(expanded)
            .cursor_pointer()
            .w_full()
            .flex_none()
            .h(px(46.))
            .mt(px(22.))
            .border_t_1()
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .gap(px(8.))
            .hover(move |s| s.bg(t.hover))
            .focus_visible(move |s| s.border_color(t.accent))
            .on_click(move |_, _, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.nav.toggle_advanced(category);
                    cx.notify();
                });
            })
            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                let _ = entity_ax.update(cx, |this, cx| {
                    this.nav.toggle_advanced(category);
                    cx.notify();
                });
            })
            .child(icons::render_bytes(chevron, px(12.), t.text_dim))
            .child(
                div()
                    .text_size(t.text_md)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(label),
            )
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(count_text),
            )
            .into_any_element()
    }

    fn append_setting_group(
        &self,
        out: &mut Vec<AnyElement>,
        specs: impl Iterator<Item = &'static SettingSpec>,
        t: ThemeTokens,
        english: bool,
        cx: &Context<Self>,
    ) {
        let mut last_section: Option<&'static str> = None;
        let mut first = out.is_empty() || (out.len() == 1 && self.has_notice());
        for spec in specs {
            let section_key = spec.section.map(|s| s.en);
            if section_key != last_section {
                last_section = section_key;
                if let Some(sec) = spec.section {
                    out.push(self.render_section_heading(sec.get(english), first, t));
                }
            }
            out.push(self.render_setting_row(spec, t, english, cx));
            first = false;
        }
    }

    fn build_page_items(
        &self,
        t: ThemeTokens,
        english: bool,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut items = Vec::new();
        if let Some(notice) = self.render_notice(t, english) {
            items.push(notice);
        }

        let trimmed = self.query.trim();
        if !trimmed.is_empty() {
            let hits = catalog::search(trimmed, english);
            if hits.is_empty() {
                let empty = if english {
                    format!("No results for \"{trimmed}\"")
                } else {
                    format!("没有找到「{trimmed}」")
                };
                items.push(
                    div()
                        .w_full()
                        .py(px(24.))
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(empty)
                        .into_any_element(),
                );
                return items;
            }
            for (index, hit) in hits.into_iter().enumerate() {
                let entity = cx.entity().downgrade();
                let entity_ax = entity.clone();
                let hit_click = hit.clone();
                let hit_ax = hit.clone();
                let row_id = SharedString::from(format!("settings-hit-{index}"));
                items.push(
                    div()
                        .id(row_id.clone())
                        .accessibility_id(row_id)
                        .role(Role::Button)
                        .aria_label(format!("{} {}", hit.title, hit.breadcrumb))
                        .cursor_pointer()
                        .w_full()
                        .flex_none()
                        .min_h(px(46.))
                        .py(px(7.))
                        .border_b_1()
                        .border_color(t.line)
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .hover(move |s| s.bg(t.hover))
                        .active(move |s| s.bg(t.selected))
                        .focus_visible(move |s| s.border_color(t.accent))
                        .on_click(move |_, window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.activate_search_hit(&hit_click, window, cx);
                            });
                        })
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            let _ = entity_ax.update(cx, |this, cx| {
                                this.activate_search_hit(&hit_ax, window, cx);
                            });
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(hit.title),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(hit.breadcrumb),
                        )
                        .into_any_element(),
                );
            }
            return items;
        }

        let category = self.nav.category;
        if category == Category::Appearance {
            let entity = cx.entity().downgrade();
            items.push(
                preview::appearance_hero(
                    &self.state.preferences,
                    &self.preview_scene,
                    t,
                    english,
                    self.nav.highlighted(SettingId::Theme),
                    move |theme_id, window, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.emit_save(Change::Theme(theme_id.into()), window, cx);
                        });
                    },
                )
                .into_any_element(),
            );
        }

        self.append_setting_group(
            &mut items,
            catalog::rows_for(category, false),
            t,
            english,
            cx,
        );

        if category == Category::General {
            let mut last_section: Option<&'static str> = None;
            for link in catalog::GENERAL_LINKS {
                let sec_key = link.section.en;
                if Some(sec_key) != last_section {
                    last_section = Some(sec_key);
                    items.push(self.render_section_heading(link.section.get(english), false, t));
                }
                items.push(self.render_nav_row(link, t, english, cx));
            }
        }

        let adv_count = catalog::advanced_count(category);
        if adv_count > 0 {
            let expanded = self.nav.advanced_open[category.index()];
            items.push(self.render_advanced_toggle(category, adv_count, expanded, t, english, cx));
            if expanded {
                self.append_setting_group(
                    &mut items,
                    catalog::rows_for(category, true),
                    t,
                    english,
                    cx,
                );
            }
        }

        items
    }

    fn render_scrollbar(&self, t: ThemeTokens) -> impl IntoElement + use<> {
        let scroll = self.scroll.clone();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let view_h = f32::from(bounds.size.height);
                let max_y = f32::from(scroll.max_offset().y);
                let offset_y = f32::from(scroll.offset().y);
                if let Some((top, thumb_h)) = scrollbar_geometry(view_h, max_y, offset_y) {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.top() + px(top)),
                            size(bounds.size.width, px(thumb_h)),
                        ),
                        t.line_strong,
                    ));
                }
            },
        )
        .absolute()
        .right(px(3.))
        .top(px(4.))
        .bottom(px(4.))
        .w(px(4.))
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        sync_window_appearance(window, self.appearance, cx);
        let t = self.appearance.tokens();
        let english = self.appearance.english();
        let sidebar = self.render_sidebar(t, english, window, cx);
        let items = self.build_page_items(t, english, cx);

        div()
            .id("settings-window")
            .size_full()
            .overflow_hidden()
            .flex()
            .bg(t.surface)
            .text_color(t.text)
            .font_family(t.font_ui)
            .text_size(t.text_md)
            .child(sidebar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .bg(t.surface)
                    .child(
                        div()
                            .id("settings-page")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .pt(px(18.))
                            .pb(px(40.))
                            .px(px(24.))
                            .flex()
                            .flex_col()
                            .children(items),
                    )
                    .child(self.render_scrollbar(t)),
            )
    }
}
