//! An explicit user profile is never owned by the temporary launch scope.
//! Development fixtures have their own marker and a restricted command set.
#[cfg(feature = "devtools")]
mod command;
#[cfg(feature = "devtools")]
mod fixture;
mod selection;
use super::{Mode, Scope};
#[cfg(feature = "devtools")]
pub(crate) use command::Operation;
#[cfg(feature = "devtools")]
pub(crate) use fixture::Fixture;
use iris_base::fs_util::{self, FileStamp};
use iris_updater::recovery::{Mode as UpdateMode, status};
pub(crate) use selection::{Action, parse};
use selection::{Request, Target};
use std::{
    io,
    path::{Path, PathBuf},
};

const MARKER: &str = "restart.fixture";
const PREFIX: &str = "iris-next-restart-";

// The unsigned distribution is exclusively a Dev build. The policy can
// refuse a launch but cannot switch the binary to another channel's data.
fn matches_package(expected: &str, installation: Option<&status::Installation>) -> bool {
    installation.is_some_and(|info| {
        info.channel == "dev"
            && info.version == env!("CARGO_PKG_VERSION")
            && expected == format!("{}:{}", info.build, info.commit)
    })
}

fn packaged_installation(path: &Path, expected: &str) -> io::Result<status::Installation> {
    let installation =
        status::installed(path, UpdateMode::Offline).map_err(|_| io::ErrorKind::InvalidData)?;
    installation
        .filter(|info| matches_package(expected, Some(info)))
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

pub(crate) fn verify_package() -> Result<(), &'static str> {
    let Some(expected) = option_env!("IRIS_NEXT_DEV_PACKAGE") else {
        return Ok(());
    };
    const ERROR: &str =
        "missing or mismatched Iris Next Dev installation, restore the complete package";
    let path = std::env::current_exe().map_err(|_| ERROR)?;
    packaged_installation(&path, expected)
        .map(|_| ())
        .map_err(|_| ERROR)
}

pub(crate) struct Persistent {
    pub(super) parent: PathBuf,
    pub(crate) portable: bool,
    pub(crate) action: Action,
}

fn beside_program(exe: &Path) -> io::Result<&Path> {
    fs_util::enclosing_macos_app_bundle(exe)
        .unwrap_or(exe)
        .parent()
        .ok_or_else(|| io::ErrorKind::InvalidInput.into())
}

/// The policy has already validated the platform, program root and channel.
/// Keep the portable data outside a bundle, AppDir or Windows uninstall tree.
fn packaged_portable_parent(
    exe: &Path,
    form: &str,
    local_app_data: Option<&Path>,
    action: Action,
) -> io::Result<PathBuf> {
    let relative = match form {
        "windows-setup" | "windows-zip" => "iris.exe",
        "macos-app" => "Contents/MacOS/iris",
        "linux-extracted" => "usr/bin/iris",
        // A FUSE mount only identifies the read-only directory. APPIMAGE
        // can be inherited from another process and cannot select user data.
        "linux-appimage" => return Err(io::ErrorKind::Unsupported.into()),
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    let base = exe
        .ancestors()
        .nth(Path::new(relative).components().count() + 1)
        .filter(|_| exe.ends_with(relative))
        .ok_or(io::ErrorKind::InvalidData)?;
    let base = checked_parent(base)?;
    if form == "windows-setup" {
        let local = local_app_data.ok_or(io::ErrorKind::InvalidData)?;
        if base != checked_parent(&local.join("Programs"))? {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    let dir = base.join("iris-next-dev-data");
    if action == Action::Initialize {
        create_private_directory(&dir)?;
    }
    checked_parent(&dir)
}

pub(super) fn checked_parent(path: &Path) -> io::Result<PathBuf> {
    // A portable program can be at the root of a removable volume.
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    // Never follow an intermediate alias into a profile the user did not
    // select. In particular, a fixture must not become a normal profile if
    // its marker was removed or its folder was renamed.
    for component in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let meta = component.symlink_metadata()?;
        if !meta.is_dir() || fs_util::is_symlink_or_reparse(&meta) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    let parent = path.canonicalize()?;
    if parent.ancestors().any(|p| {
        p.file_name().is_some_and(|part| {
            let name = part.to_string_lossy().to_ascii_lowercase();
            name.starts_with(PREFIX) || name.starts_with(super::SESSION_PREFIX)
        })
    }) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    FileStamp::verify(&parent.join(MARKER), None)?;
    FileStamp::verify(&parent.join("session.lock"), None)?;
    Ok(parent)
}

/// Resolve the development channel only. Do not reuse the published
/// player's environment overrides, portable detection or profile name.
pub(super) fn default_directory() -> io::Result<PathBuf> {
    let variable = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
    };
    #[cfg(target_os = "macos")]
    let dir = variable("HOME")?.join("Library/Application Support/Iris Next Dev");
    #[cfg(windows)]
    let dir = variable("APPDATA")?.join("Iris Next Dev");
    #[cfg(not(any(windows, target_os = "macos")))]
    let dir = match std::env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
        Some(_) => variable("XDG_CONFIG_HOME")?,
        None => variable("HOME")?.join(".config"),
    }
    .join("io.github.alpenl.iris-next.dev");
    #[cfg(feature = "devtools")]
    let dir = dir.join("devtools");
    Ok(dir)
}

fn create_private_directory(dir: &Path) -> io::Result<()> {
    let builder = &mut std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn ensure_parent(dir: &Path) -> io::Result<PathBuf> {
    if !dir.is_absolute()
        || dir
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Validate each existing ancestor before creating any child. An
    // already occupied or incomplete Next root is handled by Profile.
    for path in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() && !fs_util::is_symlink_or_reparse(&meta) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
                checked_parent(parent)?;
                if let Err(e) = create_private_directory(path)
                    && e.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(e);
                }
                checked_parent(path)?;
            }
            Err(e) => return Err(e),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
    }
    checked_parent(dir)
}

