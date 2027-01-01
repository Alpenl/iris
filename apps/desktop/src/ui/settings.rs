//! Standalone Settings window hosting all 7 categories and real subpages.
//!
//! Strictly one-way dependencies (`windows -> settings -> {kit, input, titlebar}`):
//! the host supplies plain owned DTOs ([`SettingsState`]) and receives typed
//! mutations via [`SettingsActions::on_command`].

mod about;
pub(in crate::ui) mod catalog;
mod navigation;
mod plugins;
mod preview;
#[cfg(feature = "devtools")]
mod probe;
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
    SettingsActions, SettingsCommand, SettingsState, ShortcutReview, ShortcutRow,
    ShortcutsSnapshot, Subpage,
};

use super::{
    input::{InlineField, SingleLine, forget_window_appearance, sync_window_appearance},
    kit::{
        self, Appearance, BannerTone, Glyph, IconSize, ThemeTokens, UiSize,
        form::{StepAvailability, segmented_bar, stepper, style_segment, toggle},
        icons, scrollbar_geometry,
    },
    titlebar::plain_titlebar,
};
use crate::platform::window_placement as native;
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
use navigation::Region;
use std::{sync::Arc, time::Duration};

const CHEVRON_RIGHT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m6 3.5 4.5 4.5L6 12.5"/></svg>"#;
const CHEVRON_DOWN_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m3.5 6 4.5 4.5L12.5 6"/></svg>"#;

const SIDEBAR_WIDTH: f32 = 184.;
const HIGHLIGHT_DURATION: Duration = Duration::from_millis(1600);

fn unavailable_setting(id: SettingId, can_pin: bool, english: bool) -> Option<&'static str> {
    (id == SettingId::AlwaysOnTopMode && !can_pin)
        .then(|| native::Failure::PinUnsupported.message(english))
}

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
        self.open_subpage(category, None);
    }

    fn open_subpage(&mut self, category: Category, subpage: Option<Subpage>) {
        self.category = category;
        self.subpage = subpage;
        self.highlight = None;
    }

    fn toggle_advanced(&mut self, category: Category) {
        self.advanced_open[category.index()] ^= true;
    }

    fn jump_to(&mut self, id: SettingId, category: Category, advanced: bool) -> (u64, usize) {
        self.open_subpage(category, None);
        self.advanced_open[category.index()] |= advanced;
        self.next_epoch = self.next_epoch.wrapping_add(1);
        self.highlight = Some((id, self.next_epoch));
        (self.next_epoch, catalog::scroll_slot_for(id, category))
    }

    fn open_gestures(&mut self) -> usize {
        self.open_subpage(Category::Playback, None);
        self.advanced_open[Category::Playback.index()] = true;
        catalog::gestures_scroll_slot()
    }

    fn clear_if_epoch(&mut self, epoch: u64) -> bool {
        let matches = self.highlight.is_some_and(|(_, active)| active == epoch);
        if matches {
            self.highlight = None;
        }
        matches
    }

    fn highlighted(&self, id: SettingId) -> bool {
        self.highlight.is_some_and(|(active, _)| active == id)
    }
}

fn valid_recording_target(
    state: &SettingsState,
    nav: &JumpState,
    shortcut_query: &str,
    only_modified: bool,
    target_id: &str,
) -> bool {
    nav.category == Category::Shortcuts
        && nav.subpage.is_none()
        && state.shortcuts.review.is_none()
        && state.shortcuts.rows.iter().any(|row| {
            row.id == target_id
                && (!only_modified || row.customized)
                && catalog::shortcut_row_matches(row, shortcut_query)
        })
}

fn valid_confirm_key(state: &SettingsState, key: &str) -> bool {
    match key {
        "shortcuts-reset-all" => state.shortcuts.can_reset_all,
        "prune-missing" => state.persisted,
        "clear-recent" => state.persisted && state.general.recent_count > 0,
        "clear-progress" => state.persisted && state.general.progress_count > 0,
        _ if let Some(pid) = key.strip_prefix("uninstall:") => state
            .plugins
            .plugins
            .iter()
            .any(|p| p.id == pid && p.can_uninstall),
        _ if let Some(pid) = key.strip_prefix("preset-del:") => state
            .presets
            .items
            .iter()
            .any(|p| p.id == pid && p.deletable),
        _ => false,
    }
}

pub(in crate::ui) struct SettingsWindow {
    state: SettingsState,
    actions: SettingsActions,
    appearance: Appearance,
    nav: JumpState,
    /// Where keys go while no control has the focus.
    focus: FocusHandle,
    categories_focus: FocusHandle,
    page_focus: FocusHandle,
    row_focus: Vec<FocusHandle>,
    last_focus: Option<gpui::WeakFocusHandle>,
    focus_after_jump: Option<usize>,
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
        crate::platform::window_placement::align_lights(
            window,
            appearance.tokens().titlebar_h.into(),
        );
        cx.observe_window_bounds(window, |view, window, _| {
            crate::platform::window_placement::align_lights(
                window,
                view.appearance.tokens().titlebar_h.into(),
            );
        })
        .detach();
        let english = appearance.english();

