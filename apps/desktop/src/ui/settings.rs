//! Standalone Settings window hosting all 7 categories and real subpages.
//!
//! Strictly one-way dependencies (`windows -> settings -> {kit, input, titlebar}`):
//! the host supplies plain owned DTOs ([`SettingsState`]) and receives typed
//! mutations via [`SettingsActions::on_command`].

mod about;
mod catalog;
mod plugins;
mod preview;
mod shortcuts;
mod subpages;
#[cfg(test)]
mod tests;
mod types;

#[cfg(feature = "devtools")]
pub(in crate::ui) use types::SnapshotConfig;
pub(in crate::ui) use types::{
    AboutLink, AboutSnapshot, BundledEntry, Category, GeneralSnapshot, GestureRow, PermissionGroup,
    PluginEntry, PluginPermission, PluginThemeEntry, PluginsSnapshot, PresetEntry, PresetsSnapshot,
    SettingsActions, SettingsCommand, SettingsState, ShortcutConflict, ShortcutRow,
    ShortcutsSnapshot, Subpage,
};

use super::{
    input::{Purpose, SingleLine, forget_window_appearance, sync_window_appearance},
    kit::{
        self, Appearance, BannerTone, Glyph, IconSize, ThemeTokens, UiSize,
        form::{StepAvailability, segmented_bar, stepper, style_segment, toggle},
        icons, scrollbar_geometry,
    },
    titlebar::plain_titlebar,
};
use catalog::{ControlKind, SearchHit, SearchTarget, SettingId, SettingSpec, SubpageLink};
use gpui::{
    AccessibleAction, AnyElement, App, Bounds, Context, Div, Entity, FocusHandle, FontWeight,
    KeyDownEvent, MouseButton, RenderImage, Role, ScrollHandle, SharedString, Stateful,
    Subscription, Task, Window, canvas, div, fill, point, prelude::*, px, size,
};
use iris_data::{
    backup::BackupSections,
    config::{Change, Preferences},
};
use std::{sync::Arc, time::Duration};

const CHEVRON_RIGHT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m6 3.5 4.5 4.5L6 12.5"/></svg>"#;
const CHEVRON_DOWN_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m3.5 6 4.5 4.5L12.5 6"/></svg>"#;

const SIDEBAR_WIDTH: f32 = 184.;
const HIGHLIGHT_DURATION: Duration = Duration::from_millis(1600);

/// Projects persisted [`Preferences`] into the kit [`Appearance`] token model.
pub(crate) fn appearance_from_preferences(
    prefs: &Preferences,
    resolved_english: bool,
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
        .with_english(resolved_english)
        .with_ui_font(Some(&prefs.ui_font))
        .with_mono_font(Some(&prefs.mono_font))
        .with_timeline_curve(prefs.timeline_style == "energy")
}

/// Pure navigation, advanced collapse, and jump/highlight state shared with unit tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct JumpState {
    category: Category,
    subpage: Option<Subpage>,
    advanced_open: [bool; 7],
    highlight: Option<(SettingId, u64)>,
    next_epoch: u64,
}

impl JumpState {
    fn select_category(&mut self, category: Category) {
        self.category = category;
        self.subpage = None;
        self.highlight = None;
    }

    fn open_subpage(&mut self, category: Category, subpage: Option<Subpage>) {
        self.category = category;
        self.subpage = subpage;
        self.highlight = None;
    }

    fn toggle_advanced(&mut self, category: Category) {
        let slot = &mut self.advanced_open[category.index()];
        *slot = !*slot;
    }

    fn jump_to(&mut self, id: SettingId, category: Category, advanced: bool) -> (u64, usize) {
        self.category = category;
        self.subpage = None;
        if advanced {
            self.advanced_open[category.index()] = true;
        }
        self.next_epoch = self.next_epoch.wrapping_add(1);
        let epoch = self.next_epoch;
        self.highlight = Some((id, epoch));
        (epoch, catalog::scroll_slot_for(id, category))
    }

