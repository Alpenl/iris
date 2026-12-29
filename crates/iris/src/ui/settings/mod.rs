//! Settings content shared by all player-owned settings windows.

mod about;
mod account;
mod appearance;
mod backup;
pub(in crate::ui) use self::backup::BackupRestore;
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
use super::kit::{hbetween, hstack, text_label, vstack};
use super::nav::ListCursor;
use super::state::{PluginsView, SettingsTab, SettingsTarget, ShortcutFilter, settings_keys};
use super::strings::settings::{self as s_str, Setting, SettingsSearchEntry};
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

/// Direct children of the GPUI scroll container. Headings and conditional
/// rows contribute to the index without hard-coded offsets or pixel estimates.
#[derive(Default)]
struct Rows(Vec<(Option<Setting>, AnyElement)>);

impl Rows {
    fn push(&mut self, id: Setting, row: impl IntoElement) {
        self.0.push((Some(id), row.into_any_element()));
    }

    fn plain(&mut self, row: impl IntoElement) {
        self.0.push((None, row.into_any_element()));
    }

    fn index_of(&self, id: Setting) -> Option<usize> {
        self.0.iter().position(|(row, _)| *row == Some(id))
    }

    fn section(&mut self, title: &'static str, t: ThemeTokens) {
        self.plain(text_label(title, t.text_sm, t.text_muted).mt(px(6.)));
    }

    fn back(
        &mut self,
        model: &Entity<WindowShell>,
        target: SettingsTarget,
        loc: UiLocale,
        t: ThemeTokens,
    ) {
        let root = SettingsTarget::root(target.tab());
        self.plain(
            hstack(8.)
                .w_full()
                .pb(px(10.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    chip_button(
                        "settings-back",
                        format!("‹  {}", s_str::tab_label(loc, target.tab())),
                        false,
                        t,
                    )
                    .on_click(model_listener(model, move |this, _, w, cx| {
                        this.navigate_settings(root, false, Some(w), cx)
                    })),
                )
                .child(text_label("/", t.text_md, t.text_dim))
                .child(text_label(
                    s_str::sub_view_label(loc, target).expect("subpage"),
                    t.text_md,
                    t.text,
                )),
        );
    }

    fn disclosure(
        &mut self,
        model: &Entity<WindowShell>,
        advanced: SettingsTarget,
        changed: &[bool],
        t: ThemeTokens,
        cx: &App,
    ) -> bool {
        let shell = model.read(cx);
        let loc = shell.ui_locale();
        let open = shell.settings_target() == advanced;
        let total = changed.len();
        let modified = changed.iter().filter(|&&v| v).count();
        let title = loc.pick("高级", "Advanced");
        let count = match loc {
            UiLocale::En => format!("{total} options"),
            UiLocale::ZhHans => format!("{total} 项"),
        };
        self.plain(
            hstack(10.)
                .id("settings-advanced")
                .w_full()
                .py(px(12.))
                .border_t_1()
                .border_b_1()
                .border_color(t.line)
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .role(Role::Button)
                .aria_label(title)
                .child(text_label(
                    if open { "⌄" } else { "›" },
                    t.text_md,
                    t.text_dim,
                ))
                .child(text_label(title, t.text_md, t.text))
                .child(text_label(count, t.text_sm, t.text_dim))
                .when(modified > 0, |row| {
                    row.child(text_label(
                        match loc {
                            UiLocale::ZhHans => format!("已改 {modified} 项"),
                            UiLocale::En => format!("{modified} changed"),
                        },
                        t.text_sm,
                        t.accent,
                    ))
                })
                .on_click(model_listener(model, move |this, _, w, cx| {
                    let Some(next) = this.settings_target().toggle_disclosure(advanced) else {
                        return;
                    };
                    this.set_settings_target(next);
                    this.overlays.clear_pending_confirm();
                    this.reconcile_input_focus(w, cx);
                    this.notify_ui(cx);
                })),
        );
        open
    }
}

fn subpage_link(
    model: &Entity<WindowShell>,
    target: SettingsTarget,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let title = s_str::sub_view_label(loc, target).expect("subpage");
    hbetween(8.)
        .id(SharedString::from(format!("settings-link-{target:?}")))
        .w_full()
        .py(px(7.))
        .border_b_1()
        .border_color(t.line)
        .role(Role::Button)
        .aria_label(title)
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .child(text_label(title, t.text_md, t.text))
        .child(text_label("›", t.text_md, t.text_muted))
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.navigate_settings(target, false, Some(w), cx)
        }))
        .into_any_element()
}

