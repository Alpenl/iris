//! Exchange relative local occurrences, never player commands or file grants.
//! A directory scan authorizes reading its selected media, not writing a list.
use super::*;
use crate::{profile::ProfileClient, startup};
use gpui::PathPromptOptions;
use iris_app::{
    OpenIntent,
    feed::Location,
    file_intent,
    playlist::m3u::{MAX_M3U_BYTES, PlaylistLocation, export_m3u8, import_m3u},
};
use iris_base::{
    fs_util::{
        FileStamp,
        new_file::{NewFile, content_sha256},
        read_stamped_file_bounded,
    },
    rt::CancelToken,
    text::has_control_or_bidi,
};
use iris_data::{
    db::Database,
    library::{LibraryIndex, LibraryRevision},
    playlist::PlaylistStore,
};
use std::path::{Component, Path};

#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq, Eq)]
enum Issue {
    Folder,
    Invalid,
    Unresolved,
    Changed,
    Destination,
    Busy,
    Cancelled,
}

type Checked<T> = Result<T, Issue>;

impl Issue {
    fn labels(&self) -> (&'static str, &'static str) {
        match self {
            Self::Folder => (
                "请先在图库添加目录，清单和媒体须在同一目录。",
                "Add the media folder in Gallery. Choose a playlist inside it.",
            ),
            Self::Invalid => (
                "请使用限额内的 UTF-8 清单，仅列同目录媒体的相对文件名。",
                "Choose a UTF-8 playlist up to 8 MiB with only relative filenames in this folder.",
            ),
            Self::Unresolved => (
                "含未登记、同名冲突或未授权项目。请恢复文件并重新添加目录。",
                "An item is missing, ambiguous or inaccessible. Restore files and add the folder again.",
            ),
            Self::Changed => (
                "清单、资料或文件已变化，请重新选择并核对。",
                "The playlist, library or files changed. Select and review again.",
            ),
            Self::Destination => (
                "请选择同目录内尚不存在且可写的 .m3u8 文件。",
                "Choose a new, writable .m3u8 file in this folder.",
            ),
            Self::Busy => ("资料库暂不可用，请重试。", "Library unavailable. Retry."),
            Self::Cancelled => ("操作已取消。", "Cancelled."),
        }
    }
}

fn active(stop: &CancelToken) -> Checked<()> {
    if stop.is_cancelled() {
        Err(Issue::Cancelled)
    } else {
        Ok(())
    }
}

