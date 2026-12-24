use super::super::{
    WindowShell,
    plugin_ui::overlay::{render_overlay_nodes, resolve_overlay_color},
};
use crate::theme::ThemeTokens;
use gpui::{
    AnyElement, App, ContentMask, Context, Entity, FontWeight, IntoElement, ParentElement, Rgba,
    ShapedLine, SharedString, Styled, TextAlign, TextRun, Window, canvas, div, point, px, relative,
};
use iris_api::v2::enhance::{CueContent, CueLayout};
use iris_plugin_host::{OverlayFrame, OverlayGlyphLease};
use std::{cell::RefCell, collections::HashMap, rc::Rc, time::Instant};

struct Glyph {
    text: SharedString,
    size: u16,
    bold: bool,
    color: Rgba,
    bg: Option<Rgba>,
    scale: f32,
    shaped: ShapedLine,
    last_seen: u64,
    _lease: OverlayGlyphLease,
}

#[derive(Default)]
struct OwnerGlyphs {
    owner: String,
    tracks: Vec<TrackGlyphs>,
}

#[derive(Default)]
struct TrackGlyphs {
    track: String,
    cues: HashMap<String, Glyph>,
}

#[derive(Default)]
struct GlyphCacheInner {
    frame_seq: u64,
    total_cached: usize,
    owners: Vec<OwnerGlyphs>,
}

impl GlyphCacheInner {
    fn get_mut(&mut self, owner: &str, track: &str, id: &str) -> Option<&mut Glyph> {
        self.owners
            .iter_mut()
            .find(|o| o.owner == owner)
            .and_then(|o| o.tracks.iter_mut().find(|t| t.track == track))
            .and_then(|t| t.cues.get_mut(id))
    }

    fn insert(&mut self, owner: &str, track: &str, id: String, glyph: Glyph) {
        let owner_bucket = if let Some(ix) = self.owners.iter().position(|o| o.owner == owner) {
            &mut self.owners[ix]
        } else {
            self.owners.push(OwnerGlyphs {
                owner: owner.to_owned(),
                tracks: Vec::new(),
            });
            self.owners.last_mut().expect("pushed owner bucket")
        };
        let track_bucket =
            if let Some(ix) = owner_bucket.tracks.iter().position(|t| t.track == track) {
                &mut owner_bucket.tracks[ix]
            } else {
                owner_bucket.tracks.push(TrackGlyphs {
                    track: track.to_owned(),
                    cues: HashMap::new(),
                });
                owner_bucket.tracks.last_mut().expect("pushed track bucket")
            };
        if track_bucket.cues.insert(id, glyph).is_none() {
            self.total_cached += 1;
        }
    }

    fn retain_seen(&mut self, seq: u64) {
        let mut remaining = 0usize;
        self.owners.retain_mut(|o| {
            o.tracks.retain_mut(|t| {
                t.cues.retain(|_, g| g.last_seen == seq);
                remaining += t.cues.len();
                !t.cues.is_empty()
            });
            !o.tracks.is_empty()
        });
        self.total_cached = remaining;
    }
}

#[derive(Clone, Default)]
pub(in crate::ui) struct GlyphCache(Rc<RefCell<GlyphCacheInner>>);

impl GlyphCache {
    pub fn clear(&self) {
        let mut inner = self.0.borrow_mut();
        inner.owners.clear();
        inner.total_cached = 0;
    }

    pub fn clear_owner(&self, owner: &str) {
        let mut inner = self.0.borrow_mut();
        if let Some(ix) = inner.owners.iter().position(|o| o.owner == owner) {
            let removed = inner.owners.swap_remove(ix);
            let count: usize = removed.tracks.iter().map(|t| t.cues.len()).sum();
            inner.total_cached = inner.total_cached.saturating_sub(count);
        }
    }
}

/// Checks `cached == raw.replace(['\r', '\n'], " ")` without heap allocation.
/// Safe for all UTF-8 strings because `0x0A`, `0x0D`, and `0x20` are single-byte ASCII
/// and never appear inside multibyte UTF-8 sequences.
#[inline]
fn normalized_cue_text_eq(cached: &str, raw: &str) -> bool {
    if cached.len() != raw.len() {
        return false;
    }
    cached
        .bytes()
        .zip(raw.bytes())
        .all(|(c, r)| c == if matches!(r, b'\r' | b'\n') { b' ' } else { r })
}

