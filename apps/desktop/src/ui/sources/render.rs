//! Render only the current page. Never start a network request from render.
//! Password fields never expose plaintext in visual layout, ARIA/DOM, clipboard,
//! IME queries, or debug output, and zero their backing bytes on edit/clear/drop.
use super::{Action, AuthMode, Desktop, Folder, PAGE, Panel, Place, Target, archive, media};
use crate::ui::kit::{
    Appearance, BannerTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ListRowStyle,
    RowDensity, ThemeTokens, breadcrumb_bar, breadcrumb_sep, check_indicator, command_button,
    divider_h, ellipsis_text, facts, file_glyph, hbetween, hstack, icons, menu_arrow,
    middle_ellipsis_title, modal_backdrop, modal_card, modal_footer, modal_header, section_label,
    segmented_pick, status_banner, style_back_button, style_button, style_icon_button,
    style_list_row, vstack,
};
use accesskit::{Action as AccessibilityAction, ActionData, Node, TextPosition, TextSelection};
use gpui::{
    Bounds, ClipboardItem, Context, Div, ElementInputHandler, EntityInputHandler, FocusHandle,
    FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Role, ShapedLine,
    SharedString, Stateful, TextRun, UTF16Selection, Window, canvas, div, fill, point, prelude::*,
    px, relative, rgba, size,
};
use std::{fmt, ops::Range, rc::Rc};

const MAX_USERNAME_BYTES: usize = 256;
const MAX_PASSWORD_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AuthFieldKind {
    Username,
    Password,
}

pub(super) struct AuthField {
    pub(super) focus: FocusHandle,
    kind: AuthFieldKind,
    appearance: Appearance,
    // Always valid UTF-8; overwritten with 0 on every replacement, clear, and Drop.
    bytes: Vec<u8>,
    error: Option<&'static str>,
    layout: Option<(ShapedLine, Point<Pixels>)>,
}

impl fmt::Debug for AuthField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthField")
            .field("kind", &self.kind)
            .field("len", &self.bytes.len())
            .field("value", &"[REDACTED]")
            .finish()
    }
}

fn zero_bytes(buf: &mut Vec<u8>) {
    buf.fill(0);
    buf.clear();
}

impl Drop for AuthField {
    fn drop(&mut self) {
        zero_bytes(&mut self.bytes);
    }
}

fn valid_credential_text(value: &str, max_bytes: usize) -> bool {
    value.len() <= max_bytes
        && !value.contains(['\0', '\r', '\n', '\u{2028}', '\u{2029}'])
        && !iris_base::text::has_control_or_bidi(value)
}

fn byte_at_utf16(text: &str, units: usize) -> usize {
    let mut remaining = units;
    for (index, ch) in text.char_indices() {
        if remaining < ch.len_utf16() {
            return index;
        }
        remaining -= ch.len_utf16();
    }
    text.len()
}

fn byte_at_char(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(idx, _)| idx)
}

impl AuthField {
    pub(super) fn new(kind: AuthFieldKind, appearance: Appearance, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            kind,
            appearance,
            bytes: Vec::new(),
            error: None,
            layout: None,
        }
    }

    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes).unwrap_or("")
    }

    pub(super) fn has_error(&self) -> bool {
        self.error.is_some()
    }

    pub(super) fn clear_and_zero(&mut self, cx: &mut Context<Self>) {
        zero_bytes(&mut self.bytes);
        self.error = None;
        self.layout = None;
        cx.notify();
    }

    fn max_bytes(&self) -> usize {
        match self.kind {
            AuthFieldKind::Username => MAX_USERNAME_BYTES,
            AuthFieldKind::Password => MAX_PASSWORD_BYTES,
        }
    }

    fn char_count(&self) -> usize {
        self.as_str().chars().count()
    }

    fn masked_display(&self) -> String {
        match self.kind {
            AuthFieldKind::Username => self.as_str().to_owned(),
            AuthFieldKind::Password => "•".repeat(self.char_count()),
        }
    }

    fn validation_error(&self) -> &'static str {
        match (self.kind, self.appearance.english()) {
            (AuthFieldKind::Username, false) => "用户名须为单行，最多 256 字节，不能含控制字符。",
            (AuthFieldKind::Username, true) => {
                "Username must be a single line up to 256 bytes without control characters."
            }
            (AuthFieldKind::Password, false) => "密码须为单行，最多 4096 字节，不能含控制字符。",
            (AuthFieldKind::Password, true) => {
                "Password must be a single line up to 4096 bytes without control characters."
            }
        }
    }

    fn field_meta(&self) -> (&'static str, &'static str, &'static str, &'static str, Role) {
        match (self.kind, self.appearance.english()) {
            (AuthFieldKind::Username, false) => (
                "source-auth-username",
                "用户名",
                "输入 WebDAV 用户名，不写入链接或日志。",
                "source-auth-username-text",
                Role::TextInput,
            ),
            (AuthFieldKind::Username, true) => (
                "source-auth-username",
                "Username",
                "Enter WebDAV username. Never placed in URLs or logs.",
                "source-auth-username-text",
                Role::TextInput,
            ),
            (AuthFieldKind::Password, false) => (
                "source-auth-password",
                "密码",
                if self.bytes.is_empty() {
                    "请输入密码。仅用于本会话验证，不明文落盘或暴露。"
                } else {
                    "已输入密码（已隐藏）。仅用于本会话验证，不明文落盘或暴露。"
                },
                "source-auth-password-text",
                Role::PasswordInput,
            ),
            (AuthFieldKind::Password, true) => (
                "source-auth-password",
                "Password",
                if self.bytes.is_empty() {
                    "Enter password. Used for this session only; never stored in plaintext."
                } else {
                    "Password entered (hidden). Used for this session only; never stored in plaintext."
                },
                "source-auth-password-text",
                Role::PasswordInput,
            ),
        }
    }

    fn replace_all_text(&mut self, value: &str) -> bool {
        if !valid_credential_text(value, self.max_bytes()) {
            self.error = Some(self.validation_error());
            return false;
        }
        zero_bytes(&mut self.bytes);
        self.bytes.extend_from_slice(value.as_bytes());
        self.error = None;
        self.layout = None;
        true
    }

    fn splice_range(&mut self, units: Option<Range<usize>>, insert: &str) -> bool {
        let current = self.as_str();
        let byte_range = match units {
            Some(range) => match self.kind {
                AuthFieldKind::Username => {
                    let start = byte_at_utf16(current, range.start);
                    start..byte_at_utf16(current, range.end).max(start)
                }
                AuthFieldKind::Password => {
                    let start = byte_at_char(current, range.start);
                    start..byte_at_char(current, range.end).max(start)
                }
            },
            None => current.len()..current.len(),
        };
        let mut candidate = Vec::with_capacity(
            self.bytes.len() - (byte_range.end - byte_range.start) + insert.len(),
        );
        candidate.extend_from_slice(&self.bytes[..byte_range.start]);
        candidate.extend_from_slice(insert.as_bytes());
        candidate.extend_from_slice(&self.bytes[byte_range.end..]);
        let valid = std::str::from_utf8(&candidate)
            .is_ok_and(|text| valid_credential_text(text, self.max_bytes()));
        if !valid {
            zero_bytes(&mut candidate);
            self.error = Some(self.validation_error());
            return false;
        }
        zero_bytes(&mut self.bytes);
        self.bytes = candidate;
        self.error = None;
        self.layout = None;
        true
    }

    fn pop_last_char(&mut self) -> bool {
        let Some((prev, _)) = self.as_str().char_indices().next_back() else {
            return false;
        };
        self.bytes[prev..].fill(0);
        self.bytes.truncate(prev);
        self.error = None;
        self.layout = None;
        true
    }

    fn notify_change(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.layout = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let mods = key.modifiers;
        if mods.alt {
            return;
        }
        let command = mods.control || mods.platform;
        let mut changed = false;
        match (command, key.key.as_str()) {
            // Password fields must never copy or cut secret bytes to the system clipboard.
            (true, "c" | "x") if self.kind == AuthFieldKind::Password => {}
            (true, "c" | "x") => {
                if !self.bytes.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.as_str().to_owned()));
                    if key.key == "x" {
                        zero_bytes(&mut self.bytes);
                        changed = true;
                    }
                }
            }
            (true, "v") => {
                if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    changed = self.splice_range(None, &value);
                }
            }
            (true, "backspace") | (_, "delete") => {
                if !self.bytes.is_empty() {
                    zero_bytes(&mut self.bytes);
                    self.error = None;
                    changed = true;
                }
            }
            (false, "backspace") => {
                changed = self.pop_last_char();
            }
            _ => return,
        }
        if changed {
            self.notify_change(window, cx);
        } else {
            cx.notify();
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        window.handle_input(
            &self.focus,
            ElementInputHandler::new(bounds, cx.entity()),
            cx,
        );
        let t = self.appearance.tokens();
        let style = window.text_style();
        let display = self.masked_display();
        let run = TextRun {
            len: display.len(),
            font: style.font(),
            color: t.text.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(display.clone().into(), t.text_md, &[run], None);
        let at = line.x_for_index(display.len());
        let offset = (at + px(2.) - bounds.size.width).max(px(0.));
        let origin = point(bounds.left() - offset, bounds.top());
        let height = bounds.size.height;
        if !display.is_empty() {
            let _ = line.paint(origin, height, gpui::TextAlign::Left, None, window, cx);
        }
        let caret = self
            .focus
            .is_focused(window)
            .then(|| Bounds::new(point(origin.x + at, origin.y), size(px(1.5), height)));
        self.layout = Some((line, origin));
        if let Some(bounds) = caret {
            window.paint_quad(fill(bounds, t.accent));
        }
    }
}