fn safe_leaf(value: &str) -> bool {
    if value.is_empty()
        || value.ends_with([' ', '.'])
        || value.contains([
            '\\', '/', ':', '?', '*', '<', '>', '|', '"', '%', '\u{2028}', '\u{2029}',
        ])
        || has_control_or_bidi(value)
        || Path::new(value).file_name().is_none_or(|s| s != value)
    {
        return false;
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

// The format adapter deliberately accepts public URLs, absolute paths and
// leading '..' and can report skipped rows. Reject these *before* normalization.
// Only plain relative names and the two offline metadata tags are admitted.
fn validate(bytes: &[u8]) -> Checked<()> {
    if bytes.is_empty() || bytes.len() > MAX_M3U_BYTES {
        return Err(Issue::Invalid);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Issue::Invalid)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut header = false;
    let mut title = false;
    let mut rows = 0;
    for line in text.split(['\r', '\n']).filter(|s| !s.is_empty()) {
        if line.len() > 8192
            || line != line.trim()
            || has_control_or_bidi(line)
            || line.contains(['\u{2028}', '\u{2029}', '\u{feff}'])
        {
            return Err(Issue::Invalid);
        }
        if line.eq_ignore_ascii_case("#EXTM3U") && !header && !title && rows == 0 {
            header = true;
            continue;
        }
        if !title
            && line
                .get(..8)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("#EXTINF:"))
        {
            let (duration, label) = line[8..].split_once(',').ok_or(Issue::Invalid)?;
            if !duration.parse::<f64>().is_ok_and(f64::is_finite)
                || label.trim().is_empty()
                || label.len() > 256
                || label.contains([':', '/', '\\', '?', '@', '='])
            {
                return Err(Issue::Invalid);
            }
            title = true;
            continue;
        }
        let leaf = line
            .strip_prefix("./")
            .or_else(|| line.strip_prefix(".\\"))
            .unwrap_or(line);
        if line.starts_with('#') || !safe_leaf(leaf) || !file_intent(Path::new(leaf)).can_play() {
            return Err(Issue::Invalid);
        }
        title = false;
        rows += 1;
        if rows > MAX_PLAYLIST_ROWS {
            return Err(Issue::Invalid);
        }
    }
    if title || rows == 0 {
        return Err(Issue::Invalid);
    }
    Ok(())
}

struct Folder {
    root: PathBuf,
    // Only the exact pairs granted by the current visible directory.
    paths: HashMap<MediaKey, std::ffi::OsString>,
}

impl Folder {
    fn capture(batch: &LocalBatch, browser: &SourceBrowser, scope: Scope) -> Checked<Self> {
        let (root, items) = batch.items().split_first().ok_or(Issue::Folder)?;
        if !matches!(root.intent(), OpenIntent::Directory { truncated: false })
            || browser.profile().0 != scope.profile
            || browser.len() != items.len()
        {
            return Err(Issue::Folder);
        }
        let root = root
            .path()
            .filter(|p| p.is_absolute())
            .ok_or(Issue::Folder)?;
        let mut paths = HashMap::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let key = browser.row(index).ok_or(Issue::Changed)?.media();
            let path = item.path().ok_or(Issue::Changed)?;
            let leaf = path.file_name().ok_or(Issue::Changed)?;
            if !item.intent().can_play()
                || path.parent() != Some(root)
                || paths.insert(key, leaf.to_owned()).is_some()
            {
                return Err(Issue::Changed);
            }
        }
        Ok(Self {
            root: root.to_owned(),
            paths,
        })
    }

    fn selected(&self, selection: &Path, export: bool) -> Checked<PathBuf> {
        let name = selection
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(Issue::Invalid)?;
        let parent = selection.parent().ok_or(Issue::Folder)?;
        let ext = selection.extension().and_then(|s| s.to_str()).unwrap_or("");
        if !safe_leaf(name)
            || !selection.is_absolute()
            || selection
                .components()
                .any(|part| part == Component::ParentDir)
            || selection.as_os_str() != parent.join(name).as_os_str()
            || (!ext.eq_ignore_ascii_case("m3u8") && (export || !ext.eq_ignore_ascii_case("m3u")))
        {
            return Err(if export {
                Issue::Destination
            } else {
                Issue::Invalid
            });
        }
        if startup::resolve_local(parent).as_deref() != Some(&self.root)
            || startup::resolve_local(&self.root).as_deref() != Some(&self.root)
        {
            return Err(Issue::Folder);
        }
        let path = self.root.join(name);
        if path
            .to_str()
            .is_none_or(|s| has_control_or_bidi(s) || s.contains(['\u{2028}', '\u{2029}']))
        {
            return Err(Issue::Invalid);
        }
        if !export && startup::resolve_local(&path).as_deref() != Some(&path) {
            return Err(Issue::Changed);
        }
        Ok(path)
    }
}

#[derive(Clone, Copy)]
struct Version {
    list: ListVersion,
    record: u64,
}

impl Version {
    fn of(store: &PlaylistStore) -> Self {
        Self {
            list: store.list().version(),
            record: store.revision(),
        }
    }
    fn open(self, db: &Database<'_>) -> Checked<PlaylistStore> {
        PlaylistStore::open(db, self.list.id)
            .map_err(|_| Issue::Busy)?
            .filter(|s| s.list().version() == self.list && s.revision() == self.record)
            .ok_or(Issue::Changed)
    }
}

enum Plan {
    Create {
        name: String,
        stamp: FileStamp,
        tracks: Vec<Track>,
    },
    Save {
        target: NewFile,
        version: Version,
        bytes: Vec<u8>,
    },
}

pub(super) struct Review {
    path: PathBuf,
    base: LibraryRevision,
    count: usize,
    missing: Vec<String>,
    files: HashMap<MediaKey, (PathBuf, Option<FileStamp>)>,
    plan: Plan,
}