        let [search, shortcut_search] = [InlineField::Settings, InlineField::Shortcuts]
            .map(|field| cx.new(|cx| SingleLine::inline(field, english, 0, cx)));
        let search_watch = cx.observe_in(&search, window, Self::on_search_changed);
        let shortcut_watch =
            cx.observe_in(&shortcut_search, window, Self::on_shortcut_search_changed);
        let [ui_font_input, mono_font_input, sub_font_input] = [
            (
                InlineField::InterfaceFont,
                custom_font_text(&initial.preferences.ui_font),
            ),
            (
                InlineField::MonospaceFont,
                custom_font_text(&initial.preferences.mono_font),
            ),
            (
                InlineField::SubtitleFont,
                initial.preferences.sub_font.clone(),
            ),
        ]
        .map(|(field, init)| cx.new(|cx| font_line_entity(field, english, &init, cx)));

        let focus = cx.focus_handle();
        cx.on_focus_lost(window, Self::restore_focus).detach();
        window.focus(&focus, cx);

        let preview_scene = preview::build_preview_scene();
        Self {
            state: initial,
            actions,
            appearance,
            nav: JumpState::default(),
            focus,
            categories_focus: cx.focus_handle(),
            page_focus: cx.focus_handle(),
            row_focus: Vec::new(),
            last_focus: None,
            focus_after_jump: None,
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
        let fonts_changed = [
            state.preferences.ui_font != self.state.preferences.ui_font,
            state.preferences.mono_font != self.state.preferences.mono_font,
            state.preferences.sub_font != self.state.preferences.sub_font,
        ];
        // The result of an action far down the page is displayed in row 0.
        // Preserve focus and avoid scrolling on repeated snapshot refreshes.
        if state.notice.is_some() && state.notice != self.state.notice {
            self.scroll.scroll_to_item(0);
        }
        if state.shortcuts.scope != self.state.shortcuts.scope
            || state.shortcuts.scheme != self.state.shortcuts.scheme
            || state.shortcuts.rows != self.state.shortcuts.rows
        {
            self.recording_shortcut = None;
            if self.confirm_key.as_deref() == Some("shortcuts-reset-all") {
                self.confirm_key = None;
            }
        }
        let review_changed = self.state.shortcuts.review != state.shortcuts.review;
        self.state = state;
        if review_changed
            && self.nav.category == Category::Shortcuts
            && self.query.is_empty()
            && self.state.notice.is_none()
        {
            let slot = usize::from(self.has_notice());
            self.scroll.scroll_to_item(slot);
            self.focus_after_jump = Some(slot);
            window.focus(&self.page_focus, cx);
        }
        self.appearance = appearance;
        sync_window_appearance(window, self.appearance, cx);
        crate::platform::window_placement::align_lights(
            window,
            appearance.tokens().titlebar_h.into(),
        );

        if english_changed {
            let english = self.appearance.english();
            for field in self.text_inputs() {
                field.update(cx, |input, cx| {
                    input.draft.set_inline_english(english);
                    cx.notify();
                });
            }
        }
        let ui_text = custom_font_text(&self.state.preferences.ui_font);
        let mono_text = custom_font_text(&self.state.preferences.mono_font);
        for (changed, field, value) in [
            (fonts_changed[0], &self.ui_font_input, ui_text.as_str()),
            (fonts_changed[1], &self.mono_font_input, mono_text.as_str()),
            (
                fonts_changed[2],
                &self.sub_font_input,
                self.state.preferences.sub_font.as_str(),
            ),
        ] {
            if changed {
                set_line_if_unfocused(field, value, window, cx);
            }
        }
        self.reconcile_ephemeral();
        cx.notify();
    }

    pub(super) fn reconcile_ephemeral(&mut self) {
        if let Some(target) = self.recording_shortcut.as_deref()
            && !valid_recording_target(
                &self.state,
                &self.nav,
                &self.shortcut_query,
                self.shortcuts_only_modified,
                target,
            )
        {
            self.recording_shortcut = None;
        }
        if let Some(key) = self.confirm_key.as_deref()
            && !valid_confirm_key(&self.state, key)
        {
            self.confirm_key = None;
        }
    }

    fn text_inputs(&self) -> [&Entity<SingleLine>; 5] {
        [
            &self.search,
            &self.shortcut_search,
            &self.ui_font_input,
            &self.mono_font_input,
            &self.sub_font_input,
        ]
    }

