//! About, update status, project links and diagnostics.
use super::super::WindowShell;
use super::super::kit::{hbetween, text_label, vstack};
use super::super::strings::settings as s_str;
use super::{Rows, Setting};
use crate::theme::ThemeTokens;
use gpui::{
    App, Entity, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, px,
};

const REPO_URL: &str = "https://github.com/Alpenl/iris";

const RELEASES_URL: &str = "https://github.com/Alpenl/iris/releases";
const ISSUES_URL: &str = "https://github.com/Alpenl/iris/issues";
const SECURITY_URL: &str = "https://github.com/Alpenl/iris/security/advisories/new";

pub(super) fn settings_about(
    rows: &mut Rows,
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) {
    let m = model.read(cx);
    let loc = m.ui_locale();
    rows.push(
        Setting::Version,
        super::updates::render_update_section(
            model,
            m.settings().auto_update,
            m.app.updater_state(),
            loc,
            t,
        ),
    );
    for (item, id, hint, url) in [
        (Setting::Release, "about-link-releases", "", RELEASES_URL),
        (Setting::Issues, "about-link-issues", "", ISSUES_URL),
        (
            Setting::Security,
            "about-link-security",
            s_str::about_security_desc(loc),
            SECURITY_URL,
        ),
        (Setting::Repo, "about-link-repo", "", REPO_URL),
    ] {
        let mut label =
            vstack(2.)
                .flex_1()
                .min_w_0()
                .child(text_label(item.title(loc), t.text_md, t.text));
        if !hint.is_empty() {
            label = label.child(text_label(hint, t.text_sm, t.text_muted));
        }
        rows.push(
            item,
            hbetween(8.)
                .id(id)
                .w_full()
                .py(px(6.))
                .border_b_1()
                .border_color(t.line)
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .child(label)
                .child(text_label("›", t.text_md, t.text_dim))
                .on_click(move |_, _, cx| cx.open_url(url)),
        );
    }
    rows.section(s_str::account::diagnostics(loc), t);
    rows.push(Setting::Upload, super::account::report(model, t, cx));
    super::general::log_rows(rows, loc, t, cx);
    rows.plain(text_label(
        format!(
            "{} {}",
            loc.pick("插件接口", "Plugin API"),
            iris_api::PLUGIN_API_VERSION
        ),
        t.text_sm,
        t.text_dim,
    ));
}