fn prepare(
    folder: &Folder,
    selection: &Path,
    index: &LibraryIndex,
    source: Option<&PlaylistStore>,
    stop: &CancelToken,
) -> Checked<Review> {
    active(stop)?;
    let path = folder.selected(selection, source.is_some())?;
    let mut names = HashMap::new();
    for row in index.view().entries() {
        active(stop)?;
        if let Location::Local(file) = &row.location
            && file.path.parent() == Some(folder.root.as_path())
        {
            // A missing cut and a new occupant may have the exact same name.
            names
                .entry(file.path.as_path())
                .and_modify(|key| *key = None)
                .or_insert(Some(row.key));
        }
    }
    let locate = |key: MediaKey| {
        let item = index.view().get(key)?;
        let Location::Local(file) = &item.location else {
            return None;
        };
        if names.get(file.path.as_path()) != Some(&Some(key))
            || (item.available && folder.paths.get(&key)?.as_os_str() != file.path.file_name()?)
        {
            return None;
        }
        Some(file)
    };
    let (bytes, stamp) = if let Some(store) = source {
        let export = export_m3u8(&path, store.list(), |key| {
            locate(key).map(|file| PlaylistLocation::File(file.path.clone()))
        })
        .map_err(|_| Issue::Invalid)?;
        if export.skipped != 0 || export.exported != store.list().rows().len() {
            return Err(Issue::Unresolved);
        }
        (export.bytes, None)
    } else {
        let (bytes, stamp) = read_stamped_file_bounded(&path, MAX_M3U_BYTES)
            .map_err(|_| Issue::Invalid)?
            .ok_or(Issue::Changed)?;
        FileStamp::verify(&path, Some(&stamp)).map_err(|_| Issue::Changed)?;
        (bytes, Some(stamp))
    };
    active(stop)?;
    // The same restrictions must hold for the actual bytes leaving Iris.
    validate(&bytes)?;
    let mut parsed = import_m3u(&path, &bytes, |entry| match entry {
        PlaylistLocation::File(path) => names.get(path.as_path()).copied().flatten(),
        PlaylistLocation::PublicHttp(_) => None,
    })
    .map_err(|_| Issue::Invalid)?;
    if parsed.skipped != 0 || parsed.tracks.is_empty() {
        return Err(Issue::Unresolved);
    }
    if let Some(store) = source
        && !store
            .list()
            .rows()
            .iter()
            .map(|row| &row.track)
            .eq(&parsed.tracks)
    {
        return Err(Issue::Unresolved);
    }
    let mut missing = Vec::new();
    let mut files = HashMap::new();
    for (i, track) in parsed.tracks.iter_mut().enumerate() {
        active(stop)?;
        let key = track.media;
        let file = locate(key).ok_or(Issue::Unresolved)?;
        let item = index.view().get(key).ok_or(Issue::Changed)?;
        if let std::collections::hash_map::Entry::Vacant(entry) = files.entry(key) {
            let stamp = FileStamp::read(&file.path).map_err(|_| Issue::Changed)?;
            if item.available != stamp.is_some()
                || stamp.is_some_and(|stamp| stamp.object_id() != file.object)
            {
                return Err(Issue::Changed);
            }
            entry.insert((file.path.clone(), stamp));
        }
        let label = startup::file_title(&file.path);
        if !item.available {
            missing.push(format!("{}. {label}", i + 1));
        }
        if source.is_none()
            && track.title.is_none()
            && label.len() <= 256
            && label == label.trim()
            && !label.contains(['@', '='])
        {
            track.title = Some(label);
        }
    }
    let count = parsed.tracks.len();
    let plan = match (source, stamp) {
        (Some(store), None) => Plan::Save {
            target: NewFile::selected(&path).map_err(|_| Issue::Destination)?,
            version: Version::of(store),
            bytes,
        },
        (None, Some(stamp)) => Plan::Create {
            name: path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.trim().is_empty() && s.len() <= 256)
                .ok_or(Issue::Invalid)?
                .to_owned(),
            stamp,
            tracks: parsed.tracks,
        },
        _ => return Err(Issue::Invalid),
    };
    Ok(Review {
        path,
        base: index.revision(),
        count,
        missing,
        files,
        plan,
    })
}

impl Review {
    pub(super) fn heading(&self, a: Appearance) -> String {
        match &self.plan {
            Plan::Create { name, .. } => {
                format!("{} “{name}”", a.label("新建列表", "Create playlist"))
            }
            Plan::Save { .. } => a
                .label(
                    "新建文件，不覆盖已有文件",
                    "Create file without replacing an existing one",
                )
                .into(),
        }
    }

