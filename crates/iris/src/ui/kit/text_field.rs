//! Centralized IME single-line text input hub (`TextInputHub`) and shared
//! `render_text_field` widget across Search, Palette, and Forms.
//!
//! `WindowShell` input dispatch and GPUI `EntityInputHandler` integration live in
//! `crate::ui::focus`, keeping `ui/kit/` free of `impl WindowShell` blocks and
//! cyclic dependencies on `actions`, `nav`, or `state`.

use std::cell::RefCell;
use std::ops::{Deref, DerefMut, Range};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ContentMask, Context, ElementInputHandler, Entity, FocusHandle, Font,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Point, Rgba, ScrollHandle, ShapedLine, SharedString,
    StatefulInteractiveElement, Styled, TextAlign, TextRun, UnderlineStyle, Window, canvas, div,
    fill, point, prelude::FluentBuilder, px, size,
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
    pub(in crate::ui) line: ShapedLine,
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

pub(in crate::ui) struct TextInputHub {
    pub(in crate::ui) overlay_focus: FocusHandle,
    pub(in crate::ui) search_focus: FocusHandle,
    pub(in crate::ui) palette_focus: FocusHandle,
    pub(in crate::ui) form_focus: FocusHandle,
    pub(in crate::ui) recorder_focus: FocusHandle,
    pub(in crate::ui) buffers: TextInputBuffers,
    pub(in crate::ui) modal_scroll: ScrollHandle,
    modal_scroll_tag: RefCell<Option<String>>,
    pub(in crate::ui) active_layout: Rc<RefCell<Option<ActiveTextLayout>>>,
    pub(in crate::ui) dragging_slot: Option<(ActiveSlot, Option<String>)>,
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

pub(in crate::ui) struct TextFieldMouseDown<'a> {
    pub(in crate::ui) kind: &'a TextFieldKind,
    pub(in crate::ui) drag_target: &'a (ActiveSlot, Option<String>),
    pub(in crate::ui) layout: Option<&'a PaintedTextLayout>,
    pub(in crate::ui) dismiss_menu: bool,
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

struct TextFieldSnapshot {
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
    scroll_x_cell: Rc<std::cell::Cell<f32>>,
    marked_display: Option<Range<usize>>,
    active_layout: Rc<RefCell<Option<ActiveTextLayout>>>,
}

fn capture_text_field_snapshot(
    ti: &TextInputHub,
    kind: &TextFieldKind,
    window: Option<&Window>,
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

    TextFieldSnapshot {
        focused,
        focus_handle,
        ctx_tag,
        slot_id,
        form_key_for_layout,
        is_empty,
        shown,
        caret_display,
        sel_display,
        all_selected,
        scroll_x_cell,
        marked_display,
        active_layout: ti.active_layout.clone(),
    }
}

fn render_text_canvas(
    model: &Entity<WindowShell>,
    snap: &TextFieldSnapshot,
    placeholder: SharedString,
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
    let scroll_x_cell = snap.scroll_x_cell.clone();
    let active_layout = snap.active_layout.clone();
    let slot_id = snap.slot_id;
    let form_key_for_layout = snap.form_key_for_layout.clone();
    let drag_target = (slot_id, form_key_for_layout.clone());
    let (focus_ime, entity_ime) = (snap.focus_handle.clone(), model.clone());
    let weak_drag_move = model.downgrade();
    let weak_drag_up = model.downgrade();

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
                    handled = this.handle_text_field_drag_move(
                        &drag_target_move,
                        &drag_painted,
                        slot_id,
                        ev,
                        window,
                        cx,
                    );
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
                    handled = this.handle_text_field_drag_up(&drag_target_up);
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
    let t = ThemeTokens::of(cx);
    let shell = model.read(cx);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let t = shell
        .control_preview
        .as_ref()
        .map_or(t, |preview| preview.tokens());
    let snap = capture_text_field_snapshot(&shell.text_inputs, &spec.kind, window);
    let loc = shell.ui_locale();
    let show_clear = shell.text_field_supports_clear(&spec.kind) && !snap.is_empty;
    let dismiss_menu = shell.text_field_can_dismiss_menu();
    let min_field_h = shell.text_field_min_height(&spec.kind, t);
    let accent_ring = snap.focused
        && !(snap.slot_id == ActiveSlot::Search && shell.catalog_ui.dir_focus_index.is_some());

    let field_layout: Rc<RefCell<Option<PaintedTextLayout>>> = Rc::new(RefCell::new(None));
    let text_el = render_text_canvas(model, &snap, spec.placeholder, t, field_layout.clone());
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

    let drag_target_click = (snap.slot_id, snap.form_key_for_layout);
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
        );
    }
    el.child(text_el)
        .when_some(clear_btn, |d, btn| d.child(btn))
        .into_any_element()
}
