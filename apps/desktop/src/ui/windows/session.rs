//! Assemble desktop state here, leaving the profile service independent
//! of startup modes, GPUI and the window layout file.
use crate::{
    profile::{Finish, Location, ProfileClient, ProfileWorker, SubmitError},
    startup::{
        Mode, ProfileAction, Scope, forward,
        safe::{Attempt, Start},
    },
    ui::{Layout, LayoutState},
};
use iris_data::{
    Profile, ProfileMode,
    config::{Config, Preferences},
    db::DbError,
};

#[derive(Default)]
struct Settings {
    layout: Option<LayoutState>,
    controls: Option<crate::ui::devices::Controls>,
    preferences: Option<Preferences>,
    base: Option<iris_data::config::Revision>,
    plugin_trust: iris_plugin_host::catalog::LocalTrust,
}

/// Both original file revisions stay on the profile writer until shutdown.
/// Only an owned snapshot and the in-memory layout edits cross threads.
fn prepare<'p, const RECOVER_POSITION: bool>(
    profile: &'p Profile,
    config: Option<&Config<'p>>,
) -> (Settings, Option<Finish<'p>>) {
    let plugin_trust = iris_plugin_host::catalog::LocalTrust::default();
    // Restore persisted plugin revocations BEFORE any scan, approval or
    // activation on this profile. Corrupt or unreadable revocation state (or
    // an invalid profile root) seals `plugin_trust` fail-closed automatically.
    match profile.root() {
        Ok(root) => {
            let _ = plugin_trust.restore_from_profile_dir(&root.join("plugins"));
        }
        Err(_) => plugin_trust.mark_revocations_unavailable(),
    }
    let Some(config) = config else {
        return (
            Settings {
                plugin_trust,
                ..Settings::default()
            },
            None,
        );
    };
    let mut state = Settings {
        preferences: Some(config.preferences().clone()),
        base: Some(config.revision()),
        plugin_trust,
        ..Settings::default()
    };
    let Ok(layout) = Layout::open(Mode::Normal, profile, config, RECOVER_POSITION) else {
        return (state, None);
    };
    state.layout = Some(layout.state());
    let controls = crate::ui::devices::Controls::open(profile)
        .ok()
        .map(|(controls, finish)| {
            state.controls = Some(controls);
            finish
        });
    (
        state,
        Some(Box::new(move |config| {
            let playback = controls.map_or(Ok(()), |save| save(None));
            layout.finish(Some(profile), config).and(playback)
        })),
    )
}

pub(super) struct Session {
    worker: Option<ProfileWorker>,
    pub(super) startup: Option<Attempt>,
    forwarding: Option<forward::Service>,
    pub(super) forwarded: Option<async_channel::Receiver<forward::Open>>,
    scope: Scope,
    settings: Settings,
}

