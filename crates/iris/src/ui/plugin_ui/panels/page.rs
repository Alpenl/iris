//! A document panel expanded over the whole player window. The picture moves into a
//! column beside the page, so writing and watching share one window. The panel keeps
//! its own layout in the deck and returns to it.
use super::*;
use iris_core::{library::Kind, player::TrackKind};

/// Reading width plus the content padding on both sides.
const BODY_W: f32 = 664.;
const NOTES_W: f32 = 232.;
const NARROW: f32 = 720.;

#[derive(Default)]
pub(super) struct Page {
    /// The panel the user expanded. It may still be waiting for its document.
    expanded: Option<Id>,
    picture_hidden: bool,
    column_hidden: bool,
}

impl Page {
    pub(super) fn switch_note(&mut self, previous: Id, next: Id) {
        if self.expanded == Some(previous) {
            self.expanded = Some(next);
        }
    }

    pub(super) fn is_set(&self) -> bool {
        self.expanded.is_some()
    }
    /// Whether the expanded panel is this one. `None` when nothing is expanded.
    pub(super) fn shows(&self, key: PanelKey) -> Option<bool> {
        self.expanded.map(|id| key == Mounted(id))
    }
}

/// What the media column shows. It exists only while something is loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Column {
    pub picture: bool,
    pub name: bool,
    pub toggle: bool,
}

fn resolve_column(kind: Option<Kind>, picture_hidden: bool) -> Option<Column> {
    let audio = kind? == Kind::Audio;
    (audio || !picture_hidden).then_some(Column {
        picture: !audio,
        name: audio,
        // The page's More menu owns this action.
        toggle: false,
    })
}

impl WindowShell {
    /// The mount that fills the window right now. Fullscreen, custom workbenches and the
    /// photo grid take over without forgetting it.
    fn page_mount(&self) -> Option<Id> {
        let id = self.panels.page.expanded?;
        let mount = self.panels.mounts.get(&id)?;
        (!self.is_fullscreen()
            && self.app.active_custom_workbench().is_none()
            && !self.gallery_open()
            && documents::fills_panel(mount)
            && mount.visible(self)
            && self
                .panels
                .deck
                .get(Mounted(id))
                .is_some_and(|p| p.mode != Placement::Detached))
        .then_some(id)
    }
    pub(in crate::ui) fn page_open(&self) -> bool {
        self.page_mount().is_some()
    }
    pub(in crate::ui) fn page_column(&self) -> Option<Column> {
        self.page_mount()?;
        resolve_column(self.playback_view().kind(), self.panels.page.picture_hidden)
    }
    pub(super) fn page_picture_shown(&self) -> Option<bool> {
        self.page_mount()?;
        (self.playback_view().kind()? != Kind::Audio).then_some(!self.panels.page.picture_hidden)
    }
    pub(super) fn page_lists_notes(&self, id: Id) -> bool {
        self.page_mount() == Some(id) && self.page_column_open() == Some(true)
    }
    pub(in crate::ui) fn page_column_open(&self) -> Option<bool> {
        let mount = self.page_mount()?;
        if self.panels.mounts[&mount].plugin.is_some() {
            return None;
        }
        Some(!self.panels.page.column_hidden && self.chrome.last_viewport_w >= NARROW)
    }
    /// Whether the area behind the sidebar button is open, and what pressing it does.
    pub(in crate::ui) fn sidebar_toggle(&self) -> (bool, &'static str) {
        let loc = self.ui_locale();
        if self.page_open() {
            let open = self.page_column_open() == Some(true);
            let label = loc.pick("侧栏", "Sidebar");
            return (open, label);
        }
        let open = self.sidebar_is_visible();
        let label = if open {
            loc.pick("收起侧栏", "Hide Sidebar")
        } else {
            loc.pick("展开侧栏", "Show Sidebar")
        };
        (open, label)
    }
    pub(in crate::ui) fn page_hides_picture(&self) -> bool {
        self.page_open() && !self.page_column().is_some_and(|c| c.picture)
    }
    /// The column already names the playing audio, so the titlebar does not repeat it.
    pub(in crate::ui) fn page_names_media(&self) -> bool {
        self.page_column().is_some_and(|c| c.name)
    }
    /// The subtitle appears as text below the picture. Bitmap subtitles have no text and
    /// stay in the picture.
    pub(in crate::ui) fn page_shows_caption(&self) -> bool {
        self.page_column().is_some()
            && self.playback_view().state().subs_visible
            && !self.settings().privacy_mode
            && self
                .playback_view()
                .selected_track(TrackKind::Sub)
                .is_some_and(iris_core::player::Track::is_readable_text_subtitle)
    }
    /// Resolves what the player surface must do before this frame is laid out.
    pub(in crate::ui) fn sync_page_surface(&mut self) {
        let caption = self.page_shows_caption();
        self.app.playback_mut().withhold_subtitles(caption);
        if self.app.active_custom_workbench().is_none() {
            let hidden = self.page_hides_picture();
            self.active_mut().set_hidden_for_workbench(hidden);
        }
    }

