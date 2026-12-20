//! Host-owned renderers for the plugin UI workbench:
//! - Sidebar plugin panels (`render_plugin_sidebar`)
//! - Control bar status badge slot (`render_plugin_status_slot`)
//! - Declarative `PluginModal` built on `kit::modal::modal_shell` with async validation

pub(super) mod overlay;
mod widgets;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, DevicePixels, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, RenderImage, Rgba, SharedString, StatefulInteractiveElement, Styled, Svg,
    SvgRenderer, SvgSize, Window, canvas, div, prelude::FluentBuilder, px, svg,
};
use iris_api::{PluginModal, RemoteResource, SidebarPanel, StatusBadge};

use super::WindowShell;
use super::kit::modal::{ModalCallback, ModalShellSpec, modal_shell};
use super::kit::{Button, ButtonSize, ButtonVariant, ellipsis_text, hstack, tip, vstack};
use super::state::PopoverKind;
use super::views::model_listener;
use crate::theme::{ThemeFonts, ThemeTokens};
use overlay::resolve_overlay_color;
use widgets::{WidgetSurface, render_plugin_widget};

pub(in crate::ui) const MAX_VISIBLE_STATUS_BADGES: usize = 2;
pub(super) const MAX_INLINE_SVG_RASTER_DIM: u32 = 1024;
const MAX_INLINE_SVG_PER_PLUGIN: usize = 16;
const MAX_INLINE_SVG_GLOBAL: usize = 64;
const MAX_INLINE_SVG_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_INLINE_SVG_IN_FLIGHT_PER_PLUGIN: usize = 4;
const MAX_INLINE_SVG_IN_FLIGHT_GLOBAL: usize = 12;
const MAX_INLINE_SVG_FRAME_SCHEDULE: usize = 8;

/// Fast 2-lane 64-bit word hash for inline SVG cache lookup rejection (avoids serial
/// byte-by-byte FNV-1a chains across multi-KB SVG documents on every render frame).
fn hash_svg_bytes(svg: &str) -> u64 {
    const K1: u64 = 0x517c_c1b7_2722_0a95;
    const K2: u64 = 0x9e37_79b9_7f4a_7c15;
    let bytes = svg.as_bytes();
    let mut h1 = 0xcbf2_9ce4_8422_2325u64 ^ (bytes.len() as u64);
    let mut h2 = 0x8422_2325_cbf2_9ce4u64;
    let (chunks, rem) = bytes.as_chunks::<16>();
    for chunk in chunks {
        let w1 = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let w2 = u64::from_le_bytes([
            chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
        ]);
        h1 = (h1.rotate_left(5) ^ w1).wrapping_mul(K1);
        h2 = (h2.rotate_left(7) ^ w2).wrapping_mul(K2);
    }
    let (rem8, tail_bytes) = rem.as_chunks::<8>();
    if let Some(chunk) = rem8.first() {
        let w = u64::from_le_bytes(*chunk);
        h1 = (h1.rotate_left(5) ^ w).wrapping_mul(K1);
    }
    let mut tail = 0u64;
    for (shift, &b) in tail_bytes.iter().enumerate() {
        tail |= u64::from(b) << (shift * 8);
    }
    h2 = (h2.rotate_left(7) ^ tail).wrapping_mul(K2);
    let mut h = h1 ^ h2.rotate_left(31);
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 33)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InlineSvgKey {
    pub(super) owner: String,
    pub(super) svg: String,
    pub(super) svg_hash: u64,
    pub(super) width: u32,
    pub(super) height: u32,
}

pub(super) struct InlineSvgRequest {
    pub(super) owner: String,
    pub(super) svg: String,
    pub(super) normalized_svg: String,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) raster_w: u32,
    pub(super) raster_h: u32,
}

pub(super) enum InlineSvgLookup {
    Ready(Arc<RenderImage>),
    InFlight,
    Failed,
}

enum InlineSvgEntry {
    Ready {
        image: Arc<RenderImage>,
        bytes: usize,
    },
    Failed,
}

struct InlineSvgSlot {
    key: InlineSvgKey,
    entry: InlineSvgEntry,
    last_used: Cell<u64>,
}

/// Bounded, owner-evicted raster cache for inline `Widget::Image { svg }` payloads.
///
/// Replaces `gpui::img(Arc<Image>)` (which leaks decoded SVGs permanently in GPUI's
/// `App::loading_assets` map and rasterizes unclamped intrinsic SVG sizes) with a
/// bounded `Arc<RenderImage>` cache. The owning window retires its textures after
/// painting a replacement frame, using the same rules as local previews.
#[derive(Default)]
pub(in crate::ui) struct InlineSvgCache {
    entries: Vec<InlineSvgSlot>,
    in_flight: Vec<InlineSvgKey>,
    generations: HashMap<String, u64>,
    global_generation: u64,
    total_bytes: usize,
    image_revision: u64,
    clock: Cell<u64>,
    frame_scheduled: Cell<usize>,
}

impl InlineSvgCache {
    fn next_tick(&self) -> u64 {
        let next = self.clock.get().wrapping_add(1);
        self.clock.set(next);
        next
    }

    fn find_entry_index(
        &self,
        owner: &str,
        svg: &str,
        svg_hash: u64,
        width: u32,
        height: u32,
    ) -> Option<usize> {
        self.entries.iter().position(|slot| {
            slot.key.svg_hash == svg_hash
                && slot.key.width == width
                && slot.key.height == height
                && slot.key.svg.len() == svg.len()
                && slot.key.owner == owner
                && slot.key.svg == svg
        })
    }

    fn find_in_flight_index(
        &self,
        owner: &str,
        svg: &str,
        svg_hash: u64,
        width: u32,
        height: u32,
    ) -> Option<usize> {
        self.in_flight.iter().position(|k| {
            k.svg_hash == svg_hash
                && k.width == width
                && k.height == height
                && k.svg.len() == svg.len()
                && k.owner == owner
                && k.svg == svg
        })
    }

    fn remove_entry_at(&mut self, index: usize) {
        let old = self.entries.swap_remove(index);
        if let InlineSvgEntry::Ready { bytes, .. } = old.entry {
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
            self.image_revision = self.image_revision.wrapping_add(1);
        }
    }

    pub(super) fn image_revision(&self) -> u64 {
        self.image_revision
    }

    pub(super) fn images(&self) -> impl Iterator<Item = &Arc<RenderImage>> {
        self.entries.iter().filter_map(|slot| match &slot.entry {
            InlineSvgEntry::Ready { image, .. } => Some(image),
            InlineSvgEntry::Failed => None,
        })
    }

    pub(super) fn reset_frame_budget(&self) {
        self.frame_scheduled.set(0);
    }

