//! Centralized IME text input hub (`TextInputHub`) and shared
//! `render_text_field` widget across Search, Palette, and Forms.
//!
//! `WindowShell` input dispatch and GPUI `EntityInputHandler` integration live in
//! `crate::ui::focus`, keeping `ui/kit/` free of `impl WindowShell` blocks and
//! cyclic dependencies on `actions`, `nav`, or `state`.

mod document;
mod multiline;
pub(in crate::ui) use document::NoteFrame;
pub(in crate::ui) use multiline::AreaOptions;
use multiline::FieldLines;
use std::cell::RefCell;
use std::ops::{Deref, DerefMut, Range};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ContentMask, Context, ElementInputHandler, Entity, FocusHandle, Font,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Point,
    Rgba, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, TextAlign, TextRun,
    UnderlineStyle, Window, canvas, div, fill, point, prelude::FluentBuilder, px, size,
};

use super::super::WindowShell;
use super::super::views::model_listener;
use super::text_buffer::compute_scroll_x;
pub(in crate::ui) use super::text_buffer::{TextInputBuffers, TextInputState};
use super::{IconSize, icon, tip};
use crate::assets::Icon;
use crate::theme::ThemeTokens;

pub(in crate::ui) type FormEnterCallback =
    Rc<dyn Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum ActiveSlot {
    Search,
    Palette,
    Form,
}

#[derive(Clone)]
pub(in crate::ui) struct PaintedTextLayout {
    pub(in crate::ui) bounds: Bounds<Pixels>,
    pub(in crate::ui) origin: Point<Pixels>,
    pub(in crate::ui) line_height: Pixels,
    lines: FieldLines,
    scroll: Option<Rc<std::cell::Cell<f32>>>,
}

pub(in crate::ui) struct ActiveTextLayout {
    pub(in crate::ui) slot: ActiveSlot,
    pub(in crate::ui) form_key: Option<String>,
    pub(in crate::ui) painted: PaintedTextLayout,
}

impl ActiveTextLayout {
    pub(in crate::ui) fn matches(&self, slot: ActiveSlot, active_form_key: Option<&str>) -> bool {
        self.slot == slot
            && (slot != ActiveSlot::Form || self.form_key.as_deref() == active_form_key)
    }
}

mod picture;
pub(in crate::ui) use picture::PictureDrag;
pub(in crate::ui) struct TextFieldDrag {
    pub(in crate::ui) picture: Option<PictureDrag>,
    pub(in crate::ui) slot: ActiveSlot,
    pub(in crate::ui) form_key: Option<String>,
    pub(in crate::ui) painted: PaintedTextLayout,
}

