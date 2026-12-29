//! The picker is the only source of filesystem grants. Never put paths in
//! palette history, errors, settings or exported bindings.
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
const CANCELLED: &str = "已取消。";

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

fn problem(error: FileError) -> &'static str {
    match error {
        FileError::TooLarge => "快捷键文件过大。",
        FileError::Binding(Error::Scoped) => {
            "方案或内容类别不匹配。请使用同一方案，在对应类别下导入或导出。"
        }
        _ => "快捷键文件或绑定无效，当前设置未更改。",
    }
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
) -> Result<Option<Preview>, &'static str> {
    if token.is_cancelled() {
        return Err(CANCELLED);
    }
    if !path.is_absolute() {
        return Err("请选择本地文件或文件夹。");
    }
    if export {
        let bytes = match scope {
            Some(scope) => export_for_json(map, scope),
            None => export_json(map),
        }
        .map_err(problem)?;
        save(&path.join(name(scope)), &bytes, token).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists {
                "文件已存在或目标已更换，请选择其他文件夹。"
            } else {
                "无法在所选文件夹新建快捷键文件。"
            }
        })?;
        Ok(None)
    } else {
        let bytes = read_regular_file_bounded(path, LIMIT)
            .ok()
            .flatten()
            .ok_or("无法读取快捷键文件。请选择不超过 256 KiB 的普通 JSON 文件。")?;
        match scope {
            Some(scope) => preview_for_json(map, scope, &bytes),
            None => preview_json(map, &bytes),
        }
        .map(Some)
        .map_err(problem)
    }
}

impl Desktop {
    fn still_picking(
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
        let (title, body) = if export {
            (
                "导出快捷键",
                format!("选择文件夹后将新建 {}，已有文件不会被覆盖。", name(scope)),
            )
        } else {
            (
                "导入快捷键",
                "选择 JSON 文件后先预览，确认后才会生效。".to_owned(),
            )
        };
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
            prompt: Some(if export {
                format!("导出 {}", name(scope)).into()
            } else {
                "预览导入".into()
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
                Ok(Ok(None)) => Err(CANCELLED),
                _ => Err("无法选择文件或文件夹。"),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.still_picking(&token, window, cx) {
                    return;
                }
                match outcome {
                    Ok(Some(preview)) => {
                        let message = match scope {
                            Some(content) => format!(
                                "导入将替换{}快捷键。",
                                super::catalog::content_name(content)
                            ),
                            None => "完整导入将替换本窗口全部快捷键，包括单独调整的内容类别。"
                                .to_owned(),
                        };
                        let summary = super::bindings::review(&view.keymap, &preview);
                        view.present_prompt(
                            "预览导入",
                            format!("{message}\n{summary}"),
                            Intent::Review(preview),
                            window,
                            cx,
                        );
                    }
                    Ok(None) => view.end_prompt(false, Some("已导出快捷键文件。"), window, cx),
                    Err(message) => view.end_prompt(false, Some(message), window, cx),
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
    fn oversized_import_cannot_change_active_bindings_or_echo_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private-test-shortcuts.json");
        std::fs::write(&path, vec![0; LIMIT + 1]).unwrap();
        let map = Keymap::default();
        let result = transfer(&path, &map, None, false, &CancelToken::new());
        assert!(result.is_err_and(|msg| !msg.contains("private-test-shortcuts")));
        assert_eq!(map.export(), Keymap::default().export());
    }
}
