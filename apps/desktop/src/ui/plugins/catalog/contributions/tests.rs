use super::super::{Change, Filters};
use super::*;
use std::time::Duration;

const PLUGIN: &[u8] = br#"{
    "id":"test.windows","name":"Window controls","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm",
    "commands":[{"id":"next_highlight","title":"Next"},{"id":"compare","title":"Compare"},{"id":"photo_compare","title":"Compare photos"}],
    "permissions":["read_state","control_playback","read_media_audio","notifications","ui_modal","annotations"]
}"#;

fn later() -> Instant {
    Instant::now() + Duration::from_secs(30)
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
            Capability::ControlPlayback,
            Capability::ReadState,
            Capability::ReadMediaAudio,
        ],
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