/// Small inline menus are mounted with their owner, so they also disappear
/// when a package, preset, or settings page goes away.
#[derive(IntoElement)]
struct MoreActions {
    id: SharedString,
    loc: UiLocale,
    t: ThemeTokens,
    actions: AnyElement,
}

impl gpui::RenderOnce for MoreActions {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            loc,
            t,
            actions,
        } = self;
        let state = window.use_keyed_state(id.clone(), cx, |_, _| false);
        let open = *state.read(cx);
        let weak = state.downgrade();
        hstack(6.)
            .flex_wrap()
            .max_w_full()
            .when(open, |d| d.child(actions))
            .child(
                chip_button(id, "···", open, t)
                    .tooltip(super::kit::tip_in(t, loc.pick("更多", "More"), None))
                    .on_click_in_row(move |_, _, cx| {
                        let _ = weak.update(cx, |open, cx| {
                            *open = !*open;
                            cx.notify();
                        });
                    }),
            )
    }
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

#[derive(Clone, Copy)]
enum Hit {
    Setting(SettingsSearchEntry),
    Shortcut(&'static str),
}
impl Hit {
    fn target(self) -> SettingsTarget {
        match self {
            Self::Setting(e) => e.target,
            Self::Shortcut(_) => SettingsTarget::Shortcuts,
        }
    }
    fn title(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Setting(e) => e.title(loc),
            Self::Shortcut(id) => super::strings::actions::action_title(loc, id),
        }
    }
    fn id(self) -> SharedString {
        match self {
            Self::Setting(e) => format!("settings-hit-{:?}", e.id).into(),
            Self::Shortcut(id) => format!("settings-key-{id}").into(),
        }
    }
}

fn settings_hits(query: &str, safe_mode: bool) -> Vec<Hit> {
    let mut query = super::SearchQuery::new(query);
    if query.is_empty() {
        return vec![];
    }
    // Direct labels come before section names and incidental matches in
    // descriptions. Within a tier retain the same order as the settings pages.
    let mut hits = vec![];
    let mut sections = vec![];
    let mut keywords = vec![];
    for &entry in s_str::SETTINGS_SEARCH_INDEX {
        if safe_mode
            && matches!(entry.target, SettingsTarget::Plugins(view) if view != PluginsView::Installed)
        {
            continue;
        }
        let zh = s_str::search_target_badge(UiLocale::ZhHans, entry.target);
        let en = s_str::search_target_badge(UiLocale::En, entry.target);
        if query.matches([
            entry.title(UiLocale::ZhHans),
            entry.title(UiLocale::En),
            entry.keywords,
            zh.as_str(),
            en.as_str(),
        ]) {
            let tier = if query.matches([entry.title(UiLocale::ZhHans), entry.title(UiLocale::En)])
            {
                &mut hits
            } else if query.matches([zh.as_str(), en.as_str()]) {
                &mut sections
            } else {
                &mut keywords
            };
            tier.push(Hit::Setting(entry));
        }
    }
    hits.extend(sections);
    hits.extend(keywords);
    for action in iris_core::keymap::actions() {
        let hit = Hit::Shortcut(action.id);
        if query.matches([
            hit.title(UiLocale::ZhHans),
            hit.title(UiLocale::En),
            action.id,
            super::strings::actions::action_search_keywords(action.id),
            "快捷键 shortcuts",
        ]) {
            hits.push(hit);
        }
    }
    hits
}

#[cfg(test)]
pub(in crate::ui) fn matching_settings_entries(
    loc: UiLocale,
    query: &str,
) -> Vec<(SettingsTab, &'static str, String)> {
    settings_hits(query, false)
        .into_iter()
        .map(|hit| {
            (
                hit.target().tab(),
                hit.title(loc),
                s_str::search_target_badge(loc, hit.target()),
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
    let hits = settings_hits(query, m.app.is_safe_mode());
    let selected = ListCursor::clamp(m.overlays.settings_search_index, hits.len()).unwrap_or(0);
    let mut items = vec![header.into_any_element()];
    if hits.is_empty() {
        let empty = match loc {
            UiLocale::ZhHans => format!("没有找到“{query}”"),
            UiLocale::En => format!("No results for “{query}”"),
        };
        items.push(text_label(empty, t.text_md, t.text_muted).into_any_element());
    }
    items.extend(hits.into_iter().enumerate().map(|(ix, hit)| {
        hbetween(8.)
            .id(hit.id())
            .w_full()
            .flex_none()
            .flex_wrap()
            .px(px(6.))
            .py(px(9.))
            .border_b_1()
            .border_color(t.line)
            .cursor_pointer()
            .when(ix == selected, |d| d.bg(t.hover))
            .hover(|s| s.bg(t.hover))
            .child(text_label(hit.title(loc), t.text_md, t.text))
            .child(text_label(
                s_str::search_target_badge(loc, hit.target()),
                t.text_sm,
                t.text_muted,
            ))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.jump_to_settings_search_target(hit, false, w, cx)
            }))
            .into_any_element()
    }));
    items
}

