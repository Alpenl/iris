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
    let review = center.proposal(&page, base, None).unwrap();
    (center, base, page, review)
}

#[test]
fn installed_multipage_examples_offer_only_the_player_controls_without_guest_authority() {
    use crate::ui::plugins::test_package::{KEY, SignedScriptEnv, stored_zip};
    use Command::{OpenNext, OpenPrev, ToggleFullscreen, TogglePause};
    let mut env = SignedScriptEnv::new();
    let base = Appearance::default().colors();
    let examples = [
        (
            "deep-cinema",
            "player",
            &["assets/cinema.json"][..],
            &[TogglePause, ToggleFullscreen][..],
            (Some(1), None),
        ),
        (
            "playback-desk",
            "course",
            &["assets/desk.json", "assets/notes.json"][..],
            &[OpenPrev, TogglePause, OpenNext, ToggleFullscreen][..],
            (Some(3), Some(3)),
        ),
    ];
    for (name, player, views, commands, clock) in examples {
        // Repack the repository examples, including the original localized
        // strings and auxiliary pages. Only the test issuer approves them.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/plugins")
            .join(name);
        let entries: Vec<_> = [
            "plugin.json",
            "assets/play.svg",
            "assets/locales/en.json",
            "assets/locales/zh-Hans.json",
        ]
        .into_iter()
        .chain(views.iter().copied())
        .map(|file| (file, std::fs::read(root.join(file)).unwrap()))
        .collect();
        let manifest = iris_plugin_host::manifest::parse_manifest(&entries[0].1).unwrap();
        let bytes: Vec<_> = entries
            .iter()
            .map(|(path, b)| (*path, b.as_slice()))
            .collect();
        let owner = env.install_archive(&manifest.id, &manifest.version, &stored_zip(&bytes));
        let page = env
            .center
            .snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
        let plan = env.center.proposal(&page, base, None).expect(name);
        let surface = plan.surface.as_ref().unwrap();
        assert_eq!(surface.player_page.as_deref(), Some(player));
        assert!(plan.skipped && !plan.needs_theme && !surface.content);
        assert_eq!(surface.commands, commands);
        assert_eq!((surface.position, surface.duration), clock);
        let mut edited = plan.clone();
        edited
            .surface
            .as_mut()
            .unwrap()
            .commands
            .push(Command::ToggleMute);
        assert!(
            env.center
                .activate(&page, &edited, base, Some(KEY), false)
                .is_err()
        );
        let (binding, expiry) = env
            .center
            .activate(&page, &plan, base, Some(KEY), false)
            .unwrap();
        assert!(expiry.is_none() && env.center.live_configuration(&binding));
        assert!(env.center.sessions.iter().all(|s| !s.is_active()));
        assert!(
            env.center
                .activate(&page, &plan, base, Some(KEY), false)
                .is_err()
        );
        assert!(env.center.release(&binding) && !env.center.live_configuration(&binding));
        assert!(env.center.sessions.is_empty());
    }
}

#[test]
fn all_five_declarative_themes_can_be_reviewed_from_every_builtin_palette() {
    use crate::ui::plugins::test_package::{KEY, SignedScriptEnv, stored_zip};
    let mut env = SignedScriptEnv::new();
    let examples: [&[u8]; 5] = [
        include_bytes!("../../../../../../../examples/plugins/cinema-ui/plugin.json"),
        include_bytes!("../../../../../../../examples/plugins/daylight-studio/plugin.json"),
        include_bytes!("../../../../../../../examples/plugins/nordic-glass/plugin.json"),
        include_bytes!("../../../../../../../examples/plugins/pot-studio/plugin.json"),
        include_bytes!("../../../../../../../examples/plugins/slate-minimal/plugin.json"),
    ];
    for raw in examples {
        let manifest = iris_plugin_host::manifest::parse_manifest(raw).unwrap();
        env.install_archive(
            &manifest.id,
            &manifest.version,
            &stored_zip(&[("plugin.json", raw)]),
        );
    }
    for id in iris_plugin_host::BUILTIN_THEME_IDS {
        let base = Appearance::default().with_theme(id).unwrap().colors();
        let themes = env.center.plugin_themes(ProfileMode::Normal, base);
        assert_eq!(themes.len(), examples.len(), "starting from {id}");
        for theme in themes {
            let page =
                env.center
                    .snapshot(ProfileMode::Normal, Filters::default(), Some(&theme.owner));
            let plan = env
                .center
                .proposal(&page, base, Some(&theme.owner))
                .unwrap();
            assert!(plan.theme_only && plan.needs_theme);
            let colors = plan.colors.unwrap();
            assert_eq!(
                (colors.window, colors.panel, colors.accent),
                (theme.window_rgb, theme.panel_rgb, theme.accent_rgb)
            );
            assert_eq!(colors.scrim, base.scrim);
            let (binding, _) = env
                .center
                .activate(&page, &plan, base, Some(KEY), true)
                .unwrap();
            assert!(env.center.live_configuration(&binding));
            assert!(env.center.release(&binding));
            assert!(!env.center.live_configuration(&binding));
        }
    }
    assert!(env.center.sessions.is_empty());
}

