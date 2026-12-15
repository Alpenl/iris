//! Centralized IME single-line text input hub (`TextInputHub`), shared
//! `render_text_field` widget across Search, Palette, and Forms, and direct
//! `WindowShell` / `EntityInputHandler` integration.

use crate::ui::kit::IconSize;
use std::cell::RefCell;
use std::ops::{Deref, DerefMut, Range};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, ContentMask, Context, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Font, InteractiveElement, IntoElement, KeyContext,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, Rgba, ScrollHandle, ShapedLine, SharedString, StatefulInteractiveElement, Styled,
    TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, canvas, div, fill, point,
    prelude::FluentBuilder, px, size,
};

use super::super::WindowShell;
use super::super::actions::{OsCopy, OsCut, OsPaste, OsSelectAll};
use super::super::state::settings_keys;
use super::super::views::model_listener;
use super::text_buffer::compute_scroll_x;
pub(in crate::ui) use super::text_buffer::{TextInputBuffers, TextInputState};
use super::{icon, tip};
use crate::assets::Icon;
use crate::platform::IS_MACOS;
use crate::theme::ThemeTokens;

pub(in crate::ui) type FormEnterCallback =
    Rc<dyn Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveSlot {
    Search,
    Palette,
    Form,
}

#[derive(Clone)]
struct PaintedTextLayout {
    bounds: Bounds<Pixels>,
    origin: Point<Pixels>,
    line_height: Pixels,
    line: ShapedLine,
}

struct ActiveTextLayout {
    slot: ActiveSlot,
    form_key: Option<String>,
    painted: PaintedTextLayout,
}

impl ActiveTextLayout {
    fn matches(&self, slot: ActiveSlot, active_form_key: Option<&str>) -> bool {
        self.slot == slot
            && (slot != ActiveSlot::Form || self.form_key.as_deref() == active_form_key)
    }
}

pub(in crate::ui) struct TextInputHub {
    pub(in crate::ui) overlay_focus: FocusHandle,
    pub(in crate::ui) search_focus: FocusHandle,
    pub(in crate::ui) palette_focus: FocusHandle,
    pub(in crate::ui) form_focus: FocusHandle,
    pub(in crate::ui) recorder_focus: FocusHandle,
    pub(in crate::ui) buffers: TextInputBuffers,
    pub(in crate::ui) modal_scroll: ScrollHandle,
    modal_scroll_tag: RefCell<Option<String>>,
    active_layout: Rc<RefCell<Option<ActiveTextLayout>>>,
    dragging_slot: Option<(ActiveSlot, Option<String>)>,
}

impl Deref for TextInputHub {
    type Target = TextInputBuffers;

    fn deref(&self) -> &Self::Target {
        &self.buffers
    }
}

impl DerefMut for TextInputHub {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.buffers
    }
}

impl TextInputHub {
    pub(in crate::ui) fn new(cx: &mut Context<WindowShell>) -> Self {
        Self {
            overlay_focus: cx.focus_handle(),
            search_focus: cx.focus_handle(),
            palette_focus: cx.focus_handle(),
            form_focus: cx.focus_handle(),
            recorder_focus: cx.focus_handle(),
            buffers: TextInputBuffers::default(),
            modal_scroll: ScrollHandle::new(),
            modal_scroll_tag: RefCell::new(None),
            active_layout: Rc::new(RefCell::new(None)),
            dragging_slot: None,
        }
    }

