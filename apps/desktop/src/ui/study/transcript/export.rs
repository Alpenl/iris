//! Save a subset of the SRT the user opened. Only the native picker grants
//! this one destination. No guest code or guest-provided output is involved.
use super::{
    Capability, Context, Contribution, Desktop, Document, Path, Rc, Window, foreground,
    lines::Matches,
};
use iris_base::fs_util::new_file::{NewFile, content_sha256};
use iris_plugin_host::highlights::study::encode_cue;
use std::sync::Arc;

const CHANGED: &str = "转写、音轨或授权已变化。请重新查找。";
const INVALID: &str = "请选择尚不存在的本地 .srt 文件。已有文件不会被覆盖。";
const FAILED: &str = "无法保存完整的转写，请检查磁盘空间和目标文件。";

impl Document {
    fn export_selection(&self, cx: &Context<Desktop>) -> Option<&Matches> {
        let draft = &self.query.as_ref()?.read(cx).draft;
        if draft.error.is_some() || draft.mark.is_some() {
            return None;
        }
        self.lines.matches(&draft.text)
    }
}

fn save(
    path: &Path,
    matches: &Matches,
    active: impl Fn() -> bool,
) -> Result<[u8; 32], &'static str> {
    if !crate::startup::is_local_path(path)
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
    {
        return Err(INVALID);
    }
    if !active() {
        return Err(CHANGED);
    }
    let destination = NewFile::selected(path).map_err(|_| INVALID)?;
    let mut bytes = Vec::new();
    for (index, line) in matches.lines().enumerate() {
        if !active() {
            return Err(CHANGED);
        }
        encode_cue(
            &mut bytes,
            index + 1,
            line.span.start,
            line.span.end,
            &line.text,
        )
        .map_err(|_| "匹配句包含无效的字幕内容，未导出。")?;
        if bytes.len() > iris_media::MAX_SUBTITLE_BYTES {
            return Err("导出结果超过 8 MiB，请缩小查找范围。");
        }
    }
    if bytes.is_empty() || !active() {
        return Err(CHANGED);
    }
    let mut staged = destination
        .stage(bytes.len() as u64, Some(content_sha256(&bytes)))
        .map_err(|_| FAILED)?;
    for chunk in bytes.chunks(16 * 1024) {
        if !active() {
            return Err(CHANGED);
        }
        staged.append(chunk).map_err(|_| FAILED)?;
    }
    staged
        .publish(&active)
        .map_err(|_| if active() { FAILED } else { CHANGED })
}