    fn focused_input<'a>(&self, window: &Window, cx: &'a App) -> Option<&'a SingleLine> {
        self.text_inputs()
            .into_iter()
            .map(|field| field.read(cx))
            .find(|field| field.focus.is_focused(window))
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

    pub(in crate::ui) fn backup_selection(&self) -> Option<BackupSections> {
        (self.nav.subpage == Some(Subpage::Backup) && self.query.is_empty())
            .then_some(self.backup_sections)
    }

    pub(in crate::ui) fn is_recording_shortcut(&self) -> bool {
        self.recording_shortcut.is_some()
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
        self.search
            .update(cx, |input, cx| reset_line_text(input, text.clone(), cx));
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
        let draft = &search.read(cx).draft;
        if draft.mark.is_some() || draft.error.is_some() || draft.text == self.query {
            return;
        }
        self.query.clone_from(&draft.text);
        self.recording_shortcut = None;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn on_shortcut_search_changed(
        &mut self,
        search: Entity<SingleLine>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = &search.read(cx).draft;
        if draft.mark.is_some() || draft.error.is_some() || draft.text == self.shortcut_query {
            return;
        }
        self.shortcut_query.clone_from(&draft.text);
        self.reconcile_ephemeral();
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = &self.search.read(cx).draft;
        if draft.mark.is_some()
            || (self.query.is_empty() && draft.text.is_empty() && draft.error.is_none())
        {
            return;
        }
        self.query.clear();
        self.search.update(cx, |input, cx| {
            reset_line_text(input, String::new(), cx);
            window.notify_text_input_changed(&input.focus);
        });
        self.scroll.set_offset(point(px(0.), px(0.)));
        if window.focused(cx).is_none() {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn activate_search_hit(
        &mut self,
        hit: &SearchHit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search = self.search.read(cx);
        if search.draft.mark.is_some()
            || search.draft.error.is_some()
            || search.draft.text != self.query
            || !catalog::search(&self.state, &self.query, self.appearance.english()).contains(hit)
        {
            return;
        }
        self.clear_search(window, cx);
        let mut focus_slot = 0;
        match &hit.target {
            SearchTarget::Local(action) => {
                window.focus(&self.search.read(cx).focus.clone(), cx);
                if let Some(command) = action.command(&self.state) {
                    self.emit(command, window, cx);
                }
                return;
            }
            SearchTarget::Category(category) => {
                self.select_category(*category, cx);
            }
            SearchTarget::Gestures => {
                let mut slot = self.nav.open_gestures();
                if self.has_notice() {
                    slot += 1;
                }
                focus_slot = slot;
                cx.notify();
            }
            SearchTarget::Subpage { category, subpage } => {
                self.open_subpage(*category, Some(subpage.clone()), cx);
            }
            SearchTarget::ShortcutQuery(text) => {
                let q = text.clone();
                self.shortcuts_only_modified = false;
                self.shortcut_query = q.clone();
                let focus = self.shortcut_search.read(cx).focus.clone();
                self.shortcut_search
                    .update(cx, |input, cx| reset_line_text(input, q, cx));
                self.select_category(Category::Shortcuts, cx);
                window.focus(&focus, cx);
                return;
            }
            SearchTarget::Setting {
                id,
                category,
                advanced,
            } => {
                let (epoch, mut slot) = self.nav.jump_to(*id, *category, *advanced);
                if self.has_notice() {
                    slot += 1;
                }
                focus_slot = slot;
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
        self.scroll.scroll_to_item(focus_slot);
        self.focus_after_jump = Some(focus_slot);
        window.focus(&self.page_focus, cx);
    }

    fn handle_search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shortcut = self.shortcut_search.read(cx);
        let keys = shortcut.focus.is_focused(window);
        let field = if keys { shortcut } else { self.search.read(cx) };
        if !field.focus.is_focused(window)
            || field.draft.mark.is_some()
            || event.prefer_character_input
            || event.is_held
            || event.keystroke.modifiers.modified()
        {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" if !field.draft.text.is_empty() || field.draft.error.is_some() => {
                if keys {
                    self.shortcut_search.update(cx, |input, cx| {
                        reset_line_text(input, String::new(), cx);
                        window.notify_text_input_changed(&input.focus);
                    });
                } else {
                    self.clear_search(window, cx);
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "enter" if !keys && !self.query.trim().is_empty() => {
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
        if self.navigate(event, window, cx) {
            return;
        }
        if shortcuts::handle_recorder_key(self, event, window, cx) {
            return;
        }
        let stroke = &event.keystroke;
        if stroke.key == "escape" && !event.is_held && !stroke.modifiers.modified() {
            if self.confirm_key.take().is_some() {
                cx.notify();
            } else if !self.query.is_empty() {
                self.clear_search(window, cx);
                window.focus(&self.search.read(cx).focus.clone(), cx);
            } else if self.nav.category == Category::Shortcuts
                && let Some(review) = &self.state.shortcuts.review
            {
                self.emit(SettingsCommand::ShortcutCancel(review.id), window, cx);
            } else if let Some(subpage) = &self.nav.subpage {
                self.select_category(subpage.parent(), cx);
                self.focus_after_jump = Some(0);
                window.focus(&self.page_focus, cx);
            } else {
                return;
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if stroke.key == "w"
            && !event.is_held
            && stroke.modifiers == gpui::Modifiers::secondary_key(cx)
        {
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
        let (input, default_iris) = match id {
            SettingId::UiFont => (&self.ui_font_input, true),
            SettingId::MonoFont => (&self.mono_font_input, true),
            SettingId::SubFont => (&self.sub_font_input, false),
            _ => return,
        };
        let field = input.read(cx);
        if !field.focus.is_rendered(window)
            || field.draft.mark.is_some()
            || field.draft.error.is_some()
        {
            return;
        }
        let raw = field.draft.text.trim().to_owned();
        let val = if raw.is_empty() && default_iris {
            "iris".into()
        } else {
            raw
        };
        let change = match id {
            SettingId::UiFont => Change::UiFont(val),
            SettingId::MonoFont => Change::MonoFont(val),
            _ => Change::SubFont(val),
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
        let field = self.search.read(cx);
        let search_focused = field.focus.is_focused(window);
        let can_clear = field.draft.mark.is_none()
            && (!field.draft.text.is_empty() || field.draft.error.is_some());
        let clear_btn = can_clear.then(|| {
            let entity = cx.entity().downgrade();
            kit::Button::compact_icon(
                "settings-search-clear",
                Glyph::Close,
                tr(english, "清除搜索", "Clear search"),
                t,
            )
            .accessibility_id("settings-search-clear")
            .size(px(20.))
            .min_w(px(20.))
            .on_press(move |window, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.clear_search(window, cx);
                    window.focus(&this.search.read(cx).focus.clone(), cx);
                });
            })
        });

        let search_box = search_field_box(
            self.search.clone(),
            tr(english, "搜索设置", "Search settings"),
            t.surface,
            search_focused,
            t,
            cx,
        )
        .mx(px(8.))
        .mb(px(12.))
        .on_key_down(cx.listener(Self::handle_search_key))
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
            let entity = cx.entity().downgrade();
            on_activate(
                a11y_button(format!("settings-tab-{}", cat.id()), label, t)
                    .aria_selected(active)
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
                    }),
                move |window, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.clear_search(window, cx);
                        this.select_category(cat, cx);
                    });
                },
            )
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
                    .id("settings-categories")
                    .role(Role::Group)
                    .aria_label(tr(english, "设置分类", "Settings categories"))
                    .tab_index(Region::Categories.index(searching))
                    .tab_group()
                    .track_focus(&self.categories_focus)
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
            (
                tr(
                    english,
                    "当前为隐私或临时窗口，设置仅对本窗口生效，不会保存到资料。",
                    "Privacy or temporary window: changes apply to this window only and are not saved.",
                )
                .into(),
                BannerTone::Info,
            )
        } else {
            return None;
        };
        Some(status_banner_box(
            "settings-notice",
            msg,
            tone,
            16.,
            12.,
            8.,
            t,
        ))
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
        row_shell(
            SharedString::from(id.to_owned()),
            false,
            title.to_owned(),
            desc.filter(|d| !d.is_empty()).map(|d| d.to_owned().into()),
            trailing,
            8.,
            t,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_cmd_row(
        &self,
        id: &str,
        btn_id: impl Into<gpui::ElementId>,
        title: &str,
        desc: Option<&str>,
        btn_label: &str,
        disabled: bool,
        command: SettingsCommand,
        t: ThemeTokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        self.render_action_row(
            id,
            title,
            desc,
            cmd_button(
                btn_id,
                btn_label.to_owned(),
                kit::ButtonVariant::Secondary,
                disabled,
                command,
                t,
                cx,
            )
            .into_any_element(),
            t,
        )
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
        let unavailable = unavailable_setting(spec.id, native::CAN_PIN, english);
        let desc = unavailable.or_else(|| spec.desc.map(|d| d.get(english)));
        let control: AnyElement = match spec.kind {
            ControlKind::OutputChannels => cmd_button(
                "settings-output-channels",
                tr(english, "打开声道设置", "Open channels"),
                kit::ButtonVariant::Secondary,
                false,
                SettingsCommand::OpenOutputChannels,
                t,
                cx,
            )
            .into_any_element(),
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
                let id = spec.id;
                segmented_group(
                    format!("settings-seg-{}", id.id()),
                    title,
                    t,
                    options.iter().enumerate().map(|(i, opt)| {
                        let disabled_desc = unavailable.or((no_alt_mono && i == 1).then_some(tr(
                            english,
                            "系统未检测到替代等宽字体",
                            "No alternate system monospace font detected",
                        )));
                        self.save_segment(
                            id,
                            i,
                            format!("settings-{}-{i}", id.id()),
                            opt.get(english),
                            i == current && unavailable.is_none(),
                            disabled_desc.is_some(),
                            disabled_desc,
                            11.,
                            t,
                            cx,
                        )
                    }),
                )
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
                let id = spec.id;
                let step_cb = |next: f64| {
                    let entity = cx.entity().downgrade();
                    move |window: &mut Window, cx: &mut App| {
                        if let Some(change) = catalog::change_for_stepper(id, next) {
                            let _ = entity.update(cx, |this, cx| {
                                this.emit(SettingsCommand::Save(change.clone()), window, cx);
                            });
                        }
                    }
                };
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
                    format!("{current:.decimals$}{unit}"),
                    StepAvailability::between(current, min, max),
                    t,
                    step_cb(current - step),
                    step_cb(current + step),
                )
                .into_any_element()
            }
            ControlKind::FontWithPreset { placeholder } => {
                let current_val = match spec.id {
                    SettingId::UiFont => prefs.ui_font.as_str(),
                    _ => prefs.mono_font.as_str(),
                };
                let no_alt =
                    spec.id == SettingId::MonoFont && !self.appearance.has_alternate_mono();
                let id = spec.id;
                let seg = segmented_group(
                    format!("settings-font-seg-{}", id.id()),
                    title,
                    t,
                    [
                        ("Iris", 0usize, current_val == "iris", false),
                        (
                            tr(english, "系统", "System"),
                            1usize,
                            current_val == "system",
                            no_alt,
                        ),
                    ]
                    .into_iter()
                    .map(|(label, idx, active, disabled)| {
                        self.save_segment(
                            id,
                            idx,
                            format!("settings-font-{}-{idx}", id.id()),
                            label,
                            active,
                            disabled,
                            None,
                            10.,
                            t,
                            cx,
                        )
                    }),
                );
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(seg)
                    .child(self.render_font_input(
                        id,
                        placeholder.get(english),
                        t,
                        english,
                        window,
                        cx,
                    ))
                    .into_any_element()
            }
            ControlKind::FontOnly { placeholder } => self
                .render_font_input(spec.id, placeholder.get(english), t, english, window, cx)
                .into_any_element(),
            ControlKind::FolderPicker => {
                let btn = |id: &'static str, zh, en, cmd| {
                    cmd_button(
                        id,
                        tr(english, zh, en),
                        kit::ButtonVariant::Secondary,
                        false,
                        cmd,
                        t,
                        cx,
                    )
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(!prefs.screenshot_dir.is_empty(), |d| {
                        d.child(btn(
                            "settings-shot-dir-reveal",
                            "打开目录",
                            "Reveal",
                            SettingsCommand::RevealScreenshotDir,
                        ))
                        .child(btn(
                            "settings-shot-dir-ask",
                            "每次询问",
                            "Ask each time",
                            SettingsCommand::Save(Change::ScreenshotDir(String::new())),
                        ))
                    })
                    .child(btn(
                        "settings-shot-dir-pick",
                        "选择目录",
                        "Choose folder",
                        SettingsCommand::PickScreenshotDir,
                    ))
                    .into_any_element()
            }
        };

        let effective_desc: Option<SharedString> = if spec.id == SettingId::ScreenshotDir {
            Some(if prefs.screenshot_dir.is_empty() {
                tr(english, "每次保存时选择目录", "Ask each time when saving").into()
            } else {
                prefs.screenshot_dir.clone().into()
            })
        } else {
            desc.map(Into::into)
        };

        row_shell(
            SharedString::from(format!("settings-row-{}", spec.id.id())),
            highlighted,
            title,
            effective_desc,
            control,
            0.,
            t,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn save_segment(
        &self,
        id: SettingId,
        index: usize,
        key: String,
        label: &'static str,
        active: bool,
        disabled: bool,
        disabled_desc: Option<&'static str>,
        px_pad: f32,
        t: ThemeTokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let entity = cx.entity().downgrade();
        segment_item(
            SharedString::from(key),
            label,
            active,
            disabled,
            disabled_desc,
            t,
            move |window, cx| {
                if let Some(change) = catalog::change_for_segment(id, index) {
                    let _ = entity.update(cx, |this, cx| {
                        this.emit(SettingsCommand::Save(change.clone()), window, cx);
                    });
                }
            },
        )
        .h(t.control_h_md)
        .px(px(px_pad))
    }

    fn render_font_input(
        &self,
        id: SettingId,
        placeholder: &'static str,
        t: ThemeTokens,
        english: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let input = match id {
            SettingId::UiFont => self.ui_font_input.clone(),
            SettingId::MonoFont => self.mono_font_input.clone(),
            _ => self.sub_font_input.clone(),
        };
        let field = input.read(cx);
        let focused = field.focus.is_focused(window);
        let blocked = field.draft.mark.is_some() || field.draft.error.is_some();
        let input_key = input.clone();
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
                        let draft = &input_key.read(cx).draft;
                        if !ev.is_held
                            && !ev.prefer_character_input
                            && !ev.keystroke.modifiers.modified()
                            && ev.keystroke.key == "enter"
                            && draft.mark.is_none()
                            && draft.error.is_none()
                        {
                            let _ = e_key.update(cx, |this, cx| {
                                this.submit_font_input(id, window, cx);
                            });
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    })
                    .child(line_with_placeholder(input, placeholder, t, cx)),
            )
            .child(
                kit::Button::secondary(
                    SharedString::from(format!("settings-font-apply-{}", id.id())),
                    tr(english, "应用", "Apply"),
                    t,
                )
                .h(t.control_h_md)
                .aria_label(match id {
                    SettingId::UiFont => tr(english, "应用界面字体", "Apply interface font"),
                    SettingId::MonoFont => tr(english, "应用等宽字体", "Apply monospace font"),
                    _ => tr(english, "应用字幕字体", "Apply subtitle font"),
                })
                .disabled(blocked)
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
        let cat = link.category;
        let kind = link.subpage_kind;
        let entity = cx.entity().downgrade();
        chevron_row(
            SharedString::from(format!("settings-{}", kind.id())),
            link.title.get(english).into(),
            link.desc.map(|d| d.get(english).into()),
            CHEVRON_RIGHT_SVG,
            t,
            move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.open_subpage(cat, Some(kind.to_subpage()), cx);
                });
            },
        )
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
            let control = segmented_group(
                format!("settings-gesture-{gi}"),
                label.clone(),
                t,
                g.options.iter().enumerate().map(|(oi, (act_id, zh, en))| {
                    let active = act_id == current;
                    let opt_label = if english { en.clone() } else { zh.clone() };
                    let next_action = (!act_id.is_empty()).then(|| act_id.clone());
                    let c = content.clone();
                    let s = slot.clone();
                    let e = e_seg.clone();
                    segment_item(
                        SharedString::from(format!("settings-gesture-{gi}-{oi}")),
                        opt_label,
                        active,
                        false,
                        None,
                        t,
                        move |window, cx| {
                            let _ = e.update(cx, |this, cx| {
                                this.emit(
                                    SettingsCommand::SetGesture {
                                        content: c.clone(),
                                        slot: s.clone(),
                                        action: next_action.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            });
                        },
                    )
                    .px(px(9.))
                }),
            )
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
        let chevron = if expanded {
            CHEVRON_DOWN_SVG
        } else {
            CHEVRON_RIGHT_SVG
        };
        on_activate(
            a11y_button(
                format!("settings-advanced-{}", category.id()),
                format!("{label} {count_text}"),
                t,
            )
            .aria_expanded(expanded)
            .map(|row| row_wash(row, t))
            .w_full()
            .flex_none()
            .h(px(40.))
            .mt(px(24.))
            .flex()
            .items_center()
            .gap(px(8.)),
            move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.nav.toggle_advanced(category);
                    cx.notify();
                });
            },
        )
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
                items.push(muted_note(empty, 24., t));
                return items;
            }
            for hit in hits {
                let entity = cx.entity().downgrade();
                let hit_act = hit.clone();
                items.push(
                    on_activate(
                        a11y_button(
                            hit.control_id,
                            format!("{} {}", hit.title, hit.breadcrumb),
                            t,
                        )
                        .map(|row| row_wash(row, t))
                        .w_full()
                        .flex_none()
                        .min_h(px(40.))
                        .py(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(12.)),
                        move |window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.activate_search_hit(&hit_act, window, cx);
                            });
                        },
                    )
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
                        move |command, window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.emit(command, window, cx);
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
pub(super) const fn tr<'a>(english: bool, zh: &'a str, en: &'a str) -> &'a str {
    if english { en } else { zh }
}

