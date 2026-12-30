//! Batch the visible marks on one canvas instead of mounting thousands of
//! controls. Data and hit tests use the same timestamps at both scales.
use super::{Desktop, curve::Curve, scale::watched_span, scrub::Scale};
use crate::ui::kit::Colors;
use gpui::{
    Bounds, Context, PathBuilder, Pixels, Window, canvas, fill, point, prelude::*, px, relative,
    rgb, size,
};
use iris_app::{
    State,
    resume::{ColorLabel, Markers, Watched},
};
use iris_media::TimelineInfo;
use std::{rc::Rc, sync::Arc, time::Duration};

#[derive(Clone)]
pub(super) struct Rail {
    pub curve: Option<Curve>,
    colors: Colors,
    duration: Duration,
    info: Option<Arc<TimelineInfo>>,
    current: Option<usize>,
    chapters_valid: bool,
    watched: Option<Watched>,
    pub notes: Option<Rc<Markers>>,
}

impl Desktop {
    fn timeline_curve(&self, state: State, cx: &Context<Self>) -> Option<Curve> {
        if !self.appearance.timeline_curve() || state.still_image {
            return None;
        }
        let (load, scene, highlights) = self.timeline.highlights.as_ref()?;
        let target = self.current_progress()?;
        if target.load != *load
            || target.media != scene.key
            || scene.live
            || self.media.as_ref()?.id() != *load
            || state.duration?.as_millis() != u128::from(scene.duration_ms)
        {
            return None;
        }
        self.plugin_center.read(cx).inspect(|index, sessions| {
            let samples = highlights.samples_if_current(index, sessions, *scene)?;
            Curve::checked(samples)
        })?
    }

    pub(super) fn rail(&self, state: State, cx: &Context<Self>) -> Rail {
        let watched = self
            .current_progress()
            .and_then(|target| self.tracking.as_ref()?.progress(&self.player, target))
            .filter(|progress| Some(progress.duration) == state.duration)
            .map(|progress| progress.watched);
        let info = self.timeline.info.clone();
        let chapters_valid = info.as_ref().is_some_and(|info| {
            !info.chapters.is_empty()
                && state.chapter.is_none_or(|c| c.count == info.chapters.len())
        });
        Rail {
            curve: self.timeline_curve(state, cx),
            colors: self.appearance.colors(),
            duration: state.duration.unwrap_or_default(),
            info,
            current: state.chapter.map(|c| c.ordinal),
            chapters_valid,
            watched,
            notes: self.timeline_notes(),
        }
    }
}

fn color(label: Option<ColorLabel>) -> u32 {
    match label {
        Some(ColorLabel::Red) => 0xf17278,
        Some(ColorLabel::Orange) => 0xff9349,
        Some(ColorLabel::Blue) => 0x65b9ff,
        Some(ColorLabel::Green) => 0x5dd998,
        Some(ColorLabel::Purple) => 0xb493ff,
        Some(ColorLabel::Gray) => 0xb4bdca,
        Some(ColorLabel::Yellow) | None => 0xf3c95a,
    }
}

impl Rail {
    fn paint_curve(&self, curve: &Curve, bounds: Bounds<Pixels>, window: &mut Window) {
        let at = |ratio: f32| {
            point(
                bounds.origin.x + bounds.size.width * ratio,
                bounds.origin.y + px(7. + curve.offset(ratio)),
            )
        };
        // Trace the validated profile in the same interval space used by the
        // thumb. Change only the stroke color at each watched range boundary.
        let mut base = PathBuilder::stroke(px(2.));
        base.move_to(at(0.));
        for i in 1..256 {
            base.line_to(at(i as f32 / 255.));
        }
        if let Ok(path) = base.build() {
            window.paint_path(path, rgb(self.colors.dim));
        } else {
            window.paint_quad(fill(
                Bounds::new(at(0.), size(bounds.size.width, px(2.))),
                rgb(self.colors.track),
            ));
            return;
        }
        if let Some(watched) = self.watched {
            let mut seen = PathBuilder::stroke(px(2.));
            for range in watched.ranges() {
                let first = range.start as f32 / Watched::BINS as f32;
                let end = range.end as f32 / Watched::BINS as f32;
                seen.move_to(at(first));
                for i in (first * 255.).floor() as usize + 1..(end * 255.).ceil() as usize {
                    seen.line_to(at(i as f32 / 255.));
                }
                seen.line_to(at(end));
            }
            if let Ok(path) = seen.build() {
                window.paint_path(path, rgb(self.colors.accent));
            }
        }
    }

    pub(super) fn chapter(&self, at: Duration) -> Option<(usize, usize)> {
        let info = self.info.as_ref().filter(|_| self.chapters_valid)?;
        let chapter = info.chapters.partition_point(|t| *t <= at);
        (chapter != 0).then_some((chapter, info.chapters.len()))
    }

    pub(super) fn canvas(self, scale: Scale) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| self.paint(scale, bounds, window),
        )
        .absolute()
        .left(px(0.))
        .top(relative(0.5))
        .mt(px(-7.))
        .w_full()
        .h(px(14.))
    }

    fn paint(&self, scale: Scale, bounds: Bounds<Pixels>, window: &mut Window) {
        let width = f32::from(bounds.size.width);
        if width < 3. || !width.is_finite() {
            return;
        }
        let curved = self
            .curve
            .as_ref()
            .filter(|_| scale == Scale::full(self.duration));
        if let Some(curve) = curved {
            self.paint_curve(curve, bounds, window);
        }
        let mut stroke = |x: f32, y: f32, w: f32, h: f32, ink| {
            let left = x.clamp(0., width - 1.);
            let origin = bounds.origin + point(px(left), px(y));
            let size = size(px(w.max(1.).min(width - left)), px(h));
            window.paint_quad(fill(Bounds::new(origin, size), rgb(ink)));
        };
        // Cache and recorded viewing live on separate lanes, so neither is
        // mistaken for the orange committed position or fills the other's gaps.
        if let Some(info) = &self.info {
            for span in info
                .buffered
                .iter()
                .filter(|_| curved.is_none())
                .filter_map(|range| scale.span(range))
            {
                stroke(
                    span.start * width,
                    0.,
                    (span.end - span.start) * width,
                    2.,
                    self.colors.dim,
                );
            }
            if self.chapters_valid {
                let mut last = -4.;
                for (index, &time) in info.chapters.iter().enumerate() {
                    let Some(x) = scale.position(time).map(|pos| pos * width) else {
                        continue;
                    };
                    let current = self.current == Some(index + 1);
                    if x - last >= 3. || current {
                        let ink = if current {
                            self.colors.text
                        } else {
                            self.colors.muted
                        };
                        stroke(x, 3., if current { 2. } else { 1. }, 8., ink);
                        last = x;
                    }
                }
            }
        }
        if let Some(watched) = self.watched.filter(|_| curved.is_none()) {
            for bins in watched.ranges() {
                if let Some(span) = scale.span(&watched_span(self.duration, bins)) {
                    stroke(
                        span.start * width,
                        12.,
                        (span.end - span.start) * width,
                        2.,
                        0x48b4a5,
                    );
                }
            }
        }
        if let Some(notes) = &self.notes {
            let mut last = -4.;
            for marker in notes.playable() {
                let at = Duration::from_millis(marker.position_ms);
                let Some(x) = scale.position(at).map(|pos| pos * width) else {
                    continue;
                };
                if x - last >= 2. {
                    stroke(x - 1., 1., 3., 9., color(marker.color));
                    last = x;
                }
            }
        }
    }
}
