//! Bounded, owner-evicted raster cache for inline `Widget::Image { svg }` payloads.
//!
//! Replaces `gpui::img(Arc<Image>)` (which leaks decoded SVGs permanently in GPUI's
//! `App::loading_assets` map and rasterizes unclamped intrinsic SVG sizes) with a
//! bounded `Arc<RenderImage>` cache backed by [`crate::ui::state::BoundedImageCache`].
//! The owning window retires its textures after painting a replacement frame, using
//! the same rules as local previews.

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use gpui::{Context, DevicePixels, RenderImage, SvgRenderer, SvgSize};

use super::super::WindowShell;
use super::super::state::BoundedImageCache;

pub(in crate::ui) const MAX_INLINE_SVG_RASTER_DIM: u32 = 1024;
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
pub(in crate::ui) struct InlineSvgKey {
    pub(super) owner: String,
    pub(super) svg: String,
    pub(super) svg_hash: u64,
    pub(super) width: u32,
    pub(super) height: u32,
}

/// Borrowable lookup view enabling zero-allocation `HashMap` / `BoundedImageCache` probes
/// from `(&str, &str, u64, u32, u32)` during GPUI render frames.
trait InlineSvgKeyLike {
    fn as_parts(&self) -> (&str, &str, u64, u32, u32);
}

impl InlineSvgKeyLike for InlineSvgKey {
    fn as_parts(&self) -> (&str, &str, u64, u32, u32) {
        (
            &self.owner,
            &self.svg,
            self.svg_hash,
            self.width,
            self.height,
        )
    }
}

impl InlineSvgKeyLike for (&str, &str, u64, u32, u32) {
    fn as_parts(&self) -> (&str, &str, u64, u32, u32) {
        *self
    }
}

impl PartialEq for dyn InlineSvgKeyLike + '_ {
    fn eq(&self, other: &Self) -> bool {
        let (o1, s1, h1, w1, ht1) = self.as_parts();
        let (o2, s2, h2, w2, ht2) = other.as_parts();
        h1 == h2 && w1 == w2 && ht1 == ht2 && s1.len() == s2.len() && o1 == o2 && s1 == s2
    }
}

impl Eq for dyn InlineSvgKeyLike + '_ {}

impl Hash for dyn InlineSvgKeyLike + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let (owner, _svg, svg_hash, width, height) = self.as_parts();
        svg_hash.hash(state);
        width.hash(state);
        height.hash(state);
        owner.hash(state);
    }
}

impl Hash for InlineSvgKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self as &dyn InlineSvgKeyLike).hash(state);
    }
}

impl<'a> Borrow<dyn InlineSvgKeyLike + 'a> for InlineSvgKey {
    fn borrow(&self) -> &(dyn InlineSvgKeyLike + 'a) {
        self
    }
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

pub(in crate::ui) enum InlineSvgLookup {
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

/// Bounded, owner-evicted raster cache for inline `Widget::Image { svg }` payloads.
#[derive(Default)]
pub(in crate::ui) struct InlineSvgCache {
    entries: BoundedImageCache<InlineSvgKey, InlineSvgEntry>,
    in_flight: Vec<InlineSvgKey>,
    generations: HashMap<String, u64>,
    global_generation: u64,
    total_bytes: usize,
    frame_scheduled: Cell<usize>,
    frame_budget_armed: Cell<bool>,
    frame_scheduled_keys: RefCell<Vec<(String, u64, u32, u32)>>,
}

impl InlineSvgCache {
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

