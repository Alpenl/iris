//! Unified renderer for all `iris_api::Widget` variants shared between
//! `SidebarPanel` and `PluginModal`, backed by `kit::text_field` and `kit::form`.

use crate::ui::strings::feedback;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, Div, ElementId, Entity, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, RenderImage, Rgba,
    SharedString, Stateful, Styled, Window, canvas, div, fill, point, prelude::FluentBuilder, px,
    relative, rgb, size,
};
use iris_api::{RemoteResource, Widget};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::text_field::FormEnterCallback;
use super::super::kit::{
    Button, ellipsis_text, hbetween, hstack, stable_element_id, stable_ui_hash, text_label, tip_in,
    vstack,
};
use super::super::views::model_listener;
use super::overlay::resolve_overlay_color;
use super::plugin_icon_svg;
use crate::theme::{SPACE_LG, SPACE_XS, ThemeFonts, ThemeTokens};

const PILL_BTN_GAP: f32 = 6.;
const PILL_BTN_PAD_X: f32 = 9.;
const HAIRLINE_PX: f32 = 1.;
const DIVIDER_MARGIN: f32 = 2.;

mod controls;
mod layout;

pub(in crate::ui) use controls::ActiveSliderDrag;

const MAX_WIDGET_DEPTH: usize = 4;

type ValCallback<T> = Rc<dyn Fn(&mut WindowShell, T, &mut Window, &mut Context<WindowShell>)>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RowMode {
    Stacked,
    Inline,
    Wrapped,
}

#[derive(Clone)]
pub(super) enum WidgetSurface<'a> {
    Panel {
        mount: iris_api::v2::Id,
        footer_group: bool,
        revision: iris_api::v2::WireU64,
        width: f32,
        window: &'a Window,
    },
    Row {
        window: &'a Window,
        /// The dock panel showing the list and its width. `None` is the sidebar.
        panel: Option<(iris_api::v2::Id, f32)>,
        mount_id: iris_api::v2::Id,
        row_key: &'a str,
        revision: iris_api::v2::WireU64,
    },
    Sidebar {
        session: u64,
        section_ix: usize,
        window: &'a Window,
    },
    Modal {
        session: u64,
        modal_id: &'a str,
        modal_w: f32,
        inline_sidebar: bool,
        on_submit: FormEnterCallback,
        window: &'a Window,
    },
}

impl<'a> WidgetSurface<'a> {
    fn window(&self) -> &'a Window {
        match self {
            Self::Sidebar { window, .. }
            | Self::Panel { window, .. }
            | Self::Modal { window, .. }
            | Self::Row { window, .. } => window,
        }
    }

    pub(super) fn modal_id(&self) -> Option<&'a str> {
        match self {
            Self::Modal { modal_id, .. } => Some(modal_id),
            _ => None,
        }
    }

    pub(super) fn modal_session(&self) -> Option<u64> {
        match self {
            Self::Modal { session, .. } => Some(*session),
            _ => None,
        }
    }
}

// The host assigns a unique session to each panel publisher. A replacement
// can reuse the plugin ID, the action name and the entire layout.
fn sidebar_widget_scope(session: u64, section: usize, widget: usize) -> String {
    format!("sb:{session}:{section}:{widget}")
}

fn widget_id_scope(pid: &str, surface: &WidgetSurface<'_>, base_id: usize) -> String {
    match surface {
        WidgetSurface::Panel {
            mount, revision, ..
        } => format!("panel:{}:{}:{base_id}", mount.0, revision.0),
        WidgetSurface::Row {
            mount_id,
            row_key,
            revision,
            ..
        } => format!(
            "row:{}:{}:{}:{row_key}:{}:{base_id}",
            mount_id.0,
            pid.len(),
            row_key.len(),
            revision.0
        ),
        WidgetSurface::Sidebar {
            session,
            section_ix,
            ..
        } => sidebar_widget_scope(*session, *section_ix, base_id),
        WidgetSurface::Modal { session, .. } => format!("md:{session}:{base_id}"),
    }
}

/// Keep the same control when visibility filtering changes its position. GPUI
/// retains a pending mouse-down by element ID, so a replacement action must
/// get a distinct scope even when it reuses the same field or list item.
pub(super) fn widget_scope_id(widget: &Widget, fallback: usize) -> usize {
    let Some(key) = widget_scope_key(widget) else {
        return fallback;
    };
    // An action belongs to its control, not the parent layout. Replacing a
    // submit action must leave focus and rich-text selection in siblings alone.
    let scope = match widget {
        Widget::TextArea {
            draft_key,
            submit_action,
            ..
        } => stable_ui_hash((key, draft_key, submit_action)),
        Widget::Slider { action_id, .. } => stable_ui_hash((key, action_id)),
        Widget::Input { action_id, .. }
        | Widget::Toggle { action_id, .. }
        | Widget::Select { action_id, .. } => stable_ui_hash((key, action_id)),
        Widget::ListItem {
            action_id,
            secondary_action,
            ..
        } => stable_ui_hash((
            key,
            action_id,
            secondary_action.as_ref().map(|b| &b.action_id),
        )),
        _ => key,
    };
    scope as usize
}

