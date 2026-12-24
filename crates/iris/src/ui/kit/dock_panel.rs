//! Content-independent panel layout. Keys belong to the caller. Preferred sizes never
//! change during a resize of the parent, so expanding it restores the user's layout.
use crate::theme::ThemeTokens;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Render, Styled, Subscription, TitlebarOptions, WeakEntity, Window, WindowBounds,
    WindowOptions, div, px, size,
};
use iris_api::DockEdge::{self, *};

pub(in crate::ui) const EDGES: [DockEdge; 4] = [Left, Right, Top, Bottom];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) enum Placement {
    Docked,
    Floating { x: f32, y: f32 },
    Detached,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct PanelLayout {
    pub edge: DockEdge,
    pub mode: Placement,
    pub width: f32,
    pub height: f32,
    pub collapsed: bool,
    /// Inherit host size and edge until the user explicitly arranges this panel.
    pub follows_default: bool,
}
impl PanelLayout {
    pub fn new(edge: DockEdge) -> Self {
        Self {
            edge,
            mode: Placement::Docked,
            width: 342.,
            height: 248.,
            collapsed: false,
            follows_default: true,
        }
    }
    pub fn resize(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }

        if matches!(self.mode, Placement::Floating { .. }) {
            self.width = (self.width + dx).clamp(232., 1280.);
            self.height = (self.height + dy).clamp(156., 960.);
        } else {
            match self.edge {
                Left | Right => {
                    self.width =
                        (self.width + if self.edge == Left { dx } else { -dx }).clamp(232., 1280.)
                }
                Top | Bottom => {
                    self.height =
                        (self.height + if self.edge == Top { dy } else { -dy }).clamp(156., 960.)
                }
            }
        }
    }
}
#[derive(Clone, Copy)]
pub(in crate::ui) struct PanelRect<K> {
    pub key: K,
    pub edge: DockEdge,
    pub width: f32,
    pub height: f32,
    pub overlay: Option<(f32, f32)>,
}
#[derive(Default, Debug, PartialEq)]
pub(in crate::ui) struct PanelInsets {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}
impl PanelInsets {
    pub fn from_rects<K>(rects: &[PanelRect<K>]) -> Self {
        let mut result = Self::default();
        for r in rects.iter().filter(|r| r.overlay.is_none()) {
            match r.edge {
                Left => result.left = r.width,
                Right => result.right = r.width,
                Top => result.top = r.height,
                Bottom => result.bottom = r.height,
            }
        }
        result
    }
}

#[derive(Clone)]
pub(in crate::ui) struct PanelDeck<K> {
    pub entries: Vec<(K, PanelLayout)>,
}
impl<K> Default for PanelDeck<K> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}
impl<K: Copy + Eq> PanelDeck<K> {
    pub fn get(&self, key: K) -> Option<PanelLayout> {
        self.entries.iter().find(|(k, _)| *k == key).map(|p| p.1)
    }
    pub fn put(&mut self, key: K, layout: PanelLayout) {
        self.entries.retain(|(k, _)| *k != key);
        self.entries.push((key, layout));
    }
    /// A side panel and the video no longer fit side by side. Present multiple
    /// in-player panels as one tab strip instead of stacking their hit targets.
    /// Only the projection changes. Detached windows keep their own viewport.
    pub fn for_viewport(mut self, width: f32, height: f32) -> Self {
        if width > 0.
            && width < 300. + 232.
            && self
                .entries
                .iter()
                .filter(|(_, p)| p.mode != Placement::Detached)
                .nth(1)
                .is_some()
        {
            for (_, p) in &mut self.entries {
                if p.mode != Placement::Detached {
                    p.mode = Placement::Docked;
                    p.edge = Bottom;
                    p.height = p.height.min((height * 0.6).max(156.));
                }
            }
        }
        self
    }

