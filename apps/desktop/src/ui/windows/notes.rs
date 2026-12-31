//! One set of notes for the profile, and the one place where it is shown.
//! The view outlives every move, so tabs and undo history stay with it.
use super::{Windows, window_placement};
use crate::{
    platform,
    startup::Mode,
    ui::{
        Desktop, kit,
        notes::{NotesEvent, NotesView, NotesWindow, Piece, Place, Spot},
    },
};
use gpui::{
    App, AppContext, Context, Entity, Subscription, Task, Window, WindowBounds, WindowHandle,
    WindowId, px, size,
};
use iris_app::Phase;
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

pub(super) struct Host {
    view: Entity<NotesView>,
    /// Profile and session. Another one never sees these notes.
    owner: (u64, u64),
    seat: Seat,
    /// The player whose file and clock the notes follow.
    player: Option<WindowHandle<Desktop>>,
    opening: bool,
    /// Pieces for the caret that arrived before the window did.
    waiting: Vec<Piece>,
    /// The window being opened by a jump must not keep the focus.
    refocus: bool,
    leaving: Leaving,
    _events: Subscription,
    _keys: Subscription,
}

/// Quitting waits for the text. When storing fails the first attempt is
/// refused with a reason, and a second one gives the text up on purpose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Leaving {
    waiting: bool,
    refused: bool,
}

impl Leaving {
    /// Only one attempt waits at a time.
    fn begin(&mut self) -> bool {
        !std::mem::replace(&mut self.waiting, true)
    }

    fn may_leave(&mut self, stored: bool) -> bool {
        self.waiting = false;
        let leave = stored || self.refused;
        self.refused = !leave;
        leave
    }
}

fn raise(window: &mut Window) {
    #[cfg(windows)]
    platform::request_foreground(window);
    #[cfg(not(windows))]
    window.activate_window();
}

fn title(english: bool) -> &'static str {
    if english { "Notes" } else { "笔记" }
}

impl Windows {
    fn note_owner(&self) -> Option<(u64, u64)> {
        let client = self.profile.as_ref()?;
        Some((client.profile_id(), client.session_id()))
    }

    /// The view of the current profile, made on first use.
    fn notes_view(cx: &mut App) -> Option<Entity<NotesView>> {
        let windows = cx.global::<Self>();
        let owner = windows.note_owner()?;
        if let Some(host) = windows.notes.as_ref().filter(|host| host.owner == owner) {
            return Some(host.view.clone());
        }
        let client = windows.profile.clone()?;
        let prefs = windows.preferences.clone();
        Self::vacate_notes(cx);
        let look = super::apply_appearance(kit::install_fonts(cx), &prefs);
        let view = cx.new(|cx| NotesView::new(client, look, cx));
        let events = cx.subscribe(&view, |_, event, cx| Self::notes_event(event.clone(), cx));
        // The window of the notes belongs to no player that could quit for it.
        let keys = cx.observe_keystrokes(|event, window, cx| {
            let stroke = &event.keystroke;
            if stroke.key == "q"
                && stroke.modifiers == gpui::Modifiers::secondary_key(cx)
                && window.window_handle().downcast::<NotesWindow>().is_some()
            {
                cx.defer(Self::quit_any);
            }
        });
        cx.global_mut::<Self>().notes = Some(Host {
            view: view.clone(),
            owner,
            seat: Seat::Away,
            player: None,
            opening: false,
            waiting: Vec::new(),
            refocus: false,
            leaving: Leaving::default(),
            _events: events,
            _keys: keys,
        });
        Some(view)
    }

    fn notes_seat(cx: &App) -> Seat {
        cx.global::<Self>()
            .notes
            .as_ref()
            .map_or(Seat::Away, |host| host.seat)
    }