fn normalize_cue_text(raw: &str) -> SharedString {
    if raw.as_bytes().iter().any(|&b| matches!(b, b'\r' | b'\n')) {
        SharedString::from(raw.replace(['\r', '\n'], " "))
    } else {
        SharedString::from(raw.to_owned())
    }
}

impl WindowShell {
    pub(in crate::ui) fn sync_overlay_clock(&mut self) {
        let _ = self.app.sync_overlay_clock(Instant::now());
        self.plugin_ui.overlay_wake = None;
    }

    pub(in crate::ui) fn reconcile_enhancements(&mut self, cx: &mut Context<Self>) {
        let out = self.app.reconcile_plugin_enhancements(Instant::now());
        self.apply_plugin_outcome(out, None, cx);
    }

    pub(in crate::ui) fn update_overlay_window(&mut self, cx: &mut Context<Self>) {
        let out = self.app.update_overlay_window(Instant::now());
        self.apply_plugin_outcome(out, None, cx);
    }

    /// Advances timed overlay cues outside `render()`, scheduling wake timers and repainting
    /// only when the active cue frame changes.
    pub(in crate::ui) fn step_timed_overlay_frame(&mut self, cx: &mut Context<Self>) {
        let out = self.app.step_timed_overlay_frame(Instant::now());
        self.apply_plugin_outcome(out, None, cx);
    }
}

