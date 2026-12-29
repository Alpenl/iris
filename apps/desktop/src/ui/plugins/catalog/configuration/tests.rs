use super::super::{Change, Filters, Status, Tag};
use super::*;
use crate::ui::kit::Appearance;
use iris_app::shortcuts::Command;
use iris_plugin_host::{
    Capability,
    grants::{Access, Requester},
};
use std::time::Duration;

fn list(center: &PluginCenter, tag: Tag) -> Snapshot {
    center.snapshot(
        ProfileMode::Normal,
        Filters {
            tag,
            status: Status::All,
        },
        None,
    )
}

#[test]
fn a_theme_needs_fresh_explicit_consent_and_stops_on_revoke() {
    let mut center = PluginCenter::examples().unwrap();
    let base = Appearance::default().colors();
    let page = list(&center, Tag::Theme);
    let review = center.proposal(&page, base).unwrap();
    assert!(page.examples && page.current().unwrap().configurable);
    assert!(review.needs_theme && review.skipped);
    assert_eq!(review.directory, Some(false));
    let palette = review.colors.unwrap();
    assert_eq!(palette.window, 0x0b0d10);
    assert_eq!(palette.scrim, base.scrim);
    assert_eq!(palette.line, base.line);
    assert!(
        center
            .activate(&page, &review, base, Some((17, 1)), false)
            .is_err()
    );
    assert!(center.sessions.is_empty());
    let (binding, expiry) = center
        .activate(&page, &review, base, Some((17, 1)), true)
        .unwrap();
    assert!(expiry.is_some_and(|end| end > Instant::now()));
    assert!(center.live_configuration(&binding));
    assert!(!center.sessions[0].is_active());
    assert!(!center.current(ProfileMode::Normal, &page));
    let now = list(&center, Tag::Preset);
    assert!(center.apply(
        ProfileMode::Normal,
        &now,
        Change::Revoke(Capability::UiTheme)
    ));
    assert!(!center.live_configuration(&binding));
    assert!(center.release(&binding));
    assert!(center.sessions.is_empty());
}

#[test]
fn an_identical_grant_cannot_restore_an_old_theme() {
    let mut center = PluginCenter::examples().unwrap();
    let base = Appearance::default().colors();
    let page = list(&center, Tag::Theme);
    let review = center.proposal(&page, base).unwrap();
    let (binding, _) = center
        .activate(&page, &review, base, Some((17, 1)), true)
        .unwrap();
    center
        .edit(|index, sessions| {
            sessions[0].revoke(Capability::UiTheme);
            sessions[0]
                .grant(
                    index,
                    Requester::User,
                    Access::local(Capability::UiTheme, Requester::User, 1, 1),
                    Instant::now() + Duration::from_secs(60),
                )
                .unwrap();
        })
        .unwrap();
    assert!(!center.live_configuration(&binding));
    assert!(center.release(&binding));
}

#[test]
fn independent_windows_release_only_their_own_view_and_disable_together() {
    let mut center = PluginCenter::examples().unwrap();
    let base = Appearance::default().colors();
    let page = list(&center, Tag::Workspace);
    let review = center.proposal(&page, base).unwrap();
    let view = review.surface.as_ref().unwrap();
    assert!(view.content && !view.left);
    assert_eq!(
        view.commands,
        [Command::TogglePause, Command::ToggleFullscreen]
    );
    assert!(!review.needs_theme && review.colors.is_none());
    let (first, expiry) = center
        .activate(&page, &review, base, Some((17, 1)), false)
        .unwrap();
    assert!(expiry.is_none());
    assert!(
        center
            .activate(&page, &review, base, Some((17, 1)), false)
            .is_err()
    );
    let fresh = list(&center, Tag::Workspace);
    let (second, _) = center
        .activate(&fresh, &review, base, Some((17, 1)), false)
        .unwrap();
    assert!(center.release(&first));
    assert!(!center.release(&first));
    assert!(center.live_configuration(&second));
    let fresh = list(&center, Tag::Workspace);
    let (third, _) = center
        .activate(&fresh, &review, base, Some((17, 1)), false)
        .unwrap();
    assert!(center.sessions.iter().all(|s| !s.is_active()));
    let now = list(&center, Tag::Workspace);
    assert!(center.apply(ProfileMode::Normal, &now, Change::Disable));
    assert!(!center.live_configuration(&second));
    assert!(!center.live_configuration(&third));
}