    pub(super) fn try_reserve_frame_slot(&self, owner: &str) -> bool {
        let scheduled = self.frame_scheduled.get();
        if scheduled >= MAX_INLINE_SVG_FRAME_SCHEDULE {
            return false;
        }
        if self.in_flight.len() >= MAX_INLINE_SVG_IN_FLIGHT_GLOBAL {
            return false;
        }
        let owner_in_flight = self.in_flight.iter().filter(|k| k.owner == owner).count();
        if owner_in_flight >= MAX_INLINE_SVG_IN_FLIGHT_PER_PLUGIN {
            return false;
        }
        self.frame_scheduled.set(scheduled + 1);
        true
    }

    pub(super) fn lookup(
        &self,
        owner: &str,
        svg: &str,
        width: u32,
        height: u32,
    ) -> Option<InlineSvgLookup> {
        if self.entries.is_empty() && self.in_flight.is_empty() {
            return None;
        }
        let svg_hash = hash_svg_bytes(svg);
        if let Some(idx) = self.find_entry_index(owner, svg, svg_hash, width, height) {
            let slot = &self.entries[idx];
            slot.last_used.set(self.next_tick());
            return Some(match &slot.entry {
                InlineSvgEntry::Ready { image, .. } => InlineSvgLookup::Ready(image.clone()),
                InlineSvgEntry::Failed => InlineSvgLookup::Failed,
            });
        }
        if self
            .find_in_flight_index(owner, svg, svg_hash, width, height)
            .is_some()
        {
            return Some(InlineSvgLookup::InFlight);
        }
        None
    }

    pub(super) fn begin_raster(
        &mut self,
        owner: &str,
        svg: &str,
        width: u32,
        height: u32,
    ) -> Option<(InlineSvgKey, (u64, u64))> {
        let svg_hash = hash_svg_bytes(svg);
        if self
            .find_entry_index(owner, svg, svg_hash, width, height)
            .is_some()
            || self
                .find_in_flight_index(owner, svg, svg_hash, width, height)
                .is_some()
        {
            return None;
        }
        if self.in_flight.len() >= MAX_INLINE_SVG_IN_FLIGHT_GLOBAL {
            return None;
        }
        let owner_in_flight = self.in_flight.iter().filter(|k| k.owner == owner).count();
        if owner_in_flight >= MAX_INLINE_SVG_IN_FLIGHT_PER_PLUGIN {
            return None;
        }
        let key = InlineSvgKey {
            owner: owner.to_owned(),
            svg: svg.to_owned(),
            svg_hash,
            width,
            height,
        };
        self.in_flight.push(key.clone());
        let owner_gen = self.generations.get(owner).copied().unwrap_or(0);
        Some((key, (self.global_generation, owner_gen)))
    }

    pub(super) fn finish_raster(
        &mut self,
        key: InlineSvgKey,
        expected_gen: (u64, u64),
        decoded: Option<(Arc<RenderImage>, usize)>,
        owner_active: bool,
    ) -> bool {
        // An old completion must not unregister a new request for the same SVG.
        let owner_gen = self.generations.get(&key.owner).copied().unwrap_or(0);
        if expected_gen != (self.global_generation, owner_gen) {
            return false;
        }
        let Some(pos) = self.in_flight.iter().position(|k| k == &key) else {
            return false;
        };
        self.in_flight.swap_remove(pos);
        if !owner_active {
            return false;
        }
        let entry = match decoded {
            Some((image, bytes)) => {
                self.image_revision = self.image_revision.wrapping_add(1);
                self.total_bytes = self.total_bytes.saturating_add(bytes);
                InlineSvgEntry::Ready { image, bytes }
            }
            None => InlineSvgEntry::Failed,
        };
        let owner = key.owner.clone();
        let tick = self.next_tick();
        self.entries.push(InlineSvgSlot {
            key,
            entry,
            last_used: Cell::new(tick),
        });
        while self.entries.iter().filter(|s| s.key.owner == owner).count()
            > MAX_INLINE_SVG_PER_PLUGIN
        {
            let Some((idx, _)) = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, s)| s.key.owner == owner)
                .min_by_key(|(_, s)| s.last_used.get())
            else {
                break;
            };
            self.remove_entry_at(idx);
        }
        while self.entries.len() > MAX_INLINE_SVG_GLOBAL
            || (self.total_bytes > MAX_INLINE_SVG_TOTAL_BYTES && self.entries.len() > 1)
        {
            let Some((idx, _)) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.last_used.get())
            else {
                break;
            };
            self.remove_entry_at(idx);
        }
        true
    }

    pub(super) fn evict_owner(&mut self, owner: &str) {
        let next_gen = self
            .generations
            .get(owner)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1);
        if self.generations.len() >= 256 && !self.generations.contains_key(owner) {
            self.generations.clear();
            self.in_flight.clear();
            self.global_generation = self.global_generation.wrapping_add(1);
        }
        self.generations.insert(owner.to_owned(), next_gen);
        self.in_flight.retain(|k| k.owner != owner);
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].key.owner == owner {
                self.remove_entry_at(i);
            } else {
                i += 1;
            }
        }
    }

    pub(super) fn retain_owners<F: FnMut(&str) -> bool>(&mut self, mut keep: F) {
        let mut stale_owners: Vec<String> = Vec::new();
        for slot in &self.entries {
            if !keep(&slot.key.owner) && !stale_owners.contains(&slot.key.owner) {
                stale_owners.push(slot.key.owner.clone());
            }
        }
        for key in &self.in_flight {
            if !keep(&key.owner) && !stale_owners.contains(&key.owner) {
                stale_owners.push(key.owner.clone());
            }
        }
        for owner in stale_owners {
            self.evict_owner(&owner);
        }
    }

    pub(super) fn clear_all(&mut self) {
        self.global_generation = self.global_generation.wrapping_add(1);
        self.generations.clear();
        self.in_flight.clear();
        self.total_bytes = 0;
        self.entries.clear();
        self.image_revision = self.image_revision.wrapping_add(1);
    }
}

fn validate_inline_svg_image(img: Arc<RenderImage>) -> Option<(Arc<RenderImage>, usize)> {
    if img.frame_count() == 0 {
        return None;
    }
    let sz = img.size(0);
    let w = u32::try_from(sz.width.0).ok()?;
    let h = u32::try_from(sz.height.0).ok()?;
    if w == 0 || h == 0 || w > MAX_INLINE_SVG_RASTER_DIM || h > MAX_INLINE_SVG_RASTER_DIM {
        return None;
    }
    let bytes = img.as_bytes(0)?;
    let expected_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if bytes.len() != expected_len {
        return None;
    }
    Some((img, expected_len))
}