pub(in crate::ui) struct TextInputHub {
    pub(in crate::ui) overlay_focus: FocusHandle,
    pub(in crate::ui) search_focus: FocusHandle,
    pub(in crate::ui) palette_focus: FocusHandle,
    pub(in crate::ui) form_focus: FocusHandle,
    pub(in crate::ui) recorder_focus: FocusHandle,
    pub(in crate::ui) buffers: TextInputBuffers,
    pub(in crate::ui) draft_prompt_pending: bool,
    pub(in crate::ui) modal_scroll: ScrollHandle,
    modal_scroll_tag: RefCell<Option<(u64, String)>>,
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
            draft_prompt_pending: false,
            modal_scroll: ScrollHandle::new(),
            modal_scroll_tag: RefCell::new(None),
        }
    }

    /// Returns the shared plugin-modal scroll handle, resetting scroll offset to the top
    /// whenever the active modal identity OR modal session generation changes.
    pub(in crate::ui) fn modal_scroll_for(&self, tag: &str) -> ScrollHandle {
        let gen_id = self.buffers.modal_session_gen();
        let mut cur = self.modal_scroll_tag.borrow_mut();
        if cur
            .as_ref()
            .is_none_or(|(g, t)| *g != gen_id || t.as_str() != tag)
        {
            *cur = Some((gen_id, tag.to_owned()));
            self.modal_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.modal_scroll.clone()
    }

    pub(in crate::ui) fn reveal_modal_input(&self, pid: &str, modal: &iris_api::PluginModal) {
        if let Some((_, Some(index))) = self
            .modal_input_targets(pid, modal)
            .into_iter()
            .find(|(key, _)| self.active_form_key() == Some(key))
        {
            self.modal_scroll.scroll_to_item(index);
        }
    }

    pub(in crate::ui) fn is_dragging(&self) -> bool {
        self.active_drag.is_some()
    }

    pub(in crate::ui) fn clear_drag(&mut self) -> bool {
        self.active_drag.take().is_some()
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn focused_form_bounds(&self, window: &Window) -> Option<Bounds<Pixels>> {
        if !self.form_focused_here(window) {
            return None;
        }
        let key = self.active_form_key()?;
        self.active_layout
            .borrow()
            .as_ref()
            .filter(|layout| layout.matches(ActiveSlot::Form, Some(key)))
            .map(|layout| layout.painted.bounds)
    }

    // GPUI may retain the shared form focus handle in multiple native windows.
    // Only the window that focused the current field may edit or clear it.
    pub(in crate::ui) fn focus_form(&mut self, key: String, window: &mut Window, cx: &mut App) {
        self.select_form(key, Some(window.window_handle().window_id()));
        self.form_focus.focus(window, cx);
    }

    pub(in crate::ui) fn focus_active_form(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(key) = self.active_form_key() {
            self.focus_form(key.to_owned(), window, cx);
        }
    }

    pub(in crate::ui) fn form_belongs_here(&self, window: &Window) -> bool {
        self.form_belongs_to(window.window_handle().window_id())
    }

    pub(in crate::ui) fn clear_form_key_here(&mut self, window: &Window) -> bool {
        self.form_belongs_here(window) && self.clear_active_form()
    }

    pub(in crate::ui) fn form_focused_here(&self, window: &Window) -> bool {
        self.form_belongs_here(window) && self.form_focus.is_focused(window)
    }

    pub(in crate::ui) fn is_any_focused(&self, window: &Window) -> bool {
        self.buffers.is_focused_given(
            self.search_focus.is_focused(window),
            self.palette_focus.is_focused(window),
            self.form_focused_here(window),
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

pub(in crate::ui) struct TextFieldMouseDown<'a> {
    pub(in crate::ui) kind: &'a TextFieldKind,
    pub(in crate::ui) drag_target: &'a (ActiveSlot, Option<String>),
    pub(in crate::ui) layout: Option<&'a PaintedTextLayout>,
    pub(in crate::ui) dismiss_menu: bool,
    pub(in crate::ui) area: Option<&'a AreaOptions>,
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

#[derive(Clone)]
struct TextFieldSnapshot {
    projection: Option<Rc<super::text_buffer::markdown::Projection>>,
    area: Option<super::text_buffer::AreaState>,
    upstream: bool,
    reveal_caret: Option<Rc<std::cell::Cell<bool>>>,
    focused: bool,
    focus_handle: FocusHandle,
    ctx_tag: &'static str,
    slot_id: ActiveSlot,
    form_key_for_layout: Option<String>,
    is_empty: bool,
    shown: SharedString,
    caret_display: usize,
    sel_display: Range<usize>,
    all_selected: bool,
    scroll_offset_cell: Rc<std::cell::Cell<f32>>,
    marked_display: Option<Range<usize>>,
    marked_text: Option<String>,
    active_layout: Rc<RefCell<Option<ActiveTextLayout>>>,
}

fn capture_text_field_snapshot(
    ti: &TextInputHub,
    kind: &TextFieldKind,
    window: Option<&Window>,
    area: Option<&AreaOptions>,
) -> TextFieldSnapshot {
    let fallback;
    let (state_ref, focused, focus_handle, ctx_tag, slot_id, form_key_for_layout) = match kind {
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
            let current = area
                .and_then(|a| a.owner.as_ref())
                .is_none_or(|(pid, owner)| ti.owns_text_area(pid, owner));
            let active = current && ti.active_form_key() == Some(key.as_str());
            let is_foc = window.map_or(active, |w| active && ti.form_focused_here(w));
            let st = if let Some(s) = ti.form_fields.get(key).filter(|_| current) {
                s
            } else {
                let initial = seed.as_deref().unwrap_or("");
                fallback = if area.is_some() {
                    TextInputState::multiline(initial)
                } else {
                    TextInputState::with_text(initial)
                };
                &fallback
            };
            if *secret {
                st.mark_secret();
            }
            (
                st,
                is_foc,
                ti.form_focus.clone(),
                if st.is_markdown() {
                    "MarkdownEditor"
                } else {
                    "FormInput"
                },
                ActiveSlot::Form,
                Some(key.clone()),
            )
        }
    };

    let is_empty = state_ref.is_empty();
    let projection = state_ref.projection();
    let defer_doc_text = state_ref.area.is_some() && !state_ref.is_secret();
    let shown = if projection.is_some() || defer_doc_text {
        SharedString::default()
    } else {
        SharedString::from(state_ref.display_text())
    };
    let shown_len = if let Some(v) = projection {
        v.shown.len()
    } else if defer_doc_text {
        state_ref.text().len()
    } else {
        shown.len()
    };
    let caret_display = state_ref.display_caret_index();
    let sel_display = state_ref.display_range(&state_ref.selected_range);
    let all_selected = !is_empty && sel_display == (0..shown_len);
    let scroll_offset_cell = state_ref.scroll_offset_cell();
    let marked_display = state_ref
        .marked_range
        .as_ref()
        .map(|r| state_ref.display_range(r));
    let marked_text = marked_display
        .as_ref()
        .and_then(|r| state_ref.slice_display(r));

    TextFieldSnapshot {
        upstream: state_ref.draft.as_ref().is_some_and(|d| d.upstream),
        reveal_caret: state_ref.draft.as_ref().map(|d| d.reveal_caret.clone()),
        focused,
        projection: state_ref.projection().cloned(),
        area: state_ref.area.clone(),
        focus_handle,
        ctx_tag,
        slot_id,
        form_key_for_layout,
        is_empty,
        shown,
        caret_display,
        sel_display,
        all_selected,
        scroll_offset_cell,
        marked_display,
        marked_text,
        active_layout: ti.active_layout.clone(),
    }
}

fn render_text_canvas(
    model: &Entity<WindowShell>,
    snap: &TextFieldSnapshot,
    placeholder: SharedString,
    show_caret: bool,
    t: ThemeTokens,
    paint_field_layout: Rc<RefCell<Option<PaintedTextLayout>>>,
) -> AnyElement {
    let font_size = t.text_md;
    let line_height = px((f32::from(font_size) * 1.45).ceil());
    let is_empty = snap.is_empty;
    let shown = snap.shown.clone();
    let marked_display = snap.marked_display.clone();
    let focused = snap.focused;
    let caret_display = snap.caret_display;
    let sel_display = snap.sel_display.clone();
    let all_selected = snap.all_selected;
    let scroll_offset_cell = snap.scroll_offset_cell.clone();
    let active_layout = snap.active_layout.clone();
    let slot_id = snap.slot_id;
    let form_key_for_layout = snap.form_key_for_layout.clone();
    let (focus_ime, entity_ime) = (snap.focus_handle.clone(), model.clone());

    canvas(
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
                    scroll_offset_cell.get(),
                    f32::from(caret_x),
                    f32::from(content_line.width),
                    f32::from(bounds.size.width),
                    f32::from(caret_w),
                    all_selected,
                );
                scroll_offset_cell.set(next);
                px(next)
            } else {
                scroll_offset_cell.set(0.0);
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
                if show_caret && sel_display.is_empty() {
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
                lines: FieldLines::Single(Rc::new(content_line)),
                scroll: None,
            };
            *paint_field_layout.borrow_mut() = Some(painted.clone());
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
    .into_any_element()
}

fn render_clear_button(
    model: &Entity<WindowShell>,
    clear_id: SharedString,
    kind: TextFieldKind,
    dismiss_menu: bool,
    tooltip: &'static str,
    t: ThemeTokens,
) -> AnyElement {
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
        .tooltip(tip(tooltip, None))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.handle_text_field_clear_click(&kind, w, cx);
        }))
        .child(icon(Icon::Close, IconSize::Sm, t.text_dim, t))
        .into_any_element()
}