pub(super) fn line_with_placeholder(
    input: Entity<SingleLine>,
    placeholder: &'static str,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let show_ph = {
        let d = &input.read(cx).draft;
        d.text.is_empty() && d.mark.is_none()
    };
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
        .child(input)
}

pub(super) fn search_field_box(
    input: Entity<SingleLine>,
    placeholder: &'static str,
    bg: gpui::Rgba,
    focused: bool,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    div()
        .min_h(px(30.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded(t.r_sm)
        .bg(bg)
        .border_1()
        .border_color(if focused { t.accent } else { t.line })
        .child(icons::render(Glyph::Search, IconSize::Sm, t.text_dim, t))
        .child(line_with_placeholder(input, placeholder, t, cx))
}

pub(super) fn segmented_group<I, E>(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    t: ThemeTokens,
    children: I,
) -> Stateful<Div>
where
    I: IntoIterator<Item = E>,
    E: IntoElement,
{
    segmented_bar(t)
        .id(id.into())
        .flex_none()
        .role(Role::Group)
        .aria_label(label.into())
        .children(children)
}

pub(super) fn highlight_wash(t: ThemeTokens) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(px(-10.))
        .right(px(-10.))
        .rounded(t.r_sm)
        .bg(t.accent_tint)
}

fn row_shell(
    id: SharedString,
    highlighted: bool,
    title: impl Into<SharedString>,
    desc: Option<SharedString>,
    trailing: AnyElement,
    trailing_gap: f32,
    t: ThemeTokens,
) -> AnyElement {
    div()
        .id(id)
        .relative()
        .w_full()
        .flex_none()
        .min_h(px(40.))
        .py(px(8.))
        .when(highlighted, |d| d.child(highlight_wash(t)))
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
                        .child(title.into()),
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
                .when(trailing_gap > 0., |d| d.gap(px(trailing_gap)))
                .max_w_full()
                .child(trailing),
        )
        .into_any_element()
}