fn rasterize_inline_svg(
    svg_renderer: &SvgRenderer,
    normalized_svg: &str,
    raster_w: u32,
    raster_h: u32,
) -> Option<(Arc<RenderImage>, usize)> {
    if raster_w == 0
        || raster_h == 0
        || raster_w > MAX_INLINE_SVG_RASTER_DIM
        || raster_h > MAX_INLINE_SVG_RASTER_DIM
    {
        return None;
    }
    let w = i32::try_from(raster_w).ok()?;
    let h = i32::try_from(raster_h).ok()?;
    let parsed = svg_renderer.parse_svg(normalized_svg.as_bytes()).ok()?;
    // Rasterize via `SvgSize::ExactSize` instead of `Image::to_image_data` (which
    // applies `SMOOTH_SVG_SCALE_FACTOR` = 2x on top of our HiDPI-scaled target box).
    // GPUI 0.3.0 `SvgRenderer::render_parsed` converts premultiplied RGBA to straight
    // BGRA internally, so no host-side channel swap is performed here.
    let img = svg_renderer
        .render_parsed(
            &parsed,
            SvgSize::ExactSize(gpui::size(DevicePixels(w), DevicePixels(h))),
        )
        .ok()?;
    validate_inline_svg_image(img)
}

/// Scale-aware maximum label width for a plugin status badge (`110px` compact / `136px` regular)
/// so wide plugin badges never crowd host transport controls or clip `More`/`Fullscreen`.
fn status_badge_label_max_w(compact: bool, ui_scale: f32) -> f32 {
    let scale = if ui_scale.is_finite() && ui_scale > 0. {
        ui_scale
    } else {
        iris_core::settings::UiSize::Standard.layout_scale()
    };
    let base = if compact { 110. } else { 136. };
    (base * scale).round()
}

/// Width-responsive visible status badge budget (`2..=6`) for a 1.0×-normalized dock width.
pub(in crate::ui) fn visible_status_badge_limit(norm_width: f32) -> usize {
    let w = if norm_width.is_finite() {
        norm_width.max(0.)
    } else {
        0.
    };
    if w >= 1280. {
        6
    } else if w >= 1120. {
        5
    } else if w >= 960. {
        4
    } else if w >= 820. {
        3
    } else {
        MAX_VISIBLE_STATUS_BADGES
    }
}

/// Width-responsive visible toolbar button budget (`2` / `4` / `8` / `12`) for a 1.0×-normalized dock width.
pub(in crate::ui) fn visible_toolbar_limit(norm_width: f32) -> usize {
    let w = if norm_width.is_finite() {
        norm_width.max(0.)
    } else {
        0.
    };
    // A 900-wide dock already carries transport, status, quality, audio, speed, volume,
    // favorite and More/Fullscreen; four plugin buttons plus `+N` there still pushed
    // More/Fullscreen off-screen, and eight at 1120 left no slack.
    if w >= 1760. {
        12
    } else if w >= 1440. {
        8
    } else if w >= 1120. {
        4
    } else {
        2
    }
}

pub(in crate::ui) fn plugin_icon_svg(path: SharedString, size: gpui::Pixels, color: Rgba) -> Svg {
    svg().path(path).size(size).flex_none().text_color(color)
}

pub(in crate::ui) fn custom_plugin_icon(
    name: &str,
    size: gpui::Pixels,
    color: Rgba,
) -> Option<Svg> {
    crate::assets::custom_icon_path(name).map(|path| plugin_icon_svg(path, size, color))
}

fn resolve_modal_dimensions(
    vp_w: f32,
    vp_h: f32,
    scrim_top: f32,
    req_w: Option<f32>,
    req_h: Option<f32>,
) -> (f32, f32) {
    let target_w = req_w
        .filter(|w| w.is_finite())
        .map_or(460., |w| w.clamp(320., 920.));
    let target_h = req_h
        .filter(|h| h.is_finite())
        .map_or(540., |h| h.clamp(240., 820.));
    let avail_w = if vp_w.is_finite() {
        (vp_w - 24.).max(0.)
    } else {
        460.
    };
    let avail_h = if vp_h.is_finite() && scrim_top.is_finite() {
        (vp_h - scrim_top - 24.).max(0.)
    } else {
        540.
    };
    (avail_w.min(target_w), avail_h.min(target_h))
}

impl WindowShell {
    fn plugin_has_widget_surface(&self, owner: &str) -> bool {
        self.plugins().is_ready(owner)
            && (self
                .plugins()
                .active_modal()
                .is_some_and(|(pid, _)| pid == owner)
                || self
                    .plugins()
                    .sidebar_panels()
                    .iter()
                    .any(|(pid, _)| *pid == owner))
    }

