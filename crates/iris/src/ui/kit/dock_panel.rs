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
/// Smallest usable panel frame, and the picture kept free beside docked panels.
const MIN_PANEL: (f32, f32) = (232., 156.);
const MAX_PANEL: (f32, f32) = (1280., 960.);
const MIN_PICTURE: (f32, f32) = (300., 172.);
const COLLAPSED: f32 = 36.;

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
    fn docked_on(&self, edge: DockEdge) -> bool {
        self.mode == Placement::Docked && self.edge == edge
    }
    fn share_extent(&mut self, frame: &Self) {
        match self.edge {
            Left | Right => self.width = frame.width,
            Top | Bottom => self.height = frame.height,
        }
    }
    pub fn valid_size(&self) -> bool {
        (MIN_PANEL.0..=MAX_PANEL.0).contains(&self.width)
            && (MIN_PANEL.1..=MAX_PANEL.1).contains(&self.height)
    }
    /// A docked splitter only controls its own axis. The other dimension is
    /// the size of the whole row/column, never the panel's preferred size.
    pub fn with_visible_size(mut self, width: f32, height: f32) -> Self {
        match self.mode {
            Placement::Docked => match self.edge {
                Left | Right => self.width = width,
                Top | Bottom => self.height = height,
            },
            Placement::Floating { .. } => (self.width, self.height) = (width, height),
            Placement::Detached => {}
        }
        self
    }
    pub fn resize(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }

        if matches!(self.mode, Placement::Floating { .. }) {
            self.width = (self.width + dx).clamp(MIN_PANEL.0, MAX_PANEL.0);
            self.height = (self.height + dy).clamp(MIN_PANEL.1, MAX_PANEL.1);
        } else {
            match self.edge {
                Left | Right => {
                    self.width = (self.width + if self.edge == Left { dx } else { -dx })
                        .clamp(MIN_PANEL.0, MAX_PANEL.0)
                }
                Top | Bottom => {
                    self.height = (self.height + if self.edge == Top { dy } else { -dy })
                        .clamp(MIN_PANEL.1, MAX_PANEL.1)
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
    /// A saved extent wins over a frame built only from defaults, regardless
    /// of which tab was restored first. Explicitly moving a tab still joins
    /// the existing frame at its current size.
    pub fn restore(&mut self, key: K, layout: PanelLayout) {
        if !layout.follows_default
            && layout.mode == Placement::Docked
            && !self
                .entries
                .iter()
                .any(|(_, p)| p.docked_on(layout.edge) && !p.follows_default)
        {
            for (_, p) in self
                .entries
                .iter_mut()
                .filter(|(_, p)| p.docked_on(layout.edge))
            {
                p.share_extent(&layout);
            }
        }
        self.put(key, layout);
    }
    /// Tabs docked on one edge share a frame and therefore its size. A panel that joins an
    /// edge takes the size of the frame there; changing a docked panel changes its frame.
    pub fn put(&mut self, key: K, mut layout: PanelLayout) {
        if layout.mode == Placement::Docked {
            let stays = self.get(key).is_some_and(|p| p.docked_on(layout.edge));
            let mut frame = self
                .entries
                .iter_mut()
                .rev()
                .filter(|(k, p)| *k != key && p.docked_on(layout.edge));
            if stays {
                frame.for_each(|(_, p)| p.share_extent(&layout));
            } else if let Some((_, p)) = frame.next() {
                layout.share_extent(p);
            }
        }
        self.entries.retain(|(k, _)| *k != key);
        self.entries.push((key, layout));
    }
    /// Other tabs in the same docked frame.
    pub fn siblings(&self, key: K) -> Vec<K> {
        let Some(p) = self.get(key).filter(|p| p.mode == Placement::Docked) else {
            return vec![];
        };
        self.entries
            .iter()
            .filter(|(k, l)| *k != key && l.docked_on(p.edge))
            .map(|(k, _)| *k)
            .collect()
    }
    /// Panels that no longer fit around the picture share one tab strip instead of covering
    /// it. Only the projection changes. Detached windows keep their own viewport.
    pub fn for_viewport(mut self, width: f32, height: f32) -> Self {
        if width <= 0. {
            return self;
        }
        let open = |p: &PanelLayout| !p.collapsed && p.mode != Placement::Detached;
        let docked = |deck: &Self, edge| {
            deck.entries
                .iter()
                .any(|(_, p)| open(p) && p.docked_on(edge))
        };
        let (left, right) = (docked(&self, Left), docked(&self, Right));
        if width < MIN_PICTURE.0 + MIN_PANEL.0 {
            let inside = |p: &PanelLayout| p.mode != Placement::Detached;
            let floating_only = self
                .entries
                .iter()
                .filter(|(_, p)| inside(p))
                .all(|(_, p)| p.mode != Placement::Docked);
            if !floating_only || self.entries.iter().filter(|(_, p)| inside(p)).count() > 1 {
                self.merge(Bottom, inside);
                for (_, p) in self.entries.iter_mut().filter(|(_, p)| inside(p)) {
                    p.height = p.height.min((height * 0.6).max(MIN_PANEL.1));
                }
            }
            return self;
        }
        if width < MIN_PICTURE.0 + MIN_PANEL.0 * 2. && (left || right) {
            self.merge(if left { Left } else { Right }, |p| {
                open(p) && (p.mode != Placement::Docked || matches!(p.edge, Left | Right))
            });
        }
        if height < MIN_PICTURE.1 + MIN_PANEL.1 * 2. && docked(&self, Top) && docked(&self, Bottom)
        {
            self.merge(Bottom, |p| open(p) && p.docked_on(Top));
        }
        self
    }
    fn merge(&mut self, edge: DockEdge, moves: impl Fn(&PanelLayout) -> bool) {
        for (_, p) in &mut self.entries {
            if moves(p) {
                p.mode = Placement::Docked;
                p.edge = edge;
            }
        }
        let tabs = || self.entries.iter().filter(|(_, p)| p.docked_on(edge));
        let width = tabs().map(|(_, p)| p.width).fold(0., f32::max);
        let height = tabs().map(|(_, p)| p.height).fold(0., f32::max);
        for (_, p) in self.entries.iter_mut().filter(|(_, p)| p.docked_on(edge)) {
            match edge {
                Left | Right => p.width = width,
                Top | Bottom => p.height = height,
            }
        }
    }

    pub fn active(&self, key: K) -> bool {
        self.get(key).is_some_and(|p| {
            !p.collapsed
                && (p.mode != Placement::Docked
                    || self
                        .entries
                        .iter()
                        .rev()
                        .find(|(_, l)| l.docked_on(p.edge))
                        .is_some_and(|(k, _)| *k == key))
        })
    }
    pub fn rectangles(&self, w: f32, h: f32) -> Vec<PanelRect<K>> {
        let (w, h) = (w.max(1.), h.max(1.));
        let mut center_w = w;
        let mut center_h = h;
        let mut out = vec![];
        let mut used = Vec::new();
        // The most recently activated edge gets first claim, up to the smallest usable
        // picture and opposite panel. Docked frames always reserve their space.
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
                        height = COLLAPSED;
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
                    let opposite = match edge {
                        Left => Right,
                        Right => Left,
                        Top => Bottom,
                        Bottom => Top,
                    };
                    let (center, preferred, picture, min) = if side {
                        (&mut center_w, width, MIN_PICTURE.0, MIN_PANEL.0)
                    } else {
                        (&mut center_h, height, MIN_PICTURE.1, MIN_PANEL.1)
                    };
                    let pending = self
                        .entries
                        .iter()
                        .rev()
                        .find(|(_, l)| !used.contains(&opposite) && l.docked_on(opposite))
                        .map_or(0., |(_, l)| if l.collapsed { COLLAPSED } else { min });
                    let extent = if p.collapsed {
                        COLLAPSED
                    } else {
                        preferred.min((*center - picture - pending).max(min))
                    }
                    .min(*center);
                    *center -= extent;
                    if side {
                        (width, height) = (extent, h);
                    } else {
                        (width, height) = (w, extent);
                    }
                    None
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
/// It occludes the player, so the caller attaches its own external file drop.
pub(in crate::ui) fn dock_panel(
    header: AnyElement,
    content: Option<AnyElement>,
    handle: Option<AnyElement>,
    t: ThemeTokens,
) -> gpui::Div {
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
}
/// A second native surface for the same owner. The callback returns None when
/// the slot is gone or has returned to the main deck. Never retain the owner.
type PanelContent<P, K> = fn(&Entity<P>, K, &mut Window, &mut App) -> Option<AnyElement>;
pub(in crate::ui) struct DetachedPanelHooks<P: 'static, K> {
    pub content: PanelContent<P, K>,
    pub is_pinned: fn(&Entity<P>, &App) -> bool,
    pub reattach: fn(&mut P, K, bool, &mut Context<P>),
}
pub(in crate::ui) struct DetachedPanel<P: 'static, K> {
    parent: WeakEntity<P>,
    pub owner_root: Option<gpui::EntityId>,
    pub id: K,
    content: PanelContent<P, K>,
    is_pinned: fn(&Entity<P>, &App) -> bool,
    appearance: Option<crate::platform::WindowAppearanceState>,
    pinned: Option<bool>,
    _appearance_obs: Subscription,
    _observation: Option<Subscription>,
    _release: Option<Subscription>,
}
impl<P: 'static, K> DetachedPanel<P, K> {
    pub(in crate::ui) fn apply_always_on_top(
        &mut self,
        window: &Window,
        pinned: bool,
        force: bool,
    ) {
        if force || self.pinned != Some(pinned) {
            self.pinned = Some(pinned);
            crate::platform::set_always_on_top(window, pinned);
        }
    }
}
impl<P: 'static, K: Copy + 'static> DetachedPanel<P, K> {
    pub fn open<R: 'static>(
        id: K,
        title: String,
        p: PanelLayout,
        root: Option<WeakEntity<R>>,
        hooks: DetachedPanelHooks<P, K>,
        cx: &mut Context<P>,
    ) {
        let DetachedPanelHooks {
            content,
            is_pinned,
            reattach,
        } = hooks;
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
            app_id: Some("app.iris.player".into()),
            ..Default::default()
        };
        let task = cx.open_window(options, move |window, cx| {
            crate::platform::sync_window_icon(window);
            let weak = parent.clone();
            window.on_window_should_close(cx, move |_, cx| {
                let _ = weak.update(cx, |s, cx| reattach(s, id, false, cx));
                true
            });
            cx.new(|cx| {
                let initial_pinned = parent.upgrade().is_some_and(|s| is_pinned(&s, cx));
                if initial_pinned {
                    crate::platform::set_always_on_top(window, true);
                }
                let appearance_obs = crate::ui::observe_native_window_appearance(
                    window,
                    |this: &mut Self| this.appearance = None,
                    cx,
                );
                let owner_root = root.as_ref().map(|r| r.entity_id());
                let observation = root
                    .and_then(|r| r.upgrade())
                    .map(|r| cx.observe(&r, |_, _, cx| cx.notify()));
                let release = parent
                    .upgrade()
                    .map(|s| cx.observe_release(&s, |_, _, cx| cx.notify()));
                Self {
                    content,
                    is_pinned,
                    appearance: None,
                    pinned: Some(initial_pinned),
                    _appearance_obs: appearance_obs,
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
        if let Some(parent) = self.parent.upgrade() {
            let owner_pinned = (self.is_pinned)(&parent, cx);
            self.apply_always_on_top(window, owner_pinned, false);
            let t = ThemeTokens::of(cx);
            let _ = crate::platform::sync_window_appearance_for_tokens(
                window,
                &t,
                &mut self.appearance,
                cx,
            );
            if let Some(view) = (self.content)(&parent, self.id, window, cx) {
                return view;
            }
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
            PanelInsets::from_rects(&deck.rectangles(764., 484.)),
            PanelInsets {
                left: 232.,
                right: 232.,
                top: 156.,
                bottom: 156.
            }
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
        assert!(rects[0].overlay.is_none() && rects[0].height <= 192.);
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

    #[test]
    fn docked_tabs_share_one_size_in_either_direction() {
        let mut deck = PanelDeck::default();
        let mut files = PanelLayout::new(Left);
        files.width = 300.;
        deck.put(0, files);
        deck.put(1, PanelLayout::new(Left));
        assert_eq!(deck.get(1).unwrap().width, 300.);
        files.resize(120., 0.);
        deck.put(0, files);
        assert_eq!(deck.get(1).unwrap().width, 420.);
        assert_eq!(deck.siblings(0), vec![1]);
        let mut float = deck.get(1).unwrap();
        float.mode = Placement::Floating { x: 0., y: 0. };
        float.width = 500.;
        deck.put(1, float);
        assert_eq!(deck.get(0).unwrap().width, 420.);
        assert!(deck.siblings(0).is_empty());
    }

    #[test]
    fn restoring_one_saved_tab_and_one_default_retains_the_saved_extent_in_either_order() {
        for edge in [Left, Top] {
            for order in [[0, 1], [1, 0]] {
                let mut deck = PanelDeck::default();
                let saved = PanelLayout {
                    width: 257.,
                    height: 190.,
                    follows_default: false,
                    ..PanelLayout::new(edge)
                };
                for key in order {
                    deck.restore(
                        key,
                        if key == 0 {
                            saved
                        } else {
                            PanelLayout::new(edge)
                        },
                    );
                }
                assert_eq!(deck.get(0), Some(saved));
                let default = deck.get(1).unwrap();
                assert!(default.follows_default);
                assert_eq!(
                    (default.width, default.height),
                    if edge == Left {
                        (257., 248.)
                    } else {
                        (342., 190.)
                    }
                );
                assert!(deck.active(order[1]));
            }
        }
    }

    #[test]
    fn docked_panels_never_cover_the_picture() {
        let mut deck = PanelDeck::default();
        let mut wide = PanelLayout::new(Right);
        wide.width = 500.;
        deck.put(0, PanelLayout::new(Left));
        deck.put(1, wide);
        let mut float = PanelLayout::new(Top);
        float.mode = Placement::Floating { x: 40., y: 40. };
        deck.put(2, float);
        for width in 480..1400 {
            let width = width as f32;
            for active in [0, 1] {
                let mut deck = deck.clone();
                deck.put(active, deck.get(active).unwrap());
                let rects = deck.for_viewport(width, 640.).rectangles(width, 604.);
                let insets = PanelInsets::from_rects(&rects);
                assert!(width - insets.left - insets.right >= 300., "{width}");
                assert!(604. - insets.top - insets.bottom >= 172., "{width}");
                let floats = rects.iter().filter(|r| r.overlay.is_some()).count();
                assert_eq!(floats, usize::from(width >= 764.), "{width}");
            }
        }
        // The merged frame does not jump sides or change size when its tab changes.
        for active in [0, 1, 2] {
            let mut deck = deck.clone();
            deck.put(active, deck.get(active).unwrap());
            let rects = deck.for_viewport(700., 640.).rectangles(700., 604.);
            assert_eq!((rects.len(), rects[0].key), (1, active));
            assert_eq!((rects[0].edge, rects[0].width), (Left, 400.));
        }
        // A single right-hand frame stays on its side.
        let mut right = PanelDeck::default();
        right.put(0, wide);
        right.put(1, wide);
        assert_eq!(right.for_viewport(700., 640.).get(0).unwrap().edge, Right);
    }
}