    pub fn active(&self, key: K) -> bool {
        self.get(key).is_some_and(|p| {
            !p.collapsed
                && (p.mode != Placement::Docked
                    || self
                        .entries
                        .iter()
                        .rev()
                        .find(|(_, l)| l.mode == Placement::Docked && l.edge == p.edge)
                        .is_some_and(|(k, _)| *k == key))
        })
    }
    pub fn rectangles(&self, w: f32, h: f32) -> Vec<PanelRect<K>> {
        let (w, h) = (w.max(1.), h.max(1.));
        let mut center_w = w;
        let mut center_h = h;
        let mut out = vec![];
        let mut used = Vec::new();
        // Most recently activated edge gets first claim. Below the minimum central
        // viewport size we overlay that edge and keep older edges accessible as tabs.
        for &(key, p) in self.entries.iter().rev() {
            let edge = p.edge;
            if p.mode == Placement::Detached {
                continue;
            }
            let mut width = p.width.min(w);
            let mut height = p.height.min(h);
            let side = matches!(edge, Left | Right);
            let overlay = match p.mode {
                Placement::Floating { x, y } => {
                    if p.collapsed {
                        height = 36.;
                    }
                    Some((
                        x.clamp(0., (w - width).max(0.)),
                        y.clamp(0., (h - height).max(0.)),
                    ))
                }
                Placement::Docked => {
                    if used.contains(&edge) {
                        continue;
                    }
                    used.push(edge);
                    let budget = if side {
                        center_w - 300.
                    } else {
                        center_h - 172.
                    };
                    let min = if side { 232. } else { 156. };
                    let extent = if p.collapsed {
                        36.
                    } else if budget >= min {
                        if side {
                            width.min(budget)
                        } else {
                            height.min(budget)
                        }
                    } else if side {
                        width
                    } else {
                        height
                    };
                    if side {
                        width = extent.min(w);
                        height = h
                    } else {
                        height = extent.min(h);
                        width = w
                    }
                    if budget < extent {
                        Some((
                            if edge == Right { w - width } else { 0. },
                            if edge == Bottom { h - height } else { 0. },
                        ))
                    } else {
                        if side {
                            center_w -= width;
                        } else {
                            center_h -= height;
                        }
                        None
                    }
                }
                Placement::Detached => unreachable!(),
            };
            out.push(PanelRect {
                key,
                edge,
                width,
                height,
                overlay,
            });
        }
        for r in &mut out {
            if matches!(r.edge, Top | Bottom) && r.overlay.is_none() {
                r.width = center_w;
            }
        }
        out.reverse();
        out
    }
}
/// Available viewport height below the titlebar so the drawer never clips its top handle or
/// loses clickable scrim clearance at minimum window height (`480x300`).
pub(in crate::ui) fn panel_area_height(
    window_h: f32,
    docked_titlebar: bool,
    titlebar_h: f32,
) -> f32 {
    if !window_h.is_finite() || window_h <= 0.0 {
        return 0.0;
    }
    let mut avail = window_h;
    if docked_titlebar && titlebar_h.is_finite() && titlebar_h > 0.0 {
        avail -= titlebar_h;
    }
    avail.max(0.0)
}

pub(in crate::ui) fn snap_edge(x: f32, y: f32, w: f32, h: f32) -> Option<DockEdge> {
    [(Left, x), (Right, w - x), (Top, y), (Bottom, h - y)]
        .into_iter()
        .filter(|(_, d)| *d <= 52.)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|p| p.0)
}

