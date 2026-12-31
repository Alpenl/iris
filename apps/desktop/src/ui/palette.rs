//! A window-owned command surface. Focus handles identify mounted controls.
//! Search results never carry executable callbacks or saved player state.
mod bindings;
mod catalog;
mod color;
mod decode;
mod dispatch;
mod files;
mod maintenance;
mod navigation;
mod prompt;
mod render;
mod repairs;
mod route;

use super::{
    Desktop,
    input::{Purpose, SingleLine},
};
use catalog::{Candidate, Item, Menu, Page, results};
use gpui::{
    Context, Entity, FocusHandle, KeyDownEvent, ScrollHandle, Subscription, WeakFocusHandle,
    Window, prelude::*,
};
use iris_app::{Phase, shortcuts::Command};
use navigation::{Position, navigate};
use prompt::Prompt;
use route::Target;

pub(super) struct Palette {
    nav: Navigation,
    page: Page,
    field: Entity<SingleLine>,
    _watch: Subscription,
    query: String,
    invalid: bool,
    rows: Vec<Row>,
    scroll: ScrollHandle,
    back: FocusHandle,
    video_resume: Option<FocusHandle>,
    prompt: Option<Prompt>,
    status: Option<&'static str>,
}

struct Navigation {
    target: Target,
    prior: WeakFocusHandle,
    history: Vec<Bookmark>,
    repairs: Option<repairs::Review>,
    #[cfg(feature = "devtools")]
    trial: Option<Box<super::account::trial::Client>>,
}

struct Bookmark {
    page: Page,
    query: String,
    focused: Option<Item>,
}

impl Bookmark {
    fn new(page: Page) -> Self {
        Self {
            page,
            query: String::new(),
            focused: None,
        }
    }
}

struct Row {
    result: Candidate,
    focus: FocusHandle,
}

impl Palette {
    fn location(&self, window: &Window) -> Bookmark {
        Bookmark {
            page: self.page,
            query: self.query.clone(),
            focused: self
                .rows
                .iter()
                .find(|row| row.focus.is_focused(window))
                .map(|row| row.result.item),
        }
    }

    fn matches(&self, view: &Desktop) -> bool {
        self.nav
            .target
            .current(view.command_owner(), view.shortcut_content())
            && view.player.phase() != Phase::Closed
            && !view.choosing
    }
}

impl Desktop {
    pub(super) fn begin_palette(
        &mut self,
        settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = if settings {
            Page::Settings
        } else {
            Page::Commands
        };
        self.start_palette(page, window, cx);
    }

    #[cfg(feature = "devtools")]
    pub(super) fn begin_help(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_palette(Page::Guide, window, cx);
    }