fn widget_scope_key(widget: &Widget) -> Option<u64> {
    let kind = std::mem::discriminant(widget);
    Some(match widget {
        Widget::RichText { id, .. }
        | Widget::Document { id, .. }
        | Widget::Collection { id, .. }
        | Widget::TextArea { id, .. }
        | Widget::Slider { id, .. }
        | Widget::Input { id, .. }
        | Widget::Toggle { id, .. }
        | Widget::Select { id, .. }
        | Widget::ListItem { id, .. } => stable_ui_hash((kind, id)),
        Widget::Button {
            label, action_id, ..
        } => stable_ui_hash((kind, action_id, label)),
        Widget::ButtonGroup { buttons } => {
            let keys = buttons
                .iter()
                .map(|b| (&b.action_id, &b.label))
                .collect::<Vec<_>>();
            stable_ui_hash((kind, keys))
        }
        Widget::Link { label, url, .. } => stable_ui_hash((kind, url, label)),
        Widget::Image {
            action_id: Some(id),
            ..
        }
        | Widget::Badge {
            action_id: Some(id),
            ..
        } => stable_ui_hash((kind, id)),
        Widget::Row { children, .. }
        | Widget::Column { children, .. }
        | Widget::Card { children, .. } => {
            let keys = children
                .iter()
                .filter_map(widget_scope_key)
                .collect::<Vec<_>>();
            if keys.is_empty() {
                return None;
            }
            stable_ui_hash((kind, keys))
        }
        _ => return None,
    })
}

fn widget_element_id(kind: &'static str, scope: &str, sub: Option<&str>) -> ElementId {
    stable_element_id(kind, (scope, sub))
}

fn is_qr_dark_module(ch: char) -> bool {
    matches!(ch, '1' | '#' | '█' | '■' | '▓' | 'X' | 'x' | '@')
}

fn step_clamped(cur: f64, delta: f64, min: f64, max: f64) -> f64 {
    let raw = (cur + delta).clamp(min, max);
    ((raw * 1_000_000.0).round() / 1_000_000.0).clamp(min, max)
}

fn sanitize_range(value: f64, min: f64, max: f64, step: f64) -> (f64, f64, f64, f64) {
    const LIMIT: f64 = 1e9;
    let lo = if min.is_finite() {
        min.clamp(-LIMIT, LIMIT)
    } else {
        0.
    };
    let hi = max.clamp(-LIMIT, LIMIT);
    let (lo, hi) = if hi.is_finite() && hi > lo {
        (lo, hi)
    } else if lo <= LIMIT - 100. {
        (lo, lo + 100.)
    } else {
        (LIMIT - 100., LIMIT)
    };
    let st = if step.is_finite() && step.abs() > 1e-6 {
        step.abs().min(LIMIT)
    } else {
        1.0
    };
    (lo, hi, st, finite_value(value, lo, hi, lo))
}

fn finite_value(value: f64, lo: f64, hi: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(lo, hi)
    } else {
        fallback
    }
}

fn trunc_txt(s: impl Into<SharedString>, size: Pixels, col: Rgba) -> Div {
    ellipsis_text(s).text_size(size).text_color(col)
}