impl Session {
    #[cfg(test)]
    async fn activate(scope: Scope) -> Result<Self, &'static str> {
        Self::start(Start {
            scope,
            reserved: None,
        })
        .await
    }

    pub(super) async fn start(start: Start) -> Result<Self, &'static str> {
        let Start { scope, reserved } = start;
        let (reserved, startup) = reserved.unzip();
        let persistent = scope.persistent.is_some();
        #[cfg(feature = "devtools")]
        let explicit = persistent || scope.fixture.is_some();
        #[cfg(not(feature = "devtools"))]
        let explicit = persistent;
        let mut session = Self {
            worker: None,
            startup,
            forwarding: None,
            forwarded: None,
            scope,
            settings: Settings::default(),
        };
        let Some(parent) = session.scope.profile_parent() else {
            if explicit || session.scope.mode == Mode::Normal {
                session.finish()?;
                return Err("selected profile ownership changed");
            }
            return Ok(session);
        };
        let location = if let Some(profile) = reserved {
            Location::Reserved {
                profile: Some(Box::new(profile)),
                initialize: session
                    .startup
                    .as_ref()
                    .is_some_and(|attempt| attempt.initialize),
            }
        } else if let Some(selected) = &session.scope.persistent {
            let portable = selected.portable;
            match selected.action {
                ProfileAction::Initialize => Location::Create { parent, portable },
                action => Location::Reopen {
                    parent,
                    portable,
                    expected: None,
                    inspect: action == ProfileAction::Verify,
                },
            }
        } else {
            #[cfg(feature = "devtools")]
            if let Some(fixture) = &session.scope.fixture
                && let Some(id) = fixture.expected
            {
                Location::Reopen {
                    parent,
                    portable: false,
                    expected: Some(id),
                    inspect: fixture.action == crate::startup::Operation::Inspect,
                }
            } else {
                Location::Temporary(parent)
            }
            #[cfg(not(feature = "devtools"))]
            {
                session.finish()?;
                return Err("ordinary launch requires a selected profile");
            }
        };
        // Verification and initialization must still reject malformed layouts.
        let prepare = if session.scope.mode == Mode::Normal
            && session
                .scope
                .persistent
                .as_ref()
                .is_some_and(|p| p.action == ProfileAction::Window)
        {
            prepare::<true>
        } else {
            prepare::<false>
        };
        match ProfileWorker::start_with(location, ProfileMode::Normal, prepare).await {
            Ok((worker, settings)) => {
                session.worker = Some(worker);
                if persistent && settings.layout.is_none() {
                    session.finish()?;
                    return Err("selected profile preferences or layout cannot be read");
                }
                session.settings = settings;
            }
            Err(error) => {
                let initializing = session
                    .scope
                    .persistent
                    .as_ref()
                    .is_some_and(|p| p.action == ProfileAction::Initialize);
                session.finish()?;
                return Err(match error {
                    SubmitError::Busy if persistent => "selected profile already in use",
                    SubmitError::Storage(DbError::ReadOnly) if persistent => {
                        "selected profile is read-only or requires recovery"
                    }
                    SubmitError::Storage(DbError::Unsupported) if persistent => {
                        "selected profile uses an unsupported database format"
                    }
                    SubmitError::Storage(DbError::Corrupt | DbError::Stale) if persistent => {
                        "selected profile is damaged or incomplete"
                    }
                    _ if initializing => {
                        "cannot initialize profile. Choose a writable location without an existing profile"
                    }
                    _ if persistent => {
                        "cannot reopen selected profile. Use --init-profile only for a new location"
                    }
                    SubmitError::Busy => "temporary profile already in use",
                    _ => "temporary profile cannot be reopened",
                });
            }
        }
        if let Some(client) = session.client()
            && let Some((service, inbox)) = forward::listen(&session.scope, client).await
        {
            session.forwarding = Some(service);
            session.forwarded = Some(inbox);
        }
        Ok(session)
    }

    pub(super) fn maintenance(&self) -> bool {
        self.scope
            .persistent
            .as_ref()
            .is_some_and(|p| p.action != ProfileAction::Window)
    }

    /// Initialization and verification take the normal writer lease and
    /// require a readable layout. Report success only after join.
    pub(super) fn finish_maintenance(self) -> Result<(), &'static str> {
        let action = self.scope.persistent.as_ref().map(|p| p.action);
        self.finish()?;
        crate::platform::console::attach_parent();
        match action {
            Some(ProfileAction::Initialize) => println!("iris-next: profile initialized"),
            Some(ProfileAction::Verify) => println!("iris-next: profile verified"),
            _ => return Err("missing profile operation"),
        }
        Ok(())
    }

    pub(super) fn associations(&self) -> bool {
        #[cfg(feature = "devtools")]
        if self.scope.fixture.is_some() {
            return false;
        }
        self.scope.mode.accepts_associations()
    }

    pub(super) fn scope(&self) -> &Scope {
        &self.scope
    }

    pub(super) fn preferences(&self) -> Option<(iris_data::config::Revision, Preferences)> {
        self.settings.layout.as_ref()?;
        Some((self.settings.base?, self.settings.preferences.clone()?))
    }

    /// The persistent settings UI exists only for an
    /// ordinary profile. The diagnostic fixture has its own command path.
    pub(super) fn editable_revision(&self) -> Option<iris_data::config::Revision> {
        if self.scope.persistent.as_ref()?.action != ProfileAction::Window {
            return None;
        }
        Some(self.preferences()?.0)
    }

    pub(super) fn saved_preferences(&self) -> Preferences {
        self.settings.preferences.clone().unwrap_or_default()
    }

    pub(super) fn client(&self) -> Option<ProfileClient> {
        self.worker.as_ref().map(ProfileWorker::client)
    }

    pub(super) fn resume_playback(&self) -> bool {
        self.settings
            .preferences
            .as_ref()
            .is_some_and(|p| p.resume_playback)
    }

    pub(super) fn playback(&self) -> super::Playback {
        self.settings
            .preferences
            .as_ref()
            .map(super::Playback::from)
            .unwrap_or_default()
    }

    pub(super) fn take_controls(&mut self) -> Option<crate::ui::devices::Controls> {
        self.settings.controls.take()
    }

    pub(super) fn take_layout(&mut self) -> Option<LayoutState> {
        self.settings.layout.take()
    }

    pub(super) fn take_plugin_trust(&mut self) -> iris_plugin_host::catalog::LocalTrust {
        std::mem::take(&mut self.settings.plugin_trust)
    }

    /// Synchronous cleanup is only called off the active UI loop.
    pub(super) fn finish(self) -> Result<(), &'static str> {
        let stopped = self.forwarding.is_none_or(forward::Service::shutdown);
        let released = self.worker.is_none_or(|worker| worker.shutdown().is_ok());
        self.scope.finish()?;
        if stopped && released {
            Ok(())
        } else {
            Err("profile shutdown failed")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use std::fs;

    fn selected(parent: &std::path::Path, command: Option<&str>) -> Scope {
        let args = [
            std::ffi::OsString::from("--profile-dir"),
            parent.as_os_str().to_owned(),
        ];
        let (launch, selection) = crate::startup::parse_with_profile(
            args.into_iter()
                .chain(command.map(std::ffi::OsString::from)),
        )
        .unwrap();
        Scope::acquire(launch.mode)
            .unwrap()
            .select(selection, &launch.paths)
            .unwrap()
    }

    #[test]
    fn selected_windows_keep_their_database_across_scope_cleanup_and_reject_a_second_owner() {
        use iris_data::config::Change::ResumePlayback;
        use iris_data::db::{Change, Collection};
        let sandbox = tempfile::tempdir().unwrap();
        let parent = sandbox.path().canonicalize().unwrap();
        let open = |action| block_on(Session::activate(selected(&parent, action)));
        assert!(open(None).is_err());
        assert!(open(Some("--verify-profile")).is_err());
        assert_eq!(parent.read_dir().unwrap().count(), 0);
        let init = open(Some("--init-profile")).unwrap();
        assert!(init.maintenance());
        assert!(init.editable_revision().is_none());
        let id = init.client().unwrap().profile_id();
        let temporary = init.scope.temporary_root();
        init.finish_maintenance().unwrap();
        assert!(!temporary.exists());
        assert!(open(Some("--init-profile")).is_err());
        let first = open(None).unwrap();
        assert!(!first.maintenance());
        let client = first.client().unwrap();
        assert_eq!(client.profile_id(), id);
        assert!(first.resume_playback());
        let (base, _) = first.preferences().unwrap();
        assert_eq!(first.editable_revision(), Some(base));
        let edit = client
            .edit_preferences(base, vec![ResumePlayback(false)])
            .unwrap();
        assert!(!block_on(edit.recv()).unwrap().unwrap().1.resume_playback);
        assert_eq!(open(None).err(), Some("selected profile already in use"));
        assert_eq!(
            open(Some("--verify-profile")).err(),
            Some("selected profile already in use")
        );
        let write = |db: &mut iris_data::db::Database<'_>| {
            db.commit(
                db.session_id(),
                &[Change {
                    collection: Collection::Queue,
                    key: "selected",
                    expected: None,
                    value: b"saved",
                }],
            )
        };
        assert_eq!(
            block_on(client.submit(write).unwrap().recv()).unwrap(),
            Ok(1)
        );
        first.finish().unwrap();
        let verify = open(Some("--verify-profile")).unwrap();
        assert!(!verify.resume_playback());
        assert!(verify.editable_revision().is_none());
        let (base, _) = verify.preferences().unwrap();
        let denied = verify
            .client()
            .unwrap()
            .edit_preferences(base, vec![ResumePlayback(true)])
            .unwrap();
        assert_eq!(
            block_on(denied.recv()).unwrap().unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            block_on(verify.client().unwrap().submit(write).unwrap().recv()).unwrap(),
            Err(DbError::ReadOnly)
        );
        verify.finish_maintenance().unwrap();
        let second = open(None).unwrap();
        assert!(!second.resume_playback());
        let reopened = second.client().unwrap();
        assert_eq!(reopened.profile_id(), id);
        assert_ne!(client.session_id(), reopened.session_id());
        let read = reopened
            .submit(|db| db.get(Collection::Queue, "selected"))
            .unwrap();
        assert_eq!(
            block_on(read.recv()).unwrap().unwrap().unwrap().value,
            b"saved"
        );
        second.finish().unwrap();
        let data = parent.join("iris-next");
        let settings = data.join("settings.toml");
        let saved = fs::read(&settings).unwrap();
        fs::write(&settings, b"[broken").unwrap();
        assert!(open(None).is_err());
        assert!(open(Some("--verify-profile")).is_err());
        assert_eq!(fs::read(&settings).unwrap(), b"[broken");
        fs::write(&settings, saved).unwrap();
        let database = data.join("library.sqlite3");
        fs::rename(&database, parent.join("saved.sqlite3")).unwrap();
        assert!(open(None).is_err());
        assert!(!database.exists());
    }

    #[test]
    fn ordinary_windows_keep_playback_preferences_when_the_device_layout_is_invalid() {
        use iris_data::config::Change;
        let sandbox = tempfile::tempdir().unwrap();
        let parent = sandbox.path().canonicalize().unwrap();
        let open = |action| block_on(Session::activate(selected(&parent, action)));
        open(Some("--init-profile"))
            .unwrap()
            .finish_maintenance()
            .unwrap();
        let layout = parent.join("iris-next/window-layout.json");
        fs::write(&layout, b"{").unwrap();
        assert!(open(None).is_err());
        assert!(open(Some("--verify-profile")).is_err());
        assert_eq!(fs::read(&layout).unwrap(), b"{");

        // Only a decoded snapshot with unusable bounds may fall back.
        let broken =
            br#"{"normal":[0,10,-1,600],"display":null,"maximized":false,"fullscreen":false}"#;
        fs::write(&layout, broken).unwrap();
        assert!(open(Some("--verify-profile")).is_err());
        let mut first = open(None).unwrap();
        let edit = first
            .client()
            .unwrap()
            .edit_preferences(
                first.editable_revision().unwrap(),
                vec![Change::SeekStep(10.)],
            )
            .unwrap();
        assert_eq!(block_on(edit.recv()).unwrap().unwrap().1.seek_step, 10.);
        assert!(first.take_layout().unwrap().invalid_layout);
        first.finish().unwrap();
        let mut next = open(None).unwrap();
        assert_eq!(next.playback().step, std::time::Duration::from_secs(10));
        assert!(next.take_layout().unwrap().invalid_layout);
        next.finish().unwrap();
        assert!(open(Some("--verify-profile")).is_err());
        assert_eq!(fs::read(&layout).unwrap(), broken);

        // A repaired file is eligible again on the next launch.
        let fixed =
            br#"{"normal":[0,10,900,600],"display":null,"maximized":false,"fullscreen":false}"#;
        fs::write(&layout, fixed).unwrap();
        open(Some("--verify-profile"))
            .unwrap()
            .finish_maintenance()
            .unwrap();
        let mut repaired = open(None).unwrap();
        assert!(!repaired.take_layout().unwrap().invalid_layout);
        repaired.finish().unwrap();
        assert_eq!(fs::read(&layout).unwrap(), fixed);

        // An unsafe path is not a recoverable layout decoding error.
        fs::rename(&layout, parent.join("saved.json")).unwrap();
        fs::create_dir(&layout).unwrap();
        assert!(open(None).is_err());
        assert!(layout.is_dir());
    }

    #[test]
    fn default_window_keeps_a_saved_note_across_two_launches() {
        use crate::startup::safe::{Choice, Review};
        use iris_data::annotations::Draft;
        use iris_plugin_host::highlights::NoteTarget;
        let sandbox = tempfile::tempdir().unwrap();
        let dir = sandbox.path().canonicalize().unwrap().join("Next");
        let open = || {
            let scope = Scope::acquire(Mode::Normal)
                .unwrap()
                .select(None, &[])
                .unwrap();
            let review = Review::inspect_in(scope, &dir).unwrap();
            block_on(Session::start(
                review.choose(Choice::Automatic).unwrap().unwrap(),
            ))
            .unwrap()
        };
        let first = open();
        let client = first.client().unwrap();
        let write = client
            .submit(|db| {
                let mut draft = Draft::new(db, NoteTarget::General).unwrap();
                draft.markdown = "保留这份笔记".into();
                draft.save(db).unwrap().id()
            })
            .unwrap();
        let id = block_on(write.recv()).unwrap();
        first.finish().unwrap();
        let second = open();
        let client = second.client().unwrap();
        let read = client
            .submit(move |db| db.note(id).map(|n| n.markdown().to_owned()))
            .unwrap();
        assert_eq!(block_on(read.recv()).unwrap().unwrap(), "保留这份笔记");
        second.finish().unwrap();
    }

    #[test]
    fn an_unselected_normal_session_cannot_write_works_to_temporary_storage() {
        let scope = Scope::acquire(Mode::Normal).unwrap();
        let root = scope.temporary_root();
        assert!(block_on(Session::activate(scope)).is_err());
        assert!(!root.exists());
    }

    #[test]
    fn limited_modes_never_activate_normal_services() {
        for mode in [
            Mode::Safe,
            Mode::Private,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            let scope = Scope::acquire(mode).unwrap();
            let path = scope.temporary_root();
            assert!(scope.profile_parent().is_none());
            let mut session = block_on(Session::activate(scope)).unwrap();
            assert!(session.client().is_none());
            assert!(session.editable_revision().is_none());
            assert!(!session.resume_playback());
            assert!(session.take_layout().is_none());
            assert_eq!(path.read_dir().unwrap().count(), 1);
            session.finish().unwrap();
            assert!(!path.exists());
        }
    }

    #[test]
    fn malformed_configuration_disables_layout_without_disabling_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let settings = {
            let profile = Profile::open(dir.path(), ProfileMode::Normal).unwrap();
            profile.root().unwrap().join("settings.toml")
        };
        fs::write(&settings, b"[broken").unwrap();
        let (worker, settings_state) = block_on(ProfileWorker::start_with(
            dir.path().to_owned(),
            ProfileMode::Normal,
            prepare::<false>,
        ))
        .unwrap();
        assert!(settings_state.layout.is_none());
        assert!(settings_state.preferences.is_none());
        let read = worker.client().submit(|db| db.revision()).unwrap();
        assert_eq!(block_on(read.recv()).unwrap(), Ok(0));
        worker.shutdown().unwrap();
        assert_eq!(fs::read(settings).unwrap(), b"[broken");
    }
}
