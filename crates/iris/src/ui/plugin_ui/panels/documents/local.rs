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
    saved: Option<String>,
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
            saved,
            _editor: editor,
            reader: Default::default(),
        })
    }
    fn append(path: PathBuf, text: &str) -> io::Result<()> {
        let _exclusive =
            fs_util::lock_file_with_timeout(&path.with_extension("editing"), Duration::ZERO)?;
        let mut file = Self::read(path, None, None)?;
        let mut next = file.saved.clone().unwrap_or_default();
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
    fn save(&mut self, text: &str) -> io::Result<()> {
        if text.len() > iris_api::TEXT_DOCUMENT_BYTES {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let _lock = fs_util::lock_file_with_timeout(
            &self.path.with_extension("lock"),
            Duration::from_millis(50),
        )?;
        let verify = || {
            if fs_util::read_regular_utf8_bounded(&self.path, iris_api::TEXT_DOCUMENT_BYTES)?
                != self.saved
            {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            Ok(())
        };
        if self.saved.as_deref() == Some(text) {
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
        self.saved = Some(text.to_owned());
        Ok(())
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
                return self.show_error_toast("请先打开媒体并关闭隐私模式", cx);
            };
            (
                format!("笔记 · {}", uri.display_name()),
                Some(digest(uri.to_uri_string().as_bytes())),
            )
        } else {
            (self.ui_locale().pick("笔记", "Notes").to_string(), None)
        };
        self.open_note_file(title, key, cx);
    }
    pub(super) fn open_note_file(
        &mut self,
        title: String,
        key: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = notes_root() else {
            return self.show_error_toast("无法找到笔记目录", cx);
        };
        let name = if key.is_some() { "media" } else { "notes" };
        if let Some((&id, _)) = self
            .panels
            .docs
            .iter()
            .find(|(_, d)| d.info.local.as_ref().is_some_and(|n| n.media == key))
        {
            self.select_note_tab(id, reading::Tab::Body, cx);
            return self.activate_mounted_panel(id, cx);
        }
        let document_id = key.clone().unwrap_or_else(|| GENERAL.into());
        let Ok(file) = NoteFile::open(root.join(format!("{document_id}.md")), key) else {
            return self.show_error_toast("无法读取笔记，已保留原文件", cx);
        };
        let id = Id(NEXT_NOTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let mut input = TextInputState::document(
            file.saved.clone().unwrap_or_default(),
            false,
            iris_api::TEXT_DOCUMENT_BYTES,
        );
        input.area.as_mut().unwrap().revision = 1;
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
        doc.delivery.accepted = 1;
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
                    title: title.clone(),
                    default_edge: Right,
                    speech: Some(SpeechService {
                        endpoint: "http://127.0.0.1:8178/v1/audio/transcriptions".into(),
                        model: "pocketsphinx-en-us".into(),
                    }),
                },
                widgets: [Widget::Document {
                    id: field,
                    label: title,
                    placeholder: Some("写下笔记，或输入 / 选择格式".into()),
                    height: iris_api::TextAreaHeight::Fill,
                    content,
                    markdown,
                    visible_when: None,
                }]
                .into(),
            },
        );
        self.update_limits();
        self.activate_mounted_panel(id, cx);
        self.notify_ui(cx);
    }

    pub(super) fn save_note(&mut self, id: Id, revision: u64, cx: &mut Context<Self>) {
        let Some(doc) = self.panels.docs.get_mut(&id) else {
            return;
        };
        let Some(file) = doc.info.local.as_mut() else {
            return;
        };
        let text = self.text_inputs.form_fields[&doc.key].text();
        match file.save(text) {
            Ok(()) => {
                doc.delivery.accepted = revision;
                doc.delivery.error = None;
                self.finish_document_save(id, cx);
            }
            Err(e) => {
                doc.delivery.error = Some("保存失败");
                self.show_error_toast(
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        "笔记已在别处修改，请复制草稿后重新打开"
                    } else {
                        "无法保存笔记，请复制草稿并检查文件"
                    },
                    cx,
                );
            }
        }
        self.notify_ui(cx);
    }

    pub(super) fn close_note(&mut self, id: Id, cx: &mut Context<Self>) {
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
    fn native_note_delivery_is_literal_and_never_overwrites_a_draft_or_invalid_file() {
        let root = std::env::temp_dir().join(format!("iris-append-note-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("notes.md");
        let append = |s| NoteFile::append(path.clone(), s);
        append("first").unwrap();
        let mut editor = NoteFile::open(path.clone(), None).unwrap();
        assert_eq!(editor.saved.as_deref(), Some("    first\n"));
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
        assert_eq!(open().unwrap().saved.as_deref(), Some("中文\n# Heading"));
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
        assert_eq!(first.saved.as_deref(), Some("中文\n# Heading"));
        assert_eq!(draft.text(), "修改后的草稿");
        // Once the conflict is resolved the same editor can retry, without
        // rebuilding the draft or changing its saved baseline on failure.
        std::fs::write(&path, "中文\n# Heading").unwrap();
        first.save(draft.text()).unwrap();
        assert_eq!(open().unwrap().saved.as_deref(), Some("修改后的草稿"));
        std::fs::write(&path, [0xff]).unwrap();
        assert!(open().is_err());
        assert!(first.save("overwritten").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [0xff]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