    fn clear_if_epoch(&mut self, epoch: u64) -> bool {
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
    /// Where keys go while no control has the focus.
    focus: FocusHandle,
    search: Entity<SingleLine>,
    _search_watch: Subscription,
    query: String,
    shortcut_search: Entity<SingleLine>,
    _shortcut_search_watch: Subscription,
    shortcut_query: String,
    shortcuts_only_modified: bool,
    recording_shortcut: Option<String>,
    ui_font_input: Entity<SingleLine>,
    mono_font_input: Entity<SingleLine>,
    sub_font_input: Entity<SingleLine>,
    backup_sections: BackupSections,
    confirm_key: Option<String>,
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
        let appearance = appearance_from_preferences(
            &initial.preferences,
            initial.resolved_english,
            initial.alternate_mono,
        );
        sync_window_appearance(window, appearance, cx);
        let english = appearance.english();

        let search = cx.new(|cx| SingleLine::new(Purpose::Search { english }, cx));
        let search_watch = cx.observe_in(&search, window, Self::on_search_changed);

        let shortcut_search = cx.new(|cx| SingleLine::new(Purpose::Search { english }, cx));
        let shortcut_watch =
            cx.observe_in(&shortcut_search, window, Self::on_shortcut_search_changed);

        let ui_init = custom_font_text(&initial.preferences.ui_font);
        let mono_init = custom_font_text(&initial.preferences.mono_font);
        let sub_init = initial.preferences.sub_font.clone();
        let ui_font_input = cx.new(|cx| font_line_entity(english, &ui_init, cx));
        let mono_font_input = cx.new(|cx| font_line_entity(english, &mono_init, cx));
        let sub_font_input = cx.new(|cx| font_line_entity(english, &sub_init, cx));

        let focus = cx.focus_handle();
        window.focus(&focus, cx);

        let preview_scene = preview::build_preview_scene();
        Self {
            state: initial,
            actions,
            appearance,
            nav: JumpState::default(),
            focus,
            search,
            _search_watch: search_watch,
            query: String::new(),
            shortcut_search,
            _shortcut_search_watch: shortcut_watch,
            shortcut_query: String::new(),
            shortcuts_only_modified: false,
            recording_shortcut: None,
            ui_font_input,
            mono_font_input,
            sub_font_input,
            backup_sections: BackupSections::default(),
            confirm_key: None,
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
        let appearance = appearance_from_preferences(
            &state.preferences,
            state.resolved_english,
            state.alternate_mono,
        );
        let english_changed = appearance.english() != self.appearance.english();
        let ui_font_changed = state.preferences.ui_font != self.state.preferences.ui_font;
        let mono_font_changed = state.preferences.mono_font != self.state.preferences.mono_font;
        let sub_font_changed = state.preferences.sub_font != self.state.preferences.sub_font;
        self.state = state;
        self.appearance = appearance;
        sync_window_appearance(window, self.appearance, cx);

        if english_changed {
            let english = self.appearance.english();
            for field in [
                &self.search,
                &self.shortcut_search,
                &self.ui_font_input,
                &self.mono_font_input,
                &self.sub_font_input,
            ] {
                field.update(cx, |input, cx| {
                    input.draft.set_search_english(english);
                    cx.notify();
                });
            }
        }
        if ui_font_changed {
            set_line_if_unfocused(
                &self.ui_font_input,
                &custom_font_text(&self.state.preferences.ui_font),
                window,
                cx,
            );
        }
        if mono_font_changed {
            set_line_if_unfocused(
                &self.mono_font_input,
                &custom_font_text(&self.state.preferences.mono_font),
                window,
                cx,
            );
        }
        if sub_font_changed {
            set_line_if_unfocused(
                &self.sub_font_input,
                &self.state.preferences.sub_font,
                window,
                cx,
            );
        }
        cx.notify();
    }

    pub(in crate::ui) fn select_category(&mut self, category: Category, cx: &mut Context<Self>) {
        self.nav.select_category(category);
        self.recording_shortcut = None;
        self.confirm_key = None;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub(in crate::ui) fn open_subpage(
        &mut self,
        category: Category,
        subpage: Option<Subpage>,
        cx: &mut Context<Self>,
    ) {
        self.nav.open_subpage(category, subpage);
        self.recording_shortcut = None;
        self.confirm_key = None;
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
        config: SnapshotConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nav.open_subpage(config.category, config.subpage);
        self.nav.advanced_open[config.category.index()] = config.advanced;
        let text = config.query.unwrap_or_default();
        self.search.update(cx, |input, cx| {
            input.draft.text = text.clone();
            let end = text.len();
            input.draft.set_selection(end..end);
            input.draft.error = None;
            cx.notify();
        });
        self.query = text;
        self.scroll.set_offset(point(px(0.), px(0.)));
        if config.jump_first
            && let Some(hit) = catalog::search(&self.state, &self.query, self.appearance.english())
                .into_iter()
                .next()
        {
            self.activate_search_hit(&hit, window, cx);
            return;
        }
        cx.notify();
    }

    fn emit(&self, command: SettingsCommand, window: &mut Window, cx: &mut App) {
        (self.actions.on_command)(command, window, cx);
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

    fn on_shortcut_search_changed(
        &mut self,
        search: Entity<SingleLine>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = search.read(cx).draft.text.clone();
        if next == self.shortcut_query {
            return;
        }
        self.shortcut_query = next;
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

    fn activate_search_hit(
        &mut self,
        hit: &SearchHit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &hit.target {
            SearchTarget::Category(category) => {
                self.clear_search(window, cx);
                self.select_category(*category, cx);
            }
            SearchTarget::Subpage { category, subpage } => {
                self.clear_search(window, cx);
                self.open_subpage(*category, Some(subpage.clone()), cx);
            }
            SearchTarget::ShortcutQuery(text) => {
                let q = text.clone();
                self.clear_search(window, cx);
                self.shortcuts_only_modified = false;
                self.shortcut_query = q.clone();
                self.shortcut_search.update(cx, |input, cx| {
                    input.draft.text = q.clone();
                    let end = q.len();
                    input.draft.set_selection(end..end);
                    cx.notify();
                });
                self.select_category(Category::Shortcuts, cx);
            }
            SearchTarget::Setting {
                id,
                category,
                advanced,
            } => {
                self.clear_search(window, cx);
                let (epoch, mut slot) = self.nav.jump_to(*id, *category, *advanced);
                if self.has_notice() {
                    slot += 1;
                }
                self.scroll.scroll_to_item(slot);
                self._highlight_task = Some(cx.spawn(async move |weak, cx| {
                    cx.background_executor().timer(HIGHLIGHT_DURATION).await;
                    let _ = weak.update(cx, |this, cx| {
                        if this.nav.clear_if_epoch(epoch) {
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
                if let Some(hit) =
                    catalog::search(&self.state, &self.query, self.appearance.english())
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

    fn handle_root_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if shortcuts::handle_recorder_key(self, event, window, cx) {
            return;
        }
        let stroke = &event.keystroke;
        if stroke.key == "w" && stroke.modifiers == gpui::Modifiers::secondary_key(cx) {
            window.prevent_default();
            cx.stop_propagation();
            self.close(window, cx);
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.forget_appearance(window, cx);
        window.remove_window();
    }

    fn has_notice(&self) -> bool {
        self.state.notice.is_some() || !self.state.persisted
    }

    fn submit_font_input(&self, id: SettingId, window: &mut Window, cx: &mut App) {
        let raw = match id {
            SettingId::UiFont => self.ui_font_input.read(cx).draft.text.trim().to_owned(),
            SettingId::MonoFont => self.mono_font_input.read(cx).draft.text.trim().to_owned(),
            SettingId::SubFont => self.sub_font_input.read(cx).draft.text.trim().to_owned(),
            _ => return,
        };
        let change = match id {
            SettingId::UiFont => Change::UiFont(if raw.is_empty() { "iris".into() } else { raw }),
            SettingId::MonoFont => {
                Change::MonoFont(if raw.is_empty() { "iris".into() } else { raw })
            }
            SettingId::SubFont => Change::SubFont(raw),
            _ => return,
        };
        self.emit(SettingsCommand::Save(change), window, cx);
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
            .mx(px(8.))
            .mb(px(12.))
            .min_h(px(30.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(t.r_sm)
            .bg(t.surface)
            .border_1()
            .border_color(if search_focused { t.accent } else { t.line })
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
                Category::Tracks => Glyph::Subtitles,
                Category::Shortcuts => Glyph::Command,
                Category::Plugins => Glyph::Puzzle,
                Category::About => Glyph::Info,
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
                .h(px(32.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(t.r_sm)
                .border_1()
                .border_color(gpui::rgba(0))
                .text_size(t.text_md)
                .when(active, |d| d.bg(t.selected).text_color(t.text))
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
            .py(px(12.))
            .flex()
            .flex_col()
            .child(search_box)
            .child(
                div()
                    .px(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(category_rows),
            )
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
        let bg = match tone {
            BannerTone::Danger => t.danger_tint,
            BannerTone::Info | BannerTone::Accent => t.bg,
        };
        Some(
            div()
                .w_full()
                .flex_none()
                .mb(px(16.))
                .px(px(12.))
                .py(px(8.))
                .rounded(t.r_sm)
                .bg(bg)
                .child(kit::status_banner("settings-notice", msg, tone, t))
                .into_any_element(),
        )
    }

    fn render_page_title(&self, title: &str, t: ThemeTokens) -> AnyElement {
        div()
            .w_full()
            .flex_none()
            .mb(px(16.))
            .text_size(page_title_size(t))
            .text_color(t.text)
            .child(title.to_owned())
            .into_any_element()
    }

    pub(super) fn render_section_heading(
        &self,
        title: &str,
        first: bool,
        t: ThemeTokens,
    ) -> AnyElement {
        div()
            .w_full()
            .flex_none()
            .when(!first, |d| d.mt(px(24.)))
            .mb(px(4.))
            .text_size(t.text_sm)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.text_dim)
            .child(title.to_owned())
            .into_any_element()
    }

    pub(super) fn render_action_row(
        &self,
        id: &str,
        title: &str,
        desc: Option<&str>,
        trailing: AnyElement,
        t: ThemeTokens,
    ) -> AnyElement {
        div()
            .id(SharedString::from(id.to_owned()))
            .w_full()
            .flex_none()
            .min_h(px(40.))
            .py(px(8.))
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
                            .text_color(t.text)
                            .child(title.to_owned()),
                    )
                    .when_some(desc.filter(|d| !d.is_empty()), |d, text| {
                        d.child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(text.to_owned()),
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
                    .child(trailing),
            )
            .into_any_element()
    }

    fn render_setting_row(
        &self,
        spec: &'static SettingSpec,
        t: ThemeTokens,
        english: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let prefs = &self.state.preferences;
        let highlighted = self.nav.highlighted(spec.id);
        let title = spec.title.get(english);
        let desc = spec.desc.map(|d| d.get(english));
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
                                this.emit(SettingsCommand::Save(change.clone()), window, cx);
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
                                                this.emit(
                                                    SettingsCommand::Save(change.clone()),
                                                    window,
                                                    cx,
                                                );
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
                                                    this.emit(
                                                        SettingsCommand::Save(change.clone()),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        },
                                    )
                            })
                            .child(label);
                        style_segment(base, active, disabled, t)
                            .flex_none()
                            .h(t.control_h_md)
                            .px(px(11.))
                    }))
                    .into_any_element()
            }
            ControlKind::Stepper {
                min,
                max,
                step,
                unit,
                decimals,
            } => {
                let current = catalog::stepper_value(spec.id, prefs);
                let display = format!("{current:.decimals$}{unit}");
                let steps = StepAvailability::between(current, min, max);
                let id = spec.id;
                let e_dec = cx.entity().downgrade();
                let e_inc = e_dec.clone();
                stepper(
                    SharedString::from(format!("settings-step-dec-{}", id.id())),
                    SharedString::from(format!("settings-step-inc-{}", id.id())),
                    if english {
                        format!("Decrease {title}")
                    } else {
                        format!("减小{title}")
                    },
                    if english {
                        format!("Increase {title}")
                    } else {
                        format!("增大{title}")
                    },
                    display,
                    steps,
                    t,
                    move |window, cx| {
                        if let Some(change) = catalog::change_for_stepper(id, current - step) {
                            let _ = e_dec.update(cx, |this, cx| {
                                this.emit(SettingsCommand::Save(change.clone()), window, cx);
                            });
                        }
                    },
                    move |window, cx| {
                        if let Some(change) = catalog::change_for_stepper(id, current + step) {
                            let _ = e_inc.update(cx, |this, cx| {
                                this.emit(SettingsCommand::Save(change.clone()), window, cx);
                            });
                        }
                    },
                )
                .into_any_element()
            }
            ControlKind::FontWithPreset {
                placeholder_zh,
                placeholder_en,
            } => {
                let current_val = match spec.id {
                    SettingId::UiFont => prefs.ui_font.as_str(),
                    _ => prefs.mono_font.as_str(),
                };
                let input = match spec.id {
                    SettingId::UiFont => self.ui_font_input.clone(),
                    _ => self.mono_font_input.clone(),
                };
                let is_system = current_val == "system";
                let is_iris = current_val == "iris";
                let no_alt =
                    spec.id == SettingId::MonoFont && !self.appearance.has_alternate_mono();
                let id = spec.id;
                let e_seg = cx.entity().downgrade();
                let seg = segmented_bar(t)
                    .id(SharedString::from(format!("settings-font-seg-{}", id.id())))
                    .flex_none()
                    .role(Role::Group)
                    .aria_label(title)
                    .children(
                        [
                            ("Iris", 0usize, is_iris, false),
                            (
                                if english { "System" } else { "系统" },
                                1usize,
                                is_system,
                                no_alt,
                            ),
                        ]
                        .into_iter()
                        .map(|(label, idx, active, disabled)| {
                            let seg_id =
                                SharedString::from(format!("settings-font-{}-{idx}", id.id()));
                            let e1 = e_seg.clone();
                            let e2 = e_seg.clone();
                            let base = div()
                                .id(seg_id.clone())
                                .accessibility_id(seg_id)
                                .role(Role::Button)
                                .aria_label(label)
                                .aria_selected(active)
                                .when(!disabled, |d| {
                                    d.on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(move |_, window, cx| {
                                        if !active
                                            && let Some(change) =
                                                catalog::change_for_segment(id, idx)
                                        {
                                            let _ = e1.update(cx, |this, cx| {
                                                this.emit(
                                                    SettingsCommand::Save(change.clone()),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    })
                                    .on_a11y_action(
                                        AccessibleAction::Click,
                                        move |_, window, cx| {
                                            if !active
                                                && let Some(change) =
                                                    catalog::change_for_segment(id, idx)
                                            {
                                                let _ = e2.update(cx, |this, cx| {
                                                    this.emit(
                                                        SettingsCommand::Save(change.clone()),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        },
                                    )
                                })
                                .child(label);
                            style_segment(base, active, disabled, t)
                                .flex_none()
                                .h(t.control_h_md)
                                .px(px(10.))
                        }),
                    );
                let box_el = self.render_font_input(
                    id,
                    input,
                    if english {
                        placeholder_en
                    } else {
                        placeholder_zh
                    },
                    t,
                    english,
                    window,
                    cx,
                );
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(seg)
                    .child(box_el)
                    .into_any_element()
            }
            ControlKind::FontOnly {
                placeholder_zh,
                placeholder_en,
            } => self
                .render_font_input(
                    spec.id,
                    self.sub_font_input.clone(),
                    if english {
                        placeholder_en
                    } else {
                        placeholder_zh
                    },
                    t,
                    english,
                    window,
                    cx,
                )
                .into_any_element(),
            ControlKind::FolderPicker => {
                let e_pick = cx.entity().downgrade();
                let e_rev = e_pick.clone();
                let e_ask = e_pick.clone();
                let has_dir = !prefs.screenshot_dir.is_empty();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(has_dir, |d| {
                        d.child(
                            kit::Button::secondary(
                                "settings-shot-dir-reveal",
                                if english { "Reveal" } else { "打开目录" },
                                t,
                            )
                            .h(t.control_h_md)
                            .on_press(move |window, cx| {
                                let _ = e_rev.update(cx, |this, cx| {
                                    this.emit(SettingsCommand::RevealScreenshotDir, window, cx);
                                });
                            }),
                        )
                        .child(
                            kit::Button::secondary(
                                "settings-shot-dir-ask",
                                if english {
                                    "Ask each time"
                                } else {
                                    "每次询问"
                                },
                                t,
                            )
                            .h(t.control_h_md)
                            .on_press(move |window, cx| {
                                let _ = e_ask.update(cx, |this, cx| {
                                    this.emit(
                                        SettingsCommand::Save(Change::ScreenshotDir(String::new())),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                        )
                    })
                    .child(
                        kit::Button::secondary(
                            "settings-shot-dir-pick",
                            if english {
                                "Choose folder"
                            } else {
                                "选择目录"
                            },
                            t,
                        )
                        .h(t.control_h_md)
                        .on_press(move |window, cx| {
                            let _ = e_pick.update(cx, |this, cx| {
                                this.emit(SettingsCommand::PickScreenshotDir, window, cx);
                            });
                        }),
                    )
                    .into_any_element()
            }
        };

        let effective_desc: Option<SharedString> = if spec.id == SettingId::ScreenshotDir {
            if prefs.screenshot_dir.is_empty() {
                Some(
                    if english {
                        "Ask each time when saving"
                    } else {
                        "每次保存时选择目录"
                    }
                    .into(),
                )
            } else {
                Some(prefs.screenshot_dir.clone().into())
            }
        } else {
            desc.map(Into::into)
        };

        div()
            .id(SharedString::from(format!("settings-row-{}", spec.id.id())))
            .relative()
            .w_full()
            .flex_none()
            .min_h(px(40.))
            .py(px(8.))
            .when(highlighted, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(-10.))
                        .right(px(-10.))
                        .rounded(t.r_sm)
                        .bg(t.accent_tint),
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
                    .child(div().text_size(t.text_md).text_color(t.text).child(title))
                    .when_some(effective_desc, |d, text| {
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
                    .max_w_full()
                    .child(control),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_font_input(
        &self,
        id: SettingId,
        input: Entity<SingleLine>,
        placeholder: &'static str,
        t: ThemeTokens,
        english: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let focused = input.read(cx).focus.is_focused(window);
        let show_ph = {
            let d = &input.read(cx).draft;
            d.text.is_empty() && d.mark.is_none()
        };
        let e_key = cx.entity().downgrade();
        let e_apply = e_key.clone();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .w(px(184.))
                    .min_h(t.control_h_md)
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(t.r_sm)
                    .bg(t.bg)
                    .border_1()
                    .border_color(if focused { t.accent } else { t.line_strong })
                    .on_key_down(move |ev, window, cx| {
                        if ev.keystroke.key == "enter" {
                            let _ = e_key.update(cx, |this, cx| {
                                this.submit_font_input(id, window, cx);
                            });
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    })
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .when(show_ph, |d| {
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
                            .child(input),
                    ),
            )
            .child(
                kit::Button::secondary(
                    SharedString::from(format!("settings-font-apply-{}", id.id())),
                    if english { "Apply" } else { "应用" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = e_apply.update(cx, |this, cx| {
                        this.submit_font_input(id, window, cx);
                    });
                }),
            )
    }

    fn render_subpage_link_row(
        &self,
        link: &'static SubpageLink,
        t: ThemeTokens,
        english: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let title = link.title.get(english);
        let desc = link.desc.map(|d| d.get(english));
        let cat = link.category;
        let kind = link.subpage_kind;
        let id = SharedString::from(format!("settings-{}", kind.id()));
        let entity = cx.entity().downgrade();
        let entity_ax = entity.clone();
        div()
            .id(id.clone())
            .accessibility_id(id)
            .role(Role::Button)
            .aria_label(title)
            .when_some(desc, |d, text| d.aria_description(text))
            .map(|row| row_wash(row, t))
            .cursor_pointer()
            .w_full()
            .flex_none()
            .min_h(px(40.))
            .py(px(8.))
            .flex()
            .items_center()
            .gap(px(12.))
            .focus_visible(move |s| s.border_color(t.accent))
            .on_click(move |_, _, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.open_subpage(cat, Some(kind.to_subpage()), cx);
                });
            })
            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                let _ = entity_ax.update(cx, |this, cx| {
                    this.open_subpage(cat, Some(kind.to_subpage()), cx);
                });
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(t.text_md).text_color(t.text).child(title))
                    .when_some(desc, |d, text| {
                        d.child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(text),
                        )
                    }),
            )
            .child(icons::render_bytes(CHEVRON_RIGHT_SVG, px(12.), t.text_dim))
            .into_any_element()
    }

    fn render_gesture_rows(
        &self,
        out: &mut Vec<AnyElement>,
        t: ThemeTokens,
        english: bool,
        cx: &Context<Self>,
    ) {
        if self.state.gestures.is_empty() {
            return;
        }
        out.push(self.render_section_heading(
            if english {
                "Mouse & Gestures"
            } else {
                "鼠标与手势"
            },
            false,
            t,
        ));
        for (gi, g) in self.state.gestures.iter().enumerate() {
            let label = if english {
                g.label_en.clone()
            } else {
                g.label_zh.clone()
            };
            let current = g.value.as_str();
            let content = g.content.clone();
            let slot = g.slot.clone();
            let e_seg = cx.entity().downgrade();
            let control = segmented_bar(t)
                .id(SharedString::from(format!("settings-gesture-{gi}")))
                .flex_none()
                .role(Role::Group)
                .aria_label(label.clone())
                .children(g.options.iter().enumerate().map(|(oi, (act_id, zh, en))| {
                    let active = act_id == current;
                    let opt_label = if english { en.clone() } else { zh.clone() };
                    let next_action = (!act_id.is_empty()).then(|| act_id.clone());
                    let next_ax = next_action.clone();
                    let c1 = content.clone();
                    let s1 = slot.clone();
                    let c2 = content.clone();
                    let s2 = slot.clone();
                    let e1 = e_seg.clone();
                    let e2 = e_seg.clone();
                    let seg_id = SharedString::from(format!("settings-gesture-{gi}-{oi}"));
                    let base = div()
                        .id(seg_id.clone())
                        .accessibility_id(seg_id)
                        .role(Role::Button)
                        .aria_label(opt_label.clone())
                        .aria_selected(active)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            if !active {
                                let _ = e1.update(cx, |this, cx| {
                                    this.emit(
                                        SettingsCommand::SetGesture {
                                            content: c1.clone(),
                                            slot: s1.clone(),
                                            action: next_action.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                });
                            }
                        })
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            if !active {
                                let _ = e2.update(cx, |this, cx| {
                                    this.emit(
                                        SettingsCommand::SetGesture {
                                            content: c2.clone(),
                                            slot: s2.clone(),
                                            action: next_ax.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                });
                            }
                        })
                        .child(opt_label);
                    style_segment(base, active, false, t).flex_none().px(px(9.))
                }))
                .into_any_element();
            out.push(self.render_action_row(
                &format!("settings-gesture-row-{gi}"),
                &label,
                None,
                control,
                t,
            ));
        }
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
            .map(|row| row_wash(row, t))
            .cursor_pointer()
            .w_full()
            .flex_none()
            .h(px(40.))
            .mt(px(24.))
            .flex()
            .items_center()
            .gap(px(8.))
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
        window: &Window,
        cx: &Context<Self>,
    ) {
        let mut last_section: Option<&'static str> = None;
        let mut first = out.len() == 1 + usize::from(self.has_notice());
        for spec in specs {
            let section_key = spec.section.map(|s| s.en);
            if section_key != last_section {
                last_section = section_key;
                // The page title already says what a section of the same name holds.
                if let Some(sec) = spec
                    .section
                    .filter(|sec| sec.en != self.nav.category.label(true))
                {
                    out.push(self.render_section_heading(sec.get(english), first, t));
                }
            }
            out.push(self.render_setting_row(spec, t, english, window, cx));
            first = false;
        }
    }

    fn build_page_items(
        &self,
        t: ThemeTokens,
        english: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut items = Vec::new();
        if let Some(notice) = self.render_notice(t, english) {
            items.push(notice);
        }

        let trimmed = self.query.trim();
        if !trimmed.is_empty() {
            let hits = catalog::search(&self.state, trimmed, english);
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
                        .map(|row| row_wash(row, t))
                        .cursor_pointer()
                        .w_full()
                        .flex_none()
                        .min_h(px(40.))
                        .py(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(12.))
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

        if let Some(sub) = &self.nav.subpage {
            let parent = sub.parent();
            let title = sub.label(english, &self.state.plugins.plugins);
            items.push(subpages::render_back_header(
                sub, parent, title, t, english, cx,
            ));
            let body = match sub {
                Subpage::Account => subpages::render_account(self, t, english, cx),
                Subpage::Files => subpages::render_files(self, t, english, cx),
                Subpage::Backup => subpages::render_backup(self, t, english, cx),
                Subpage::History => subpages::render_history(self, t, english, cx),
                Subpage::Presets => subpages::render_presets(self, t, english, cx),
                Subpage::PluginPerms => plugins::render_plugin_perms(self, t, english),
                Subpage::PluginAdd => plugins::render_plugin_add(self, t, english, cx),
                Subpage::PluginDetail(id) => {
                    plugins::render_plugin_detail(self, id, t, english, cx)
                }
            };
            items.extend(body);
            return items;
        }

        let category = self.nav.category;
        items.push(self.render_page_title(category.label(english), t));
        match category {
            Category::Shortcuts => {
                items.extend(shortcuts::render_shortcuts_page(
                    self, t, english, window, cx,
                ));
                return items;
            }
            Category::Plugins => {
                items.extend(plugins::render_plugins_page(
                    self,
                    CHEVRON_RIGHT_SVG,
                    t,
                    english,
                    cx,
                ));
                return items;
            }
            Category::About => {
                items.extend(about::render_about_page(
                    self,
                    CHEVRON_RIGHT_SVG,
                    t,
                    english,
                    cx,
                ));
                return items;
            }
            Category::Appearance => {
                let entity = cx.entity().downgrade();
                items.push(
                    preview::appearance_hero(
                        &self.state.preferences,
                        &self.state.plugin_themes,
                        &self.preview_scene,
                        t,
                        english,
                        self.nav.highlighted(SettingId::Theme),
                        move |theme_id, window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.emit(
                                    SettingsCommand::Save(Change::Theme(theme_id)),
                                    window,
                                    cx,
                                );
                            });
                        },
                    )
                    .into_any_element(),
                );
            }
            Category::Tracks => {
                items.push(
                    preview::subtitle_preview(
                        &self.state.preferences,
                        &self.preview_scene,
                        t,
                        english,
                    )
                    .into_any_element(),
                );
            }
            Category::General | Category::Playback => {}
        }

        self.append_setting_group(
            &mut items,
            catalog::rows_for(category, false),
            t,
            english,
            window,
            cx,
        );

        if category == Category::Appearance {
            items.push(self.render_subpage_link_row(
                &catalog::APPEARANCE_PRESETS_LINK,
                t,
                english,
                cx,
            ));
        }

        if category == Category::General {
            let mut last_section: Option<&'static str> = None;
            for link in catalog::GENERAL_SUBPAGE_LINKS {
                let sec_key = link.section.map(|s| s.en);
                if sec_key != last_section {
                    last_section = sec_key;
                    if let Some(sec) = link.section {
                        items.push(self.render_section_heading(sec.get(english), false, t));
                    }
                }
                items.push(self.render_subpage_link_row(link, t, english, cx));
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
                    window,
                    cx,
                );
                if category == Category::Playback {
                    self.render_gesture_rows(&mut items, t, english, cx);
                }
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

/// The one large line that names a settings page.
pub(super) fn page_title_size(t: ThemeTokens) -> gpui::Pixels {
    px((f32::from(t.text_md) * 1.7).round())
}

/// Hover and press fill of a clickable row. It reaches past the text on both
/// sides while the row's lines stay aligned with the page. Call it before
/// adding the row's own children, which paint above it.
pub(super) fn row_wash(row: Stateful<Div>, t: ThemeTokens) -> Stateful<Div> {
    const GROUP: &str = "settings-row";
    row.group(GROUP).relative().child(
        div()
            .id("row-wash")
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(-10.))
            .right(px(-10.))
            .rounded(t.r_sm)
            .group_hover(GROUP, move |s| s.bg(t.hover))
            .group_active(GROUP, move |s| s.bg(t.selected)),
    )
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        sync_window_appearance(window, self.appearance, cx);
        let t = self.appearance.tokens();
        let english = self.appearance.english();
        let sidebar = self.render_sidebar(t, english, window, cx);
        let items = self.build_page_items(t, english, window, cx);
        let weak = cx.weak_entity();
        let titlebar = plain_titlebar(
            self.appearance.label("设置", "Settings"),
            None,
            None,
            self.appearance,
            window,
            move |window, cx| {
                let _ = weak.update(cx, |view, cx| view.close(window, cx));
            },
        );

        div()
            .id("settings-window")
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(t.surface)
            .text_color(t.text)
            .font_family(SharedString::from(
                self.appearance.ui_font_name().to_owned(),
            ))
            .text_size(t.text_md)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::handle_root_key))
            .children(titlebar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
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
                                    .pt(px(24.))
                                    .pb(px(48.))
                                    .px(px(32.))
                                    .flex()
                                    .flex_col()
                                    .children(items),
                            )
                            .child(self.render_scrollbar(t)),
                    ),
            )
    }
}

fn custom_font_text(raw: &str) -> String {
    if matches!(raw, "iris" | "system") {
        String::new()
    } else {
        raw.to_owned()
    }
}

fn font_line_entity(english: bool, initial: &str, cx: &mut Context<SingleLine>) -> SingleLine {
    let mut line = SingleLine::new(Purpose::Search { english }, cx);
    line.draft.text = initial.to_owned();
    let end = line.draft.text.len();
    line.draft.set_selection(end..end);
    line
}

fn set_line_if_unfocused(entity: &Entity<SingleLine>, value: &str, window: &Window, cx: &mut App) {
    entity.update(cx, |input, cx| {
        if input.focus.is_focused(window) || input.draft.text == value {
            return;
        }
        input.draft.text = value.to_owned();
        let end = input.draft.text.len();
        input.draft.set_selection(end..end);
        input.draft.mark = None;
        input.draft.error = None;
        window.notify_text_input_changed(&input.focus);
        cx.notify();
    });
}
