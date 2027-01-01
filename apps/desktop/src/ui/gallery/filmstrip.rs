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

pub(super) struct Strip {
    pub focus: FocusHandle,
    close: FocusHandle,
    pub previous: Option<WeakFocusHandle>,
    pub wheel: state::Wheel,
    initial: Option<Row>,
}

impl Strip {
    pub fn focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window) || self.close.is_focused(window)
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
                framed: true,
                cover: true,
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

    pub(in crate::ui) fn filmstrip_available(&self) -> bool {
        let gallery = &self.gallery;
        self.directory_available()
            && (gallery.strip.is_some()
                || (!self.gallery_stale() && gallery.rows.has_photos && gallery.rows.len() > 1))
    }

    pub(in crate::ui) fn toggle_filmstrip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gallery_enabled() || !self.filmstrip_available() {
            return;
        }
        if self.gallery.strip.is_some() {
            self.hide_filmstrip(Hide::Close, window, cx);
            return;
        }
        self.hide_gallery(Hide::Switch, window, cx);
        let strip = Strip {
            focus: cx.focus_handle().tab_index(LIST_TAB).tab_stop(true),
            close: cx.focus_handle().tab_index(LIST_TAB + 2).tab_stop(true),
            previous: window.focused(cx).map(|h| h.downgrade()),
            wheel: state::Wheel::default(),
            initial: self.gallery.rows.selected(),
        };
        window.focus(&strip.focus, cx);
        self.gallery.mount = Mount::default();
        self.gallery.strip = Some(strip);
        cx.notify();
    }

    pub(in crate::ui) fn set_filmstrip_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if open == self.gallery.strip.is_some() {
            return;
        }
        if open {
            self.toggle_filmstrip(window, cx);
        } else {
            self.hide_filmstrip(Hide::Close, window, cx);
        }
    }

    pub(super) fn hide_filmstrip(
        &mut self,
        reason: Hide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self.gallery.focused(window);
        let Some(strip) = self.gallery.strip.take() else {
            return;
        };
        if self.gallery.unmount(reason, window) {
            self.inputs.stop();
        }
        // Returning without a change preserves a manually scrolled sidebar.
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

    pub(super) fn filmstrip(&self, strip: &Strip, window: &Window, cx: &Context<Self>) -> Div {
        let gallery = &self.gallery;
        let rows = &gallery.rows;
        let stale = self.gallery_stale();
        let range = if stale {
            0..0
        } else {
            rows.strip_range(self.gallery.room(window))
        };
        let a = self.workspace_appearance(cx);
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
            .gap(px(4.))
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

        let close_mount = gallery.mount.clone();
        let wheel_mount = gallery.mount.clone();
        let close = kit::style_icon_button(
            command_button(
                "filmstrip-close",
                a.label("收起胶片条", "Close filmstrip"),
                &strip.close,
                cx,
                move |view, window, cx| {
                    if view.strip_live(&close_mount) {
                        view.hide_filmstrip(Hide::Close, window, cx);
                    }
                },
            ),
            Glyph::Close,
            true,
            false,
            false,
            t,
        )
        .w(px(26.))
        .h(px(26.));

        let [left, right] = self.gallery.insets(window);
        div()
            .absolute()
            .left(px(left))
            .right(px(right))
            .bottom(px(12. + self.dock_clearance(window)))
            .flex()
            .justify_center()
            .child(
                div()
                    .id("filmstrip-overlay")
                    .relative()
                    .occlude()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .p(px(4.))
                    .rounded(t.r_lg)
                    .bg(t.overlay)
                    .font_family(t.font_ui)
                    .text_color(t.text)
                    .border_1()
                    .border_color(if strip.focus.is_focused(window) {
                        t.accent
                    } else {
                        t.line_strong
                    })
                    .shadow(t.elevation_shadow())
                    .on_scroll(cx.listener(move |view, event: &ScrollEvent, window, cx| {
                        if view.strip_live(&wheel_mount) {
                            view.strip_wheel(event, window, cx);
                        }
                        cx.stop_propagation();
                    }))
                    .child(list)
                    .child(close)
                    .when_some(self.gallery_retry_button(cx), |el, retry| {
                        el.child(retry.absolute().bottom(px(49.)).right_0().occlude())
                    }),
            )
    }
}
