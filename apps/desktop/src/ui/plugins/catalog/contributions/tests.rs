use super::super::{Change, Filters};
use super::*;
use crate::ui::study;
use iris_app::{
    Player,
    resume::{ContentId, ContentRevision, MediaKey, ProfileId, Target},
};
use std::time::Duration;

const PLUGIN: &[u8] = br#"{
    "id":"test.windows","name":"Window controls","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm",
    "commands":[{"id":"next_highlight","title":"Next"},{"id":"compare","title":"Compare"},{"id":"photo_compare","title":"Compare photos"}],
    "permissions":["read_state","control_playback","read_media_audio","notifications","ui_modal","annotations","ui_dock_panel"],
    "subscribe_events":["dock_panel"],
    "dock_panels":[{"id":"next_highlight","title":"Next","default_edge":"right"}]
}"#;

fn later() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

const LEARNING: &[u8] = br#"{
    "id":"test.study","name":"Study","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm",
    "commands":[{"id":"study","title":"Notes"},{"id":"note_highlight","title":"Bookmark"},{"id":"unrelated","title":"Other"}],
    "permissions":["ui_dock_panel","read_state","read_subtitle_cue","insert_video_frame","read_media_audio"],
    "subscribe_events":["dock_panel","text_area"],
    "dock_panels":[{"id":"study","title":"Notes","default_edge":"right"},
        {"id":"note_highlight","title":"Bookmark","default_edge":"right"},
        {"id":"unrelated","title":"Other","default_edge":"right"}]
}"#;

fn target() -> Target {
    Target {
        session: 9,
        mode: iris_data::ProfileMode::Normal,
        media: MediaKey {
            profile: ProfileId(7),
            content: ContentId(21),
            revision: ContentRevision(3),
        },
        load: Player::default().open("sample.wav".into()).unwrap().id(),
    }
}

#[test]
fn only_declared_panel_commands_can_be_reviewed_for_execution() {
    let mut index = ManifestIndex::default();
    let owner = index.register(LEARNING).unwrap();
    let offers = declared(&index, &owner);
    assert_eq!(offers.iter().filter(|o| o.panel_command).count(), 2);
    let editor = offers.iter().find(|o| o.command == "study").unwrap();
    assert!(editor.purpose == Purpose::Study);
    let capable = HostSupport {
        wasm: true,
        capabilities: &[Capability::UiDockPanel, Capability::ReadState],
    };
    assert!(editor.supported(capable, &[]));
    assert!(!editor.supported(capable, &[Capability::ReadSubtitleCue]));
    assert!(!offers.iter().any(|o| o.command == "unrelated"));
    let note = offers
        .iter()
        .find(|o| o.command == "note_highlight")
        .unwrap();
    assert!(note.purpose == Purpose::Highlights && note.supported(capable, &[]));
    let old = index
        .register(include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/plugins/study/plugin.json"
        )))
        .unwrap();
    let legacy = declared(&index, &old);
    assert!(legacy.iter().any(|o| o.command == "study"));
    assert!(legacy.iter().all(|o| !o.supported(capable, &[])));
}

#[test]
fn a_command_alone_cannot_open_a_panel_or_displace_the_builtin_minutes_contract() {
    let mut index = ManifestIndex::default();
    let owner = index
        .register(
            br#"{
        "id":"probe.highlights","name":"Legacy","version":"0.0.1","api_version":"0.0.9",
        "protocol":2,"abi":2,"entry":"plugin.wasm",
        "commands":[{"id":"play_highlights","title":"Play"}],
        "permissions":["control_playback","ui_sidebar"],
        "dependencies":[{"id":"iris.notes","min_version":"0.1.8","feature":"Save minutes",
            "contract":{"id":"notes.append","version":1}}]
    }"#,
        )
        .unwrap();
    let offers = declared(&index, &owner);
    let legacy = offers
        .iter()
        .find(|o| o.purpose == Purpose::Highlights)
        .unwrap();
    assert!(!legacy.supported(
        HostSupport {
            wasm: true,
            capabilities: &[Capability::UiDockPanel, Capability::ControlPlayback]
        },
        &[]
    ));
    let minutes = offers
        .iter()
        .find(|o| o.purpose == Purpose::Minutes)
        .unwrap();
    assert!(minutes.command.is_empty() && !minutes.panel_command);
    assert!(minutes.supported(
        HostSupport {
            wasm: false,
            capabilities: &[Capability::UiSidebar]
        },
        &[]
    ));
}

