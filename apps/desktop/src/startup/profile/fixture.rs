//! Reopen a script-owned fixture only when the process temporary directory,
//! build version, fixture name and persistent profile ID all agree.
use super::command::{Operation, Selection};
use iris_base::fs_util::{self, FileStamp};
use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};

const MARKER: &str = "restart.fixture";
const PREFIX: &str = "iris-next-restart-";

pub(crate) struct Fixture {
    path: PathBuf,
    pub(crate) action: Operation,
    pub(crate) expected: Option<u64>,
    seal: Option<FileStamp>,
}

fn require(condition: bool) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(ErrorKind::InvalidInput.into())
    }
}

fn regular_directory(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    require(meta.is_dir() && !fs_util::is_symlink_or_reparse(&meta))
}

fn reserve(root: &Path, selected: &Path, init: bool) -> io::Result<PathBuf> {
    require(selected.is_absolute() && !selected.components().any(|c| c == Component::ParentDir))?;
    let name = selected
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(ErrorKind::InvalidInput)?;
    let nonce = name.strip_prefix(PREFIX).ok_or(ErrorKind::InvalidInput)?;
    require(
        nonce.len() == 32
            && nonce
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
    )?;
    let parent = selected.parent().ok_or(ErrorKind::InvalidInput)?;
    // Check lexical containment before resolving anything the caller supplied.
    let canonical = root.canonicalize()?;
    require(same_path(parent, root) || same_path(parent, &canonical))?;
    let path = canonical.join(name);
    if init {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&path)?;
    }
    regular_directory(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        require(path.symlink_metadata()?.permissions().mode() & 0o777 == 0o700)?;
    }
    Ok(path)
}

fn contents(path: &Path, profile: u64) -> io::Result<String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(ErrorKind::InvalidInput)?;
    Ok(format!(
        "iris-next-fixture-v1\n{}\n{name}\n{profile}\n",
        env!("CARGO_PKG_VERSION")
    ))
}

impl Fixture {
    pub(super) fn select(root: &Path, request: Selection) -> io::Result<Self> {
        let init = request.action == Operation::Init;
        let path = reserve(root, &request.path, init)?;
        let mut fixture = Self {
            path,
            action: request.action,
            expected: None,
            seal: None,
        };
        if !init {
            let (text, stamp) =
                fs_util::read_stamped_utf8_bounded(&fixture.path.join(MARKER), 256)?
                    .ok_or(ErrorKind::InvalidData)?;
            let id: u64 = text
                .lines()
                .last()
                .and_then(|line| line.parse().ok())
                .ok_or(ErrorKind::InvalidData)?;
            require(id != 0 && text == contents(&fixture.path, id)?)?;
            fixture.expected = Some(id);
            fixture.seal = Some(stamp);
            fixture.verify()?;
        }
        Ok(fixture)
    }

    pub(super) fn verify(&self) -> io::Result<PathBuf> {
        regular_directory(&self.path)?;
        FileStamp::verify(&self.path.join(MARKER), self.seal.as_ref())?;
        if self.expected.is_some() {
            let data = self.path.join("iris-next");
            regular_directory(&data)?;
            for name in [
                "profile.id",
                "profile.lock",
                "library.writer",
                "library.sqlite3",
            ] {
                require(FileStamp::read(&data.join(name))?.is_some())?;
            }
        } else {
            require(self.path.read_dir()?.next().is_none())?;
        }
        Ok(self.path.clone())
    }

    pub(crate) fn publish(&self, id: u64) -> io::Result<()> {
        require(self.action == Operation::Init && self.expected.is_none())?;
        regular_directory(&self.path)?;
        let mut file = File::create_new(self.path.join(MARKER))?;
        file.write_all(contents(&self.path, id)?.as_bytes())?;
        file.sync_all()
    }

    pub(super) fn authorize(&self, paths: &[PathBuf]) -> io::Result<()> {
        if let Operation::Import(path) = &self.action {
            self.clip(path)?;
        }
        match paths {
            [] => Ok(()),
            [path] if self.action == Operation::Window => {
                let parent = path.parent().ok_or(ErrorKind::InvalidInput)?;
                let (clip, _) = self.clip(parent)?;
                require(same_path(path, &clip))
            }
            _ => Err(ErrorKind::InvalidInput.into()),
        }
    }

