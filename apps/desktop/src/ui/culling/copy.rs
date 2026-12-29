//! Only host picker results reach this module. Resolve names without creating
//! a file. Review and publish are distinct, one-shot operations.
mod names;
use super::{BUSY, CHANGED, Job, STOPPED};
use crate::{profile::ProfileClient, startup};
use iris_app::resume::MediaKey;
use iris_base::{
    fs_util::{FileStamp, new_file::NewFile, open_stamped_file},
    text::has_control_or_bidi,
};
use iris_data::library::LibraryIndex;
use iris_plugin_host::culling::{Photo, PhotoFilter};
use names::Names;
use std::{
    collections::HashSet,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

const TARGET: &str = "请选择其他可写的本地文件夹。";
const EMPTY: &str = "没有照片符合筛选条件。";
const ALTERED: &str = "照片、筛选结果或目标已改变。请重新确认。";

#[derive(PartialEq, Eq)]
struct Selection {
    profile: PathBuf,
    rows: Vec<Selected>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Selected {
    media: MediaKey,
    object: Option<(u64, u64)>,
    digest: [u8; 32],
}

async fn selection(
    profile: &ProfileClient,
    photos: Arc<[Photo]>,
    filter: PhotoFilter,
    job: &Job,
) -> Result<Selection, &'static str> {
    job.check()?;
    if job.marks.is_none() {
        return Err(STOPPED);
    }
    let grant = job.clone();
    profile
        .submit(move |db| {
            grant.check()?;
            let profile = db.profile().root().map_err(|_| BUSY)?.to_owned();
            let index = LibraryIndex::open(db).map_err(|_| BUSY)?;
            let mut rows = Vec::new();
            for group in photos.chunks(64) {
                grant.check()?;
                let keys = group.iter().map(Photo::media).collect::<Vec<_>>();
                let included = db
                    .filter_marks(&keys, filter)
                    .map_err(|_| BUSY)?
                    .into_iter()
                    .collect::<HashSet<_>>();
                for photo in group.iter().filter(|item| included.contains(&item.media())) {
                    let entry = index.view().get(photo.media()).ok_or(CHANGED)?;
                    let file = photo.local_file(entry).ok_or(CHANGED)?;
                    rows.push(Selected {
                        media: photo.media(),
                        object: file.object,
                        digest: file.digest,
                    });
                }
            }
            Ok(Selection { profile, rows })
        })
        .map_err(|_| BUSY)?
        .recv()
        .await
        .map_err(|_| BUSY)?
}

struct Output {
    source: PathBuf,
    stamp: FileStamp,
    digest: [u8; 32],
    name: String,
}

pub(super) struct Plan {
    display: std::sync::Weak<super::Permit>,
    anchor: NewFile,
    folder: PathBuf,
    selection: Selection,
    files: Vec<Output>,
    renamed: usize,
    bytes: u64,
}

pub(super) struct Review {
    display: std::sync::Weak<super::Permit>,
    photos: Arc<[Photo]>,
    selection: Selection,
}

fn target(
    names: &mut Names,
    anchor: &mut Option<NewFile>,
    folder: &Path,
    original: &str,
    active: impl Fn() -> bool,
) -> io::Result<String> {
    let (name, ()) = names.select(original, |name| {
        if !active() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let path = folder.join(name);
        match path.symlink_metadata() {
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if let Some(first) = anchor.as_ref() {
            drop(first.sibling(name.as_ref())?);
        } else {
            *anchor = Some(NewFile::selected_for_batch(&path)?);
        }
        Ok(Some(()))
    })?;
    Ok(name)
}

impl Review {
    pub(super) async fn selected(
        profile: ProfileClient,
        photos: Arc<[Photo]>,
        filter: PhotoFilter,
        job: Job,
    ) -> Result<Self, &'static str> {
        let selection = selection(&profile, photos.clone(), filter, &job).await?;
        if selection.rows.is_empty() {
            return Err(EMPTY);
        }
        Ok(Self {
            display: Arc::downgrade(&job.display),
            photos,
            selection,
        })
    }

    // Nothing awaits the profile worker between the picker response and
    // pinning the directory. The final confirmation rechecks the selection.
    pub(super) fn prepare(self, picked: PathBuf, job: Job) -> Result<Plan, &'static str> {
        let Self {
            display,
            photos,
            selection,
        } = self;
        job.check_origin(&display)?;
        let folder = startup::resolve_local(&picked)
            .filter(|p| p.is_dir())
            .ok_or(TARGET)?;
        if folder.to_str().is_none_or(has_control_or_bidi) {
            return Err(TARGET);
        }
        let protected = selection.profile.canonicalize().map_err(|_| BUSY)?;
        if folder.starts_with(protected)
            || startup::resolve_local(&picked).as_ref() != Some(&folder)
        {
            return Err(TARGET);
        }
        let mut names = Names::default();
        let mut anchor = None;
        let mut files = Vec::new();
        let mut renamed = 0;
        let mut bytes = 0u64;
        let mut remaining = selection.rows.iter().peekable();
        for photo in photos.iter() {
            let Some(&&Selected {
                media,
                object,
                digest,
            }) = remaining.peek()
            else {
                break;
            };
            if photo.media() != media {
                continue;
            }
            remaining.next();
            job.check()?;
            let source = photo.path();
            if startup::resolve_local(source).as_deref() != Some(source) {
                return Err(CHANGED);
            }
            let stamp = FileStamp::read(source)
                .map_err(|_| CHANGED)?
                .ok_or(CHANGED)?;
            if stamp.object_id() != object {
                return Err(CHANGED);
            }
            let original = source.file_name().and_then(|v| v.to_str()).ok_or(CHANGED)?;
            let name = target(&mut names, &mut anchor, &folder, original, || {
                job.check().is_ok()
            })
            .map_err(|_| TARGET)?;
            renamed += usize::from(name != original);
            bytes = bytes.checked_add(stamp.len()).ok_or(TARGET)?;
            files.push(Output {
                source: source.to_owned(),
                stamp,
                digest,
                name,
            });
        }
        if files.len() != selection.rows.len() {
            return Err(ALTERED);
        }
        Ok(Plan {
            display,
            anchor: anchor.ok_or(EMPTY)?,
            folder,
            selection,
            files,
            renamed,
            bytes,
        })
    }
}

