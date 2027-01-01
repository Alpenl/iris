//! The strip and dock are two presentations of one window-local selection.
//! A gesture can browse a mixed batch without accepting its playback order.
use super::*;
use gpui::{ScrollEvent, TouchPhase, canvas};
use kit::{Glyph, ThemeTokens};

pub(super) struct Caption {
    pub label: gpui::SharedString,
    pub tokens: ThemeTokens,
}

impl Render for Caption {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let available = f32::from(window.viewport_size().width);
        let t = self.tokens;
        div()
            .id("filmstrip-caption")
            .role(Role::Tooltip)
            .aria_label(self.label.clone())
            .max_w(px((available - 32.).clamp(48., 440.)))
            .truncate()
            .px(px(8.))
            .py(px(4.))
            .rounded(t.r_sm)
            .bg(t.surface_raised)
            .border_1()
            .border_color(t.line_strong)
            .shadow(t.popover_shadow())
            .font_family(t.font_ui)
            .text_color(t.text)
            .text_size(t.text_sm)
            .child(self.label.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PhotoGridEntry {
    pub index: usize,
    pub id: u64,
    pub current: bool,
}

/// Room for the buttons at each end of the strip.
const STRIP_SIDE: f32 = 250.;
/// The cards with the space above and below them.
const STRIP_BAND: f32 = 88.;
/// The cards on a line of their own, above the buttons.
const STRIP_ROW: f32 = 64.;

pub(super) struct Strip {
    pub focus: FocusHandle,
    pub previous: Option<WeakFocusHandle>,
    pub wheel: state::Wheel,
    initial: Option<Row>,
}

impl Strip {
    pub fn focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }
}

impl Gallery {
    pub(in crate::ui) fn want_filmstrip(&mut self, wanted: bool) {
        self.strip_wanted = wanted;
    }
}

impl Desktop {
    pub(in crate::ui) fn filmstrip_open(&self) -> bool {
        self.gallery.strip.is_some()
    }

    pub(in crate::ui) fn gallery_photo_entries(&self) -> Vec<PhotoGridEntry> {
        let gallery = &self.gallery;
        if self.gallery_stale() {
            return Vec::new();
        }
        let target = gallery.rows.target();
        let items = self.inputs.gallery_batch().items();
        let mut out = Vec::with_capacity(gallery.rows.photo_count);
        for index in 0..gallery.rows.len() {
            let Some(row) = gallery.rows.at(index) else {
                continue;
            };
            if !row.photo {
                continue;
            }
            let has_title = if let Some(album) = &gallery.album {
                album.title(row.slot).is_some()
            } else {
                items.get(row.slot).and_then(|item| item.path()).is_some()
            };
            if !has_title {
                continue;
            }
            out.push(PhotoGridEntry {
                index,
                id: row.id,
                current: target == Some(row.slot),
            });
        }
        out
    }

    pub(in crate::ui) fn gallery_photo_title(&self, index: usize) -> Option<String> {
        let gallery = &self.gallery;
        let row = gallery.rows.at(index)?;
        if let Some(album) = &gallery.album {
            album.title(row.slot).map(str::to_owned)
        } else {
            let path = self.inputs.gallery_batch().items().get(row.slot)?.path()?;
            Some(crate::startup::file_title(path))
        }
    }

    pub(in crate::ui) fn gallery_photo_art(
        &self,
        index: usize,
        width: f32,
        height: f32,
        current: bool,
        selected: bool,
        t: ThemeTokens,
    ) -> Option<Div> {
        let row = self.gallery.rows.at(index)?;
        Some(self.gallery_art(
            row,
            Glyph::Photo,
            previews::ArtSpec {
                width,
                height,
                current,
                selected,
                radius: 8.,
            },
            t,
        ))
    }

    pub(in crate::ui) fn request_gallery_previews(
        &self,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        previews::visible(
            cx.weak_entity(),
            self.gallery.mount.clone(),
            range,
            window,
            cx,
        );
    }