#[test]
fn installed_swatch_changes_only_this_palette_and_cannot_follow_a_reinstallation() {
    use crate::ui::plugins::test_package::{KEY, SignedScriptEnv, scan, stored_zip};
    let raw = include_bytes!("../../../../../../../examples/plugins/slate-minimal/plugin.json");
    let manifest = iris_plugin_host::manifest::parse_manifest(raw).unwrap();
    let mut env = SignedScriptEnv::new();
    let owner = env.install_archive(
        &manifest.id,
        &manifest.version,
        &stored_zip(&[("plugin.json", raw)]),
    );
    let mode = ProfileMode::Normal;
    let base = Appearance::default().colors();
    let page = list(&env.center, Tag::Theme);
    let swatches = env.center.plugin_themes(mode, base);
    assert_eq!(swatches.len(), 1);
    assert_eq!(swatches[0].owner, owner);
    assert!(!page.current().unwrap().permissions.any_granted());
    let plan = env.center.proposal(&page, base, Some(&owner)).unwrap();
    let preset = env.center.proposal(&page, base, None).unwrap();
    assert_eq!(preset.directory, Some(false));
    assert!(plan.theme_only && plan.needs_theme);
    assert!(plan.directory.is_none() && plan.surface.is_none());
    let palette = plan.colors.unwrap();
    assert_eq!(palette.window, swatches[0].window_rgb);
    assert_eq!(palette.line, base.line);
    assert_eq!(palette.scrim, base.scrim);
    assert!(
        env.center
            .activate(&page, &plan, base, Some(KEY), false)
            .is_err()
    );
    assert!(env.center.sessions.is_empty());
    let mut changed = plan.clone();
    changed.directory = Some(false);
    assert!(
        env.center
            .activate(&page, &changed, base, Some(KEY), true)
            .is_err()
    );
    let (first, _) = env
        .center
        .activate(&page, &plan, base, Some(KEY), true)
        .unwrap();
    let second_page = list(&env.center, Tag::Theme);
    let (second, _) = env
        .center
        .activate(&second_page, &plan, base, Some(KEY), true)
        .unwrap();
    assert!(env.center.release(&first));
    assert!(!env.center.live_configuration(&first));
    assert!(env.center.live_configuration(&second));
    assert!(
        env.center
            .revoke_plugin_permission(mode, owner.id(), Capability::UiTheme)
    );
    assert!(!env.center.live_configuration(&second));

    let old = list(&env.center, Tag::Theme);
    let selected = env.center.selected_release(KEY, &old).unwrap();
    let (controller, _) = env.center.installer(KEY, &old).unwrap();
    assert!(env.center.retire_selection(KEY, &old, &selected, false));
    controller.unwrap().uninstall(&selected).unwrap();
    scan(&mut env.center, &env.root);
    assert!(env.center.plugin_themes(mode, base).is_empty());
    let stem = format!("{}-{}", manifest.id, manifest.version);
    let archive = env
        .root
        .join("release")
        .join(stem)
        .join(format!("{}-v{}.irisplugin", manifest.id, manifest.version));
    env.store
        .install(env.store.review(&archive, &env.trust).unwrap(), &env.trust)
        .unwrap();
    scan(&mut env.center, &env.root);
    let now = list(&env.center, Tag::Theme);
    let current = &env.center.plugin_themes(mode, base)[0].owner;
    assert_eq!(current.id(), owner.id());
    assert_ne!(current, &owner);
    assert!(env.center.proposal(&now, base, Some(&owner)).is_err());
    assert!(env.center.proposal(&now, base, Some(current)).is_ok());
    assert!(
        env.center
            .activate(&now, &plan, base, Some(KEY), true)
            .is_err()
    );
    assert!(!now.current().unwrap().permissions.any_granted());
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
    assert!(!center.live_configuration(&second) && center.proposal(&now, base, None).is_err());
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
                .proposal(&center.snapshot(mode, Filters::default(), None), base, None)
                .is_err()
        );
    }
    assert!(
        PluginCenter::examples()
            .unwrap()
            .proposal(&page, base, None)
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
    assert_eq!(
        ordinary.proposal(&page, base, None).unwrap_err(),
        UNVERIFIED
    );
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
