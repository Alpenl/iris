//! Settings content shared by all player-owned settings windows.

mod about;
mod account;
mod appearance;
mod backup;
mod file_associations;
mod general;
mod playback;
mod plugin_diagnostics;
mod plugin_directory;
mod plugin_github;
mod plugins;
pub(in crate::ui) use self::plugins::dependency_warnings;
mod presets;
mod shortcuts;
#[cfg(test)]
pub(in crate::ui) use self::shortcuts::scope_short_label;
mod tracks;
mod updates;

use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, KeyContext, MouseButton,
    ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_core::locale::UiLocale;
use iris_core::settings::path as settings_path;

use super::WindowShell;
use super::kit::form::{
    StepAvailability, chip_button, segmented, setting_row, stepper_for, toggle,
};
use super::kit::list_row::select_row;
use super::kit::text_field::{FormEnterCallback, TextFieldKind, TextFieldSpec, render_text_field};
use super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, hbetween, hstack, surface_card, tab_strip_item,
    text_label, vstack,
};
use super::nav::ListCursor;
use super::state::{SettingsTab, SettingsTarget, ShortcutFilter, settings_keys};
use super::strings::settings::{self as s_str, SettingsSearchEntry};
use super::views::model_listener;
use crate::assets::Icon;
use crate::platform::reveal_in_file_manager_label;
use crate::theme::ThemeTokens;

/// Page-specific controls (0–3) and global search (4) can paint later than the window.
#[cfg(any(debug_assertions, feature = "devtools"))]
fn settings_probe(model: &Entity<WindowShell>, index: usize) -> impl IntoElement + use<> {
    let weak = model.downgrade();
    gpui::canvas(
        move |bounds, _, cx| {
            if let Some(shell) = weak.upgrade() {
                shell.read(cx).chrome.probes.settings_controls[index].set(Some(bounds));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .size_full()
}

pub(in crate::ui) const SETTINGS_TABS: [SettingsTab; 7] = [
    SettingsTab::General,
    SettingsTab::Appearance,
    SettingsTab::Playback,
    SettingsTab::Tracks,
    SettingsTab::Shortcuts,
    SettingsTab::Plugins,
    SettingsTab::About,
];

pub(in crate::ui) fn settings_tab_for_digit(key: &str) -> Option<SettingsTab> {
    let [digit] = key.as_bytes() else { return None };
    SETTINGS_TABS
        .get(usize::from(digit.checked_sub(b'1')?))
        .copied()
}

pub(in crate::ui) fn step_settings_tab(current: SettingsTab, delta: isize) -> SettingsTab {
    let cur = SETTINGS_TABS.iter().position(|&t| t == current);
    let next = ListCursor::move_by(cur, delta, SETTINGS_TABS.len()).unwrap_or(0);
    SETTINGS_TABS[next]
}

/// Shared container frame for top-level sub-page tab strips inside Settings tabs.
fn sub_view_strip_container(t: ThemeTokens) -> gpui::Div {
    hstack(2.)
        .w_full()
        .p(px(2.))
        .rounded(t.radius_md)
        .border_1()
        .border_color(t.line)
        .bg(t.window_bg)
}

/// Configuration for [`render_sub_view_tabs`].
pub(super) struct SubViewTabStrip<'a, V: Copy + Eq + 'static> {
    pub(super) id_prefix: &'static str,
    pub(super) views: &'a [V],
    pub(super) current: V,
    pub(super) view_ix: fn(V) -> usize,
    pub(super) on_select: fn(&mut WindowShell, V, &mut Window, &mut Context<WindowShell>),
}

/// Shared top-level sub-page tab strip for Settings tabs (`General`, `Appearance`,
/// `Playback`, `Tracks`, `Plugins`).
pub(super) fn render_sub_view_tabs<V: Copy + Eq + 'static>(
    model: &Entity<WindowShell>,
    strip: SubViewTabStrip<'_, V>,
    mut label: impl FnMut(V) -> &'static str,
    mut badge: impl FnMut(V) -> Option<SharedString>,
    t: ThemeTokens,
    cx: &App,
) -> gpui::Div {
    let SubViewTabStrip {
        id_prefix,
        views,
        current,
        view_ix,
        on_select,
    } = strip;
    sub_view_strip_container(t).children(views.iter().copied().map(|view| {
        let text = label(view);
        tab_strip_item(
            (id_prefix, view_ix(view)),
            text,
            badge(view),
            view == current,
            t,
            cx,
        )
        .role(Role::Tab)
        .aria_label(text)
        .aria_selected(view == current)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, w, cx| {
            on_select(this, view, w, cx);
        }))
    }))
}

