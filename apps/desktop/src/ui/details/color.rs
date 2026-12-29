//! The same reviewed text goes to the dialog, clipboard and file.
use super::{Action, Context, Desktop, Update, Window};
use iris_media::SourceColor;

impl Desktop {
    pub(in crate::ui) fn observe_details(
        &mut self,
        update: &Update,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = update
            .source_color
            .as_ref()
            .filter(|_| update.state.can_step_frames && !update.state.still_image);
        if let Some(previous) = self.details.source_color.as_deref()
            && (self.details.owner != Some(update.id)
                || next.is_none_or(|source| !previous.same_track(source)))
            && let Some(dialog) = &self.details.dialog
        {
            // Revoke an outstanding export and restore focus through the
            // normal close path. Never silently replace reviewed text.
            let token = dialog.access.token.clone();
            self.detail_action(Action::Close, &token, window, cx);
        }
        self.details.observe(update);
        self.details.source_color = next.cloned();
    }
}

pub(super) fn append(body: &mut String, source: &SourceColor) {
    append_fields(
        body,
        [
            source.pixel_format,
            source.primaries,
            source.transfer,
            source.matrix,
            source.range,
        ],
    );
}

fn append_fields(body: &mut String, fields: [Option<&'static str>; 5]) {
    body.push_str("视频源参数（解码器报告）\n");
    for (name, field) in ["像素格式", "原色", "传递函数", "色彩矩阵", "信号范围"]
        .into_iter()
        .zip(fields)
    {
        let label = match field {
            Some("bt.601") => "BT.601",
            Some("bt.709") => "BT.709",
            Some("bt.1886") => "BT.1886",
            Some("bt.2020") => "BT.2020",
            Some("bt.2020-ncl") => "BT.2020 非恒定亮度",
            Some("bt.2020-cl") => "BT.2020 恒定亮度",
            Some("pq") => "PQ",
            Some("hlg") => "HLG",
            Some("srgb") => "sRGB",
            Some("full") => "全范围",
            Some("limited") => "有限范围",
            Some(other) => other,
            None => "未报告",
        };
        body.push_str(name);
        body.push('\t');
        body.push_str(label);
        body.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::append_fields;

    #[test]
    fn source_tags_are_not_screen_capabilities_and_missing_fields_stay_unknown() {
        let mut text = String::new();
        append_fields(
            &mut text,
            [
                Some("yuv420p10"),
                Some("bt.2020"),
                Some("pq"),
                Some("bt.2020-ncl"),
                Some("full"),
            ],
        );
        assert_eq!(
            text,
            "视频源参数（解码器报告）\n像素格式\tyuv420p10\n原色\tBT.2020\n传递函数\tPQ\n色彩矩阵\tBT.2020 非恒定亮度\n信号范围\t全范围\n"
        );
        text.clear();
        append_fields(&mut text, [Some("yuv420p"), None, None, None, None]);
        assert_eq!(text.matches("未报告").count(), 4);
        assert!(!text.contains("BT.") && !text.contains("全范围") && !text.contains("有限范围"));
    }
}
