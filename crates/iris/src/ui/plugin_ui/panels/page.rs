//! A document panel expanded over the whole player window. The picture moves into a
//! column beside the page, so writing and watching share one window. The panel keeps
//! its own layout in the deck and returns to it.
use super::*;
use iris_core::{library::Kind, player::TrackKind};

/// Reading width plus the content padding on both sides.
const BODY_W: f32 = 700.;

#[derive(Default)]
pub(super) struct Page {
    /// The panel the user expanded. It may still be waiting for its document.
    expanded: Option<Id>,
    picture_hidden: bool,
    column_hidden: bool,
}

impl Page {
    pub(super) fn is_set(&self) -> bool {
        self.expanded.is_some()
    }
    /// Whether the expanded panel is this one. `None` when nothing is expanded.
    pub(super) fn shows(&self, key: PanelKey) -> Option<bool> {
        self.expanded.map(|id| key == Plugin(id))
    }
}

/// What the media column shows. It exists only while something is loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Column {
    pub picture: bool,
    pub name: bool,
    pub toggle: bool,
}

fn resolve_column(kind: Option<Kind>, column_hidden: bool, picture_hidden: bool) -> Option<Column> {
    let kind = kind.filter(|_| !column_hidden)?;
    let audio = kind == Kind::Audio;
    Some(Column {
        picture: !audio && !picture_hidden,
        name: audio,
        toggle: !audio,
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
            && self.app.plugin_surface_visible(mount.plugin())
            && self
                .panels
                .deck
                .get(Plugin(id))
                .is_some_and(|p| p.mode != Placement::Detached))
        .then_some(id)
    }
    pub(in crate::ui) fn page_open(&self) -> bool {
        self.page_mount().is_some()
    }
    pub(in crate::ui) fn page_column(&self) -> Option<Column> {
        self.page_mount()?;
        let page = &self.panels.page;
        resolve_column(
            self.playback_view().kind(),
            page.column_hidden,
            page.picture_hidden,
        )
    }
    /// `None` outside the page, or when nothing is loaded and there is no column to show.
    pub(in crate::ui) fn page_column_open(&self) -> Option<bool> {
        self.page_mount()?;
        self.playback_view().kind()?;
        Some(!self.panels.page.column_hidden)
    }
    /// Whether the area behind the sidebar button is open, and what pressing it does.
    pub(in crate::ui) fn sidebar_toggle(&self) -> (bool, &'static str) {
        let loc = self.ui_locale();
        if self.page_open() {
            let open = self.page_column_open() == Some(true);
            let label = if open {
                loc.pick("收起左栏", "Hide Left Column")
            } else {
                loc.pick("展开左栏", "Show Left Column")
            };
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
        self.app.withhold_subtitles(caption);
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
        self.page_changed(cx);
    }
    pub(super) fn collapse_page(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.panels.page.expanded.take() else {
            return;
        };
        // The user just left this document, so its panel must not come back collapsed.
        if let Some(p) = self.panels.deck.get(Plugin(id)) {
            self.panels.deck.put(
                Plugin(id),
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
        if self.page_column_open().is_some() {
            self.panels.page.column_hidden = !self.panels.page.column_hidden;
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
    Button::compact_icon(Plugin(id).element("expand"), Icon::Expand, t)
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
    let id = Plugin(mount);
    let body_w = width.min(BODY_W);
    let mut header = hstack(3.)
        .h(px(40.))
        .flex_none()
        .pl(px(20.))
        .pr(px(8.))
        .text_size(t.text_sm)
        .child(
            ellipsis_text(shell.panel_title(id).unwrap_or_default())
                .flex_1()
                .text_color(t.text_muted),
        );
    if let Some(doc) = documents::primary(shell, mount) {
        header = documents::document_actions(header, model, doc, body_w - 24., cx);
    }
    let header = header
        .child(
            Button::compact_icon(id.element("side"), Icon::PanelRight, t)
                .tooltip(tip("收回到侧边", None))
                .on_click(model_listener(model, |s, _, _, cx| s.collapse_page(cx))),
        )
        .child(
            Button::compact_icon(id.element("close"), Icon::Close, t)
                .tooltip(tip("关闭", None))
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.close_panel_key(id, cx)
                })),
        );
    let content =
        plugin_ui::render_panel_contents(model, &shell.panels.mounts[&mount], body_w, window, cx);
    Some(
        vstack(0.)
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
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_exists_only_for_loaded_media_and_audio_never_has_a_picture() {
        assert_eq!(resolve_column(None, false, false), None);
        assert_eq!(resolve_column(Some(Kind::Video), true, false), None);
        let video = Column {
            picture: true,
            name: false,
            toggle: true,
        };
        for kind in [Kind::Video, Kind::Photo] {
            assert_eq!(resolve_column(Some(kind), false, false), Some(video));
            assert_eq!(
                resolve_column(Some(kind), false, true),
                Some(Column {
                    picture: false,
                    ..video
                })
            );
        }
        for picture_hidden in [false, true] {
            assert_eq!(
                resolve_column(Some(Kind::Audio), false, picture_hidden),
                Some(Column {
                    picture: false,
                    name: true,
                    toggle: false
                })
            );
        }
    }
}
