//! Windowed cue residency and clock-driven rendering. No per-frame guest calls.
mod clock;
use super::{
    instance::Blob,
    ledger::{Ledger, Reservation, Resource},
    scope::GenerationExt,
    validation,
};
pub(crate) use clock::OverlayClock;
use iris_api::v2::{
    ErrorCode, Generation, Id, WireU64,
    enhance::{CueContent, CueLayout, OverlayWindow, TimedCue},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

const MAX_DURATION: u64 = 30_000;
const REF_VIEWPORT_W: f32 = 960.0;
const REF_VIEWPORT_H: f32 = 540.0;

/// Zero-copy reference-counted UTF-8 string slice shared across active [`PaintCue`] frames.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SharedStr(Arc<str>);

impl SharedStr {
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::ops::Deref for SharedStr {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for SharedStr {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for SharedStr {
    #[inline]
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SharedStr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for SharedStr {
    fn from(s: &str) -> Self {
        Self(Arc::from(s))
    }
}

impl From<String> for SharedStr {
    fn from(s: String) -> Self {
        Self(Arc::from(s))
    }
}

impl From<Arc<str>> for SharedStr {
    fn from(s: Arc<str>) -> Self {
        Self(s)
    }
}

impl PartialEq<str> for SharedStr {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for SharedStr {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for SharedStr {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

struct Cue {
    value: Arc<TimedCue>,
    // Assigned on first display, shared across overlapping window submissions.
    row: Option<usize>,
    bytes: u64,
}
struct Track {
    cues: BTreeMap<(u64, String), Cue>,
    ids: BTreeSet<String>,
    bytes: u64,
    lease: Reservation,
}
pub struct PaintCue {
    pub owner: SharedStr,
    pub track: SharedStr,
    pub cue: Arc<TimedCue>,
    /// Normalized anchor; scroll text starts just outside the right edge.
    pub x: f32,
    pub y: f32,
    pub progress: f32,
}
/// Ownership handle keeping one shaped overlay glyph's `HostBytes` lease alive.
pub struct OverlayGlyphLease {
    _lease: Reservation,
}

/// Keep the frame alive while its cloned text/layout is retained by the UI.
pub struct OverlayFrame {
    pub cues: Vec<PaintCue>,
    pub animate: bool,
    pub next_change: Option<Duration>,
    pub omitted: usize,
    _memory: Reservation,
    ledger: Ledger,
}
impl OverlayFrame {
    /// Reserves bounded host memory for one cached shaped glyph line owned by `owner`.
    pub fn reserve_glyph(&self, owner: &str) -> Result<OverlayGlyphLease, ErrorCode> {
        self.ledger
            .reserve(owner, &[(Resource::HostBytes, 32768)])
            .map(|lease| OverlayGlyphLease { _lease: lease })
    }
}
pub(crate) struct OverlayBank {
    ledger: Ledger,
    media: Id,
    generation: Generation,
    window: OverlayWindow,
    anchor: u64,
    tracks: BTreeMap<(SharedStr, SharedStr), Track>,
}
pub(crate) struct CueSubmission<'a> {
    pub owner: &'a str,
    pub media: Id,
    pub generation: Generation,
    pub name: &'a str,
    pub revision: Id,
    pub blob: &'a Arc<Blob>,
    pub append: bool,
}

impl OverlayBank {
    pub(crate) fn new(ledger: Ledger, media: Id, generation: Generation, position_ms: u64) -> Self {
        Self {
            ledger,
            media,
            generation,
            window: window(Id(1), position_ms),
            anchor: position_ms,
            tracks: BTreeMap::new(),
        }
    }
    pub(crate) fn window(&self) -> &OverlayWindow {
        &self.window
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }
    pub(crate) fn active_owners(&self) -> BTreeSet<String> {
        self.tracks
            .keys()
            .map(|(owner, _)| owner.as_str().to_owned())
            .collect()
    }
    /// A changed media/seek clears old submissions. Clock motion moves the
    /// window every 15 seconds; retained overlapping cues keep their identity.
    pub(crate) fn advance(
        &mut self,
        media: Id,
        generation: Generation,
        position_ms: u64,
    ) -> Result<bool, ErrorCode> {
        if !self.generation.can_stay_or_advance_to(generation) {
            return Err(ErrorCode::StaleHandle);
        }
        let reset = media != self.media
            || generation.media != self.generation.media
            || generation.seek != self.generation.seek;
        if !reset && generation == self.generation && self.anchor.abs_diff(position_ms) < 15_000 {
            return Ok(false);
        }
        let revision = Id(self
            .window
            .revision
            .0
            .checked_add(1)
            .ok_or(ErrorCode::QuotaExceeded)?);
        let next = window(revision, position_ms);
        if reset {
            self.tracks.clear();
        } else {
            for track in self.tracks.values_mut() {
                let before = track.cues.len();
                track.cues.retain(|_, cue| {
                    cue.value.start_ms.0 + cue.value.duration_ms.0 > next.start_ms.0
                        && cue.value.start_ms.0 < next.end_ms.0
                });
                if track.cues.len() != before {
                    track.ids = track
                        .cues
                        .values()
                        .map(|cue| cue.value.id.clone())
                        .collect();
                    track.bytes = track.cues.values().map(|cue| cue.bytes).sum();
                    track
                        .lease
                        .replace(&charges(track.cues.len(), track.bytes))?;
                }
            }
            self.tracks.retain(|_, track| !track.cues.is_empty());
        }
        self.media = media;
        self.generation = generation;
        self.window = next;
        self.anchor = position_ms;
        Ok(true)
    }
    pub(crate) fn submit(&mut self, submission: CueSubmission<'_>) -> Result<(), ErrorCode> {
        let CueSubmission {
            owner,
            media,
            generation,
            name,
            revision,
            blob,
            append,
        } = submission;
        self.check(media, generation, revision)?;
        validation::identifier(name)?;
        if blob.owner != owner {
            return Err(ErrorCode::Denied);
        }
        let scratch_bytes = ((blob.bytes.len() as u64).saturating_mul(16))
            .clamp(64 << 10, (iris_api::v2::CHUNK_LIMIT * 8) as u64);
        let _scratch = self
            .ledger
            .reserve(owner, &[(Resource::HostBytes, scratch_bytes)])?;
        let values: Vec<TimedCue> =
            iris_core::bounded_json::decode(&blob.bytes, iris_api::v2::CHUNK_LIMIT)
                .map_err(super::json_error)?;
        if values.is_empty() {
            if !append {
                self.tracks
                    .remove(&(SharedStr::from(owner), SharedStr::from(name)));
            }
            return Ok(());
        }
        let mut added = BTreeMap::new();
        let mut ids = BTreeSet::new();
        let mut bytes = 0;
        for value in values {
            validate(&value)?;
            let end = value
                .start_ms
                .0
                .checked_add(value.duration_ms.0)
                .ok_or(ErrorCode::RangeInvalid)?;
            if value.start_ms < self.window.start_ms || end > self.window.end_ms.0 {
                return Err(ErrorCode::OutOfWindow);
            }
            if !ids.insert(value.id.clone()) {
                return Err(ErrorCode::InvalidArgument);
            }
            let size = estimate_cue_bytes(&value)?;
            bytes += size;
            added.insert(
                (value.start_ms.0, value.id.clone()),
                Cue {
                    value: Arc::new(value),
                    bytes: size,
                    row: None,
                },
            );
        }
        let key = (SharedStr::from(owner), SharedStr::from(name));
        let old = self.tracks.get(&key);
        if append && old.is_some_and(|old| ids.iter().any(|id| old.ids.contains(id))) {
            return Err(ErrorCode::InvalidArgument);
        }
        let (count, total) = if append {
            (
                added.len() + old.map_or(0, |t| t.cues.len()),
                bytes + old.map_or(0, |t| t.bytes),
            )
        } else {
            (added.len(), bytes)
        };
        if let Some(old) = self.tracks.get_mut(&key) {
            old.lease.replace(&charges(count, total))?;
            if !append {
                for (key, cue) in &mut added {
                    if let Some(previous) = old.cues.get(key)
                        && previous.value.layout == cue.value.layout
                    {
                        cue.row = previous.row;
                    }
                }
                old.cues.clear();
                old.ids.clear();
            }
            old.cues.extend(added);
            old.ids.extend(ids);
            old.bytes = total;
        } else {
            if self.tracks.len() >= 64
                || self.tracks.keys().filter(|(id, _)| id == owner).count() >= 8
            {
                return Err(ErrorCode::QuotaExceeded);
            }
            let lease = self.ledger.reserve(owner, &charges(count, total))?;
            self.tracks.insert(
                key,
                Track {
                    cues: added,
                    ids,
                    bytes: total,
                    lease,
                },
            );
        }
        Ok(())
    }
    fn check(&self, media: Id, generation: Generation, revision: Id) -> Result<(), ErrorCode> {
        if media != self.media || generation != self.generation || revision != self.window.revision
        {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(())
    }
    pub(crate) fn clear(
        &mut self,
        owner: &str,
        media: Id,
        generation: Generation,
        name: &str,
    ) -> Result<(), ErrorCode> {
        self.check(media, generation, self.window.revision)?;
        self.tracks
            .remove(&(SharedStr::from(owner), SharedStr::from(name)));
        Ok(())
    }
    pub(crate) fn revoke(&mut self, owner: &str) {
        self.tracks.retain(|(id, _), _| id.as_str() != owner);
    }
    pub(crate) fn owner_has_opaque_cover(
        &self,
        owner: &str,
        position_ms: u64,
        static_nodes: &[iris_api::OverlayNode],
        check: impl Fn(&[&iris_api::OverlayNode]) -> bool,
    ) -> bool {
        let mut owner_cues: Vec<&Cue> = Vec::new();
        for ((track_owner, _), track) in &self.tracks {
            if track_owner.as_str() != owner {
                continue;
            }
            for cue in track.cues.values() {
                if cue_can_contribute_opaque_cover(&cue.value) {
                    owner_cues.push(cue);
                }
            }
        }
        if owner_cues.is_empty() {
            return false;
        }
        let mut probes = BTreeSet::new();
        probes.insert(position_ms);
        for cue in owner_cues.iter().take(128) {
            let start = cue.value.start_ms.0;
            let dur = cue.value.duration_ms.0;
            probes.insert(start);
            probes.insert(start.saturating_add(dur / 2));
        }
        let mut synth_boxes: Vec<iris_api::OverlayNode> = Vec::new();
        for ts in probes {
            synth_boxes.clear();
            let mut rows = [[(0usize, 0u64); 12]; 3];
            let mut active: Vec<(&Cue, Option<usize>)> = Vec::new();
            for &cue in &owner_cues {
                let start = cue.value.start_ms.0;
                let end = start.saturating_add(cue.value.duration_ms.0);
                if start <= ts && ts < end {
                    if active.len() >= 256 {
                        break;
                    }
                    let group = match cue.value.layout {
                        CueLayout::Scroll => Some(0),
                        CueLayout::Top => Some(1),
                        CueLayout::Bottom => Some(2),
                        CueLayout::Positioned { .. } => None,
                    };
                    if let (Some(g), Some(r)) = (group, cue.row) {
                        let (count, newest) = &mut rows[g][r.min(11)];
                        *count += 1;
                        *newest = (*newest).max(start);
                    }
                    active.push((cue, group));
                }
            }
            if active.is_empty() {
                continue;
            }
            for &(cue, group) in &active {
                let start = cue.value.start_ms.0;
                let dur = cue.value.duration_ms.0.max(1);
                let progress = ((ts - start) as f32 / dur as f32).clamp(0.0, 1.0);
                let y_anchor = group.map_or(0.0, |g| {
                    let row = cue.row.map_or_else(
                        || {
                            let (idx, (count, newest)) = rows[g]
                                .iter_mut()
                                .enumerate()
                                .min_by_key(|(_, usage)| **usage)
                                .expect("nonempty rows");
                            *count += 1;
                            *newest = (*newest).max(start);
                            idx
                        },
                        |r| r.min(11),
                    );
                    0.05 + row as f32 * 0.07
                });
                if matches!(cue.value.content, CueContent::Text { .. })
                    && let Some(node) = synthesize_cue_text_box(&cue.value, y_anchor, progress)
                {
                    synth_boxes.push(node);
                }
            }
            let mut combined: Vec<&iris_api::OverlayNode> =
                Vec::with_capacity(static_nodes.len() + active.len() + synth_boxes.len());
            combined.extend(static_nodes.iter());
            for &(cue, _) in &active {
                if let CueContent::Vector { nodes } = &cue.value.content {
                    combined.extend(nodes.iter());
                }
            }
            combined.extend(synth_boxes.iter());
            if check(&combined) {
                return true;
            }
        }
        false
    }
    pub(crate) fn frame(
        &mut self,
        position_ms: u64,
        paused: bool,
        speed: f64,
    ) -> Result<OverlayFrame, ErrorCode> {
        if !speed.is_finite() || speed <= 0. {
            return Err(ErrorCode::InvalidArgument);
        }
        // Every validated cue satisfies `1 <= duration_ms <= MAX_DURATION`, so only cues
        // with `start_ms` in `[position_ms - MAX_DURATION, position_ms]` can be active.
        let min_start = position_ms.saturating_sub(MAX_DURATION);
        let lower = (min_start, String::new());
        let upper = position_ms
            .checked_add(1)
            .map(|next_ms| (next_ms, String::new()));

        let mut visible = 0usize;
        let mut omitted = 0usize;
        let mut animate = false;
        let mut next = None::<u64>;
        // For each layout, prefer the least occupied row, then the oldest
        // entrant. Reserve existing rows before placing newly visible cues.
        let mut rows = [[(0usize, 0u64); 12]; 3];
        let mut last_owner: Option<&str> = None;
        let mut owner_count = 0usize;
        let mut selected = Vec::new();

        for ((owner, name), track) in &mut self.tracks {
            if last_owner != Some(owner.as_str()) {
                last_owner = Some(owner.as_str());
                owner_count = 0;
            }
            let end_bound = match &upper {
                Some(upper_key) => std::ops::Bound::Excluded(upper_key),
                None => std::ops::Bound::Unbounded,
            };
            if let Some(upper_key) = &upper
                && let Some((_, future)) = track
                    .cues
                    .range::<(u64, String), _>((
                        std::ops::Bound::Included(upper_key),
                        std::ops::Bound::Unbounded,
                    ))
                    .next()
            {
                let start = future.value.start_ms.0;
                next = Some(next.map_or(start, |n| n.min(start)));
            }
            for (_, cue) in track
                .cues
                .range_mut::<(u64, String), _>((std::ops::Bound::Included(&lower), end_bound))
            {
                let start = cue.value.start_ms.0;
                let end = start.saturating_add(cue.value.duration_ms.0);
                if end <= position_ms {
                    continue;
                }
                if visible < 512 {
                    visible += 1;
                }
                next = Some(next.map_or(end, |n| n.min(end)));
                if owner_count >= 256 || selected.len() >= 512 {
                    omitted += 1;
                    continue;
                }
                owner_count += 1;
                let group = match cue.value.layout {
                    CueLayout::Scroll => Some(0),
                    CueLayout::Top => Some(1),
                    CueLayout::Bottom => Some(2),
                    CueLayout::Positioned { .. } => None,
                };
                if let (Some(group), Some(row)) = (group, cue.row) {
                    let (count, newest) = &mut rows[group][row];
                    *count += 1;
                    *newest = (*newest).max(start);
                }
                selected.push((owner.clone(), name.clone(), cue, group));
            }
        }
        let memory = self.ledger.reserve(
            "host-overlay-frames",
            &[(Resource::HostBytes, visible as u64 * 32768)],
        )?;
        let mut cues = Vec::with_capacity(selected.len());
        for (owner, name, cue, group) in selected {
            let y = group.map_or(0., |group| {
                let row = cue.row.get_or_insert_with(|| {
                    let (index, (count, newest)) = rows[group]
                        .iter_mut()
                        .enumerate()
                        .min_by_key(|(_, usage)| **usage)
                        .expect("nonempty rows");
                    *count += 1;
                    *newest = (*newest).max(cue.value.start_ms.0);
                    index
                });
                0.05 + *row as f32 * 0.07
            });
            let cue = &cue.value;
            let progress = (position_ms - cue.start_ms.0) as f32 / cue.duration_ms.0 as f32;
            let (x, y) = match cue.layout {
                CueLayout::Scroll => {
                    animate |= !paused;
                    (1.05 - progress * 2.1, y)
                }
                CueLayout::Top => (0.5, y),
                CueLayout::Bottom => (0.5, 1. - y),
                CueLayout::Positioned { x, y } => (x, y),
            };
            cues.push(PaintCue {
                owner,
                track: name,
                cue: Arc::clone(cue),
                x,
                y,
                progress,
            });
        }
        let next_change = if !paused {
            next.map(|ms| {
                Duration::from_secs_f64(
                    (ms.saturating_sub(position_ms) as f64 / 1000. / speed).min(86400.),
                )
            })
        } else {
            None
        };
        Ok(OverlayFrame {
            cues,
            animate,
            next_change,
            omitted,
            _memory: memory,
            ledger: self.ledger.clone(),
        })
    }
}
fn window(revision: Id, position: u64) -> OverlayWindow {
    OverlayWindow {
        revision,
        start_ms: WireU64(position.saturating_sub(30_000)),
        end_ms: WireU64(position.saturating_add(120_000)),
    }
}
fn is_block_fill_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{2580}'..='\u{259F}' | '\u{25A0}'..='\u{25A9}' | '\u{2B1B}'..='\u{2B1C}'
    )
}
fn cue_can_contribute_opaque_cover(cue: &TimedCue) -> bool {
    match &cue.content {
        CueContent::Vector { nodes } => !nodes.is_empty(),
        CueContent::Text { text, size, bg, .. } => {
            if text.is_empty() {
                return false;
            }
            if bg.is_some() || *size >= 72 {
                return true;
            }
            let (mut non_ws, mut blocks) = (0usize, 0usize);
            for ch in text.chars() {
                if !ch.is_whitespace() {
                    non_ws += 1;
                    if is_block_fill_char(ch) {
                        blocks += 1;
                    }
                }
            }
            non_ws > 0 && blocks * 2 >= non_ws
        }
    }
}
fn synthesize_cue_text_box(
    cue: &TimedCue,
    y_anchor: f32,
    progress: f32,
) -> Option<iris_api::OverlayNode> {
    let CueContent::Text {
        text,
        size,
        color,
        opacity,
        bg,
        ..
    } = &cue.content
    else {
        return None;
    };
    if text.is_empty() {
        return None;
    }
    let op = opacity
        .filter(|v| v.is_finite())
        .map_or(1.0, |v| v.clamp(0.0, 1.0));
    if op <= 0.0 {
        return None;
    }
    let (fill_color, fill_opacity) = if let Some(bg_col) = bg {
        (bg_col.clone(), op)
    } else {
        let (mut non_ws, mut blocks) = (0usize, 0usize);
        for ch in text.chars() {
            if !ch.is_whitespace() {
                non_ws += 1;
                if is_block_fill_char(ch) {
                    blocks += 1;
                }
            }
        }
        if non_ws > 0 && blocks * 2 >= non_ws {
            (color.clone(), op * 0.92)
        } else if *size >= 72 {
            (color.clone(), op * 0.35)
        } else {
            return None;
        }
    };
    let sz = f32::from((*size).clamp(8, 160));
    let width_px: f32 = text
        .chars()
        .map(|ch| {
            if matches!(ch, '\r' | '\n') || ch.is_ascii() {
                sz * 0.6
            } else {
                sz
            }
        })
        .sum();
    let w_n = (width_px / REF_VIEWPORT_W).clamp(0.0, 2.0);
    let h_n = ((sz * 1.35) / REF_VIEWPORT_H).clamp(0.0, 1.0);
    let (left_n, top_n) = match cue.layout {
        CueLayout::Scroll => ((1.0 - progress) - w_n * progress, y_anchor),
        CueLayout::Top => (0.5 - w_n * 0.5, y_anchor),
        CueLayout::Bottom => (0.5 - w_n * 0.5, 1.0 - y_anchor),
        CueLayout::Positioned { x, y } => (x - w_n * 0.5, y),
    };
    let x0 = left_n.clamp(0.0, 1.0);
    let x1 = (left_n + w_n).clamp(0.0, 1.0);
    let y0 = top_n.clamp(0.0, 1.0);
    let y1 = (top_n + h_n).clamp(0.0, 1.0);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(iris_api::OverlayNode::Box {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
        fill: Some(fill_color),
        border: None,
        border_width: 0.0,
        radius: 0.0,
        opacity: fill_opacity,
    })
}
fn estimate_overlay_node_bytes(node: &iris_api::OverlayNode) -> usize {
    use iris_api::OverlayNode;
    let color = |c: &iris_api::Color| match c {
        iris_api::Color::Hex(s) => s.len() + 2,
        _ => 10,
    };
    let opt_color = |c: &Option<iris_api::Color>| c.as_ref().map_or(4, color);
    match node {
        OverlayNode::Box { fill, border, .. } => 128 + opt_color(fill) + opt_color(border),
        OverlayNode::Line { color: c, .. } => 112 + color(c),
        OverlayNode::Grid { color: c, .. } => 72 + color(c),
        OverlayNode::Crosshair { color: c, .. } => 96 + color(c),
        OverlayNode::Text {
            text, color: c, bg, ..
        } => 128 + text.len() + color(c) + opt_color(bg),
        OverlayNode::Bars {
            values, color: c, ..
        } => 96 + color(c) + values.len().saturating_mul(12),
        OverlayNode::Polyline {
            points,
            color: c,
            fill,
            ..
        } => 96 + color(c) + opt_color(fill) + points.len().saturating_mul(16),
        OverlayNode::Circle { fill, border, .. } => 112 + opt_color(fill) + opt_color(border),
        OverlayNode::Button {
            id,
            label,
            icon,
            action_id,
            ..
        } => 112 + id.len() + label.len() + icon.as_ref().map_or(4, String::len) + action_id.len(),
    }
}
fn estimate_cue_bytes(cue: &TimedCue) -> Result<u64, ErrorCode> {
    let base: usize = 96 + cue.id.len();
    let layout_bytes: usize = match cue.layout {
        CueLayout::Scroll | CueLayout::Top | CueLayout::Bottom => 24,
        CueLayout::Positioned { .. } => 56,
    };
    let content_bytes: usize = match &cue.content {
        CueContent::Text { text, color, .. } => {
            let color_len = match color {
                iris_api::Color::Hex(s) => s.len() + 2,
                _ => 10,
            };
            72 + text.len() + color_len
        }
        CueContent::Vector { nodes } => {
            let mut sum = 32usize;
            for node in nodes {
                sum = sum.saturating_add(estimate_overlay_node_bytes(node));
            }
            sum
        }
    };
    let total = base
        .saturating_add(layout_bytes)
        .saturating_add(content_bytes);
    if total > 16_384 {
        return Err(ErrorCode::QuotaExceeded);
    }
    Ok(total as u64)
}
fn charges(count: usize, bytes: u64) -> [(Resource, u64); 4] {
    [
        (Resource::Handle, 1),
        (Resource::OverlayCues, count as u64),
        (Resource::OverlayBytes, bytes),
        (Resource::HostBytes, bytes * 8 + count as u64 * 512 + 4096),
    ]
}
fn validate(value: &TimedCue) -> Result<(), ErrorCode> {
    validation::identifier(&value.id)?;
    if value.duration_ms.0 == 0 || value.duration_ms.0 > MAX_DURATION {
        return Err(ErrorCode::InvalidArgument);
    }
    if let CueLayout::Positioned { x, y } = value.layout
        && (!x.is_finite()
            || !y.is_finite()
            || !(0. ..=1.).contains(&x)
            || !(0. ..=1.).contains(&y))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    match &value.content {
        CueContent::Text {
            text,
            size,
            opacity,
            ..
        } => {
            validation::text(text, 1024)?;
            if !(8..=160).contains(size) {
                return Err(ErrorCode::InvalidArgument);
            }
            if let Some(op) = opacity
                && (!op.is_finite() || !(0. ..=1.).contains(op))
            {
                return Err(ErrorCode::InvalidArgument);
            }
        }
        CueContent::Vector { nodes } => {
            if nodes.len() > 16 {
                return Err(ErrorCode::QuotaExceeded);
            }
            validation::overlay_with_limit(nodes, false, 32)?;
            let text: usize = nodes
                .iter()
                .filter_map(|n| {
                    if let iris_api::OverlayNode::Text { text, .. } = n {
                        Some(text.len())
                    } else {
                        None
                    }
                })
                .sum();
            if text > 1024 {
                return Err(ErrorCode::QuotaExceeded);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
