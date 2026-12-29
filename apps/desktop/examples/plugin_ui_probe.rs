//! Fixed M0-6a experiment. Only the probe driver executes the synthetic authors'
//! scripts. This separate executable accepts a validated layout, never code.
#[cfg(target_os = "macos")]
#[path = "../src/ui/controls/command_button.rs"]
mod command_button;
#[cfg(target_os = "macos")]
#[path = "../src/platform/macos_probe.rs"]
mod macos_probe;

#[cfg(not(target_os = "macos"))]
fn main() -> Result<(), &'static str> {
    Err("this native probe needs macOS")
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), &'static str> {
    native::run()
}

#[cfg(target_os = "macos")]
mod native {
    use super::{command_button::command_button, macos_probe as ax};
    use gpui::{
        App, Application, Context, Entity, FocusHandle, KeyDownEvent, QuitMode, SharedString,
        WeakFocusHandle, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
    };
    use iris_app::{
        Player, State,
        resume::{ContentId, ContentRevision, Markers, MediaKey, ProfileId, Target},
    };
    use iris_plugin_host::ProfileMode;
    use std::{
        cell::Cell,
        io::{BufRead, Read, Write},
        rc::{Rc, Weak},
        time::{Duration, Instant},
    };

    #[derive(Clone, Copy, PartialEq)]
    enum Slot {
        Close,
        Restore,
        Mark,
    }

    #[derive(Clone, Copy)]
    enum Delay {
        Revoke,
        Regrant,
        Remount,
        Unmount,
    }

    struct Sample {
        layout: Vec<Slot>,
        label: SharedString,
        command: String,
        script: Option<String>,
        delay: Option<Delay>,
    }