    pub(super) fn path_display(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    pub(super) fn counts(&self) -> (usize, usize) {
        (self.count, self.missing.len())
    }

    pub(super) fn missing_items(&self) -> &[String] {
        &self.missing
    }

    pub(super) fn message(&self, a: Appearance) -> String {
        let action = self.heading(a);
        let total = a.label("总项数", "Items");
        let missing = a.label("失联项", "Missing");
        let path = self.path.to_string_lossy();
        let mut summary = format!(
            "{action}\n{path}\n{total} {} · {missing} {}",
            self.count,
            self.missing.len()
        );
        for row in self.missing.iter().take(8) {
            summary.push('\n');
            summary.push_str(row);
        }
        if self.missing.len() > 8 {
            summary.push_str("\n…");
        }
        if !self.missing.is_empty() {
            summary.push_str(a.label(
                "\n失联项保留原位置，恢复文件后请重新添加目录。",
                "\nMissing items keep their places. Restore the files and add the folder again.",
            ));
        }
        summary
    }
}

// Block a closed window or a different session both before admission and
// when the profile writer actually receives the request.
async fn writer<T: Send + 'static>(
    client: &ProfileClient,
    scope: Scope,
    stop: &CancelToken,
    task: impl FnOnce(&mut Database<'_>, &CancelToken) -> Checked<T> + Send + 'static,
) -> Checked<T> {
    active(stop)?;
    if client.profile_id() != scope.profile || client.session_id() != scope.session {
        return Err(Issue::Changed);
    }
    let stop = stop.clone();
    client
        .submit(move |db| {
            active(&stop)?;
            if db.profile_id() != scope.profile || db.session_id() != scope.session {
                return Err(Issue::Changed);
            }
            task(db, &stop)
        })
        .map_err(|_| Issue::Busy)?
        .recv()
        .await
        .map_err(|_| Issue::Busy)?
}

enum Transfer {
    Read(Folder, PathBuf, Option<Version>),
    Confirm(Box<Review>),
}

enum Reply {
    Preview(Box<Review>),
    Created(PlaylistStore),
    Saved,
}

async fn run(
    client: ProfileClient,
    scope: Scope,
    work: Transfer,
    stop: CancelToken,
) -> Checked<Reply> {
    let version = match &work {
        Transfer::Read(_, _, v) => *v,
        Transfer::Confirm(review) => match &review.plan {
            Plan::Save { version, .. } => Some(*version),
            _ => None,
        },
    };
    let (index, source) = writer(&client, scope, &stop, move |db, _| {
        Ok((
            LibraryIndex::open(db).map_err(|_| Issue::Busy)?,
            version.map(|v| v.open(db)).transpose()?,
        ))
    })
    .await?;
    let review = match work {
        Transfer::Read(folder, path, _) => {
            let review = prepare(&folder, &path, &index, source.as_ref(), &stop)?;
            return Ok(Reply::Preview(Box::new(review)));
        }
        Transfer::Confirm(review) => *review,
    };
    active(&stop)?;
    let Review {
        path,
        base,
        files,
        plan,
        ..
    } = review;
    let parent = path.parent().ok_or(Issue::Folder)?;
    if index.revision() != base || startup::resolve_local(parent).as_deref() != Some(parent) {
        return Err(Issue::Changed);
    }
    match &plan {
        Plan::Create { stamp, .. } => {
            FileStamp::verify(&path, Some(stamp)).map_err(|_| Issue::Changed)?
        }
        Plan::Save { target, .. } => target.check().map_err(|_| Issue::Destination)?,
    }
    // A name or file number alone never establishes identity. Recheck the
    // digest once per distinct approved file off the writer. Missing entries
    // retain their original key and never gain a grant.
    for (media, stamp) in files.values() {
        active(&stop)?;
        FileStamp::verify(media, stamp.as_ref()).map_err(|_| Issue::Changed)?;
        if stamp.is_some()
            && index
                .resolve_local(media, &stop)
                .map_err(|_| Issue::Changed)?
                .is_none()
        {
            return Err(Issue::Changed);
        }
    }
    for (media, stamp) in files.values() {
        active(&stop)?;
        FileStamp::verify(media, stamp.as_ref()).map_err(|_| Issue::Changed)?;
    }
    drop(index);
    drop(source);
    match plan {
        Plan::Create {
            name,
            stamp,
            tracks,
        } => {
            writer(&client, scope, &stop, move |db, stop| {
                if LibraryIndex::open(db).map_err(|_| Issue::Busy)?.revision() != base {
                    return Err(Issue::Changed);
                }
                FileStamp::verify(&path, Some(&stamp)).map_err(|_| Issue::Changed)?;
                active(stop)?;
                PlaylistStore::create(db, name, tracks)
                    .map(Reply::Created)
                    .map_err(|e| match e {
                        DbError::Limit | DbError::Invalid => Issue::Invalid,
                        DbError::Conflict | DbError::Stale => Issue::Changed,
                        _ => Issue::Busy,
                    })
            })
            .await
        }
        Plan::Save {
            target,
            version,
            bytes,
        } => {
            active(&stop)?;
            let mut file = target
                .stage(bytes.len() as u64, Some(content_sha256(&bytes)))
                .map_err(|_| Issue::Destination)?;
            for part in bytes.chunks(64 * 1024) {
                active(&stop)?;
                file.append(part).map_err(|_| Issue::Destination)?;
            }
            writer(&client, scope, &stop, move |db, _| {
                version.open(db)?;
                if LibraryIndex::open(db).map_err(|_| Issue::Busy)?.revision() != base {
                    return Err(Issue::Changed);
                }
                Ok(())
            })
            .await?;
            active(&stop)?;
            file.publish(|| !stop.is_cancelled())
                .map_err(|_| Issue::Destination)?;
            Ok(Reply::Saved)
        }
    }
}

impl View {
    pub(super) fn list_focus(&self) -> &FocusHandle {
        if self.review.is_some()
            && let Some((_, cancel)) = self.buttons.first()
        {
            cancel
        } else {
            &self.focus
        }
    }