#[test]
fn a_reload_uninstall_or_changed_proposal_retires_the_old_authority() {
    let mut center = PluginCenter::examples().unwrap();
    let base = Appearance::default().colors();
    let page = list(&center, Tag::Workspace);
    let review = center.proposal(&page, base).unwrap();
    let mut other = review.clone();
    other.directory = Some(true);
    assert!(
        center
            .activate(&page, &other, base, Some((17, 1)), true)
            .is_err()
    );
    let (first, _) = center
        .activate(&page, &review, base, Some((17, 1)), false)
        .unwrap();
    center
        .edit(|_, sessions| sessions[0].reload(Scope::normal(17, 1, 1, 0)))
        .unwrap();
    assert!(!center.live_configuration(&first));
    assert!(!center.release(&first));
    let now = list(&center, Tag::Workspace);
    let (second, _) = center
        .activate(&now, &review, base, Some((17, 1)), false)
        .unwrap();
    assert!(center.live_configuration(&second));
    center
        .edit(|index, _| assert!(index.remove(&review.owner)))
        .unwrap();
    assert!(!center.live_configuration(&second));
    assert!(center.proposal(&now, base).is_err());
}

#[test]
fn private_safe_unverified_and_cross_center_reviews_fail_closed() {
    let center = PluginCenter::examples().unwrap();
    let base = Appearance::default().colors();
    let page = list(&center, Tag::Workspace);
    let review = center.proposal(&page, base).unwrap();
    for scope in [Scope::Private, Scope::Safe] {
        assert!(review.accept(&center.index, scope, true).is_err());
    }
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        let restricted = center.snapshot(mode, Filters::default(), None);
        assert!(center.proposal(&restricted, base).is_err());
    }
    let own_examples = PluginCenter::examples().unwrap();
    assert!(own_examples.proposal(&page, base).is_err());
    let mut ordinary = PluginCenter::for_profile(ProfileMode::Normal);
    ordinary
        .edit(|index, _| {
            index
                .register(include_bytes!(
                    "../../../../../../../examples/plugins/slate-minimal/plugin.json"
                ))
                .unwrap()
        })
        .unwrap();
    let page = list(&ordinary, Tag::Theme);
    assert!(!page.examples && !page.current().unwrap().configurable);
    assert_eq!(ordinary.proposal(&page, base).unwrap_err(), UNVERIFIED);
    assert!(ordinary.sessions.is_empty());
}

#[test]
fn declarations_and_executable_modules_do_not_authorize_a_static_window() {
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    let owner = center
        .edit(|index, _| {
            index
                .register(include_bytes!(
                    "../../../../../../../examples/plugins/content-reader/plugin.json"
                ))
                .unwrap()
        })
        .unwrap();
    assert!(center.installation((1, 1), &owner).is_none());
    assert!(!center.matches_profile(Some((1, 1))));
    let appearance = Appearance::default().colors();
    assert!(Plan::review(&center.index, &owner, None, appearance).is_err());
    let session =
        iris_plugin_host::session::Session::enabled(owner.clone(), Scope::normal(1, 1, 1, 0));
    assert!(session.configuration(&center.index, None).is_err());
    assert!(!session.is_active());
    let isolated = PluginCenter::examples().unwrap();
    let sheet = list(&isolated, Tag::Workspace);
    let reader = sheet.current().unwrap().owner.registration().unwrap();
    assert!(isolated.installation((1, 1), reader).is_none());
    assert!(isolated.scan_request((1, 1)).is_none());
}