fn row_box(id: impl Into<ElementId>, active: bool, t: ThemeTokens) -> Stateful<Div> {
    hbetween(8.)
        .w_full()
        .id(id)
        .cursor_pointer()
        .border_l_2()
        .border_color(if active {
            t.accent
        } else {
            Rgba { a: 0., ..t.panel }
        })
        .when(active, |v| v.bg(t.selected))
        .hover(|s| s.bg(t.hover))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn progress_bar(ratio: f32, bar_color: Rgba, height_px: f32, t: ThemeTokens) -> Div {
    let rad = (height_px * 0.5).min(f32::from(t.radius_sm));
    div()
        .h(px(height_px))
        .w_full()
        .rounded(px(rad))
        .overflow_hidden()
        .bg(t.line)
        .child(div().h_full().w(relative(ratio)).bg(bar_color))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WidgetOwner {
    Sidebar(u64),
    Modal(u64),
    Dock(iris_api::v2::Id, iris_api::v2::WireU64),
    // Collection actions use content::Origin with a row key and revision.
    Row,
}

impl WidgetOwner {
    fn matches_form(
        self,
        covered: bool,
        modal: Option<u64>,
        sidebar: impl FnOnce() -> Option<u64>,
    ) -> bool {
        !covered
            && match self {
                Self::Modal(session) => modal == Some(session),
                Self::Sidebar(session) => modal.is_none() && sidebar() == Some(session),
                Self::Dock(..) | Self::Row => false,
            }
    }
}

#[derive(Clone, Debug)]
pub(in crate::ui) struct WidgetTarget {
    pub(in crate::ui) plugin: String,
    owner: WidgetOwner,
}
impl WidgetTarget {
    pub(in crate::ui) fn is_modal(&self) -> bool {
        matches!(self.owner, WidgetOwner::Modal(_))
    }
    fn panel(&self) -> Option<(iris_api::v2::Id, iris_api::v2::WireU64)> {
        match self.owner {
            WidgetOwner::Dock(mount, revision) => Some((mount, revision)),
            _ => None,
        }
    }
    pub(in crate::ui) fn is_current(&self, shell: &WindowShell) -> bool {
        if let Some((mount, revision)) = self.panel() {
            return !shell.has_active_modal() && shell.panel_widget_current(mount, revision);
        }
        let modal = shell
            .plugins()
            .window()
            .active_modal_session()
            .map(|(_, _, session)| session);
        self.owner
            .matches_form(shell.prompt_covers_forms(), modal, || {
                if shell.has_active_modal()
                    || shell.displayed_panel_provider().as_deref() != Some(&self.plugin)
                {
                    return None;
                }
                shell
                    .visible_sidebar_panels()
                    .find_map(|(pid, _, session)| (pid == self.plugin).then_some(session))
            })
            && modal.is_none_or(|session| shell.text_inputs.is_current_modal(session))
    }
    fn dispatch(
        &self,
        shell: &mut WindowShell,
        id: &str,
        value: Option<String>,
        w: &mut Window,
        cx: &mut Context<WindowShell>,
    ) -> bool {
        if !self.is_current(shell) {
            return false;
        }
        if let Some(panel) = self.panel() {
            shell.invoke_panel_widget(panel, id, value, cx);
        } else {
            shell.invoke_plugin_widget_action(&self.plugin, id, value, w, cx);
        }
        true
    }
    fn button(
        &self,
        shell: &mut WindowShell,
        id: &str,
        w: &mut Window,
        cx: &mut Context<WindowShell>,
    ) {
        self.dispatch(shell, id, None, w, cx);
    }
}
fn dispatch_widget_value(
    this: &mut WindowShell,
    target: (&WidgetTarget, &str, Option<&str>, Option<&str>),
    next_val: String,
    w: &mut Window,
    cx: &mut Context<WindowShell>,
) {
    let (target, id, action_id, modal_key) = target;
    let pid = target.plugin.as_str();
    let explicit_act = action_id.filter(|a| !a.is_empty());
    if let Some(mk) = modal_key {
        if !target.is_current(this)
            || this
                .text_inputs
                .form_fields
                .get(mk)
                .is_none_or(|field| field.text() == next_val)
        {
            return;
        }
        this.set_form_value(mk, next_val.clone());
        this.plugin_modal_draft_changed();
        this.reconcile_input_focus(w, cx);
        if let Some(act) = explicit_act {
            this.invoke_plugin_widget_action(pid, act, Some(next_val), w, cx);
        } else {
            this.notify_ui(cx);
        }
    } else {
        target.dispatch(this, explicit_act.unwrap_or(id), Some(next_val), w, cx);
    }
}

pub(super) struct PillButtonStyle {
    pub(super) icon_path: Option<SharedString>,
    pub(super) accent: bool,
    pub(super) color: Option<Rgba>,
    pub(super) disabled: bool,
    pub(super) tooltip: Option<String>,
}

fn icon_pill_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    style: PillButtonStyle,
    height: Pixels,
    rest_bg: Rgba,
    t: ThemeTokens,
    loc: UiLocale,
) -> Button {
    let PillButtonStyle {
        icon_path,
        accent: hi,
        color,
        disabled,
        tooltip,
    } = style;
    let border_col = color.unwrap_or(if hi { t.accent } else { t.line_strong });
    let text_col = color.unwrap_or(if hi { t.accent_text } else { t.text });
    let icon_col = color.unwrap_or(if hi { t.accent_text } else { t.text_dim });
    let tooltip = tooltip.filter(|s| !s.trim().is_empty()).or_else(|| {
        disabled.then(|| {
            loc.pick("插件已停用此操作", "This action is disabled by the plugin")
                .to_owned()
        })
    });
    Button::surface(
        id,
        Some(
            gpui::StyleRefinement::default()
                .bg(t.hover)
                .text_color(t.text),
        ),
        None,
        t,
    )
    .disabled(disabled)
    .flex()
    .items_center()
    .gap(px(PILL_BTN_GAP))
    .h(height)
    .max_w_full()
    .min_w_0()
    .px(px(PILL_BTN_PAD_X))
    .rounded(t.radius_md)
    .border_1()
    .border_color(border_col)
    .bg(if hi && color.is_none() {
        t.accent
    } else {
        rest_bg
    })
    .text_size(t.text_sm)
    .text_color(text_col)
    .when_some(tooltip, |d, tip_str| d.tooltip(tip_in(t, tip_str, None)))
    .stop_mouse_down(MouseButton::Left)
    .when_some(icon_path, |d, path| {
        d.child(plugin_icon_svg(path, t.icon_sm, icon_col))
    })
    .child(ellipsis_text(label))
}

/// ISO/IEC 18004 requires at least 4 modules of pure-white quiet zone on every side.
const QR_QUIET_MODULES: usize = 4;

struct QrMatrix {
    width: usize,
    height: usize,
    dark_runs: Vec<Vec<(usize, usize)>>,
}

impl QrMatrix {
    fn from_lines(matrix: &[String]) -> Option<Self> {
        let grid: Vec<Vec<bool>> = matrix
            .iter()
            .filter(|r| !r.is_empty())
            .take(177)
            .map(|row| row.chars().take(177).map(is_qr_dark_module).collect())
            .collect();
        let (mut min_r, mut max_r) = (usize::MAX, 0usize);
        let (mut min_c, mut max_c) = (usize::MAX, 0usize);
        for (ry, row) in grid.iter().enumerate() {
            for (cx, &dark) in row.iter().enumerate() {
                if dark {
                    min_r = min_r.min(ry);
                    max_r = max_r.max(ry);
                    min_c = min_c.min(cx);
                    max_c = max_c.max(cx);
                }
            }
        }
        if min_r > max_r || min_c > max_c {
            return None;
        }
        let width = max_c - min_c + 1;
        let height = max_r - min_r + 1;
        let mut dark_runs = Vec::with_capacity(height);
        for row in &grid[min_r..=max_r] {
            let mut runs = Vec::new();
            let mut run_start = None;
            for col in 0..width {
                let dark = row.get(min_c + col).copied().unwrap_or(false);
                match (run_start, dark) {
                    (None, true) => run_start = Some(col),
                    (Some(s), false) => {
                        runs.push((s, col));
                        run_start = None;
                    }
                    _ => {}
                }
            }
            if let Some(s) = run_start {
                runs.push((s, width));
            }
            dark_runs.push(runs);
        }
        Some(Self {
            width,
            height,
            dark_runs,
        })
    }

    fn dim(&self) -> usize {
        self.width.max(self.height).max(1)
    }
}

fn qr_canvas_metrics(dim: usize, max_logical: f32, scale_factor: f32) -> (f32, f32) {
    let scale = if scale_factor.is_finite() && scale_factor >= 1.0 {
        scale_factor
    } else {
        1.0
    };
    let total_modules = (dim.max(1) + QR_QUIET_MODULES * 2) as f32;
    let max_dev = (max_logical.max(64.0) * scale).floor();
    let cap_dev = (8.0 * scale).ceil();
    let mod_dev = (max_dev / total_modules).floor().clamp(1.0, cap_dev);
    let total_logical = (mod_dev * total_modules) / scale;
    (mod_dev, total_logical)
}

fn render_pixel_grid_widget(
    ctx: &WidgetCx<'_>,
    (max_logical_side, scale_factor): (f32, f32),
    widget: Widget,
    mono_font: SharedString,
) -> AnyElement {
    let Widget::PixelGrid {
        label,
        rows,
        copy_text,
        caption,
    } = widget
    else {
        return div().into_any_element();
    };
    let model = ctx.model;
    let scope = &ctx.scope;
    let loc = ctx.loc;
    let t = ctx.t;
    let parsed = QrMatrix::from_lines(&rows);
    let copy_row = copy_text.filter(|s| !s.trim().is_empty()).map(|data| {
        let copy_payload = data.clone();
        let btn = chip_button(
            widget_element_id("pl-grid-copy", scope, Some(&data)),
            loc.pick("复制内容", "Copy"),
            false,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            let loc = this.ui_locale();
            cx.write_to_clipboard(ClipboardItem::new_string(copy_payload.clone()));
            this.show_toast(feedback::content_copied(loc), cx);
        }));
        let url_txt = trunc_txt(data, t.text_xs, t.text_dim)
            .flex_1()
            .font_family(mono_font);
        hbetween(8.).w_full().child(url_txt).child(btn)
    });

    let grid = parsed.map(|qr| {
        let dim = qr.dim();
        let (_, total_logical) = qr_canvas_metrics(dim, max_logical_side, scale_factor);
        let qr = Rc::new(qr);
        let qr_paint = qr.clone();
        let qr_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                window.paint_quad(fill(bounds, rgb(0xFFFFFF)));
                let scale = window.scale_factor();
                let scale = if scale.is_finite() && scale >= 1.0 {
                    scale
                } else {
                    1.0
                };
                let avail_w = f32::from(bounds.size.width) * scale;
                let avail_h = f32::from(bounds.size.height) * scale;
                let total_modules = (qr_paint.dim() + QR_QUIET_MODULES * 2) as f32;
                let mod_dev = ((avail_w.min(avail_h) + 0.05) / total_modules)
                    .floor()
                    .max(1.0);
                let qr_dev_w = mod_dev * qr_paint.width as f32;
                let qr_dev_h = mod_dev * qr_paint.height as f32;
                let origin_dev_x =
                    (f32::from(bounds.origin.x) * scale + (avail_w - qr_dev_w) * 0.5).round();
                let origin_dev_y =
                    (f32::from(bounds.origin.y) * scale + (avail_h - qr_dev_h) * 0.5).round();

                for (ry, runs) in qr_paint.dark_runs.iter().enumerate() {
                    if runs.is_empty() {
                        continue;
                    }
                    let y0 = px((origin_dev_y + ry as f32 * mod_dev) / scale);
                    let y1 = px((origin_dev_y + (ry + 1) as f32 * mod_dev) / scale);
                    let h = y1 - y0;
                    for &(rx0, rx1) in runs {
                        let x0 = px((origin_dev_x + rx0 as f32 * mod_dev) / scale);
                        let x1 = px((origin_dev_x + rx1 as f32 * mod_dev) / scale);
                        window.paint_quad(fill(
                            Bounds::new(point(x0, y0), size(x1 - x0, h)),
                            rgb(0x000000),
                        ));
                    }
                }
            },
        )
        .w(px(total_logical))
        .h(px(total_logical))
        .flex_none();

        let sheet = div()
            .flex_none()
            .bg(rgb(0xFFFFFF))
            .border_1()
            .border_color(t.line_strong)
            .child(qr_canvas);
        hstack(0.)
            .w_full()
            .justify_center()
            .py(px(SPACE_XS))
            .child(sheet)
    });

    vstack(8.)
        .w_full()
        .when(!label.is_empty(), |d| {
            d.child(text_label(label, t.text_sm, t.text_muted))
        })
        .children(grid)
        .children(copy_row)
        .when_some(caption.filter(|h| !h.trim().is_empty()), |d, h| {
            d.child(text_label(h, t.text_sm, t.text_dim))
        })
        .into_any_element()
}