    // Accept the script's single generated Y4M plate only. No discovery,
    // traversal, network paths or follow-up scan of other user directories.
    pub(crate) fn clip(&self, selected: &Path) -> io::Result<(PathBuf, FileStamp)> {
        let expected = self
            .path
            .parent()
            .ok_or(ErrorKind::InvalidInput)?
            .join("media");
        require(same_path(selected, &expected))?;
        regular_directory(&expected)?;
        let clip = expected.join("clip.y4m");
        let mut entries = expected.read_dir()?;
        require(
            entries
                .next()
                .transpose()?
                .is_some_and(|entry| entry.path() == clip)
                && entries.next().is_none(),
        )?;
        let (mut input, stamp) =
            fs_util::open_stamped_file(&clip)?.ok_or(ErrorKind::InvalidData)?;
        require(stamp.len() <= 16 * 1024 * 1024)?;
        const HEADER: &[u8] = b"YUV4MPEG2 W96 H64 F10:1 Ip A1:1 C420jpeg\n";
        let mut bytes = [0u8; HEADER.len()];
        input.read_exact(&mut bytes)?;
        require(bytes == HEADER)?;
        FileStamp::verify(&clip, Some(&stamp))?;
        Ok((clip, stamp))
    }
}

#[cfg(not(windows))]
fn same_path(a: &Path, b: &Path) -> bool {
    a == b
}

#[cfg(windows)]
fn same_path(a: &Path, b: &Path) -> bool {
    use std::path::Prefix;
    fn local(path: &Path) -> Option<(u8, std::path::Components<'_>)> {
        let mut rest = path.components();
        let Component::Prefix(first) = rest.next()? else {
            return None;
        };
        match first.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some((letter, rest)),
            _ => None,
        }
    }
    matches!((local(a), local(b)), (Some(left), Some(right)) if left == right)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(parent: &Path) -> PathBuf {
        parent.join(format!("{PREFIX}{}", "a".repeat(32)))
    }

    #[test]
    fn initialization_never_adopts_another_folder_or_follows_an_alias() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().canonicalize().unwrap();
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        // On a verbatim Windows path, PathBuf::join("..") removes "other"
        // before reserve sees it. Keep the original input bytes for this case.
        let mut traversal = other.as_os_str().to_owned();
        traversal.push(std::path::MAIN_SEPARATOR_STR);
        traversal.push("..");
        traversal.push(std::path::MAIN_SEPARATOR_STR);
        traversal.push(path(&root).file_name().unwrap());
        let traversal = PathBuf::from(traversal);
        assert!(traversal.components().any(|c| c == Component::ParentDir));
        for bad in [
            path(&other),
            root.join("iris-next"),
            root.join(PREFIX),
            traversal,
            root.join(format!("{PREFIX}{}", "A".repeat(32))),
        ] {
            assert!(reserve(&root, &bad, true).is_err());
        }
        assert!(other.read_dir().unwrap().next().is_none());
        let selected = path(&root);
        assert_eq!(reserve(&root, &selected, true).unwrap(), selected);
        fs::write(selected.join("unrelated"), b"keep").unwrap();
        assert!(reserve(&root, &selected, true).is_err());
        assert!(
            Fixture::select(
                &root,
                Selection {
                    path: selected.clone(),
                    action: Operation::Window
                }
            )
            .is_err()
        );
        assert_eq!(fs::read(selected.join("unrelated")).unwrap(), b"keep");
        #[cfg(unix)]
        {
            let alias = path(&other);
            std::os::unix::fs::symlink(&selected, &alias).unwrap();
            assert!(reserve(&other, &alias, false).is_err());
        }
    }

    #[test]
    fn reopen_requires_the_same_marker_and_one_explicit_clip() {
        use iris_data::{Profile, ProfileMode, db::Database};
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().canonicalize().unwrap();
        let select = |action| {
            Fixture::select(
                &root,
                Selection {
                    path: path(&root),
                    action,
                },
            )
        };
        let fresh = select(Operation::Init).unwrap();
        let parent = fresh.verify().unwrap();
        let profile = Profile::open(&parent, ProfileMode::Normal).unwrap();
        drop(Database::open(&profile).unwrap());
        let id = profile.id();
        fresh.publish(id).unwrap();
        drop(profile);
        let window = select(Operation::Window).unwrap();
        assert_eq!(window.expected, Some(id));
        let media = root.join("media");
        fs::create_dir(&media).unwrap();
        let clip = media.join("clip.y4m");
        fs::write(&clip, b"YUV4MPEG2 W96 H64 F10:1 Ip A1:1 C420jpeg\nFRAME\n").unwrap();
        assert!(window.authorize(std::slice::from_ref(&clip)).is_ok());
        assert!(window.authorize(&[clip.clone(), clip.clone()]).is_err());
        assert!(window.authorize(&[root.join("unrelated")]).is_err());
        fs::write(media.join("extra"), b"another file").unwrap();
        assert!(window.authorize(&[clip]).is_err());
        let marker = parent.join(MARKER);
        fs::rename(&marker, root.join("saved")).unwrap();
        fs::write(&marker, contents(&parent, id).unwrap()).unwrap();
        assert!(window.verify().is_err());
        fs::write(&marker, b"other build").unwrap();
        assert!(select(Operation::Inspect).is_err());
    }
}
