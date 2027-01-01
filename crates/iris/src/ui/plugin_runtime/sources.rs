use std::time::Instant;

use super::super::{WindowShell, views::model_listener};
use crate::theme::ThemeTokens;
use crate::ui::kit::form::chip_button;
use gpui::{
    App, Context, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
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
        // Plugin filter groups wrap on narrow sidebars; reserve enough height for
        // category, personal, and action filters while keeping a scroll fallback
        // for unusually short windows.
        // Allow the category, personal, and action groups to fully expand even
        // when their chips wrap into several rows in a narrow sidebar. Retain a
        // scroll fallback for small windows and sources with unusually many filters.
        .max_h(px(320.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(6.))
        .children(filters.into_iter().map(|filter| {
            let id = filter.id;
            let selected = filter.selected;
            let required = filter.required;
            let mut options: Vec<(Option<String>, String)> = Vec::new();
            if !required {
                options.push((None, loc.pick("不限", "Any").into()));
            }
            options.extend(filter.options.into_iter().map(|o| (Some(o.value), o.label)));
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(filter.label),
                )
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
                                let query = if this.text_inputs.search_open {
                                    this.text_inputs.search_input.text().to_owned()
                                } else {
                                    String::new()
                                };
                                if let Some((_, out)) = this.app.select_plugin_source_filter(
                                    query,
                                    &filter_id,
                                    val.clone(),
                                    this.text_inputs.search_open,
                                    Instant::now(),
                                ) {
                                    this.catalog_ui.dir_focus_index = None;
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

pub(in crate::ui) fn render_url_resolver_choice(
    model: &Entity<WindowShell>,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let mut choices = vec![
        (
            "auto".to_owned(),
            loc.pick("自动匹配解析插件", "Auto-match Resolver Plugin")
                .to_owned(),
        ),
        (
            "direct".into(),
            loc.pick("直接播放媒体地址", "Play Media URL Directly")
                .into(),
        ),
    ];
    choices.extend(m.plugins().url_resolvers(None));
    let selected = m.form_value("url-resolver");
    let active_id = choices
        .iter()
        .find(|(id, _)| id == selected)
        .map(|(id, _)| id.as_str())
        .unwrap_or("auto")
        .to_owned();
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .child(loc.pick("打开方式", "Open With")),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .children(choices.into_iter().enumerate().map(|(i, (id, label))| {
                    let active = id == active_id;
                    chip_button(("url-resolver-choice", i), label, active, t).on_click(
                        model_listener(model, move |this, _, _, cx| {
                            this.set_form_value("url-resolver", &id);
                            this.overlays.dialog_error = None;
                            this.notify_ui(cx);
                        }),
                    )
                })),
        )
}

impl WindowShell {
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