    /// Returns the shared plugin-modal scroll handle, resetting scroll offset to the top
    /// whenever the active modal identity changes.
    pub(in crate::ui) fn modal_scroll_for(&self, tag: &str) -> ScrollHandle {
        let mut cur = self.modal_scroll_tag.borrow_mut();
        if cur.as_deref() != Some(tag) {
            *cur = Some(tag.to_owned());
            self.modal_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.modal_scroll.clone()
    }

    pub(in crate::ui) fn reveal_modal_input(&self, pid: &str, modal: &iris_api::PluginModal) {
        if let Some((_, Some(index))) = self
            .modal_input_targets(pid, modal)
            .into_iter()
            .find(|(key, _)| self.active_form_key.as_ref() == Some(key))
        {
            self.modal_scroll.scroll_to_item(index);
        }
    }

    pub(in crate::ui) fn reset_text_interaction(&mut self) {
        self.dragging_slot = None;
        self.active_layout.borrow_mut().take();
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn focused_form_bounds(&self, window: &Window) -> Option<Bounds<Pixels>> {
        if !self.form_focus.is_focused(window) {
            return None;
        }
        let key = self.active_form_key.as_deref()?;
        self.active_layout
            .borrow()
            .as_ref()
            .filter(|layout| layout.matches(ActiveSlot::Form, Some(key)))
            .map(|layout| layout.painted.bounds)
    }

    pub(in crate::ui) fn is_any_focused(&self, window: &Window) -> bool {
        self.buffers.is_focused_given(
            self.search_focus.is_focused(window),
            self.palette_focus.is_focused(window),
            self.form_focus.is_focused(window),
        )
    }
}

#[derive(Clone)]
pub(in crate::ui) enum TextFieldKind {
    Search,
    Palette,
    Form {
        key: String,
        seed: Option<String>,
        secret: bool,
        on_enter: Option<FormEnterCallback>,
    },
}

pub(in crate::ui) struct TextFieldSpec {
    pub(in crate::ui) id: SharedString,
    pub(in crate::ui) kind: TextFieldKind,
    pub(in crate::ui) placeholder: SharedString,
    pub(in crate::ui) height: Pixels,
    pub(in crate::ui) leading_icon: Option<Icon>,
    pub(in crate::ui) borderless: bool,
}

impl TextFieldSpec {
    pub(in crate::ui) fn form(
        key: String,
        seed: Option<String>,
        placeholder: impl Into<SharedString>,
        secret: bool,
        on_enter: Option<FormEnterCallback>,
    ) -> Self {
        Self {
            id: SharedString::from(format!("form:{key}")),
            kind: TextFieldKind::Form {
                key,
                seed,
                secret,
                on_enter,
            },
            placeholder: placeholder.into(),
            height: px(30.),
            leading_icon: None,
            borderless: false,
        }
    }
}

fn active_slot(shell: &WindowShell, window: &Window) -> Option<ActiveSlot> {
    let ti = &shell.text_inputs;
    if shell.overlays.palette_open && ti.palette_focus.is_focused(window) {
        Some(ActiveSlot::Palette)
    } else if ti.search_open && ti.search_focus.is_focused(window) {
        Some(ActiveSlot::Search)
    } else if ti.form_focus.is_focused(window) && ti.active_form_key.is_some() {
        Some(ActiveSlot::Form)
    } else {
        None
    }
}

fn slot_ref(shell: &WindowShell, slot: ActiveSlot) -> Option<&TextInputState> {
    let ti = &shell.text_inputs;
    match slot {
        ActiveSlot::Search => Some(&ti.search_input),
        ActiveSlot::Palette => Some(&ti.palette_input),
        ActiveSlot::Form => ti.form_fields.get(ti.active_form_key.as_deref()?),
    }
}

fn slot_mut(shell: &mut WindowShell, slot: ActiveSlot) -> Option<&mut TextInputState> {
    let buffers = &mut shell.text_inputs.buffers;
    match slot {
        ActiveSlot::Search => Some(&mut buffers.search_input),
        ActiveSlot::Palette => Some(&mut buffers.palette_input),
        ActiveSlot::Form => buffers
            .form_fields
            .get_mut(buffers.active_form_key.as_deref()?),
    }
}

fn slot_focus_handle(shell: &WindowShell, slot: ActiveSlot) -> &FocusHandle {
    match slot {
        ActiveSlot::Search => &shell.text_inputs.search_focus,
        ActiveSlot::Palette => &shell.text_inputs.palette_focus,
        ActiveSlot::Form => &shell.text_inputs.form_focus,
    }
}

fn focus_form_field(
    shell: &mut WindowShell,
    key: String,
    seed: Option<&str>,
    secret: bool,
    window: &mut Window,
    cx: &mut App,
) {
    shell.overlays.recording_shortcut = None;
    let ti = &mut shell.text_inputs;
    let state = ti
        .form_fields
        .entry(key.clone())
        .or_insert_with(|| TextInputState::with_text(seed.unwrap_or("")));
    if secret {
        state.mark_secret();
    }
    ti.active_form_key = Some(key);
    ti.form_focus.focus(window, cx);
}

fn on_slot_edited(shell: &mut WindowShell, slot: ActiveSlot, cx: &mut Context<WindowShell>) {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    if let Some(preview) = shell.control_preview.as_mut() {
        preview.record("field");
        shell.notify_ui(cx);
        return;
    }
    match slot {
        ActiveSlot::Search => {
            shell.catalog_ui.dir_focus_index = None;
            shell.filter_directory_rows(cx);
        }
        ActiveSlot::Palette => {
            shell.overlays.palette_index = 0;
            shell.overlays.palette_scroll.scroll_to_item(0);
        }
        ActiveSlot::Form => {
            if shell.text_inputs.active_form_key.as_deref() == Some(settings_keys::GLOBAL_SEARCH) {
                shell.overlays.settings_search_index = None;
            }
            if shell
                .text_inputs
                .active_form_key
                .as_deref()
                .is_some_and(|key| key.starts_with("modal:"))
            {
                shell.plugin_modal_draft_changed();
            }
            shell.overlays.dialog_error = None;
        }
    }
    shell.notify_ui(cx);
}

fn supports_clear_button(kind: &TextFieldKind) -> bool {
    match kind {
        TextFieldKind::Palette | TextFieldKind::Search => true,
        TextFieldKind::Form { key, .. } => matches!(
            key.as_str(),
            settings_keys::GLOBAL_SEARCH | settings_keys::PLUGIN_DIR_SEARCH | "url"
        ),
    }
}

fn exec_select_all(
    shell: &mut WindowShell,
    slot: ActiveSlot,
    w: &Window,
    cx: &mut Context<WindowShell>,
) {
    if let Some(i) = slot_mut(shell, slot) {
        i.select_all();
    }
    w.notify_text_selection_changed(slot_focus_handle(shell, slot));
    shell.notify_ui(cx);
}

fn clipboard_slot(shell: &mut WindowShell, slot: ActiveSlot) -> Option<&mut TextInputState> {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    if shell.control_preview.is_some() {
        return None;
    }
    slot_mut(shell, slot).filter(|state| state.marked_range.is_none())
}

fn exec_copy(shell: &mut WindowShell, slot: ActiveSlot, cx: &mut Context<WindowShell>) {
    if let Some(state) = clipboard_slot(shell, slot)
        && let Some(text) = state.clipboard_text(true)
    {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    }
}

fn exec_cut(shell: &mut WindowShell, slot: ActiveSlot, w: &Window, cx: &mut Context<WindowShell>) {
    if let Some(state) = clipboard_slot(shell, slot)
        && let Some(text) = state.clipboard_text(false)
    {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        state.backspace();
        w.notify_text_input_changed(slot_focus_handle(shell, slot));
        on_slot_edited(shell, slot, cx);
    }
}

fn exec_paste(
    shell: &mut WindowShell,
    slot: ActiveSlot,
    w: &Window,
    cx: &mut Context<WindowShell>,
) {
    if let Some(state) = clipboard_slot(shell, slot)
        && let Some(clip) = cx.read_from_clipboard().and_then(|c| c.text())
    {
        state.insert_paste(&clip);
        w.notify_text_input_changed(slot_focus_handle(shell, slot));
        on_slot_edited(shell, slot, cx);
    }
}

fn build_text_runs(
    len: usize,
    marked: Option<Range<usize>>,
    font: Font,
    color: Rgba,
    accent: Rgba,
) -> Vec<TextRun> {
    let make_run = |run_len: usize, underline: Option<UnderlineStyle>| TextRun {
        len: run_len,
        font: font.clone(),
        color: color.into(),
        background_color: None,
        underline,
        strikethrough: None,
    };
    let Some(range) = marked.filter(|r| !r.is_empty() && r.end <= len) else {
        return vec![make_run(len, None)];
    };
    let mut runs = Vec::with_capacity(3);
    if range.start > 0 {
        runs.push(make_run(range.start, None));
    }
    runs.push(make_run(
        range.end - range.start,
        Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(accent.into()),
            wavy: false,
        }),
    ));
    if range.end < len {
        runs.push(make_run(len - range.end, None));
    }
    runs
}