impl WindowShell {
    fn settings_target(&self) -> SettingsTarget {
        self.settings_target_for(self.overlays.settings_tab)
    }

    fn settings_target_for(&self, tab: SettingsTab) -> SettingsTarget {
        let ov = &self.overlays;
        match tab {
            SettingsTab::General => SettingsTarget::General(ov.general_view),
            SettingsTab::Appearance => SettingsTarget::Appearance(ov.appearance_view),
            SettingsTab::Playback => SettingsTarget::Playback(ov.playback_view),
            SettingsTab::Tracks => SettingsTarget::Tracks(ov.tracks_view),
            SettingsTab::Plugins => SettingsTarget::Plugins(ov.plugins_view),
            SettingsTab::Shortcuts => SettingsTarget::Shortcuts,
            SettingsTab::About => SettingsTarget::About,
        }
    }

    fn set_settings_target(&mut self, target: SettingsTarget) {
        self.overlays.settings_tab = target.tab();
        match target {
            SettingsTarget::General(view) => self.overlays.general_view = view,
            SettingsTarget::Appearance(view) => self.overlays.appearance_view = view,
            SettingsTarget::Playback(view) => self.overlays.playback_view = view,
            SettingsTarget::Tracks(view) => self.overlays.tracks_view = view,
            SettingsTarget::Plugins(view) => self.overlays.plugins_view = view,
            SettingsTarget::Shortcuts | SettingsTarget::About => {}
        }
    }

    pub(super) fn back_from_settings_page(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlays.dialog_in_settings
            || self.overlays.recording_shortcut.is_some()
            || self
                .text_inputs
                .active_form_key()
                .is_some_and(|key| key.starts_with(settings_keys::PREFIX))
            || !self
                .form_value(settings_keys::GLOBAL_SEARCH)
                .trim()
                .is_empty()
        {
            return false;
        }
        let target = self.settings_target();
        if s_str::sub_view_label(self.ui_locale(), target).is_none() {
            return false;
        }
        self.navigate_settings(SettingsTarget::root(target.tab()), false, Some(w), cx);
        true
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
        let requested = tab.map(|tab| self.settings_target_for(tab));
        if opening {
            self.overlays
                .open_settings_with_inputs(None, &mut self.text_inputs);
        } else {
            self.overlays.close_all_with_inputs(&mut self.text_inputs);
        }
        if let Some(target) = requested {
            self.navigate_settings(target, false, None, cx);
        } else if opening {
            self.navigate_settings(
                SettingsTarget::root(self.overlays.settings_tab),
                false,
                None,
                cx,
            );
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
        self.set_settings_target(SettingsTarget::root(self.overlays.settings_tab));
        self.clear_settings_transient_fields();
        if self.overlays.dialog_in_settings {
            self.overlays.close_dialog(&mut self.text_inputs);
        }
        self.overlays.close_settings();
    }

    fn navigate_settings(
        &mut self,
        target: SettingsTarget,
        kb_focused: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.clear_settings_transient_fields();
        self.overlays.recording_shortcut = None;
        self.overlays.shortcut_conflict = None;
        self.overlays.shortcut_filter = ShortcutFilter::All;
        self.overlays.clear_pending_confirm();
        self.overlays.plugin_detail = None;
        if self.overlays.settings_tab != target.tab() {
            self.set_settings_target(SettingsTarget::root(self.overlays.settings_tab));
        }
        self.set_settings_target(target);
        match target {
            SettingsTarget::General(_) => self.refresh_general_controls(cx),
            SettingsTarget::Plugins(PluginsView::Discover) => self.refresh_directory_on_open(cx),
            _ => {}
        }
        self.overlays.settings_tab_kb_focused = kb_focused;
        self.overlays.reset_settings_scroll();
        if let Some(w) = window {
            self.reconcile_input_focus(w, cx);
        }
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn switch_settings_tab(
        &mut self,
        tab: SettingsTab,
        kb_focused: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.navigate_settings(SettingsTarget::root(tab), kb_focused, window, cx);
    }

    fn jump_to_settings_search_target(
        &mut self,
        hit: Hit,
        kb_focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_settings(hit.target(), kb_focused, Some(window), cx);
        match hit {
            Hit::Setting(e) => {
                if let Some(view) = window
                    .root::<super::settings_window::SettingsWindow>()
                    .flatten()
                {
                    view.update(cx, |view, cx| {
                        view.reveal = Some(e.id);
                        cx.notify();
                    });
                }
            }
            Hit::Shortcut(_) => {
                self.set_form_value(settings_keys::SHORTCUT_FILTER, hit.title(self.ui_locale()));
                self.notify_ui(cx);
            }
        }
    }

    pub(in crate::ui) fn move_settings_search_focus(
        &mut self,
        delta: isize,
        cx: &mut Context<Self>,
    ) -> bool {
        let len = settings_hits(
            self.form_value(settings_keys::GLOBAL_SEARCH),
            self.app.is_safe_mode(),
        )
        .len();
        let next = ListCursor::move_by(
            Some(self.overlays.settings_search_index.unwrap_or(0)),
            delta,
            len,
        );
        self.select_settings_hit(next, cx)
    }

    pub(in crate::ui) fn activate_settings_search_hit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let hits = settings_hits(
            self.form_value(settings_keys::GLOBAL_SEARCH),
            self.app.is_safe_mode(),
        );
        // The visible cursor clamps to the final hit when the query shrinks.
        let ix = self.overlays.settings_search_index.unwrap_or(0);
        let Some(entry) = hits.get(ix.min(hits.len().saturating_sub(1))).copied() else {
            return false;
        };
        self.jump_to_settings_search_target(entry, true, window, cx);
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
                let len = settings_hits(
                    self.form_value(settings_keys::GLOBAL_SEARCH),
                    self.app.is_safe_mode(),
                )
                .len();
                self.select_settings_hit(ListCursor::edge(key == "end", len), cx)
            }
            "enter" => self.activate_settings_search_hit(window, cx),
            _ => false,
        }
    }
}