/// Click/toggle listener that applies a [`iris_app::WorkbenchDomainChanges`] mutation
/// against the latest shell state (even if rapid clicks arrive before repaint).
pub(super) fn wb_listener<E: 'static>(
    model: &Entity<WindowShell>,
    mutate: impl Fn(&mut WindowShell) -> iris_app::WorkbenchDomainChanges + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, _, w, cx| {
        let wb = mutate(this);
        this.apply_workbench_changes(wb, Some(w), cx);
    })
}

/// Two-click destructive button: the first click arms it, the second confirms.
pub(super) fn confirm_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    confirming: bool,
    size: ButtonSize,
    loc: UiLocale,
    t: ThemeTokens,
) -> Button {
    let (text, variant) = if confirming {
        (s_str::confirm_again(loc), ButtonVariant::Danger)
    } else {
        (label, ButtonVariant::Secondary)
    };
    Button::text(id, text, variant, size, t)
}

pub(super) fn wb_toggle_row(
    model: &Entity<WindowShell>,
    id: &'static str,
    (title, hint): (impl Into<SharedString>, impl Into<SharedString>),
    checked: bool,
    disabled_reason: Option<SharedString>,
    t: ThemeTokens,
    mutate: impl Fn(&mut WindowShell, bool) -> iris_app::WorkbenchDomainChanges + 'static,
) -> gpui::Div {
    setting_row(
        title,
        hint,
        toggle(
            id,
            checked,
            t,
            disabled_reason,
            model_listener(model, move |this, &next, w, cx| {
                let wb = mutate(this, next);
                this.apply_workbench_changes(wb, Some(w), cx);
            }),
        ),
        t,
    )
}