pub(in crate::ui) fn render_text_field(
    model: &Entity<WindowShell>,
    spec: TextFieldSpec,
    window: Option<&Window>,
    cx: &App,
) -> AnyElement {
    render_input(model, spec, window, cx, None)
}

pub(in crate::ui) fn render_text_area(
    model: &Entity<WindowShell>,
    spec: TextFieldSpec,
    options: AreaOptions,
    window: &Window,
    cx: &App,
) -> AnyElement {
    render_input(model, spec, Some(window), cx, Some(options))
}

fn render_input(
    model: &Entity<WindowShell>,
    spec: TextFieldSpec,
    window: Option<&Window>,
    cx: &App,
    area: Option<AreaOptions>,
) -> AnyElement {
    let t = ThemeTokens::of(cx);
    let shell = model.read(cx);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let t = shell
        .control_preview
        .as_ref()
        .map_or(t, |preview| preview.tokens());
    let snap = capture_text_field_snapshot(&shell.text_inputs, &spec.kind, window, area.as_ref());
    let loc = shell.ui_locale();
    let show_clear =
        snap.area.is_none() && shell.text_field_supports_clear(&spec.kind) && !snap.is_empty;
    let dismiss_menu = shell.text_field_can_dismiss_menu();
    let min_field_h = shell.text_field_min_height(&spec.kind, t);
    let accent_ring = snap.focused
        && window.is_none_or(Window::is_window_active)
        && !(snap.slot_id == ActiveSlot::Search && shell.catalog_ui.dir_focus_index.is_some());

    let field_layout: Rc<RefCell<Option<PaintedTextLayout>>> = Rc::new(RefCell::new(None));
    let text_el = if let Some(state) = &snap.area {
        document::render(
            model,
            &snap,
            spec.placeholder.clone(),
            t,
            field_layout.clone(),
            state,
            cx,
        )
    } else if let Some(options) = &area {
        multiline::Multiline {
            model: model.clone(),
            snap: snap.clone(),
            placeholder: spec.placeholder.clone(),
            min_rows: options.min_rows.into(),
            max_rows: options.max_rows.into(),
            theme: t,
            field_layout: field_layout.clone(),
        }
        .into_any_element()
    } else {
        render_text_canvas(
            model,
            &snap,
            spec.placeholder.clone(),
            accent_ring,
            t,
            field_layout.clone(),
        )
    };
    let clear_btn = show_clear.then(|| {
        render_clear_button(
            model,
            SharedString::from(format!("{}-clear", spec.id)),
            spec.kind.clone(),
            dismiss_menu,
            loc.pick("清除", "Clear"),
            t,
        )
    });

    let field_h = px(f32::from(spec.height).max(f32::from(min_field_h)));
    let mut el = div()
        .id(spec.id)
        .relative()
        .when(area.is_none(), |d| {
            d.h(field_h).min_h(field_h).items_center()
        })
        .when_some(area.as_ref(), |d, _| {
            let layout = field_layout.clone();
            let name = if spec.placeholder.trim().is_empty() {
                SharedString::from(loc.pick("多行文本", "Multiline text"))
            } else {
                spec.placeholder.clone()
            };
            d.flex_col()
                .flex_none()
                .py(px(6.))
                .role(gpui::Role::MultilineTextInput)
                .aria_label(name)
                .aria_value(snap.shown.clone())
                .on_scroll(move |ev, w, cx| {
                    if let Some(layout) = layout.borrow().as_ref()
                        && layout.scroll(ev.delta.pixel_delta(layout.line_height).y)
                    {
                        cx.stop_propagation();
                        w.refresh();
                    }
                })
        })
        .w_full()
        .min_w(px(0.))
        .px(px(8.))
        .flex()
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

    if let Some(area) = snap.area {
        let scroll = area.scroll;
        el = el.py(px(6.)).on_scroll(model_listener(
            model,
            move |this, event: &gpui::ScrollEvent, _, cx| {
                let delta = f32::from(event.delta.pixel_delta(px(20.)).y);
                let next = (scroll.y.get() - delta).clamp(0., scroll.max.get());
                if next != scroll.y.get() {
                    scroll.y.set(next);
                    this.notify_ui(cx);
                    cx.stop_propagation();
                }
            },
        ));
        if spec.height == px(0.) {
            el = el.flex_1().min_h(px(54.)).h_full();
        }
    }
    if WindowShell::is_catalog_field(&spec.kind) {
        el = el
            .role(gpui::Role::TextInput)
            .aria_label(spec.placeholder.clone())
            .aria_value(snap.shown.clone())
            .tab_stop(true);
        if !snap.focused {
            let kind = spec.kind.clone();
            let activate = kind.clone();
            let weak = model.downgrade();
            el = el
                .focusable()
                .focus_visible(|d| d.border_color(t.accent))
                .on_key_down(model_listener(
                    model,
                    move |shell, ev: &gpui::KeyDownEvent, w, cx| {
                        if ev.keystroke.key == "enter" {
                            shell.focus_catalog_field(&kind, w, cx);
                            cx.stop_propagation();
                        }
                    },
                ))
                .on_a11y_action(gpui::AccessibleAction::Focus, move |_, w, cx| {
                    let _ =
                        weak.update(cx, |shell, cx| shell.focus_catalog_field(&activate, w, cx));
                });
        }
    }
    let drag_target_click = (snap.slot_id, snap.form_key_for_layout);
    let submit_keys = area.as_ref().map(|a| a.submit_keys);
    let kind_click = spec.kind.clone();
    let weak_click = model.downgrade();
    let place_cursor = move |ev: &MouseDownEvent, w: &mut Window, cx: &mut App| {
        let layout = field_layout.borrow().clone();
        let _ = weak_click.update(cx, |this, cx| {
            this.handle_text_field_mouse_down(
                TextFieldMouseDown {
                    kind: &kind_click,
                    drag_target: &drag_target_click,
                    layout: layout.as_ref(),
                    dismiss_menu,
                    area: area.as_ref(),
                },
                ev,
                w,
                cx,
            );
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

    if snap.focused {
        el = WindowShell::attach_focused_text_field_handlers(
            el,
            model,
            &snap.focus_handle,
            snap.ctx_tag,
            snap.slot_id,
            spec.kind,
            submit_keys,
        );
    }
    el.child(text_el)
        .when_some(clear_btn, |d, btn| d.child(btn))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_form_preserves_preedit_until_its_own_window_closes() {
        let mut inputs = TextInputBuffers::default();
        let player = gpui::WindowId::from(1_u64);
        let child = gpui::WindowId::from(2_u64);
        let key = "doc:7";
        let mut field = TextInputState::document("草稿".into(), false, 128);
        field.area.as_mut().unwrap().revision = 1;
        field.replace_and_mark_utf16(None, "未确认", None);
        inputs.form_fields.insert(key.into(), field);
        inputs.select_form(key.into(), Some(child));
        let painted = PaintedTextLayout {
            bounds: Default::default(),
            origin: Default::default(),
            line_height: px(18.),
            lines: FieldLines::Single(Default::default()),
            scroll: None,
        };
        let canvas = inputs.active_layout.clone();
        let layout = || ActiveTextLayout {
            slot: ActiveSlot::Form,
            form_key: Some(key.into()),
            painted: painted.clone(),
        };
        canvas.replace(Some(layout()));
        inputs.active_drag = Some(TextFieldDrag {
            slot: ActiveSlot::Form,
            form_key: Some(key.into()),
            picture: None,
            painted: painted.clone(),
        });

        assert!(!inputs.clear_form_in_window(player));
        inputs.select_form(key.into(), Some(child));
        assert!(inputs.active_drag.is_some());
        assert!(Rc::ptr_eq(&canvas, &inputs.active_layout));
        assert!(inputs.form_fields[key].marked_range.is_some());
        assert_eq!(inputs.form_fields[key].area.as_ref().unwrap().revision, 1);

        assert!(inputs.clear_form_in_window(child));
        assert!(!inputs.clear_form_in_window(child));
        assert!(inputs.active_form_key().is_none());
        assert!(inputs.active_drag.is_none());
        assert!(inputs.active_layout.borrow().is_none());
        assert!(inputs.form_belongs_to(player));
        assert_eq!(inputs.form_fields[key].text(), "草稿未确认");
        assert!(inputs.form_fields[key].marked_range.is_none());
        assert_eq!(inputs.form_fields[key].area.as_ref().unwrap().revision, 2);

        inputs.select_form(key.into(), Some(player));
        canvas.replace(Some(layout()));
        assert!(inputs.active_layout.borrow().is_none());
        assert!(!inputs.clear_form_in_window(child));
        inputs.active_form_mut().unwrap().backspace();
        assert_eq!(inputs.form_fields[key].text(), "草稿未确");
    }
}