/// Shared render environment threaded across recursive plugin widget trees.
pub(super) struct WidgetRenderCtx<'a> {
    pub(super) model: &'a Entity<WindowShell>,
    pub(super) pid: &'a str,
    pub(super) surface: &'a WidgetSurface<'a>,
    pub(super) missing_thumbs: &'a mut Vec<(String, RemoteResource)>,
    pub(super) t: ThemeTokens,
    pub(super) cx: &'a App,
}

impl WidgetRenderCtx<'_> {
    fn target(&self) -> WidgetTarget {
        WidgetTarget {
            plugin: self.pid.to_owned(),
            owner: match self.surface {
                WidgetSurface::Panel {
                    mount, revision, ..
                } => WidgetOwner::Dock(*mount, *revision),
                WidgetSurface::Row { .. } => WidgetOwner::Row,
                WidgetSurface::Modal { session, .. } => WidgetOwner::Modal(*session),
                WidgetSurface::Sidebar { session, .. } => WidgetOwner::Sidebar(*session),
            },
        }
    }
}
/// Everything a single widget renderer needs besides the widget itself.
struct WidgetCx<'a> {
    target: WidgetTarget,
    model: &'a Entity<WindowShell>,
    pid: &'a str,
    scope: String,
    modal_id: Option<&'a str>,
    rest_bg: Rgba,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &'a App,
}