pub(in crate::ui) fn render_settings(
    model: &Entity<WindowShell>,
    reveal: Option<Setting>,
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
    // Search always reserves child zero for a possible save warning.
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
        let mut rows = Rows::default();
        if pending_save || !blocked_configs.is_empty() {
            rows.plain(header);
        }
        match cur_tab {
            SettingsTab::General => general::settings_general(&mut rows, model, t, cx),
            SettingsTab::Appearance => {
                appearance::settings_appearance(&mut rows, model, window, t, cx)
            }
            SettingsTab::Playback => playback::settings_playback(&mut rows, model, t, cx),
            SettingsTab::Tracks => tracks::settings_tracks(&mut rows, model, window, t, cx),
            SettingsTab::Shortcuts => rows.push(
                Setting::Shortcuts,
                shortcuts::settings_shortcuts(model, window, t, cx),
            ),
            SettingsTab::Plugins => plugins::settings_plugins(&mut rows, model, window, t, cx),
            SettingsTab::About => about::settings_about(&mut rows, model, t, cx),
        }
        let selected = reveal.and_then(|id| rows.index_of(id));
        if let Some(ix) = selected {
            m.overlays.settings_scroll.scroll_to_top_of_item(ix);
        }
        rows.0
            .into_iter()
            .enumerate()
            .map(|(ix, (_, row))| {
                div()
                    .w_full()
                    .flex_none()
                    .when(selected == Some(ix), |d| d.bg(t.hover))
                    .child(row)
                    .into_any_element()
            })
            .collect()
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

    let right_pane = div()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .bg(t.panel)
        .flex()
        .flex_col()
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
    use super::{Hit, Setting, UiLocale, s_str, settings_hits};
    use crate::ui::state::{
        AppearanceView, GeneralView, PlaybackView, PluginsView, SettingsTarget, TracksView,
    };

    fn destination(query: &str, id: Setting) -> SettingsTarget {
        settings_hits(query, false)
            .into_iter()
            .find_map(|hit| match hit {
                Hit::Setting(entry) if entry.id == id => Some(entry.target),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {id:?} for {query}"))
    }

    #[test]
    fn direct_names_and_section_titles_outrank_incidental_keywords() {
        for (query, expected) in [
            (
                "presets",
                SettingsTarget::Appearance(AppearanceView::Presets),
            ),
            ("预设", SettingsTarget::Appearance(AppearanceView::Presets)),
            ("history", SettingsTarget::General(GeneralView::History)),
            ("历史", SettingsTarget::General(GeneralView::History)),
        ] {
            assert!(
                matches!(settings_hits(query, false).first(), Some(Hit::Setting(e)) if e.target == expected),
                "{query}"
            );
        }
        assert_eq!(
            destination("presets backup", Setting::Backup),
            SettingsTarget::General(GeneralView::Backup)
        );
    }

    #[test]
    fn overview_and_disclosure_rows_have_distinct_search_destinations() {
        use SettingsTarget::*;
        for (advanced, primary_count, advanced_count) in [
            (Appearance(AppearanceView::Advanced), 7, 9),
            (Playback(PlaybackView::Advanced), 10, 17),
            (Tracks(TracksView::Advanced), 2, 11),
        ] {
            let overview = advanced.collapsed().unwrap();
            assert_eq!(overview, SettingsTarget::root(advanced.tab()));
            assert_eq!(overview.collapsed(), None);
            let count = |target| {
                s_str::SETTINGS_SEARCH_INDEX
                    .iter()
                    .filter(|entry| entry.target == target)
                    .count()
            };
            assert_eq!(
                (count(overview), count(advanced)),
                (primary_count, advanced_count)
            );
        }
        assert_eq!(
            General(GeneralView::BackupAdvanced).collapsed(),
            Some(General(GeneralView::Backup))
        );
        assert_eq!(
            Plugins(PluginsView::Advanced).collapsed(),
            Some(Plugins(PluginsView::Installed))
        );
        assert_eq!(Appearance(AppearanceView::Presets).collapsed(), None);
    }

    #[test]
    fn reveal_indexes_count_conditional_rows_and_never_substitute_an_unrelated_row() {
        for warning in [false, true] {
            let mut rows = super::Rows::default();
            if warning {
                rows.plain(gpui::div());
            }
            rows.push(Setting::SubFont, gpui::div());
            rows.plain(gpui::div());
            assert_eq!(rows.index_of(Setting::Shadow), None);
            rows.push(Setting::Border, gpui::div());
            rows.push(Setting::Shadow, gpui::div());
            assert_eq!(
                rows.index_of(Setting::Shadow),
                Some(3 + usize::from(warning))
            );
        }
    }

    #[test]
    fn disclosures_are_reversible_and_cannot_switch_pages() {
        for &entry in s_str::SETTINGS_SEARCH_INDEX {
            let advanced = entry.target;
            let Some(base) = advanced.collapsed() else {
                continue;
            };
            assert_eq!(base.toggle_disclosure(advanced), Some(advanced));
            assert_eq!(advanced.toggle_disclosure(advanced), Some(base));
            assert_eq!(base.toggle_disclosure(base), None);
            assert_eq!(SettingsTarget::About.toggle_disclosure(advanced), None);
        }
    }

    #[test]
    fn every_setting_can_be_found_in_either_language() {
        for entry in s_str::SETTINGS_SEARCH_INDEX {
            for title in [entry.title(UiLocale::En), entry.title(UiLocale::ZhHans)] {
                assert_eq!(destination(title, entry.id), entry.target);
            }
        }
    }

    #[test]
    fn search_navigates_to_the_rendered_owner_and_skips_unavailable_plugin_pages() {
        use SettingsTarget::*;
        assert_eq!(
            destination("private github", Setting::Account),
            General(GeneralView::Account)
        );
        assert_eq!(
            destination("上传 错误", Setting::Errors),
            General(GeneralView::Basic)
        );
        assert_eq!(
            destination("telemetry", Setting::Telemetry),
            General(GeneralView::Basic)
        );
        assert_eq!(destination("上传 错误", Setting::Upload), About);
        assert_eq!(
            destination("clipboard restore", Setting::Paste),
            General(GeneralView::BackupAdvanced)
        );
        assert_eq!(
            destination("finder 缩略图", Setting::Thumbnails),
            General(GeneralView::Files)
        );
        assert_eq!(
            destination("plugin developer", Setting::Developer),
            Plugins(PluginsView::Advanced)
        );
        assert_eq!(
            destination("字幕 阴影", Setting::Shadow),
            Tracks(TracksView::Advanced)
        );
        assert_eq!(
            destination("MONOSPACE font", Setting::MonoFont),
            Appearance(AppearanceView::Advanced)
        );
        assert_eq!(
            destination("folder skip", Setting::Outro),
            Playback(PlaybackView::Advanced)
        );
        assert_eq!(
            destination("iris-plugins", Setting::Discover),
            Plugins(PluginsView::Discover)
        );
        assert!(
            !settings_hits("iris-plugins", true)
                .iter()
                .any(|h| matches!(h.target(), Plugins(_)))
        );
        assert!(
            settings_hits("快捷键", false)
                .iter()
                .any(|h| matches!(h, Hit::Shortcut(_)))
        );
        assert!(settings_hits("   ", false).is_empty());
        assert!(settings_hits("nonexistent_xyz_token", false).is_empty());
    }
}