    pub(super) fn begin_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_palette(Page::Color, window, cx);
    }

    pub(super) fn begin_decode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_palette(Page::Decode, window, cx);
    }

    pub(super) fn edit_speed_binding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_palette(
            Page::Editor(self.shortcut_content(), Command::HoldSpeedBoost),
            window,
            cx,
        );
    }

    fn start_palette(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.photo.release(cx);
        self.shortcut_keys.clear();
        let nav = Navigation {
            target: self.command_target(),
            prior: window
                .focused(cx)
                .unwrap_or_else(|| self.focus.clone())
                .downgrade(),
            history: Vec::new(),
            repairs: None,
            #[cfg(feature = "devtools")]
            trial: None,
        };
        self.mount_palette(nav, Bookmark::new(page), window, cx);
    }

    fn mount_palette(
        &mut self,
        nav: Navigation,
        location: Bookmark,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Bookmark {
            page,
            query,
            focused,
        } = location;
        let field = cx.new(|cx| {
            let mut input = SingleLine::new(
                Purpose::Search {
                    english: self.appearance.english(),
                },
                cx,
            );
            input.draft.text = query.clone();
            let end = query.len();
            input.draft.set_selection(end..end);
            input
        });
        let watch = cx.observe_in(&field, window, Self::filter_palette);
        let rows = self.palette_rows(page, &nav, &query, cx);
        let scroll = ScrollHandle::new();
        if let Some(index) = rows.iter().position(|row| Some(row.result.item) == focused) {
            scroll.scroll_to_item(index);
            window.focus(&rows[index].focus, cx);
        } else {
            window.focus(&field.read(cx).focus.clone(), cx);
        }
        self.palette = Some(Palette {
            nav,
            page,
            field,
            _watch: watch,
            query,
            invalid: false,
            rows,
            scroll,
            back: cx.focus_handle(),
            video_resume: None,
            prompt: None,
            status: None,
        });
        cx.notify();
    }

    fn palette_menu(&self, cx: &Context<Self>) -> Menu {
        Menu {
            appearance: self.appearance,
            playback: self.playback_choices(cx),
            folder: self.folder_choices(),
            normal: self.mode == crate::startup::Mode::Normal,
            repair: self.repair_target(cx).is_some(),
            reference: self.reference.map(|_| self.reference_mode()),
            profile: self.profile.is_some(),
            profile_maintenance: self.can_maintain_profile(cx),
            #[cfg(feature = "devtools")]
            trial: self.is_dev_profile(cx),
            local_recording: super::account::local_status(self.mode, &self.diagnostics)
                .map(|local| local.recording),
        }
    }

    fn palette_rows(
        &self,
        page: Page,
        nav: &Navigation,
        query: &str,
        cx: &Context<Self>,
    ) -> Vec<Row> {
        let target = nav.target;
        if !target.current(self.command_owner(), self.shortcut_content()) {
            return Vec::new();
        }
        let candidates = results(
            self.palette_menu(cx),
            page,
            target.content,
            &self.keymap,
            query,
            |cmd| match cmd {
                Command::PhotoCompare => {
                    target.content == iris_app::shortcuts::Content::Image
                        && self.culling_allowed(iris_plugin_host::culling::Use::Compare, cx)
                }
                Command::NextHighlight | Command::PlayHighlights | Command::NoteHighlight => {
                    cmd.applies(target.content) && self.study_allowed(cmd, cx)
                }
                _ => self.command_available(cmd, target.owner),
            },
        )
        .into_iter()
        .filter(|row| row.item != Item::TimeMarkers || self.can_open_markers());
        let candidates = candidates.chain(
            nav.repairs
                .iter()
                .filter(|_| page == Page::Repairs && self.repair_target(cx).is_some())
                .flat_map(|review| review.rows(self.appearance.english(), query)),
        );
        let candidates = candidates.chain(
            (page == Page::Commands)
                .then(|| self.resume_choices())
                .into_iter()
                .flatten()
                .filter_map(|choice| {
                    catalog::candidate(
                        self.appearance,
                        page,
                        Item::Resume(choice),
                        target.content,
                        &self.keymap,
                        query,
                    )
                }),
        );
        #[cfg(feature = "devtools")]
        let candidates = candidates.filter(|row| match row.item {
            Item::Trial(choice) => nav.trial.as_ref().is_some_and(|client| {
                self.profile
                    .as_ref()
                    .is_some_and(|p| client.owns(p.profile_id(), p.session_id()))
                    && client.allows(choice, std::time::Instant::now())
            }),
            _ => true,
        });
        candidates
            .map(|mut result| {
                if let Item::Run(cmd) = result.item
                    && cmd.awaits_extension()
                {
                    let status = if cmd == Command::PhotoCompare {
                        self.culling_status(cx)
                    } else {
                        self.study_status(cmd, cx)
                    };
                    result.advertise(catalog::extension_shortcuts(
                        self.appearance,
                        &self.keymap,
                        cmd,
                        target.content,
                        status,
                    ));
                }
                Row {
                    result,
                    focus: cx.focus_handle(),
                }
            })
            .collect()
    }

    fn filter_palette(
        &mut self,
        field: Entity<SingleLine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.palette else {
            return;
        };
        if panel.field.entity_id() != field.entity_id() || panel.prompt.is_some() {
            return;
        }
        let input = field.read(cx);
        let invalid = input.draft.mark.is_some() || input.draft.error.is_some();
        if panel.query == input.draft.text && panel.invalid == invalid {
            return;
        }
        let query = input.draft.text.clone();
        let focus = input.focus.clone();
        let return_focus = panel.rows.iter().any(|row| row.focus.is_focused(window));
        let rows = if invalid {
            Vec::new()
        } else {
            self.palette_rows(panel.page, &panel.nav, &query, cx)
        };
        if let Some(panel) = self.palette.as_mut() {
            panel.query = query;
            panel.invalid = invalid;
            panel.rows = rows;
            panel.scroll = ScrollHandle::new();
            panel.status = None;
        }
        if return_focus {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn palette_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.palette.take() else {
            return;
        };
        let previous = panel.location(window);
        let mut nav = panel.nav;
        #[cfg(feature = "devtools")]
        if page == Page::AccountTrial {
            let Some(client) = self
                .profile
                .as_ref()
                .filter(|_| {
                    panel.page == Page::Account && self.palette_menu(cx).permits(Item::Page(page))
                })
                .and_then(|p| super::account::trial::Client::new(p.profile_id(), p.session_id()))
            else {
                self.mount_palette(nav, previous, window, cx);
                return;
            };
            nav.trial = Some(Box::new(client));
        }
        let next = if let Some(i) = nav.history.iter().position(|place| place.page == page) {
            let saved = nav.history.remove(i);
            nav.history.truncate(i);
            saved
        } else {
            nav.history.push(previous);
            Bookmark::new(page)
        };
        self.mount_palette(nav, next, window, cx);
    }

    fn back_palette(&mut self, origin: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.palette.as_mut() else {
            return;
        };
        if panel.back != *origin || panel.prompt.is_some() {
            return;
        }
        #[cfg(feature = "devtools")]
        {
            panel.nav.trial = None;
        }
        panel.nav.repairs = None;
        if let Some(place) = panel.nav.history.pop()
            && let Some(previous) = self.palette.take()
        {
            self.mount_palette(previous.nav, place, window, cx);
        } else {
            self.dismiss_palette(window, cx);
        }
    }

    pub(super) fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.palette.take() else {
            return;
        };
        let prior = panel.nav.prior.upgrade().filter(|_| panel.matches(self));
        window.focus(prior.as_ref().unwrap_or(&self.focus), cx);
        cx.notify();
    }

    fn verify_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(panel) = &self.palette else {
            return false;
        };
        if panel.matches(self) {
            return true;
        }
        self.message = Some(self.appearance.label(
            "播放内容已更换，请重新打开命令面板",
            "The media has changed. Reopen the command palette.",
        ));
        self.dismiss_palette(window, cx);
        false
    }

    fn live_row(&self, origin: &FocusHandle, cx: &Context<Self>) -> Option<Item> {
        let panel = self.palette.as_ref()?;
        let row = panel.rows.iter().find(|row| row.focus == *origin)?;
        let input = panel.field.read(cx);
        if panel.prompt.is_some()
            || input.draft.mark.is_some()
            || input.draft.error.is_some()
            || panel.query != input.draft.text
            || panel.invalid
        {
            return None;
        }
        Some(row.result.item)
    }

    fn activate_row(&mut self, origin: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.live_row(origin, cx) else {
            return;
        };
        let owner = self.palette.as_ref().and_then(|p| p.nav.target.owner);
        if !self.verify_palette(window, cx) || !self.palette_menu(cx).permits(item) {
            return;
        }
        match item {
            Item::Page(Page::Repairs) => self.scan_repairs(window, cx),
            Item::Repair(index) => self.review_repair(index, window, cx),
            Item::Page(page) => self.palette_page(page, window, cx),
            Item::Adjust(change) => self.apply_appearance(change, window, cx),
            Item::Decode(choice) => self.select_decode(choice, window, cx),
            Item::Color(choice) => self.select_color(choice, origin, window, cx),
            Item::Resume(choice) => {
                if let Some((review, body)) = self.review_resume(choice) {
                    self.present_prompt(
                        self.appearance
                            .label("核对续播位置", "Review resume position"),
                        body,
                        prompt::Intent::Resume(review),
                        window,
                        cx,
                    );
                } else if let Some(panel) = self.palette.as_mut() {
                    panel.status = Some(self.appearance.label(
                        "进度已变化，请重新打开命令面板。",
                        "Progress changed. Reopen Commands.",
                    ));
                    cx.notify();
                }
            }
            Item::FolderSkip(edit) => match self.preview_folder(edit) {
                Ok((review, body)) => self.present_prompt(
                    self.appearance
                        .label("核对本目录的片头片尾", "Review folder skips"),
                    body,
                    prompt::Intent::FolderSkip(review),
                    window,
                    cx,
                ),
                Err(message) => {
                    if let Some(panel) = self.palette.as_mut() {
                        panel.status = Some(message);
                    }
                    cx.notify();
                }
            },
            Item::Playback(edit) => {
                self.dismiss_palette(window, cx);
                self.save_playback_choice(edit, window, cx);
            }
            Item::Reference(mode) => {
                self.dismiss_palette(window, cx);
                if !self.new_reference(mode, window, cx) {
                    self.message = Some(
                        self.appearance
                            .label("当前无法新建参考窗", "A reference window is unavailable."),
                    );
                    cx.notify();
                }
            }
            Item::Sources => {
                self.dismiss_palette(window, cx);
                self.begin_sources(window, cx);
            }
            Item::Feed => {
                self.dismiss_palette(window, cx);
                self.begin_feed(window, cx);
            }
            Item::Run(Command::OpenSettings) => self.palette_page(Page::Settings, window, cx),
            Item::Import(scope) => self.pick_keymap(scope, false, window, cx),
            Item::Export(scope) => self.pick_keymap(scope, true, window, cx),
            Item::Scheme(_)
            | Item::Record { .. }
            | Item::Disable
            | Item::Reset
            | Item::AssignGesture(_) => self.edit_keymap(item, window, cx),
            Item::Run(command) => {
                self.dismiss_palette(window, cx);
                if !self.execute_command(command, owner, window, cx) {
                    self.message = Some(
                        self.appearance
                            .label("此命令当前不可用", "This command is no longer available."),
                    );
                    cx.notify();
                }
            }
            Item::Audio => {
                self.dismiss_palette(window, cx);
                self.show_audio(window, cx);
            }
            Item::Speed => {
                self.dismiss_palette(window, cx);
                self.show_speed(owner, window, cx);
            }
            #[cfg(feature = "devtools")]
            Item::Trial(choice) => {
                let Some(profile) = self.profile.as_ref() else {
                    return;
                };
                let Some(trial) = self
                    .palette
                    .as_mut()
                    .filter(|panel| panel.page == Page::AccountTrial)
                    .and_then(|panel| panel.nav.trial.as_mut())
                    .filter(|client| client.owns(profile.profile_id(), profile.session_id()))
                else {
                    return;
                };
                let message = trial
                    .act(choice, std::time::Instant::now())
                    .text(self.appearance.english());
                let Some(panel) = self.palette.take() else {
                    return;
                };
                self.mount_palette(panel.nav, Bookmark::new(Page::AccountTrial), window, cx);
                if let Some(panel) = self.palette.as_mut() {
                    panel.status = Some(message);
                }
            }
            Item::LocalRecording(enabled) => {
                let Some(panel) = self.palette.take() else {
                    return;
                };
                let mut location = panel.location(window);
                self.diagnostics.set_local_recording(enabled);
                location.focused = Some(Item::LocalRecording(!enabled));
                self.mount_palette(panel.nav, location, window, cx);
            }
            Item::Maintenance(topic) => self.open_maintenance(topic, window, cx),
            Item::Feedback => {
                self.dismiss_palette(window, cx);
                self.begin_feedback(window, cx);
            }
            Item::PhotoMarks => {
                self.dismiss_palette(window, cx);
                self.begin_photo_marks(window, cx);
            }
            Item::TimeMarkers => {
                self.dismiss_palette(window, cx);
                self.begin_marker_panel(window, cx);
            }
            Item::Notes => {
                self.dismiss_palette(window, cx);
                self.begin_notes(window, cx);
            }
            Item::Plugins => {
                self.dismiss_palette(window, cx);
                self.begin_plugins(window, cx);
            }
        }
    }

    /// A live size or language change must not remount the input, lose a
    /// draft, or let a retained accessibility action refer to a different row.
    pub(super) fn apply_appearance(
        &mut self,
        change: super::kit::Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.appearance.apply(change) {
            return;
        }
        if change == super::kit::Change::Reset {
            self.cancel_preview(cx);
            self.restore_workspace(window, cx);
        }
        let language_changed = matches!(
            change,
            super::kit::Change::Language | super::kit::Change::Reset
        );
        if language_changed {
            self.gallery
                .update_playlist_language(self.appearance.english(), cx);
        }
        let menu = self.palette_menu(cx);
        let Some(panel) = self
            .palette
            .as_mut()
            .filter(|p| p.page == Page::Appearance && p.prompt.is_none())
        else {
            cx.notify();
            return;
        };
        if language_changed {
            panel.field.update(cx, |input, cx| {
                input.draft.set_search_english(menu.appearance.english());
                cx.notify();
            });
        }
        let refreshed = results(
            menu,
            panel.page,
            panel.nav.target.content,
            &self.keymap,
            &panel.query,
            |_| false,
        );
        let mut previous = std::mem::take(&mut panel.rows);
        let focused = previous
            .iter()
            .find(|row| row.focus.is_focused(window))
            .map(|row| row.result.item);
        panel.rows = refreshed
            .into_iter()
            .map(|result| {
                let focus = previous
                    .iter()
                    .position(|row| row.result.item == result.item)
                    .map(|index| previous.swap_remove(index).focus)
                    .unwrap_or_else(|| cx.focus_handle());
                Row { result, focus }
            })
            .collect();
        if let Some(item) = focused {
            if let Some(index) = panel.rows.iter().position(|row| row.result.item == item) {
                panel.scroll.scroll_to_item(index);
            } else {
                window.focus(&panel.field.read(cx).focus.clone(), cx);
            }
        }
        cx.notify();
    }

    pub(super) fn palette_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.palette else {
            return;
        };
        if panel.prompt.is_some() {
            self.prompt_key(event, window, cx);
            return;
        }
        let field = panel.field.read(cx);
        if field.draft.mark.is_some() {
            return;
        }
        let key = &event.keystroke;
        let mods = key.modifiers;
        if mods.platform || mods.control || mods.alt {
            return;
        }
        let search = field.focus.clone();
        let at = panel
            .rows
            .iter()
            .position(|row| row.focus.is_focused(window))
            .map(Position::Row)
            .unwrap_or_else(|| {
                if panel.back.is_focused(window) {
                    Position::Close
                } else {
                    Position::Search
                }
            });
        match key.key.as_str() {
            "escape" if !event.is_held => self.back_palette(&panel.back.clone(), window, cx),
            "enter" if search.is_focused(window) => {
                if !event.is_held
                    && !mods.shift
                    && let Some(first) = self.first_row(panel).and_then(|i| panel.rows.get(i))
                {
                    self.activate_row(&first.focus.clone(), window, cx);
                }
            }
            _ => {
                let Some(next) = self.palette_move(panel, at, &key.key, mods.shift) else {
                    return;
                };
                let focus = match next {
                    Position::Search => &search,
                    Position::Row(i) => {
                        panel.scroll.scroll_to_item(i);
                        &panel.rows[i].focus
                    }
                    Position::Close => &panel.back,
                };
                window.focus(focus, cx);
                cx.notify();
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}