pub(super) fn muted_note(text: impl Into<SharedString>, py_val: f32, t: ThemeTokens) -> AnyElement {
    div()
        .w_full()
        .py(px(py_val))
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(text.into())
        .into_any_element()
}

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

/// Base interactive button shell with matching `id`, `accessibility_id`, `Role::Button`,
/// `aria_label`, pointer cursor, and accent focus-visible ring.
pub(super) fn a11y_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    t: ThemeTokens,
) -> Stateful<Div> {
    let id = id.into();
    div()
        .id(id.clone())
        .accessibility_id(id)
        .role(Role::Button)
        .aria_label(label.into())
        .cursor_pointer()
        .focus_visible(move |s| s.border_color(t.accent).bg(t.hover))
}

/// Bind both pointer click and accessibility Click to one handler.
pub(super) fn on_activate(
    el: Stateful<Div>,
    f: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let f_ax = f.clone();
    el.tab_index(0)
        .on_click(move |_, window, cx| f(window, cx))
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            f_ax(window, cx)
        })
}

/// Shared segmented control option button used across settings tabs.
pub(super) fn segment_item(
    id: SharedString,
    label: impl Into<SharedString>,
    active: bool,
    disabled: bool,
    disabled_desc: Option<&'static str>,
    t: ThemeTokens,
    on_select: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let base = a11y_button(id, label.clone(), t)
        .aria_selected(active)
        .when(disabled, |d| {
            d.when_some(disabled_desc, |d, desc| d.aria_description(desc))
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        })
        .when(!disabled, |d| {
            on_activate(
                d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                move |window, cx| {
                    if !active {
                        on_select(window, cx);
                    }
                },
            )
        })
        .child(label);
    style_segment(base, active, disabled, t).flex_none()
}

