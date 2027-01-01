//! Readable names for the tracks inside a file. A language comes first because
//! that is what people choose by. A number only fills in for a missing name.
use crate::ui::kit::Appearance;
use iris_media::TrackName;
use std::collections::HashMap;

pub(in crate::ui) fn track_labels(
    names: &[TrackName],
    fallback: &str,
    a: Appearance,
) -> Vec<String> {
    let plain: Vec<_> = names.iter().map(|name| label(name, a.english())).collect();
    let mut counts: HashMap<&str, usize> = HashMap::with_capacity(plain.len());
    for text in plain.iter().flatten() {
        *counts.entry(text.as_str()).or_insert(0) += 1;
    }
    plain
        .iter()
        .enumerate()
        .map(|(i, label)| match label {
            None => format!("{fallback} {}", i + 1),
            Some(text) if counts.get(text.as_str()).copied().unwrap_or(0) > 1 => {
                format!("{text} {}", i + 1)
            }
            Some(text) => text.clone(),
        })
        .collect()
}

fn label(name: &TrackName, english: bool) -> Option<String> {
    let language = name.language.as_deref().map(|tag| {
        LANGUAGES
            .iter()
            .find(|(tags, ..)| tags.contains(&tag))
            .or_else(|| {
                let base = tag.split(['-', '_']).next()?;
                LANGUAGES.iter().find(|(tags, ..)| tags.contains(&base))
            })
            .map_or(tag, |&(_, zh, en)| if english { en } else { zh })
    });
    match (language, name.title.as_deref()) {
        (Some(language), Some(title)) if title.contains(language) => Some(title.to_owned()),
        (Some(language), Some(title)) => Some(format!("{language} · {title}")),
        (one, other) => one.or(other).map(str::to_owned),
    }
}

type Language = (&'static [&'static str], &'static str, &'static str);

#[rustfmt::skip]
const LANGUAGES: &[Language] = &[
    (&["zh-hans", "zh-cn", "zh-sg", "chs"], "简体中文", "Simplified Chinese"),
    (&["zh-hant", "zh-tw", "zh-hk", "cht"], "繁体中文", "Traditional Chinese"),
    (&["zh", "chi", "zho", "cmn"], "中文", "Chinese"),
    (&["yue"], "粤语", "Cantonese"),
    (&["en", "eng"], "英语", "English"),
    (&["ja", "jpn"], "日语", "Japanese"),
    (&["ko", "kor"], "韩语", "Korean"),
    (&["fr", "fre", "fra"], "法语", "French"),
    (&["de", "ger", "deu"], "德语", "German"),
    (&["es", "spa"], "西班牙语", "Spanish"),
    (&["pt", "por"], "葡萄牙语", "Portuguese"),
    (&["it", "ita"], "意大利语", "Italian"),
    (&["ru", "rus"], "俄语", "Russian"),
    (&["ar", "ara"], "阿拉伯语", "Arabic"),
    (&["hi", "hin"], "印地语", "Hindi"),
    (&["th", "tha"], "泰语", "Thai"),
    (&["vi", "vie"], "越南语", "Vietnamese"),
    (&["id", "ind"], "印尼语", "Indonesian"),
    (&["ms", "may", "msa"], "马来语", "Malay"),
    (&["tr", "tur"], "土耳其语", "Turkish"),
    (&["pl", "pol"], "波兰语", "Polish"),
    (&["nl", "dut", "nld"], "荷兰语", "Dutch"),
    (&["sv", "swe"], "瑞典语", "Swedish"),
    (&["da", "dan"], "丹麦语", "Danish"),
    (&["no", "nb", "nor", "nob"], "挪威语", "Norwegian"),
    (&["fi", "fin"], "芬兰语", "Finnish"),
    (&["cs", "cze", "ces"], "捷克语", "Czech"),
    (&["hu", "hun"], "匈牙利语", "Hungarian"),
    (&["el", "gre", "ell"], "希腊语", "Greek"),
    (&["he", "heb"], "希伯来语", "Hebrew"),
    (&["uk", "ukr"], "乌克兰语", "Ukrainian"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_leads_and_equal_names_stay_apart() {
        let names: Vec<_> = [
            (Some("zh-hans"), None),
            (Some("eng"), Some("Commentary")),
            (Some("en-us"), None),
            (Some("en"), None),
            (Some("ja"), Some("日语 5.1")),
            (Some("tlh"), None),
            (None, None),
        ]
        .into_iter()
        .zip(1..)
        .map(|((language, title), id)| TrackName {
            id,
            language: language.map(Into::into),
            title: title.map(Into::into),
        })
        .collect();
        assert_eq!(
            track_labels(&names, "音轨", Appearance::default()),
            [
                "简体中文",
                "英语 · Commentary",
                "英语 3",
                "英语 4",
                "日语 5.1",
                "tlh",
                "音轨 7"
            ]
        );
    }
}