/// Generic frame with slots for host controls, content and the resize handle.
pub(in crate::ui) fn dock_panel(
    header: AnyElement,
    content: Option<AnyElement>,
    handle: Option<AnyElement>,
    t: ThemeTokens,
) -> AnyElement {
    div()
        .relative()
        .flex()
        .flex_col()
        .size_full()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_hidden()
        .occlude()
        .bg(t.panel)
        .border_1()
        .border_color(t.line)
        .child(header)
        .children(content)
        .children(handle)
        .into_any_element()
}
/// A second native surface for the same owner. The callback returns None when
/// the slot is gone or has returned to the main deck. Never retain the owner.
type PanelContent<P, K> = fn(&Entity<P>, K, &mut Window, &mut App) -> Option<AnyElement>;
pub(in crate::ui) struct DetachedPanel<P: 'static, K> {
    parent: WeakEntity<P>,
    pub owner_root: Option<gpui::EntityId>,
    pub id: K,
    content: PanelContent<P, K>,
    _observation: Option<Subscription>,
    _release: Option<Subscription>,
}
impl<P: 'static, K: Copy + 'static> DetachedPanel<P, K> {
    pub fn open<R: 'static>(
        id: K,
        title: String,
        p: PanelLayout,
        root: Option<WeakEntity<R>>,
        content: PanelContent<P, K>,
        reattach: fn(&mut P, K, bool, &mut Context<P>),
        cx: &mut Context<P>,
    ) {
        let parent = cx.weak_entity();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(p.width.max(380.)), px(p.height.max(440.))),
                cx,
            ))),
            window_min_size: Some(size(px(248.), px(168.))),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };
        let task = cx.open_window(options, move |window, cx| {
            let weak = parent.clone();
            window.on_window_should_close(cx, move |_, cx| {
                let _ = weak.update(cx, |s, cx| reattach(s, id, false, cx));
                true
            });
            cx.new(|cx| {
                let owner_root = root.as_ref().map(|r| r.entity_id());
                let observation = root
                    .and_then(|r| r.upgrade())
                    .map(|r| cx.observe(&r, |_, _, cx| cx.notify()));
                let release = parent
                    .upgrade()
                    .map(|s| cx.observe_release(&s, |_, _, cx| cx.notify()));
                Self {
                    content,
                    parent,
                    owner_root,
                    id,
                    _observation: observation,
                    _release: release,
                }
            })
        });
        cx.spawn(async move |this, cx| {
            if task.await.is_err() {
                let _ = this.update(cx, |owner, cx| reattach(owner, id, true, cx));
            }
        })
        .detach();
    }
}
impl<P: 'static, K: Copy + 'static> Render for DetachedPanel<P, K> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(parent) = self.parent.upgrade()
            && let Some(view) = (self.content)(&parent, self.id, window, cx)
        {
            return view;
        }
        window.remove_window();
        div().into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_reserved_edges_affect_the_player_and_invalid_drags_do_not_resize() {
        let mut deck = PanelDeck::default();
        for (i, edge) in EDGES.into_iter().enumerate() {
            let mut p = PanelLayout::new(edge);
            let initial = p;
            p.resize(f32::NAN, 1.);
            assert_eq!(p, initial);
            p.resize(32., 20.);
            deck.put(i, p);
        }
        assert_eq!(
            PanelInsets::from_rects(&deck.rectangles(1400., 900.)),
            PanelInsets {
                left: 374.,
                right: 310.,
                top: 268.,
                bottom: 228.
            }
        );
        assert_eq!(
            PanelInsets::from_rects(&deck.rectangles(480., 300.)),
            PanelInsets::default()
        );
        deck.put(
            0,
            PanelLayout {
                mode: Placement::Detached,
                ..PanelLayout::new(Left)
            },
        );
        deck.put(
            2,
            PanelLayout {
                mode: Placement::Floating { x: 80., y: 80. },
                ..PanelLayout::new(Top)
            },
        );
        let insets = PanelInsets::from_rects(&deck.rectangles(1400., 900.));
        assert_eq!(
            (insets.left, insets.right, insets.top, insets.bottom),
            (0., 310., 0., 228.)
        );
    }

    #[test]
    fn compact_tabs_preserve_floating_position_and_detached_windows() {
        let mut deck = PanelDeck::default();
        let mut float = PanelLayout::new(Right);
        float.mode = Placement::Floating { x: 400., y: 100. };
        deck.put(0, PanelLayout::new(Left));
        deck.put(1, float);
        deck.put(
            2,
            PanelLayout {
                mode: Placement::Detached,
                ..PanelLayout::new(Top)
            },
        );
        let narrow = deck.clone().for_viewport(480., 320.);
        let rects = narrow.rectangles(480., 284.);
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].edge, Bottom);
        assert!(rects[0].overlay.unwrap().1 >= 80.);
        assert!(!narrow.active(0) && narrow.active(1) && narrow.active(2));
        assert_eq!(narrow.get(2).unwrap().mode, Placement::Detached);
        let wide = deck.for_viewport(1200., 760.);
        assert_eq!(wide.get(1), Some(float));
        assert!(wide.active(0) && wide.active(1));
    }

    #[test]
    fn independent_slots_restore_size_and_tabs() {
        let mut deck = PanelDeck::default();
        for (i, e) in EDGES.into_iter().enumerate() {
            deck.put(i, PanelLayout::new(e));
        }
        let wide = deck.rectangles(1400., 900.);
        assert!(wide.iter().all(|r| r.overlay.is_none()));
        assert_eq!(wide.iter().find(|r| r.edge == Top).unwrap().width, 716.);
        assert!(
            deck.rectangles(440., 280.)
                .iter()
                .all(|r| r.overlay.is_some())
        );
        assert_eq!(deck.rectangles(1400., 900.)[0].width, 342.);
        let mut left = PanelLayout::new(Left);
        deck.put(5, left);
        assert!(!deck.active(0));
        left.mode = Placement::Detached;
        deck.put(5, left);
        assert!(deck.active(0));
        assert!(deck.active(5));
        left.mode = Placement::Floating { x: 999., y: -80. };
        deck.put(5, left);
        assert_eq!(
            deck.rectangles(400., 300.).last().unwrap().overlay,
            Some((58., 0.))
        );
        assert_eq!(snap_edge(20., 8., 320., 240.), Some(Top));
        assert_eq!(snap_edge(144., 180., 320., 240.), None);
    }
}