    impl Sample {
        fn read() -> Result<Self, &'static str> {
            let args: Vec<_> = std::env::args().skip(1).collect();
            let [a, b, c, id, label, command, extra @ ..] = args.as_slice() else {
                return Err("expected a three-slot workspace and one command");
            };
            let (script, delay) = match extra {
                [] => (None, None),
                [name, mode @ ..] if name == "probe.mark" => {
                    let delay = match mode {
                        [] => None,
                        [s] if s == "revoke" => Some(Delay::Revoke),
                        [s] if s == "regrant" => Some(Delay::Regrant),
                        [s] if s == "remount" => Some(Delay::Remount),
                        [s] if s == "unmount" => Some(Delay::Unmount),
                        _ => return Err("unexpected reply test"),
                    };
                    (Some(name.clone()), delay)
                }
                _ => return Err("unexpected script entry"),
            };
            if id != "mark"
                || command != "bookmark.add"
                || label.trim().is_empty()
                || label.len() > 256
                || label.chars().any(iris_base::text::is_control_or_bidi)
            {
                return Err("unsupported button or missing accessible name");
            }
            let mut layout = Vec::new();
            for name in [a, b, c] {
                let slot = match name.as_str() {
                    "close" => Slot::Close,
                    "restore" => Slot::Restore,
                    "mark" => Slot::Mark,
                    _ => return Err("unknown slot"),
                };
                if layout.contains(&slot) {
                    return Err("duplicate slot");
                }
                layout.push(slot);
            }
            Ok(Self {
                layout,
                label: label.clone().into(),
                command: command.clone(),
                script,
                delay,
            })
        }
    }

    // A live button can lose and regain permission without a new focus ID.
    // Keep the original authorization with both the action and its JS reply.
    #[derive(Clone)]
    struct Activation {
        source: WeakFocusHandle,
        grant: Weak<()>,
    }

    struct Workspace {
        sample: Sample,
        root: FocusHandle,
        close: FocusHandle,
        restore: FocusHandle,
        mounted: Option<FocusHandle>,
        grant: Option<Rc<()>>,
        pending: Option<Activation>,
        signal: Option<async_channel::Sender<()>>,
        activating: bool,
        player: Player,
        target: Target,
        digest: String,
        bookmarks: Markers,
        denied: usize,
        expired: usize,
    }

    impl Workspace {
        fn revoke(&mut self, cx: &mut Context<Self>) {
            self.grant = None;
            cx.notify();
        }

        fn authorize(&mut self, cx: &mut Context<Self>) {
            self.grant = Some(Rc::new(()));
            cx.notify();
        }

        fn remount(&mut self, cx: &mut Context<Self>) {
            self.mounted = Some(cx.focus_handle().tab_stop(true));
            self.authorize(cx);
            if let Some(retired) = self.pending.take() {
                self.bookmark(&retired);
            }
        }

        fn is_mounted(&self, action: &Activation) -> bool {
            self.mounted
                .as_ref()
                .is_some_and(|live| &action.source == live)
        }

        fn is_current(&self, action: &Activation) -> bool {
            self.is_mounted(action)
                && self
                    .grant
                    .as_ref()
                    .is_some_and(|live| action.grant.ptr_eq(&Rc::downgrade(live)))
        }

        fn mark_focused(&self, window: &Window) -> bool {
            self.mounted
                .as_ref()
                .is_some_and(|mark| mark.is_focused(window))
        }

        // Only the experiment driver has the JS fixture. Each accepted
        // press asks it to run once, including AX actions after a remount.
        fn press(&mut self, action: &Activation, cx: &mut Context<Self>) {
            if self.activating {
                eprintln!("plugin-ui failed: duplicate activation");
                return;
            }
            if self.is_current(action)
                && let Some(entry) = self.sample.script.clone()
            {
                self.activating = true;
                let origin = action.clone();
                let signal = self.signal.take();
                let response = cx.background_executor().spawn(async move {
                    println!("plugin-ui: activate {entry}");
                    std::io::stdout().flush()?;
                    let mut input = std::io::stdin().lock();
                    // In the late-reply runs the driver confirms JS has
                    // finished, but keeps the command until the UI is ready.
                    if let Some(signal) = signal {
                        let mut marker = [0];
                        input.read_exact(&mut marker)?;
                        if marker != *b"!" || signal.try_send(()).is_err() {
                            return Err(std::io::Error::other("missing pending reply"));
                        }
                    }
                    let mut command = String::new();
                    input.take(128).read_line(&mut command)?;
                    Ok::<_, std::io::Error>(command)
                });
                cx.spawn(async move |view, cx| {
                    let command = response.await;
                    let _ = view.update(cx, |view, cx| {
                        view.activating = false;
                        if command.is_ok_and(|line| {
                            line.strip_suffix('\n') == Some(view.sample.command.as_str())
                        }) {
                            view.bookmark(&origin);
                        } else {
                            eprintln!("plugin-ui failed: unexpected script reply");
                        }
                        cx.notify();
                    });
                })
                .detach();
            } else {
                self.bookmark(action);
            }
        }

        // A reply can outlive the original control. Never resolve an in-flight
        // operation by the reusable layout identifier alone.
        fn bookmark(&mut self, action: &Activation) {
            if self.grant.is_none() && self.is_mounted(action) {
                self.denied += 1;
            } else if !self.is_current(action) {
                self.expired += 1;
            } else {
                let id = format!("mark-{}", self.bookmarks.items().len());
                if !self.target.add_marker(
                    &self.player,
                    &self.digest,
                    &mut self.bookmarks,
                    id,
                    self.sample.label.to_string(),
                    None,
                ) {
                    eprintln!("plugin-ui failed: application rejected the marker");
                    return;
                }
                self.pending.get_or_insert_with(|| action.clone());
            }
        }
    }

    impl Render for Workspace {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let order = if self.mounted.is_some() {
                self.sample.layout.as_slice()
            } else {
                &[Slot::Close, Slot::Restore]
            };
            let mut row = div()
                .track_focus(&self.root)
                .size_full()
                .bg(rgb(0x151619))
                .text_color(rgb(0xe5e6e8))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "tab" {
                        if event.keystroke.modifiers.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }));
            for &slot in order {
                let (id, label, focus) = match slot {
                    Slot::Close => ("close", SharedString::from("关闭"), &self.close),
                    Slot::Restore => ("restore", SharedString::from("恢复默认"), &self.restore),
                    Slot::Mark => {
                        let Some(mark) = &self.mounted else { continue };
                        ("mark", self.sample.label.clone(), mark)
                    }
                };
                let action = Activation {
                    source: focus.downgrade(),
                    grant: self.grant.as_ref().map(Rc::downgrade).unwrap_or_default(),
                };
                let button =
                    command_button(id, label.clone(), focus, cx, move |view, window, cx| {
                        match slot {
                            Slot::Close => window.remove_window(),
                            Slot::Restore => {
                                // Closing a view alone must retire its actions even
                                // when no separate permission change has happened.
                                view.mounted = None;
                                window.focus(&view.root, cx);
                            }
                            Slot::Mark => view.press(&action, cx),
                        }
                        cx.notify();
                    });
                row = row.child(
                    button
                        .px(px(12.))
                        .py(px(6.))
                        .border_1()
                        .border_color(rgb(0x303238))
                        .focus_visible(|s| s.border_color(rgb(0xeb713f)))
                        .child(label),
                );
            }
            row
        }
    }

    enum Step {
        Layout,
        First,
        Mark,
        Keyboard,
        Assistive,
        Denied,
        Return,
        Restore,
        Default,
        Reopened,
        Retired,
        Regrant,
        Late,
        PressFresh,
        Fresh,
    }

    struct Probe {
        root: Entity<Workspace>,
        waiting: async_channel::Receiver<()>,
        step: Step,
        previous: Option<ax::Button>,
        deadline: Instant,
        success: Rc<Cell<bool>>,
    }

    impl Probe {
        fn schedule(mut self, window: &mut Window) {
            window.on_next_frame(move |window, cx| match self.tick(window, cx) {
                Ok(Some(next)) => {
                    self.step = next;
                    self.schedule(window);
                    window.refresh();
                }
                Ok(None) => {
                    // NSApplication can exit before Application::run returns.
                    let id = window.window_handle().window_id();
                    cx.on_window_closed(move |_, closed| {
                        if id == closed {
                            self.success.set(true);
                            println!("plugin-ui: closed");
                        }
                    })
                    .detach();
                    window.remove_window();
                }
                Err(reason) => {
                    eprintln!("plugin-ui failed: {reason}");
                    window.remove_window();
                }
            });
        }

        fn tick(
            &mut self,
            window: &mut Window,
            cx: &mut App,
        ) -> Result<Option<Step>, &'static str> {
            use Step::*;
            if Instant::now() >= self.deadline {
                return Err("native action timeout");
            }
            let view = self.root.read(cx);
            let marks = view.bookmarks.items();
            if marks
                .iter()
                .any(|mark| mark.position_ms != 7250 || mark.label != "标记片段")
            {
                return Err("wrong marker time or label");
            }
            let bookmarks = marks.len();
            let named = |w: &Window| ax::inspect(w, "mark", Some("标记片段"));
            let next = match self.step {
                Layout if !window.is_visible() || !named(window)? => Layout,
                Layout => {
                    if !ax::inspect(window, "restore", Some("恢复默认"))?
                        || !ax::inspect(window, "close", Some("关闭"))?
                        || ax::input(window)?
                    {
                        return Err("wrong host controls");
                    }
                    println!("plugin-ui: layout");
                    ax::send_key("tab", window, cx)?;
                    First
                }
                First if view.restore.is_focused(window) => {
                    ax::send_key("tab", window, cx)?;
                    Mark
                }
                Mark if view.mark_focused(window) => {
                    println!("plugin-ui: tab");
                    ax::send_key("space", window, cx)?;
                    Keyboard
                }
                Keyboard if view.activating && bookmarks == 0 => {
                    if self.waiting.try_recv().is_err() {
                        return Ok(Some(Keyboard));
                    }
                    if view.grant.is_none() || !view.mark_focused(window) {
                        return Err("script started without permission or focus");
                    }
                    let delay = view.sample.delay.ok_or("unexpected pending reply")?;
                    if matches!(delay, Delay::Regrant) {
                        self.previous =
                            Some(ax::button(window, "mark")?.ok_or("AX button missing")?);
                    }
                    if !matches!(delay, Delay::Unmount) {
                        self.root.update(cx, Workspace::revoke);
                        println!("plugin-ui: revoked");
                    }
                    match delay {
                        Delay::Revoke => Late,
                        Delay::Regrant => Regrant,
                        Delay::Remount | Delay::Unmount => {
                            ax::send_key("shift-tab", window, cx)?;
                            Return
                        }
                    }
                }
                Keyboard if bookmarks == 1 && view.mark_focused(window) => {
                    println!("plugin-ui: keyboard");
                    let target = ax::button(window, "mark")?.ok_or("AX button missing")?;
                    if !target.perform_press() {
                        return Err("AX press missing");
                    }
                    self.previous = Some(target);
                    Assistive
                }
                Assistive if bookmarks == 1 => Assistive,
                Assistive if bookmarks == 2 => {
                    println!("plugin-ui: assistive");
                    self.root.update(cx, Workspace::revoke);
                    ax::send_key("enter", window, cx)?;
                    Denied
                }
                Denied if bookmarks == 2 && view.denied == 1 => {
                    println!("plugin-ui: denied");
                    ax::send_key("shift-tab", window, cx)?;
                    Return
                }
                Return if view.restore.is_focused(window) => {
                    ax::send_key("space", window, cx)?;
                    Restore
                }
                Restore
                    if view.mounted.is_none() && ax::inspect(window, "mark", Some("标记片段"))? =>
                {
                    Restore
                }
                Restore if view.mounted.is_none() && view.root.is_focused(window) => {
                    ax::send_key("tab", window, cx)?;
                    Default
                }
                Default if view.close.is_focused(window) => {
                    println!("plugin-ui: restored");
                    if matches!(view.sample.delay, Some(Delay::Unmount)) {
                        Late
                    } else {
                        self.root.update(cx, Workspace::remount);
                        Reopened
                    }
                }
                Reopened if !ax::button_updated(window, "mark", "标记片段")? => Reopened,
                Reopened
                    if matches!(view.sample.delay, Some(Delay::Remount))
                        && view.activating
                        && view.grant.is_some()
                        && (bookmarks, view.expired, view.denied) == (0, 0, 0) =>
                {
                    println!("plugin-ui: remounted");
                    Late
                }
                Reopened
                    if matches!(view.sample.delay, Some(Delay::Unmount))
                        && (bookmarks, view.expired, view.denied) == (0, 1, 0) =>
                {
                    println!("plugin-ui: remounted");
                    PressFresh
                }
                Reopened if view.expired == 1 && bookmarks == 2 => {
                    let old = self.previous.take().ok_or("missing old AX button")?;
                    if old.perform_press() {
                        return Err("retired AX button still active");
                    }
                    println!("plugin-ui: retired AX rejected");
                    if !ax::press(window, "mark")? {
                        return Err("new button is inert");
                    }
                    Retired
                }
                Retired if bookmarks == 2 => Retired,
                Retired if (bookmarks, view.expired, view.denied) == (3, 1, 1) => {
                    println!("plugin-ui: retired");
                    return Ok(None);
                }
                Regrant if view.activating && view.grant.is_none() && view.mark_focused(window) => {
                    self.root.update(cx, Workspace::authorize);
                    println!("plugin-ui: regranted");
                    Late
                }
                Late if view.activating => Late,
                Late if bookmarks != 0 => return Err("late reply changed the live view"),
                Late if matches!(view.sample.delay, Some(Delay::Unmount))
                    && view.mounted.is_none()
                    && view.grant.is_some()
                    && view.close.is_focused(window)
                    && (view.expired, view.denied) == (1, 0) =>
                {
                    println!("plugin-ui: reply expired");
                    self.root.update(cx, Workspace::remount);
                    Reopened
                }
                Late if view.mounted.is_some() => {
                    match (
                        view.sample.delay,
                        view.grant.is_some(),
                        view.denied,
                        view.expired,
                    ) {
                        (Some(Delay::Revoke), false, 1, 0) => {
                            println!("plugin-ui: reply denied");
                            self.root.update(cx, Workspace::authorize);
                        }
                        (Some(Delay::Remount | Delay::Regrant), true, 0, 1) => {
                            println!("plugin-ui: reply expired");
                        }
                        _ => return Err("wrong late reply verdict"),
                    }
                    PressFresh
                }
                // Let the current grant reach the rendered action. On same-view
                // reauthorization, the original AX button must still work.
                PressFresh if view.grant.is_some() && bookmarks == 0 => {
                    let accepted = if matches!(view.sample.delay, Some(Delay::Regrant)) {
                        view.mark_focused(window)
                            && self
                                .previous
                                .take()
                                .ok_or("missing original AX button")?
                                .perform_press()
                    } else {
                        ax::press(window, "mark")?
                    };
                    if !accepted {
                        return Err("live button is inert after late reply");
                    }
                    Fresh
                }
                Fresh if bookmarks == 0 => Fresh,
                Fresh if bookmarks == 1 && view.denied + view.expired == 1 => {
                    println!("plugin-ui: fresh");
                    return Ok(None);
                }
                _ => return Err("unexpected focus, permission or activation count"),
            };
            if matches!(next, Late) && !matches!(self.step, Late) {
                std::io::stdout()
                    .flush()
                    .map_err(|_| "reply checkpoint failed")?;
            }
            Ok(Some(next))
        }
    }

    pub(super) fn run() -> Result<(), &'static str> {
        let sample = Sample::read()?;
        // The clock and media identity are synthetic. Use the player's actual
        // marker rules in memory, with no media backend or user profile.
        let mut player = Player::default();
        let load = player.open("probe.y4m".into()).ok_or("missing load")?.id();
        let target = Target {
            mode: ProfileMode::Normal,
            session: 1,
            media: MediaKey {
                profile: ProfileId(1),
                content: ContentId(2),
                revision: ContentRevision(3),
            },
            load,
        };
        let digest = "ab".repeat(32);
        if !player.observe(
            load,
            State {
                position: Duration::from_millis(7250),
                duration: Some(Duration::from_secs(12)),
                ..State::default()
            },
        ) {
            return Err("missing playback clock");
        }
        let bookmarks = target
            .markers(&player, &digest, None)
            .ok_or("missing markers")?;
        let completed = Rc::new(Cell::new(false));
        let success = completed.clone();
        Application::with_platform(Rc::new(gpui_platform_macos::MacPlatform::new(false)))
            .with_quit_mode(QuitMode::LastWindowClosed)
            .run(move |cx| {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::centered(None, size(px(450.), px(140.)), cx)),
                    app_id: Some("io.github.alpenl.iris.next.probe".into()),
                    ..Default::default()
                };
                let open = cx.open_window(options, move |window, cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    let (signal, waiting) = async_channel::bounded(1);
                    let root = cx.new(|cx| Workspace {
                        signal: sample.delay.map(|_| signal),
                        sample,
                        root: focus,
                        close: cx.focus_handle().tab_stop(true),
                        restore: cx.focus_handle().tab_stop(true),
                        mounted: Some(cx.focus_handle().tab_stop(true)),
                        grant: Some(Rc::new(())),
                        pending: None,
                        activating: false,
                        player,
                        target,
                        digest,
                        bookmarks,
                        denied: 0,
                        expired: 0,
                    });
                    Probe {
                        root: root.clone(),
                        waiting,
                        step: Step::Layout,
                        previous: None,
                        deadline: Instant::now() + Duration::from_secs(6),
                        success,
                    }
                    .schedule(window);
                    root
                });
                cx.spawn(async move |cx| {
                    if open.await.is_err() {
                        cx.update(|cx| cx.quit());
                    } else {
                        cx.update(|cx| cx.activate(true));
                    }
                })
                .detach();
            });
        if !completed.get() {
            return Err("native panel probe incomplete");
        }
        Ok(())
    }
}
