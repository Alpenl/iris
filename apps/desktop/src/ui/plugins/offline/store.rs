//! Only the current normal profile writer may open or create this store.
use iris_base::rt::CancelToken;
use iris_data::Profile;
use iris_plugin_host::{
    ProfileMode,
    install::{InstallError, InstallStore},
};
use std::{fs, io::ErrorKind, path::Path};

pub(super) type Scope = (u64, u64);
pub(super) type Result<T> = std::result::Result<T, InstallError>;

pub(super) fn current_root<'a>(
    profile: &'a Profile,
    scope: Scope,
    cancel: &CancelToken,
) -> Result<&'a Path> {
    if cancel.is_cancelled() || (profile.id(), profile.session_id()) != scope {
        return Err(InstallError::Stale);
    }
    Ok(profile.root()?)
}

pub(super) fn open_store(
    profile: &Profile,
    scope: Scope,
    existing: Option<InstallStore>,
    cancel: &CancelToken,
) -> Result<InstallStore> {
    let root = current_root(profile, scope, cancel)?;
    let path = root.join("plugins");
    if existing
        .as_ref()
        .is_some_and(|store| !store.belongs_to(&path))
    {
        return Err(InstallError::Stale);
    }
    let directory = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    match directory.create(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err.into()),
    }
    let fresh = InstallStore::open(&path, ProfileMode::Normal)?;
    current_root(profile, scope, cancel)?;
    Ok(existing.unwrap_or(fresh))
}