    pub(super) fn schedule_inline_svg_raster(
        &mut self,
        req: InlineSvgRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.plugin_has_widget_surface(&req.owner) {
            return;
        }
        let started = self
            .plugin_ui
            .inline_svgs
            .begin_raster(&req.owner, &req.svg, req.width, req.height);
        let Some((key, expected_gen)) = started else {
            return;
        };
        let svg_renderer = cx.svg_renderer();
        let normalized_svg = req.normalized_svg;
        let (raster_w, raster_h) = (req.raster_w, req.raster_h);
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    rasterize_inline_svg(&svg_renderer, &normalized_svg, raster_w, raster_h)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_inline_svg_raster(key, expected_gen, decoded, cx);
            });
        })
        .detach();
    }

    fn finish_inline_svg_raster(
        &mut self,
        key: InlineSvgKey,
        expected_gen: (u64, u64),
        decoded: Option<(Arc<RenderImage>, usize)>,
        cx: &mut Context<Self>,
    ) {
        let owner_active = self.plugin_has_widget_surface(&key.owner);
        let stored =
            self.plugin_ui
                .inline_svgs
                .finish_raster(key, expected_gen, decoded, owner_active);
        if stored {
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn prune_inline_svgs(&mut self) {
        let active_owners: Vec<String> = {
            let mut owners: Vec<String> = self
                .plugins()
                .sidebar_panels()
                .into_iter()
                .filter(|(pid, _)| self.plugins().is_ready(pid))
                .map(|(pid, _)| pid.to_owned())
                .collect();
            if let Some((pid, _)) = self.plugins().active_modal()
                && self.plugins().is_ready(pid)
                && !owners.iter().any(|existing| existing == pid)
            {
                owners.push(pid.to_owned());
            }
            owners
        };
        self.plugin_ui
            .inline_svgs
            .retain_owners(|owner| active_owners.iter().any(|active| active == owner));
    }
}

pub(in crate::ui) fn render_plugin_status_slot(
    model: &Entity<WindowShell>,
    compact: bool,
    limit: usize,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let badges: Vec<(String, StatusBadge)> = m
        .visible_status_badges()
        .into_iter()
        .map(|(pid, b)| (pid.to_string(), b.clone()))
        .collect();
    if badges.is_empty() {
        m.plugin_ui.status_overflow_anchor.set(None);
        return None;
    }
    let t = ThemeTokens::of(cx);
    let mono_font = ThemeFonts::of(cx).mono;
    let total = badges.len();
    let label_max_w = status_badge_label_max_w(compact, t.ui_scale);
    let overflow_count = total.saturating_sub(limit);
    if overflow_count == 0 {
        m.plugin_ui.status_overflow_anchor.set(None);
    }
    let overflow_tip = (overflow_count > 0).then(|| {
        let preview = badges
            .iter()
            .skip(limit)
            .map(|(pid, b)| format!("{} ({pid})", b.text))
            .collect::<Vec<_>>()
            .join(" · ");
        format!(
            "{} · {preview}",
            loc.pick("更多插件状态", "More Plugin Statuses")
        )
    });
    let pop_open = m.overlays.popover == Some(PopoverKind::PluginOverflow);
    let anchor_slot = m.plugin_ui.status_overflow_anchor.clone();
    let visible = badges.into_iter().take(limit);
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .children(visible.map(|(pid, badge)| {
                let action = badge.action_id.clone();
                let label = badge.text.clone();
                let custom_col = badge
                    .color
                    .as_ref()
                    .map(|c| resolve_overlay_color(c, 1.0, t));
                let dot_col = custom_col.or_else(|| badge.accent.then_some(t.accent));
                // The dot already marks `accent`; an orange frame too made every badge shout.
                let border_col = custom_col.unwrap_or(t.line_strong);
                let text_col =
                    custom_col.unwrap_or(if badge.accent { t.text } else { t.text_muted });
                let tip_str = badge.tooltip.clone().unwrap_or_else(|| {
                    format!(
                        "{} · {label} ({pid})",
                        loc.pick("插件状态", "Plugin Status")
                    )
                });
                let status_id = SharedString::from(format!("plugin-st:{pid}:{}", badge.id));
                let button = div().id(status_id);
                #[cfg(any(debug_assertions, feature = "devtools"))]
                let button = button.when_some(action.as_deref(), |button, id| {
                    button.relative().child(super::chrome::plugin_button_probe(
                        &m.chrome.probes.status_buttons,
                        &pid,
                        &badge.id,
                        id,
                    ))
                });
                button
                    .flex_none()
                    .h(t.control_h_sm)
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .rounded(t.radius_sm)
                    .bg(t.panel)
                    .border_1()
                    .border_color(border_col)
                    .font_family(mono_font.clone())
                    .text_size(t.text_xs)
                    .text_color(text_col)
                    .when(action.is_some(), |d| {
                        d.cursor_pointer().hover(|s| s.bg(t.hover))
                    })
                    .tooltip(tip(tip_str, None))
                    .when_some(action, |d, act| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(model_listener(model, move |this, _, w, cx| {
                                this.invoke_plugin_action(&pid, &act, w, cx);
                            }))
                    })
                    .when_some(dot_col, |d, col| {
                        d.child(div().flex_none().size(px(5.)).rounded_full().bg(col))
                    })
                    .child(ellipsis_text(label).max_w(px(label_max_w)))
            }))
            .when_some(overflow_tip, |d, tip_str| {
                let btn = div()
                    // Keep one identity while the popover toggles. Changing the
                    // id with `pop_open` leaves GPUI's pending press attached to
                    // a different element on the next frame.
                    .id("plugin-st-overflow")
                    .h(t.control_h_sm)
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .rounded(t.radius_sm)
                    .cursor_pointer()
                    .bg(if pop_open { t.selected } else { t.panel })
                    .border_1()
                    .border_color(if pop_open { t.accent } else { t.line_strong })
                    .font_family(mono_font.clone())
                    .text_size(t.text_xs)
                    .text_color(if pop_open { t.accent } else { t.text_dim })
                    .hover(|s| s.bg(t.hover).text_color(t.text))
                    .whitespace_nowrap()
                    .tooltip(tip(tip_str, None))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(model_listener(model, |this, _, w, cx| {
                        if this.overlays.popover == Some(PopoverKind::PluginOverflow)
                            && !this.plugin_ui.overflow_from_status
                        {
                            this.plugin_ui.overflow_from_status = true;
                            this.notify_ui(cx);
                        } else {
                            this.plugin_ui.overflow_from_status = true;
                            this.toggle_popover(PopoverKind::PluginOverflow, w, cx);
                        }
                    }))
                    .child(format!("+{overflow_count}"));
                d.child(
                    div().relative().flex_none().child(btn).child(
                        canvas(move |b, _, _| anchor_slot.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .inset_0()
                            .size_full(),
                    ),
                )
            }),
    )
}