impl Plan {
    pub(super) fn review(&self) -> String {
        format!(
            "向 {} 新建 {} 张照片，共 {} 字节。同名避让 {} 张，不覆盖已有文件。",
            self.folder.display(),
            self.files.len(),
            self.bytes,
            self.renamed
        )
    }

    pub(super) fn names(&self) -> impl ExactSizeIterator<Item = String> {
        self.files.iter().map(|file| {
            let source = startup::file_title(&file.source);
            if source == file.name {
                source
            } else {
                format!("{source} → {}", file.name)
            }
        })
    }

    pub(super) async fn publish(
        self,
        profile: ProfileClient,
        photos: Arc<[Photo]>,
        filter: PhotoFilter,
        job: Job,
    ) -> Result<String, &'static str> {
        job.check_origin(&self.display)?;
        if self.selection != selection(&profile, photos, filter, &job).await?
            || startup::resolve_local(&self.folder).as_ref() != Some(&self.folder)
        {
            return Err(ALTERED);
        }
        let allowed = || job.check().is_ok();
        for (done, output) in self.files.iter().enumerate() {
            if !allowed() || copy_one(&self.anchor, output, allowed).is_err() {
                return Ok(format!(
                    "已复制 {done} 张。在「{}」处停止，请核对目标文件夹后重新确认。",
                    output.name
                ));
            }
        }
        Ok(format!(
            "已复制 {} 张照片，原图保持不变。",
            self.files.len()
        ))
    }
}

fn copy_one(anchor: &NewFile, output: &Output, allowed: impl Fn() -> bool) -> io::Result<()> {
    let unchanged = || {
        allowed()
            && startup::resolve_local(&output.source).as_ref() == Some(&output.source)
            && FileStamp::verify(&output.source, Some(&output.stamp)).is_ok()
    };
    if !unchanged() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let (mut file, stamp) = open_stamped_file(&output.source)?.ok_or(io::ErrorKind::NotFound)?;
    if stamp != output.stamp {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let destination = anchor.sibling(output.name.as_ref())?;
    let mut stage = destination.stage(stamp.len(), Some(output.digest))?;
    let mut block = vec![0; 128 * 1024];
    loop {
        if !allowed() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        stage.append(&block[..n])?;
    }
    if FileStamp::from_file(&file, &file.metadata()?)? != stamp {
        return Err(io::ErrorKind::InvalidData.into());
    }
    stage.publish(unchanged)?;
    Ok(())
}

#[cfg(test)]
mod tests;
