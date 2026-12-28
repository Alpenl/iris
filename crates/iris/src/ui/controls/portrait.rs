//! Place selected toolbar actions beside the owning source's video. The dock
//! and its overflow use the complementary slice of the same live buttons.
use gpui::{
    App, Div, Entity, InteractiveElement, ParentElement, SharedString, Styled, Window, div, px,
};
use iris_api::ToolbarButton;
use iris_core::library::Kind;

use crate::assets::{self, Icon};
use crate::theme::ThemeTokens;
use crate::ui::{
    WindowShell, chrome,
    kit::{Button, ellipsis_text, tip},
    plugin_ui::{overlay::resolve_overlay_color, plugin_icon_svg},
    views::model_listener,
};

const MAX_BUTTONS: usize = 5;

fn rail_step(scale: f32) -> f32 {
    (50. * scale).round().clamp(48., 64.)
}

// Leave the upper fifth for titles and timed comments. Keep the lower third
// clear for burned-in captions, subtitles and the floating transport bar.
fn rail_limit(height: f32, scale: f32) -> usize {
    ((height * 0.48 / rail_step(scale)).floor() as usize).min(MAX_BUTTONS)
}

fn toolbar_partition<'a>(
    buttons: impl Iterator<Item = (&'a str, &'a ToolbarButton)>,
    owner: Option<&'a str>,
    mut remaining: usize,
    rail: bool,
) -> impl Iterator<Item = (&'a str, &'a ToolbarButton)> {
    buttons.filter(move |(pid, btn)| {
        let on_rail = remaining > 0 && btn.portrait_rail && owner == Some(*pid);
        if on_rail {
            remaining -= 1;
        }
        on_rail == rail
    })
}

impl WindowShell {
    fn portrait_owner(&self) -> Option<&str> {
        if !self.is_portrait_window()
            || self.is_fullscreen()
            || self.page_open()
            || self.panels_reserve_space()
            || self.media_load_pending()
            || self.playback_view().kind() != Some(Kind::Video)
        {
            return None;
        }
        let owner = self.plugins().active_stream_meta()?.plugin_id.as_deref()?;
        self.plugins()
            .window()
            .has_active_stream_for(Some(owner))
            .then_some(owner)
    }

    pub(in crate::ui) fn toolbar_buttons_for(
        &self,
        rail: bool,
    ) -> impl Iterator<Item = (&str, &ToolbarButton)> {
        toolbar_partition(
            self.plugins()
                .window()
                .toolbar_buttons()
                .into_iter()
                .filter(|(pid, _)| self.plugin_control_visible(pid)),
            self.portrait_owner(),
            rail_limit(
                self.chrome.last_viewport_h,
                self.settings().ui_size.layout_scale(),
            ),
            rail,
        )
    }
}

pub(in crate::ui) fn render_portrait_rail(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> Option<Div> {
    let m = model.read(cx);
    if !m.is_portrait_window()
        || (m.playback_view().is_actively_playing()
            && (!m.cursor_shown()
                || !(m.dock_is_visible() || m.pointer_near_portrait_rail(window))))
        || m.has_blocking_overlay()
        || m.overlays.info_open
        || m.overlays.stats_hud_open
    {
        return None;
    }
    let mut buttons = m.toolbar_buttons_for(true).peekable();
    buttons.peek()?;
    let mut group = div()
        .flex()
        .flex_col()
        .rounded(t.radius_lg.max(px(10.)))
        .overflow_hidden()
        .bg(gpui::Rgba {
            a: t.overlay.a.min(0.68),
            ..t.overlay
        })
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation());
    let mut count = 0;
    let generation = m.plugins().window().generation();
    let step = rail_step(t.ui_scale);
    let width = (44. * t.ui_scale).round().clamp(44., 54.);
    for (pid, btn) in buttons {
        let path = btn
            .icon
            .as_deref()
            .and_then(assets::custom_icon_path)
            .unwrap_or_else(|| assets::icon_path(Icon::Puzzle));
        let tint = btn
            .color
            .as_ref()
            .map(|c| resolve_overlay_color(c, 1., t))
            .unwrap_or(if btn.active || btn.accent {
                t.accent
            } else {
                t.text
            });
        let label = btn.label.clone();
        let tooltip = btn
            .tooltip
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&label)
            .to_owned();
        let key = SharedString::from(format!("portrait-action:{pid}:{}", btn.id));
        let button = Button::surface(
            key,
            Some(gpui::StyleRefinement::default().bg(t.hover)),
            Some(gpui::StyleRefinement::default().bg(t.selected)),
            t,
        )
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(step))
        .w(px(width))
        .gap(px(2.))
        .stop_mouse_down(gpui::MouseButton::Left)
        .stop_mouse_down(gpui::MouseButton::Right)
        .tooltip(tip(tooltip, None))
        .child(plugin_icon_svg(path, t.icon_lg, tint))
        .child(
            ellipsis_text(label)
                .max_w(px(width - 4.))
                .text_size(t.text_xs)
                .text_color(t.text),
        );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let button = button.child(chrome::plugin_button_probe(
            &m.chrome.probes.portrait_buttons,
            pid,
            &btn.id,
            &btn.action_id,
        ));
        let pid = pid.to_owned();
        let id = btn.id.clone();
        let action = btn.action_id.clone();
        group = group.child(
            button.on_click(model_listener(model, move |this, _, w, cx| {
                // An episode change, revocation, or new toolbar can occur between down and up.
                let current = this.plugins().window().generation();
                if current.context == generation.context
                    && current.media == generation.media
                    && this
                        .toolbar_buttons_for(true)
                        .any(|(p, b)| p == pid && b.id == id && b.action_id == action)
                {
                    this.invoke_plugin_action(&pid, &action, w, cx);
                }
            })),
        );
        count += 1;
    }
    let top = (m.chrome.last_viewport_h * 0.68 - step * count as f32).round();
    Some(
        super::anchor_wrap(m.chrome.probes.portrait_rail.clone(), group)
            .absolute()
            .right(px(10.))
            .top(px(top)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_selected_owner_buttons_move_and_overflow_stays_in_order() {
        let button = |id: &str, portrait_rail| ToolbarButton {
            id: id.into(),
            label: id.into(),
            action_id: id.into(),
            portrait_rail,
            icon: None,
            tooltip: None,
            active: false,
            accent: false,
            color: None,
        };
        let buttons = [
            ("other", button("a", true)),
            ("source", button("b", true)),
            ("source", button("c", false)),
            ("source", button("d", true)),
            ("source", button("e", true)),
        ];
        let ids = |owner, rail| {
            toolbar_partition(buttons.iter().map(|(p, b)| (*p, b)), owner, 2, rail)
                .map(|(_, b)| b.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(Some("source"), true), ["b", "d"]);
        assert_eq!(ids(Some("source"), false), ["a", "c", "e"]);
        assert!(ids(None, true).is_empty());
        assert_eq!(ids(None, false), ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn portrait_rail_reserves_subtitle_and_transport_space() {
        assert_eq!(rail_limit(640., 1.), 5);
        assert_eq!(rail_limit(569., 1.25), 4);
        assert_eq!(rail_limit(569., 17. / 12.), 4);
        assert_eq!(rail_limit(420., 1.25), 3);
        assert_eq!(rail_limit(0., 1.), 0);
    }
}
