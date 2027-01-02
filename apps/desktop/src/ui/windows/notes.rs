//! One set of notes for the profile, and the one place where it is shown.
//! The view outlives every move, so tabs and undo history stay with it.
use super::{Windows, settings_bridge::raise_window as raise, window_placement};
use crate::{
    platform::window_placement as native,
    startup::Mode,
    ui::{
        Desktop, kit,
        notes::{NotesEvent, NotesView, NotesWindow, Piece, Place, Spot},
        tools::Tab,
    },
};
use gpui::{
    App, AppContext, Bounds, Context, Entity, Pixels, Size, Subscription, Task, Window,
    WindowHandle, WindowId,
};
use iris_data::config::Preferences;
use std::time::Duration;

/// Storing text must not hold up closing a window for longer than this.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq)]
enum Seat {
    Away,
    Alone(WindowHandle<NotesWindow>),
    Beside(WindowHandle<Desktop>),
}

impl Seat {
    fn with_window(self, cx: &mut App, f: impl FnOnce(&mut Window, &mut App)) {
        match self {
            Self::Away => {}
            Self::Alone(h) => _ = h.update(cx, |_, w, cx| f(w, cx)),
            Self::Beside(h) => _ = h.update(cx, |_, w, cx| f(w, cx)),
        }
    }
}

/// Tracks async window opening so a superseded or vacated open is discarded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct OpenGate {
    generation: u64,
    opening: bool,
}

impl OpenGate {
    fn begin(&mut self) -> Option<u64> {
        (!self.opening).then(|| {
            self.opening = true;
            self.generation += 1;
            self.generation
        })
    }

    fn cancel(&mut self) {
        if std::mem::take(&mut self.opening) {
            self.generation += 1;
        }
    }

    fn finish(&mut self, generation: u64) -> bool {
        (self.opening && self.generation == generation)
            .then(|| self.opening = false)
            .is_some()
    }
}