impl WidgetCx<'_> {
    /// Form-state key of a modal-scoped control; sidebar controls keep no local state.
    fn modal_key(&self, id: &str) -> Option<String> {
        self.modal_id
            .map(|modal_id| format!("modal:{}:{modal_id}:{id}", self.pid))
    }

    fn form_text(&self, key: Option<&str>) -> Option<String> {
        let fields = &self.model.read(self.cx).text_inputs.form_fields;
        key.and_then(|k| fields.get(k))
            .map(|s| s.text().to_string())
    }

    fn control_h(&self) -> Pixels {
        if self.modal_id.is_some() {
            self.t.control_h_md
        } else {
            self.t.control_h_sm
        }
    }

    pub(super) fn render_plugin_button_item(
        &self,
        btn: iris_api::ButtonSpec,
        placement: PluginButtonPlacement,
    ) -> AnyElement {
        let t = self.t;
        let icon_path = btn
            .icon
            .as_deref()
            .and_then(crate::assets::custom_icon_path);
        let custom_col = btn.color.as_ref().map(|c| resolve_overlay_color(c, 1.0, t));
        let (elem_id, height, quiet) = match &placement {
            PluginButtonPlacement::Single(_) => (
                widget_element_id("pl-btn", &self.scope, None),
                t.control_h_md,
                false,
            ),
            PluginButtonPlacement::Group { index, toolbar } => (
                widget_element_id("pl-gbtn", &self.scope, Some(&index.to_string())),
                t.control_h_sm,
                *toolbar && !btn.accent && custom_col.is_none(),
            ),
            PluginButtonPlacement::RowSecondary { item_id } => (
                widget_element_id("pl-li-sec", &self.scope, Some(item_id)),
                px((f32::from(t.control_h_sm) - 2.).max(20.)),
                false,
            ),
        };
        let disabled = btn.disabled;
        let action_id = btn.action_id;
        let mut button = icon_pill_button(
            elem_id,
            btn.label,
            PillButtonStyle {
                icon_path,
                accent: btn.accent,
                color: custom_col,
                disabled,
                tooltip: btn.tooltip,
            },
            height,
            self.rest_bg,
            t,
            self.loc,
        )
        .when(quiet, |b| {
            b.border_0().px(px(4.)).text_size(t.text_xs).rounded(px(5.))
        });
        let pid_owned = self.target.clone();
        match placement {
            PluginButtonPlacement::Single(origin) => {
                button = button.busy(
                    origin
                        .as_ref()
                        .is_some_and(|src| src.busy(self.model.read(self.cx), &action_id)),
                );
                #[cfg(any(debug_assertions, feature = "devtools"))]
                if origin.is_none() {
                    let id = action_id.clone();
                    button = button.relative().child(super::content::probe(
                        self.model.read(self.cx),
                        move |p, b| {
                            p.buttons.insert(id, b);
                        },
                    ));
                }
                button.on_click(model_listener(self.model, move |this, _, w, cx| {
                    if disabled {
                        return;
                    }
                    if let Some(origin) = &origin {
                        origin.activate(
                            this,
                            iris_api::content::TextAction::Plugin {
                                action_id: action_id.clone(),
                            },
                            w,
                            cx,
                        );
                    } else {
                        pid_owned.button(this, &action_id, w, cx);
                    }
                }))
            }
            PluginButtonPlacement::Group { .. } => {
                #[cfg(any(debug_assertions, feature = "devtools"))]
                if let Some((mount, _)) = self.target.panel() {
                    let bounds = self
                        .model
                        .read(self.cx)
                        .panels
                        .bounds(super::panels::PanelKey::Mounted(mount));
                    button = bounds.measure(format!("action-{action_id}"), button);
                }
                button.on_click(model_listener(self.model, move |this, _, w, cx| {
                    if !disabled {
                        pid_owned.button(this, &action_id, w, cx);
                    }
                }))
            }
            PluginButtonPlacement::RowSecondary { .. } => button.flex_none().on_click_in_row(
                model_listener(self.model, move |this, _, w, cx| {
                    if !disabled {
                        pid_owned.button(this, &action_id, w, cx);
                    }
                }),
            ),
        }
    }
}

pub(super) enum PluginButtonPlacement {
    Single(Option<super::content::Origin>),
    Group { index: usize, toolbar: bool },
    RowSecondary { item_id: String },
}

pub(super) fn render_plugin_widget(
    rctx: &mut WidgetRenderCtx<'_>,
    base_id: usize,
    widget: Widget,
) -> AnyElement {
    let scope = widget_id_scope(rctx.pid, rctx.surface, widget_scope_id(&widget, base_id));
    render_widget_node(rctx, scope, 0, RowMode::Stacked, widget)
}

fn render_label_widget(
    widget: Widget,
    inline_sidebar_modal: bool,
    fonts: &ThemeFonts,
    t: ThemeTokens,
) -> AnyElement {
    let Widget::Label {
        text,
        muted,
        mono,
        color,
        size,
        bold,
        ..
    } = widget
    else {
        return div().into_any_element();
    };
    let col = color
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(if muted { t.text_dim } else { t.text });
    let sz = size.filter(|s| s.is_finite()).map_or(
        if inline_sidebar_modal && muted {
            t.text_xs
        } else {
            t.text_sm
        },
        |s| px(s.clamp(8., 64.)),
    );
    text_label(text, sz, col)
        .font_family(if mono {
            fonts.mono.clone()
        } else {
            fonts.ui.clone()
        })
        .when(bold, |d| d.font_weight(FontWeight::BOLD))
        .into_any_element()
}