/// Renders `plugin_id`'s sidebar panel as a 浏览 page body (the breadcrumb above names it).
pub(in crate::ui) fn render_plugin_sidebar(
    model: &Entity<WindowShell>,
    plugin_id: &str,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    m.plugin_ui.inline_svgs.reset_frame_budget();
    let loc = m.ui_locale();
    let panels: Vec<(String, SidebarPanel)> = m
        .visible_sidebar_panels()
        .into_iter()
        .filter(|(pid, _)| *pid == plugin_id)
        .map(|(pid, p)| (pid.to_string(), p.clone()))
        .collect();
    let empty = panels.is_empty();
    let t = ThemeTokens::of(cx);

    let mut panel_els: Vec<AnyElement> = Vec::with_capacity(panels.len());
    let mut missing_thumbs: Vec<(String, RemoteResource)> = Vec::new();
    for (pid, panel_data) in panels {
        let mut section_els: Vec<AnyElement> = Vec::with_capacity(panel_data.sections.len());
        for (si, section) in panel_data.sections.into_iter().enumerate() {
            let section_key = format!("{}:{pid}:{si}:{}", pid.len(), section.heading);
            let default_collapsed = section.collapsed;
            let is_collapsed = section.collapsible
                && m.is_plugin_section_collapsed(&section_key, default_collapsed);
            let mut widget_els: Vec<AnyElement> = Vec::new();
            if !is_collapsed {
                widget_els.reserve(section.widgets.len());
                for (wi, widget) in section.widgets.into_iter().enumerate() {
                    widget_els.push(render_plugin_widget(
                        model,
                        &pid,
                        wi,
                        widget,
                        WidgetSurface::Sidebar {
                            section_ix: si,
                            window,
                        },
                        &mut missing_thumbs,
                        t,
                        cx,
                    ));
                }
            }
            let heading_el = if section.collapsible {
                let title = if section.heading.trim().is_empty() {
                    loc.pick("分区", "Section").to_string()
                } else {
                    section.heading
                };
                let toggle_id =
                    SharedString::from(format!("plugin-section-toggle:{}:{pid}:{si}", pid.len()));
                let key_owned = section_key;
                Some(
                    div()
                        .id(toggle_id)
                        .w_full()
                        .px(px(4.))
                        .py(px(2.))
                        .rounded(t.radius_sm)
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .cursor_pointer()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .hover(|s| s.bg(t.hover).text_color(t.text))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            this.toggle_plugin_section_collapsed(
                                key_owned.clone(),
                                default_collapsed,
                                cx,
                            );
                        }))
                        .child(if is_collapsed { "▸" } else { "▾" })
                        .child(ellipsis_text(title).flex_1())
                        .into_any_element(),
                )
            } else if !section.heading.is_empty() {
                Some(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(section.heading)
                        .into_any_element(),
                )
            } else {
                None
            };
            section_els.push(
                div()
                    .id(SharedString::from(format!(
                        "plugin-section:{}:{pid}:{si}",
                        pid.len()
                    )))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .children(heading_el)
                    .children(widget_els)
                    .into_any_element(),
            );
        }
        panel_els.push(
            div()
                .id(SharedString::from(format!(
                    "plugin-panel:{}:{pid}",
                    pid.len()
                )))
                .w_full()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(8.))
                .children(section_els)
                .into_any_element(),
        );
    }

    if !missing_thumbs.is_empty() {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.request_widget_thumbnails(missing_thumbs, cx);
            });
        });
    }

    div()
        .id("plugin-sidebar-scroll")
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .flex_none()
                .p(px(10.))
                .flex()
                .flex_col()
                .gap(px(14.))
                .when(empty, |d| {
                    d.child(
                        div()
                            .px(px(4.))
                            .py(px(8.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(div().text_size(t.text_md).text_color(t.text_dim).child(
                                loc.pick(
                                    "该插件当前没有面板内容",
                                    "This plugin has no panel content right now",
                                ),
                            ))
                            .child(div().text_size(t.text_sm).text_color(t.text_faint).child(
                                loc.pick(
                                    "在 设置 → 插件 中启用或添加外部插件",
                                    "Enable or add plugins in Settings → Plugins",
                                ),
                            )),
                    )
                })
                .children(panel_els),
        )
}

pub(in crate::ui) fn connected_green(t: ThemeTokens) -> Rgba {
    if t.is_dark() {
        gpui::rgba(0x34D399FF)
    } else {
        gpui::rgba(0x16803CFF)
    }
}

// A rendered click can arrive after a plugin refreshed or replaced its form.
fn matches_submission(
    active: Option<(&str, &PluginModal)>,
    pid: &str,
    modal_id: &str,
    action: Option<&str>,
) -> bool {
    active.is_some_and(|(owner, modal)| {
        owner == pid
            && modal.id == modal_id
            && action.is_none_or(|id| {
                !modal.hide_footer && modal.secondary_actions.iter().any(|a| a.id == id)
            })
    })
}

fn submit_callback(
    pid: &str,
    modal_id: &str,
    action: Option<String>,
) -> ModalCallback<WindowShell> {
    let pid = pid.to_owned();
    let modal_id = modal_id.to_owned();
    Rc::new(move |this, w, cx| {
        if matches_submission(
            this.plugins().active_modal(),
            &pid,
            &modal_id,
            action.as_deref(),
        ) {
            this.submit_active_plugin_modal(action.clone(), w, cx);
        }
    })
}

fn secondary_buttons(
    model: &Entity<WindowShell>,
    pid: &str,
    modal: &PluginModal,
    size: ButtonSize,
    busy_tip: Option<&str>,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    if modal.hide_footer {
        return Vec::new();
    }
    modal
        .secondary_actions
        .iter()
        .map(|action| {
            let id = SharedString::from(format!("modal-action:{pid}:{}:{}", modal.id, action.id));
            let submit = submit_callback(pid, &modal.id, Some(action.id.clone()));
            Button::text(id, action.label.clone(), ButtonVariant::Secondary, size, t)
                .when_some(busy_tip, |button, tip| {
                    button.busy_with_tip(true, tip.to_owned())
                })
                .on_click(model_listener(model, move |this, _, w, cx| {
                    submit(this, w, cx)
                }))
        })
        .collect()
}

/// Keep each top-level widget a direct scroll child in both presentations.
/// `modal_input_targets` uses this ordering, including the optional subtitle.
fn modal_body_children(
    subtitle: Option<String>,
    mut widgets: Vec<AnyElement>,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    if let Some(subtitle) = subtitle.filter(|s| !s.trim().is_empty()) {
        widgets.insert(
            0,
            div()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(subtitle)
                .into_any_element(),
        );
    }
    widgets
}