#[test]
fn one_result_must_request_exactly_the_reviewed_panel() {
    use runner::HostCommand::*;
    let open = |id: &str| OpenDockPanel {
        panel_id: id.to_owned(),
    };
    assert!(panel::requested("study", &[open("study")]));
    assert!(!panel::requested("study", &[]));
    assert!(!panel::requested("study", &[open("note_highlight")]));
    assert!(!panel::requested("study", &[open("study"), open("study")]));
    assert!(!panel::requested(
        "study",
        &[
            open("study"),
            ShowToast {
                message: "extra".into()
            }
        ]
    ));
}

#[test]
fn panel_access_rejects_wrong_cut_missing_decisions_and_unrelated_grants() {
    use Capability::*;
    let mut index = ManifestIndex::default();
    let owner = index.register(PLUGIN).unwrap();
    let scope = Scope::normal(7, 8, 12, 13);
    let original = target();
    let issue = |caps: &[Capability]| {
        Lease::issue(
            &index,
            &owner,
            scope,
            later(),
            caps.iter()
                .map(|&cap| study::access(scope, original, cap).unwrap()),
        )
        .unwrap()
    };
    for caps in [
        &[UiDockPanel][..],
        &[ControlPlayback],
        &[UiDockPanel, ControlPlayback, ReadMediaAudio],
        &[UiDockPanel, ControlPlayback, Notifications],
    ] {
        let (lease, _session) = issue(caps);
        assert!(lease.learning(&index, original, "next_highlight").is_none());
    }
    let (lease, session) = issue(&[UiDockPanel, ControlPlayback, ReadState, ReadMediaAudio]);
    let (mode, access, _) = lease.learning(&index, original, "next_highlight").unwrap();
    assert_eq!(
        mode,
        runner::Mode::DockPanel {
            media: 13,
            revision: 3
        }
    );
    assert!(access == Access::local(UiDockPanel, Requester::User, 13, 3));
    assert!(lease.learning(&index, original, "compare").is_none());
    let mut changed = original;
    changed.media.revision = ContentRevision(4);
    assert!(lease.learning(&index, changed, "next_highlight").is_none());
    let entry = study::Contribution::bind(
        &index,
        &session,
        &owner,
        scope,
        12,
        "next_highlight",
        original,
    )
    .unwrap();
    assert!(entry.approved_panel(&owner, scope, original, "next_highlight"));
    assert!(!entry.approved_panel(&owner, scope, original, "play_highlights"));
    assert!(!entry.approved_panel(&owner, scope, changed, "next_highlight"));
    assert!(!entry.approved_panel(&owner, scope, target(), "next_highlight"));
    assert!(!entry.approved_panel(
        &owner,
        scope,
        Target {
            session: 10,
            ..original
        },
        "next_highlight"
    ));
    assert!(!entry.approved_panel(
        &owner,
        Scope::normal(7, 9, 12, 13),
        original,
        "next_highlight"
    ));
}

#[test]
fn revoke_disable_and_reload_retire_the_original_dock_request() {
    let mut index = ManifestIndex::default();
    let owner = index.register(LEARNING).unwrap();
    let scope = Scope::normal(7, 8, 12, 13);
    let target = target();
    let grants = [Capability::UiDockPanel, Capability::ReadState]
        .map(|cap| study::access(scope, target, cap).unwrap());
    for case in 0..3 {
        let (lease, mut session) = Lease::issue(&index, &owner, scope, later(), grants).unwrap();
        let (_, access, binding) = lease.learning(&index, target, "study").unwrap();
        let request = session
            .begin(&index, binding, scope, access, later())
            .unwrap();
        match case {
            0 => session.disable(),
            1 => session.revoke(Capability::UiDockPanel),
            _ => session.reload(scope),
        }
        assert!(request.cancel_token().is_cancelled());
        assert!(!lease.matches(&index, &session));
        if case != 0 {
            for grant in grants {
                session
                    .grant(&index, Requester::User, grant, later())
                    .unwrap();
            }
            assert!(!lease.matches(&index, &session));
        }
        let (_, fresh) = Lease::issue(&index, &owner, scope, later(), grants).unwrap();
        assert!(!lease.matches(&index, &fresh));
    }
}