fn render_stat_widget(
    label: String,
    value: String,
    accent: bool,
    color: Option<iris_api::Color>,
    fonts: &ThemeFonts,
    t: ThemeTokens,
) -> AnyElement {
    let val_col = color
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(if accent { t.accent } else { t.text });
    hbetween(8.)
        .w_full()
        .child(trunc_txt(label, t.text_sm, t.text_dim).flex_1())
        .child(
            text_label(value, t.text_sm, val_col)
                .flex_none()
                .whitespace_nowrap()
                .font_family(fonts.mono.clone()),
        )
        .into_any_element()
}

fn render_progress_widget(
    label: String,
    ratio: f32,
    color: Option<iris_api::Color>,
    value_text: Option<String>,
    height: Option<f32>,
    fonts: &ThemeFonts,
    t: ThemeTokens,
) -> AnyElement {
    let pct = if ratio.is_finite() {
        ratio.clamp(0., 1.)
    } else {
        0.
    };
    let bar_col = color
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(t.accent);
    let bar_h = height
        .filter(|h| h.is_finite())
        .map_or(4., |h| h.clamp(2., 32.));
    let val_txt = value_text.filter(|s| !s.is_empty());
    let has_header = !label.is_empty() || val_txt.is_some();
    vstack(4.)
        .w_full()
        .when(has_header, |d| {
            d.child(
                hbetween(8.)
                    .w_full()
                    .child(trunc_txt(label, t.text_xs, t.text_dim).flex_1())
                    .when_some(val_txt, |r, vt| {
                        r.child(
                            text_label(vt, t.text_xs, t.text_muted)
                                .flex_none()
                                .whitespace_nowrap()
                                .font_family(fonts.mono.clone()),
                        )
                    }),
            )
        })
        .child(progress_bar(pct, bar_col, bar_h, t))
        .into_any_element()
}

fn render_button_group_widget(
    ctx: &WidgetCx<'_>,
    buttons: Vec<iris_api::ButtonSpec>,
    toolbar: bool,
) -> AnyElement {
    div()
        .when(!toolbar, |d| d.w_full())
        .flex()
        .flex_wrap()
        .gap(px(if toolbar { 1. } else { SPACE_XS }))
        .children(buttons.into_iter().enumerate().map(|(index, btn)| {
            ctx.render_plugin_button_item(btn, PluginButtonPlacement::Group { index, toolbar })
        }))
        .into_any_element()
}

fn resolve_pixel_grid_bounds(
    surface: &WidgetSurface<'_>,
    model: &Entity<WindowShell>,
    cx: &App,
) -> (f32, f32) {
    match surface {
        WidgetSurface::Modal {
            window, modal_w, ..
        } => ((*modal_w - 64.0).clamp(160.0, 320.0), window.scale_factor()),
        WidgetSurface::Panel { width, window, .. }
        | WidgetSurface::Row {
            panel: Some((_, width)),
            window,
            ..
        } => ((width - 24.).clamp(120., 320.), window.scale_factor()),
        WidgetSurface::Sidebar { window, .. } | WidgetSurface::Row { window, .. } => {
            let m = model.read(cx);
            let sb_w = m.effective_sidebar_content_width(f32::from(window.viewport_size().width));
            ((sb_w - 64.0).clamp(140.0, 256.0), window.scale_factor())
        }
    }
}

fn render_divider_widget(row_mode: RowMode, t: ThemeTokens) -> AnyElement {
    if row_mode == RowMode::Stacked {
        div()
            .h(px(HAIRLINE_PX))
            .w_full()
            .my(px(DIVIDER_MARGIN))
            .bg(t.line)
            .into_any_element()
    } else {
        div()
            .w(px(HAIRLINE_PX))
            .h(px(SPACE_LG))
            .flex_none()
            .mx(px(DIVIDER_MARGIN))
            .bg(t.line)
            .into_any_element()
    }
}

pub(super) fn resolve_widget_thumbnail(
    rctx: &mut WidgetRenderCtx<'_>,
    thumbnail: Option<&RemoteResource>,
) -> Option<Arc<RenderImage>> {
    thumbnail.and_then(|res| {
        let shell = rctx.model.read(rctx.cx);
        let cached = shell.cached_widget_thumbnail(rctx.pid, res);
        if cached.is_none()
            && rctx.missing_thumbs.len() < 8
            && shell.needs_widget_thumbnail(rctx.pid, res)
            && !rctx
                .missing_thumbs
                .iter()
                .any(|(p, r)| p == rctx.pid && r == res)
        {
            rctx.missing_thumbs
                .push((rctx.pid.to_string(), res.clone()));
        }
        cached
    })
}

