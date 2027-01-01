use super::*;
use iris_plugin_host::grants::{Access, Requester, Scope};
use std::time::{Duration, Instant};

const READER: &[u8] =
    include_bytes!("../../../../../../examples/plugins/content-reader/plugin.json");
const WORKSPACE: &[u8] =
    include_bytes!("../../../../../../examples/plugins/playback-desk/plugin.json");
const PRESET: &[u8] =
    include_bytes!("../../../../../../examples/plugins/slate-minimal/plugin.json");

fn ready(
    index: &ManifestIndex,
    registration: &Registration,
    window: u64,
    actor: Requester,
) -> Session {
    let mut session = Session::enabled(registration.clone(), Scope::normal(1, window, 1, 1));
    session
        .grant(
            index,
            Requester::User,
            Access::local(Capability::UiSidebar, actor, 1, 1),
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
    session
}

fn installed() -> PluginCenter {
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    center
        .edit(|index, sessions| {
            let owner = index.register(READER).unwrap();
            sessions.push(ready(index, &owner, 1, Requester::User));
            sessions.push(ready(index, &owner, 2, Requester::Workflow(9)));
            index.register(PRESET).unwrap();
            index.register(WORKSPACE).unwrap();
        })
        .unwrap();
    center
}

fn show(center: &PluginCenter, tag: Tag, status: Status) -> Snapshot {
    center.snapshot(ProfileMode::Normal, Filters { tag, status }, None)
}

fn owner_of(snap: &Snapshot) -> Registration {
    snap.current()
        .unwrap()
        .owner
        .registration()
        .unwrap()
        .clone()
}

fn apply_norm(center: &mut PluginCenter, snap: &Snapshot, change: Change) -> bool {
    center.apply(ProfileMode::Normal, snap, change)
}

#[test]
fn empty_is_distinct_from_filtered_and_restricted_views() {
    let empty = PluginCenter::for_profile(ProfileMode::Normal);
    assert_eq!(
        show(&empty, Tag::All, Status::All).empty_message(),
        Some(EMPTY)
    );
    let mut center = installed();
    let ready = show(&center, Tag::Viewer, Status::Granted);
    assert_eq!(ready.items.len(), 1);
    assert_eq!(
        ready.current().unwrap().owner.id(),
        "example.content-reader"
    );
    assert_eq!(
        show(&center, Tag::Workspace, Status::Enabled).empty_message(),
        Some(NO_MATCH)
    );
    assert_eq!(show(&center, Tag::Preset, Status::Disabled).items.len(), 1);
    assert_eq!(show(&center, Tag::Command, Status::Running).items.len(), 0);
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        let isolated = center.snapshot(mode, Filters::default(), None);
        assert!(isolated.items.is_empty());
        assert!(!center.apply(mode, &ready, Change::Disable));
        center.edit(|index, _| index.declarations().len()).unwrap();
        assert!(center.current(mode, &isolated));
        assert!(!center.current(mode, &ready));
        let mut restricted = PluginCenter::for_profile(mode);
        assert!(
            restricted
                .inspect(|_, _| panic!("restricted query"))
                .is_none()
        );
        assert!(
            restricted
                .edit(|_, _| panic!("restricted mutation"))
                .is_none()
        );
        assert!(show(&restricted, Tag::All, Status::All).items.is_empty());
    }
    assert!(center.sessions.iter().all(|s| !s.is_active()));
}

#[test]
fn a_revoke_reaches_all_views_and_delayed_controls_cannot_touch_a_new_grant() {
    let mut center = installed();
    let first = show(&center, Tag::Viewer, Status::Granted);
    let other = show(&center, Tag::Viewer, Status::Granted);
    let owner = owner_of(&first);
    assert!(apply_norm(
        &mut center,
        &first,
        Change::Revoke(Capability::UiSidebar)
    ));
    assert!(
        center
            .sessions
            .iter()
            .all(|s| !s.has_grant(&owner, Capability::UiSidebar))
    );
    assert!(!apply_norm(&mut center, &other, Change::Disable));
    center
        .edit(|index, sessions| sessions.push(ready(index, &owner, 3, Requester::Workflow(9))))
        .unwrap();
    let fresh = show(&center, Tag::Viewer, Status::Granted);
    assert_eq!(
        fresh.current().unwrap().permissions,
        [(Capability::UiSidebar, Grant::Delegated)]
    );
    assert!(!apply_norm(
        &mut center,
        &first,
        Change::Revoke(Capability::UiSidebar)
    ));
    assert!(!apply_norm(
        &mut center,
        &fresh,
        Change::Revoke(Capability::NetHttp)
    ));
    assert!(apply_norm(&mut center, &fresh, Change::Disable));
    assert!(center.sessions.iter().all(|s| !s.is_enabled(&owner)));
    assert!(center.index.get(&owner).is_some());
    assert_eq!(show(&center, Tag::Viewer, Status::Disabled).items.len(), 1);
}