    fn notes_event(event: NotesEvent, cx: &mut App) {
        match event {
            NotesEvent::Jump(place, spot) => Self::jump_from_notes(place, spot, cx),
            NotesEvent::Insert(kind) => {
                let Some(player) = Self::notes_player(cx) else {
                    return Self::report_notes(
                        "先打开一个视频、音频或图片",
                        "Open a video, a song or a photo first",
                        cx,
                    );
                };
                let _ = player.update(cx, |view, window, cx| {
                    view.capture_note(kind, window, cx);
                    // The next click belongs on the photo.
                    if view.photo.picking() {
                        raise(window);
                    }
                });
            }
            NotesEvent::Begin => {
                if let Some(player) = Self::notes_player(cx) {
                    let _ = player.update(cx, |view, _, cx| view.begin_note(cx));
                }
            }
            NotesEvent::Dock => Self::dock_notes(cx),
            NotesEvent::PopOut => {
                Self::vacate_notes(cx);
                Self::open_notes_window(cx);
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
        let covered = |handle: WindowHandle<Desktop>, cx: &App| {
            handle.read(cx).is_ok_and(Desktop::notes_covered)
        };
        match Self::notes_seat(cx) {
            Seat::Alone(handle) => {
                let _ = handle.update(cx, |_, window, _| raise(window));
            }
            Seat::Beside(handle) if covered(handle, cx) => {
                Self::vacate_notes(cx);
                Self::open_notes_window(cx);
            }
            Seat::Beside(handle) if handle == from && excerpt.is_none() => {
                return Self::close_notes(cx);
            }
            Seat::Beside(handle) => {
                let _ = handle.update(cx, |_, window, cx| {
                    raise(window);
                    view.update(cx, |view, cx| view.show(true, window, cx));
                });
            }
            Seat::Away => {
                let fits = from
                    .update(cx, |view, window, _| view.notes_fit(window))
                    .unwrap_or(false);
                if fits {
                    Self::seat_notes(from, cx);
                } else {
                    Self::open_notes_window(cx);
                }
            }
        }
        Self::offer_notes(from, cx);
        if let Some(excerpt) = excerpt {
            Self::hand_to_notes(Piece::Excerpt(excerpt), cx);
        }
    }

    fn hand_to_notes(piece: Piece, cx: &mut App) {
        let Some(host) = cx.global_mut::<Self>().notes.as_mut() else {
            return;
        };
        let view = host.view.clone();
        match host.seat {
            Seat::Alone(handle) => {
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| piece.put(view, window, cx));
                });
            }
            Seat::Beside(handle) => {
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| piece.put(view, window, cx));
                });
            }
            Seat::Away if host.opening => host.waiting.push(piece),
            Seat::Away => {}
        }
    }

    fn report_notes(zh: &'static str, en: &'static str, cx: &mut App) {
        let windows = cx.global::<Self>();
        let english = super::preferences::resolved_english(&windows.preferences.language);
        if let Some(host) = &windows.notes {
            let view = host.view.clone();
            view.update(cx, |view, cx| {
                view.report(if english { en } else { zh }, cx);
            });
        }
    }

    /// The followed player, or any ordinary window that shows something.
    fn notes_player(cx: &App) -> Option<WindowHandle<Desktop>> {
        let shows =
            |handle: &WindowHandle<Desktop>| handle.read(cx).is_ok_and(Desktop::notes_showing);
        let host = cx.global::<Self>().notes.as_ref()?;
        if let Seat::Beside(handle) = host.seat {
            return Some(handle);
        }
        host.player.filter(shows).or_else(|| {
            cx.windows()
                .into_iter()
                .filter_map(|handle| handle.downcast::<Desktop>())
                .find(shows)
        })
    }

    /// An ordinary player window, playing or not.
    fn notes_neighbor(cx: &App) -> Option<WindowHandle<Desktop>> {
        Self::notes_player(cx).or_else(|| {
            cx.windows()
                .into_iter()
                .filter_map(|handle| handle.downcast::<Desktop>())
                .find(|handle| {
                    handle.read(cx).is_ok_and(|view| {
                        view.mode == Mode::Normal
                            && view.reference.is_none()
                            && view.profile.is_some()
                            && view.player.phase() != Phase::Closed
                    })
                })
        })
    }

    /// Follow this player if it is the one last used, or the only one.
    /// Docked notes always follow the window they sit in.
    fn offer_notes(handle: WindowHandle<Desktop>, cx: &mut App) {
        let Some(host) = cx.global::<Self>().notes.as_ref() else {
            return;
        };
        let (previous, view) = (host.player, host.view.clone());
        let follow = match host.seat {
            Seat::Away if !host.opening => false,
            Seat::Beside(seat) => seat == handle,
            Seat::Away | Seat::Alone(_) => {
                handle.read(cx).is_ok_and(Desktop::notes_showing)
                    && (handle.is_active(cx) == Some(true)
                        || previous.is_none_or(|player| {
                            !player.read(cx).is_ok_and(Desktop::notes_showing)
                        }))
            }
        };
        if !follow || previous == Some(handle) {
            return;
        }
        if let Some(previous) = previous {
            let _ = previous.update(cx, |view, _, cx| view.unlink_notes(cx));
        }
        if let Some(host) = cx.global_mut::<Self>().notes.as_mut() {
            host.player = Some(handle);
        }
        let _ = handle.update(cx, |desktop, _, cx| desktop.link_notes(view, cx));
    }

    fn dock_notes(cx: &mut App) {
        let Some(player) = Self::notes_neighbor(cx) else {
            return Self::report_notes("先打开一个播放窗口", "Open a player window first", cx);
        };
        if Self::notes_seat(cx) == Seat::Beside(player) {
            return;
        }
        let Ok(fits) = player.update(cx, |view, window, _| view.notes_fit(window)) else {
            return;
        };
        if !fits {
            return Self::report_notes(
                "先在播放窗口里打开文件，并把窗口拉宽一些",
                "Open a file in the player and make its window wider",
                cx,
            );
        }
        Self::vacate_notes(cx);
        Self::seat_notes(player, cx);
    }

    fn seat_notes(player: WindowHandle<Desktop>, cx: &mut App) {
        let Some(host) = cx.global_mut::<Self>().notes.as_mut() else {
            return;
        };
        host.seat = Seat::Beside(player);
        let view = host.view.clone();
        let _ = player.update(cx, |desktop, window, cx| {
            desktop.seat_notes(view.clone(), cx);
            raise(window);
            view.update(cx, |view, cx| view.show(true, window, cx));
        });
        Self::offer_notes(player, cx);
    }

    /// Take the view off the screen. It keeps its tabs and unsaved text.
    fn vacate_notes(cx: &mut App) {
        let Some(host) = cx.global_mut::<Self>().notes.as_mut() else {
            return;
        };
        let seat = std::mem::replace(&mut host.seat, Seat::Away);
        let player = host.player.take();
        match seat {
            Seat::Away => {}
            Seat::Alone(handle) => {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            Seat::Beside(handle) => {
                let _ = handle.update(cx, |view, window, cx| view.unseat_notes(window, cx));
            }
        }
        if let Some(player) = player {
            let _ = player.update(cx, |view, _, cx| view.unlink_notes(cx));
        }
    }

    fn open_notes_window(cx: &mut App) {
        let windows = cx.global_mut::<Self>();
        let english = super::preferences::resolved_english(&windows.preferences.language);
        let Some(host) = windows.notes.as_mut() else {
            return;
        };
        if std::mem::replace(&mut host.opening, true) {
            return;
        }
        let view = host.view.clone();
        let look = super::apply_appearance(
            kit::install_fonts(cx),
            &cx.global::<Self>().preferences.clone(),
        );
        // Docked notes wore the colors of that window.
        view.update(cx, |view, cx| view.set_appearance(look, cx));
        let mut options = platform::options(cx);
        options.window_bounds = Some(WindowBounds::centered(None, size(px(1180.), px(760.)), cx));
        options.window_min_size = Some(size(px(560.), px(400.)));
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some(title(english).into());
        }
        let content = view.clone();
        let task = cx.open_window(options, move |window, cx| {
            window.on_window_should_close(cx, |_, cx| {
                cx.defer(Self::close_notes);
                false
            });
            cx.new(|cx| NotesWindow::new(content, cx))
        });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| Self::notes_window_opened(result.ok(), view, cx));
        })
        .detach();
    }

    fn notes_window_opened(
        handle: Option<WindowHandle<NotesWindow>>,
        view: Entity<NotesView>,
        cx: &mut App,
    ) {
        let windows = cx.global_mut::<Self>();
        let quitting = windows.quitting;
        let host = windows.notes.as_mut().filter(|host| host.view == view);
        let Some((handle, host)) = handle.zip(host).filter(|_| !quitting) else {
            if let Some(host) = &mut cx.global_mut::<Self>().notes {
                host.opening = false;
                host.waiting.clear();
            }
            if let Some(handle) = handle {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            return Self::quit_if_idle(cx);
        };
        host.opening = false;
        host.seat = Seat::Alone(handle);
        let waiting = std::mem::take(&mut host.waiting);
        let _ = handle.update(cx, |_, window, cx| {
            raise(window);
            view.update(cx, |view, cx| {
                view.show(false, window, cx);
                for piece in waiting {
                    piece.put(view, window, cx);
                }
            });
        });
        if let Some(player) = Self::notes_player(cx) {
            Self::offer_notes(player, cx);
        }
    }

    fn jump_from_notes(place: Place, spot: Spot, cx: &mut App) {
        if let Some(player) = Self::notes_neighbor(cx) {
            let alone = matches!(Self::notes_seat(cx), Seat::Alone(_));
            let _ = player.update(cx, |view, window, cx| {
                // The answer has to reach the notes that asked.
                if alone && !window.is_visible() {
                    raise(window);
                }
                view.jump_from_notes(place, spot, window, cx);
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
        Self::open(cx, options, Mode::Normal, None, move |root, window, cx| {
            root.update(cx, |view, cx| {
                view.jump_from_notes(place, spot, window, cx);
            });
        });
    }

    /// A player opened by a jump has just come to the front.
    pub(super) fn refocus_notes(cx: &mut App) {
        let Some(host) = &mut cx.global_mut::<Self>().notes else {
            return;
        };
        if std::mem::take(&mut host.refocus)
            && let Seat::Alone(handle) = host.seat
        {
            let _ = handle.update(cx, |_, window, _| raise(window));
        }
    }

    pub(super) fn restyle_notes(prefs: &Preferences, cx: &mut App) {
        let Some(host) = &cx.global::<Self>().notes else {
            return;
        };
        let (view, seat) = (host.view.clone(), host.seat);
        // A player dresses docked notes itself, with its plugin colors.
        if matches!(seat, Seat::Beside(_)) {
            return;
        }
        let look = super::apply_appearance(kit::install_fonts(cx), prefs);
        view.update(cx, |view, cx| view.set_appearance(look, cx));
        if let Seat::Alone(handle) = seat {
            let _ = handle.update(cx, |_, window, _| {
                window.set_window_title(title(look.english()));
            });
        }
    }

    /// Whether all text is stored, answered within a bounded time.
    fn store_notes(cx: &mut App) -> Task<bool> {
        let Some(host) = &cx.global::<Self>().notes else {
            return Task::ready(true);
        };
        let view = host.view.clone();
        let stored = view.update(cx, NotesView::flush);
        let late = cx.background_executor().timer(PATIENCE);
        cx.spawn(async move |_| {
            let result = futures::future::select(stored, late).await;
            drop(view);
            matches!(result, futures::future::Either::Left((true, _)))
        })
    }

    fn close_notes(cx: &mut App) {
        let windows = cx.global::<Self>();
        if windows.idle() {
            return Self::quit_if_idle(cx);
        }
        let seat = Self::notes_seat(cx);
        let stored = Self::store_notes(cx);
        cx.spawn(async move |cx| {
            let stored = stored.await;
            cx.update(|cx| {
                if !stored {
                    Self::report_notes(
                        "有文字没能保存，笔记先不关",
                        "Some text could not be saved, so notes stay open",
                        cx,
                    );
                } else if Self::notes_seat(cx) == seat {
                    Self::vacate_notes(cx);
                }
            });
        })
        .detach();
    }

    /// Run `leave` once the text is stored. `false` when there is nothing to
    /// wait for and the caller may go on at once.
    pub(super) fn leave_notes(cx: &mut App, leave: impl FnOnce(&mut App) + 'static) -> bool {
        let windows = cx.global_mut::<Self>();
        if windows.quitting {
            return false;
        }
        let Some(host) = &mut windows.notes else {
            return false;
        };
        if !host.leaving.begin() {
            return true;
        }
        let stored = Self::store_notes(cx);
        cx.spawn(async move |cx| {
            let stored = stored.await;
            cx.update(|cx| {
                let Some(host) = &mut cx.global_mut::<Self>().notes else {
                    return leave(cx);
                };
                if host.leaving.may_leave(stored) {
                    return leave(cx);
                }
                // Show the text that would be lost, wherever it was.
                match host.seat {
                    Seat::Alone(handle) => {
                        let _ = handle.update(cx, |_, window, _| raise(window));
                    }
                    Seat::Beside(handle) => {
                        let _ = handle.update(cx, |_, window, _| raise(window));
                    }
                    Seat::Away => Self::open_notes_window(cx),
                }
                Self::report_notes(
                    "有文字没能保存。再关一次会放弃这些文字",
                    "Some text could not be saved. Closing again discards it",
                    cx,
                );
            });
        })
        .detach();
        true
    }

    /// Quit from outside a player window.
    pub(super) fn quit_any(cx: &mut App) {
        let player = cx
            .windows()
            .into_iter()
            .find_map(|handle| handle.downcast::<Desktop>());
        match player {
            Some(player) => {
                let _ = player.update(cx, Desktop::request_quit);
            }
            None => Self::quit_if_idle(cx),
        }
    }

    /// A window is gone. `true` when it was the one of the notes.
    pub(super) fn notes_closed(id: WindowId, cx: &mut App) -> bool {
        let Some(host) = &mut cx.global_mut::<Self>().notes else {
            return false;
        };
        let own = matches!(host.seat, Seat::Alone(handle) if handle.window_id() == id);
        if own || matches!(host.seat, Seat::Beside(handle) if handle.window_id() == id) {
            host.seat = Seat::Away;
        }
        if own {
            if let Some(player) = host.player.take() {
                let _ = player.update(cx, |view, _, cx| view.unlink_notes(cx));
            }
        } else if host.player.is_some_and(|player| player.window_id() == id) {
            host.player = None;
            if let Some(next) = Self::notes_player(cx) {
                Self::offer_notes(next, cx);
            }
        }
        own
    }

    /// The process ends. The caller awaits the task before closing the profile.
    pub(super) fn finish_notes(cx: &mut App) -> Option<Task<bool>> {
        let view = cx.global::<Self>().notes.as_ref()?.view.clone();
        let stored = view.update(cx, NotesView::flush);
        Self::vacate_notes(cx);
        cx.global_mut::<Self>().notes = None;
        Some(cx.spawn(async move |_| {
            let stored = stored.await;
            drop(view);
            stored
        }))
    }
}

/// What happens to text that a plugin's draft leaves behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    Nothing,
    Store,
    /// It was written for a profile that is not open here.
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
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = window.window_handle().downcast::<Self>() {
            cx.defer(move |cx| Windows::open_notes(handle, excerpt, cx));
        }
    }

    /// The answer to something the notes asked for. This window need not be
    /// the followed one yet.
    pub(in crate::ui) fn report_to_notes(&self, text: &'static str, cx: &mut Context<Self>) {
        cx.defer(move |cx| {
            if let Some(host) = &cx.global::<Windows>().notes {
                let view = host.view.clone();
                view.update(cx, |view, cx| view.report(text, cx));
            }
        });
    }

    pub(in crate::ui) fn inform_notes(&self, text: &'static str, cx: &mut Context<Self>) {
        cx.defer(move |cx| {
            if let Some(host) = &cx.global::<Windows>().notes {
                let view = host.view.clone();
                view.update(cx, |view, cx| view.inform(text, cx));
            }
        });
    }

    pub(in crate::ui) fn hand_to_notes(&self, piece: Piece, cx: &mut Context<Self>) {
        cx.defer(move |cx| Windows::hand_to_notes(piece, cx));
    }

    /// Text goes to the shared view at once, also while everything is being
    /// closed. The last flush before the profile closes then stores it.
    pub(in crate::ui) fn store_note_text(
        owner: (u64, u64),
        text: String,
        cx: &mut App,
    ) -> Option<bool> {
        match keep(owner, cx.global::<Windows>().note_owner(), &text) {
            Keep::Nothing => None,
            Keep::Foreign => Some(false),
            Keep::Store => Some(Windows::notes_view(cx).is_some_and(|view| {
                view.update(cx, |view, cx| view.keep(text, cx));
                true
            })),
        }
    }

    /// This window was activated or shows something new.
    pub(in crate::ui) fn offer_to_notes(&self, window: &Window, cx: &mut Context<Self>) {
        let open = cx
            .try_global::<Windows>()
            .and_then(|windows| windows.notes.as_ref())
            .is_some_and(|host| host.seat != Seat::Away || host.opening);
        if open
            && !self.notes.followed()
            && self.notes_showing()
            && let Some(handle) = window.window_handle().downcast::<Self>()
        {
            cx.defer(move |cx| Windows::offer_notes(handle, cx));
        }
    }

    /// Closing waits until the notes beside this player are stored.
    pub(in crate::ui) fn close_after_notes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.notes.docked() {
            return false;
        }
        let Some(handle) = window.window_handle().downcast::<Self>() else {
            return false;
        };
        let waits = Windows::leave_notes(cx, move |cx| {
            Windows::vacate_notes(cx);
            let _ = handle.update(cx, Self::request_close);
        });
        if !waits {
            // Quitting has stored the text already and does so once more.
            self.unseat_notes(window, cx);
        }
        waits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quitting_waits_for_text_and_gives_it_up_only_when_asked_twice() {
        let mut leaving = Leaving::default();
        assert!(leaving.begin());
        assert!(!leaving.begin());
        assert!(leaving.may_leave(true));

        assert!(leaving.begin());
        assert!(!leaving.may_leave(false));
        // Stored after all: a later failure has to warn again.
        assert!(leaving.begin());
        assert!(leaving.may_leave(true));
        assert!(leaving.begin());
        assert!(!leaving.may_leave(false));
        assert!(leaving.begin());
        assert!(leaving.may_leave(false));
    }

    #[test]
    fn left_behind_text_stays_with_its_own_profile() {
        assert_eq!(keep((1, 2), Some((1, 2)), "草稿"), Keep::Store);
        assert_eq!(keep((1, 2), Some((1, 3)), "草稿"), Keep::Foreign);
        assert_eq!(keep((1, 2), None, "草稿"), Keep::Foreign);
        assert_eq!(keep((1, 2), Some((1, 2)), " \n"), Keep::Nothing);
    }
}