pub(super) fn render_widget_node(
    rctx: &mut WidgetRenderCtx<'_>,
    scope: String,
    depth: usize,
    row_mode: RowMode,
    widget: Widget,
) -> AnyElement {
    if depth > MAX_WIDGET_DEPTH {
        return div().into_any_element();
    }
    let is_intrinsic = matches!(
        &widget,
        Widget::Badge { .. }
            | Widget::Button { .. }
            | Widget::Divider
            | Widget::Image { width: Some(_), .. }
    );
    let modal_id = rctx.surface.modal_id();
    let is_modal = modal_id.is_some();
    let inline_sidebar_modal = matches!(
        rctx.surface,
        WidgetSurface::Modal {
            inline_sidebar: true,
            ..
        }
    );
    let t = rctx.t;
    let loc = rctx.model.read(rctx.cx).ui_locale();
    let fonts = ThemeFonts::of(rctx.cx);
    let ctx = WidgetCx {
        target: rctx.target(),
        model: rctx.model,
        pid: rctx.pid,
        scope,
        modal_id,
        rest_bg: if is_modal { t.window_bg } else { t.panel },
        loc,
        t,
        cx: rctx.cx,
    };

    let fill = matches!(
        &widget,
        Widget::Document {
            height: iris_api::TextAreaHeight::Fill,
            ..
        }
    );
    let toolbar = depth == 0
        && matches!(widget, Widget::ButtonGroup { .. })
        && matches!(
            rctx.surface,
            WidgetSurface::Panel {
                footer_group: true,
                ..
            }
        );
    let is_collection = matches!(widget, Widget::Collection { .. });
    let content = match widget {
        Widget::RichText {
            id,
            content,
            max_lines,
            expandable,
        } => {
            let origin = super::content::Origin::capture(rctx, Some(id.clone()));
            super::rich_text::render(
                rctx,
                ctx.scope.clone(),
                id,
                content,
                max_lines,
                expandable,
                move |shell, action, window, cx| origin.activate(shell, action, window, cx),
            )
        }
        Widget::Collection { id, follow, .. } => {
            let panel = match rctx.surface {
                WidgetSurface::Panel { mount, width, .. } => Some((*mount, *width)),
                _ => None,
            };
            super::collection::render(rctx.model, rctx.pid, panel, &id, follow)
        }
        area @ Widget::TextArea { .. } => ctx.text_area(area, rctx),
        label @ Widget::Label { .. } => render_label_widget(label, inline_sidebar_modal, &fonts, t),
        Widget::Stat {
            label,
            value,
            accent,
            color,
        } => render_stat_widget(label, value, accent, color, &fonts, t),
        Widget::Progress {
            label,
            ratio,
            color,
            value_text,
            height,
        } => render_progress_widget(label, ratio, color, value_text, height, &fonts, t),
        slider @ Widget::Slider { .. } => ctx.slider(slider),
        Widget::Button {
            label,
            action_id,
            icon,
            accent,
            color,
            disabled,
            tooltip,
        } => ctx.render_plugin_button_item(
            iris_api::ButtonSpec {
                label,
                action_id,
                icon,
                accent,
                color,
                disabled,
                tooltip,
            },
            PluginButtonPlacement::Single(
                matches!(rctx.surface, WidgetSurface::Row { .. })
                    .then(|| super::content::Origin::capture(rctx, None)),
            ),
        ),
        Widget::ButtonGroup { buttons } => render_button_group_widget(&ctx, buttons, toolbar),
        area @ Widget::Document { .. } => {
            let (surface, width) = match rctx.surface {
                WidgetSurface::Panel { mount, width, .. } => (
                    iris_api::TextSurface::DockPanel { mount_id: *mount },
                    *width,
                ),
                _ => (iris_api::TextSurface::Sidebar, 0.),
            };
            super::panels::documents::text_area(
                rctx.model,
                Some(rctx.pid),
                surface,
                &area,
                rctx.surface.window(),
                width,
                rctx.cx,
            )
        }
        input @ Widget::Input { .. } => ctx.input(input, rctx.surface),
        Widget::Toggle {
            id,
            label,
            checked,
            action_id,
            ..
        } => ctx.toggle(id, label, checked, action_id),
        Widget::Select {
            id,
            label,
            selected,
            options,
            action_id,
            ..
        } => ctx.select(id, label, selected, options, action_id),
        item @ Widget::ListItem { .. } => ctx.list_item(item, rctx),
        grid @ Widget::PixelGrid { .. } => render_pixel_grid_widget(
            &ctx,
            resolve_pixel_grid_bounds(rctx.surface, rctx.model, rctx.cx),
            grid,
            fonts.mono,
        ),
        Widget::Link {
            label,
            url,
            button_text,
        } => ctx.link(label, url, button_text),
        Widget::Row {
            children,
            gap,
            wrap,
            ..
        } => layout::render_row(&ctx.scope, rctx, depth, children, gap, wrap),
        Widget::Column { children, gap, .. } => {
            layout::render_column(&ctx.scope, rctx, depth, children, gap)
        }
        card @ Widget::Card { .. } => layout::render_card(&ctx.scope, rctx, depth, card),
        badge @ Widget::Badge { .. } => layout::render_badge(&ctx, row_mode, badge),
        image @ Widget::Image { .. } => layout::render_image(&ctx.scope, rctx, image),
        Widget::Divider => render_divider_widget(row_mode, t),
    };
    let wrapper = div().id(widget_element_id("plugin-widget", &ctx.scope, None));
    match row_mode {
        RowMode::Stacked if is_collection => wrapper
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(content)
            .into_any_element(),
        RowMode::Stacked => wrapper
            .when(!toolbar, |w| w.w_full())
            .map(|w| {
                if fill {
                    w.flex_1().min_h(px(94.)).flex().flex_col()
                } else {
                    w.flex_none()
                }
            })
            .child(content)
            .into_any_element(),
        RowMode::Wrapped => wrapper.min_w_0().child(content).into_any_element(),
        RowMode::Inline if is_intrinsic => wrapper
            .flex_none()
            .min_w_0()
            .child(content)
            .into_any_element(),
        RowMode::Inline => wrapper.flex_1().min_w_0().child(content).into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        QR_QUIET_MODULES, QrMatrix, finite_value, qr_canvas_metrics, sanitize_range,
        sidebar_widget_scope, step_clamped, widget_element_id, widget_scope_id,
    };

    #[test]
    fn slider_drag_clearing_matches_modal_identity_and_sidebar_visibility() {
        use super::WidgetOwner::{Modal, Sidebar};
        for close in [false, true] {
            for covered in [false, true] {
                for modal in [None, Some(1), Some(2), Some(3)] {
                    for sidebar in [None, Some(4), Some(5)] {
                        let live = |owner: super::WidgetOwner| {
                            !close && owner.matches_form(covered, modal, || sidebar)
                        };
                        assert_eq!(
                            live(Sidebar(4)),
                            !(close || covered) && modal.is_none() && sidebar == Some(4)
                        );
                        assert_eq!(live(Modal(1)), !(close || covered) && modal == Some(1));
                    }
                }
            }
        }
    }

    #[test]
    fn widget_element_ids_stay_unique_across_plugins_sections_and_controls() {
        let s1 = sidebar_widget_scope(1, 0, 0);
        let s2 = sidebar_widget_scope(2, 0, 0);
        let s3 = sidebar_widget_scope(1, 1, 0);
        let s4 = sidebar_widget_scope(1, 0, 1);
        assert_eq!(s1, sidebar_widget_scope(1, 0, 0));
        assert_ne!(
            widget_element_id("pl-btn", &s1, None),
            widget_element_id("pl-btn", &s2, None)
        );
        assert_ne!(
            widget_element_id("pl-btn", &s1, None),
            widget_element_id("pl-btn", &s3, None)
        );
        assert_ne!(
            widget_element_id("pl-gbtn", &s1, Some("0")),
            widget_element_id("pl-gbtn", &s4, Some("0"))
        );
        assert_ne!(
            widget_element_id("pl-sel", &s1, Some("0")),
            widget_element_id("pl-sel", &s1, Some("1"))
        );
        let scoped = format!(
            "md:{}:{}:{}:{}:{}",
            "a:b".len(),
            "a:b",
            "c".len(),
            "c",
            0usize
        );
        let other = format!(
            "md:{}:{}:{}:{}:{}",
            "a".len(),
            "a",
            "b:c".len(),
            "b:c",
            0usize
        );
        assert_ne!(scoped, other);
    }

    #[test]
    fn widget_scopes_follow_declared_ids_when_visible_rows_change() {
        let input = |id: &str| iris_api::Widget::Input {
            id: id.into(),
            label: None,
            value: String::new(),
            placeholder: String::new(),
            secret: false,
            action_id: None,
            visible_when: None,
        };
        let input_a = input("account");
        let input_b = input("password");
        assert_eq!(widget_scope_id(&input_a, 0), widget_scope_id(&input_a, 7));
        assert_ne!(widget_scope_id(&input_a, 0), widget_scope_id(&input_b, 0));

        let row = iris_api::Widget::Column {
            children: vec![input_a.clone()],
            gap: None,
            visible_when: None,
        };
        assert_eq!(widget_scope_id(&row, 1), widget_scope_id(&row, 4));

        let mut replacement = row.clone();
        let iris_api::Widget::Column { children, .. } = &mut replacement else {
            unreachable!()
        };
        let iris_api::Widget::Input { action_id, .. } = &mut children[0] else {
            unreachable!()
        };
        *action_id = Some("publish".into());
        assert_ne!(
            widget_scope_id(&input_a, 0),
            widget_scope_id(&children[0], 0)
        );
        assert_eq!(widget_scope_id(&row, 1), widget_scope_id(&replacement, 1));
    }

    #[test]
    fn slider_range_sanitization_handles_nan_infinity_and_inverted_bounds() {
        let (lo, hi, st, val) = sanitize_range(f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0);
        assert!(lo.is_finite() && hi.is_finite() && hi > lo && st > 0.0 && val.is_finite());

        let (lo2, hi2, _, val2) = sanitize_range(50.0, 10.0, 10.0, -5.0);
        assert_eq!(lo2, 10.0);
        assert_eq!(hi2, 110.0);
        assert_eq!(val2, 50.0);
        assert_eq!(finite_value(f64::NAN, 0.0, 10.0, 3.0), 3.0);
        assert_eq!(step_clamped(0.1, 0.2, 0.0, 1.0), 0.3);
    }

    #[test]
    fn qr_matrix_coalesces_dark_runs_and_snaps_to_device_integer_modules() {
        let rows = vec![
            "11101".to_string(),
            "10001".to_string(),
            "11111".to_string(),
        ];
        let qr = QrMatrix::from_lines(&rows).expect("valid qr");
        assert_eq!((qr.width, qr.height), (5, 3));
        assert_eq!(qr.dark_runs[0], vec![(0, 3), (4, 5)]);
        assert_eq!(qr.dark_runs[2], vec![(0, 5)]);

        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            let (mod_dev, total_logical) = qr_canvas_metrics(29, 220.0, scale);
            assert_eq!(mod_dev, mod_dev.floor());
            assert!(mod_dev >= 1.0);
            let expected = (29 + QR_QUIET_MODULES * 2) as f32 * mod_dev;
            assert!((total_logical * scale - expected).abs() < 1e-3);
        }

        // QR v40 (177×177) must not be truncated at 96×96.
        let v40_rows = vec!["1".repeat(177); 177];
        let v40 = QrMatrix::from_lines(&v40_rows).expect("valid v40 qr");
        assert_eq!((v40.width, v40.height), (177, 177));
    }
}