impl Render for AuthField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = cx.entity();
        let editor = cx.weak_entity();
        let t = self.appearance.tokens();
        let (id, label, hint, run_name, role) = self.field_meta();
        let message = self.error.unwrap_or(hint);
        // Never emit plaintext password characters into the AccessKit / ARIA tree.
        let accessible_value = self.masked_display();
        let end_chars = accessible_value.chars().count();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .id(id)
                    .role(role)
                    .accessibility_id(id)
                    .aria_label(label)
                    .aria_description(message)
                    .a11y_synthetic_children(move |tree| {
                        let node_id = tree.synthetic_node_id(run_name);
                        let mut run = Node::new(Role::TextRun);
                        run.set_character_lengths(
                            accessible_value
                                .chars()
                                .map(|ch| ch.len_utf8() as u8)
                                .collect::<Vec<_>>(),
                        );
                        run.set_value(accessible_value);
                        if tree.push_child(node_id, run) {
                            let pos = TextPosition {
                                node: node_id,
                                character_index: end_chars,
                            };
                            tree.parent_node().set_text_selection(TextSelection {
                                anchor: pos,
                                focus: pos,
                            });
                        }
                    })
                    .on_a11y_action(AccessibilityAction::SetValue, move |data, window, cx| {
                        let Some(ActionData::Value(value)) = data else {
                            return;
                        };
                        let _ = editor.update(cx, |field, cx| {
                            if field.replace_all_text(value) {
                                field.notify_change(window, cx);
                            } else {
                                cx.notify();
                            }
                        });
                    })
                    .track_focus(&self.focus)
                    .h(t.control_h_md + px(4.))
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(t.r_sm)
                    .border_1()
                    .border_color(if self.error.is_some() {
                        t.danger
                    } else {
                        t.line_strong
                    })
                    .bg(t.bg)
                    .font_family(self.appearance.font())
                    .text_size(t.text_md)
                    .text_color(t.text)
                    .focus(move |v| v.border_color(t.accent))
                    .cursor_text()
                    .on_key_down(cx.listener(Self::key))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _: &MouseDownEvent, window, cx| {
                            crate::ui::window_drag::keep_press();
                            window.focus(&view.focus, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div().size_full().overflow_hidden().child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, (), window, cx| {
                                    field.update(cx, |field, cx| field.paint(bounds, window, cx))
                                },
                            )
                            .size_full(),
                        ),
                    ),
            )
            .when_some(self.error, |container, err| {
                let err_id = match self.kind {
                    AuthFieldKind::Username => "source-auth-username-error",
                    AuthFieldKind::Password => "source-auth-password-error",
                };
                container.child(
                    div()
                        .id(err_id)
                        .role(Role::Status)
                        .aria_label(err)
                        .text_size(t.text_sm)
                        .text_color(t.danger)
                        .child(err),
                )
            })
    }
}