#[test]
fn declarations_do_not_start_a_module_or_register_loose_metadata_as_installed() {
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    let owner = center.index.register(PLUGIN).unwrap();
    let declarations = declared(&center.index, &owner);
    let next = declarations
        .iter()
        .find(|c| c.purpose == Purpose::Highlights)
        .unwrap();
    let modal = declarations
        .iter()
        .find(|c| c.purpose == Purpose::Compare && c.command == "photo_compare")
        .unwrap();
    assert_eq!(
        declarations
            .iter()
            .filter(|c| c.purpose == Purpose::Compare)
            .count(),
        1
    );
    let notices = HostSupport {
        wasm: true,
        capabilities: &[Capability::Notifications],
    };
    assert!(
        declarations
            .iter()
            .any(|o| o.purpose == Purpose::Notifications && o.supported(notices, &[]))
    );
    assert!(!modal.supported(notices, &[]));
    assert!(!modal.supported(
        HostSupport {
            wasm: false,
            capabilities: &[Capability::UiModal]
        },
        &[]
    ));
    assert!(!next.supported(notices, &[]));
    let local = HostSupport {
        wasm: false,
        capabilities: &[
            Capability::UiDockPanel,
            Capability::ControlPlayback,
            Capability::ReadState,
            Capability::ReadMediaAudio,
        ],
    };
    assert!(!next.supported(local, &[]));
    let local = HostSupport {
        wasm: true,
        ..local
    };
    assert!(next.supported(local, &[]));
    assert!(!next.supported(local, &[Capability::ReadMediaAudio]));
    assert!(next.supported(local, &[Capability::ReadMediaAudio, Capability::ReadState]));
    assert!(!next.supported(local, &[Capability::Annotations]));
    for mode in [ProfileMode::Normal, ProfileMode::Private, ProfileMode::Safe] {
        let list = center.snapshot(mode, Filters::default(), None);
        assert!(list.offers.is_empty());
        assert!(center.next_activation(&list, (9, 8), next).is_none());
    }
    assert!(center.sessions.is_empty());
}

#[test]
fn cleanup_of_a_revoked_generation_cannot_hit_another_window_or_a_reload() {
    let mut center = PluginCenter::for_profile(ProfileMode::Normal);
    let owner = center.index.register(PLUGIN).unwrap();
    let grant = Access::local(Capability::Notifications, Requester::User, 7, 0);
    let first = Scope::normal(1, 4, 7, 0);
    let second = Scope::normal(1, 5, 8, 0);
    let (a, mut session) = Lease::issue(&center.index, &owner, first, later(), [grant]).unwrap();
    let (b, other) = Lease::issue(&center.index, &owner, second, later(), [grant]).unwrap();
    assert!(b.notification().is_none());
    assert!(!a.matches(&center.index, &other));
    let (_, binding) = a.notification().unwrap();
    assert!(
        session
            .begin(&center.index, binding, second, grant, later())
            .is_err()
    );
    let running = session
        .begin(&center.index, binding, first, grant, later())
        .unwrap();
    center.sessions.extend([session, other]);
    let before = center.snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
    assert!(center.apply(
        ProfileMode::Normal,
        &before,
        Change::Revoke(Capability::Notifications)
    ));
    assert!(!a.matches(&center.index, &center.sessions[0]));
    assert!(!b.matches(&center.index, &center.sessions[1]));
    assert!(running.cancel_token().is_cancelled());
    assert!(center.release_activation(&a.id));
    assert!(!center.release_activation(&a.id));
    assert_eq!(center.sessions.len(), 1);
    assert!(b.id.belongs_to(&center.sessions[0]));
    center.sessions[0].reload(second);
    center.sessions[0]
        .grant(&center.index, Requester::User, grant, later())
        .unwrap();
    assert!(!center.release_activation(&b.id));
    assert!(!center.apply(ProfileMode::Normal, &before, Change::Disable));
    assert!(center.sessions[0].allows(&owner, Capability::Notifications));
}

#[test]
fn regrant_reinstall_or_expiry_invalidates_the_original_confirmation() {
    let mut index = ManifestIndex::default();
    let owner = index.register(PLUGIN).unwrap();
    let scope = Scope::normal(11, 10, 2, 7);
    let access = Access::local(Capability::UiModal, Requester::User, 8, 3);
    let marks = Access::local(Capability::Annotations, Requester::User, 8, 3);
    assert!(Lease::issue(&index, &owner, scope, Instant::now(), [access]).is_err());
    assert!(Lease::issue(&index, &owner, Scope::Safe, later(), [access]).is_err());
    assert!(Lease::issue(&index, &owner, scope, later(), [access, access]).is_err());
    let (lease, mut session) =
        Lease::issue(&index, &owner, scope, later(), [access, marks]).unwrap();
    assert!(lease.matches(&index, &session));
    assert!(lease.notification().is_none());
    session
        .grant(&index, Requester::User, marks, later())
        .unwrap();
    assert!(lease.id.belongs_to(&session));
    assert!(!lease.matches(&index, &session));
    let (other, session) = Lease::issue(&index, &owner, scope, later(), [access]).unwrap();
    assert!(index.remove(&owner));
    let replacement = index.register(PLUGIN).unwrap();
    assert_ne!(owner, replacement);
    assert!(!other.matches(&index, &session));
}