pub(super) struct Host {
    view: Entity<NotesView>,
    /// Profile and session. Another one never sees these notes.
    owner: (u64, u64),
    seat: Seat,
    /// The player whose file and clock the notes follow.
    player: Option<WindowHandle<Desktop>>,
    open_gate: OpenGate,
    /// Only this player is followed, whichever one is in front.
    fixed: bool,
    /// Put away together with the minimized player.
    tucked: bool,
    /// The window being opened by a jump must not keep the focus.
    refocus: bool,
    leaving: Leaving,
    _events: Subscription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LeaveTarget {
    Window(WindowId),
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaveStart {
    Started,
    AlreadyWaiting,
}

struct PendingLeave<A> {
    target: LeaveTarget,
    action: A,
}

/// Quitting waits for the text. When storing fails the first attempt is
/// refused with a reason, and a second one gives the same unstored state up on purpose.
/// A global quit arriving while a single window is flushing upgrades the pending leave.
struct Leaving<A = Box<dyn FnOnce(&mut App)>> {
    pending: Option<PendingLeave<A>>,
    refused: Option<u64>,
}

impl<A> Default for Leaving<A> {
    fn default() -> Self {
        Self {
            pending: None,
            refused: None,
        }
    }
}

impl<A> Leaving<A> {
    fn request(&mut self, target: LeaveTarget, action: A) -> LeaveStart {
        match &mut self.pending {
            None => {
                self.pending = Some(PendingLeave { target, action });
                LeaveStart::Started
            }
            Some(existing) => {
                if target == LeaveTarget::Quit && existing.target != LeaveTarget::Quit {
                    *existing = PendingLeave { target, action };
                }
                LeaveStart::AlreadyWaiting
            }
        }
    }

    fn clear_refusal(&mut self) {
        self.refused = None;
    }

    fn quitting(&self) -> bool {
        matches!(
            self.pending.as_ref().map(|p| p.target),
            Some(LeaveTarget::Quit)
        )
    }

    fn blocks_window(&self, id: WindowId) -> bool {
        match self.pending.as_ref().map(|p| p.target) {
            Some(LeaveTarget::Quit) => true,
            Some(LeaveTarget::Window(window)) => window == id,
            None => false,
        }
    }

    fn finish(&mut self, stored: bool, version: u64) -> Option<A> {
        let pending = self.pending.take()?;
        let leave = stored || self.refused == Some(version);
        self.refused = (!leave).then_some(version);
        leave.then_some(pending.action)
    }
}

/// How much of the notes a player in front of them may hide before its button
/// brings them forward instead of closing them.
const HIDDEN: f32 = 0.25;

fn hides(front: Bounds<Pixels>, notes: Bounds<Pixels>) -> bool {
    let shared = front.intersect(&notes).size;
    let area = |size: Size<Pixels>| f32::from(size.width).max(0.) * f32::from(size.height).max(0.);
    area(shared) > area(notes.size) * HIDDEN
}

fn detach_notes(
    player: Option<WindowHandle<Desktop>>,
    view: Option<Entity<NotesView>>,
    cx: &mut App,
) {
    if let Some(p) = player {
        _ = p.update(cx, |v, _, cx| v.unlink_notes(cx));
    }
    if let Some(v) = view {
        v.update(cx, |v, cx| v.set_media(None, cx));
    }
}

impl Windows {
    fn note_owner(&self) -> Option<(u64, u64)> {
        let client = self.profile.as_ref()?;
        Some((client.profile_id(), client.session_id()))
    }

    fn notes_appearance(prefs: &Preferences, cx: &mut App) -> kit::Appearance {
        super::apply_appearance(kit::install_fonts(cx), prefs)
    }

    fn with_notes_view(cx: &mut App, f: impl FnOnce(&mut NotesView, &mut Context<NotesView>)) {
        if let Some(view) = cx.global::<Self>().notes.as_ref().map(|h| h.view.clone()) {
            view.update(cx, f);
        }
    }

    /// The view of the current profile, made on first use.
    fn notes_view(cx: &mut App) -> Option<Entity<NotesView>> {
        let windows = cx.global::<Self>();
        let owner = windows.note_owner()?;
        if let Some(host) = windows.notes.as_ref().filter(|h| h.owner == owner) {
            return Some(host.view.clone());
        }
        let (client, prefs) = (windows.profile.clone()?, windows.preferences.clone());
        Self::vacate_notes(cx);
        let look = Self::notes_appearance(&prefs, cx);
        let view = cx.new(|cx| NotesView::new(client, look, cx));
        let events = cx.subscribe(&view, Self::notes_event);
        cx.global_mut::<Self>().notes = Some(Host {
            view: view.clone(),
            owner,
            seat: Seat::Away,
            player: None,
            open_gate: Default::default(),
            fixed: false,
            tucked: false,
            refocus: false,
            leaving: Default::default(),
            _events: events,
        });
        Some(view)
    }

    fn notes_seat(cx: &App) -> Seat {
        cx.global::<Self>()
            .notes
            .as_ref()
            .map_or(Seat::Away, |h| h.seat)
    }

    /// A deferred column command belongs to the Desktop that issued it.
    fn docked_for(owner: gpui::EntityId, cx: &App) -> Option<WindowHandle<Desktop>> {
        let Seat::Beside(player) = Self::notes_seat(cx) else {
            return None;
        };
        let desktop = cx.global::<Self>().owners.get(&player.window_id())?;
        (desktop.entity_id() == owner).then_some(player)
    }

    fn notes_event(source: Entity<NotesView>, event: &NotesEvent, cx: &mut App) {
        let Some(host) = cx
            .global::<Self>()
            .notes
            .as_ref()
            .filter(|host| host.view == source)
        else {
            return;
        };
        match event.clone() {
            NotesEvent::WindowWork => {
                let seat = host.seat;
                if let Seat::Beside(player) = seat
                    && !player
                        .read(cx)
                        .is_ok_and(|view| view.tools.shows(&Tab::Notes))
                {
                    return;
                }
                seat.with_window(cx, |window, cx| {
                    source.update(cx, |view, cx| view.run_pending(window, cx));
                });
            }
            NotesEvent::Jump(place, spot) => Self::jump_from_notes(place, spot, cx),
            NotesEvent::Insert(kind) => match Self::notes_player(cx) {
                Some(player) => {
                    _ = player.update(cx, |view, window, cx| {
                        view.capture_note(kind, window, cx);
                        if view.photo.picking() {
                            raise(window);
                        }
                    });
                }
                None => Self::report_notes(
                    "先打开一个视频、音频或图片",
                    "Open a video, a song or a photo first",
                    cx,
                ),
            },
            NotesEvent::Begin => {
                if let Some(player) = Self::notes_player(cx) {
                    _ = player.update(cx, |v, _, cx| v.begin_note(cx));
                }
            }
            NotesEvent::Dock => Self::dock_notes(cx),
            NotesEvent::Fix => {
                let Some(host) = &mut cx.global_mut::<Self>().notes else {
                    return;
                };
                host.fixed = !host.fixed && host.player.is_some();
                let (view, fixed) = (host.view.clone(), host.fixed);
                view.update(cx, |view, cx| view.set_fixed(fixed, cx));
            }
            NotesEvent::Close => Self::close_notes(cx),
        }
    }

    fn open_notes(from: WindowHandle<Desktop>, excerpt: Option<String>, cx: &mut App) {
        if cx.global::<Self>().quitting {
            return;
        }
        let Some(view) = Self::notes_view(cx) else {
            return;
        };
        match Self::notes_seat(cx) {
            Seat::Alone(handle) => {
                let followed = cx.global::<Self>().notes.as_ref().and_then(|h| h.player);
                if excerpt.is_none()
                    && followed.is_none_or(|player| player == from)
                    && Self::notes_visible(from, handle, cx)
                {
                    return Self::close_notes(cx);
                }
                Self::raise_notes(handle, cx);
            }
            Seat::Beside(h) if h.read(cx).is_ok_and(Desktop::notes_covered) => {
                Self::undock_notes(h, cx)
            }
            Seat::Beside(h) if h == from && excerpt.is_none() => return Self::close_notes(cx),
            Seat::Beside(h) => {
                _ = h.update(cx, |v, w, cx| {
                    v.open_tab(&Tab::Notes, w, cx);
                    raise(w);
                    view.update(cx, |v, cx| v.show(true, w, cx));
                });
            }
            Seat::Away if from.update(cx, |v, _, _| v.notes_fit()).unwrap_or(false) => {
                Self::seat_notes(from, cx);
            }
            Seat::Away => Self::open_notes_window(cx),
        }
        Self::offer_notes(from, cx);
        if let Some(excerpt) = excerpt {
            Self::hand_to_notes(Piece::Excerpt(excerpt), cx);
        }
    }

    /// The notes' own window can be seen behind this player.
    fn notes_visible(
        player: WindowHandle<Desktop>,
        notes: WindowHandle<NotesWindow>,
        cx: &mut App,
    ) -> bool {
        fn place(window: &Window, cx: &App) -> (bool, Bounds<Pixels>, Option<gpui::DisplayId>) {
            let display = window.display(cx).map(|display| display.id());
            (window.is_visible(), window.bounds(), display)
        }
        let Ok((_, front, screen)) = player.update(cx, |_, window, cx| place(window, cx)) else {
            return false;
        };
        notes
            .update(cx, |_, window, cx| place(window, cx))
            .is_ok_and(|(visible, bounds, display)| {
                visible && (display != screen || !hides(front, bounds))
            })
    }

    fn raise_notes(handle: WindowHandle<NotesWindow>, cx: &mut App) {
        let tucked = cx
            .global_mut::<Self>()
            .notes
            .as_mut()
            .is_some_and(|host| std::mem::take(&mut host.tucked));
        let own = handle.update(cx, |_, window, _| {
            raise(window);
            native::Stacked::of(window)
        });
        if tucked && let Ok(Some(own)) = own {
            cx.spawn(async move |_| own.show()).detach();
        }
    }

    /// The player came to the front, was minimized or came back. Notes that
    /// follow it and its panels go along right behind it and never take the
    /// keyboard from it.
    fn stack_notes(player: WindowHandle<Desktop>, cx: &mut App) {
        let host = cx.global::<Self>().notes.as_ref();
        if let Some(host) = host.filter(|host| host.player == Some(player))
            && let Seat::Alone(notes) = host.seat
            && let Some(away) = Self::stack_behind(player, notes, host.tucked, cx)
            && let Some(host) = &mut cx.global_mut::<Self>().notes
        {
            host.tucked = away;
        }
        let panels = player.read_with(cx, |view, _| view.tools.apart_windows());
        for (_, panel, tucked) in panels.unwrap_or_default() {
            if let Some(away) = Self::stack_behind(player, panel, tucked, cx) {
                _ = player.update(cx, |view, _, _| view.tools.tuck(panel, away));
            }
        }
    }

    /// `Some` when the window moved: whether it is put away now.
    fn stack_behind<V: 'static>(
        player: WindowHandle<Desktop>,
        window: WindowHandle<V>,
        tucked: bool,
        cx: &mut App,
    ) -> Option<bool> {
        let front = player.update(cx, |_, window, _| {
            // Ordering behind a full screen player would pull the notes into its space.
            let active = window.is_window_active() && !window.is_fullscreen();
            native::Stacked::of(window).map(|own| (own, active))
        });
        let back = window.update(cx, |_, window, _| {
            native::Stacked::of(window).filter(|_| !window.is_fullscreen())
        });
        let (Ok(Some((front, active))), Ok(Some(back))) = (front, back) else {
            return None;
        };
        let away = front.minimized();
        if back.minimized() || (away && tucked) || (!away && !tucked && !active) {
            return None;
        }
        // Ordering windows can call back into GPUI at once.
        cx.spawn(async move |_| {
            if away {
                back.hide();
            } else {
                back.behind(&front);
            }
        })
        .detach();
        Some(away)
    }

    fn hand_to_notes(piece: Piece, cx: &mut App) {
        let Some(host) = cx.global::<Self>().notes.as_ref() else {
            return;
        };
        let seat = host.seat;
        if seat == Seat::Away && !host.open_gate.opening {
            return;
        }
        let view = host.view.clone();
        if let Seat::Beside(h) = seat {
            _ = h.update(cx, |v, _, cx| {
                v.tools.tell(&Tab::Notes);
                cx.notify();
            });
        }
        view.update(cx, |v, cx| v.apply_piece(piece, cx));
    }

    fn report_notes(zh: &'static str, en: &'static str, cx: &mut App) {
        Self::with_notes_view(cx, |v, cx| v.warn_l(zh, en, cx));
    }

    /// A fixed player keeps the notes even when it stops showing a file.
    /// Otherwise prefer the last active player over the OS enumeration order.
    fn notes_player(cx: &App) -> Option<WindowHandle<Desktop>> {
        let host = cx.global::<Self>().notes.as_ref()?;
        if let Seat::Beside(handle) = host.seat {
            return Some(handle);
        }
        if host.fixed {
            return host
                .player
                .filter(|h| h.read(cx).is_ok_and(Desktop::notes_available));
        }
        host.player
            .filter(|h| h.read(cx).is_ok_and(Desktop::notes_showing))
            .or_else(|| Self::preferred_desktop(cx, Desktop::notes_showing))
    }

    /// An ordinary player window, playing or not.
    fn notes_neighbor(cx: &App) -> Option<WindowHandle<Desktop>> {
        Self::notes_player(cx).or_else(|| Self::preferred_desktop(cx, Desktop::notes_available))
    }

    /// Follow this player if it is the one last used, or the only one.
    /// Docked notes always follow the window they sit in.
    fn offer_notes(handle: WindowHandle<Desktop>, cx: &mut App) {
        let Some(host) = cx.global::<Self>().notes.as_ref() else {
            return;
        };
        let (previous, view) = (host.player, host.view.clone());
        if host.fixed && previous.is_some() {
            return;
        }
        let follow = match host.seat {
            Seat::Away if !host.open_gate.opening => false,
            Seat::Beside(seat) => seat == handle,
            Seat::Away | Seat::Alone(_) => {
                handle.read(cx).is_ok_and(Desktop::notes_showing)
                    && (handle.is_active(cx) == Some(true)
                        || previous.is_none_or(|p| !p.read(cx).is_ok_and(Desktop::notes_showing)))
            }
        };
        if !follow || previous == Some(handle) {
            return;
        }
        detach_notes(previous, None, cx);
        if let Some(host) = cx.global_mut::<Self>().notes.as_mut() {
            host.player = Some(handle);
        }
        _ = handle.update(cx, |desktop, _, cx| desktop.link_notes(view, cx));
    }

    fn dock_notes(cx: &mut App) {
        let Some(player) = Self::notes_neighbor(cx) else {
            return Self::report_notes("先打开一个播放窗口", "Open a player window first", cx);
        };
        Self::dock_notes_at(player, cx);
    }

    fn dock_notes_at(player: WindowHandle<Desktop>, cx: &mut App) {
        if cx.global::<Self>().quitting || Self::notes_view(cx).is_none() {
            return;
        }
        if Self::notes_seat(cx) == Seat::Beside(player) {
            return;
        }
        match player.update(cx, |v, _, _| v.notes_fit()) {
            Ok(true) => {
                if Self::notes_seat(cx) != Seat::Away {
                    Self::vacate_notes(cx);
                }
                Self::seat_notes(player, cx);
            }
            Ok(false) => Self::report_notes(
                "播放窗口里开着文档，先把它关掉",
                "Close the document in the player first",
                cx,
            ),
            Err(_) => {}
        }
    }

    fn seat_notes(player: WindowHandle<Desktop>, cx: &mut App) {
        let Some(host) = cx.global_mut::<Self>().notes.as_mut() else {
            return;
        };
        host.open_gate.cancel();
        host.seat = Seat::Beside(player);
        let view = host.view.clone();
        _ = player.update(cx, |desktop, window, cx| {
            desktop.seat_notes(view.clone(), window, cx);
            raise(window);
            view.update(cx, |view, cx| view.show(true, window, cx));
        });
        Self::offer_notes(player, cx);
    }

    /// Moving the editor does not change the followed file, its clock or
    /// pending inserts. In particular a second player cannot take over just
    /// because the newly opened notes window has taken keyboard focus.
    fn undock_notes(player: WindowHandle<Desktop>, cx: &mut App) {
        let windows = cx.global_mut::<Self>();
        let Some(host) = windows.notes.as_mut() else {
            return;
        };
        if windows.quitting || host.seat != Seat::Beside(player) {
            return;
        }
        host.seat = Seat::Away;
        _ = player.update(cx, Desktop::unseat_notes);
        Self::open_notes_window(cx);
    }

    /// Take the view off the screen. It keeps its tabs and unsaved text.
    fn vacate_notes(cx: &mut App) {
        let Some(host) = cx.global_mut::<Self>().notes.as_mut() else {
            return;
        };
        host.open_gate.cancel();
        host.leaving.clear_refusal();
        host.refocus = false;
        let seat = std::mem::replace(&mut host.seat, Seat::Away);
        host.tucked = false;
        let fixed = std::mem::take(&mut host.fixed);
        let (player, view) = (host.player.take(), host.view.clone());
        if fixed {
            view.update(cx, |v, cx| v.set_fixed(false, cx));
        }
        match seat {
            Seat::Away => {}
            Seat::Alone(h) => {
                _ = h.update(cx, |_, w, cx| {
                    window_placement::remember_notes(w, cx);
                    w.remove_window();
                })
            }
            Seat::Beside(h) => _ = h.update(cx, |v, w, cx| v.unseat_notes(w, cx)),
        }
        detach_notes(player, Some(view), cx);
    }

    fn open_notes_window(cx: &mut App) {
        let Some(host) = cx.global_mut::<Self>().notes.as_mut() else {
            return;
        };
        let Some(generation) = host.open_gate.begin() else {
            return;
        };
        let (view, prefs) = (host.view.clone(), cx.global::<Self>().preferences.clone());
        let look = Self::notes_appearance(&prefs, cx);
        view.update(cx, |v, cx| v.set_appearance(look, cx));
        let beside = Self::notes_neighbor(cx).and_then(|player| {
            player
                .update(cx, |v, w, cx| v.beside_picture(620., w, cx))
                .ok()
                .flatten()
        });
        let mut options = window_placement::notes(beside, cx);
        if let Some(tb) = options.titlebar.as_mut() {
            tb.title = Some(look.label("笔记", "Notes").into());
        }
        let content = view.clone();
        let task = cx.open_window(options, move |window, cx| {
            window.on_window_should_close(cx, |window, cx| {
                let closed = window.window_handle().window_id();
                cx.defer(move |cx| {
                    if matches!(Self::notes_seat(cx), Seat::Alone(h) if h.window_id() == closed) {
                        Self::close_notes(cx);
                    }
                });
                false
            });
            cx.new(|cx| NotesWindow::new(content, window, cx))
        });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| Self::notes_window_opened(result.ok(), view, generation, cx));
        })
        .detach();
    }

    fn notes_window_opened(
        handle: Option<WindowHandle<NotesWindow>>,
        view: Entity<NotesView>,
        generation: u64,
        cx: &mut App,
    ) {
        let handle = handle.filter(|h| h.read(cx).is_ok());
        let windows = cx.global_mut::<Self>();
        let Some(host) = windows.notes.as_mut().and_then(|h| {
            (!windows.quitting && h.view == view && h.open_gate.finish(generation)).then_some(h)
        }) else {
            if let Some(h) = handle {
                _ = h.update(cx, |_, w, _| w.remove_window());
            }
            return Self::quit_if_idle(cx);
        };
        let Some(handle) = handle else {
            // Window creation failed. Keep queued inserts and return the same
            // view to its player when the document does not cover the column.
            if let Some(player) = Self::notes_neighbor(cx)
                && player.read(cx).is_ok_and(Desktop::notes_fit)
            {
                Self::seat_notes(player, cx);
                Self::report_notes(
                    "无法单独打开，笔记已放回右栏",
                    "Could not open a separate window. Notes are back in the column.",
                    cx,
                );
            } else {
                Self::quit_if_idle(cx);
            }
            return;
        };
        host.seat = Seat::Alone(handle);
        _ = handle.update(cx, |_, w, cx| {
            raise(w);
            view.update(cx, |view, cx| view.show(false, w, cx));
        });
        if let Some(player) = Self::notes_player(cx) {
            Self::offer_notes(player, cx);
        }
    }

    fn jump_from_notes(place: Place, spot: Spot, cx: &mut App) {
        if let Some(player) = Self::notes_neighbor(cx) {
            let alone = matches!(Self::notes_seat(cx), Seat::Alone(_));
            _ = player.update(cx, |v, w, cx| {
                if alone && !w.is_visible() {
                    raise(w);
                }
                v.jump_from_notes(place, spot, w, cx);
            });
            return;
        }
        if cx.global::<Self>().quitting {
            return;
        }
        if place.path.is_none() {
            return Self::report_notes("找不到这个文件", "This file is missing", cx);
        }
        if let Some(host) = &mut cx.global_mut::<Self>().notes {
            host.refocus = true;
        }
        let options = window_placement::initial(Mode::Normal, cx);
        Self::open(cx, options, Mode::Normal, None, move |root, w, cx| {
            root.update(cx, |v, cx| v.jump_from_notes(place, spot, w, cx));
        });
    }

    /// A player opened by a jump has just come to the front.
    pub(super) fn refocus_notes(cx: &mut App) {
        if let Some(host) = &mut cx.global_mut::<Self>().notes
            && std::mem::take(&mut host.refocus)
            && let Seat::Alone(handle) = host.seat
        {
            Self::raise_notes(handle, cx);
        }
    }

    pub(super) fn restyle_notes(prefs: &Preferences, cx: &mut App) {
        let Some(host) = &cx.global::<Self>().notes else {
            return;
        };
        if matches!(host.seat, Seat::Beside(_)) {
            return;
        }
        let (view, seat, look) = (
            host.view.clone(),
            host.seat,
            Self::notes_appearance(prefs, cx),
        );
        view.update(cx, |v, cx| v.set_appearance(look, cx));
        seat.with_window(cx, |w, _| w.set_window_title(look.label("笔记", "Notes")));
    }

    /// Wait up to `PATIENCE` for all text to be stored, then call `then`.
    fn after_store(cx: &mut App, then: impl FnOnce(bool, &mut App) + 'static) {
        let Some(view) = cx.global::<Self>().notes.as_ref().map(|h| h.view.clone()) else {
            return then(true, cx);
        };
        let (stored, late) = (
            view.update(cx, NotesView::flush),
            cx.background_executor().timer(PATIENCE),
        );
        cx.spawn(async move |cx| {
            let ok = matches!(
                futures::future::select(stored, late).await,
                futures::future::Either::Left((true, _))
            );
            drop(view);
            cx.update(|cx| then(ok, cx));
        })
        .detach();
    }

    fn close_notes(cx: &mut App) {
        if cx.global::<Self>().idle() {
            return Self::quit_if_idle(cx);
        }
        let Some(host) = cx.global::<Self>().notes.as_ref() else {
            return;
        };
        let (seat, original, generation) =
            (host.seat, host.view.entity_id(), host.open_gate.generation);
        let selection = match seat {
            Seat::Beside(player) => {
                let Ok(view) = player.read(cx) else { return };
                Some(view.tools.selection())
            }
            _ => None,
        };
        Self::after_store(cx, move |stored, cx| {
            // The same notes can still be docked behind a newly opened tab.
            // Neither a success nor a refusal belongs to that new selection.
            if selection.is_some_and(|tab| tab.upgrade().is_none()) {
                return;
            }
            if cx.global::<Self>().notes.as_ref().is_none_or(|host| {
                host.view.entity_id() != original
                    || host.seat != seat
                    || host.open_gate.generation != generation
            }) {
                return;
            }
            let beside = match seat {
                Seat::Beside(h) => Some(h),
                _ => None,
            };
            if !stored {
                if let Some(player) = beside {
                    _ = player.update(cx, |v, w, cx| {
                        v.open_tab(&Tab::Notes, w, cx);
                    });
                }
                Self::report_notes(
                    "部分笔记内容未能保存，笔记先不关",
                    "Some note content could not be saved. Notes will stay open",
                    cx,
                );
            } else {
                if let Some(player) = beside {
                    _ = player.update(cx, Desktop::fold_tools);
                }
                Self::vacate_notes(cx);
            }
        });
    }

    pub(super) fn notes_quitting(&self) -> bool {
        self.notes.as_ref().is_some_and(|h| h.leaving.quitting())
    }

    pub(super) fn notes_closing_window(&self, id: WindowId) -> bool {
        self.notes
            .as_ref()
            .is_some_and(|h| h.leaving.blocks_window(id))
    }

    /// Run `leave` once the text is stored. `false` when there is nothing to
    /// wait for and the caller may go on at once.
    pub(super) fn leave_notes(
        target: LeaveTarget,
        cx: &mut App,
        leave: impl FnOnce(&mut App) + 'static,
    ) -> bool {
        let w = cx.global_mut::<Self>();
        let Some(host) = (!w.quitting).then_some(w.notes.as_mut()).flatten() else {
            return false;
        };
        if host.leaving.request(target, Box::new(leave)) == LeaveStart::AlreadyWaiting {
            return true;
        }
        Self::after_store(cx, move |stored, cx| {
            let Some(version) = cx
                .global::<Self>()
                .notes
                .as_ref()
                .map(|host| host.view.read(cx).content_version())
            else {
                return;
            };
            let action = {
                let Some(host) = &mut cx.global_mut::<Self>().notes else {
                    return;
                };
                host.leaving.finish(stored, version)
            };
            if let Some(leave) = action {
                return leave(cx);
            }
            let Some(seat) = cx.global::<Self>().notes.as_ref().map(|h| h.seat) else {
                return;
            };
            match seat {
                Seat::Away => Self::open_notes_window(cx),
                Seat::Alone(handle) => Self::raise_notes(handle, cx),
                Seat::Beside(player) => {
                    _ = player.update(cx, |v, w, cx| {
                        v.open_tab(&Tab::Notes, w, cx);
                        raise(w);
                    });
                }
            }
            Self::report_notes(
                "部分笔记内容未能保存。再次关闭将放弃未保存的内容",
                "Some note content could not be saved. Closing again discards unsaved changes",
                cx,
            );
        });
        true
    }

    pub(super) fn quit_any(cx: &mut App) {
        match Self::preferred_desktop(cx, |_| true) {
            Some(player) => _ = player.update(cx, Desktop::request_quit),
            None => Self::quit_if_idle(cx),
        }
    }

    /// A window is gone. `true` when it was the one of the notes.
    pub(super) fn notes_closed(id: WindowId, cx: &mut App) -> bool {
        let Some(host) = &mut cx.global_mut::<Self>().notes else {
            return false;
        };
        let own = matches!(host.seat, Seat::Alone(h) if h.window_id() == id);
        if own || matches!(host.seat, Seat::Beside(h) if h.window_id() == id) {
            host.seat = Seat::Away;
        }
        if own {
            host.leaving.clear_refusal();
            host.refocus = false;
            let (player, view) = (host.player.take(), host.view.clone());
            detach_notes(player, Some(view), cx);
        } else if host.player.is_some_and(|p| p.window_id() == id) {
            (host.player, host.fixed) = (None, false);
            let (seat, view, tucked) = (
                host.seat,
                host.view.clone(),
                std::mem::take(&mut host.tucked),
            );
            view.update(cx, |v, cx| v.set_fixed(false, cx));
            if tucked
                && let Seat::Alone(h) = seat
                && let Ok(Some(own)) = h.update(cx, |_, w, _| native::Stacked::of(w))
            {
                cx.spawn(async move |_| own.show()).detach();
            }
            match (seat != Seat::Away)
                .then(|| Self::notes_player(cx))
                .flatten()
                .filter(|n| n.window_id() != id)
            {
                Some(next) => Self::offer_notes(next, cx),
                None => view.update(cx, |v, cx| v.set_media(None, cx)),
            }
        }
        own
    }

    pub(super) fn finish_notes(cx: &mut App) -> Option<Task<bool>> {
        let view = cx.global::<Self>().notes.as_ref()?.view.clone();
        let stored = view.update(cx, NotesView::flush);
        Self::vacate_notes(cx);
        cx.global_mut::<Self>().notes = None;
        Some(cx.spawn(async move |_| {
            let ok = stored.await;
            drop(view);
            ok
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    Nothing,
    Store,
    Foreign,
}

fn keep(owner: (u64, u64), current: Option<(u64, u64)>, text: &str) -> Keep {
    if text.trim().is_empty() {
        Keep::Nothing
    } else if current == Some(owner) {
        Keep::Store
    } else {
        Keep::Foreign
    }
}

impl Desktop {
    pub(in crate::ui) fn show_notes(
        &mut self,
        excerpt: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let in_view = self.tools.shows(&Tab::Notes);
        if self.notes.docked() && !in_view && !self.notes_covered() && excerpt.is_none() {
            return self.bring_notes(window, cx);
        }
        if let Some(handle) = window.window_handle().downcast::<Self>() {
            cx.defer(move |cx| Windows::open_notes(handle, excerpt, cx));
        }
    }

    /// The notes come to this window, from wherever they are.
    pub(in crate::ui) fn bring_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.takes_notes(cx) {
            return;
        }
        if self.notes.docked() {
            self.open_tab(&Tab::Notes, window, cx);
            self.focus_notes(cx);
        } else if let Some(handle) = window.window_handle().downcast::<Self>() {
            cx.defer(move |cx| Windows::dock_notes_at(handle, cx));
        }
    }

    pub(in crate::ui) fn pop_out_notes(cx: &mut Context<Self>) {
        let owner = cx.entity_id();
        cx.defer(move |cx| {
            if let Some(player) = Windows::docked_for(owner, cx)
                && player
                    .read(cx)
                    .is_ok_and(|view| view.notes_available() && view.tools.shows(&Tab::Notes))
            {
                Windows::undock_notes(player, cx);
            }
        });
    }

    fn focus_notes(&self, cx: &mut Context<Self>) {
        let owner = cx.entity_id();
        cx.defer(move |cx| {
            if let Some(handle) = Windows::docked_for(owner, cx)
                && let Some(host) = cx.global::<Windows>().notes.as_ref()
                && handle.read(cx).is_ok_and(|v| v.tools.shows(&Tab::Notes))
            {
                let view = host.view.clone();
                _ = handle.update(cx, |_, w, cx| view.update(cx, |v, cx| v.show(true, w, cx)));
            }
        });
    }

    pub(in crate::ui) fn close_notes(&self, cx: &mut Context<Self>) {
        if self.notes.docked() {
            let owner = cx.entity_id();
            let selection = self.tools.selection();
            cx.defer(move |cx| {
                if selection.upgrade().is_some() && Windows::docked_for(owner, cx).is_some() {
                    Windows::close_notes(cx);
                }
            });
        }
    }

    /// The notes are in a window of their own, or about to be.
    pub(in crate::ui) fn notes_apart(cx: &App) -> bool {
        cx.try_global::<Windows>()
            .and_then(|windows| windows.notes.as_ref())
            .is_some_and(|host| matches!(host.seat, Seat::Alone(_)) || host.open_gate.opening)
    }

    pub(in crate::ui) fn observe_notes_window(window: &Window, cx: &mut Context<Self>) {
        let mut apart = Self::notes_apart(cx);
        cx.observe_global_in::<Windows>(window, move |view, _, cx| {
            let next = Self::notes_apart(cx);
            if next != apart {
                apart = next;
                if view.notes_available() {
                    cx.notify();
                }
            }
        })
        .detach();
    }

    pub(in crate::ui) fn lead_notes(&self, window: &Window, cx: &mut Context<Self>) {
        if window.is_window_active() {
            self.offer_to_notes(window, cx);
        }
        if let Some(handle) = window.window_handle().downcast::<Self>()
            && cx.has_global::<Windows>()
        {
            cx.defer(move |cx| Windows::stack_notes(handle, cx));
        }
    }

    pub(in crate::ui) fn notify_notes(
        &self,
        text: &'static str,
        warn: bool,
        cx: &mut Context<Self>,
    ) {
        let tone = [kit::BannerTone::Info, kit::BannerTone::Danger][usize::from(warn)];
        cx.defer(move |cx| Windows::with_notes_view(cx, |v, cx| v.say(text, tone, cx)));
    }

    pub(in crate::ui) fn hand_to_notes(&self, piece: Piece, cx: &mut Context<Self>) {
        cx.defer(move |cx| Windows::hand_to_notes(piece, cx));
    }

    pub(in crate::ui) fn refresh_note_history(&self, cx: &mut Context<Self>) {
        let Some(owner) = self.note_owner() else {
            return;
        };
        cx.defer(move |cx| {
            if let Some(view) = cx
                .try_global::<Windows>()
                .filter(|windows| windows.note_owner() == Some(owner))
                .and_then(|windows| windows.notes.as_ref())
                .filter(|host| host.owner == owner)
                .map(|host| host.view.clone())
            {
                view.update(cx, NotesView::refresh_history);
            }
        });
    }

    pub(in crate::ui) fn store_note_text(
        owner: (u64, u64),
        text: String,
        cx: &mut App,
    ) -> Option<bool> {
        match keep(owner, cx.global::<Windows>().note_owner(), &text) {
            Keep::Nothing => None,
            Keep::Foreign => Some(false),
            Keep::Store => Some(Windows::notes_view(cx).is_some_and(|view| {
                view.update(cx, |v, cx| v.keep(text, cx));
                true
            })),
        }
    }

    pub(in crate::ui) fn offer_to_notes(&self, window: &Window, cx: &mut Context<Self>) {
        let open = cx
            .try_global::<Windows>()
            .and_then(|w| w.notes.as_ref())
            .is_some_and(|h| h.seat != Seat::Away || h.open_gate.opening);
        if open
            && !self.notes.followed()
            && self.notes_showing()
            && let Some(handle) = window.window_handle().downcast::<Self>()
        {
            cx.defer(move |cx| Windows::offer_notes(handle, cx));
        }
    }

    pub(in crate::ui) fn close_after_notes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(handle) = self
            .notes
            .docked()
            .then(|| window.window_handle().downcast::<Self>())
            .flatten()
        else {
            return false;
        };
        let waits = Windows::leave_notes(
            super::notes::LeaveTarget::Window(handle.window_id()),
            cx,
            move |cx| {
                if Windows::notes_seat(cx) == Seat::Beside(handle) {
                    Windows::vacate_notes(cx);
                }
                _ = handle.update(cx, Self::request_close);
            },
        );
        if !waits {
            self.unseat_notes(window, cx);
        }
        waits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    #[test]
    fn the_last_player_remains_preferred_while_the_notes_have_focus() {
        let first = WindowId::from(1u64);
        let second = WindowId::from(2u64);
        let notes = WindowId::from(3u64);
        let select = super::super::select_preferred_window_id;
        for candidates in [
            [(first, true), (second, true)],
            [(second, true), (first, true)],
        ] {
            assert_eq!(select(Some(notes), Some(second), &candidates), Some(second));
            assert_eq!(select(Some(first), Some(second), &candidates), Some(first));
        }
        assert_eq!(
            select(Some(notes), Some(second), &[(first, true)]),
            Some(first)
        );
        assert_eq!(select(Some(notes), Some(second), &[]), None);
    }

    #[test]
    fn quitting_waits_for_text_and_gives_it_up_only_when_asked_twice() {
        let mut leaving = Leaving::<&'static str>::default();
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-1"),
            LeaveStart::Started
        );
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-dup"),
            LeaveStart::AlreadyWaiting
        );
        assert!(leaving.quitting());
        assert_eq!(leaving.finish(true, 1), Some("quit-1"));
        assert!(!leaving.quitting());

        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-2"),
            LeaveStart::Started
        );
        assert_eq!(leaving.finish(false, 1), None);
        // Stored after all: a later failure has to warn again.
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-3"),
            LeaveStart::Started
        );
        assert_eq!(leaving.finish(true, 1), Some("quit-3"));
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-4"),
            LeaveStart::Started
        );
        assert_eq!(leaving.finish(false, 1), None);
        // Immediate retry on the exact same unstored state discards on purpose.
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-5"),
            LeaveStart::Started
        );
        assert_eq!(leaving.finish(false, 1), Some("quit-5"));
        // Normal control: after leaving, a subsequent failure warns again.
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-6"),
            LeaveStart::Started
        );
        assert_eq!(leaving.finish(false, 1), None);
    }

    #[test]
    fn further_edits_or_closing_notes_invalidate_a_prior_leave_refusal() {
        // Path 1: refuse at content version 1, user edits further (version 2),
        // next close fails -> MUST refuse again and never reuse stale discard decision.
        let mut leaving = Leaving::<&'static str>::default();
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-1"),
            LeaveStart::Started
        );
        assert_eq!(
            leaving.finish(false, 1),
            None,
            "first failed close is refused"
        );
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-2"),
            LeaveStart::Started
        );
        assert_eq!(
            leaving.finish(false, 2),
            None,
            "further edits invalidate the prior refusal"
        );
        // Closing again without further edits at version 2 discards on purpose.
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-3"),
            LeaveStart::Started
        );
        assert_eq!(leaving.finish(false, 2), Some("quit-3"));

        // Path 2: refuse at version 3, user resolves and closes notes (vacate_notes
        // clears refusal), later failure in the same session MUST warn again.
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-4"),
            LeaveStart::Started
        );
        assert_eq!(leaving.finish(false, 3), None);
        leaving.clear_refusal();
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-5"),
            LeaveStart::Started
        );
        assert_eq!(
            leaving.finish(false, 3),
            None,
            "clearing refusal on vacate_notes/close_notes prevents stale discard"
        );
    }

    #[test]
    fn global_quit_upgrades_pending_window_close_and_refusal_restores_window_eligibility() {
        let w1 = WindowId::from(10u64);
        let w2 = WindowId::from(20u64);
        let mut leaving = Leaving::<&'static str>::default();

        // Closing W1 blocks only W1, not W2 or global forwarding.
        assert_eq!(
            leaving.request(LeaveTarget::Window(w1), "close-w1"),
            LeaveStart::Started
        );
        assert!(!leaving.quitting());
        assert!(leaving.blocks_window(w1));
        assert!(!leaving.blocks_window(w2));

        // IR-097: Cmd+Q arriving while W1 is flushing upgrades the pending callback to Quit
        // and immediately blocks forwarding/opens across all windows.
        assert_eq!(
            leaving.request(LeaveTarget::Quit, "quit-all"),
            LeaveStart::AlreadyWaiting
        );
        assert!(leaving.quitting());
        assert!(leaving.blocks_window(w1));
        assert!(leaving.blocks_window(w2));

        // A later single-window close never downgrades a pending Quit.
        assert_eq!(
            leaving.request(LeaveTarget::Window(w1), "close-w1-late"),
            LeaveStart::AlreadyWaiting
        );
        assert!(leaving.quitting());
        assert_eq!(leaving.finish(true, 1), Some("quit-all"));
        assert!(!leaving.quitting() && !leaving.blocks_window(w1));

        // IR-003 refusal control: when close/quit is refused, blocking clears immediately
        // so subsequent forwards resume normally.
        assert_eq!(
            leaving.request(LeaveTarget::Window(w1), "close-w1-2"),
            LeaveStart::Started
        );
        assert!(leaving.blocks_window(w1));
        assert_eq!(leaving.finish(false, 2), None);
        assert!(!leaving.quitting() && !leaving.blocks_window(w1));
    }

    #[test]
    fn notes_count_as_hidden_once_a_good_part_of_them_is() {
        let at = |x: f32, w: f32| Bounds::new(point(px(x), px(0.)), size(px(w), px(400.)));
        let notes = at(1000., 800.);
        assert!(!hides(at(0., 1000.), notes));
        assert!(!hides(at(0., 1150.), notes));
        assert!(hides(at(0., 1300.), notes));
        assert!(hides(at(900., 1000.), notes));
    }

    #[test]
    fn left_behind_text_stays_with_its_own_profile() {
        assert_eq!(keep((1, 2), Some((1, 2)), " \n "), Keep::Nothing);
        assert_eq!(keep((1, 2), Some((1, 2)), "记了一半"), Keep::Store);
        assert_eq!(keep((1, 2), Some((1, 3)), "记了一半"), Keep::Foreign);
        assert_eq!(keep((1, 2), None, "记了一半"), Keep::Foreign);
    }

    #[test]
    fn a_cancelled_window_open_cannot_clobber_a_later_seat() {
        let mut gate = OpenGate::default();
        let first = gate.begin().expect("first open begins");
        assert_eq!(
            gate.begin(),
            None,
            "duplicate open while opening is ignored"
        );
        gate.cancel();
        assert!(!gate.finish(first), "cancelled open must be rejected");
        let second = gate.begin().expect("next open begins after cancel");
        assert!(
            !gate.finish(first),
            "stale generation never closes newer open"
        );
        assert!(gate.finish(second));
        assert!(!gate.finish(second), "generation completes once");
    }
}