    pub(super) fn expand_panel(&mut self, id: Id, cx: &mut Context<Self>) {
        if self.sidebar_is_visible() {
            self.overlays.dir_popup = crate::ui::state::DirectoryPopup::Hidden;
            self.on_sidebar_hidden(None, cx);
        }
        self.panels.page = Page {
            expanded: Some(id),
            ..Default::default()
        };
        self.load_history(id, cx);
        self.page_changed(cx);
    }
    pub(super) fn collapse_page(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.panels.page.expanded.take() else {
            return;
        };
        // The user just left this document, so its panel must not come back collapsed.
        if let Some(p) = self.panels.deck.get(Mounted(id)) {
            self.panels.deck.put(
                Mounted(id),
                PanelLayout {
                    collapsed: false,
                    ..p
                },
            );
        }
        self.page_changed(cx);
    }
    /// Forgets a page whose panel closed or never became a document.
    pub(super) fn reconcile_page(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.panels.page.expanded else {
            return;
        };
        let pending = |m: &PanelMount| m.revision.0 == 0 || documents::fills_panel(m);
        if !self.panels.mounts.get(&id).is_some_and(pending) {
            self.panels.page.expanded = None;
            self.page_changed(cx);
        }
    }
    pub(in crate::ui) fn toggle_page_column(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.page_column_open()
            && let Some(id) = self.page_mount()
        {
            if self.chrome.last_viewport_w < NARROW {
                let next = self
                    .panels
                    .docs
                    .get(&id)
                    .filter(|d| d.menu != Some(documents::Menu::Notes))
                    .map(|_| documents::Menu::Notes);
                self.set_note_menu(id, next, cx);
                return;
            }
            self.panels.page.column_hidden = open;
            if !open {
                self.load_history(id, cx);
            }
            self.set_note_menu(id, None, cx);
            self.page_changed(cx);
        }
    }
    pub(in crate::ui) fn toggle_page_picture(&mut self, cx: &mut Context<Self>) {
        self.panels.page.picture_hidden = !self.panels.page.picture_hidden;
        self.page_changed(cx);
    }
    fn page_changed(&mut self, cx: &mut Context<Self>) {
        self.panels.menu = None;
        // The details card is placed inside a different area now.
        self.overlays.info_pos = None;
        self.cancel_all_pointer_drags(cx);
        self.drop_hidden_field();
        self.chrome.pending_focus_reconcile = true;
        self.schedule_sync_window_fit(cx);
        self.sync_view_timer(cx);
        self.reconcile_note_jobs(cx);
        self.resume_changes(cx);
        self.notify_ui(cx);
    }
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn debug_page(&self) -> String {
        let column = self.page_column();
        format!(
            r#"{{"open":{},"column":{},"picture":{},"caption":{}}}"#,
            self.page_mount().map_or(0, |id| id.0),
            column.is_some(),
            column.is_some_and(|c| c.picture),
            self.page_shows_caption(),
        )
    }
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn debug_page_action(&mut self, action: &str, cx: &mut Context<Self>) {
        match action {
            "expand" => {
                let id = self
                    .panels
                    .mounts
                    .values()
                    .find(|m| documents::fills_panel(m))
                    .map(|m| m.mount_id);
                if let Some(id) = id {
                    self.expand_panel(id, cx);
                }
            }
            "side" => self.collapse_page(cx),
            "picture" => self.toggle_page_picture(cx),
            "column" => self.toggle_page_column(cx),
            _ => {}
        }
    }
}

