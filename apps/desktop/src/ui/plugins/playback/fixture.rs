//! Only the devtools test target accepts this one fixture. The ordinary
//! installation and the interactive devtools paths both reject it.
use crate::ui::plugins::{
    Filters, Grant, PluginCenter, Status,
    offline::installation::{
        APPROVAL_LIMIT, ReviewKind, SUMS_LIMIT, Source, checked_directory, read, supported,
    },
};
use iris_base::rt::CancelToken;
use iris_data::Profile;
use iris_plugin_host::{
    Capability, ProfileMode,
    catalog::{LocalApproval, LocalTrust},
    install::{InstallError, ReleaseVerifier},
    manifest::{Manifest, Registration, parse_manifest},
};
use std::{fs, path::PathBuf};

pub(super) const ID: &str = "sample.playback";

fn declaration() -> Manifest {
    let value = serde_json::json!({
        "id":ID,"name":"Playback observer","version":"0.0.1",
        "api_version":"0.0.9","protocol":2,"abi":2,"entry":"plugin.wasm",
        "commands":[{"id":"observe","title":"Observe playback"}],
        "subscribe_events":["media_ended","media_closed"],
        "permissions":["read_state"]
    });
    parse_manifest(value.to_string().as_bytes()).unwrap()
}

pub(in crate::ui::plugins) fn eligible(approval: &LocalApproval, manifest: &Manifest) -> bool {
    approval.plugin_id == ID
        && approval.version == "0.0.1"
        && approval.repository == "offline/playback-fixture"
        && matches_declaration(manifest)
}

pub(super) fn matches_declaration(manifest: &Manifest) -> bool {
    serde_json::to_value(manifest).is_ok_and(|actual| {
        serde_json::to_value(declaration()).is_ok_and(|expected| actual == expected)
    })
}

#[test]
fn observer_requires_exact_declaration_and_is_never_an_interactive_install() {
    let expected = declaration();
    assert!(matches_declaration(&expected));
    assert!(!supported(&expected));
    for extra in [Capability::Notifications, Capability::ControlPlayback] {
        let mut altered = declaration();
        altered.permissions.push(extra);
        assert!(!matches_declaration(&altered));
    }
    let mut altered = declaration();
    altered.permissions.clear();
    assert!(!matches_declaration(&altered));
    let mut altered = declaration();
    altered.commands[0].id = "other".into();
    assert!(!matches_declaration(&altered));
    let mut altered = declaration();
    altered.subscribe_events.clear();
    assert!(!matches_declaration(&altered));
}

fn copy_fixture(root: &std::path::Path) {
    let input = PathBuf::from(
        std::env::var_os("IRIS_PLAYBACK_FIXTURE_DIR").expect("run install_playback_fixture first"),
    );
    let temp = std::env::temp_dir();
    let base = temp.canonicalize().unwrap();
    assert!(input.is_absolute());
    assert!(input.parent() == Some(temp.as_path()) || input.parent() == Some(base.as_path()));
    let input = base.join(input.file_name().unwrap());
    checked_directory(&input).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            input.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    for dir in ["trust", "release"] {
        checked_directory(&input.join(dir)).unwrap();
        fs::create_dir(root.join(dir)).unwrap();
    }
    for (name, limit) in [
        ("trust/approval.json", APPROVAL_LIMIT),
        ("release/SHA256SUMS", SUMS_LIMIT),
        ("release/SHA256SUMS.sig", 64),
        ("release/sample.playback-v0.0.1.irisplugin", 64 * 1024),
    ] {
        let (bytes, _) = read(&input.join(name), limit).unwrap();
        fs::write(root.join(name), bytes).unwrap();
    }
}

pub(super) struct Desk {
    pub center: PluginCenter,
    pub owner: Registration,
    pub profile: (u64, u64),
    writer: Profile,
    _temp: tempfile::TempDir,
}

fn scan(center: &mut PluginCenter, writer: &Profile) {
    let request = center
        .scan_request((writer.id(), writer.session_id()))
        .unwrap();
    let scan = request
        .open(writer.root().unwrap())
        .unwrap()
        .read(&CancelToken::new())
        .unwrap();
    center.reconcile(scan);
}

impl Desk {
    pub(super) fn installed() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let writer = Profile::open(&root, ProfileMode::Normal).unwrap();
        copy_fixture(&root);
        let profile = (writer.id(), writer.session_id());
        let trust = LocalTrust::default();
        let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
        scan(&mut center, &writer);
        let before = center.snapshot(ProfileMode::Normal, Filters::default(), None);
        let cancel = CancelToken::new();
        let open = || {
            let (prior, authority) = center.installer(profile, &before).unwrap();
            Source::open(&writer, profile, prior, authority, &cancel).unwrap()
        };
        assert!(matches!(
            open().review(&cancel),
            Err(InstallError::ReadOnly)
        ));
        let review = || {
            open()
                .review_for(&cancel, ReviewKind::PlaybackExercise)
                .unwrap()
        };
        drop(review());
        assert!(trust.verify(ID, "0.0.1").is_err());
        review().install(&writer, &cancel).unwrap();
        scan(&mut center, &writer);
        let installed = center.snapshot(ProfileMode::Normal, Filters::default(), None);
        let item = installed.current().unwrap();
        assert!(item.status == Status::Disabled);
        assert!(item.permissions.as_slice() == [(Capability::ReadState, Grant::None)]);
        assert!(installed.offers.is_empty());
        let owner = item.owner.registration().unwrap().clone();
        assert_eq!(owner.id(), ID);
        Self {
            center,
            owner,
            profile,
            writer,
            _temp: temp,
        }
    }

    pub(super) fn uninstall(&mut self, active: Option<&mut super::Observer>) {
        let row = self
            .center
            .snapshot(ProfileMode::Normal, Filters::default(), Some(&self.owner));
        let selected = self.center.selected_release(self.profile, &row).unwrap();
        let (store, _, _) = self.center.installation(self.profile, &self.owner).unwrap();
        assert!(
            self.center
                .retire_selection(self.profile, &row, &selected, false)
        );
        if let Some(active) = active {
            assert_eq!(active.request.owner, self.owner);
            // Retire the observer before touching the filesystem. An I/O
            // failure below must not leave a running guest behind.
            self.center
                .inspect(|index, _| active.runtime.expire(index))
                .unwrap();
            assert!(active.subscription.check().is_err());
            active.stop();
        }
        store.uninstall(&selected).unwrap();
        scan(&mut self.center, &self.writer);
        assert!(store.selected(ID).unwrap().is_none());
        assert!(
            self.center
                .installation(self.profile, &self.owner)
                .is_none()
        );
    }
}
