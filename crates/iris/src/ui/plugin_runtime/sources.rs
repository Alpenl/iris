use std::time::Instant;

use super::super::{
    WindowShell,
    state::{BuiltinDialog, dialog_keys},
    views::model_listener,
};
use crate::theme::ThemeTokens;
use crate::ui::kit::{Button, form::chip_button, hstack, stable_element_id, text_label, vstack};
use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, StyleRefinement, Styled, div, px,
};
use iris_app::OpenUrlOutcome;

pub(in crate::ui) fn render_source_filters(
    model: &Entity<WindowShell>,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let filters = m.plugins().source_filters().to_vec();
    div()
        .id("source-filter-options")
        .max_h(px(144.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(6.))
        .children(filters.into_iter().map(|filter| {
            let id = filter.id;
            let selected = filter.selected;
            let mut options: Vec<(Option<String>, String)> =
                vec![(None, loc.pick("不限", "Any").into())];
            options.extend(filter.options.into_iter().map(|o| (Some(o.value), o.label)));
            vstack(4.)
                .child(text_label(filter.label, t.text_xs, t.text_dim))
                .child(div().flex().flex_wrap().gap(px(4.)).children(
                    options.into_iter().enumerate().map(|(oi, (val, label))| {
                        let active = selected == val;
                        let filter_id = id.clone();
                        chip_button(
                            SharedString::from(format!("source-filter-{filter_id}-{oi}")),
                            label,
                            active,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, _, cx| {
                                if let Some((_, out)) = this.app.select_plugin_source_filter(
                                    &filter_id,
                                    val.clone(),
                                    Instant::now(),
                                ) {
                                    this.catalog_ui.dir_focus = None;
                                    this.catalog_ui.auto_load_more_key = None;
                                    this.reset_directory_scroll();
                                    this.apply_plugin_outcome(out, None, cx);
                                }
                            },
                        ))
                    }),
                ))
        }))
}

fn selected_resolver<'a>(selected: &'a str, resolvers: &[(String, String)]) -> &'a str {
    if !resolvers.is_empty()
        && (selected == "direct" || resolvers.iter().any(|(id, _)| id == selected))
    {
        selected
    } else {
        "auto"
    }
}

pub(in crate::ui) fn render_url_resolver_choice(
    model: &Entity<WindowShell>,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let mut choices = m.plugins().window().url_resolvers(None);
    if choices.is_empty() {
        return None;
    }
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let selected = selected_resolver(m.form_value(dialog_keys::URL_RESOLVER), &choices);
    choices.insert(0, ("auto".into(), loc.pick("自动", "Auto").into()));
    choices.insert(
        1,
        (
            "direct".into(),
            loc.pick("直接播放", "Play Directly").into(),
        ),
    );
    // Resolver names and IDs are dynamic. A press must follow the plugin
    // across catalog reordering, never its former index in the row.
    let options = hstack(0.)
        .max_w_full()
        .flex_wrap()
        .border_1()
        .border_color(t.line_strong)
        .rounded(t.radius_md)
        .overflow_hidden()
        .bg(t.window_bg)
        .children(choices.into_iter().map(|(id, label)| {
            Button::surface(
                stable_element_id("url-resolver-choice", &id),
                Some(StyleRefinement::default().bg(t.hover)),
                None,
                t,
            )
            .selected(id == selected)
            .aria_label(label.clone())
            .max_w_full()
            .min_h(t.control_h_sm)
            .px(px(10.))
            .flex()
            .items_center()
            .text_size(t.text_sm)
            .text_color(if id == selected { t.text } else { t.text_dim })
            .child(label)
            .stop_mouse_down(MouseButton::Left)
            .on_click(model_listener(model, move |this, _, w, cx| {
                if !matches!(this.overlays.dialog, Some(BuiltinDialog::OpenUrl))
                    || this.overlays.dialog_in_settings != this.is_settings_window(w)
                    || this.form_value(dialog_keys::URL_RESOLVER) == id
                    || selected_resolver(&id, &this.plugins().window().url_resolvers(None)) != id
                {
                    return;
                }
                this.set_form_value(dialog_keys::URL_RESOLVER, &id);
                this.overlays.dialog_error = None;
                this.notify_ui(cx);
            }))
        }));
    Some(
        hstack(8.)
            .w_full()
            .flex_wrap()
            .justify_between()
            .child(text_label(
                loc.pick("打开方式", "Open With"),
                t.text_md,
                t.text_muted,
            ))
            .child(options)
            .into_any_element(),
    )
}

impl WindowShell {
    pub(in crate::ui) fn url_dialog_resolver(&self) -> &str {
        selected_resolver(
            self.form_value(dialog_keys::URL_RESOLVER),
            &self.plugins().window().url_resolvers(None),
        )
    }

    pub(in crate::ui) fn open_user_url(
        &mut self,
        url: &str,
        selected: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let (outcome, batch) = self.app.open_user_url(url, selected, Instant::now());
        self.apply_plugin_outcome(batch, None, cx);
        match outcome {
            OpenUrlOutcome::ValidationError(msg) => {
                self.overlays.dialog_error = Some(msg.into());
                self.notify_ui(cx);
                false
            }
            OpenUrlOutcome::OpenDirect { url } => {
                self.open_direct_stream_url(&url, None, cx);
                true
            }
            OpenUrlOutcome::ResolvedByPlugin => {
                self.notify_ui(cx);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::selected_resolver;

    #[test]
    fn hidden_or_removed_resolver_is_never_submitted() {
        let choices = [("example.video".to_owned(), "Video".to_owned())];
        assert_eq!(selected_resolver("direct", &[]), "auto");
        assert_eq!(selected_resolver("example.video", &[]), "auto");
        assert_eq!(selected_resolver("missing", &choices), "auto");
        assert_eq!(selected_resolver("auto", &choices), "auto");
        assert_eq!(selected_resolver("direct", &choices), "direct");
        assert_eq!(
            selected_resolver("example.video", &choices),
            "example.video"
        );
    }
}