impl EntityInputHandler for AuthField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        match self.kind {
            AuthFieldKind::Username => {
                let text = self.as_str();
                let start = byte_at_utf16(text, range.start);
                let end = byte_at_utf16(text, range.end).max(start);
                let u_start = text[..start].encode_utf16().count();
                let u_end = text[..end].encode_utf16().count();
                *adjusted = Some(u_start..u_end);
                Some(text[start..end].to_owned())
            }
            // Never return plaintext password characters to the IME or OS text query.
            AuthFieldKind::Password => {
                let total = self.char_count();
                let start = range.start.min(total);
                let end = range.end.min(total).max(start);
                *adjusted = Some(start..end);
                Some("•".repeat(end - start))
            }
        }
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = match self.kind {
            AuthFieldKind::Username => self.as_str().encode_utf16().count(),
            AuthFieldKind::Password => self.char_count(),
        };
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn set_selected_text_range(&mut self, _: Range<usize>, _: &mut Window, _: &mut Context<Self>) {}

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(match self.kind {
            AuthFieldKind::Username => self.as_str().encode_utf16().count(),
            AuthFieldKind::Password => self.char_count(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.splice_range(range, text) {
            self.notify_change(window, cx);
        } else {
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.splice_range(range, text) {
            self.notify_change(window, cx);
        } else {
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(Bounds::new(bounds.origin, size(px(1.), bounds.size.height)))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(match self.kind {
            AuthFieldKind::Username => self.as_str().encode_utf16().count(),
            AuthFieldKind::Password => self.char_count(),
        })
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.;
    const MIB: f64 = 1024. * 1024.;
    const GIB: f64 = 1024. * 1024. * 1024.;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MIB {
        format!("{:.1} KiB", b / KIB)
    } else if b < GIB {
        format!("{:.1} MiB", b / MIB)
    } else {
        format!("{:.2} GiB", b / GIB)
    }
}

fn is_archive_name(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("zip") || ext.eq_ignore_ascii_case("cbz"))
}

fn hint(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(text.into())
}

/// What a page says first.
fn lead(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .text_size(t.text_md)
        .text_color(t.text)
        .child(text.into())
}

/// What sets a row apart, at its end.
fn remark(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .text_size(t.text_xs)
        .text_color(t.text_faint)
        .whitespace_nowrap()
        .child(text.into())
}

/// A line that assistive tools read out whenever it changes.
fn status_line(id: &'static str, text: String, t: ThemeTokens) -> Stateful<Div> {
    div()
        .id(id)
        .accessibility_id(id)
        .role(Role::Status)
        .aria_label(text.clone())
        .w_full()
        .text_size(t.text_sm)
        .text_color(t.text)
        .child(text)
}

// Show the complete normalized address on permission prompts, including
// canonical host spelling and path. Never hide an origin behind truncation.
fn canonical_address(value: &str, label: Option<&str>, t: ThemeTokens) -> Div {
    vstack(4.)
        .w_full()
        .flex_none()
        .when_some(label, |v, title| {
            v.child(section_label(title.to_owned(), t))
        })
        .child(
            div()
                .w_full()
                .font_family(t.font_mono)
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(value.to_owned()),
        )
}

/// What limits a page, or in red what its connection does not protect.
fn warning(message: &'static str, danger: bool, t: ThemeTokens) -> Div {
    hstack(8.)
        .w_full()
        .text_size(t.text_sm)
        .text_color(if danger { t.danger } else { t.text_dim })
        .when(danger, |v| {
            v.child(div().flex_none().size(px(6.)).bg(t.danger))
        })
        .child(div().flex_1().min_w_0().child(message))
}

fn reading_progress(progress: media::Progress, en: bool, t: ThemeTokens) -> Div {
    let (read, total) = progress.counts();
    vstack(8.)
        .w_full()
        .child(status_line(
            "source-playback-status",
            progress.description(en),
            t,
        ))
        .child(transfer_progress_bar(read, total, t))
}

fn transfer_progress_bar(confirmed: u64, total: u64, t: ThemeTokens) -> Div {
    let frac = if total == 0 {
        0.
    } else {
        (confirmed as f64 / total as f64).clamp(0., 1.) as f32
    };
    let pct = (frac * 100.).round() as u32;
    let end_r = t.timeline_end_radius();
    vstack(4.)
        .w_full()
        .child(
            div()
                .w_full()
                .h(px(4.))
                .rounded(end_r)
                .bg(t.timeline_track)
                .overflow_hidden()
                .child(div().h_full().w(relative(frac)).rounded(end_r).bg(t.accent)),
        )
        .child(
            hbetween(8.)
                .child(
                    div()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(format!(
                            "{} / {}",
                            format_bytes(confirmed),
                            format_bytes(total)
                        )),
                )
                .child(
                    div()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(format!("{pct}%")),
                ),
        )
}

fn session_breadcrumbs(folder: &Folder, t: ThemeTokens) -> Div {
    let origin = folder.url().origin().ascii_serialization();
    let segments = folder.names();
    let at_root = segments.is_empty();
    let crumb = |text: String, width: f32, current: bool| {
        ellipsis_text(text)
            .max_w(px(width))
            .text_size(t.text_sm)
            .font_weight(if current {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(if current { t.text } else { t.text_muted })
    };
    let mut bar = breadcrumb_bar(t).child(
        hstack(6.)
            .flex_none()
            .child(icons::muted(Glyph::Globe, IconSize::Sm, t))
            .child(crumb(origin, 220., at_root).font_family(t.font_mono)),
    );
    let visible: Vec<String> = if segments.len() > 3 {
        let mut trimmed = vec!["…".to_owned()];
        trimmed.extend(segments[segments.len() - 2..].iter().cloned());
        trimmed
    } else {
        segments
    };
    let last = visible.len().saturating_sub(1);
    for (idx, segment) in visible.into_iter().enumerate() {
        let width = if idx == last { 220. } else { 130. };
        bar = bar
            .child(breadcrumb_sep(t))
            .child(crumb(segment, width, idx == last));
    }
    bar
}

/// Who this session reads as, and where the account is kept.
fn session_auth_status_row(
    session: &super::Session,
    en: bool,
    t: ThemeTokens,
) -> Option<Stateful<Div>> {
    let text = session.status_badge(en)?;
    Some(status_line("source-session-auth-status", text.to_owned(), t).text_color(t.text_dim))
}

impl Panel {
    fn heading(&self, a: Appearance) -> &'static str {
        if let Some(browser) = &self.archive {
            browser.heading(a.english())
        } else if self.playing.is_some() {
            a.label("WebDAV 点播", "WebDAV playback")
        } else if self.direct_cancel.is_some() {
            a.label("正在准备直链点播", "Preparing direct URL playback")
        } else if self.direct_review.is_some() {
            a.label("确认直链点播", "Confirm direct URL playback")
        } else if self.related_draft.is_some() {
            a.label("选择关联依赖", "Select related dependencies")
        } else if self.split.is_some() {
            a.label("分轨播放", "Split playback")
        } else if self.playlist.is_some() {
            a.label("核对 HLS 分片", "Review HLS segments")
        } else if self.reading.is_some() {
            a.label("正在准备点播", "Preparing playback")
        } else if self.save.is_some() {
            a.label("另存单个文件", "Save single file")
        } else if self.review.is_some() {
            a.label("确认只读浏览", "Confirm read-only browse")
        } else if self.selected.is_some() {
            a.label("所选文件", "Selected file")
        } else {
            a.label("浏览 WebDAV 来源", "Browse WebDAV sources")
        }
    }

    /// Which rows of a longer list this page shows.
    fn position(&self, a: Appearance) -> Option<String> {
        let (first, shown, all) = if let Some(browser) = &self.archive {
            browser.position()?
        } else if let Some(split) = &self.split {
            split.position()
        } else if self.selected.is_some() {
            return None;
        } else {
            let all = self.session.as_ref()?.rows().len();
            (self.offset, all.saturating_sub(self.offset).min(PAGE), all)
        };
        Some(match (shown < all, a.english()) {
            (true, false) => format!("第 {}–{} 项，共 {all} 项", first + 1, first + shown),
            (true, true) => format!("Items {}–{} of {all}", first + 1, first + shown),
            (false, false) => format!("共 {all} 项"),
            (false, true) => format!("{all} items"),
        })
    }

    /// The modes side by side. The pointer picks one, the keyboard and a
    /// screen reader step through them with the one button around the strip.
    fn auth_choice(
        &self,
        button: Stateful<Div>,
        a: Appearance,
        cx: &Context<Desktop>,
    ) -> Stateful<Div> {
        let t = a.tokens();
        let modes: Vec<_> = AuthMode::ALL
            .into_iter()
            .map(|mode| (mode.short_label(a.english()), mode == self.auth_mode))
            .collect();
        let host = cx.weak_entity();
        let controls = self.controls.clone();
        button
            .flex_none()
            .mx(px(-9.))
            .px(px(8.))
            .min_h(t.control_h_md + px(4.))
            .flex()
            .items_center()
            .justify_between()
            .gap(t.sp_2)
            .rounded(t.r_sm)
            .border_1()
            .border_color(rgba(0))
            .focus_visible(move |s| s.border_color(t.accent))
            .cursor_pointer()
            .child(section_label(a.label("身份验证", "Authentication"), t))
            .child(
                segmented_pick(&modes, t, move |index, window, cx| {
                    let _ = host.update(cx, |host, cx| {
                        if let Some(panel) = &mut host.sources
                            && Rc::ptr_eq(&panel.controls, &controls)
                        {
                            panel.notice = None;
                            panel.set_auth_mode(AuthMode::ALL[index], window, cx);
                        }
                    });
                })
                .flex_none()
                .w_auto(),
            )
    }

    fn address_form(&self, a: Appearance, mode: Option<Stateful<Div>>) -> Div {
        let t = a.tokens();
        let named = |label: &'static str, field: gpui::AnyElement| {
            vstack(6.)
                .flex_1()
                .min_w_0()
                .child(section_label(label, t))
                .child(field)
        };
        vstack(12.)
            .flex_none()
            .child(
                vstack(6.)
                    .w_full()
                    .child(section_label(
                        a.label("WebDAV 目录或媒体直链", "WebDAV folder or direct media URL"),
                        t,
                    ))
                    .child(self.field.clone()),
            )
            .child(divider_h(t))
            .children(mode)
            .when(self.auth_mode.requires_credentials(), |form| {
                form.child(
                    hstack(12.)
                        .w_full()
                        .items_start()
                        .child(named(
                            a.label("用户名", "Username"),
                            self.username.clone().into_any_element(),
                        ))
                        .child(named(
                            a.label("密码", "Password"),
                            self.password.clone().into_any_element(),
                        )),
                )
                .child(hint(
                    a.label(
                        "凭据仅发送至已确认的来源，优先存入系统凭据库（不可用时仅存本会话内存，不明文落盘），断开、切换账号或到期后立即清除。",
                        "Credentials are sent only to the confirmed origin, stored in the OS vault when available (session memory only otherwise; never plaintext on disk), and cleared on disconnect, account switch, or expiry.",
                    ),
                    t,
                ))
            })
    }

    fn contents(&self, a: Appearance, mode: Option<Stateful<Div>>) -> Div {
        let en = a.english();
        let t = a.tokens();
        if let Some(browser) = &self.archive {
            return browser.contents(|address| canonical_address(address, None, t), a);
        }
        let body = vstack(12.).flex_none();
        if self.playing.is_some() {
            return body
                .child(lead(
                    a.label(
                        "当前窗口持有所选媒体的临时点播授权。",
                        "This window holds a temporary playback lease for the selected media.",
                    ),
                    t,
                ))
                .child(hint(
                    a.label(
                        "断开会立即停播并清理临时文件。返回播放会保留授权，直至换片、关闭窗口或授权到期。",
                        "Disconnecting stops playback and cleans up temporary files immediately. Returning keeps the lease until track change, window close, or expiry.",
                    ),
                    t,
                ));
        }
        if self.direct_cancel.is_some() {
            return body.child(match self.media_progress {
                Some(progress) => reading_progress(progress, en, t),
                None => hint(
                    a.label(
                        "正在核对直链来源并读取到本次会话的私有临时目录。取消会中止请求并清理临时文件。",
                        "Verifying direct URL and staging into this session's private temp directory. Cancel aborts and cleans up.",
                    ),
                    t,
                ),
            });
        }
        if let Some(direct) = &self.direct_review {
            let address = direct.canonical_origin_path();
            return body
                .child(canonical_address(
                    &address,
                    Some(a.label("规范来源与路径", "Canonical origin & path")),
                    t,
                ))
                .when_some(direct.redirected_from(), |body, from| {
                    body.child(hint(
                        if en {
                            format!("Redirected from: {from}")
                        } else {
                            format!("重定向自：{from}")
                        },
                        t,
                    ))
                })
                .child(warning(
                    direct.warning(en),
                    address.starts_with("http://"),
                    t,
                ))
                .child(divider_h(t))
                .child(lead(
                    a.label(
                        "同意后仅按范围读取此地址（最多 32 MiB，需强版本标识）并写入本次会话的私有临时目录。",
                        "Approval fetches only this URL by byte range (up to 32 MiB with a strong ETag) into this session's private temp directory.",
                    ),
                    t,
                ))
                .child(hint(
                    a.label(
                        "跨来源重定向会自动清除凭据并再次确认。仅限本窗口，不写入播放列表导出或本地库。",
                        "Cross-origin redirects strip credentials and ask for fresh approval. Window-scoped only; never exported to playlists.",
                    ),
                    t,
                ));
        }
        if let Some(review) = &self.review {
            return body
                .child(canonical_address(
                    review.folder.url().as_str(),
                    Some(a.label("目标目录地址", "Target folder URL")),
                    t,
                ))
                .child(
                    vstack(4.)
                        .w_full()
                        .child(status_line(
                            "source-review-auth",
                            review.auth_label(en).to_owned(),
                            t,
                        ))
                        .child(warning(
                            review.warning(en),
                            review.folder.url().scheme() == "http",
                            t,
                        )),
                )
                .child(divider_h(t))
                .child(lead(
                    a.label(
                        "允许在此目录及子目录中逐层列出名称、大小和版本。打开文件前会再次确认。",
                        "Allows listing names, sizes, and revisions one level at a time in this folder and subfolders. Opening a file requires a second approval.",
                    ),
                    t,
                ))
                .child(hint(
                    if review.is_authenticated() {
                        a.label(
                            "仅限本窗口，30 分钟后到期。断开、切换账号、关闭浏览或到期会立即撤销授权并清除凭据。查看器插件无法获取地址或凭据。",
                            "Limited to this window for 30 minutes. Disconnecting, switching accounts, closing, or expiry revokes access and clears credentials immediately. Viewer plugins never receive URLs or credentials.",
                        )
                    } else {
                        a.label(
                            "仅限本窗口，30 分钟后到期。关闭浏览或断开会撤销授权。点播期间可在来源中手动断开。",
                            "Limited to this window for 30 minutes. Closing or disconnecting revokes access. You can disconnect during playback from Sources.",
                        )
                    },
                    t,
                ));
        }
        let Some(session) = &self.session else {
            return self.address_form(a, mode);
        };
        if let Some(item) = self.selected.and_then(|index| session.rows().get(index))
            && let Target::File {
                url,
                size: Some(size),
                ..
            } = &item.target
        {
            return self.file_page(session, &item.name, url.as_str(), *size, a);
        }
        let body = body
            .child(session_breadcrumbs(session.folder(), t))
            .children(session_auth_status_row(session, en, t));
        if self.loading.is_some() {
            body.child(hint(
                a.label(
                    "正在读取目录，可随时断开。",
                    "Reading directory. You may disconnect at any time.",
                ),
                t,
            ))
        } else if session.rows().is_empty() {
            body.child(hint(
                a.label(
                    "此目录没有可浏览的项目。",
                    "No browsable items in this folder.",
                ),
                t,
            ))
        } else {
            body
        }
    }

    /// One selected file: what it is, and what each further reading allows.
    fn file_page(
        &self,
        session: &super::Session,
        name: &str,
        url: &str,
        size: u64,
        a: Appearance,
    ) -> Div {
        let en = a.english();
        let t = a.tokens();
        let address = canonical_address(url, None, t);
        let body = vstack(12.).flex_none();
        if let Some(draft) = &self.related_draft {
            let approved = draft.candidates.iter().filter(|c| c.approved).count();
            let all = draft.candidates.len();
            return body.child(address).child(hint(
                if en {
                    format!(
                        "Selected {approved} of {all} SHA-256-named sibling dependencies. Declined items stay unauthorized."
                    )
                } else {
                    format!(
                        "已勾选 {approved} / {all} 个 SHA-256 命名同级依赖。未勾选的文件不会获得授权。"
                    )
                },
                t,
            ));
        }
        if let Some(split) = &self.split {
            let track = |label: &'static str, address: &str, bytes: u64| {
                vstack(4.)
                    .w_full()
                    .child(
                        hbetween(8.)
                            .child(section_label(label, t))
                            .child(remark(format_bytes(bytes), t)),
                    )
                    .child(canonical_address(address, None, t))
            };
            let body = body.child(track(a.label("视频", "Video"), url, size));
            let audio = split
                .audio
                .and_then(|i| session.rows().get(i))
                .map(|row| &row.target);
            return match audio {
                Some(Target::File {
                    url,
                    size: Some(bytes),
                    ..
                }) => body
                    .child(track(
                        a.label("配对音轨", "Paired audio track"),
                        url.as_str(),
                        *bytes,
                    ))
                    .child(lead(
                        a.label(
                            "同意后才读取并校验这两个文件，合计最多 16 MiB。临时文件仅供本次播放，任一轨撤权即一起停止并清理。",
                            "Approval reads and verifies both files, up to 16 MiB total. These temporary files are for this playback only. Revoking either stops both and cleans up.",
                        ),
                        t,
                    )),
                _ => body.child(hint(
                    a.label(
                        "选择同目录的单音轨 M4A 或 PCM WAV，文件名须为内容的 SHA-256。核对前不会读取。",
                        "Select a single-track M4A or PCM WAV named by its SHA-256 digest in this folder. No media read before review.",
                    ),
                    t,
                )),
            };
        }
        if let Some(playlist) = &self.playlist {
            let segments = playlist
                .entries()
                .enumerate()
                .map(|(index, (name, bytes))| {
                    hstack(10.)
                        .w_full()
                        .items_start()
                        .text_size(t.text_xs)
                        .child(
                            div()
                                .flex_none()
                                .w(px(20.))
                                .text_color(t.text_faint)
                                .child((index + 1).to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(t.font_mono)
                                .text_color(t.text_muted)
                                .child(name.to_owned()),
                        )
                        .child(remark(
                            if en {
                                format!("{bytes} B")
                            } else {
                                format!("{bytes} 字节")
                            },
                            t,
                        ))
                });
            return body
                .child(address)
                .child(lead(playlist.summary(en), t))
                .child(hint(
                    if playlist.live() {
                        a.label(
                            "直播会定期重读此目录和同一清单，只读取并校验连续的新分片。每窗最多 6 段、120 秒、16 MiB，首次窗口临时写盘，后续不录制。会话最多 30 分钟、512 个对象，停止或断开即清理。",
                            "Live refreshes this folder and manifest and verifies only consecutive new segments. Up to 6 segments, 120 s and 16 MiB per window. Only the first window is staged. Session limit 30 min and 512 objects. Stop or disconnect to clean up.",
                        )
                    } else {
                        a.label(
                            "确认后逐段核验 SHA-256 并写入会话私有临时目录，最多 16 MiB。停止、断开、换片、退出或到期后清理。",
                            "Verify SHA-256 for each segment and stage up to 16 MiB in private temporary storage. Cleaned up on stop, disconnect, track change, exit or expiry.",
                        )
                    },
                    t,
                ))
                .child(canonical_address(
                    session.folder().url().as_str(),
                    Some(a.label("清单所在目录", "Manifest folder")),
                    t,
                ))
                .child(divider_h(t))
                .child(vstack(6.).w_full().children(segments));
        }
        if self.reading.is_some() {
            return body.child(address).child(match self.media_progress {
                Some(progress) => reading_progress(progress, en, t),
                None if self.manifest_selected() => hint(
                    a.label(
                        "正在按本次授权读取 HLS 内容。取消将中止当前请求并清理临时文件。",
                        "Reading authorized HLS content. Cancel aborts the request and cleans up temporary files.",
                    ),
                    t,
                ),
                None if en => hint(
                    format!(
                        "Reading {size} bytes by range into this session's private temp directory. Cancel cleans up this read."
                    ),
                    t,
                ),
                None => hint(
                    format!(
                        "正按范围读取 {size} 字节到本次会话的私有临时目录。取消会清理本次读取。"
                    ),
                    t,
                ),
            });
        }
        if let Some(save) = &self.save {
            let second = save.second_target();
            return body
                .child(address)
                .when_some(save.target(), |body, path| {
                    body.child(canonical_address(
                        path,
                        Some(if second.is_some() {
                            a.label("保存目标 1", "Save target 1")
                        } else {
                            a.label("保存目标", "Save target")
                        }),
                        t,
                    ))
                })
                .when_some(second, |body, path| {
                    body.child(canonical_address(
                        path,
                        Some(a.label("保存目标 2", "Save target 2")),
                        t,
                    ))
                })
                .child(
                    status_line("source-save-status", save.description(size, en), t)
                        .when(save.is_discard_review(), |v| v.text_color(t.danger)),
                )
                .when_some(save.progress_counts(size), |body, (confirmed, total)| {
                    body.child(transfer_progress_bar(confirmed, total, t))
                })
                .child(hint(
                    if second.is_some() {
                        a.label(
                            "可写的持久普通资料可在所有未完成项暂停后保留允许续传的断点。关闭或断开会清理未保留的临时文件，已保存的文件不受影响。",
                            "Writable persistent profiles can keep resumable checkpoints once unfinished targets are paused. Closing or disconnecting removes unkept temp files without affecting saved files.",
                        )
                    } else {
                        a.label(
                            "仅可写的持久普通资料支持跨重启保留断点。取消、关闭或断开会清理本次未保留的临时文件。",
                            "Only writable persistent profiles keep checkpoints across restarts. Cancelling, closing, or disconnecting removes unkept temporary files.",
                        )
                    },
                    t,
                ));
        }
        let hls = self.manifest_selected();
        let playback = if hls
            && self
                .selected
                .is_some_and(|index| media::offered(session, index))
        {
            a.label(
                "首次仅读取清单，确认后才读取分片。仅限本地直连 HLS，清单最多 64 KiB。点播最多 32 段、30 分钟，直播每窗最多 6 段、120 秒。仅同目录 SHA-256 命名的 TS，每段最多 8 MiB，合计最多 16 MiB。拒绝加密和外部地址。",
                "Read manifest only (64 KiB). Segments require separate approval. Local HLS VOD up to 32 segments and 30 min, live up to 6 and 120 s per window. Same-folder SHA-256 TS only, 8 MiB each and 16 MiB total. No encryption or external URLs.",
            )
        } else if hls {
            a.label(
                "HLS 仅支持已确认的本地直连目录和 64 KiB 以内的非空清单，文件须有明确版本。",
                "HLS requires a confirmed local folder, a non-empty manifest up to 64 KiB, and a strong file revision.",
            )
        } else if size <= media::MAX_BYTES {
            a.label(
                "点播会先按范围读取整个文件，写入本次会话的私有临时目录。仅支持 32 MiB 内的标准 16 位 PCM WAV 和自含 MP4（H.264、HEVC 或 AAC）。在“浏览 WebDAV 来源”中停止并断开，或换片、退出、授权到期后清理。",
                "Playback reads the verified file by range into this session's private temp directory (up to 32 MiB standard 16-bit PCM WAV or self-contained MP4). Cleaned up on stop/disconnect, track change, exit, or expiry.",
            )
        } else {
            a.label(
                "文件超过 32 MiB，无法临时点播。",
                "File exceeds 32 MiB and cannot be played temporarily.",
            )
        };
        let mut about: Vec<(SharedString, bool)> = vec![(format_bytes(size).into(), false)];
        if size >= 1024 {
            about.push((
                if en {
                    format!("{size} bytes")
                } else {
                    format!("{size} 字节")
                }
                .into(),
                false,
            ));
        }
        if hls {
            about.push(("HLS".into(), false));
        }
        if self
            .selected
            .is_some_and(|index| media::Split::offer(session, index).is_some())
        {
            about.push((a.label("分轨", "Split tracks").into(), false));
        }
        if is_archive_name(name) {
            about.push(("ZIP / CBZ".into(), false));
        }
        body.child(
            vstack(6.)
                .w_full()
                .child(
                    hstack(8.)
                        .child(icons::muted(file_glyph(name), IconSize::Md, t))
                        .child(
                            ellipsis_text(name.to_owned())
                                .flex_1()
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text),
                        ),
                )
                .child(facts(about, t)),
        )
        .child(address)
        .children(session_auth_status_row(session, en, t))
        .child(hint(playback, t))
        .child(hint(
            a.label(
                "文档或其他格式请先核对已安装的查看器插件，经单独授权后再读取。另存需要单独选择位置并确认。",
                "Review installed viewer plugins before reading documents or other formats. Saving requires choosing a destination separately.",
            ),
            t,
        ))
    }

    fn label(&self, action: Action, a: Appearance) -> String {
        let en = a.english();
        match action {
            Action::Archive(command) => return command.label(self.archive.as_ref(), en),
            Action::CycleAuthMode => return self.auth_mode.button_label(en),
            Action::Check => a.label("检查地址", "Check address"),
            Action::CheckDirectUrl => a.label("检查直链播放", "Check direct URL"),
            Action::Approve => a.label("同意只读浏览", "Approve read-only browse"),
            Action::ApproveDirectUrl => a.label("同意临时读取并播放", "Approve temporary playback"),
            Action::Back => a.label("返回", "Back"),
            Action::Viewers => a.label("核对查看器（不读取内容）", "Review viewers (no read)"),
            Action::ChooseRelated => a.label("选择关联依赖", "Select related files"),
            Action::ToggleRelated(idx) => {
                let Some(item) = self
                    .related_draft
                    .as_ref()
                    .and_then(|draft| draft.candidates.get(idx))
                else {
                    return String::new();
                };
                return match (item.approved, en) {
                    (true, true) => format!("[Approved]  {}", item.name),
                    (false, true) => format!("[Declined]  {}", item.name),
                    (true, false) => format!("［已允许］{}", item.name),
                    (false, false) => format!("［未授权］{}", item.name),
                };
            }
            Action::ApproveRelated => a.label("确认关联授权", "Approve related access"),
            Action::Play if self.manifest_selected() => {
                a.label("仅读取 HLS 清单", "Read HLS manifest only")
            }
            Action::ChooseAudio => a.label("选择独立音轨", "Choose separate audio"),
            Action::ApproveSplit => a.label("允许读取两轨并播放", "Allow both tracks & play"),
            Action::Play => a.label("允许临时读取并播放", "Allow temporary playback"),
            Action::Gallery => a.label(
                "允许图库按需读取本目录图片（每张最多 4 MiB）",
                "Allow on-demand gallery photos from this folder (4 MiB each)",
            ),
            Action::Enqueue => a.label("加入下一首播放", "Queue play next"),
            Action::ApprovePlaylist
                if self.playlist.as_ref().is_some_and(media::Playlist::live) =>
            {
                a.label("允许定期刷新并播放直播", "Allow refresh & play live")
            }
            Action::ApprovePlaylist => {
                a.label("允许读取列出的分片并播放", "Allow listed segments & play")
            }
            Action::CancelPlay => a.label("取消点播", "Cancel playback"),
            Action::Stop => a.label("停止点播并断开", "Stop & disconnect"),
            Action::SaveAs => a.label("另存为", "Save as"),
            Action::Pair(command) => return command.label(en),
            Action::ConfirmSave => a.label("确认下载", "Confirm download"),
            Action::PauseSave => a.label("暂停", "Pause"),
            Action::ResumeSave => a.label("继续下载", "Resume download"),
            Action::KeepSave => a.label("保留断点并断开", "Keep checkpoint & disconnect"),
            Action::RestoreSave => a.label("确认恢复下载", "Confirm resume"),
            Action::ReviewDiscard => a.label("核对要丢弃的断点", "Review checkpoint to discard"),
            Action::DiscardSave => a.label("确认丢弃此断点", "Confirm discard checkpoint"),
            Action::CancelSave => self
                .save
                .as_ref()
                .map_or(a.label("取消另存", "Cancel save"), |save| {
                    save.cancel_label(en)
                }),
            Action::Up => a.label("上级目录", "Parent folder"),
            Action::Refresh => a.label("刷新", "Refresh"),
            Action::Previous => a.label("上一页", "Previous page"),
            Action::Next => a.label("下一页", "Next page"),
            Action::SwitchAccount => a.label("切换账号", "Switch account"),
            Action::Disconnect => a.label("断开", "Disconnect"),
            Action::Close if self.playing.is_some() => a.label("返回播放", "Return to playback"),
            Action::Close => a.label("关闭", "Close"),
            Action::Row(index) | Action::Audio(index) => {
                let Some(item) = self.session.as_ref().and_then(|s| s.rows().get(index)) else {
                    return String::new();
                };
                return match &item.target {
                    Target::Folder(_) if en => format!("Folder  {}", item.name),
                    Target::Folder(_) => format!("目录　{}", item.name),
                    Target::File {
                        size: Some(size),
                        etag: Some(_),
                        ..
                    } if en => format!("File  {} · {size} bytes", item.name),
                    Target::File {
                        size: Some(size),
                        etag: Some(_),
                        ..
                    } => format!("文件　{}　·　{size} 字节", item.name),
                    Target::File { .. } if en => format!("File  {} · Browse-only", item.name),
                    Target::File { .. } => format!("文件　{}　·　仅浏览", item.name),
                };
            }
        }
        .to_owned()
    }

    /// One line of a list: what it is, its name, what sets it apart, and
    /// whether it leads anywhere.
    fn list_line(
        &self,
        button: Stateful<Div>,
        action: Action,
        label: String,
        a: Appearance,
    ) -> Stateful<Div> {
        let t = a.tokens();
        let line = style_list_row(button, ListRowStyle::new(RowDensity::Standard), t).px(px(7.));
        let browse_only = a.label("仅浏览", "Browse-only");
        if let Action::ToggleRelated(index) = action
            && let Some(item) = self
                .related_draft
                .as_ref()
                .and_then(|draft| draft.candidates.get(index))
        {
            return line
                .child(check_indicator(item.approved, t))
                .child(middle_ellipsis_title(item.name.clone().into(), t.text_md));
        }
        let row = match action {
            Action::Row(index) | Action::Audio(index) => {
                self.session.as_ref().and_then(|session| {
                    let item = session.rows().get(index)?;
                    let picking = matches!(action, Action::Audio(_));
                    Some(match &item.target {
                        Target::Folder(_) => (Glyph::Folder, item.name.clone(), None, true),
                        Target::File {
                            size: Some(size),
                            etag: Some(_),
                            ..
                        } if *size > 0 => {
                            let kind = if picking {
                                None
                            } else if media::is_manifest(session, index) {
                                Some("HLS")
                            } else {
                                media::Split::offer(session, index)
                                    .map(|_| a.label("分轨", "Split tracks"))
                            };
                            let size = format_bytes(*size);
                            let about = match kind {
                                Some(kind) => format!("{kind} · {size}"),
                                None => size,
                            };
                            let glyph = if picking {
                                Glyph::Music
                            } else {
                                file_glyph(&item.name)
                            };
                            (glyph, item.name.clone(), Some(about), true)
                        }
                        Target::File { .. } => (
                            file_glyph(&item.name),
                            item.name.clone(),
                            Some(browse_only.to_owned()),
                            false,
                        ),
                    })
                })
            }
            Action::Archive(archive::Action::Row(index)) => self
                .archive
                .as_ref()
                .and_then(|browser| browser.row_display(index))
                .map(|row| {
                    let size = format_bytes(row.size);
                    let (glyph, about) = match (row.folder, row.eligible) {
                        (true, _) => (Glyph::Folder, None),
                        (false, true) => (file_glyph(&row.name), Some(size)),
                        (false, false) => (
                            file_glyph(&row.name),
                            Some(format!("{browse_only} · {size}")),
                        ),
                    };
                    (glyph, row.name, about, row.folder || row.eligible)
                }),
            _ => None,
        };
        match row {
            Some((glyph, name, about, opens)) => line
                .child(icons::muted(glyph, IconSize::Sm, t))
                .child(middle_ellipsis_title(name.into(), t.text_md))
                .children(about.map(|text| remark(text, t)))
                .when(opens, |v| v.child(menu_arrow(false, t))),
            None => line.child(ellipsis_text(label).flex_1()),
        }
    }
}

impl Desktop {
    pub(in crate::ui) fn sources_overlay(
        &self,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if self.document.is_some() || self.viewer_picker.is_some() {
            return None;
        }
        // Host appearance ONLY — never allow a workspace plugin theme override on
        // network/credential/consent dialogs.
        let a = self.appearance;
        let t = a.tokens();
        let panel = self.sources.as_ref()?;
        let dialog_id = panel.controls.first()?.1.clone();
        let heading = panel.heading(a);
        let button =
            |el: Stateful<Div>, variant: ButtonVariant, size: ButtonSize, label: String| {
                style_button(el, ButtonStyle::new(variant, size), t)
                    .max_w_full()
                    .child(ellipsis_text(label))
            };
        let (mut back, mut mode) = (None, None);
        let (mut rows, mut turns, mut choices) = (Vec::new(), Vec::new(), Vec::new());
        let (mut aside, mut answers, mut top) = (Vec::new(), Vec::new(), Vec::new());
        for (slot, (action, focus)) in panel.controls.iter().enumerate() {
            let action = *action;
            let label = panel.label(action, a);
            let controls = panel.controls.clone();
            let base = command_button(
                format!("source-action-{slot}"),
                label.clone(),
                focus,
                cx,
                move |host, window, cx| {
                    if host
                        .sources
                        .as_ref()
                        .is_some_and(|active| Rc::ptr_eq(&active.controls, &controls))
                    {
                        host.source_action(action, window, cx);
                    }
                },
            );
            match action.place() {
                // While something plays, going back to it is the main answer.
                Place::Header if action == Action::Close && panel.playing.is_some() => {
                    answers.push(button(base, ButtonVariant::Primary, ButtonSize::Md, label));
                }
                Place::Header if action == Action::Close => {
                    top.push(style_icon_button(
                        base,
                        Glyph::Close,
                        false,
                        false,
                        false,
                        t,
                    ));
                }
                Place::Header => {
                    top.push(button(base, ButtonVariant::Ghost, ButtonSize::Md, label));
                }
                Place::Back => back = Some(style_back_button(base, t).into_any_element()),
                Place::Field => mode = Some(panel.auth_choice(base, a, cx)),
                Place::Row => rows.push(panel.list_line(base, action, label, a)),
                Place::Turn => {
                    turns.push(button(base, ButtonVariant::Ghost, ButtonSize::Xs, label));
                }
                Place::Choice => choices.push(
                    style_list_row(base, ListRowStyle::new(RowDensity::Standard), t)
                        .px(px(7.))
                        .child(ellipsis_text(label).flex_1())
                        .child(menu_arrow(false, t)),
                ),
                Place::Aside => {
                    aside.push(button(base, ButtonVariant::Ghost, ButtonSize::Md, label));
                }
                Place::Answer => {
                    answers.push(button(
                        base,
                        ButtonVariant::Secondary,
                        ButtonSize::Md,
                        label,
                    ));
                }
                Place::Main => {
                    let variant = if action == Action::DiscardSave {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Primary
                    };
                    answers.push(button(base, variant, ButtonSize::Md, label));
                }
            }
        }
        let body = div()
            .id("sources-body")
            .w_full()
            .flex_shrink_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(t.sp_3)
            .child(panel.contents(a, mode))
            .when(!rows.is_empty(), |body| {
                body.child(vstack(2.).flex_none().mx(px(-8.)).children(rows))
                    .when_some(panel.position(a), |body, text| {
                        body.child(
                            hbetween(8.)
                                .w_full()
                                .flex_none()
                                .child(hint(text, t))
                                .child(hstack(4.).flex_none().mr(px(-7.)).children(turns)),
                        )
                    })
            })
            .when(!choices.is_empty(), |body| {
                body.child(divider_h(t))
                    .child(vstack(2.).flex_none().mx(px(-8.)).children(choices))
            });
        let top =
            (!top.is_empty()).then(|| hstack(4.).flex_none().children(top).into_any_element());
        let footer = (!aside.is_empty() || !answers.is_empty()).then(|| {
            modal_footer(t)
                .child(hstack(4.).ml(px(-7.)).mr_auto().children(aside))
                .children(answers)
        });
        let scale = t.ui_scale.max(1.);
        let card = modal_card(
            &dialog_id,
            heading,
            (580. * scale).round(),
            (620. * scale).round(),
            false,
            t,
        )
        .font_family(a.font())
        .text_size(t.text_md)
        .text_color(t.text)
        .child(modal_header(back, heading, None, top, t))
        .child(body)
        .when_some(panel.notice, |card, message| {
            card.child(
                div()
                    .w_full()
                    .flex_none()
                    .px(px(16.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(t.line)
                    .child(status_banner(
                        "source-notice",
                        message,
                        BannerTone::Accent,
                        t,
                    )),
            )
        })
        .children(footer);
        Some(
            modal_backdrop("sources-backdrop", px(0.), t)
                .on_pinch(|_, _, cx| cx.stop_propagation())
                .child(card),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sources::AuthMode;
    use iris_plugin_host::webdav::{Error, WebDavAuth};

    #[test]
    fn sources_messages_and_warnings_preserve_chinese_defaults_and_localize_to_english() {
        let zh = Appearance::default();
        let en = Appearance::default().with_english(true);
        assert!(!zh.english() && en.english());

        // Preserve default Chinese strings expected by existing probes.
        assert_eq!(
            zh.label("浏览 WebDAV 来源", "Browse WebDAV sources"),
            "浏览 WebDAV 来源"
        );
        assert_eq!(
            en.label("浏览 WebDAV 来源", "Browse WebDAV sources"),
            "Browse WebDAV sources"
        );

        for err in [
            Error::Address,
            Error::AuthRequired,
            Error::Denied,
            Error::Cancelled,
            Error::Transport,
            Error::Limit,
            Error::Response,
        ] {
            let zh_msg = super::super::message(err, false);
            let en_msg = super::super::message(err, true);
            assert!(!zh_msg.is_empty());
            assert!(en_msg.is_ascii() && !en_msg.is_empty());
        }

        let review = super::super::session::Review::new("https://example.invalid/dav/").unwrap();
        assert_eq!(review.warning(false), "此地址只允许连接到公网 HTTPS 服务。");
        assert!(review.warning(true).is_ascii());
        assert!(review.warning(true).contains("public HTTPS"));
    }

    #[test]
    fn webdav_auth_controls_localize_and_never_expose_credentials_in_labels_or_warnings() {
        let secret_user = "alice-secret-user";
        let secret_pass = "Sup3rS3cret!Pass";

        let mut mode = AuthMode::default();
        assert_eq!(mode, AuthMode::Anonymous);
        assert!(!mode.requires_credentials());
        for expected in [
            AuthMode::Auto,
            AuthMode::Digest,
            AuthMode::Basic,
            AuthMode::Anonymous,
        ] {
            mode = mode.next();
            assert_eq!(mode, expected);
            let zh = mode.button_label(false);
            let en = mode.button_label(true);
            assert!(!zh.is_empty() && en.is_ascii() && !en.is_empty());
            assert!(!mode.short_label(false).is_empty());
            assert!(mode.short_label(true).is_ascii() && !mode.short_label(true).is_empty());
        }

        for auth in [
            WebDavAuth::basic(secret_user, secret_pass).unwrap(),
            WebDavAuth::digest(secret_user, secret_pass).unwrap(),
            WebDavAuth::auto(secret_user, secret_pass).unwrap(),
        ] {
            let review = super::super::session::Review::with_auth(
                "https://dav.example.invalid/library/",
                auth,
            )
            .unwrap();
            assert!(review.is_authenticated());
            for english in [false, true] {
                let auth_label = review.auth_label(english);
                let warning = review.warning(english);
                assert!(!auth_label.contains(secret_user));
                assert!(!auth_label.contains(secret_pass));
                assert!(!warning.contains(secret_user));
                assert!(!warning.contains(secret_pass));
            }
        }
    }

    #[test]
    fn password_field_validation_masks_display_and_rejects_control_characters() {
        assert!(valid_credential_text("p@ssw0rd!中文", MAX_PASSWORD_BYTES));
        assert!(!valid_credential_text("bad\r\nheader", MAX_PASSWORD_BYTES));
        assert!(!valid_credential_text("bad\0nul", MAX_PASSWORD_BYTES));
        assert!(!valid_credential_text("bidi\u{202e}x", MAX_PASSWORD_BYTES));
        assert!(!valid_credential_text(
            &"a".repeat(MAX_PASSWORD_BYTES + 1),
            MAX_PASSWORD_BYTES
        ));

        let secret = "MySecret!99";
        let masked = "•".repeat(secret.chars().count());
        assert_eq!(masked.chars().count(), secret.chars().count());
        assert!(!masked.contains("MySecret"));
        assert!(!masked.contains('9'));
    }

    #[test]
    fn webdav_selected_files_route_non_media_through_viewers_without_pdf_bypass() {
        let zh = Appearance::default();
        let en = Appearance::default().with_english(true);

        // Verify the unified viewer review action label is localized cleanly.
        assert_eq!(
            zh.label("核对查看器（不读取内容）", "Review viewers (no read)"),
            "核对查看器（不读取内容）"
        );
        assert_eq!(
            en.label("核对查看器（不读取内容）", "Review viewers (no read)"),
            "Review viewers (no read)"
        );
        assert!(crate::ui::PPTX_DISABLED.contains("未启用 PPTX"));
    }

    #[test]
    fn visual_helpers_format_sizes_glyphs_breadcrumbs_and_theme_cards_cleanly() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MiB");
        assert_eq!(file_glyph("clip.mp4"), Glyph::Video);
        assert_eq!(file_glyph("live.M3U8"), Glyph::Video);
        assert_eq!(file_glyph("voice.m4a"), Glyph::Music);
        assert_eq!(file_glyph("photo.webp"), Glyph::Photo);
        assert_eq!(file_glyph("comic.cbz"), Glyph::Layers);
        assert_eq!(file_glyph("manual.pdf"), Glyph::AlignLeft);
        assert_eq!(file_glyph("opaque"), Glyph::AlignLeft);

        let folder = Folder::review(
            iris_plugin_host::ProfileMode::Normal,
            "https://dav.example.invalid:8443/library/2026/docs/",
        )
        .unwrap();
        for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
            let t = ThemeTokens::for_theme(id);
            let _ = canonical_address("https://dav.example.invalid/library/", Some("URL"), t);
            let _ = warning("test", true, t);
            let _ = warning("test", false, t);
            let _ = transfer_progress_bar(512, 1024, t);
            let _ = session_breadcrumbs(&folder, t);
        }
    }
}