/// Inline sidebar form page (`首页 / 添加位置 / <Provider>` or `首页 / <server> / 编辑`)
/// backed by the active plugin's declarative [`iris_api::PluginModal`].
pub(in crate::ui) fn render_inline_plugin_form(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    m.plugin_ui.inline_svgs.reset_frame_budget();
    let t = ThemeTokens::of(cx);
    let loc = m.ui_locale();
    let exclusive = m.app.exclusive_sidebar_plugin().is_some();
    let hide_dividers = m.hide_shell_dividers();
    let inline = m.catalog_ui.inline_form.clone();

    let mut crumbs = hstack(4.).flex_1().min_w(px(0.)).when(!exclusive, |d| {
        d.child(super::sidebar::home_crumb(model, loc, t))
    });
    if let Some(form) = &inline {
        if let Some((_, source_name)) = &form.editing_source {
            let name = source_name.clone();
            crumbs = crumbs
                .child(
                    div()
                        .id("sb-inline-form-crumb-src")
                        .min_w(px(0.))
                        .px(px(3.))
                        .rounded(t.radius_sm)
                        .cursor_pointer()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .hover(|s| s.bg(t.hover).text_color(t.text))
                        .child(ellipsis_text(name))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.cancel_active_plugin_modal(Some(w), cx);
                        })),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child("/"),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(loc.pick("编辑", "Edit")),
                );
        } else {
            crumbs = crumbs
                .child(
                    div()
                        .flex_none()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(loc.pick("添加位置", "Add Location")),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child("/"),
                )
                .child(
                    ellipsis_text(form.add_label.clone())
                        .text_size(t.text_sm)
                        .text_color(t.text),
                );
        }
    }

    let header = div()
        .w_full()
        .flex_none()
        .px(px(10.))
        .py(px(6.))
        .flex()
        .items_center()
        .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
        .child(crumbs);

    let active_modal = m.plugins().active_modal().and_then(|(pid, md)| {
        inline
            .as_ref()
            .filter(|f| f.plugin_id == pid)
            .map(|_| (pid.to_owned(), md.clone()))
    });

    let body: AnyElement = if let Some((pid, modal)) = active_modal {
        let widgets = m.text_inputs.filter_visible_modal_widgets(&pid, &modal);
        let is_submitting = m.plugins().modal().is_submitting(&pid, &modal.id);
        let modal_error = m
            .plugins()
            .modal()
            .error()
            .map(|err| SharedString::from(err.to_owned()));
        let submit_label = if is_submitting {
            loc.pick("连接中…", "Connecting…").into()
        } else {
            modal
                .submit_label
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| loc.pick("保存并连接", "Save & Connect").into())
        };
        let cancel_label = modal
            .cancel_label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| loc.pick("取消", "Cancel").into());
        let submit_cb = submit_callback(&pid, &modal.id, None);
        let sb_w = m.effective_sidebar_width_for(
            f32::from(window.viewport_size().width),
            m.sidebar_floats(),
        );
        let mut missing_thumbs: Vec<(String, RemoteResource)> = Vec::new();
        let mut widget_nodes: Vec<AnyElement> = Vec::with_capacity(widgets.len());
        for (wi, widget) in widgets.into_iter().enumerate() {
            widget_nodes.push(render_plugin_widget(
                model,
                &pid,
                wi,
                widget,
                WidgetSurface::Modal {
                    modal_id: &modal.id,
                    modal_w: sb_w,
                    inline_sidebar: true,
                    on_submit: submit_cb.clone(),
                    window,
                },
                &mut missing_thumbs,
                t,
                cx,
            ));
        }
        if !missing_thumbs.is_empty() {
            let weak = model.downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.request_widget_thumbnails(missing_thumbs, cx);
                });
            });
        }
        let error_banner = modal_error.as_ref().map(|err| {
            hstack(6.)
                .w_full()
                .items_start()
                .p(px(8.))
                .rounded(t.radius_md)
                .bg(t.card_bg)
                .border_1()
                .border_color(t.danger)
                .child(
                    div()
                        .flex_none()
                        .mt(px(4.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(t.danger),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(t.text_xs)
                        .text_color(t.danger)
                        .child(err.clone()),
                )
        });
        let status_line = m.plugins().modal().status(&modal).map(|st| {
            let color = st
                .color
                .as_ref()
                .map(|c| resolve_overlay_color(c, 1.0, t))
                .unwrap_or(t.text_dim);
            div()
                .text_size(t.text_xs)
                .text_color(color)
                .child(st.text.clone())
        });
        let secondary_buttons = secondary_buttons(
            model,
            &pid,
            &modal,
            ButtonSize::Sm,
            is_submitting.then_some(submit_label.as_str()),
            t,
        );
        let footer = (!modal.hide_footer).then(|| {
            vstack(6.)
                .w_full()
                .pt(px(4.))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            Button::text(
                                "inline-form-submit",
                                submit_label,
                                ButtonVariant::Primary,
                                ButtonSize::Sm,
                                t,
                            )
                            .busy_with_tip(is_submitting, loc.pick("连接中…", "Connecting…"))
                            .on_click(model_listener(
                                model,
                                move |this, _, w, cx| {
                                    submit_cb(this, w, cx);
                                },
                            )),
                        )
                        .children(secondary_buttons)
                        .child(
                            Button::text(
                                "inline-form-cancel",
                                cancel_label,
                                ButtonVariant::Secondary,
                                ButtonSize::Sm,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                |this, _, w, cx| {
                                    this.cancel_active_plugin_modal(Some(w), cx);
                                },
                            )),
                        ),
                )
                .children(status_line)
        });

        let modal_key = format!("{}:{pid}:{}", pid.len(), modal.id);
        let children = modal_body_children(modal.subtitle, widget_nodes, t);
        div()
            .id("sidebar-inline-form-scroll")
            .w_full()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&m.text_inputs.modal_scroll_for(&modal_key))
            .flex()
            .flex_col()
            .px(px(10.))
            .pt(px(10.))
            .gap(px(8.))
            .children(
                children
                    .into_iter()
                    .map(|child| div().w_full().flex_none().flex().flex_col().child(child)),
            )
            .children(error_banner.map(|error| error.flex_none()))
            .children(footer.map(|footer| footer.flex_none()))
            .child(div().flex_none().h(px(2.)))
            .into_any_element()
    } else {
        vstack(10.)
            .w_full()
            .flex_1()
            .p(px(12.))
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(loc.pick("正在加载表单…", "Loading form…")),
            )
            .child(
                div().child(
                    Button::text(
                        "inline-form-loading-cancel",
                        loc.pick("取消", "Cancel"),
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.cancel_active_plugin_modal(Some(w), cx);
                    })),
                ),
            )
            .into_any_element()
    };

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(header)
        .child(body)
}