impl Desktop {
    pub(super) fn export_transcript_matches(
        &mut self,
        entry: Rc<Contribution>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.study.panel else {
            return;
        };
        let Some(doc) = &panel.transcript else { return };
        let Some(selection) = doc.export_selection(cx).cloned() else {
            return self.study_done("查找文字已变化，请先重新查找。", window, cx);
        };
        let (surface, cut) = (panel.surface.clone(), doc.cut);
        self.choosing = true;
        let choice = cx.prompt_for_new_path(Path::new(""), Some("Iris-transcript.srt"));
        cx.spawn_in(window, async move |weak, cx| {
            let result = choice.await;
            let _ = weak.update_in(cx, |view, window, cx| {
                view.choosing = false;
                cx.notify();
                let current = view.study.panel.as_ref().is_some_and(|p| {
                    Arc::ptr_eq(&surface, &p.surface)
                        && foreground(window)
                        && view.transcript_cut() == Some(cut)
                        && view.study_live(cx)
                        && p.transcript_query().is_some()
                        && p.transcript.as_ref().is_some_and(|d| {
                            d.cut == cut
                                && p.catalog.as_ref().is_some_and(|c| c.digest == d.digest)
                                && d.export_selection(cx)
                                    .is_some_and(|s| selection.same_selection(s))
                        })
                });
                if !current {
                    return;
                }
                let path = match result {
                    Ok(Ok(Some(path))) => path,
                    Ok(Ok(None)) => return,
                    _ => return view.study_done(INVALID, window, cx),
                };
                let Some(guard) = view.study_guard(&entry, Capability::ReadSubtitleCue, cx) else {
                    return view.revoke_study(window, cx);
                };
                view.study_pending(&guard, "正在导出匹配句，保留原始时间区间…", window, cx);
                let worker = guard.clone();
                cx.spawn_in(window, async move |weak, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { save(&path, &selection, || worker.active()) })
                        .await;
                    let _ = weak.update_in(cx, |view, window, cx| {
                        if !view.study_window_live(&guard, window, cx) {
                            return;
                        }
                        let status = match result {
                            Ok(_) => "已导出全部匹配句，原始转写未更改。",
                            Err(error) => error,
                        };
                        view.study_done(status, window, cx);
                    });
                })
                .detach();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::study::transcript::{read, stamp};
    use std::{cell::Cell, fs, time::Duration};

    #[test]
    fn save_only_matching_cues_with_original_timing_overlaps_and_line_breaks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let source = root.join("source.srt");
        let text = concat!(
            "4\n00:00:03,250 --> 00:00:03,750\n第三站\nSecond LINE\n\n",
            "3\n00:00:02,250 --> 00:00:02,750\nskip\n\n",
            "1\n00:00:01,250 --> 00:00:01,750\nLINE 1\n\n",
            "2\n00:00:01,250 --> 00:00:01,650\nLine 2\n"
        );
        fs::write(&source, text).unwrap();
        let duration = Duration::from_secs(4);
        let mut lines = read(&source, duration).unwrap();
        assert_eq!(lines.find("line", 0, true), Some((1, 3)));
        let selection = lines.matches("line").unwrap();
        let expected = concat!(
            "1\n00:00:01,250 --> 00:00:01,750\nLINE 1\n\n",
            "2\n00:00:01,250 --> 00:00:01,650\nLine 2\n\n",
            "3\n00:00:03,250 --> 00:00:03,750\n第三站\nSecond LINE\n\n"
        );
        let dest = root.join("摘录.SRT");
        assert_eq!(
            save(&dest, selection, || true),
            Ok(content_sha256(expected.as_bytes()))
        );
        assert_eq!(fs::read_to_string(&dest).unwrap(), expected);
        let saved = read(&dest, duration).unwrap();
        assert_eq!(saved.len(), 3);
        assert_eq!(saved.displayed(1250).unwrap().1.text.as_ref(), "Line 2");
        assert!(saved.displayed(2500).is_none());
        assert_eq!(save(&source, selection, || true), Err(INVALID));
        assert_eq!(
            save(&root.join("wrong.txt"), selection, || true),
            Err(INVALID)
        );
        assert_eq!(fs::read_to_string(source).unwrap(), text);
    }

    #[test]
    fn cancellation_after_one_chunk_or_a_competing_writer_never_publishes_partial_results() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let text = (0_u64..20)
            .map(|i| {
                let time = |n| stamp(n * 1000).replace('.', ",");
                format!(
                    "{}\n{} --> {}\n{}\n\n",
                    i + 1,
                    time(i),
                    time(i + 1),
                    "语句".repeat(500)
                )
            })
            .collect::<String>();
        let source = root.join("local.srt");
        fs::write(&source, &text).unwrap();
        let mut lines = read(&source, Duration::from_secs(20)).unwrap();
        assert_eq!(lines.find("语句", 0, true), Some((1, 20)));
        let selection = lines.matches("语句").unwrap();
        let dest = root.join("copy.srt");
        for race in [false, true] {
            let intervened = Cell::new(false);
            let result = save(&dest, selection, || {
                if !intervened.get()
                    && fs::read_dir(&root).unwrap().flatten().any(|entry| {
                        entry.path().extension().is_some_and(|ext| ext == "part")
                            && entry.metadata().unwrap().len() >= 16 * 1024
                    })
                {
                    intervened.set(true);
                    if race {
                        fs::write(&dest, b"someone else").unwrap();
                    }
                }
                race || !intervened.get()
            });
            assert!(intervened.get());
            assert_eq!(result, Err(if race { FAILED } else { CHANGED }));
            if race {
                assert_eq!(fs::read(&dest).unwrap(), b"someone else");
            } else {
                assert!(!dest.exists());
            }
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1 + usize::from(race));
        }
        assert_eq!(fs::read_to_string(&source).unwrap(), text);
    }
}
