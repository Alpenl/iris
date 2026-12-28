//! Player-owned Markdown notes. No plugin installation, binding or store is involved.
use super::*;
use crate::ui::kit::text_buffer::markdown::digest;
use iris_api::v2::DeliveryOutcome;
use iris_api::{DockPanelSpec, MarkdownOptions, SpeechService};
use std::io;

fn notes_root() -> Option<PathBuf> {
    fs_util::data_dir().map(|dir| dir.join("notes"))
}

const GENERAL: &str = "notes";

// The plugin host only allocates handles up to i64::MAX.
static NEXT_NOTE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 63);

pub(in crate::ui::plugin_ui) struct DocumentInfo {
    pub id: Id,
    pub field: String,
    pub surface: TextSurface,
    pub content: Content,
    pub markdown: Option<MarkdownOptions>,
    pub owner: String,
    pub(super) local: Option<NoteFile>,
}
impl From<iris_plugin_host::TextSession> for DocumentInfo {
    fn from(s: iris_plugin_host::TextSession) -> Self {
        Self {
            owner: s.plugin().into(),
            id: s.id,
            field: s.field,
            surface: s.surface,
            content: s.content,
            markdown: s.markdown,
            local: None,
        }
    }
}

pub(super) struct NoteFile {
    path: PathBuf,
    pub(super) media: Option<String>,
    pub(super) reader: reading::Reader,
    saved: Result<Option<String>, io::ErrorKind>,
    // Editors in other windows may hold unsaved text. Keep this separate
    // from the short exclusive lock used by every save.
    _editor: Option<std::fs::File>,
}
impl NoteFile {
    fn open(path: PathBuf, media: Option<String>) -> io::Result<Self> {
        let editor = if media.is_none() {
            Some(fs_util::lock_file_shared_with_timeout(
                &path.with_extension("editing"),
                Duration::ZERO,
            )?)
        } else {
            None
        };
        Self::read(path, media, editor)
    }
    fn read(
        path: PathBuf,
        media: Option<String>,
        editor: Option<std::fs::File>,
    ) -> io::Result<Self> {
        let saved = fs_util::read_regular_utf8_bounded(&path, iris_api::TEXT_DOCUMENT_BYTES)?;
        Ok(Self {
            path,
            media,
            saved: Ok(saved),
            _editor: editor,
            reader: Default::default(),
        })
    }
    fn append(path: PathBuf, text: &str) -> io::Result<()> {
        let _exclusive =
            fs_util::lock_file_with_timeout(&path.with_extension("editing"), Duration::ZERO)?;
        let mut file = Self::read(path, None, None)?;
        let mut next = file.baseline()?.unwrap_or_default().to_owned();
        if !next.is_empty() {
            next.push_str("\n\n");
        }
        // Keep untrusted Markdown (including links) literal, even after a bare CR.
        for line in text.replace("\r\n", "\n").replace('\r', "\n").lines() {
            next.push_str("    ");
            next.push_str(line);
            next.push('\n');
        }
        file.save(&next)
    }

    pub(super) fn matches(&self, shell: &WindowShell) -> bool {
        self.media.as_ref().is_none_or(|key| {
            shell
                .playback_view()
                .current_media_uri()
                .is_some_and(|uri| digest(uri.to_uri_string().as_bytes()) == *key)
        })
    }
    fn baseline(&self) -> io::Result<Option<&str>> {
        self.saved
            .as_ref()
            .map(|v| v.as_deref())
            .map_err(|&kind| kind.into())
    }
    fn save(&mut self, text: &str) -> io::Result<()> {
        let baseline = self.baseline()?;
        if text.len() > iris_api::TEXT_DOCUMENT_BYTES {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let _lock = fs_util::lock_file_with_timeout(
            &self.path.with_extension("lock"),
            Duration::from_millis(50),
        )?;
        let verify = || {
            if fs_util::read_regular_utf8_bounded(&self.path, iris_api::TEXT_DOCUMENT_BYTES)?
                .as_deref()
                != baseline
            {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            Ok(())
        };
        if baseline == Some(text) {
            verify()?;
            // A save still needs to make a shared or world-readable note private.
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let meta = std::fs::symlink_metadata(&self.path)?;
                if meta.mode() & 0o7777 == 0o600 && meta.nlink() == 1 {
                    return Ok(());
                }
            }
            #[cfg(not(unix))]
            return Ok(());
        }
        // Other editors need not take our lock. Verify after syncing the staged file.
        fs_util::atomic_write_private_checked(&self.path, text, verify)?;
        self.saved = Ok(Some(text.to_owned()));
        Ok(())
    }
}

impl Delivery {
    // Manual save, the debounce timer and closing all write the same snapshot.
    // An unresolved conflict can only be cleared by explicitly reopening.
    fn write_note(
        &mut self,
        file: &mut NoteFile,
        input: &TextInputState,
        revision: u64,
        private: bool,
    ) -> bool {
        if ready_revision(input) != Some(revision) || self.error == Some(DeliveryError::Conflict) {
            return false;
        }
        self.timer = None;
        self.first = None;
        // General notes carry no implicit association to the playing file.
        self.error = if private && file.media.is_some() {
            Some(DeliveryError::Privacy)
        } else {
            file.save(input.text()).err().map(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => DeliveryError::Conflict,
                _ => DeliveryError::Save,
            })
        };
        if self.error.is_none() {
            self.accepted = revision;
        }
        true
    }
}

