//! Published manifests are read as data. No archive, script, runtime or user profile.
use iris_api::{
    PresetThemeSpec, PresetWindowFrame,
    v2::{Capability, ErrorCode, MESSAGE_LIMIT},
};
use iris_plugin_host::{
    HostSupport, Unavailable,
    grants::{Access, Requester, Scope},
    manifest::{ManifestError, ManifestIndex, Registration, ViewerSurface, parse_manifest},
    session::Session,
};
use std::time::{Duration, Instant};

const WORKSPACE: &[u8] = include_bytes!("../../../examples/plugins/playback-desk/plugin.json");
const PRESET: &[u8] = include_bytes!("../../../examples/plugins/slate-minimal/plugin.json");
const READER: &[u8] = include_bytes!("../../../examples/plugins/content-reader/plugin.json");
const SOURCE: &[u8] = include_bytes!("../../../examples/plugins/virtual-audio/plugin.json");

fn enabled(registration: &Registration) -> Session {
    Session::enabled(registration.clone(), Scope::normal(1, 2, 3, 4))
}

fn grant(index: &ManifestIndex, session: &mut Session, capability: Capability) {
    session
        .grant(
            index,
            Requester::User,
            Access::local(capability, Requester::User, 1, 1),
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
}

#[test]
fn registration_is_not_a_grant_and_reinstall_never_revives_old_handles() {
    let mut index = ManifestIndex::default();
    let old = index.register(PRESET).unwrap();
    assert_eq!(old.id(), "example.slate-minimal");
    let mut session = enabled(&old);
    let host = HostSupport {
        wasm: false,
        capabilities: &[Capability::UiTheme],
    };
    let blocked = index
        .resolve(&old, &session, host)
        .unwrap()
        .preset(None)
        .unwrap();
    let layout = blocked.spec.layout.unwrap();
    assert_eq!(layout.theme, None);
    assert_eq!(layout.window_frame, Some(PresetWindowFrame::Frameless));
    assert_eq!(
        blocked.omitted,
        [Unavailable::NotGranted(Capability::UiTheme)]
    );
    grant(&index, &mut session, Capability::UiTheme);
    let preset = index
        .resolve(&old, &session, host)
        .unwrap()
        .preset(None)
        .unwrap();
    assert_eq!(
        preset.spec.layout.unwrap().theme,
        Some(PresetThemeSpec::SelfTheme)
    );
    assert!(preset.omitted.is_empty());
    let access = Access::local(Capability::UiTheme, Requester::User, 1, 1);
    let binding = session.bind(&index, access).unwrap();
    assert!(matches!(
        session.begin(
            &index,
            &binding,
            Scope::normal(1, 2, 3, 4),
            access,
            Instant::now() + Duration::from_secs(60)
        ),
        Err(ErrorCode::Unsupported)
    ));
    assert!(!session.is_active());

    assert_eq!(index.register(PRESET), Err(ManifestError::DuplicateId));
    assert!(index.get(&old).is_some());
    assert!(index.remove(&old));
    assert!(index.get(&old).is_none());
    let new = index.register(PRESET).unwrap();
    assert_ne!(new, old);
    assert!(!index.remove(&old));
    assert!(matches!(
        index.resolve(&old, &session, host),
        Err(Unavailable::Stale)
    ));
    assert!(matches!(
        index.resolve(&new, &session, host),
        Err(Unavailable::Disabled)
    ));
    let mut other = ManifestIndex::default();
    let same_id = other.register(PRESET).unwrap();
    assert_ne!(same_id, new);
    assert!(other.get(&new).is_none());
}

#[test]
fn configuration_is_available_without_wasm_and_scanning_is_passive() {
    let mut index = ManifestIndex::default();
    assert_eq!(index.declarations().len(), 0);
    let registration = index.register(WORKSPACE).unwrap();
    let session = enabled(&registration);
    let host = HostSupport::default();
    let active = index.resolve(&registration, &session, host).unwrap();
    let layout = active.workspace().unwrap();
    assert_eq!(layout.view, "assets/desk.json");
    assert_eq!(layout.auxiliary[0].id, "notes");
    assert_eq!(layout.auxiliary[0].view, "assets/notes.json");
    assert!(index.get(&registration).unwrap().entry.is_none());
    assert!(!session.is_active());
    for scope in [Scope::Private, Scope::Safe] {
        let isolated = Session::enabled(registration.clone(), scope);
        assert!(matches!(
            index.resolve(&registration, &isolated, host),
            Err(Unavailable::Disabled)
        ));
        assert!(!isolated.is_active());
    }
    for number in 0..100 {
        let bytes = std::str::from_utf8(READER)
            .unwrap()
            .replace("example.content-reader", &format!("example.reader{number}"));
        index.register(bytes.as_bytes()).unwrap();
    }
    assert_eq!(index.declarations().len(), 101);
    assert_eq!(index.content_viewers(ViewerSurface::Sidebar).count(), 100);
    assert_eq!(index.content_viewers(ViewerSurface::Modal).count(), 0);
}

#[test]
fn command_viewer_and_source_queries_recheck_host_and_grants_independently() {
    let mut index = ManifestIndex::default();
    let registration = index.register(READER).unwrap();
    let source = index.register(SOURCE).unwrap();
    let mut session = enabled(&registration);
    let host = HostSupport {
        wasm: true,
        capabilities: &[Capability::UiSidebar, Capability::MediaSource],
    };
    let offline = index
        .resolve(&registration, &session, HostSupport::default())
        .unwrap();
    assert!(matches!(
        offline.command("open_panel"),
        Err(Unavailable::Runtime)
    ));
    let active = index.resolve(&registration, &session, host).unwrap();
    assert_eq!(active.command("open_panel").unwrap().id, "open_panel");
    assert!(matches!(active.command("other"), Err(Unavailable::Missing)));
    assert_eq!(
        active.viewer(ViewerSurface::Sidebar),
        Err(Unavailable::NotGranted(Capability::UiSidebar))
    );
    assert_eq!(
        active.viewer(ViewerSurface::Modal),
        Err(Unavailable::Undeclared(Capability::UiModal))
    );
    grant(&index, &mut session, Capability::UiSidebar);
    let active = index.resolve(&registration, &session, host).unwrap();
    assert!(active.viewer(ViewerSurface::Sidebar).is_ok());
    assert_eq!(
        active
            .preset(Some(&registration))
            .unwrap()
            .spec
            .layout
            .unwrap()
            .exclusive_sidebar,
        Some(true)
    );
    assert_eq!(
        active
            .preset(Some(&source))
            .unwrap()
            .spec
            .layout
            .unwrap()
            .exclusive_sidebar,
        None
    );
    let limited = HostSupport {
        wasm: true,
        capabilities: &[],
    };
    assert_eq!(
        index
            .resolve(&registration, &session, limited)
            .unwrap()
            .viewer(ViewerSurface::Sidebar),
        Err(Unavailable::Unsupported(Capability::UiSidebar))
    );
    let no_runtime = HostSupport {
        wasm: false,
        ..host
    };
    let closed = index
        .resolve(&registration, &session, no_runtime)
        .unwrap()
        .preset(Some(&registration))
        .unwrap();
    assert_eq!(closed.spec.layout.unwrap().exclusive_sidebar, None);
    assert!(closed.omitted.contains(&Unavailable::Runtime));
    session.revoke(Capability::UiSidebar);
    assert_eq!(
        index
            .resolve(&registration, &session, host)
            .unwrap()
            .viewer(ViewerSurface::Sidebar),
        Err(Unavailable::NotGranted(Capability::UiSidebar))
    );
    let mut media = enabled(&source);
    assert!(matches!(
        index
            .resolve(&source, &media, host)
            .unwrap()
            .source("audio"),
        Err(Unavailable::NotGranted(Capability::MediaSource))
    ));
    grant(&index, &mut media, Capability::MediaSource);
    assert_eq!(
        index
            .resolve(&source, &media, host)
            .unwrap()
            .source("audio")
            .unwrap()
            .id,
        "audio"
    );
    session.disable();
    assert!(matches!(
        index.resolve(&registration, &session, host),
        Err(Unavailable::Disabled)
    ));
    assert!(index.remove(&registration));
    assert_eq!(index.content_viewers(ViewerSurface::Sidebar).count(), 0);
    assert!(
        index
            .resolve(&source, &media, host)
            .unwrap()
            .workspace()
            .is_ok()
    );
}

#[test]
fn privileged_preset_fields_never_escape_through_a_layout_or_another_owner() {
    let mut index = ManifestIndex::default();
    index.register(SOURCE).unwrap();
    let registration = index
        .register(
            br#"{
        "id":"example.layout", "name":"Trial", "version":"0.0.1", "api_version":"0.0.9",
        "protocol":2, "abi":2, "entry":null, "permissions":[],
        "preset":{"name":"Trial","layout":{"directory_open":true,"always_on_top":true},
                  "playback":{"speed":1.5,"sub_pos":75,"seek_step":5},"open_source_id":"audio"}
    }"#,
        )
        .unwrap();
    let session = enabled(&registration);
    let result = index
        .resolve(&registration, &session, HostSupport::default())
        .unwrap()
        .preset(None)
        .unwrap();
    let layout = result.spec.layout.unwrap();
    assert_eq!(layout.directory_open, Some(true));
    assert_eq!(layout.always_on_top, None);
    let playback = result.spec.playback.unwrap();
    assert_eq!(
        (playback.speed, playback.sub_pos, playback.seek_step),
        (None, None, Some(5.0))
    );
    assert_eq!(result.spec.open_source_id, None);
    assert!(
        result
            .omitted
            .contains(&Unavailable::Undeclared(Capability::ControlPlayback))
    );
    assert!(result.omitted.contains(&Unavailable::Missing));
}

