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

fn setup(tag: Tag) -> (PluginCenter, crate::ui::kit::Colors, Snapshot, Plan) {
    let center = PluginCenter::examples().unwrap();
    let base = Appearance::default().colors();
    let page = list(&center, tag);
    let review = center.proposal(&page, base).unwrap();
    (center, base, page, review)
}

#[test]
fn a_theme_needs_fresh_explicit_consent_and_stops_on_revoke() {
    let (mut center, base, page, review) = setup(Tag::Theme);
    assert!(page.examples && page.current().unwrap().configurable);
    assert!(review.needs_theme && review.skipped && review.directory == Some(false));
    let palette = review.colors.unwrap();
    assert_eq!(
        (palette.window, palette.scrim, palette.line),
        (0x0b0d10, base.scrim, base.line)
    );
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
    assert!(center.live_configuration(&binding) && !center.sessions[0].is_active());
    assert!(!center.current(ProfileMode::Normal, &page));
    assert!(center.apply(
        ProfileMode::Normal,
        &list(&center, Tag::Preset),
        Change::Revoke(Capability::UiTheme)
    ));
    assert!(
        !center.live_configuration(&binding)
            && center.release(&binding)
            && center.sessions.is_empty()
    );
}

#[test]
fn an_identical_grant_cannot_restore_an_old_theme() {
    let (mut center, base, page, review) = setup(Tag::Theme);
    let (binding, _) = center
        .activate(&page, &review, base, Some((17, 1)), true)
        .unwrap();
    center
        .edit(|index, sessions| {
            sessions[0].revoke(Capability::UiTheme);
            let access = Access::local(Capability::UiTheme, Requester::User, 1, 1);
            sessions[0]
                .grant(
                    index,
                    Requester::User,
                    access,
                    Instant::now() + Duration::from_secs(60),
                )
                .unwrap();
        })
        .unwrap();
    assert!(!center.live_configuration(&binding) && center.release(&binding));
}

#[test]
fn independent_windows_release_only_their_own_view_and_disable_together() {
    let (mut center, base, page, review) = setup(Tag::Workspace);
    let view = review.surface.as_ref().unwrap();
    assert!(view.content && !view.left && !review.needs_theme && review.colors.is_none());
    assert_eq!(
        view.commands,
        [Command::TogglePause, Command::ToggleFullscreen]
    );
    let (first, expiry) = center
        .activate(&page, &review, base, Some((17, 1)), false)
        .unwrap();
    assert!(
        expiry.is_none()
            && center
                .activate(&page, &review, base, Some((17, 1)), false)
                .is_err()
    );
    let act_ws = |c: &mut PluginCenter| {
        c.activate(
            &list(c, Tag::Workspace),
            &review,
            base,
            Some((17, 1)),
            false,
        )
        .unwrap()
        .0
    };
    let second = act_ws(&mut center);
    assert!(
        center.release(&first) && !center.release(&first) && center.live_configuration(&second)
    );
    let third = act_ws(&mut center);
    assert!(center.sessions.iter().all(|s| !s.is_active()));
    assert!(center.apply(
        ProfileMode::Normal,
        &list(&center, Tag::Workspace),
        Change::Disable
    ));
    assert!(!center.live_configuration(&second) && !center.live_configuration(&third));
}

#[test]
fn a_reload_uninstall_or_changed_proposal_retires_the_old_authority() {
    let (mut center, base, page, review) = setup(Tag::Workspace);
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
    assert!(!center.live_configuration(&first) && !center.release(&first));
    let now = list(&center, Tag::Workspace);
    let (second, _) = center
        .activate(&now, &review, base, Some((17, 1)), false)
        .unwrap();
    assert!(center.live_configuration(&second));
    center
        .edit(|index, _| assert!(index.remove(&review.owner)))
        .unwrap();
    assert!(!center.live_configuration(&second) && center.proposal(&now, base).is_err());
}

#[test]
fn private_safe_unverified_and_cross_center_reviews_fail_closed() {
    let (center, base, page, review) = setup(Tag::Workspace);
    for scope in [Scope::Private, Scope::Safe] {
        assert!(review.accept(&center.index, scope, true).is_err());
    }
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        assert!(
            center
                .proposal(&center.snapshot(mode, Filters::default(), None), base)
                .is_err()
        );
    }
    assert!(
        PluginCenter::examples()
            .unwrap()
            .proposal(&page, base)
            .is_err()
    );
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
    assert!(center.installation((1, 1), &owner).is_none() && !center.matches_profile(Some((1, 1))));
    assert!(Plan::review(&center.index, &owner, None, Appearance::default().colors()).is_err());
    let session = iris_plugin_host::session::Session::enabled(owner, Scope::normal(1, 1, 1, 0));
    assert!(session.configuration(&center.index, None).is_err() && !session.is_active());
    let isolated = PluginCenter::examples().unwrap();
    let sheet = list(&isolated, Tag::Workspace);
    let reader = sheet.current().unwrap().owner.registration().unwrap();
    assert!(
        isolated.installation((1, 1), reader).is_none() && isolated.scan_request((1, 1)).is_none()
    );
}