/// Clickable disclosure row with title, optional description, and trailing chevron.
pub(super) fn chevron_row(
    id: SharedString,
    title: SharedString,
    desc: Option<SharedString>,
    chevron: &'static [u8],
    t: ThemeTokens,
    on_press: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let desc = desc.filter(|d| !d.is_empty());
    on_activate(
        a11y_button(id, title.clone(), t)
            .when_some(desc.clone(), |d, text| d.aria_description(text))
            .map(|row| row_wash(row, t))
            .w_full()
            .flex_none()
            .min_h(px(40.))
            .py(px(8.))
            .flex()
            .items_center()
            .gap(px(12.)),
        on_press,
    )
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
    .child(icons::render_bytes(chevron, px(12.), t.text_dim))
    .into_any_element()
}

pub(super) fn status_banner_box(
    id: &'static str,
    text: SharedString,
    tone: BannerTone,
    mb: f32,
    px_pad: f32,
    py_pad: f32,
    t: ThemeTokens,
) -> AnyElement {
    let bg = match tone {
        BannerTone::Danger => t.danger_tint,
        BannerTone::Info | BannerTone::Accent => t.bg,
    };
    div()
        .w_full()
        .flex_none()
        .mb(px(mb))
        .px(px(px_pad))
        .py(px(py_pad))
        .bg(bg)
        .rounded(t.r_sm)
        .child(kit::status_banner(id, text, tone, t))
        .into_any_element()
}