#[test]
fn invalid_updates_do_not_displace_a_valid_declaration() {
    let mut index = ManifestIndex::default();
    let original = index.register(READER).unwrap();
    let text = std::str::from_utf8(READER).unwrap();
    let alias = text.replace("example.content-reader", "EXAMPLE.content-reader");
    assert_eq!(
        index.register(alias.as_bytes()),
        Err(ManifestError::DuplicateId)
    );
    let reserved = text.replace("example.content-reader", "IrIs.content-reader");
    assert!(parse_manifest(reserved.as_bytes()).is_ok());
    assert_eq!(
        index.register(reserved.as_bytes()),
        Err(ManifestError::ReservedId)
    );
    for invalid in [
        text.replace("\"open_panel\"", "\"bad/id\""),
        text.replace("\"open_panel\"", "\"open_panel\",\"id\":\"second\""),
        text.replace("\"ui_sidebar\"", "\"ui_sidebar\",\"ui_sidebar\""),
        text.replace("\"content\"", "\"content\",\"content\""),
        text.replace("\"0.0.9\"", "\"0.0.99\""),
        text.replace("\"protocol\": 2", "\"protocol\": 0"),
        text.replace("\"abi\": 2", "\"abi\": 3"),
        text.replace(
            "\"commands\": [",
            "\"commands\": [{\"id\":\"open_panel\",\"title\":\"x\"},",
        ),
        text.replace("\"commands\": [", "\"viewers\": [],\"commands\": ["),
    ] {
        assert!(parse_manifest(invalid.as_bytes()).is_err());
        assert!(!matches!(
            index.register(invalid.as_bytes()),
            Ok(_) | Err(ManifestError::DuplicateId)
        ));
        assert!(index.get(&original).is_some());
    }
    assert!(parse_manifest(&vec![b' '; MESSAGE_LIMIT + 1]).is_err());
    assert!(parse_manifest(include_bytes!("../../../tests/probes/plugin_ui/command.js")).is_err());
    assert_eq!(index.declarations().len(), 1);
}

#[test]
fn legacy_sidebar_support_does_not_declare_a_dock_content_viewer() {
    let older = br#"{
        "id":"example.old","name":"Legacy","version":"0.0.1","api_version":"0.1.4",
        "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["ui_sidebar","ui_dock_panel"],
        "subscribe_events":["content","dock_panel"],"dock_panels":[{"id":"list","title":"List"}]
    }"#;
    let mut index = ManifestIndex::default();
    let registration = index.register(older).unwrap();
    assert_eq!(index.content_viewers(ViewerSurface::Sidebar).count(), 1);
    assert_eq!(index.content_viewers(ViewerSurface::Dock).count(), 0);
    let session = enabled(&registration);
    let host = HostSupport {
        wasm: true,
        capabilities: &[Capability::UiDockPanel],
    };
    assert_eq!(
        index
            .resolve(&registration, &session, host)
            .unwrap()
            .viewer(ViewerSurface::Dock),
        Err(Unavailable::Missing)
    );
    assert!(index.remove(&registration));
    let current = std::str::from_utf8(older)
        .unwrap()
        .replace("0.1.4", "0.0.9");
    index.register(current.as_bytes()).unwrap();
    assert_eq!(index.content_viewers(ViewerSurface::Dock).count(), 1);
}