    pub(super) fn mark_unavailable(&mut self, page: &Page, desktop: &Desktop) {
        self.unavailable.clear();
        let Page::List(store) = page else { return };
        let grants = &desktop.gallery.lists.grants;
        let items = desktop.inputs.gallery_batch().items();
        let browser = desktop.inputs.gallery_source();
        let root = browser.and_then(|_| items.first()?.path());
        // A previously granted occurrence can disappear after a successful
        // rescan of this directory. Do not present that stale grant as live.
        let mut pending = HashMap::new();
        for row in store.list().rows() {
            let key = row.track.media;
            match grants.path(self.scope.session, key) {
                None => {
                    self.unavailable.insert(key);
                }
                Some(path) if path.parent() == root => {
                    pending.insert(key, path.as_path());
                }
                Some(_) => {}
            }
        }
        if let Some(browser) = browser {
            for (i, item) in items.iter().skip(1).enumerate() {
                if pending.is_empty() {
                    break;
                }
                if let Some(row) = browser.row(i)
                    && pending.get(&row.media()).copied() == item.path()
                {
                    pending.remove(&row.media());
                }
            }
        }
        self.unavailable.extend(pending.into_keys());
    }
}

impl Desktop {
    fn transfer_owns(&self, token: &CancelToken) -> bool {
        self.gallery
            .lists
            .view
            .as_ref()
            .and_then(|view| view.pending.as_ref())
            .is_some_and(|pending| pending.request.owns(token))
    }

