//! The picker is the only source of filesystem grants. Never put paths in
//! palette history, errors, settings or exported bindings.
use super::bindings::Review;
use super::{
    Desktop,
    prompt::{Intent, Transfer},
};
use crate::ui::shortcuts::{
    FileError, export_for_json, export_json, preview_for_json, preview_json,
};
use gpui::{Context, PathPromptOptions, Window};
use iris_app::shortcuts::{Content, Error, Keymap, Preview};
use iris_base::{
    fs_util::{new_file::NewFile, read_regular_file_bounded},
    rt::CancelToken,
};
use std::{
    io::{self, ErrorKind},
    path::Path,
};

const LIMIT: usize = 256 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Issue {
    Cancelled,
    Selection,
    NonLocal,
    TooLarge,
    Scope,
    Invalid,
    Exists,
    Write,
    Read,
}

impl Issue {
    fn label(self, a: crate::ui::kit::Appearance) -> &'static str {
        match self {
            Self::Cancelled => a.label("已取消。", "Cancelled."),
            Self::Selection => a.label(
                "无法选择文件或文件夹。",
                "Could not select a file or folder.",
            ),
            Self::NonLocal => a.label("请选择本地文件或文件夹。", "Choose a local file or folder."),
            Self::TooLarge => a.label("快捷键文件过大。", "The shortcut file is too large."),
            Self::Scope => a.label(
                "方案或内容类别不匹配。请使用同一方案，在对应类别下导入或导出。",
                "Use the same scheme and select the matching content type for import or export.",
            ),
            Self::Invalid => a.label(
                "快捷键文件或绑定无效，当前设置未更改。",
                "Invalid file or shortcut. Your current settings are unchanged.",
            ),
            Self::Exists => a.label(
                "文件已存在或目标已更换，请选择其他文件夹。",
                "The file exists or the destination changed. Choose another folder.",
            ),
            Self::Write => a.label(
                "无法在所选文件夹新建快捷键文件。",
                "Could not create a shortcut file in that folder.",
            ),
            Self::Read => a.label(
                "无法读取快捷键文件。请选择不超过 256 KiB 的普通 JSON 文件。",
                "Could not read the shortcut file. Choose a regular JSON file up to 256 KiB.",
            ),
        }
    }
}

impl From<FileError> for Issue {
    fn from(error: FileError) -> Self {
        match error {
            FileError::TooLarge => Self::TooLarge,
            FileError::Binding(Error::Scoped) => Self::Scope,
            _ => Self::Invalid,
        }
    }
}

fn name(scope: Option<Content>) -> &'static str {
    match scope {
        None => "iris-keymap.json",
        Some(Content::Video) => "iris-keymap-video.json",
        Some(Content::Audio) => "iris-keymap-audio.json",
        Some(Content::Image) => "iris-keymap-image.json",
        Some(Content::Idle) => "iris-keymap-idle.json",
        Some(Content::Document) => "iris-keymap-document.json",
    }
}

pub(super) fn import_message(scope: Option<Content>, a: crate::ui::kit::Appearance) -> String {
    match scope {
        Some(content) if a.english() => format!(
            "This import replaces shortcuts and gestures for {} only.",
            super::catalog::content_label(content, a)
        ),
        Some(content) => format!("导入将替换{}快捷键和手势。", super::catalog::content_label(content, a)),
        None => a
            .label(
                "完整导入将替换本窗口全部快捷键和手势，包括单独调整的内容类别。",
                "This replaces every shortcut and gesture in this window, including changes for individual content types.",
            )
            .to_owned(),
    }
}

pub(super) fn transfer_checked(
    path: &Path,
    map: &Keymap,
    scope: Option<Content>,
    export: bool,
    token: &CancelToken,
    a: crate::ui::kit::Appearance,
) -> Result<Option<Preview>, &'static str> {
    transfer(path, map, scope, export, token).map_err(|issue| issue.label(a))
}

fn save(path: &Path, bytes: &[u8], token: &CancelToken) -> io::Result<()> {
    let mut file = NewFile::selected(path)?.stage(bytes.len() as u64, None)?;
    file.append(bytes)?;
    file.publish(|| !token.is_cancelled())?;
    Ok(())
}

fn transfer(
    path: &Path,
    map: &Keymap,
    scope: Option<Content>,
    export: bool,
    token: &CancelToken,
) -> Result<Option<Preview>, Issue> {
    if token.is_cancelled() {
        return Err(Issue::Cancelled);
    }
    if !path.is_absolute() || !crate::startup::is_local_path(path) {
        return Err(Issue::NonLocal);
    }
    if export {
        let bytes = match scope {
            Some(scope) => export_for_json(map, scope),
            None => export_json(map),
        }?;
        save(&path.join(name(scope)), &bytes, token).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists {
                Issue::Exists
            } else {
                Issue::Write
            }
        })?;
        Ok(None)
    } else {
        let bytes = read_regular_file_bounded(path, LIMIT)
            .ok()
            .flatten()
            .ok_or(Issue::Read)?;
        match scope {
            Some(scope) => preview_for_json(map, scope, &bytes),
            None => preview_json(map, &bytes),
        }
        .map(Some)
        .map_err(Issue::from)
    }
}

impl Desktop {
    pub(super) fn still_picking(
        &mut self,
        token: &CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.palette.as_ref().is_some_and(|panel| {
            matches!(panel.prompt.as_ref().map(|prompt|&prompt.intent),
                Some(Intent::Transfer(t)) if t.0.same_token(token) && !token.is_cancelled())
        }) && self.verify_palette(window, cx)
    }