#[test]
fn reinstallation_at_the_same_position_cannot_retarget_the_prior_panel() {
    let mut center = installed();
    let stale = show(&center, Tag::All, Status::Enabled);
    let original = owner_of(&stale);
    center
        .edit(|index, sessions| {
            for session in sessions.iter_mut() {
                session.disable();
            }
            assert!(index.remove(&original));
            let replacement = index.register(READER).unwrap();
            sessions.push(ready(index, &replacement, 1, Requester::User));
        })
        .unwrap();
    assert!(!apply_norm(&mut center, &stale, Change::Disable));
    let fresh = show(&center, Tag::All, Status::Enabled);
    assert_ne!(&owner_of(&fresh), &original);
    assert_eq!(fresh.current().unwrap().owner.id(), original.id());
}

#[test]
fn an_identical_regrant_cannot_reuse_a_rendered_action() {
    let mut center = installed();
    let before = show(&center, Tag::Viewer, Status::Granted);
    let owner = owner_of(&before);
    center
        .edit(|index, sessions| {
            sessions[0].revoke(Capability::UiSidebar);
            let access = Access::local(Capability::UiSidebar, Requester::User, 1, 1);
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
    let now = show(&center, Tag::Viewer, Status::Granted);
    assert_eq!(
        before.current().unwrap().permissions,
        now.current().unwrap().permissions
    );
    assert_eq!(owner, owner_of(&now));
    assert!(!apply_norm(
        &mut center,
        &before,
        Change::Revoke(Capability::UiSidebar)
    ));
    assert!(center.sessions[0].allows(&owner, Capability::UiSidebar));
    assert!(apply_norm(
        &mut center,
        &now,
        Change::Revoke(Capability::UiSidebar)
    ));
}

#[test]
fn stopping_or_revoking_cancels_work_in_each_window_without_starting_a_plugin() {
    for change in [Change::Disable, Change::Revoke(Capability::UiSidebar)] {
        let mut center = installed();
        let calls = center
            .edit(|index, sessions| {
                [Requester::User, Requester::Workflow(9)]
                    .into_iter()
                    .enumerate()
                    .map(|(i, actor)| {
                        let access = Access::local(Capability::UiSidebar, actor, 1, 1);
                        let binding = sessions[i].bind(index, access).unwrap();
                        sessions[i]
                            .begin(
                                index,
                                &binding,
                                Scope::normal(1, i as u64 + 1, 1, 1),
                                access,
                                Instant::now() + Duration::from_secs(60),
                            )
                            .unwrap()
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap();
        let running = show(&center, Tag::Viewer, Status::Running);
        assert_eq!(running.items.len(), 1);
        assert!(calls.iter().all(|call| !call.cancel_token().is_cancelled()));
        assert!(center.apply(ProfileMode::Normal, &running, change));
        assert!(
            calls
                .iter()
                .all(|call| call.cancel_token().is_cancelled() && call.worker().is_cancelled())
        );
        assert!(show(&center, Tag::Viewer, Status::Running).items.is_empty());
        assert!(show(&center, Tag::Viewer, Status::Granted).items.is_empty());
    }
}

#[test]
fn the_last_page_keeps_an_owner_across_filter_changes_and_falls_back_when_hidden() {
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    let last = center
        .edit(|index, sessions| {
            let mut owners = Vec::new();
            for n in 0..=PAGE_SIZE {
                let text = std::str::from_utf8(READER)
                    .unwrap()
                    .replace("example.content-reader", &format!("example.reader{n}"));
                owners.push(index.register(text.as_bytes()).unwrap());
            }
            let last = owners.pop().unwrap();
            sessions.push(ready(index, &last, 1, Requester::User));
            last
        })
        .unwrap();
    let snap_with =
        |tag, status| center.snapshot(ProfileMode::Normal, Filters { tag, status }, Some(&last));
    let all = snap_with(Tag::All, Status::All);
    assert_eq!(all.page(), PAGE_SIZE..PAGE_SIZE + 1);
    let enabled = snap_with(Tag::Command, Status::Enabled);
    assert_eq!((enabled.page(), &owner_of(&enabled)), (0..1, &last));
    let hidden = snap_with(Tag::Viewer, Status::Disabled);
    assert_eq!(hidden.page(), 0..PAGE_SIZE);
    assert_ne!(&owner_of(&hidden), &last);
}

#[test]
fn settings_summaries_audit_and_diagnostics_reuse_live_center_state() {
    use super::super::presentation::{capability_id, parse_capability_id};
    let mut center = installed();
    let summaries = center.summaries(ProfileMode::Normal, false);
    assert_eq!(summaries.len(), 3);
    fn find_sum(v: &[PluginSummary]) -> &PluginSummary {
        v.iter().find(|s| s.id == "example.content-reader").unwrap()
    }
    let summary = find_sum(&summaries);
    assert!(summary.enabled && summary.can_disable);
    assert!(summary.diagnostics.contains("example.content-reader"));
    assert!(summary.diagnostics.contains("已授权（用户）"));
    assert_eq!(
        parse_capability_id(capability_id(Capability::UiSidebar)),
        Some(Capability::UiSidebar)
    );
    let reader_granted = |c: &PluginCenter| {
        let g = c
            .permissions_audit(ProfileMode::Normal)
            .into_iter()
            .find(|g| g.capability == Capability::UiSidebar)
            .unwrap();
        let e = g
            .entries
            .iter()
            .find(|e| e.plugin_id == "example.content-reader")
            .unwrap();
        (e.enabled, e.granted)
    };
    assert_eq!(reader_granted(&center), (true, true));
    assert!(center.summaries(ProfileMode::Private, true).is_empty());
    assert!(center.permissions_audit(ProfileMode::Safe).is_empty());
    assert!(center.revoke_plugin_permission(
        ProfileMode::Normal,
        "example.content-reader",
        Capability::UiSidebar
    ));
    assert_eq!(reader_granted(&center), (true, false));
    assert!(center.disable_plugin(ProfileMode::Normal, "example.content-reader"));
    assert!(!find_sum(&center.summaries(ProfileMode::Normal, true)).enabled);
    assert!(
        center
            .format_plugin_diagnostics(ProfileMode::Normal, "example.content-reader", true)
            .unwrap()
            .contains("Disabled")
    );
}

#[test]
fn plugin_themes_toolbar_and_status_badges_respect_mode_and_grants() {
    let center = installed();
    let themes = center.plugin_themes(ProfileMode::Normal);
    assert_eq!(themes.len(), 1);
    assert_eq!(themes[0].theme_id, "plugin:example.slate-minimal");
    assert_eq!(themes[0].label, "石板极简");
    assert!(center.plugin_themes(ProfileMode::Private).is_empty());
    let base = crate::ui::kit::Appearance::default().colors();
    let colors = center
        .plugin_theme_colors(ProfileMode::Normal, &themes[0].theme_id, base)
        .unwrap();
    assert_eq!(colors.scrim, base.scrim);
    assert_eq!(colors.window, 0x0B0D10);
    assert!(
        center
            .plugin_theme_colors(ProfileMode::Normal, "example.slate-minimal", base)
            .is_none()
    );
    assert!(center.toolbar_items(ProfileMode::Normal).is_empty());
    assert!(center.status_badges(ProfileMode::Normal).is_empty());

    let mk = |id: &str, name: &str, cmds: &[(&str, &str)]| {
        let list: Vec<_> = cmds
            .iter()
            .map(|(cid, title)| format!(r#"{{"id":"{cid}","title":"{title}"}}"#))
            .collect();
        format!(
            r#"{{"id":"{id}","name":"{name}","version":"0.0.1","api_version":"0.0.9","protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["ui_toolbar","ui_status"],"commands":[{}]}}"#,
            list.join(",")
        )
    };
    let mut ordered = PluginCenter::for_profile(ProfileMode::Normal);
    ordered
        .edit(|index, sessions| {
            let exp = Instant::now() + Duration::from_secs(60);
            for (win, manifest) in [
                (
                    1u64,
                    mk("example.zeta", "Zeta", &[("z_cmd", "Z"), ("a_cmd", "A")]),
                ),
                (2u64, mk("example.alpha", "Alpha", &[("m_cmd", "M")])),
            ] {
                let owner = index.register(manifest.as_bytes()).unwrap();
                let mut s = Session::enabled(owner.clone(), Scope::normal(1, win, 1, 1));
                for cap in [Capability::UiToolbar, Capability::UiStatus] {
                    s.grant(
                        index,
                        Requester::User,
                        Access::local(cap, Requester::User, 1, 1),
                        exp,
                    )
                    .unwrap();
                }
                sessions.push(s);
            }
        })
        .unwrap();
    let toolbar: Vec<_> = ordered
        .toolbar_items(ProfileMode::Normal)
        .into_iter()
        .map(|it| (it.plugin_id, it.command_id))
        .collect();
    assert_eq!(
        toolbar,
        vec![
            ("example.alpha".into(), "m_cmd".into()),
            ("example.zeta".into(), "z_cmd".into()),
            ("example.zeta".into(), "a_cmd".into()),
        ]
    );
    let badges: Vec<_> = ordered
        .status_badges(ProfileMode::Normal)
        .into_iter()
        .map(|b| b.plugin_id)
        .collect();
    assert_eq!(badges, vec!["example.alpha", "example.zeta"]);
}

#[test]
fn parse_hex_rgb_rejects_multibyte_utf8_at_byte_6_without_panicking_and_sanitize_label_blocks_bidi()
{
    assert_eq!(parse_hex_rgb(&Some("#0b0d10".into()), 0xFFFFFF), 0x0B0D10);
    assert_eq!(parse_hex_rgb(&Some("#0B0D10FF".into()), 0xFFFFFF), 0x0B0D10);
    for bad in [
        "#12345中",
        "#abc🦀d",
        "#112233ZZ",
        "#12345",
        "#1234567",
        "0b0d10",
    ] {
        assert_eq!(parse_hex_rgb(&Some(bad.into()), 0xABCDEF), 0xABCDEF);
    }
    assert_eq!(
        sanitize_label(Some("  石板极简  "), 48),
        Some("石板极简".into())
    );
    for bad in [
        "Safe\u{202E}txt.exe",
        "Badge\u{2066}spoof\u{2069}",
        "L1\nL2",
        "C\u{0007}b",
        "   ",
    ] {
        assert_eq!(sanitize_label(Some(bad), 48), None);
    }
    let mut center = installed();
    let r0 = center.revision;
    center.edit(|_, _| ()).unwrap();
    center.edit(|_, _| ()).unwrap();
    assert!(center.revision > r0 + 1);
    for id in ["a.one", "b.two"] {
        let dir: Rc<[Item]> = [Item {
            configurable: false,
            owner: Target::Listing(id.to_owned().into()),
            detail: None,
            tags: TagList::single(Tag::Theme),
            status: Status::Compatible,
            permissions: PermList::default(),
        }]
        .into();
        let snap = center.project(ProfileMode::Normal, Filters::default(), None, Some(dir));
        assert_eq!(snap.items[0].owner.id(), id);
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_hotspot_catalog() {
    use std::hint::black_box;
    let (n, mut center, mut sample_owners) = (
        10_000usize,
        PluginCenter::for_profile(ProfileMode::Normal),
        Vec::new(),
    );
    let tpls = [
        (
            std::str::from_utf8(READER).unwrap(),
            "example.content-reader",
        ),
        (
            std::str::from_utf8(PRESET).unwrap(),
            "example.slate-minimal",
        ),
        (
            std::str::from_utf8(WORKSPACE).unwrap(),
            "example.playback-desk",
        ),
    ];
    center
        .edit(|index, sessions| {
            for i in 0..n {
                let id = format!("bench.pkg-{i:05}");
                let (tpl, needle) = tpls[i % 3];
                let owner = index.register(tpl.replace(needle, &id).as_bytes()).unwrap();
                if i % 40 == 0 {
                    let mut s =
                        Session::enabled(owner.clone(), Scope::normal(1, (i % 8 + 1) as u64, 1, 1));
                    let cap = if i % 3 == 1 {
                        Capability::UiTheme
                    } else {
                        Capability::UiSidebar
                    };
                    let _ = s.grant(
                        index,
                        Requester::User,
                        Access::local(cap, Requester::User, 1, 1),
                        Instant::now() + Duration::from_secs(600),
                    );
                    sessions.push(s);
                }
                if i % 500 == 0 {
                    sample_owners.push(owner);
                }
            }
        })
        .unwrap();

    let hint_perms: PermList = vec![
        (Capability::ReadState, Grant::Hint),
        (Capability::Notifications, Grant::Hint),
    ]
    .into();
    let directory: Rc<[Item]> = (0..n)
        .map(|i| Item {
            configurable: false,
            owner: Target::Listing(format!("community.dir-{i:05}").into()),
            detail: Some("接口 0.0.10".into()),
            tags: TagList::single([Tag::Theme, Tag::Source, Tag::Tool][i % 3]),
            status: if i % 5 == 0 {
                Status::Incompatible
            } else {
                Status::Compatible
            },
            permissions: hint_perms.clone(),
        })
        .collect::<Vec<_>>()
        .into();

    let filter_combos = [
        (Tag::All, Status::All),
        (Tag::Viewer, Status::All),
        (Tag::Theme, Status::Disabled),
        (Tag::Workspace, Status::Enabled),
        (Tag::All, Status::Granted),
        (Tag::Viewer, Status::Granted),
        (Tag::Preset, Status::All),
        (Tag::Command, Status::Enabled),
        (Tag::Panel, Status::Disabled),
        (Tag::All, Status::Running),
        (Tag::Theme, Status::Granted),
        (Tag::Workspace, Status::All),
    ]
    .map(|(tag, status)| Filters { tag, status });
    let dir_filters = [
        (Tag::All, Status::All),
        (Tag::Theme, Status::Compatible),
        (Tag::Source, Status::All),
        (Tag::Tool, Status::Incompatible),
        (Tag::Theme, Status::Incompatible),
    ]
    .map(|(tag, status)| Filters { tag, status });
    let median = |body: &mut dyn FnMut() -> usize| {
        let mut s: Vec<_> = (0..6)
            .filter_map(|r| {
                let t0 = Instant::now();
                black_box(body());
                (r > 0).then(|| t0.elapsed())
            })
            .collect();
        s.sort();
        s[2]
    };
    let cat_ms = median(&mut || {
        let mut acc = filter_combos.into_iter().fold(0usize, |a, f| {
            a ^ black_box(
                center
                    .project(ProfileMode::Normal, f, None, None)
                    .items
                    .len(),
            )
        });
        let base = center.project(ProfileMode::Normal, Filters::default(), None, None);
        for step in 0..100usize {
            let pref = Some(&base.items[step * 97 % base.items.len()].owner);
            acc ^= black_box(
                center
                    .project(ProfileMode::Normal, Filters::default(), pref, None)
                    .selected,
            );
        }
        for o in &sample_owners {
            if let Some(d) = center.format_plugin_diagnostics(ProfileMode::Normal, o.id(), false) {
                acc ^= black_box(d.len());
            }
        }
        acc
    });
    let dir_ms = median(&mut || {
        (0..50).fold(0usize, |acc, p| {
            let f = dir_filters[p % dir_filters.len()];
            acc ^ black_box(
                center
                    .project(ProfileMode::Normal, f, None, Some(directory.clone()))
                    .items
                    .len(),
            )
        })
    });
    println!(
        "[BENCH AFTER] catalog_10k_filter_select_diag = {cat_ms:?}, directory_10k_50_filters = {dir_ms:?}"
    );
}