impl Persistent {
    pub(super) fn standard(dir: &Path) -> io::Result<Self> {
        Ok(Self {
            parent: ensure_parent(dir)?,
            portable: false,
            action: Action::Window,
        })
    }

    fn select(target: Target, action: Action) -> io::Result<Self> {
        let (parent, portable) = match target {
            Target::Directory(path) => (checked_parent(&path)?, false),
            Target::Portable => {
                let exe = std::env::current_exe()?.canonicalize()?;
                let parent = if let Some(expected) = option_env!("IRIS_NEXT_DEV_PACKAGE") {
                    let package = packaged_installation(&exe, expected)?;
                    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
                    packaged_portable_parent(&exe, &package.install_type, local.as_deref(), action)?
                } else {
                    checked_parent(beside_program(&exe)?)?
                };
                (parent, true)
            }
        };
        Ok(Self {
            parent,
            portable,
            action,
        })
    }
}

impl Scope {
    #[cfg(test)]
    pub(crate) fn temporary_root(&self) -> PathBuf {
        self.directory.path().to_owned()
    }

    pub(crate) fn select(
        mut self,
        request: Option<Request>,
        paths: &[PathBuf],
    ) -> Result<Self, &'static str> {
        let Some(request) = request else {
            return Ok(self);
        };
        if self.mode != Mode::Normal || self.owns_directory().is_err() || self.persistent.is_some()
        {
            self.finish()?;
            return Err("profile selection rejected");
        }
        #[cfg(feature = "devtools")]
        if self.fixture.is_some() {
            self.finish()?;
            return Err("profile already selected");
        }
        match request {
            Request::Persistent(target, action) => {
                if action != Action::Window && !paths.is_empty() {
                    self.finish()?;
                    return Err("profile maintenance cannot open media");
                }
                let portable = matches!(target, Target::Portable);
                let Ok(profile) = Persistent::select(target, action) else {
                    self.finish()?;
                    return Err(if portable && cfg!(target_os = "linux") {
                        "portable profile unavailable. Extract an AppImage before using --portable and select a writable location"
                    } else if portable {
                        "portable profile unavailable. Use a writable location beside the program"
                    } else {
                        "selected profile parent is unavailable or unsafe"
                    });
                };
                self.persistent = Some(profile);
            }
            #[cfg(feature = "devtools")]
            Request::Fixture(request) => {
                let Some(fixture) = self.authorize(request, paths) else {
                    self.finish()?;
                    return Err("temporary profile selection rejected");
                };
                self.fixture = Some(fixture);
            }
        }
        Ok(self)
    }

    #[cfg(feature = "devtools")]
    fn authorize(&self, request: command::Selection, paths: &[PathBuf]) -> Option<Fixture> {
        let root = self.directory.path().parent()?;
        let fixture = Fixture::select(root, request).ok()?;
        fixture.authorize(paths).ok()?;
        Some(fixture)
    }

    pub(crate) fn profile_parent(&self) -> Option<PathBuf> {
        if self.mode != Mode::Normal || self.owns_directory().is_err() {
            return None;
        }
        if let Some(selected) = &self.persistent {
            return checked_parent(&selected.parent)
                .ok()
                .filter(|path| path == &selected.parent);
        }
        #[cfg(feature = "devtools")]
        if let Some(fixture) = &self.fixture {
            return fixture.verify().ok();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn packaged_identity_is_checked_before_selecting_a_profile() {
        let mut info = status::Installation {
            channel: "dev".into(),
            install_type: "macos-app".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            build: 7,
            commit: "a".repeat(40),
            policy: iris_updater::recovery::Policy::Disabled,
        };
        let pin = format!("7:{}", info.commit);
        assert!(matches_package(&pin, Some(&info)));
        assert!(!matches_package(&pin, None));
        assert!(!matches_package(&format!("8:{}", info.commit), Some(&info)));
        assert!(!matches_package(
            &format!("7:{}", "b".repeat(40)),
            Some(&info)
        ));
        for channel in ["preview", "stable"] {
            info.channel = channel.into();
            assert!(!matches_package(&pin, Some(&info)));
        }
        info.channel = "dev".into();
        info.version = "0.0.65535".into();
        assert!(!matches_package(&pin, Some(&info)));
    }

    #[test]
    fn portable_data_lives_beside_the_program_never_inside_an_app_bundle() {
        let root = Path::new("distribution");
        for exe in [
            root.join("iris"),
            root.join("Iris Next.app/Contents/MacOS/iris"),
        ] {
            assert_eq!(beside_program(&exe).unwrap(), root);
        }
    }

    #[test]
    fn packaged_portable_roots_survive_program_removal_and_only_initialize_once() {
        use iris_data::{Profile, ProfileMode};
        for (form, program) in [
            ("windows-zip", "Iris Next Dev/iris.exe"),
            ("windows-setup", "Iris Next Dev/iris.exe"),
            ("macos-app", "Iris Next Dev.app/Contents/MacOS/iris"),
            ("linux-extracted", "Iris Next Dev.AppDir/usr/bin/iris"),
            ("linux-extracted", "squashfs-root/usr/bin/iris"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let local = temp.path().canonicalize().unwrap();
            let base = local.join(if form == "windows-setup" {
                "Programs"
            } else {
                "Iris-Next-dev-0.0.67-b7"
            });
            let exe = base.join(program);
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(&exe, b"program").unwrap();
            let legacy = base.join("portable_data");
            fs::create_dir(&legacy).unwrap();
            fs::write(legacy.join("settings.conf"), b"old").unwrap();
            let select = |action| packaged_portable_parent(&exe, form, Some(&local), action);
            let data = base.join("iris-next-dev-data");
            assert!(select(Action::Verify).is_err());
            assert!(select(Action::Window).is_err());
            assert!(!data.exists());
            fs::write(&data, b"occupied").unwrap();
            assert!(select(Action::Initialize).is_err());
            assert_eq!(fs::read(&data).unwrap(), b"occupied");
            fs::remove_file(&data).unwrap();
            let parent = select(Action::Initialize).unwrap();
            assert_eq!(parent, data);
            let profile = Profile::create(&parent, ProfileMode::Normal, true).unwrap();
            assert_eq!(profile.root().unwrap(), data.join("iris-next-portable"));
            let id = profile.id();
            drop(profile);
            assert!(select(Action::Initialize).is_err());
            let parent = select(Action::Verify).unwrap();
            assert_eq!(select(Action::Window).unwrap(), parent);
            fs::remove_dir_all(base.join(Path::new(program).iter().next().unwrap())).unwrap();
            let profile = Profile::reopen(&parent, ProfileMode::Normal, true).unwrap();
            assert_eq!(profile.id(), id);
            assert_eq!(fs::read(legacy.join("settings.conf")).unwrap(), b"old");
            assert!(!base.join("iris-next-portable").exists());
        }
    }

    #[test]
    fn packaged_portable_refuses_a_mount_and_an_unknown_setup_location() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir(root.join("Programs")).unwrap();
        for (form, relative) in [
            ("linux-appimage", ".mount_demo/usr/bin/iris"),
            ("windows-setup", "Iris Next Dev/iris.exe"),
            ("linux-extracted", "Iris Next Dev.AppDir/iris"),
        ] {
            let exe = root.join(relative);
            for local in [None, Some(root.as_path())] {
                assert!(packaged_portable_parent(&exe, form, local, Action::Initialize).is_err());
            }
        }
        assert!(!root.join("iris-next-dev-data").exists());
    }

    #[test]
    fn selections_do_not_adopt_temporary_scopes_or_fixtures() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().canonicalize().unwrap();
        let request = |parent| {
            Some(Request::Persistent(
                Target::Directory(parent),
                Action::Initialize,
            ))
        };
        let ephemeral = Scope::acquire(Mode::Normal).unwrap();
        let temporary = ephemeral.temporary_root();
        assert!(checked_parent(&temporary).is_err());
        let reserved = root.join(format!("{PREFIX}{}", "b".repeat(32)));
        fs::create_dir(&reserved).unwrap();
        assert!(checked_parent(&reserved).is_err());
        fs::rename(&reserved, root.join("renamed")).unwrap();
        let moved = root.join("renamed");
        fs::write(moved.join(MARKER), b"owned by a test").unwrap();
        assert!(checked_parent(&moved).is_err());
        let safe = Scope::acquire(Mode::Safe).unwrap();
        assert!(safe.select(request(root.clone()), &[]).is_err());
        let selected = ephemeral.select(request(root.clone()), &[]).unwrap();
        assert_eq!(selected.profile_parent(), Some(root.clone()));
        assert!(selected.select(request(root.clone()), &[]).is_err());
        assert!(!temporary.exists());
        assert_eq!(fs::read(moved.join(MARKER)).unwrap(), b"owned by a test");
        assert!(!root.join("iris-next").exists());
    }

    #[cfg(unix)]
    #[test]
    fn parent_selection_rejects_intermediate_links_and_rechecks_before_use() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().canonicalize().unwrap();
        let selected = root.join("data");
        let nested = selected.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let scope = Scope::acquire(Mode::Normal)
            .unwrap()
            .select(
                Some(Request::Persistent(
                    Target::Directory(nested),
                    Action::Verify,
                )),
                &[],
            )
            .unwrap();
        let replaced = root.join("moved");
        fs::rename(&selected, &replaced).unwrap();
        std::os::unix::fs::symlink(&replaced, &selected).unwrap();
        assert!(scope.profile_parent().is_none());
        assert!(checked_parent(&selected).is_err());
        assert!(checked_parent(&selected.join("nested")).is_err());
        scope.finish().unwrap();
        assert_eq!(replaced.join("nested").read_dir().unwrap().count(), 0);
    }

    #[test]
    fn replaced_session_markers_do_not_authorize_deletion() {
        let parent = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir_in(parent.path()).unwrap();
        let marker = directory.path().join("session.lock");
        let owner = std::fs::File::create_new(&marker).unwrap();
        owner.try_lock().unwrap();
        let stamp =
            iris_base::fs_util::FileStamp::from_file(&owner, &owner.metadata().unwrap()).unwrap();
        let scope = Scope {
            mode: Mode::Normal,
            directory: crate::startup::SessionDir::from_parts(owner, stamp, directory),
            persistent: None,
            repair: None,
            #[cfg(feature = "devtools")]
            fixture: None,
        };
        fs::rename(&marker, parent.path().join("old.lock")).unwrap();
        fs::write(&marker, b"someone else").unwrap();
        assert!(scope.finish().is_err());
        assert_eq!(fs::read(&marker).unwrap(), b"someone else");
    }
}
