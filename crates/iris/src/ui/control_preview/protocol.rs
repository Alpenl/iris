//! Debug observations only. Never return the draft, selected text or clipboard.

use gpui::{Context, Window};

use super::{AREA, FIELD, ITEMS, Page, Preview, TAB_KEYS, UiLocale, UiSize, WindowShell};
use crate::ui::debug_cmd::json_bounds;
use unicode_segmentation::UnicodeSegmentation;

impl WindowShell {
    pub(in crate::ui) fn preview_command(
        &mut self,
        arg: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        match arg {
            "open" | "" if self.control_preview.is_none() => {
                if self.playback_view().kind().is_some()
                    || self.media_load_pending()
                    || self.has_blocking_overlay()
                    || self.text_inputs.is_any_focused(window)
                    || self.text_inputs.active_form_key().is_some()
                {
                    return r#"{"open":false,"ready":false,"error":"requires_idle_window"}"#.into();
                }
                let preview = Preview::new(cx);
                preview.root_focus.focus(window, cx);
                self.chrome.probes.reset_frame_anchors();
                self.chrome.render.context_menu_scene.set(false);
                self.control_preview = Some(Box::new(preview));
                self.notify_ui(cx);
            }
            "state" | "open" | "" => {}
            "close" => self.close_preview(window, cx),
            "reset" => self.reset_preview(window, cx),
            "page buttons" => self.preview_page(Page::Buttons, window, cx),
            "page forms" => self.preview_page(Page::Forms, window, cx),
            "page input" => self.preview_page(Page::Input, window, cx),
            "page content" => self.preview_page(Page::Content, window, cx),
            "page feedback" => self.preview_page(Page::Feedback, window, cx),
            _ => {
                let Some(p) = &mut self.control_preview else {
                    return r#"{"open":false,"ready":false}"#.into();
                };
                match arg {
                    "theme graphite" => p.theme = "graphite",
                    "theme paper" => p.theme = "paper",
                    "locale zh" => p.locale = UiLocale::ZhHans,
                    "locale en" => p.locale = UiLocale::En,
                    "size small" => p.size = UiSize::Small,
                    "size standard" => p.size = UiSize::Standard,
                    "size large" => p.size = UiSize::Large,
                    "size xlarge" => p.size = UiSize::XLarge,
                    _ => return r#"{"open":true,"ready":false,"error":"invalid_option"}"#.into(),
                }
                p.invalidate();
                self.notify_ui(cx);
            }
        }

        let Some(p) = &self.control_preview else {
            return r#"{"open":false,"ready":false}"#.into();
        };
        let size = window.viewport_size();
        let handle = window.focused(cx);
        let index = handle.as_ref().map_or(0, |h| h.tab_index);
        let focus = if p.menu_focus.is_focused(window) {
            "menu_panel"
        } else if self.text_inputs.form_focus.is_focused(window) {
            "field"
        } else if p.root_focus.is_focused(window) {
            "root"
        } else if index > 0 {
            TAB_KEYS.get(index as usize).copied().unwrap_or("none")
        } else {
            "none"
        };
        let bounds = p.bounds.borrow();
        let ready = bounds.contains_key(match p.page {
            Page::Buttons => "submit",
            Page::Forms => "segment",
            Page::Input if p.menu.is_some() => "item_2",
            Page::Input => "menu",
            Page::Feedback => "copy_swap",
            Page::Content => "area",
        });
        let bounds = bounds
            .iter()
            .map(|(name, rect)| format!(r#""{name}":{}"#, json_bounds(Some(*rect))))
            .collect::<Vec<_>>()
            .join(",");
        let s = &p.samples;
        let counts = TAB_KEYS[1..]
            .iter()
            .chain(&ITEMS)
            .chain(&[
                "valid",
                "busy",
                "toggle",
                "checkbox",
                "row",
                "locked",
                "segment",
                "field",
                "area_submit",
                "rich_seek",
                "rich_link",
                "rich_copy",
                "form_parent",
                "copy_a",
                "copy_b",
                "copy_fail",
            ])
            .map(|name| format!(r#""{name}":{}"#, s.count(name)))
            .collect::<Vec<_>>()
            .join(",");
        let menu_index = p
            .menu
            .as_ref()
            .map_or_else(|| "null".into(), |m| m.index.to_string());
        let area = self.form_value(AREA);
        format!(
            concat!(
                r#"{{"open":true,"ready":{},"page":"{}","theme":"{}","size":"{}","locale":"{}","#,
                r#""focus":"{}","tab_index":{},"tab_stop":{},"window":{{"w":{},"h":{}}},"#,
                r#""zoom":{},"submitted":{},"valid":{},"busy":{},"icon":{},"toggle":{},"checkbox":{},"#,
                r#""row":{},"segment":{},"locked":{},"text_chars":{},"menu_open":{},"#,
                r#""area_chars":{},"area_lines":{},"copy_fail":{},"copied":{{"copy_a":{},"copy_b":{}}},"#,
                r#""menu_index":{},"choice":{},"counts":{{{}}},"bounds":{{{}}}}}"#
            ),
            ready,
            p.page.name(),
            p.theme,
            p.size.as_str(),
            p.locale.pick("zh", "en"),
            focus,
            index,
            handle.is_some_and(|h| h.tab_stop),
            f32::from(size.width),
            f32::from(size.height),
            s.zoom(),
            s.submitted,
            s.valid,
            s.busy,
            s.icon,
            s.toggle,
            s.checkbox,
            s.row,
            s.segment,
            s.locked,
            self.form_value(FIELD).chars().count(),
            p.menu.is_some(),
            area.graphemes(true).count(),
            area.split('\n').count(),
            s.copy_fail,
            p.copied[0].get(),
            p.copied[1].get(),
            menu_index,
            s.choice,
            counts,
            bounds,
        )
    }
}
