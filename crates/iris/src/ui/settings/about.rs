//! About settings tab: Iris version summary, software auto-updates, and
//! official GitHub / plugin organization links.

use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Entity, FontWeight, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, div, px,
};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, button, ellipsis_text, hbetween, hstack, icon,
    section_label, surface_card, vstack,
};
use super::super::strings::settings as s_str;
use super::updates::render_update_section;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

const REPO_URL: &str = "https://github.com/Alpenl/iris";
const PLUGINS_ORG_URL: &str = "https://github.com/iris-plugins";
const RELEASES_URL: &str = "https://github.com/Alpenl/iris/releases";
const ISSUES_URL: &str = "https://github.com/Alpenl/iris/issues";
const SECURITY_URL: &str = "https://github.com/Alpenl/iris/security/advisories/new";

struct AboutLink {
    id: &'static str,
    glyph: Icon,
    title: &'static str,
    desc: &'static str,
    url: &'static str,
}

fn render_about_header(loc: UiLocale, t: ThemeTokens, cx: &App) -> AnyElement {
    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    let api_badge = format!("Plugin API v{}", iris_api::PLUGIN_API_VERSION);
    surface_card(6., t)
        .child(
            hstack(8.)
                .flex_wrap()
                .child(
                    div()
                        .text_size(t.text_lg)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child("Iris"),
                )
                .child(badge_pill(ver, true, t, cx))
                .child(badge_pill(api_badge, false, t, cx)),
        )
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(s_str::about_tagline(loc)),
        )
        .into_any_element()
}

fn render_link_row(link: AboutLink, loc: UiLocale, t: ThemeTokens, cx: &App) -> AnyElement {
    let mono = ThemeFonts::of(cx).mono;
    let url = link.url;
    hbetween(10.)
        .w_full()
        .py(px(6.))
        .child(
            hstack(10.)
                .flex_1()
                .min_w(px(0.))
                .child(icon(link.glyph, IconSize::Sm, t.text_dim, t))
                .child(
                    vstack(2.)
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(link.title),
                        )
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(link.desc),
                        )
                        .child(
                            hstack(0.).w_full().child(
                                ellipsis_text(url)
                                    .flex_1()
                                    .font_family(mono)
                                    .text_size(t.text_xs)
                                    .text_color(t.text_dim),
                            ),
                        ),
                ),
        )
        .child(
            button(
                link.id,
                s_str::about_open_link_btn(loc),
                ButtonVariant::Secondary,
                ButtonSize::Sm,
                t,
            )
            .flex_none()
            .on_click(move |_, _, cx| cx.open_url(url)),
        )
        .into_any_element()
}

fn render_links_section(loc: UiLocale, t: ThemeTokens, cx: &App) -> AnyElement {
    let links = [
        AboutLink {
            id: "about-link-repo",
            glyph: Icon::Globe,
            title: s_str::about_repo_title(loc),
            desc: s_str::about_repo_desc(loc),
            url: REPO_URL,
        },
        AboutLink {
            id: "about-link-org",
            glyph: Icon::Puzzle,
            title: s_str::about_org_title(loc),
            desc: s_str::about_org_desc(loc),
            url: PLUGINS_ORG_URL,
        },
        AboutLink {
            id: "about-link-releases",
            glyph: Icon::ArrowUp,
            title: s_str::about_releases_title(loc),
            desc: s_str::about_releases_desc(loc),
            url: RELEASES_URL,
        },
        AboutLink {
            id: "about-link-issues",
            glyph: Icon::Info,
            title: s_str::about_issues_title(loc),
            desc: s_str::about_issues_desc(loc),
            url: ISSUES_URL,
        },
        AboutLink {
            id: "about-link-security",
            glyph: Icon::Link,
            title: s_str::about_security_title(loc),
            desc: s_str::about_security_desc(loc),
            url: SECURITY_URL,
        },
    ];

    vstack(8.)
        .w_full()
        .child(section_label(s_str::about_links_section_label(loc), t))
        .child(
            surface_card(2., t).children(links.into_iter().enumerate().map(|(ix, link)| {
                let row = render_link_row(link, loc, t, cx);
                if ix == 0 {
                    row
                } else {
                    div()
                        .w_full()
                        .border_t_1()
                        .border_color(t.line)
                        .child(row)
                        .into_any_element()
                }
            })),
        )
        .into_any_element()
}

pub(super) fn settings_about(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    vstack(14.)
        .w_full()
        .child(render_about_header(loc, t, cx))
        .child(render_update_section(
            model,
            s.auto_update,
            m.app.updater_state(),
            loc,
            t,
        ))
        .child(render_links_section(loc, t, cx))
}