/// Info status banner box shared across settings tabs and subpages.
pub(super) fn status_box(
    id: &'static str,
    text: SharedString,
    mb: f32,
    px_pad: f32,
    py_pad: f32,
    t: ThemeTokens,
) -> AnyElement {
    status_banner_box(id, text, BannerTone::Info, mb, px_pad, py_pad, t)
}

pub(super) fn styled_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    variant: kit::ButtonVariant,
    t: ThemeTokens,
) -> kit::Button {
    match variant {
        kit::ButtonVariant::Primary => kit::Button::primary(id, label, t),
        kit::ButtonVariant::Ghost => kit::Button::ghost(id, label, t),
        kit::ButtonVariant::Danger => kit::Button::danger(id, label, t),
        _ => kit::Button::secondary(id, label, t),
    }
}

/// Settings action button that dispatches a [`SettingsCommand`] on press.
pub(super) fn cmd_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    variant: kit::ButtonVariant,
    disabled: bool,
    command: SettingsCommand,
    t: ThemeTokens,
    cx: &Context<SettingsWindow>,
) -> Stateful<Div> {
    let entity = cx.entity().downgrade();
    styled_button(id, label, variant, t)
        .h(t.control_h_md)
        .disabled(disabled)
        .on_press(move |window, cx| {
            let _ = entity.update(cx, |this, cx| {
                this.emit(command.clone(), window, cx);
            });
        })
}