    pub(super) fn playlist_file(
        &mut self,
        button: Button,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.gallery.lists.view.as_ref() else {
            return;
        };
        let scope = view.scope;
        if !self.gallery_enabled()
            || self.gallery_stale()
            || self.library_scanning()
            || self.playlist_scope() != Some(scope)
            || self.mode != startup::Mode::Normal
            || !window.is_window_active()
            || !window.is_visible()
            || view.pending.is_some()
        {
            return;
        }
        let Some(client) = self.profile.clone() else {
            return;
        };
        let (select, version) = match (button, &view.page) {
            (Button::Import, Page::Catalog(_)) if view.review.is_none() => (true, None),
            (Button::Export, Page::List(store)) if view.review.is_none() => {
                (true, Some(Version::of(store)))
            }
            (Button::Approve, _) if view.review.is_some() => (false, None),
            _ => return,
        };
        let a = self.appearance;
        let folder = if select {
            let Some(folder) = self.inputs.gallery_source().and_then(|browser| {
                Folder::capture(self.inputs.gallery_batch(), browser, scope).ok()
            }) else {
                return self.list_notice(Issue::Folder.labels(), window, cx);
            };
            Some(folder)
        } else {
            None
        };
        let request = Request::default();
        let token = request.token();
        let load = self.command_owner();
        let view = self.gallery.lists.view.as_mut().unwrap();
        let review = view.review.take();
        let effect = if review
            .as_ref()
            .is_some_and(|r| matches!(r.plan, Plan::Create { .. }))
        {
            Effect::Created
        } else {
            Effect::Browse
        };
        view.pending = Some(Pending {
            request,
            effect,
            load,
        });
        view.status = Some(("正在核对清单…", "Checking playlist…"));
        view.mount = Mount::default();
        view.controls(cx);
        window.focus(&view.focus, cx);
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.choosing = select;
        // Keep an in-flight playback request intact while browsing files.
        let source = self.gallery.source;
        let pick = matches!(button, Button::Import).then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(
                    a.label(
                        "选择同目录的 M3U 或 M3U8",
                        "Choose M3U or M3U8 in this folder",
                    )
                    .into(),
                ),
            })
        });
        // Reading a directory never authorizes writing into it. The native
        // save panel grants one new leaf, followed by a separate confirmation.
        let destination = matches!(button, Button::Export)
            .then(|| cx.prompt_for_new_path(Path::new(""), Some("Iris-playlist.m3u8")));
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            let work = match (pick, destination, folder, review) {
                (Some(picker), None, Some(folder), None) => match picker.await {
                    Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                        Ok(Transfer::Read(folder, paths.remove(0), None))
                    }
                    Ok(Ok(None)) => Err(Issue::Cancelled),
                    _ => Err(Issue::Invalid),
                },
                (None, Some(picker), Some(folder), None) => match picker.await {
                    Ok(Ok(Some(path))) => Ok(Transfer::Read(folder, path, version)),
                    Ok(Ok(None)) => Err(Issue::Cancelled),
                    _ => Err(Issue::Destination),
                },
                (None, None, None, Some(review)) => Ok(Transfer::Confirm(review)),
                _ => Err(Issue::Changed),
            };
            if !weak
                .update_in(cx, |desktop, window, cx| {
                    if select {
                        desktop.choosing = false;
                        cx.notify();
                    }
                    if !desktop.transfer_owns(&token) {
                        return false;
                    }
                    if desktop.gallery.source != source
                        || desktop.gallery_stale()
                        || desktop.playlist_scope() != Some(scope)
                        || !desktop.gallery_enabled()
                    {
                        desktop.finish_transfer(Err(Issue::Changed), window, cx);
                        return false;
                    }
                    true
                })
                .unwrap_or(false)
            {
                return;
            }
            let result = match work {
                Err(error) => Err(error),
                Ok(work) => {
                    let stop = token.clone();
                    cx.background_executor()
                        .spawn(async move { run(client, scope, work, stop).await })
                        .await
                }
            };
            let _ = weak.update_in(cx, |desktop, window, cx| {
                if desktop.transfer_owns(&token) {
                    desktop.finish_transfer(result, window, cx);
                }
            });
        })
        .detach();
    }

    fn finish_transfer(
        &mut self,
        reply: Checked<Reply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.gallery.lists.view.as_ref() else {
            return;
        };
        if self.playlist_scope() != Some(view.scope)
            || self.gallery.panel.is_none()
            || self.gallery_stale()
        {
            return self.close_playlists(window, cx);
        }
        let (review, status) = match reply {
            Ok(Reply::Created(store)) => {
                return self.finish_list(Ok(Page::List(store)), window, cx);
            }
            Ok(Reply::Preview(review)) => (
                Some(review),
                (
                    "仅处理同目录项目，确认前不会写入。",
                    "Same folder only. Confirm to write.",
                ),
            ),
            Ok(Reply::Saved) => (None, ("已新建 M3U8 文件。", "M3U8 file created.")),
            Err(error) => (None, error.labels()),
        };
        let focused = view.focused(window) && self.gallery_enabled();
        let load = self.command_owner();
        let view = self.gallery.lists.view.as_mut().unwrap();
        view.pending = None;
        view.reset(load, cx);
        view.status = Some(status);
        if review.is_some() {
            view.review = review;
            view.controls(cx);
        }
        if focused {
            window.focus(view.list_focus(), cx);
        }
        cx.notify();
    }
}