    pub(super) fn pick_keymap(
        &mut self,
        scope: Option<Content>,
        export: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let token = CancelToken::new();
        let a = self.appearance;
        let keep_file = export && self.mode == crate::startup::Mode::Private;
        let (title, mut body) = if export {
            (
                a.label("导出快捷键", "Export shortcuts"),
                if a.english() {
                    format!(
                        "Choose a folder for {}. Existing files are never replaced.",
                        name(scope)
                    )
                } else {
                    format!("选择文件夹后将新建 {}，已有文件不会被覆盖。", name(scope))
                },
            )
        } else {
            (
                a.label("导入快捷键", "Import shortcuts"),
                a.label(
                    "选择 JSON 文件后先预览，确认后才会生效。",
                    "Choose a JSON file. Review it before applying any changes.",
                )
                .to_owned(),
            )
        };
        if keep_file {
            body.push_str(a.label(
                "关闭隐私窗口后，导出的文件仍会保留。",
                " The exported file remains after this private window closes.",
            ));
        }
        self.present_prompt(
            title,
            body,
            Intent::Transfer(Transfer(token.clone())),
            window,
            cx,
        );
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !export,
            directories: export,
            multiple: false,
            prompt: Some(if keep_file {
                a.label("导出并保留文件", "Export and keep file").into()
            } else if export {
                format!("{} {}", a.label("导出", "Export"), name(scope)).into()
            } else {
                a.label("预览导入", "Preview import").into()
            }),
        });
        let map = self.keymap.clone();
        cx.spawn_in(window, async move |view, cx| {
            let outcome = match picked.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if !view
                        .update_in(cx, |view, window, cx| {
                            view.still_picking(&token, window, cx)
                        })
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let guard = token.clone();
                    cx.background_executor()
                        .spawn(async move { transfer(&paths[0], &map, scope, export, &guard) })
                        .await
                }
                Ok(Ok(None)) => Err(Issue::Cancelled),
                _ => Err(Issue::Selection),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.still_picking(&token, window, cx) {
                    return;
                }
                let a = view.appearance;
                match outcome {
                    Ok(Some(preview)) => {
                        let note = Some(import_message(scope, a));
                        let review = Review::new(&view.keymap, &preview, note, a);
                        view.present_prompt(
                            a.label("预览导入", "Preview import"),
                            review.text(a),
                            Intent::Review(preview, review),
                            window,
                            cx,
                        );
                    }
                    Ok(None) => {
                        let message = a.label("已导出快捷键文件。", "Shortcuts exported.");
                        view.end_prompt(false, Some(message), window, cx);
                    }
                    Err(issue) => view.end_prompt(false, Some(issue.label(a)), window, cx),
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_output_never_replaces_and_cancelled_transfers_never_publish() {
        let dir = tempfile::tempdir().unwrap();
        let map = Keymap::default();
        let token = CancelToken::new();
        let path = dir.path().join(name(None));
        assert!(
            transfer(dir.path(), &map, None, true, &token)
                .unwrap()
                .is_none()
        );
        let bytes = std::fs::read(&path).unwrap();
        assert!(transfer(dir.path(), &map, None, true, &token).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let preview = transfer(&path, &map, None, false, &token).unwrap().unwrap();
        assert_eq!(preview.candidate().export(), map.export());
        let guard = Transfer(token.clone());
        drop(guard);
        assert!(transfer(dir.path(), &map, Some(Content::Audio), true, &token).is_err());
        assert!(!dir.path().join(name(Some(Content::Audio))).exists());
    }

    #[test]
    fn preview_names_the_content_or_warns_about_all_overrides() {
        let a = crate::ui::kit::Appearance::default();
        assert!(import_message(Some(Content::Audio), a).contains("音频"));
        assert!(import_message(None, a).contains("单独调整"));
        let a = a.with_english(true);
        assert!(import_message(Some(Content::Video), a).contains("Video only"));
        assert!(import_message(None, a).contains("individual content types"));
        assert_eq!(Issue::from(FileError::Binding(Error::Scoped)), Issue::Scope);
        assert_eq!(Issue::from(FileError::TooLarge), Issue::TooLarge);
    }

    #[test]
    fn nonlocal_picker_results_are_rejected_before_opening_anything() {
        let map = Keymap::default();
        for export in [true, false] {
            assert!(matches!(
                transfer(
                    Path::new("//host/share/keymap.json"),
                    &map,
                    None,
                    export,
                    &CancelToken::new()
                ),
                Err(Issue::NonLocal)
            ));
        }
    }

    #[test]
    fn oversized_import_cannot_change_active_bindings_or_echo_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private-test-shortcuts.json");
        std::fs::write(&path, vec![0; LIMIT + 1]).unwrap();
        let map = Keymap::default();
        let result = transfer(&path, &map, None, false, &CancelToken::new());
        let Err(issue) = result else {
            panic!("oversized import accepted");
        };
        assert_eq!(issue, Issue::Read);
        for english in [false, true] {
            let a = crate::ui::kit::Appearance::default().with_english(english);
            assert!(!issue.label(a).contains("private-test-shortcuts"));
            assert!(issue.label(a).contains("256 KiB"));
        }
        assert_eq!(map.export(), Keymap::default().export());
    }
}