pub(in crate::ui) fn render_plugin_modal(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    m.plugin_ui.inline_svgs.reset_frame_budget();
    if m.has_host_consent() || m.is_active_plugin_modal_inline() {
        return None;
    }
    let loc = m.ui_locale();
    let (pid, modal) = m
        .plugins()
        .active_modal()
        .map(|(p, md)| (p.to_string(), md.clone()))?;

    let t = ThemeTokens::of(cx);
    let vp = window.viewport_size();
    let scrim_top = f32::from(m.modal_scrim_top(t));
    let (modal_w, max_h) = resolve_modal_dimensions(
        f32::from(vp.width),
        f32::from(vp.height),
        scrim_top,
        modal.width,
        modal.max_height,
    );
    let modal_key = format!("{}:{pid}:{}", pid.len(), modal.id);
    let scroll_handle = m.text_inputs.modal_scroll_for(&modal_key);

    let is_submitting = m.plugins().modal().is_submitting(&pid, &modal.id);
    let modal_error = m
        .plugins()
        .modal()
        .error()
        .map(|err| SharedString::from(err.to_owned()));

    let submit_label = if is_submitting {
        loc.pick("处理中…", "Working…").into()
    } else {
        modal
            .submit_label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| loc.pick("确认", "Confirm").into())
    };
    let cancel_label = modal
        .cancel_label
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| loc.pick("取消", "Cancel").into());

    let submit_cb = submit_callback(&pid, &modal.id, None);
    let cancel_cb: ModalCallback<WindowShell> = Rc::new(|this, w, cx| {
        this.cancel_active_plugin_modal(Some(w), cx);
    });
    let secondary_buttons = secondary_buttons(
        model,
        &pid,
        &modal,
        ButtonSize::Md,
        is_submitting.then_some(submit_label.as_str()),
        t,
    );
    let status_banner = m.plugins().modal().status(&modal).map(|st| {
        let color = st.color.as_ref().map(|c| resolve_overlay_color(c, 1.0, t));
        (SharedString::from(st.text.clone()), color)
    });

    let widgets = m.text_inputs.filter_visible_modal_widgets(&pid, &modal);
    let mut widget_nodes: Vec<AnyElement> = Vec::with_capacity(widgets.len());
    let mut missing_thumbs: Vec<(String, RemoteResource)> = Vec::new();
    for (wi, widget) in widgets.into_iter().enumerate() {
        widget_nodes.push(render_plugin_widget(
            model,
            &pid,
            wi,
            widget,
            WidgetSurface::Modal {
                modal_id: &modal.id,
                modal_w,
                inline_sidebar: false,
                on_submit: submit_cb.clone(),
                window,
            },
            &mut missing_thumbs,
            t,
            cx,
        ));
    }
    if !missing_thumbs.is_empty() {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.request_widget_thumbnails(missing_thumbs, cx);
            });
        });
    }

    let body_children = modal_body_children(modal.subtitle, widget_nodes, t);

    let mut spec = ModalShellSpec::dialog(
        "plugin-modal",
        modal.title,
        modal_w,
        max_h,
        cancel_label,
        submit_label,
        div().into_any_element(),
        cancel_cb,
        submit_cb,
    )
    .with_body_scroll_key(modal_key)
    .with_body_scroll_handle(scroll_handle)
    .with_body_children(body_children, 12.)
    .with_error(modal_error)
    .with_status(status_banner)
    .with_secondary_buttons(secondary_buttons)
    .with_submit_busy(is_submitting);
    if modal.hide_footer {
        spec.footer = None;
    }

    Some(modal_shell(model, spec, t, cx))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{DevicePixels, RenderImage, SvgRenderer};
    use image::{Frame, RgbaImage};

    use super::{
        InlineSvgCache, InlineSvgLookup, MAX_INLINE_SVG_GLOBAL, MAX_INLINE_SVG_PER_PLUGIN,
        MAX_INLINE_SVG_RASTER_DIM, MAX_INLINE_SVG_TOTAL_BYTES, MAX_VISIBLE_STATUS_BADGES,
        rasterize_inline_svg, resolve_modal_dimensions, status_badge_label_max_w,
        validate_inline_svg_image, visible_status_badge_limit, visible_toolbar_limit,
    };

    fn dummy_img(w: u32, h: u32) -> Arc<RenderImage> {
        Arc::new(RenderImage::new([Frame::new(RgbaImage::new(w, h))]))
    }

    #[test]
    fn modal_clicks_follow_declared_action_identity_across_refresh() {
        let mut modal = iris_api::PluginModal {
            id: "login".into(),
            title: "Login".into(),
            secondary_actions: ["test", "help"]
                .map(|id| iris_api::ModalAction {
                    id: id.into(),
                    label: id.into(),
                })
                .into(),
            subtitle: None,
            widgets: Vec::new(),
            submit_label: None,
            cancel_label: None,
            status: None,
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
        };
        let accepts = |owner, modal: &iris_api::PluginModal| {
            super::matches_submission(Some((owner, modal)), "demo", "login", Some("test"))
        };
        assert!(accepts("demo", &modal));
        modal.secondary_actions.reverse();
        assert!(accepts("demo", &modal));
        assert!(!accepts("another", &modal));
        modal.hide_footer = true;
        assert!(!accepts("demo", &modal));
        modal.hide_footer = false;
        modal.secondary_actions.pop();
        assert!(!accepts("demo", &modal));
        assert!(super::matches_submission(
            Some(("demo", &modal)),
            "demo",
            "login",
            None
        ));
        modal.id = "next".into();
        assert!(!super::matches_submission(
            Some(("demo", &modal)),
            "demo",
            "login",
            None
        ));
        assert!(!super::matches_submission(None, "demo", "login", None));
    }

    #[test]
    fn inline_svg_cache_enforces_per_plugin_global_byte_and_owner_eviction() {
        let mut cache = InlineSvgCache::default();
        let mut window = crate::ui::state::PresentedImages::default();
        let video = Default::default();
        let photos = Default::default();
        let mut retire = |cache: &InlineSvgCache| window.take_retired(&video, &photos, cache);
        // Evicted images must leave only this window, once, on its next frame.
        for i in 0..(MAX_INLINE_SVG_PER_PLUGIN + 4) {
            let svg =
                format!("<svg viewBox=\"0 0 16 16\"><rect width=\"{i}\" height=\"1\"/></svg>");
            let (key, epoch) = cache.begin_raster("p.a", &svg, 16, 16).unwrap();
            assert!(matches!(
                cache.lookup("p.a", &svg, 16, 16),
                Some(InlineSvgLookup::InFlight)
            ));
            let stored = cache.finish_raster(key, epoch, Some((dummy_img(1, 1), 64)), true);
            assert!(stored);
            let evicted = retire(&cache);
            if i < MAX_INLINE_SVG_PER_PLUGIN {
                assert!(evicted.is_empty());
            } else {
                assert_eq!(evicted.len(), 1);
            }
        }
        assert_eq!(cache.entries.len(), MAX_INLINE_SVG_PER_PLUGIN);

        // Stale in-flight rasterization after owner eviction is discarded.
        let (stale_key, stale_epoch) = cache
            .begin_raster("p.a", "<svg viewBox=\"0 0 8 8\"/>", 8, 8)
            .unwrap();
        cache.evict_owner("p.a");
        let dropped = retire(&cache);
        assert_eq!(dropped.len(), MAX_INLINE_SVG_PER_PLUGIN);
        assert!(cache.entries.is_empty());
        assert!(!cache.finish_raster(stale_key, stale_epoch, Some((dummy_img(1, 1), 64)), true));
        assert!(retire(&cache).is_empty());
        assert!(cache.entries.is_empty());

        // Byte budget evicts oldest entries across plugins before exceeding MAX_INLINE_SVG_TOTAL_BYTES.
        let big_bytes = 4 * 1024 * 1024;
        let max_fit = MAX_INLINE_SVG_TOTAL_BYTES / big_bytes;
        for i in 0..(max_fit + 2) {
            let owner = format!("p.{i}");
            let (key, epoch) = cache
                .begin_raster(&owner, "<svg viewBox=\"0 0 1024 1024\"/>", 1024, 1024)
                .unwrap();
            let stored = cache.finish_raster(key, epoch, Some((dummy_img(1, 1), big_bytes)), true);
            assert!(stored);
            let evicted = retire(&cache);
            if i >= max_fit {
                assert_eq!(evicted.len(), 1);
            }
        }
        assert!(cache.total_bytes <= MAX_INLINE_SVG_TOTAL_BYTES);
        assert!(cache.entries.len() <= max_fit);

        // Clear drops everything and bumps generation.
        cache.clear_all();
        let cleared = retire(&cache);
        assert_eq!(cleared.len(), max_fit);
        assert_eq!(cache.total_bytes, 0);

        // Global count cap across many owners.
        for i in 0..(MAX_INLINE_SVG_GLOBAL + 5) {
            let owner = format!("g.{}", i / 4);
            let svg = format!("<svg viewBox=\"0 0 16 16\" id=\"{i}\"/>");
            let (key, epoch) = cache.begin_raster(&owner, &svg, 16, 16).unwrap();
            let stored = cache.finish_raster(key, epoch, Some((dummy_img(1, 1), 64)), true);
            assert!(stored);
        }
        assert_eq!(cache.entries.len(), MAX_INLINE_SVG_GLOBAL);
        assert!(retire(&cache).is_empty());
        cache.retain_owners(|owner| owner == "g.0");
        let retained_drop = retire(&cache);
        assert!(!retained_drop.is_empty());
        assert!(cache.entries.iter().all(|s| s.key.owner == "g.0"));
    }

    #[test]
    fn stale_svg_completion_cannot_cancel_a_raster_requested_after_reload() {
        let mut cache = InlineSvgCache::default();
        for global in [false, true] {
            let request = |cache: &mut InlineSvgCache| cache.begin_raster("a", "icon", 8, 8);
            let (old, before) = request(&mut cache).unwrap();
            if global {
                cache.clear_all();
            } else {
                cache.evict_owner("a");
            }
            let (new, after) = request(&mut cache).unwrap();
            assert!(!cache.finish_raster(old, before, None, true));
            assert!(request(&mut cache).is_none());
            let image = dummy_img(1, 1);
            let id = image.id;
            assert!(cache.finish_raster(new, after, Some((image, 4)), true));
            assert_eq!(cache.images().next().unwrap().id, id);
            cache.clear_all();
        }
    }

    #[test]
    fn inline_svg_rasterizer_outputs_exact_size_bgra_and_enforces_dimension_caps() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let red_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2" viewBox="0 0 4 2"><rect width="4" height="2" fill="#FF0000"/></svg>"##;
        let (img, byte_len) =
            rasterize_inline_svg(&renderer, red_svg, 4, 2).expect("valid red svg");
        assert_eq!(byte_len, 4 * 2 * 4);
        assert_eq!(img.size(0), gpui::size(DevicePixels(4), DevicePixels(2)));
        assert_eq!(&img.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);

        let semi_red_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2" viewBox="0 0 2 2"><rect width="2" height="2" fill="#FF0000" fill-opacity="0.5"/></svg>"##;
        let (semi_img, _) = rasterize_inline_svg(&renderer, semi_red_svg, 2, 2)
            .expect("valid semi-transparent svg");
        let px0 = &semi_img.as_bytes(0).unwrap()[..4];
        assert_eq!((px0[0], px0[1]), (0, 0));
        assert!(
            px0[2] >= 250,
            "expected unpremultiplied red in BGRA[2], got {px0:?}"
        );
        assert!(
            (120..=136).contains(&px0[3]),
            "expected ~50% alpha in BGRA[3], got {px0:?}"
        );

        assert!(rasterize_inline_svg(&renderer, red_svg, 0, 2).is_none());
        assert!(rasterize_inline_svg(&renderer, red_svg, 4, 0).is_none());
        assert!(
            rasterize_inline_svg(&renderer, red_svg, MAX_INLINE_SVG_RASTER_DIM + 1, 2).is_none()
        );
        let empty_img = Arc::new(RenderImage::new(Vec::<Frame>::new()));
        assert!(validate_inline_svg_image(empty_img).is_none());
        assert!(validate_inline_svg_image(dummy_img(MAX_INLINE_SVG_RASTER_DIM + 1, 1)).is_none());
    }

    #[test]
    fn responsive_status_and_toolbar_limits_scale_across_width_tiers() {
        assert_eq!(
            visible_status_badge_limit(f32::NAN),
            MAX_VISIBLE_STATUS_BADGES
        );
        assert_eq!(visible_status_badge_limit(600.), 2);
        assert_eq!(visible_status_badge_limit(819.9), 2);
        assert_eq!(visible_status_badge_limit(820.), 3);
        assert_eq!(visible_status_badge_limit(960.), 4);
        assert_eq!(visible_status_badge_limit(1120.), 5);
        assert_eq!(visible_status_badge_limit(1280.), 6);
        assert_eq!(visible_status_badge_limit(1920.), 6);

        assert_eq!(visible_toolbar_limit(f32::NAN), 2);
        assert_eq!(visible_toolbar_limit(-100.), 2);
        assert_eq!(visible_toolbar_limit(893.), 2);
        assert_eq!(visible_toolbar_limit(1119.9), 2);
        assert_eq!(visible_toolbar_limit(1120.), 4);
        assert_eq!(visible_toolbar_limit(1439.9), 4);
        assert_eq!(visible_toolbar_limit(1440.), 8);
        assert_eq!(visible_toolbar_limit(1759.9), 8);
        assert_eq!(visible_toolbar_limit(1760.), 12);
        assert_eq!(status_badge_label_max_w(true, 1.0), 110.);
        assert_eq!(status_badge_label_max_w(false, 1.0), 136.);
        assert_eq!(status_badge_label_max_w(true, 1.35), 149.);
        assert_eq!(status_badge_label_max_w(false, f32::NAN), 147.);
    }

    #[test]
    fn modal_dimensions_clamp_requested_bounds_against_viewport() {
        assert_eq!(
            resolve_modal_dimensions(1280., 800., 36., None, None),
            (460., 540.)
        );
        assert_eq!(
            resolve_modal_dimensions(1280., 900., 36., Some(800.), Some(720.)),
            (800., 720.)
        );
        assert_eq!(
            resolve_modal_dimensions(1280., 900., 36., Some(1200.), Some(1200.)),
            (920., 820.)
        );
        assert_eq!(
            resolve_modal_dimensions(1280., 900., 36., Some(100.), Some(100.)),
            (320., 240.)
        );
        assert_eq!(
            resolve_modal_dimensions(500., 400., 40., Some(800.), Some(700.)),
            (476., 336.)
        );
        assert_eq!(
            resolve_modal_dimensions(1280., 800., 36., Some(f32::NAN), Some(f32::INFINITY)),
            (460., 540.)
        );
    }
}