impl WindowShell {
    pub(in crate::ui) fn append_general_note(text: &str) -> DeliveryOutcome {
        let Some(root) = notes_root() else {
            return DeliveryOutcome::Failed;
        };
        match NoteFile::append(root.join(format!("{GENERAL}.md")), text) {
            Ok(()) => DeliveryOutcome::Completed,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => DeliveryOutcome::Rejected,
            Err(_) => DeliveryOutcome::Failed,
        }
    }

    pub(in crate::ui) fn open_notes(&mut self, media: bool, cx: &mut Context<Self>) {
        let (title, key) = if media {
            let Some(uri) = self.playback_view().current_media_uri().filter(|_| {
                !self.settings().privacy_mode
                    && !self.media_load_pending()
                    && self.playback_view().is_loaded()
            }) else {
                let loc = self.ui_locale();
                return self.show_error_toast(
                    if self.settings().privacy_mode {
                        loc.pick(
                            "隐私模式下可写通用笔记",
                            "Use general notes in private mode",
                        )
                    } else {
                        loc.pick("先打开视频或音频", "Open a video or audio file first")
                    },
                    cx,
                );
            };
            (
                uri.display_name(),
                Some(digest(uri.to_uri_string().as_bytes())),
            )
        } else {
            (
                self.ui_locale()
                    .pick("通用笔记", "General notes")
                    .to_string(),
                None,
            )
        };
        self.open_note_file(title, key, cx);
    }
    pub(super) fn refresh_note_titles(&mut self) {
        if !self.panels.docs.values().any(|d| d.info.local.is_some()) {
            return;
        }
        let loc = self.ui_locale();
        let media = self
            .playback_view()
            .current_media_uri()
            .filter(|_| {
                self.playback_view().is_loaded()
                    && !self.media_load_pending()
                    && !self.settings().privacy_mode
            })
            .map(|uri| digest(uri.to_uri_string().as_bytes()));
        for (&id, doc) in &self.panels.docs {
            let Some(file) = &doc.info.local else {
                continue;
            };
            let Some(mount) = self.panels.mounts.get_mut(&id) else {
                continue;
            };
            let title = match &file.media {
                None => loc.pick("通用笔记", "General notes"),
                Some(key) if Some(key) == media.as_ref() => loc.pick("本片笔记", "Media notes"),
                _ => doc.info.owner.as_str(),
            };
            if mount.spec.title != title {
                title.clone_into(&mut mount.spec.title);
            }
        }
    }