pub(super) struct ConfirmSpec<'a> {
    pub key: String,
    pub ask_id: SharedString,
    pub ask_label: &'a str,
    pub confirm_label: &'a str,
    pub ask_variant: kit::ButtonVariant,
    pub disabled: bool,
    pub gap: f32,
    pub command: SettingsCommand,
}

/// Two-step inline confirmation control (Ask button -> Cancel + Confirm danger button).
pub(super) fn confirm_buttons(
    view: &SettingsWindow,
    spec: ConfirmSpec<'_>,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> AnyElement {
    let ConfirmSpec {
        key,
        ask_id,
        ask_label,
        confirm_label,
        ask_variant,
        disabled,
        gap,
        command,
    } = spec;
    if !disabled && view.confirm_key.as_deref() == Some(key.as_str()) {
        let cancel_id = SharedString::from(format!("{ask_id}-cancel"));
        let confirm_id = SharedString::from(format!("{ask_id}-confirm"));
        let e_yes = cx.entity().downgrade();
        let e_no = e_yes.clone();
        div()
            .flex()
            .items_center()
            .gap(px(gap))
            .child(
                kit::Button::secondary(cancel_id, tr(english, "取消", "Cancel"), t)
                    .h(t.control_h_md)
                    .on_press(move |_, cx| {
                        let _ = e_no.update(cx, |this, cx| {
                            this.confirm_key = None;
                            cx.notify();
                        });
                    }),
            )
            .child(
                kit::Button::danger(confirm_id, confirm_label, t)
                    .h(t.control_h_md)
                    .on_press(move |window, cx| {
                        let _ = e_yes.update(cx, |this, cx| {
                            this.confirm_key = None;
                            this.emit(command.clone(), window, cx);
                            cx.notify();
                        });
                    }),
            )
            .into_any_element()
    } else {
        let e_ask = cx.entity().downgrade();
        styled_button(ask_id, ask_label, ask_variant, t)
            .h(t.control_h_md)
            .disabled(disabled)
            .on_press(move |_, cx| {
                let _ = e_ask.update(cx, |this, cx| {
                    this.confirm_key = Some(key.clone());
                    cx.notify();
                });
            })
            .into_any_element()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.appearance.tokens();
        let english = self.appearance.english();
        let sidebar = self.render_sidebar(t, english, window, cx);
        let items = self.build_page_items(t, english, window, cx);
        let items = self.focus_rows(items, window, cx);
        let searching = !self.query.trim().is_empty();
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
            .tab_group()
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
                                    .role(Role::Group)
                                    .aria_label(if searching {
                                        tr(english, "设置搜索结果", "Settings search results")
                                    } else {
                                        self.nav.category.label(english)
                                    })
                                    .tab_index(Region::Page.index(searching))
                                    .tab_group()
                                    .track_focus(&self.page_focus)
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

fn reset_line_text(input: &mut SingleLine, text: String, cx: &mut Context<SingleLine>) {
    input.draft.mark = None;
    let end = input.draft.text.encode_utf16().count();
    input.draft.edit(Some(0..end), &text, false, None);
    cx.notify();
}

fn font_line_entity(
    field: InlineField,
    english: bool,
    initial: &str,
    cx: &mut Context<SingleLine>,
) -> SingleLine {
    let mut line = SingleLine::inline(field, english, 0, cx);
    line.draft.edit(None, initial, false, None);
    line
}

fn set_line_if_unfocused(entity: &Entity<SingleLine>, value: &str, window: &Window, cx: &mut App) {
    entity.update(cx, |input, cx| {
        if !input.focus.is_focused(window) && input.draft.text != value {
            reset_line_text(input, value.to_owned(), cx);
            window.notify_text_input_changed(&input.focus);
        }
    });
}
