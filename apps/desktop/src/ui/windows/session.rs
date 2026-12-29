//! Assemble desktop state here, leaving the profile service independent
//! of startup modes, GPUI and the window layout file.
use crate::{
    profile::{Finish, ProfileClient, ProfileWorker},
    startup::{Mode, Scope},
    ui::{Layout, LayoutState},
};
use iris_data::{Profile, ProfileMode, config::Config};

#[derive(Default)]
struct Settings {
    layout: Option<LayoutState>,
    resume: bool,
}

/// Both original file revisions stay on the profile writer until shutdown.
/// Only an owned snapshot and the in-memory layout edits cross threads.
fn prepare(profile: &Profile) -> (Settings, Option<Finish<'_>>) {
    let Ok(mut config) = Config::open(profile) else {
        return (Settings::default(), None);
    };
    let mut state = Settings {
        resume: config.preferences().resume_playback,
        ..Settings::default()
    };
    let Ok(layout) = Layout::open(Mode::Normal, profile, &config) else {
        return (state, None);
    };
    state.layout = Some(layout.state());
    (
        state,
        Some(Box::new(move || {
            layout.finish(Some(profile), Some(&mut config))
        })),
    )
}

pub(super) struct Session {
    worker: Option<ProfileWorker>,
    scope: Scope,
    settings: Settings,
}

impl Session {
    pub(super) async fn activate(scope: Scope) -> Self {
        let (worker, settings) = if let Some(parent) = scope.profile_parent() {
            match ProfileWorker::start_with(parent, ProfileMode::Normal, prepare).await {
                Ok((worker, settings)) => (Some(worker), settings),
                Err(_) => (None, Settings::default()),
            }
        } else {
            (None, Settings::default())
        };
        Self {
            worker,
            scope,
            settings,
        }
    }

    pub(super) fn client(&self) -> Option<ProfileClient> {
        self.worker.as_ref().map(ProfileWorker::client)
    }

    pub(super) fn resume_playback(&self) -> bool {
        self.settings.resume
    }

    pub(super) fn take_layout(&mut self) -> Option<LayoutState> {
        self.settings.layout.take()
    }

    /// Synchronous cleanup is only called off the active UI loop.
    pub(super) fn finish(self) -> Result<(), &'static str> {
        let released = self.worker.is_none_or(|worker| worker.shutdown().is_ok());
        self.scope.finish()?;
        if released {
            Ok(())
        } else {
            Err("temporary profile shutdown failed")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use std::fs;

    #[test]
    fn normal_windows_share_one_temporary_database_per_launch() {
        let scope = Scope::acquire(Mode::Normal).unwrap();
        let root = scope.profile_parent().unwrap();
        let mut session = block_on(Session::activate(scope));
        let client = session.client().unwrap();
        let second = session.client().unwrap();
        assert_eq!(client.session_id(), second.session_id());
        assert!(session.take_layout().is_some());
        assert!(session.take_layout().is_none());
        let pending = client
            .submit(|db| db.profile().root().unwrap().to_owned())
            .unwrap();
        assert_eq!(
            block_on(pending.recv()).unwrap(),
            root.canonicalize().unwrap().join("iris-next")
        );
        session.finish().unwrap();
        assert!(second.submit(|_| ()).is_err());
        assert!(!root.exists());
    }

    #[test]
    fn limited_modes_never_activate_normal_services() {
        for mode in [
            Mode::Safe,
            #[cfg(feature = "devtools")]
            Mode::Private,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            let scope = Scope::acquire(mode).unwrap();
            let path = scope.temporary_root();
            assert!(scope.profile_parent().is_none());
            let mut session = block_on(Session::activate(scope));
            assert!(session.client().is_none());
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
            prepare,
        ))
        .unwrap();
        assert!(settings_state.layout.is_none());
        assert!(!settings_state.resume);
        let read = worker.client().submit(|db| db.revision()).unwrap();
        assert_eq!(block_on(read.recv()).unwrap(), Ok(0));
        worker.shutdown().unwrap();
        assert_eq!(fs::read(settings).unwrap(), b"[broken");
    }
}