    pub(in crate::ui) fn open_gallery_photo(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.gallery_enabled() || self.gallery_stale() || !self.gallery.files() {
            return false;
        }
        let Some(row) = self.gallery.rows.at(index).filter(|row| row.photo) else {
            return false;
        };
        let selection = match (self.gallery.source, self.inputs.gallery_source()) {
            (None, None) => None,
            (Some(stamp), Some(browser)) => {
                let Some(selected) = stamp.selected(browser, row) else {
                    return false;
                };
                Some(selected)
            }
            _ => return false,
        };
        let previous = self.gallery.rows.selected();
        self.gallery.rows.select(index);
        self.gallery.browsed(previous, window, cx);
        if self.gallery.slideshow_active() {
            self.stop_slideshow(window, cx);
        }
        if self.gallery.album.is_some() {
            self.open_album_photo(row.slot, window, cx);
        } else if let Some(selected) = selection {
            self.open_source_row(row.slot, selected, window, cx);
        } else {
            self.open_gallery_row(row.slot, window, cx);
        }
        true
    }

    /// The strip lies under a picture, so a film has none.
    pub(in crate::ui) fn filmstrip_available(&self) -> bool {
        let gallery = &self.gallery;
        self.directory_available()
            && (gallery.strip.is_some()
                || (self.player.state().still_image
                    && !self.gallery_stale()
                    && gallery.rows.has_photos
                    && gallery.rows.len() > 1))
    }

    pub(in crate::ui) fn toggle_filmstrip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gallery_enabled() || !self.filmstrip_available() {
            return;
        }
        self.set_filmstrip(self.gallery.strip.is_none(), window, cx);
        if let Some(strip) = &self.gallery.strip {
            window.focus(&strip.focus, cx);
        }
    }

    pub(in crate::ui) fn set_filmstrip(
        &mut self,
        wanted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.gallery.strip_wanted = wanted;
        if wanted {
            // The list and the strip show the same selection.
            self.leave_files(window, cx);
        }
        self.sync_filmstrip(window, cx);
        cx.notify();
    }