    pub(super) fn open_note_file(
        &mut self,
        title: String,
        key: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let Some(root) = notes_root() else {
            return self
                .show_error_toast(loc.pick("找不到笔记目录", "Notes folder unavailable"), cx);
        };
        let name = if key.is_some() { "media" } else { "notes" };
        if let Some(old) = self
            .panels
            .deck
            .entries
            .iter()
            .find_map(|&(panel, layout)| {
                let Mounted(old) = panel else { return None };
                let file = self.panels.docs.get(&old)?.info.local.as_ref()?;
                (layout.mode != Placement::Detached && file.media != key).then_some(old)
            })
        {
            if !self.finish_caption_for(old, true, None, cx) {
                return;
            }
            let doc = &self.panels.docs[&old];
            let field = &self.text_inputs.form_fields[&doc.key];
            if field.marked_range.is_some() {
                self.show_error_toast(
                    loc.pick("请先结束输入法组字", "Finish composing before switching"),
                    cx,
                );
                return;
            }
            if doc.body_dirty(self)
                && let Some(revision) = ready_revision(field)
            {
                self.save_note(old, revision, false, cx);
            }
        }
        if let Some((&id, _)) = self
            .panels
            .docs
            .iter()
            .find(|(_, d)| d.info.local.as_ref().is_some_and(|n| n.media == key))
        {
            self.select_note_tab(id, reading::Tab::Body, cx);
            return self.activate_note(id, cx);
        }
        let document_id = key.clone().unwrap_or_else(|| GENERAL.into());
        let path = root.join(format!("{document_id}.md"));
        // Revision zero never mounts an editable field. Retry must acquire
        // the general-note lock and read the file successfully before editing.
        let opened = NoteFile::open(path.clone(), key.clone());
        let revision = u64::from(opened.is_ok());
        let file = opened.unwrap_or_else(|err| NoteFile {
            path,
            media: key,
            reader: Default::default(),
            saved: Err(err.kind()),
            _editor: None,
        });
        let heading = if file.media.is_some() && file.matches(self) {
            loc.pick("本片笔记", "Media notes").to_owned()
        } else {
            title.clone()
        };
        let id = Id(NEXT_NOTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let mut input = TextInputState::document(
            file.baseline()
                .ok()
                .flatten()
                .unwrap_or_default()
                .to_owned(),
            false,
            iris_api::TEXT_DOCUMENT_BYTES,
        );
        input.area.as_mut().unwrap().revision = revision;
        let content = Content::Editor {
            document_id,
            media: None,
            delivery: TextDelivery::Submit,
        };
        let markdown = Some(MarkdownOptions {
            time_links: true,
            video_frame: true,
            subtitle_cue: true,
            transcription: true,
        });
        let field = "body".to_owned();
        let mut doc = Document::new(DocumentInfo {
            id,
            field: field.clone(),
            surface: TextSurface::DockPanel { mount_id: id },
            content: content.clone(),
            markdown,
            owner: title.clone(),
            local: Some(file),
        });
        doc.delivery.accepted = revision;
        self.text_inputs.form_fields.insert(doc.key.clone(), input);
        self.panels.docs.insert(id, doc);
        self.panels.mounts.insert(
            id,
            PanelMount {
                mount_id: id,
                plugin: None,
                revision: WireU64(1),
                layout_file: Some(root.join(format!("{name}.tsv"))),
                spec: DockPanelSpec {
                    id: name.into(),
                    title: heading,
                    default_edge: Right,
                    speech: Some(SpeechService {
                        endpoint: "http://127.0.0.1:8178/v1/audio/transcriptions".into(),
                        model: "pocketsphinx-en-us".into(),
                    }),
                },
                widgets: [Widget::Document {
                    id: field,
                    label: title,
                    placeholder: None,
                    height: iris_api::TextAreaHeight::Fill,
                    content,
                    markdown,
                    visible_when: None,
                }]
                .into(),
            },
        );
        self.update_limits();
        self.activate_note(id, cx);
        self.notify_ui(cx);
    }

    // The deck has one local notebook tab. Drafts, undo history and pending
    // writes keep their individual document identities when switching notes.
    pub(super) fn activate_note(&mut self, id: Id, cx: &mut Context<Self>) {
        if self
            .panels
            .deck
            .get(Mounted(id))
            .is_some_and(|p| p.mode == Placement::Detached)
        {
            self.activate_panel(Mounted(id), cx);
            return;
        }
        let previous = self.panels.deck.entries.iter().find_map(|&(key, layout)| {
            let Mounted(old) = key else { return None };
            (old != id
                && layout.mode != Placement::Detached
                && self.panels.docs.get(&old)?.info.local.is_some())
            .then_some((old, layout))
        });
        if let Some((old, layout)) = previous {
            self.panels.docs.get_mut(&old).unwrap().menu = None;
            self.panels.deck.entries.retain(|(k, _)| *k != Mounted(old));
            self.panels.deck.put(Mounted(id), layout);
            self.panels.page.switch_note(old, id);
        }
        self.panels.docs.get_mut(&id).unwrap().menu = None;
        self.activate_mounted_panel(id, cx);
        if self.panels.page.shows(Mounted(id)) == Some(true) {
            self.load_history(id, cx);
        }
    }

    pub(super) fn reload_note(&mut self, id: Id, expected: u64, cx: &mut Context<Self>) {
        let Some(d) = self.panels.docs.get(&id) else {
            return;
        };
        if d.revision(self) != expected
            || (expected != 0 && d.delivery.error != Some(DeliveryError::Conflict))
            || self.text_inputs.form_fields[&d.key].marked_range.is_some()
            || d.caption_target.is_some()
            || self.has_document_confirmation()
        {
            return;
        }
        if expected != 0
            && !self.confirm_destructive(format!("reopen-note:{}:{expected}", id.0), cx)
        {
            return;
        }
        let doc = self.panels.docs.get_mut(&id).unwrap();
        let Some(file) = doc.info.local.as_mut() else {
            return;
        };
        let Ok(mut latest) = NoteFile::open(file.path.clone(), file.media.clone()) else {
            self.show_error_toast(
                self.ui_locale().pick(
                    "读不出这篇笔记，原文件没有动",
                    "Couldn’t read the note. The file is unchanged.",
                ),
                cx,
            );
            return;
        };
        let input = self.text_inputs.form_fields.get_mut(&doc.key).unwrap();
        if !input.reload_markdown(
            latest
                .baseline()
                .expect("successful read")
                .unwrap_or_default(),
        ) {
            self.show_error_toast(
                self.ui_locale().pick(
                    "没有重新打开，草稿还在",
                    "Couldn’t reopen. Your draft is here.",
                ),
                cx,
            );
            return;
        }
        latest.reader = std::mem::take(&mut file.reader);
        *file = latest;
        doc.delivery = Delivery {
            accepted: input.area.as_ref().unwrap().revision,
            ..Default::default()
        };
        doc.preview = Default::default();
        doc.menu = None;
        self.update_limits();
        self.notify_ui(cx);
    }

    pub(super) fn save_note(&mut self, id: Id, revision: u64, retry: bool, cx: &mut Context<Self>) {
        let private = self.settings().privacy_mode;
        let Some(doc) = self.panels.docs.get_mut(&id) else {
            return;
        };
        let Some(file) = doc.info.local.as_mut() else {
            return;
        };
        let Some(input) = self.text_inputs.form_fields.get(&doc.key) else {
            return;
        };
        let state = &mut doc.delivery;
        if !state.write_note(file, input, revision, private) {
            return;
        }
        if retry && state.error == Some(DeliveryError::Save) {
            // Retry transient failures once. Never advance the baseline on
            // error or let a delayed callback save a different revision.
            state.timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = this.update(cx, |s, cx| {
                    if !s.has_document_confirmation()
                        && s.panels
                            .docs
                            .get(&id)
                            .is_some_and(|doc| doc.delivery.error == Some(DeliveryError::Save))
                    {
                        s.save_note(id, revision, false, cx);
                    }
                });
            }));
        }
        self.notify_ui(cx);
    }

    // Switched-away notes share the docked notebook's lifetime. A
    // detached window owns only its own editor, even when the deck is empty.
    pub(super) fn owns_note(&self, panel: Id, doc: &Document) -> bool {
        doc.mount() == Some(panel)
            || (doc.info.local.is_some()
                && self.panels.deck.get(Mounted(doc.info.id)).is_none()
                && self
                    .panels
                    .docs
                    .get(&panel)
                    .is_some_and(|d| d.info.local.is_some())
                && self
                    .panels
                    .deck
                    .get(Mounted(panel))
                    .is_some_and(|p| p.mode != Placement::Detached))
    }

    pub(super) fn close_note(&mut self, id: Id, cx: &mut Context<Self>) {
        let hidden: Vec<_> = self
            .panels
            .docs
            .iter()
            .filter_map(|(&other, doc)| {
                (other != id && self.owns_note(id, doc) && !doc.dirty(self)).then_some(other)
            })
            .collect();
        for other in hidden {
            self.remove_document(other);
            self.panels.mounts.remove(&other);
        }
        self.remove_document(id);
        self.panels.mounts.remove(&id);
        self.panels.prune_unmounted();
        self.reconcile_page(cx);
        self.schedule_sync_window_fit(cx);
        self.notify_ui(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn autosave_and_close_only_accept_the_current_committed_revision() {
        let root = std::env::temp_dir().join(format!("iris-note-delivery-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("media.md");
        let mut file = NoteFile::open(path.clone(), Some("media".into())).unwrap();
        let mut field = TextInputState::document("初稿".into(), false, 128);
        field.area.as_mut().unwrap().revision = 1;
        let mut state = Delivery::default();
        assert!(!state.write_note(&mut file, &field, 2, false));
        assert!(state.write_note(&mut file, &field, 1, true));
        assert_eq!(state.error, Some(DeliveryError::Privacy));
        assert_eq!(state.accepted, 0);
        assert!(!path.exists());
        assert!(state.write_note(&mut file, &field, 1, false));
        assert_eq!(state.accepted, 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "初稿");
        field.replace_and_mark_utf16(None, "ni", None);
        assert!(!state.write_note(&mut file, &field, 1, false));
        field.replace_utf16(None, "你");
        let revision = ready_revision(&field).unwrap();
        assert!(revision > 1);
        assert!(!state.write_note(&mut file, &field, 1, false));
        std::fs::write(&path, [0xff]).unwrap();
        assert!(state.write_note(&mut file, &field, revision, false));
        assert_eq!(state.error, Some(DeliveryError::Save));
        assert_eq!(std::fs::read(&path).unwrap(), [0xff]);
        std::fs::write(&path, "外部修改").unwrap();
        assert!(state.write_note(&mut file, &field, revision, false));
        assert_eq!(state.error, Some(DeliveryError::Conflict));
        assert_eq!(state.accepted, 1);
        assert_eq!(field.text(), "初稿你");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "外部修改");
        std::fs::write(&path, "初稿").unwrap();
        assert!(!state.write_note(&mut file, &field, revision, false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "初稿");
        file.saved = Err(io::ErrorKind::InvalidData);
        std::fs::remove_file(&path).unwrap();
        assert!(file.save("unsafe").is_err());
        assert!(!path.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn private_mode_allows_general_notes_without_a_media_association() {
        let root =
            std::env::temp_dir().join(format!("iris-general-delivery-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("notes.md");
        let mut file = NoteFile::open(path.clone(), None).unwrap();
        let mut field = TextInputState::document("通用".into(), false, 128);
        field.area.as_mut().unwrap().revision = 1;
        let mut state = Delivery::default();
        assert!(state.write_note(&mut file, &field, 1, true));
        assert_eq!(state.accepted, 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "通用");
        drop(file);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_note_delivery_is_literal_and_never_overwrites_a_draft_or_invalid_file() {
        let root = std::env::temp_dir().join(format!("iris-append-note-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("notes.md");
        let append = |s| NoteFile::append(path.clone(), s);
        append("first").unwrap();
        let mut editor = NoteFile::open(path.clone(), None).unwrap();
        assert_eq!(editor.baseline().unwrap(), Some("    first\n"));
        editor.save("# 原文").unwrap();
        assert_eq!(
            append("busy").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(editor);
        append("一\r\n二\r[link](iris:example)").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# 原文\n\n    一\n    二\n    [link](iris:example)\n"
        );
        let full = "x".repeat(iris_api::TEXT_DOCUMENT_BYTES);
        std::fs::write(&path, &full).unwrap();
        assert!(append("extra").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), full);
        std::fs::write(&path, [0xff]).unwrap();
        assert!(append("bad").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [0xff]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_notes_protect_concurrent_edits_and_unreadable_files() {
        let root = std::env::temp_dir().join(format!("iris-native-note-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("notes.md");
        let open = || NoteFile::open(path.clone(), None);
        let mut first = open().unwrap();
        let mut second = open().unwrap();
        first.save("中文\n# Heading").unwrap();
        let mark = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(mark)
            .unwrap();
        first.save("中文\n# Heading").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mark);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            first.save("中文\n# Heading").unwrap();
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(second.save("overwritten").is_err());
        assert_eq!(open().unwrap().baseline().unwrap(), Some("中文\n# Heading"));
        let draft = TextInputState::document("修改后的草稿".into(), false, 128);
        std::fs::write(&path, "外部修改").unwrap();
        assert_eq!(
            first.save("中文\n# Heading").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            first.save(draft.text()).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "外部修改");
        assert_eq!(first.baseline().unwrap(), Some("中文\n# Heading"));
        assert_eq!(draft.text(), "修改后的草稿");
        // Once the conflict is resolved the same editor can retry, without
        // rebuilding the draft or changing its saved baseline on failure.
        std::fs::write(&path, "中文\n# Heading").unwrap();
        first.save(draft.text()).unwrap();
        assert_eq!(open().unwrap().baseline().unwrap(), Some("修改后的草稿"));
        std::fs::write(&path, [0xff]).unwrap();
        assert!(open().is_err());
        assert!(first.save("overwritten").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [0xff]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