pub(in crate::ui) fn render_text_field(
    model: &Entity<WindowShell>,
    spec: TextFieldSpec,
    window: Option<&Window>,
    cx: &App,
) -> AnyElement {
    let t = ThemeTokens::of(cx);
    let shell = model.read(cx);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let t = shell
        .control_preview
        .as_ref()
        .map_or(t, |preview| preview.tokens());
    let ti = &shell.text_inputs;
    let fallback;
    let (state_ref, focused, focus_handle, ctx_tag, slot_id, form_key_for_layout) = match &spec.kind
    {
        TextFieldKind::Search => (
            &ti.search_input,
            window.is_some_and(|w| ti.search_focus.is_focused(w)),
            ti.search_focus.clone(),
            "SearchInput",
            ActiveSlot::Search,
            None,
        ),
        TextFieldKind::Palette => (
            &ti.palette_input,
            window.is_some_and(|w| ti.palette_focus.is_focused(w)),
            ti.palette_focus.clone(),
            "CommandPalette",
            ActiveSlot::Palette,
            None,
        ),
        TextFieldKind::Form {
            key, seed, secret, ..
        } => {
            let active = ti.active_form_key.as_deref() == Some(key.as_str());
            let is_foc = window.map_or(active, |w| active && ti.form_focus.is_focused(w));
            let st = if let Some(s) = ti.form_fields.get(key) {
                s
            } else {
                fallback = TextInputState::with_text(seed.as_deref().unwrap_or(""));
                &fallback
            };
            if *secret {
                st.mark_secret();
            }
            (
                st,
                is_foc,
                ti.form_focus.clone(),
                "FormInput",
                ActiveSlot::Form,
                Some(key.clone()),
            )
        }
    };

    let is_empty = state_ref.is_empty();
    let shown = SharedString::from(state_ref.display_text());
    let shown_len = shown.len();
    let caret_display = state_ref.display_caret_index();
    let sel_display = state_ref.display_range(&state_ref.selected_range);
    let all_selected = !is_empty && sel_display == (0..shown_len);
    let scroll_x_cell = state_ref.scroll_x_cell();
    let marked_display = state_ref
        .marked_range
        .as_ref()
        .map(|r| state_ref.display_range(r));
    let placeholder = spec.placeholder;
    let font_size = t.text_md;
    let line_height = px((f32::from(font_size) * 1.45).ceil());
    let loc = shell.ui_locale();
    let show_clear = supports_clear_button(&spec.kind) && !is_empty;

    let active_layout = ti.active_layout.clone();
    let field_layout: Rc<RefCell<Option<PaintedTextLayout>>> = Rc::new(RefCell::new(None));
    let paint_field_layout = field_layout.clone();
    let click_layout = field_layout;

    let drag_target = (slot_id, form_key_for_layout.clone());
    let drag_target_click = drag_target.clone();
    let min_field_h = match &spec.kind {
        TextFieldKind::Search | TextFieldKind::Palette => t.control_h_sm,
        TextFieldKind::Form { key, .. } if settings_keys::is_transient(key) => t.control_h_sm,
        TextFieldKind::Form { .. } => t.control_h_md,
    };
    let kind_click = spec.kind.clone();
    let kind_clear = spec.kind.clone();
    let kind_key = spec.kind;
    let clear_id = SharedString::from(format!("{}-clear", spec.id));
    let (focus_ime, entity_ime) = (focus_handle.clone(), model.clone());
    let weak_click = model.downgrade();
    let weak_drag_move = model.downgrade();
    let weak_drag_up = model.downgrade();
    let weak_key = model.downgrade();

    let text_el = canvas(
        move |_, w, _| {
            let font = w.text_style().font();
            let content_line = if shown.is_empty() {
                w.text_system()
                    .shape_line(SharedString::new_static(""), font_size, &[], None)
            } else {
                let runs =
                    build_text_runs(shown.len(), marked_display, font.clone(), t.text, t.accent);
                w.text_system().shape_line(shown, font_size, &runs, None)
            };
            let placeholder_line = (is_empty && !placeholder.is_empty()).then(|| {
                let run = TextRun {
                    len: placeholder.len(),
                    font,
                    color: t.text_dim.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                w.text_system()
                    .shape_line(placeholder, font_size, &[run], None)
            });
            (content_line, placeholder_line)
        },
        move |bounds, (content_line, placeholder_line), w, cx| {
            let caret_x = if is_empty {
                px(0.)
            } else {
                content_line.x_for_index(caret_display)
            };
            let caret_w = px(1.5);
            let scroll_x = if focused {
                let next = compute_scroll_x(
                    scroll_x_cell.get(),
                    f32::from(caret_x),
                    f32::from(content_line.width),
                    f32::from(bounds.size.width),
                    f32::from(caret_w),
                    all_selected,
                );
                scroll_x_cell.set(next);
                px(next)
            } else {
                scroll_x_cell.set(0.0);
                px(0.)
            };
            let origin = point(
                bounds.origin.x - scroll_x,
                bounds.origin.y + (bounds.size.height - line_height) * 0.5,
            );
            w.with_content_mask(Some(ContentMask { bounds }), |w| {
                if focused && !sel_display.is_empty() {
                    let x0 = content_line.x_for_index(sel_display.start);
                    let x1 = content_line.x_for_index(sel_display.end);
                    let sel_bg = Rgba {
                        a: 0.30,
                        ..t.accent
                    };
                    w.paint_quad(fill(
                        Bounds::new(
                            point(origin.x + x0, origin.y),
                            size((x1 - x0).max(px(1.)), line_height),
                        ),
                        sel_bg,
                    ));
                }
                if let Some(ph) = &placeholder_line {
                    let _ = ph.paint(origin, line_height, TextAlign::Left, None, w, cx);
                } else if !is_empty {
                    let _ = content_line.paint(origin, line_height, TextAlign::Left, None, w, cx);
                }
                if focused && sel_display.is_empty() {
                    w.paint_quad(fill(
                        Bounds::new(
                            point(origin.x + caret_x, origin.y + px(1.)),
                            size(caret_w, (line_height - px(2.)).max(px(1.))),
                        ),
                        t.accent,
                    ));
                }
            });
            let painted = PaintedTextLayout {
                bounds,
                origin,
                line_height,
                line: content_line,
            };
            *paint_field_layout.borrow_mut() = Some(painted.clone());
            let drag_painted = painted.clone();
            let drag_target_move = drag_target.clone();
            let drag_target_up = drag_target;
            w.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if !phase.capture() {
                    return;
                }
                let mut handled = false;
                let _ = weak_drag_move.update(cx, |this, cx| {
                    if this.text_inputs.dragging_slot.as_ref() != Some(&drag_target_move) {
                        return;
                    }
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.text_inputs.dragging_slot = None;
                        return;
                    }
                    handled = true;
                    let local_x = (ev.position.x - drag_painted.origin.x).max(px(0.));
                    let display_idx = drag_painted.line.closest_index_for_x(local_x);
                    if let Some(state) = slot_mut(this, slot_id) {
                        let prev_sel = state.selected_range.clone();
                        let prev_rev = state.selection_reversed;
                        state.set_cursor_from_display(display_idx, true);
                        let sel_changed = state.selected_range != prev_sel
                            || state.selection_reversed != prev_rev;
                        let outside_x = ev.position.x < drag_painted.bounds.origin.x
                            || ev.position.x
                                > drag_painted.bounds.origin.x + drag_painted.bounds.size.width;
                        if sel_changed {
                            window.notify_text_selection_changed(slot_focus_handle(this, slot_id));
                        }
                        if sel_changed || outside_x {
                            this.notify_ui(cx);
                        }
                    }
                });
                if handled {
                    cx.stop_propagation();
                }
            });
            w.on_mouse_event(move |ev: &MouseUpEvent, phase, _window, cx| {
                if !phase.capture() || ev.button != MouseButton::Left {
                    return;
                }
                let mut handled = false;
                let _ = weak_drag_up.update(cx, |this, _| {
                    if this.text_inputs.dragging_slot.as_ref() == Some(&drag_target_up) {
                        this.text_inputs.dragging_slot = None;
                        handled = true;
                    }
                });
                if handled {
                    cx.stop_propagation();
                }
            });
            if focused {
                *active_layout.borrow_mut() = Some(ActiveTextLayout {
                    slot: slot_id,
                    form_key: form_key_for_layout,
                    painted,
                });
                w.handle_input(&focus_ime, ElementInputHandler::new(bounds, entity_ime), cx);
            }
        },
    )
    .flex_1()
    .min_w(px(0.))
    .h_full()
    .into_any_element();

    let dismiss_menu = shell.text_field_can_dismiss_menu();
    let clear_btn = show_clear.then(|| {
        div()
            .id(clear_id)
            .when(dismiss_menu, |d| d.occlude())
            .w(px(18.))
            .h(px(18.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius_sm)
            .cursor_pointer()
            .hover(|s| s.bg(t.hover))
            .tooltip(tip(loc.pick("清除", "Clear"), None))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(model_listener(model, move |this, _, w, cx| {
                if !this.claim_text_input(&kind_clear, cx) {
                    return;
                }
                this.text_inputs.dragging_slot = None;
                match &kind_clear {
                    TextFieldKind::Search => {
                        this.text_inputs.search_input.clear();
                        this.text_inputs.search_focus.focus(w, cx);
                        w.notify_text_input_changed(&this.text_inputs.search_focus);
                        this.clear_directory_search(cx);
                    }
                    TextFieldKind::Palette => {
                        this.text_inputs.palette_input.clear();
                        this.text_inputs.palette_focus.focus(w, cx);
                        w.notify_text_input_changed(&this.text_inputs.palette_focus);
                        on_slot_edited(this, ActiveSlot::Palette, cx);
                    }
                    TextFieldKind::Form {
                        key, seed, secret, ..
                    } => {
                        focus_form_field(this, key.clone(), seed.as_deref(), *secret, w, cx);
                        if let Some(state) = this.text_inputs.form_fields.get_mut(key) {
                            state.clear();
                        }
                        w.notify_text_input_changed(&this.text_inputs.form_focus);
                        on_slot_edited(this, ActiveSlot::Form, cx);
                    }
                }
            }))
            .child(icon(Icon::Close, IconSize::Sm, t.text_dim, t))
    });

    let field_h = px(f32::from(spec.height).max(f32::from(min_field_h)));
    let accent_ring =
        focused && !(slot_id == ActiveSlot::Search && shell.catalog_ui.dir_focus_index.is_some());
    let mut el = div()
        .id(spec.id)
        .relative()
        .h(field_h)
        .min_h(field_h)
        .w_full()
        .min_w(px(0.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(6.))
        .cursor_text()
        .when(!spec.borderless, |d| {
            d.rounded(t.radius_md)
                .bg(t.window_bg)
                .border_1()
                .border_color(if accent_ring { t.accent } else { t.line_strong })
                .hover(|s| s.border_color(if accent_ring { t.accent } else { t.text_faint }))
        })
        .when_some(spec.leading_icon, |d, g| {
            d.child(icon(
                g,
                IconSize::Sm,
                if accent_ring { t.accent } else { t.text_dim },
                t,
            ))
        });

    let place_cursor = move |ev: &MouseDownEvent, w: &mut Window, cx: &mut App| {
        let layout = click_layout.borrow().clone();
        let _ = weak_click.update(cx, |this, cx| {
            if !this.claim_text_input(&kind_click, cx) {
                return;
            }
            let slot = match &kind_click {
                TextFieldKind::Search => {
                    this.catalog_ui.dir_focus_index = None;
                    this.text_inputs.search_focus.focus(w, cx);
                    ActiveSlot::Search
                }
                TextFieldKind::Palette => {
                    this.text_inputs.palette_focus.focus(w, cx);
                    ActiveSlot::Palette
                }
                TextFieldKind::Form {
                    key, seed, secret, ..
                } => {
                    focus_form_field(this, key.clone(), seed.as_deref(), *secret, w, cx);
                    ActiveSlot::Form
                }
            };
            if let Some(state) = slot_mut(this, slot) {
                if ev.click_count >= 3 {
                    state.select_all();
                    this.text_inputs.dragging_slot = None;
                } else if ev.click_count == 2 {
                    if let Some(painted) = &layout {
                        let local_x = (ev.position.x - painted.origin.x).max(px(0.));
                        let display_idx = painted.line.closest_index_for_x(local_x);
                        state.select_word_at_display(display_idx);
                    } else {
                        state.select_all();
                    }
                    this.text_inputs.dragging_slot = None;
                } else if let Some(painted) = &layout {
                    let local_x = (ev.position.x - painted.origin.x).max(px(0.));
                    let display_idx = painted.line.closest_index_for_x(local_x);
                    state.set_cursor_from_display(display_idx, ev.modifiers.shift);
                    this.text_inputs.dragging_slot = Some(drag_target_click.clone());
                } else {
                    this.text_inputs.dragging_slot = None;
                }
            }
            w.notify_text_selection_changed(slot_focus_handle(this, slot));
            if dismiss_menu {
                this.reconcile_input_focus(w, cx);
                this.reconcile_dock_hover(w, cx);
            }
            this.notify_ui(cx);
        });
        cx.stop_propagation();
    };
    // The backdrop consumes clicks in bubble. Capture only a visible field's
    // left press, leaving occluding panels, clear buttons and right clicks alone.
    el = if dismiss_menu {
        el.capture_any_mouse_down(move |ev, w, cx| {
            if ev.button == MouseButton::Left {
                place_cursor(ev, w, cx);
            }
        })
    } else {
        el.on_mouse_down(MouseButton::Left, place_cursor)
    };

    if focused {
        let mut kc = KeyContext::default();
        kc.add(ctx_tag);
        kc.add("TextInput");
        el = el
            .track_focus(&focus_handle)
            .key_context(kc)
            .on_action(model_listener(model, move |this, _: &OsCut, w, cx| {
                exec_cut(this, slot_id, w, cx);
                cx.stop_propagation();
            }))
            .on_action(model_listener(model, move |this, _: &OsCopy, _, cx| {
                exec_copy(this, slot_id, cx);
                cx.stop_propagation();
            }))
            .on_action(model_listener(model, move |this, _: &OsPaste, w, cx| {
                exec_paste(this, slot_id, w, cx);
                cx.stop_propagation();
            }))
            .on_action(model_listener(
                model,
                move |this, _: &OsSelectAll, w, cx| {
                    exec_select_all(this, slot_id, w, cx);
                    cx.stop_propagation();
                },
            ))
            .on_key_down(move |ev: &KeyDownEvent, w, cx| {
                let _ = weak_key.update(cx, |this, cx| {
                    handle_text_field_key(this, &kind_key, ev, w, cx);
                });
            });
    }
    el.child(text_el)
        .when_some(clear_btn, |d, btn| d.child(btn))
        .into_any_element()
}

fn handle_text_field_key(
    shell: &mut WindowShell,
    kind: &TextFieldKind,
    ev: &KeyDownEvent,
    w: &mut Window,
    cx: &mut Context<WindowShell>,
) {
    let slot = match kind {
        TextFieldKind::Search => ActiveSlot::Search,
        TextFieldKind::Palette => ActiveSlot::Palette,
        TextFieldKind::Form { key, .. }
            if shell.text_inputs.active_form_key.as_deref() == Some(key.as_str()) =>
        {
            ActiveSlot::Form
        }
        TextFieldKind::Form { .. } => return,
    };
    if active_slot(shell, w) != Some(slot) {
        return;
    }
    let ime_marked = slot_ref(shell, slot).is_some_and(|s| s.marked_range.is_some());
    if ime_marked || ev.prefer_character_input {
        return;
    }
    let mods = ev.keystroke.modifiers;
    let key = ev.keystroke.key.as_str();
    #[cfg(any(debug_assertions, feature = "devtools"))]
    if shell.control_preview.is_some() && matches!(key, "escape" | "tab" | "enter" | "up" | "down")
    {
        // The preview root navigates its own examples, outside the workspace.
        return;
    }
    let secondary = mods.secondary(cx);
    let edit = match key {
        "a" | "c" | "x" if secondary && !mods.alt && !mods.shift => Some(key),
        "v" if secondary && !mods.alt => Some("v"),
        "z" if secondary && !mods.alt && !mods.shift => Some("undo"),
        "z" if secondary && !mods.alt && mods.shift => Some("redo"),
        "y" if !IS_MACOS && mods.control && !mods.alt && !mods.platform && !mods.shift => {
            Some("redo")
        }
        "insert" if !IS_MACOS && !mods.alt && !mods.platform && mods.control && !mods.shift => {
            Some("c")
        }
        "insert" if !IS_MACOS && !mods.alt && !mods.platform && !mods.control && mods.shift => {
            Some("v")
        }
        "delete" if !IS_MACOS && !mods.alt && !mods.platform && !mods.control && mods.shift => {
            Some("x")
        }
        _ => None,
    };
    if let Some(edit) = edit {
        match edit {
            "a" => exec_select_all(shell, slot, w, cx),
            "c" => exec_copy(shell, slot, cx),
            "x" => exec_cut(shell, slot, w, cx),
            "v" => exec_paste(shell, slot, w, cx),
            "undo" => {
                if slot_mut(shell, slot).is_some_and(TextInputState::undo) {
                    w.notify_text_input_changed(slot_focus_handle(shell, slot));
                    on_slot_edited(shell, slot, cx);
                }
            }
            "redo" => {
                if slot_mut(shell, slot).is_some_and(TextInputState::redo) {
                    w.notify_text_input_changed(slot_focus_handle(shell, slot));
                    on_slot_edited(shell, slot, cx);
                }
            }
            _ => unreachable!("unknown text editing shortcut"),
        }
        cx.stop_propagation();
        return;
    }
    let mac_line_mod = IS_MACOS && mods.platform && !mods.alt && !mods.control;
    let word_mod = if IS_MACOS {
        mods.alt && !mods.platform && !mods.control
    } else {
        mods.control && !mods.alt && !mods.platform
    };
    if mac_line_mod || word_mod {
        let handled = match key {
            "left" => {
                if let Some(i) = slot_mut(shell, slot) {
                    if mac_line_mod {
                        i.move_home(mods.shift);
                    } else {
                        i.move_word_left(mods.shift);
                    }
                    w.notify_text_selection_changed(slot_focus_handle(shell, slot));
                    shell.notify_ui(cx);
                }
                true
            }
            "right" => {
                if let Some(i) = slot_mut(shell, slot) {
                    if mac_line_mod {
                        i.move_end(mods.shift);
                    } else {
                        i.move_word_right(mods.shift);
                    }
                    w.notify_text_selection_changed(slot_focus_handle(shell, slot));
                    shell.notify_ui(cx);
                }
                true
            }
            "backspace" => {
                if let Some(i) = slot_mut(shell, slot) {
                    if mac_line_mod {
                        i.delete_to_start();
                    } else {
                        i.delete_word_back();
                    }
                    w.notify_text_input_changed(slot_focus_handle(shell, slot));
                    on_slot_edited(shell, slot, cx);
                }
                true
            }
            "delete" if word_mod => {
                if let Some(i) = slot_mut(shell, slot) {
                    i.delete_word_forward();
                    w.notify_text_input_changed(slot_focus_handle(shell, slot));
                    on_slot_edited(shell, slot, cx);
                }
                true
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
            return;
        }
    }
    if mods.alt || mods.control || mods.platform {
        return;
    }
    match ev.keystroke.key.as_str() {
        "escape" => {
            shell.handle_escape(w, cx);
            cx.stop_propagation();
        }
        "enter" => {
            match kind {
                TextFieldKind::Search => shell.submit_or_open_directory_search(cx),
                TextFieldKind::Palette => shell.execute_palette_selected(w, cx),
                TextFieldKind::Form {
                    on_enter: Some(cb), ..
                } => cb(shell, w, cx),
                TextFieldKind::Form { on_enter: None, .. } => {
                    shell.text_inputs.active_form_key = None;
                    shell.focus_surface(w, cx);
                    shell.notify_ui(cx);
                }
            }
            cx.stop_propagation();
        }
        "up" | "down" => {
            if super::super::nav::should_intercept_text_field_nav(
                ime_marked,
                mods.alt,
                mods.control,
                mods.platform,
                key,
            ) && shell.handle_text_field_vertical_nav(
                kind,
                if key == "down" { 1 } else { -1 },
                cx,
            ) {
                cx.stop_propagation();
            }
        }
        "tab" if matches!(kind, TextFieldKind::Form { .. }) => {
            shell.cycle_form_field(mods.shift, w, cx);
            cx.stop_propagation();
        }
        "backspace" | "delete" => {
            if let Some(i) = slot_mut(shell, slot) {
                if ev.keystroke.key == "backspace" {
                    i.backspace();
                } else {
                    i.delete_forward();
                }
                w.notify_text_input_changed(slot_focus_handle(shell, slot));
                on_slot_edited(shell, slot, cx);
            }
            cx.stop_propagation();
        }
        "left" | "right" | "home" | "end" => {
            if let Some(i) = slot_mut(shell, slot) {
                match ev.keystroke.key.as_str() {
                    "left" => i.move_left(mods.shift),
                    "right" => i.move_right(mods.shift),
                    "home" => i.move_home(mods.shift),
                    _ => i.move_end(mods.shift),
                }
                w.notify_text_selection_changed(slot_focus_handle(shell, slot));
                shell.notify_ui(cx);
            }
            cx.stop_propagation();
        }
        _ => {}
    }
}

impl WindowShell {
    fn text_field_can_dismiss_menu(&self) -> bool {
        self.overlays.has_menu_or_modal() && !self.has_active_modal()
    }

    // Input can be hit via the previous frame while an anchored menu is
    // changing. A deliberate field selection supersedes its saved focus.
    fn claim_text_input(&mut self, kind: &TextFieldKind, cx: &mut Context<Self>) -> bool {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if let Some(preview) = self.control_preview.as_mut() {
            return matches!(kind, TextFieldKind::Form { key, .. } if preview.claim_field(key));
        }
        if self.text_field_can_dismiss_menu() {
            self.overlays.close_menus();
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
        match kind {
            TextFieldKind::Form { key, .. } => self.is_form_key_visible(key),
            TextFieldKind::Search => self.search_visible(),
            TextFieldKind::Palette => self.overlays.palette_open && !self.has_trusted_modal(),
        }
    }

    pub(in crate::ui) fn is_form_key_visible(&self, key: &str) -> bool {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if let Some(preview) = &self.control_preview {
            return preview.field_visible(key);
        }
        let modal_visible = self.has_trusted_modal() || self.has_floating_plugin_modal();
        if key.starts_with("modal:") {
            let blocked_by_overlay =
                self.is_active_plugin_modal_inline() && self.overlays.has_menu_or_modal();
            !self.has_trusted_modal()
                && !blocked_by_overlay
                && self.plugins().active_modal().is_some_and(|(pid, modal)| {
                    self.text_inputs.is_current_modal(pid, modal)
                        && self
                            .text_inputs
                            .modal_has_visible_input_key(pid, modal, key)
                })
        } else if let Some(rest) = key.strip_prefix("sb:") {
            let Some(pid) = self.visible_plugin_panel() else {
                return false;
            };
            let Some(id) = rest
                .strip_prefix(pid.as_str())
                .and_then(|s| s.strip_prefix(':'))
            else {
                return false;
            };
            !modal_visible
                && !self.overlays.has_menu_or_modal()
                && self
                    .visible_sidebar_panels()
                    .into_iter()
                    .any(|(owner, panel)| {
                        owner == pid
                            && panel.sections.iter().enumerate().any(|(si, section)| {
                                let collapsed = section.collapsible
                                    && self.is_plugin_section_collapsed(
                                        &format!("{}:{pid}:{si}:{}", pid.len(), section.heading),
                                        section.collapsed,
                                    );
                                !collapsed && TextInputBuffers::has_input(&section.widgets, id)
                            })
                    })
        } else if key.starts_with(settings_keys::PREFIX) {
            self.overlays.settings_open
                && !modal_visible
                && self.overlays.dialog.is_none()
                && self.overlays.is_settings_form_key_visible(
                    key,
                    !self
                        .form_value(settings_keys::GLOBAL_SEARCH)
                        .trim()
                        .is_empty(),
                )
        } else {
            !modal_visible
                && self
                    .overlays
                    .dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.has_input(key))
        }
    }
}

impl EntityInputHandler for WindowShell {
    fn text_for_range(
        &mut self,
        r16: Range<usize>,
        adj: &mut Option<Range<usize>>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let i = slot_ref(self, active_slot(self, w)?)?;
        i.native_text_for_range(r16, adj)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let i = slot_ref(self, active_slot(self, w)?)?;
        Some(UTF16Selection {
            range: i.range_to_utf16(&i.selected_range),
            reversed: i.selection_reversed,
        })
    }

    fn marked_text_range(&self, w: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let i = slot_ref(self, active_slot(self, w)?)?;
        i.marked_range.as_ref().map(|r| i.range_to_utf16(r))
    }

    fn unmark_text(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = active_slot(self, w)
            && let Some(i) = slot_mut(self, s)
        {
            i.marked_range = None;
            self.notify_ui(cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = active_slot(self, w) else {
            return;
        };
        let clean: String = text
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        if let Some(i) = slot_mut(self, s) {
            i.replace_utf16(range, &clean);
        }
        on_slot_edited(self, s, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        sel: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = active_slot(self, w) else {
            return;
        };
        if let Some(i) = slot_mut(self, s) {
            i.replace_and_mark_utf16(range, text, sel);
        }
        on_slot_edited(self, s, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let slot = active_slot(self, w)?;
        let state = slot_ref(self, slot)?;
        let layout = self.text_inputs.active_layout.borrow();
        let Some(layout) = layout
            .as_ref()
            .filter(|l| l.matches(slot, self.text_inputs.active_form_key.as_deref()))
        else {
            return Some(bounds);
        };
        let range_u8 = state.range_from_utf16(&range_utf16);
        let display_range = state.display_range(&range_u8);
        let x0 = layout.painted.origin.x + layout.painted.line.x_for_index(display_range.start);
        let x1 = layout.painted.origin.x + layout.painted.line.x_for_index(display_range.end);
        let min_x = layout.painted.bounds.origin.x;
        let max_x = (min_x + layout.painted.bounds.size.width).max(min_x);
        let start_x = x0.clamp(min_x, max_x);
        let end_x = x1.clamp(start_x, max_x);
        Some(Bounds::new(
            point(start_x, layout.painted.origin.y),
            size((end_x - start_x).max(px(1.5)), layout.painted.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point_px: Point<Pixels>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let slot = active_slot(self, w)?;
        let state = slot_ref(self, slot)?;
        let layout = self.text_inputs.active_layout.borrow();
        if let Some(layout) = layout
            .as_ref()
            .filter(|l| l.matches(slot, self.text_inputs.active_form_key.as_deref()))
        {
            let local_x = (point_px.x - layout.painted.origin.x).max(px(0.));
            let display_idx = layout.painted.line.closest_index_for_x(local_x);
            let content_idx = state.content_offset_from_display(display_idx);
            return Some(state.offset_to_utf16(content_idx));
        }
        Some(state.offset_to_utf16(state.text().len()))
    }

    fn accepts_text_input(&self, w: &mut Window, _: &mut Context<Self>) -> bool {
        active_slot(self, w).is_some()
    }
}