pub(super) fn expand_button(model: &Entity<WindowShell>, id: Id, t: ThemeTokens) -> AnyElement {
    Button::compact_icon(Mounted(id).element("expand"), Icon::Expand, t)
        .tooltip(tip("展开", None))
        .on_click(model_listener(model, move |s, _, _, cx| {
            s.expand_panel(id, cx)
        }))
}

/// The expanded note. The caller places it beside the media.
pub(in crate::ui) fn note(
    model: &Entity<WindowShell>,
    width: f32,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let shell = model.read(cx);
    let mount = shell.page_mount()?;
    let id = Mounted(mount);
    let loc = shell.ui_locale();
    let doc = documents::primary(shell, mount);
    let sidebar = doc.filter(|_| shell.page_lists_notes(mount));
    let side_w = if sidebar.is_some() {
        NOTES_W.min(width * 0.34)
    } else {
        0.
    };
    let body_w = (width - side_w).clamp(1., BODY_W);
    let native = shell.panels.mounts[&mount].plugin.is_none();
    let mut header = hstack(3.)
        .h(px(40.))
        .flex_none()
        .pl(px(20.))
        .pr(px(8.))
        .text_size(t.text_sm)
        .when(!native, |v| {
            v.child(
                ellipsis_text(shell.panel_title(id).unwrap_or_default())
                    .flex_1()
                    .text_color(t.text_muted),
            )
        })
        .when(sidebar.is_some(), |v| v.child(div().flex_1()));
    if let Some(doc) = doc {
        header = documents::document_actions(header, model, doc, body_w - 24., cx);
    }
    let header = header
        .child(
            Button::compact_icon(id.element("side"), Icon::PanelRight, t)
                .tooltip(tip(loc.pick("收回到侧边", "Return to side"), None))
                .on_click(model_listener(model, |s, _, _, cx| s.collapse_page(cx))),
        )
        .child(
            Button::compact_icon(id.element("close"), Icon::Close, t)
                .tooltip(tip(loc.pick("关闭", "Close"), None))
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.close_panel_key(id, cx)
                })),
        );
    let content =
        plugin_ui::render_panel_contents(model, &shell.panels.mounts[&mount], body_w, window, cx);
    let editor = vstack(0.)
        .flex_1()
        .min_w_0()
        .min_h_0()
        .bg(t.panel)
        .text_color(t.text)
        .child(header)
        .child(
            div().flex_1().min_h_0().flex().justify_center().child(
                div()
                    .w(px(body_w))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(content),
            ),
        );
    Some(
        hstack(0.)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .items_stretch()
            .when_some(sidebar, |row, d| {
                row.child(
                    div()
                        .w(px(side_w))
                        .min_h_0()
                        .flex_none()
                        .bg(t.window_bg)
                        .border_r_1()
                        .border_color(t.line)
                        .child(documents::history_list(model, d, window, cx)),
                )
            })
            .child(editor)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_visibility_is_independent_of_the_notebook_sidebar() {
        assert_eq!(resolve_column(None, false), None);
        for kind in [Kind::Video, Kind::Photo] {
            assert!(resolve_column(Some(kind), false).unwrap().picture);
            assert_eq!(resolve_column(Some(kind), true), None);
        }
        for hidden in [false, true] {
            let audio = resolve_column(Some(Kind::Audio), hidden).unwrap();
            assert!(audio.name && !audio.picture && !audio.toggle);
        }
    }
    #[test]
    fn switching_notes_preserves_visibility_and_does_not_replace_another_page() {
        let mut page = Page {
            expanded: Some(Id(4)),
            picture_hidden: true,
            column_hidden: true,
        };
        page.switch_note(Id(5), Id(6));
        assert_eq!(page.expanded, Some(Id(4)));
        page.switch_note(Id(4), Id(6));
        assert_eq!(page.expanded, Some(Id(6)));
        assert!(page.picture_hidden && page.column_hidden);
    }
}