    /// The strip stands under every picture that has neighbours, except
    /// beside the list of the same files.
    pub(super) fn sync_filmstrip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let opening = self.player.phase() == Phase::Opening;
        let shown = self.gallery.strip_wanted
            && self.gallery.panel.is_none()
            && self.gallery_enabled()
            && self.filmstrip_available()
            && (self.player.state().still_image || opening);
        if !shown {
            self.hide_filmstrip(window, cx);
        } else if self.gallery.strip.is_none() {
            self.gallery.mount = Mount::default();
            self.gallery.strip = Some(Strip {
                focus: cx.focus_handle().tab_index(LIST_TAB).tab_stop(true),
                previous: window.focused(cx).map(|h| h.downgrade()),
                wheel: state::Wheel::default(),
                initial: self.gallery.rows.selected(),
            });
        }
    }

    /// Whether the buttons leave room for the strip between them.
    pub(in crate::ui) fn strip_inline(&self, window: &Window) -> bool {
        let scale = self.appearance.tokens().ui_scale.max(1.);
        self.tools.room(window)[0] >= (2. * STRIP_SIDE + 3. * state::CARD) * scale
    }

    /// Height that the strip adds to the row of buttons.
    pub(in crate::ui) fn strip_height(&self, window: &Window) -> f32 {
        if self.gallery.strip.is_none() {
            0.
        } else if self.strip_inline(window) {
            let row = crate::ui::controls::dock_row_height(self.appearance.tokens());
            (STRIP_BAND - row - crate::ui::controls::DOCK_END).max(0.)
        } else {
            STRIP_ROW
        }
    }

    /// The files that the strip has room for.
    pub(super) fn strip_shown(&self, window: &Window) -> std::ops::Range<usize> {
        let room = self.tools.room(window)[0];
        let sides = if self.strip_inline(window) {
            2. * STRIP_SIDE * self.appearance.tokens().ui_scale.max(1.)
        } else {
            0.
        };
        self.gallery.rows.strip_range(room - sides)
    }

    pub(in crate::ui) fn hide_filmstrip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.gallery.focused(window);
        let Some(strip) = self.gallery.strip.take() else {
            return;
        };
        // The column may go on with the same files.
        let reason = if self.tools.open() {
            Hide::Switch
        } else {
            Hide::Close
        };
        if self.gallery.unmount(reason, window) {
            self.inputs.stop();
        }
        // Returning without a change preserves a manually scrolled list.
        // A new selection needs a visible keyboard target on first paint.
        if self.gallery.rows.selected() != strip.initial
            && let Some(index) = self.gallery.rows.cursor
        {
            self.gallery
                .scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
        if focused {
            self.restore_gallery_focus(strip.previous.as_ref(), window, cx);
        }
        cx.notify();
    }

    fn strip_live(&self, mount: &Mount) -> bool {
        self.gallery_enabled() && self.gallery.strip.is_some() && self.gallery.mount.same(mount)
    }

    fn strip_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.gallery_stale() {
            return;
        }
        let Some(strip) = self.gallery.strip.as_mut() else {
            return;
        };
        if event.touch_phase == TouchPhase::Cancelled || event.touch_phase == TouchPhase::Started {
            strip.wheel = state::Wheel::default();
        }
        if event.touch_phase == TouchPhase::Cancelled {
            return;
        }
        let point = event.delta.pixel_delta(px(36.));
        let step = strip.wheel.step(point.x.into(), point.y.into());
        let rows = &mut self.gallery.rows;
        if step != 0
            && let Some(old) = rows.cursor
        {
            let next = old
                .saturating_add_signed(step)
                .min(rows.len().saturating_sub(1));
            let previous = rows.selected();
            if rows.select(next) {
                self.gallery.browsed(previous, window, cx);
            }
        }
    }

    pub(in crate::ui) fn filmstrip(&self, window: &Window, cx: &Context<Self>) -> Option<Div> {
        let gallery = &self.gallery;
        let strip = gallery.strip.as_ref()?;
        let rows = &gallery.rows;
        let stale = self.gallery_stale();
        let range = if stale {
            0..0
        } else {
            self.strip_shown(window)
        };
        let a = self.stage_appearance(cx);
        let t = a.tokens();
        let view = cx.weak_entity();
        let owner = gallery.mount.clone();
        let demand = range.clone();
        let mut list = div()
            .id(&strip.focus)
            .track_focus(&strip.focus)
            .accessibility_id("photo-filmstrip")
            .role(Role::ListBox)
            .aria_label(a.label("胶片条", "Filmstrip"))
            .aria_orientation(Orientation::Horizontal)
            .aria_description(a.label(
                "左右键移动，回车打开。F6 切换区域，Esc 收起。",
                "Use arrow keys to browse, Enter to open, F6 to move focus, Escape to close.",
            ))
            .aria_size_of_set(if stale { 0 } else { rows.len() })
            .relative()
            .flex()
            .items_center()
            .min_w_0()
            .gap(px(state::CARD_GAP))
            .overflow_hidden()
            .when(range.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(6.))
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .truncate()
                        .child(if stale {
                            a.label("目录已变化，请重新载入", "Reload the changed directory")
                        } else {
                            a.label("没有符合条件的项目", "No matching items")
                        }),
                )
            })
            .children(range.filter_map(|index| self.gallery_option(index, window, cx)))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let demand = if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                            demand
                        } else {
                            0..0
                        };
                        previews::visible(view, owner, demand, window, cx);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            );
        for (action, key) in [
            (AccessibleAction::ScrollLeft, "pageup"),
            (AccessibleAction::ScrollRight, "pagedown"),
        ] {
            let weak = cx.weak_entity();
            let mount = gallery.mount.clone();
            list = list.on_a11y_action(action, move |_, window, cx| {
                let _ = weak.update(cx, |view, cx| {
                    if view.strip_live(&mount) {
                        view.gallery_move(key, window, cx);
                    }
                });
            });
        }

        let bottom = if self.strip_inline(window) {
            20.
        } else {
            self.dock_height(false, window) - STRIP_ROW + 8.
        };
        let wheel_mount = gallery.mount.clone();
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(bottom))
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("filmstrip-overlay")
                        .relative()
                        .occlude()
                        .min_w_0()
                        .font_family(t.font_ui)
                        .text_color(t.text)
                        .on_scroll(cx.listener(move |view, event: &ScrollEvent, window, cx| {
                            if view.strip_live(&wheel_mount) {
                                view.strip_wheel(event, window, cx);
                            }
                            cx.stop_propagation();
                        }))
                        .child(list)
                        .when_some(self.gallery_retry_button(cx), |el, retry| {
                            el.child(retry.absolute().bottom(px(56.)).right_0().occlude())
                        }),
                ),
        )
    }
}