pub(in crate::ui) fn render_timed_overlay(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let raw_frame = m.plugins().overlay_frame()?;
    if raw_frame.cues.is_empty() {
        return None;
    }
    let frame = Rc::new(raw_frame.clone());
    if frame.animate {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| this.step_timed_overlay_frame(cx));
        });
    }
    let cache = m.plugin_ui.glyphs.clone();
    let t = ThemeTokens::of(cx);
    let mut vectors = Vec::new();
    for cue in &frame.cues {
        if let CueContent::Vector { nodes } = &cue.cue.content {
            let layer = if matches!(cue.cue.layout, CueLayout::Scroll) {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w_full()
                    .left(relative(1.0 - 2.0 * cue.progress))
            } else {
                div().absolute().inset_0()
            };
            vectors.push(
                layer
                    .children(render_overlay_nodes(
                        model,
                        nodes.iter().map(|n| (cue.owner.as_str(), n)),
                        cx,
                    ))
                    .into_any_element(),
            );
        }
    }
    let painting = Rc::clone(&frame);
    Some(
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .children(vectors)
            .child(
                canvas(
                    move |_, window, _| shape_frame(&frame, &cache, t, window),
                    move |bounds, shaped, window, cx| {
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            for (index, line, line_height, has_bg) in shaped {
                                let cue = &painting.cues[index];
                                let left = if matches!(cue.cue.layout, CueLayout::Scroll) {
                                    bounds.size.width * (1. - cue.progress)
                                        - line.width * cue.progress
                                } else {
                                    bounds.size.width * cue.x - line.width * 0.5
                                };
                                let point = point(
                                    bounds.origin.x + left,
                                    bounds.origin.y + bounds.size.height * cue.y,
                                );
                                if has_bg {
                                    let _ = line.paint_background(
                                        point,
                                        line_height,
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                                let _ = line.paint(
                                    point,
                                    line_height,
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .into_any_element(),
    )
}

fn shape_frame(
    frame: &OverlayFrame,
    cache: &GlyphCache,
    t: ThemeTokens,
    window: &mut Window,
) -> Vec<(usize, ShapedLine, gpui::Pixels, bool)> {
    let mut inner = cache.0.borrow_mut();
    inner.frame_seq = inner.frame_seq.wrapping_add(1);
    if inner.frame_seq == 0 {
        inner.frame_seq = 1;
    }
    let seq = inner.frame_seq;
    let scale = window.scale_factor();

    let mut shaped = Vec::with_capacity(frame.cues.len());
    let mut misses: Vec<(usize, Rgba, Option<Rgba>)> = Vec::new();
    let mut unique_hits = 0usize;

    // Pass 1 (single lookup per cue, zero allocations on steady scrolling frames):
    // reuse unchanged glyphs immediately and record any cache misses for Pass 2.
    for (index, cue) in frame.cues.iter().enumerate() {
        let CueContent::Text {
            text: raw_text,
            size,
            bold,
            color,
            opacity,
            bg,
        } = &cue.cue.content
        else {
            continue;
        };
        let op = opacity
            .filter(|v| v.is_finite())
            .map_or(1.0, |v| v.clamp(0.0, 1.0));
        let color = resolve_overlay_color(color, op, t);
        let bg_color = bg.as_ref().map(|c| resolve_overlay_color(c, op, t));

        if let Some(glyph) = inner.get_mut(&cue.owner, &cue.track, &cue.cue.id)
            && glyph.size == *size
            && glyph.bold == *bold
            && glyph.color == color
            && glyph.bg == bg_color
            && glyph.scale == scale
            && normalized_cue_text_eq(glyph.text.as_ref(), raw_text)
        {
            if glyph.last_seen != seq {
                glyph.last_seen = seq;
                unique_hits += 1;
            }
            shaped.push((
                index,
                glyph.shaped.clone(),
                px(f32::from(*size) * 1.35),
                glyph.bg.is_some(),
            ));
        } else {
            misses.push((index, color, bg_color));
        }
    }

    // Release stale or changed glyphs BEFORE Pass 2 reserves new leases.
    // On steady scrolling frames where every cached glyph hit, skip scanning completely.
    if unique_hits < inner.total_cached {
        inner.retain_seen(seq);
    }

    if !misses.is_empty() {
        let had_hits = !shaped.is_empty();
        for (index, color, bg_color) in misses {
            let cue = &frame.cues[index];
            let CueContent::Text {
                text: raw_text,
                size,
                bold,
                ..
            } = &cue.cue.content
            else {
                continue;
            };
            let Ok(lease) = frame.reserve_glyph(&cue.owner) else {
                continue;
            };
            let text = normalize_cue_text(raw_text);
            let mut font = window.text_style().font();
            if *bold {
                font.weight = FontWeight::BOLD;
            }
            let line = window.text_system().shape_line(
                text.clone(),
                px(f32::from(*size)),
                &[TextRun {
                    len: text.len(),
                    font,
                    color: color.into(),
                    background_color: bg_color.map(Into::into),
                    underline: None,
                    strikethrough: None,
                }],
                None,
            );
            let has_bg = bg_color.is_some();
            shaped.push((index, line.clone(), px(f32::from(*size) * 1.35), has_bg));
            inner.insert(
                &cue.owner,
                &cue.track,
                cue.cue.id.clone(),
                Glyph {
                    text,
                    size: *size,
                    bold: *bold,
                    color,
                    bg: bg_color,
                    scale,
                    shaped: line,
                    last_seen: seq,
                    _lease: lease,
                },
            );
        }
        if had_hits {
            shaped.sort_unstable_by_key(|(idx, ..)| *idx);
        }
    }
    shaped
}

#[cfg(test)]
mod tests {
    use super::{normalize_cue_text, normalized_cue_text_eq};

    #[test]
    fn normalized_cue_text_matches_newline_replacement_for_ascii_and_unicode() {
        for raw in [
            "",
            "plain ascii",
            "line1\nline2",
            "line1\r\nline2\rline3",
            "弹幕一\n弹幕二 🎬",
            "\r\n",
        ] {
            let norm = normalize_cue_text(raw);
            assert_eq!(norm.as_ref(), raw.replace(['\r', '\n'], " "));
            assert!(normalized_cue_text_eq(norm.as_ref(), raw));
            assert!(!normalized_cue_text_eq(norm.as_ref(), &format!("{raw}x")));
        }
        assert!(!normalized_cue_text_eq("abc", "abd"));
        assert!(!normalized_cue_text_eq("a\nb", "a\nb"));
    }
}