pub(super) fn wb_segmented_row<T: Copy + PartialEq + 'static>(
    model: &Entity<WindowShell>,
    id: &'static str,
    (title, hint): (impl Into<SharedString>, impl Into<SharedString>),
    options: &[(&'static str, T)],
    current: T,
    t: ThemeTokens,
    mutate: impl Fn(&mut WindowShell, T) -> iris_app::WorkbenchDomainChanges + Copy + 'static,
) -> gpui::Div {
    setting_row(
        title,
        hint,
        segmented(id, options, current, t, model, move |this, val, w, cx| {
            let wb = mutate(this, val);
            this.apply_workbench_changes(wb, Some(w), cx);
        }),
        t,
    )
}

pub(super) fn pb_toggle_row(
    model: &Entity<WindowShell>,
    id: &'static str,
    (title, hint): (&'static str, &'static str),
    checked: bool,
    t: ThemeTokens,
    mutate: impl Fn(
        &mut WindowShell,
        bool,
    ) -> (
        iris_app::PlaybackActionOutcome,
        iris_app::WorkbenchDomainChanges,
    ) + 'static,
) -> gpui::Div {
    setting_row(
        title,
        hint,
        toggle(
            id,
            checked,
            t,
            None,
            model_listener(model, move |this, &next, w, cx| {
                let (out, wb) = mutate(this, next);
                this.apply_playback_action(out, cx);
                this.apply_workbench_changes(wb, Some(w), cx);
            }),
        ),
        t,
    )
}

pub(super) fn pb_segmented_row<T: Copy + PartialEq + 'static>(
    model: &Entity<WindowShell>,
    id: &'static str,
    (title, hint): (&'static str, &'static str),
    options: &[(&'static str, T)],
    current: T,
    t: ThemeTokens,
    mutate: impl Fn(
        &mut WindowShell,
        T,
    ) -> (
        iris_app::PlaybackActionOutcome,
        iris_app::WorkbenchDomainChanges,
    ) + Copy
    + 'static,
) -> gpui::Div {
    setting_row(
        title,
        hint,
        segmented(id, options, current, t, model, move |this, val, w, cx| {
            let (out, wb) = mutate(this, val);
            this.apply_playback_action(out, cx);
            this.apply_workbench_changes(wb, Some(w), cx);
        }),
        t,
    )
}

#[allow(clippy::too_many_arguments)]
fn stepper_row<T: PartialOrd + Copy>(
    model: &Entity<WindowShell>,
    id: &'static str,
    (title, hint): (&'static str, &'static str),
    display: String,
    (val, min, max): (T, T, T),
    dirty: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
    on_step: impl Fn(&mut WindowShell, isize, &mut Window, &mut Context<WindowShell>) + Copy + 'static,
    on_reset: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
) -> gpui::Div {
    setting_row(
        title,
        hint,
        stepper_for(
            id,
            display,
            StepAvailability::between(val, min, max),
            dirty,
            loc,
            t,
            cx,
            model_listener(model, move |this, _, w, cx| on_step(this, -1, w, cx)),
            model_listener(model, move |this, _, w, cx| on_step(this, 1, w, cx)),
            model_listener(model, move |this, _, w, cx| on_reset(this, w, cx)),
        ),
        t,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wb_stepper_row<T: PartialOrd + Copy>(
    model: &Entity<WindowShell>,
    id: &'static str,
    copy: (&'static str, &'static str),
    display: String,
    bounds: (T, T, T),
    dirty: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
    step: impl Fn(&mut WindowShell, isize) -> iris_app::WorkbenchDomainChanges + Copy + 'static,
    reset: impl Fn(&mut WindowShell) -> iris_app::WorkbenchDomainChanges + 'static,
) -> gpui::Div {
    stepper_row(
        model,
        id,
        copy,
        display,
        bounds,
        dirty,
        loc,
        t,
        cx,
        move |this, dir, w, cx| {
            let wb = step(this, dir);
            this.apply_workbench_changes(wb, Some(w), cx);
        },
        move |this, w, cx| {
            let wb = reset(this);
            this.apply_workbench_changes(wb, Some(w), cx);
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pb_stepper_row<T: PartialOrd + Copy>(
    model: &Entity<WindowShell>,
    id: &'static str,
    copy: (&'static str, &'static str),
    display: String,
    bounds: (T, T, T),
    dirty: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
    step: impl Fn(
        &mut WindowShell,
        isize,
    ) -> (
        iris_app::PlaybackActionOutcome,
        iris_app::WorkbenchDomainChanges,
    ) + Copy
    + 'static,
    reset: impl Fn(
        &mut WindowShell,
    ) -> (
        iris_app::PlaybackActionOutcome,
        iris_app::WorkbenchDomainChanges,
    ) + 'static,
) -> gpui::Div {
    stepper_row(
        model,
        id,
        copy,
        display,
        bounds,
        dirty,
        loc,
        t,
        cx,
        move |this, dir, w, cx| {
            let (out, wb) = step(this, dir);
            this.apply_playback_action(out, cx);
            this.apply_workbench_changes(wb, Some(w), cx);
        },
        move |this, w, cx| {
            let (out, wb) = reset(this);
            this.apply_playback_action(out, cx);
            this.apply_workbench_changes(wb, Some(w), cx);
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn font_section_header(
    model: &Entity<WindowShell>,
    (title, hint): (&'static str, &'static str),
    apply_id: &'static str,
    apply_label: &'static str,
    dirty: bool,
    reset_id: &'static str,
    has_custom: bool,
    loc: UiLocale,
    t: ThemeTokens,
    on_apply: impl Fn(&mut WindowShell, &mut Context<WindowShell>) + 'static,
    on_reset: impl Fn(&mut WindowShell, &mut Context<WindowShell>) + 'static,
) -> gpui::Div {
    hbetween(8.)
        .w_full()
        .flex_wrap()
        .gap_y(px(6.))
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(160.))
                .child(text_label(title, t.text_md, t.text))
                .child(text_label(hint, t.text_sm, t.text_faint)),
        )
        .child(
            hstack(6.)
                .flex_shrink_0()
                .max_w_full()
                .flex_wrap()
                .child(
                    chip_button(apply_id, apply_label, dirty, t)
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            on_apply(this, cx)
                        })),
                )
                .when(has_custom, |d| {
                    d.child(
                        chip_button(reset_id, s_str::reset_default(loc), false, t).on_click(
                            model_listener(model, move |this, _, _, cx| on_reset(this, cx)),
                        ),
                    )
                }),
        )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn font_text_field(
    model: &Entity<WindowShell>,
    id: &'static str,
    key: &'static str,
    seed: String,
    placeholder: &'static str,
    on_enter: FormEnterCallback,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    render_text_field(
        model,
        TextFieldSpec {
            id: id.into(),
            kind: TextFieldKind::Form {
                key: key.into(),
                seed: Some(seed),
                secret: false,
                on_enter: Some(on_enter),
            },
            placeholder: placeholder.into(),
            height: px(28.),
            leading_icon: None,
            borderless: false,
        },
        Some(window),
        cx,
    )
}

fn settings_hits(query: &str) -> impl Iterator<Item = &'static SettingsSearchEntry> + use<> {
    let mut query = super::SearchQuery::new(query);
    let entries = if query.is_empty() {
        &[]
    } else {
        s_str::SETTINGS_SEARCH_INDEX
    };
    entries.iter().filter(move |entry| {
        let target = entry.target;
        query.matches([
            entry.title_zh,
            entry.title_en,
            entry.keywords,
            s_str::tab_label(UiLocale::ZhHans, target.tab()),
            s_str::tab_label(UiLocale::En, target.tab()),
            s_str::sub_view_label(UiLocale::ZhHans, target).unwrap_or_default(),
            s_str::sub_view_label(UiLocale::En, target).unwrap_or_default(),
        ])
    })
}

#[cfg(test)]
pub(in crate::ui) fn matching_settings_entries(
    loc: UiLocale,
    query: &str,
) -> Vec<(SettingsTab, &'static str, String)> {
    settings_hits(query)
        .map(|entry| {
            (
                entry.target.tab(),
                entry.title(loc),
                s_str::search_target_badge(loc, entry.target).to_owned(),
            )
        })
        .collect()
}

fn render_save_warning(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    pending: bool,
    blocked: &[&'static str],
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let names = blocked.join(loc.pick("、", ", "));
    let cfg_dir = settings_path().and_then(|p| p.parent().map(std::path::Path::to_path_buf));
    let safe = ThemeTokens::default();
    hbetween(10.)
        .w_full()
        .flex_wrap()
        .gap_y(px(6.))
        .px(px(12.))
        .py(px(9.))
        .rounded(t.radius_md)
        .bg(safe.window_bg)
        .border_1()
        .border_color(safe.danger)
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(160.))
                .when(!blocked.is_empty(), |d| {
                    d.child(text_label(
                        s_str::write_blocked_title(loc, &names),
                        t.text_sm,
                        safe.danger,
                    ))
                    .child(text_label(
                        s_str::write_blocked_desc(loc),
                        t.text_xs,
                        safe.text_muted,
                    ))
                })
                .when(pending, |d| {
                    d.child(text_label(
                        s_str::settings_not_saved(loc),
                        t.text_sm,
                        safe.danger,
                    ))
                }),
        )
        .when(pending, |d| {
            let button = chip_button(
                "retry-settings-save",
                s_str::retry_settings_save(loc),
                false,
                safe,
            );
            #[cfg(any(debug_assertions, feature = "devtools"))]
            let button = {
                let slot = m.chrome.probes.retry_settings.clone();
                button.relative().child(
                    gpui::canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                        .absolute()
                        .inset_0()
                        .size_full(),
                )
            };
            d.child(button.on_click(model_listener(model, |this, _, _, cx| {
                if !this.app.workbench().settings_save_pending() {
                    return;
                }
                let saved = this.app.workbench_mut().retry_settings_save();
                let loc = this.ui_locale();
                if !this.app.workbench().settings_save_pending() {
                    super::window_manager::WindowManager::sync_workbench(this, cx);
                }
                if saved {
                    this.show_toast(s_str::settings_saved(loc), cx);
                } else if this.app.workbench().is_settings_write_blocked() {
                    this.show_error_toast(s_str::write_blocked_desc(loc), cx);
                } else {
                    this.show_error_toast(s_str::settings_not_saved(loc), cx);
                }
                this.notify_ui(cx);
            })))
        })
        .when_some(cfg_dir, |d, dir| {
            d.child(
                chip_button(
                    "reveal-blocked-cfg",
                    reveal_in_file_manager_label(loc),
                    false,
                    safe,
                )
                .on_click(move |_, _, cx| {
                    cx.reveal_path(&dir);
                }),
            )
        })
        .into_any_element()
}

fn render_global_search_results(
    header: gpui::Div,
    model: &Entity<WindowShell>,
    query: &str,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let matches: Vec<_> = settings_hits(query).collect();
    let focused_ix = ListCursor::clamp(m.overlays.settings_search_index, matches.len());
    let mut items = Vec::with_capacity(matches.len() + 2);
    let heading = hbetween(8.)
        .w_full()
        .flex_wrap()
        .gap_y(px(6.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(t.text_md)
                .text_color(t.text)
                .child(s_str::search_results_heading(loc, matches.len())),
        )
        .child(
            chip_button(
                "clear-settings-search",
                s_str::clear_search_label(loc),
                false,
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                this.set_form_value(settings_keys::GLOBAL_SEARCH, "");
                this.overlays.reset_settings_scroll();
                this.notify_ui(cx);
            })),
        );
    items.push(header.child(heading).into_any_element());
    if matches.is_empty() {
        items.push(
            div()
                .py(px(16.))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(s_str::search_empty_hint(loc))
                .into_any_element(),
        );
    } else {
        items.extend(matches.into_iter().enumerate().map(|(ix, entry)| {
            let kb_focused = focused_ix == Some(ix);
            let target = entry.target;
            let badge_label = s_str::search_target_badge(loc, target);
            let title = entry.title(loc);
            surface_card(4., t)
                .flex_none()
                // The query can change between mouse-down and mouse-up. Keep the
                // element identity tied to the immutable search entry so GPUI cannot
                // deliver a pending click for the old row to a different result that
                // moved into the same visible index.
                .id(entry.id)
                .cursor_pointer()
                .when(kb_focused, |d| d.bg(t.hover).border_color(t.accent))
                .when(!kb_focused, |d| {
                    d.hover(|s| s.bg(t.hover).border_color(t.accent))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.jump_to_settings_search_target(target, false, w, cx);
                }))
                .child(
                    hbetween(8.)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(4.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(title),
                        )
                        .child(hstack(4.).child(badge_pill(badge_label, kb_focused, t, cx))),
                )
                .into_any_element()
        }));
    }
    items
}

impl WindowShell {
    pub(super) fn switch_settings_sub_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blur_modal_form_focus(window, cx);
        self.overlays.reset_settings_scroll();
        self.notify_ui(cx);
    }

    fn clear_settings_transient_fields(&mut self) {
        settings_keys::clear_transient(&mut self.text_inputs);
    }

    fn select_settings_hit(&mut self, next: Option<usize>, cx: &mut Context<Self>) -> bool {
        let Some(ix) = next else {
            return false;
        };
        if ix == 0 {
            self.overlays.reset_settings_scroll();
        }
        self.overlays.settings_search_index = Some(ix);
        self.overlays.settings_scroll.scroll_to_item(ix + 1);
        self.notify_ui(cx);
        true
    }

    pub(in crate::ui) fn open_settings_tab(
        &mut self,
        tab: Option<SettingsTab>,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open_host_modal() {
            return;
        }
        let opening = !self.overlays.settings_open;
        let was_dir_open = self.overlays.dir_popup.is_open();
        if opening {
            self.overlays
                .open_settings_with_inputs(tab, &mut self.text_inputs);
            self.refresh_thumbnails(cx);
            self.refresh_portable_import_probe();
        } else {
            self.overlays.close_all_with_inputs(&mut self.text_inputs);
            if let Some(tab) = tab {
                self.switch_settings_tab(tab, false, None, cx);
            }
        }
        self.finish_overlay_transition_from_dir_popup(
            was_dir_open,
            false,
            window.as_deref_mut(),
            cx,
        );
        let display = window.and_then(|window| {
            self.reconcile_input_focus(window, cx);
            window.display(cx).map(|display| display.id())
        });
        self.show_settings_window(opening, display, cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn close_settings_panel(&mut self) {
        self.clear_settings_transient_fields();
        if self.overlays.dialog_in_settings {
            self.overlays.close_dialog(&mut self.text_inputs);
        }
        self.overlays.close_settings();
    }

    fn select_settings_tab(
        &mut self,
        tab: SettingsTab,
        kb_focused: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.clear_settings_transient_fields();
        self.overlays.recording_shortcut = None;
        self.overlays.shortcut_conflict = None;
        self.overlays.shortcut_filter = ShortcutFilter::All;
        self.overlays.settings_tab = tab;
        self.overlays.settings_tab_kb_focused = kb_focused;
        self.overlays.reset_settings_scroll();
        if let Some(w) = window {
            self.reconcile_input_focus(w, cx);
        }
    }

    pub(in crate::ui) fn switch_settings_tab(
        &mut self,
        tab: SettingsTab,
        kb_focused: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.select_settings_tab(tab, kb_focused, window, cx);
        if tab == SettingsTab::General {
            self.refresh_general_controls(cx);
        }
        self.notify_ui(cx);
    }

    fn jump_to_settings_search_target(
        &mut self,
        target: SettingsTarget,
        kb_focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_settings_tab(target.tab(), kb_focused, Some(window), cx);
        match target {
            SettingsTarget::General(view) => return self.show_general_view(view, window, cx),
            SettingsTarget::Plugins(view) => return self.show_plugins_view(view, window, cx),
            SettingsTarget::Appearance(view) => self.overlays.appearance_view = view,
            SettingsTarget::Playback(view) => self.overlays.playback_view = view,
            SettingsTarget::Tracks(view) => self.overlays.tracks_view = view,
            SettingsTarget::Shortcuts | SettingsTarget::About => {}
        }
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn move_settings_search_focus(
        &mut self,
        delta: isize,
        cx: &mut Context<Self>,
    ) -> bool {
        let len = settings_hits(self.form_value(settings_keys::GLOBAL_SEARCH)).count();
        let next = ListCursor::move_by(self.overlays.settings_search_index, delta, len);
        self.select_settings_hit(next, cx)
    }

    pub(in crate::ui) fn activate_settings_search_hit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let hits = settings_hits(self.form_value(settings_keys::GLOBAL_SEARCH));
        // The visible cursor clamps to the final hit when the query shrinks.
        let ix = self.overlays.settings_search_index.unwrap_or(0);
        let Some(entry) = hits.take(ix.saturating_add(1)).last() else {
            return false;
        };
        self.jump_to_settings_search_target(entry.target, true, window, cx);
        true
    }

    pub(in crate::ui) fn handle_settings_alt_digit(
        &mut self,
        key: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = settings_tab_for_digit(key) else {
            return false;
        };
        self.switch_settings_tab(tab, true, None, cx);
        true
    }

    pub(in crate::ui) fn handle_settings_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match key {
            "[" => {
                let next = step_settings_tab(self.overlays.settings_tab, -1);
                self.switch_settings_tab(next, true, Some(window), cx);
                true
            }
            "]" => {
                let next = step_settings_tab(self.overlays.settings_tab, 1);
                self.switch_settings_tab(next, true, Some(window), cx);
                true
            }
            "up" | "down" => {
                let delta = if key == "down" { 1 } else { -1 };
                self.move_settings_search_focus(delta, cx)
            }
            "home" | "end" => {
                let len = settings_hits(self.form_value(settings_keys::GLOBAL_SEARCH)).count();
                self.select_settings_hit(ListCursor::edge(key == "end", len), cx)
            }
            "enter" => self.activate_settings_search_hit(window, cx),
            _ => false,
        }
    }
}

pub(in crate::ui) fn render_settings(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let rail_w = (156. * t.ui_scale.max(1.)).round().clamp(156., 204.);
    let is_recording = m.overlays.recording_shortcut.is_some();
    let cur_tab = m.overlays.settings_tab;
    let recorder_focus = m.text_inputs.recorder_focus.clone();
    let blocked_configs = m.app.write_blocked_configs();
    let pending_save = m.app.workbench().settings_save_pending();
    let global_query = m.form_value(settings_keys::GLOBAL_SEARCH).trim();
    let tab_kb_focused = m.overlays.settings_tab_kb_focused;

    let searching = !global_query.is_empty();
    // GPUI indexes direct scroll children. Keep the optional warning and heading
    // together at index zero so a pending save cannot shift a selected result.
    let header = vstack(if searching { 8. } else { 14. })
        .w_full()
        .flex_none()
        .when(!blocked_configs.is_empty() || pending_save, |d| {
            d.child(render_save_warning(
                model,
                m,
                pending_save,
                &blocked_configs,
                t,
            ))
        });
    let page_items = if searching {
        render_global_search_results(header, model, global_query, t, cx)
    } else {
        let page = match cur_tab {
            SettingsTab::General => general::settings_general(model, t, cx).into_any_element(),
            SettingsTab::Appearance => {
                appearance::settings_appearance(model, window, t, cx).into_any_element()
            }
            SettingsTab::Playback => playback::settings_playback(model, t, cx).into_any_element(),
            SettingsTab::Tracks => tracks::settings_tracks(model, window, t, cx).into_any_element(),
            SettingsTab::Shortcuts => {
                shortcuts::settings_shortcuts(model, window, t, cx).into_any_element()
            }
            SettingsTab::Plugins => {
                plugins::settings_plugins(model, window, t, cx).into_any_element()
            }
            SettingsTab::About => about::settings_about(model, t, cx).into_any_element(),
        };
        vec![header.child(page).into_any_element()]
    };

    let nav_search = div()
        .w_full()
        .flex_none()
        .px(px(8.))
        .pb(px(6.))
        .child(render_text_field(
            model,
            TextFieldSpec {
                id: "settings-global-search".into(),
                kind: TextFieldKind::Form {
                    key: settings_keys::GLOBAL_SEARCH.into(),
                    seed: None,
                    secret: false,
                    on_enter: Some(Rc::new(|this, w, cx| {
                        if !this.activate_settings_search_hit(w, cx) {
                            this.blur_modal_form_focus(w, cx);
                        }
                    })),
                },
                placeholder: s_str::search_placeholder(loc).into(),
                height: t.control_h_sm,
                leading_icon: Some(Icon::Search),
                borderless: false,
            },
            Some(window),
            cx,
        ));

    #[cfg(any(debug_assertions, feature = "devtools"))]
    let nav_search = nav_search.relative().child(settings_probe(model, 4));

    let nav_rail = div()
        .id("settings-nav-rail")
        .w(px(rail_w))
        .min_w(px(110.))
        .max_w(gpui::relative(0.32))
        .flex_none()
        .h_full()
        .overflow_y_scroll()
        .py(px(8.))
        .bg(t.window_bg)
        .border_r_1()
        .border_color(t.line)
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(nav_search)
        .children(SETTINGS_TABS.iter().map(|&tab| {
            let label = s_str::tab_label(loc, tab);
            let active = global_query.is_empty() && cur_tab == tab;
            select_row(
                ("settings-tab", tab as usize),
                label,
                None,
                active,
                active && tab_kb_focused,
                false,
                t,
                cx,
            )
            .px(px(12.))
            .when(active, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(5.))
                        .bottom(px(5.))
                        .w(px(2.))
                        .bg(t.accent),
                )
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.switch_settings_tab(tab, false, Some(w), cx);
            }))
        }));

    let pinned_banners = if global_query.is_empty() && cur_tab == SettingsTab::Shortcuts {
        shortcuts::render_pinned_banners(model, t, cx)
    } else {
        None
    };

    let right_pane = div()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .bg(t.panel)
        .flex()
        .flex_col()
        .when_some(pinned_banners, |d, banners| {
            d.child(
                div()
                    .flex_none()
                    .w_full()
                    .px(px(18.))
                    .pt(px(12.))
                    .pb(px(10.))
                    .bg(t.panel)
                    .border_b_1()
                    .border_color(t.line)
                    .flex()
                    .flex_col()
                    .child(banners),
            )
        })
        .child(
            div()
                .id("settings-scroll")
                .track_scroll(&m.overlays.settings_scroll)
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .p(px(18.))
                .gap(px(8.))
                .children(page_items),
        );

    let mut content = div()
        .id("settings-body")
        .size_full()
        .flex()
        .child(nav_rail)
        .child(right_pane);

    if is_recording {
        let mut kc = KeyContext::default();
        kc.add("ShortcutRecorder");
        kc.add("TextInput");
        content = content
            .track_focus(&recorder_focus)
            .key_context(kc)
            .on_key_down(model_listener(
                model,
                WindowShell::handle_shortcut_recorder_key,
            ));
    }

    content
}

#[cfg(test)]
mod tests {
    use super::settings_hits;
    use crate::ui::state::{GeneralView, SettingsTarget};
    use iris_core::locale::UiLocale;

    #[test]
    fn account_and_telemetry_search_opens_the_account_page() {
        for (locale, query) in [
            (UiLocale::En, "private github"),
            (UiLocale::ZhHans, "账号 绑定"),
            (UiLocale::En, "telemetry"),
            (UiLocale::ZhHans, "上传 错误"),
        ] {
            let mut matches = settings_hits(query);
            assert_eq!(
                matches.next().map(|entry| entry.target),
                Some(SettingsTarget::General(GeneralView::Account)),
                "{query} ({locale:?})"
            );
        }
    }

    #[test]
    fn settings_search_matches_bilingual_multi_token_queries_and_rejects_empty() {
        assert!(settings_hits("   ").next().is_none());
        assert!(settings_hits("THEME").next().is_some());
        assert!(settings_hits("快捷键").next().is_some());
        assert!(settings_hits("preset workspace").next().is_some());
        assert!(settings_hits("nonexistent_xyz_token").next().is_none());
    }
}