    fn on_entry_removed(&mut self, old: InlineSvgEntry) {
        if let InlineSvgEntry::Ready { bytes, .. } = old {
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
    }

    pub(in crate::ui) fn image_revision(&self) -> u64 {
        self.entries.image_revision()
    }

    pub(in crate::ui) fn images(&self) -> impl Iterator<Item = &Arc<RenderImage>> {
        self.entries.values().filter_map(|entry| match entry {
            InlineSvgEntry::Ready { image, .. } => Some(image),
            InlineSvgEntry::Failed => None,
        })
    }

    /// Arms the shared per-frame SVG raster budget once per GPUI render frame.
    /// Returns `true` only for the first entrypoint in a frame so callers register
    /// a single `on_next_frame` reset instead of resetting per surface (sidebar + modal).
    pub(in crate::ui) fn arm_frame_budget(&self) -> bool {
        !self.frame_budget_armed.replace(true)
    }

    pub(in crate::ui) fn reset_frame_budget(&self) {
        self.frame_budget_armed.set(false);
        self.frame_scheduled.set(0);
        self.frame_scheduled_keys.borrow_mut().clear();
    }

    pub(in crate::ui) fn is_scheduled_this_frame(
        &self,
        owner: &str,
        svg: &str,
        width: u32,
        height: u32,
    ) -> bool {
        let svg_hash = hash_svg_bytes(svg);
        self.frame_scheduled_keys
            .borrow()
            .iter()
            .any(|(o, h, w, ht)| *h == svg_hash && *w == width && *ht == height && o == owner)
    }

    pub(in crate::ui) fn try_reserve_frame_slot_for(
        &self,
        owner: &str,
        svg: &str,
        width: u32,
        height: u32,
    ) -> bool {
        let svg_hash = hash_svg_bytes(svg);
        if self
            .frame_scheduled_keys
            .borrow()
            .iter()
            .any(|(o, h, w, ht)| *h == svg_hash && *w == width && *ht == height && o == owner)
        {
            return false;
        }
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
        self.frame_scheduled_keys
            .borrow_mut()
            .push((owner.to_owned(), svg_hash, width, height));
        true
    }

    pub(in crate::ui) fn lookup(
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
        let probe: &dyn InlineSvgKeyLike = &(owner, svg, svg_hash, width, height);
        if let Some(entry) = self.entries.touch(probe) {
            return Some(match entry {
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

    pub(in crate::ui) fn begin_raster(
        &mut self,
        owner: &str,
        svg: &str,
        width: u32,
        height: u32,
    ) -> Option<(InlineSvgKey, (u64, u64))> {
        let svg_hash = hash_svg_bytes(svg);
        let probe: &dyn InlineSvgKeyLike = &(owner, svg, svg_hash, width, height);
        if self.entries.contains_key(probe)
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

    pub(in crate::ui) fn finish_raster(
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
                self.total_bytes = self.total_bytes.saturating_add(bytes);
                InlineSvgEntry::Ready { image, bytes }
            }
            None => InlineSvgEntry::Failed,
        };
        let owner = key.owner.clone();
        if let Some(prev) = self.entries.insert_bounded(key, entry, 0) {
            self.on_entry_removed(prev);
        }
        while self.entries.keys().filter(|k| k.owner == owner).count() > MAX_INLINE_SVG_PER_PLUGIN {
            let Some((_, old)) = self
                .entries
                .evict_oldest_matching(|k, _| k.owner == owner, true)
            else {
                break;
            };
            self.on_entry_removed(old);
        }
        while self.entries.len() > MAX_INLINE_SVG_GLOBAL
            || (self.total_bytes > MAX_INLINE_SVG_TOTAL_BYTES && self.entries.len() > 1)
        {
            let Some((_, old)) = self.entries.evict_oldest_matching(|_, _| true, true) else {
                break;
            };
            self.on_entry_removed(old);
        }
        true
    }

    pub(in crate::ui) fn evict_owner(&mut self, owner: &str) {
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
        let keys: Vec<InlineSvgKey> = self
            .entries
            .keys()
            .filter(|k| k.owner == owner)
            .cloned()
            .collect();
        for key in keys {
            if let Some(old) = self.entries.remove(&key, true) {
                self.on_entry_removed(old);
            }
        }
    }

    pub(in crate::ui) fn retain_owners<F: FnMut(&str) -> bool>(&mut self, mut keep: F) {
        let mut stale_owners: Vec<String> = Vec::new();
        for key in self.entries.keys() {
            if !keep(&key.owner) && !stale_owners.contains(&key.owner) {
                stale_owners.push(key.owner.clone());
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

    pub(in crate::ui) fn clear_all(&mut self) {
        self.global_generation = self.global_generation.wrapping_add(1);
        self.generations.clear();
        self.in_flight.clear();
        self.total_bytes = 0;
        self.entries.clear();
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

impl WindowShell {
    fn plugin_has_widget_surface(&self, owner: &str) -> bool {
        self.plugins().window().is_ready(owner)
            && (self
                .plugins()
                .window()
                .active_modal()
                .is_some_and(|(pid, _)| pid == owner)
                || self
                    .plugins()
                    .window()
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
                .window()
                .sidebar_panels()
                .into_iter()
                .filter(|(pid, _)| self.plugins().window().is_ready(pid))
                .map(|(pid, _)| pid.to_owned())
                .collect();
            if let Some((pid, _)) = self.plugins().window().active_modal()
                && self.plugins().window().is_ready(pid)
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{DevicePixels, RenderImage, SvgRenderer};
    use image::{Frame, RgbaImage};

    use super::{
        InlineSvgCache, InlineSvgLookup, MAX_INLINE_SVG_GLOBAL, MAX_INLINE_SVG_PER_PLUGIN,
        MAX_INLINE_SVG_RASTER_DIM, MAX_INLINE_SVG_TOTAL_BYTES, rasterize_inline_svg,
        validate_inline_svg_image,
    };

    fn dummy_img(w: u32, h: u32) -> Arc<RenderImage> {
        Arc::new(RenderImage::new([Frame::new(RgbaImage::new(w, h))]))
    }

    #[test]
    fn inline_svg_cache_enforces_per_plugin_global_byte_and_owner_eviction() {
        let mut cache = InlineSvgCache::default();
        let mut window = crate::ui::state::PresentedImages::default();
        let video = Default::default();
        let photos = Default::default();
        let audio_cover = Default::default();
        let mut retire = |cache: &InlineSvgCache| {
            window.take_retired(
                &video,
                &photos,
                cache,
                &audio_cover,
                &audio_cover,
                [None; 2],
            )
        };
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
        assert!(cache.entries.keys().all(|k| k.owner == "g.0"));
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
    fn inline_svg_frame_budget_is_shared_across_surfaces_and_deduplicates_same_frame() {
        let cache = InlineSvgCache::default();
        assert!(cache.arm_frame_budget());
        // Second surface (e.g., modal rendered alongside sidebar) shares the same frame budget.
        assert!(!cache.arm_frame_budget());

        let svg = "<svg viewBox=\"0 0 16 16\"/>";
        assert!(!cache.is_scheduled_this_frame("p.a", svg, 16, 16));
        assert!(cache.try_reserve_frame_slot_for("p.a", svg, 16, 16));
        assert!(cache.is_scheduled_this_frame("p.a", svg, 16, 16));
        // Duplicate occurrence in the same frame neither reserves another slot nor consumes budget.
        assert!(!cache.try_reserve_frame_slot_for("p.a", svg, 16, 16));
        assert_eq!(cache.frame_scheduled.get(), 1);

        // Next frame resets both armed state and deduplication table.
        cache.reset_frame_budget();
        assert!(cache.arm_frame_budget());
        assert!(!cache.is_scheduled_this_frame("p.a", svg, 16, 16));
        assert!(cache.try_reserve_frame_slot_for("p.a", svg, 16, 16));
    }
}
