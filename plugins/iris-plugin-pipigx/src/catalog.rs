//! Anonymous recommendation-feed parser for the Pipi Gaoxiao Android API.
use iris_plugin_sdk::{
    api::{RemoteResource, SourceEntryKind, v2::source::{SourceEntry, SourcePage}},
    serde_json::Value,
};

use crate::parser::{self, MediaKind};

pub const RECOMMEND_SOURCE_ID: &str = "recommend";

pub fn search_request(query: &str, cursor: Option<&str>) -> String {
    iris_plugin_sdk::serde_json::json!({
        "q": query,
        "next_cb": cursor.unwrap_or(""),
        "scenes_type": 0,
        "from": "search"
    }).to_string()
}

pub fn parse_search_page(raw: &Value, query: &str) -> Result<SourcePage, String> {
    let code = raw.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        let message = raw.get("message")
            .or_else(|| raw.pointer("/data/message"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("皮皮搞笑搜索接口暂时无法返回内容");
        return Err(format!("{message}（接口代码 {code}）"));
    }
    let data = raw.get("data").unwrap_or(raw);
    let cards = data.get("list")
        .or_else(|| data.get("jsonArray"))
        .or_else(|| data.get("posts"))
        .and_then(Value::as_array)
        .ok_or_else(|| "搜索接口返回的数据结构暂未识别（缺少 list）".to_owned())?;
    let entries = cards.iter().take(60).filter_map(parse_post_card).collect();
    let next_page = data.get("next_cb")
        .or_else(|| data.get("nextCB"))
        .or_else(|| data.get("nextCb"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: RECOMMEND_SOURCE_ID.to_owned(),
        folder_id: None,
        parent_id: None,
        title: format!("搜索：{}", clip(query, 48)),
        entries,
        next_page,
        authenticated: false,
        auth_hint: Some("搜索公开帖子；账号互动暂不可用。".to_owned()),
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    })
}

pub fn recommend_request(cursor: Option<&str>) -> String {
    // Mirrors the home-feed call in ui/recommend/flow: loadRecommend with
    // c_types and scenes_type supplied through its option map.
    let direction = if cursor.is_some() { "down" } else { "up" };
    iris_plugin_sdk::serde_json::json!({
        "filter": "all",
        "auto": 0,
        "tab": "recommend",
        "direction": direction,
        "c_types": [0, 101, 103, 104, 211, 213, 111],
        "scenes_type": 10,
        "audio": 0,
        "mode": "youth",
        "buss_name": "global_rec"
    }).to_string()
}

pub fn parse_recommend_page(raw: &Value, cursor: Option<&str>) -> Result<SourcePage, String> {
    let code = raw.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        let message = raw.get("message")
            .or_else(|| raw.pointer("/data/message"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("皮皮搞笑推荐接口暂时无法返回内容");
        return Err(format!("{message}（接口代码 {code}）"));
    }

    let data = raw.get("data").unwrap_or(raw);
    let cards = data.get("jsonArray")
        .or_else(|| data.get("posts"))
        .or_else(|| data.get("list"))
        .and_then(Value::as_array)
        .ok_or_else(|| "推荐接口返回的数据结构暂未识别（缺少 jsonArray）".to_owned())?;

    let mut entries = Vec::with_capacity(cards.len().min(60));
    for card in cards.iter().take(60) {
        if let Some(entry) = parse_post_card(card) {
            entries.push(entry);
        }
    }

    let next_cb = data.get("nextCb")
        .or_else(|| data.get("next_cb"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let more = data.get("more").and_then(Value::as_i64).unwrap_or(0);
    let next_page = next_cb.map(|token| {
        // Keep the upstream continuation token opaque. The Android client drives
        // the next request by direction/session; Iris only needs a stable page cursor.
        format!("down:{token}")
    }).or_else(|| (more > 0).then(|| format!("down:{}", cursor.unwrap_or("first"))));

    Ok(SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: RECOMMEND_SOURCE_ID.to_owned(),
        folder_id: None,
        parent_id: None,
        title: "皮皮搞笑 · 推荐".to_owned(),
        entries,
        next_page,
        authenticated: false,
        auth_hint: Some("当前以匿名方式浏览公开内容；点赞、关注、评论等账号功能暂未启用。".to_owned()),
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    })
}


/// Build a nested post page from the same anonymous share payload used by the mobile client.
/// This lets a multi-image post open as a gallery rather than silently resolving only its first item.
pub fn parse_post_detail_page(
    raw: &Value,
    requested_pid: &str,
    folder_id: &str,
) -> Result<SourcePage, String> {
    let post = parser::parse_post_response(raw, requested_pid)?;
    let mut entries = Vec::with_capacity(post.media.len());
    for (index, media) in post.media.iter().enumerate() {
        let (kind, name) = match media.kind {
            MediaKind::Video => (SourceEntryKind::Video, "视频".to_owned()),
            MediaKind::Image => (SourceEntryKind::Photo, format!("图片 {}", index + 1)),
        };
        let image = media.cover.as_deref().unwrap_or(&media.url);
        let thumbnail = Some(RemoteResource {
            url: image.to_owned(),
            headers: vec![("Referer".into(), "https://h5.ippzone.com/".into())],
            origin_grant: None,
        });
        entries.push(SourceEntry {
            playback_id: None,
            details: None,
            id: format!("asset:{}:{}:{}:{}", post.id, folder_mid(folder_id), media.id, index),
            name,
            kind,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle: post.author.clone(),
            variants: Vec::new(),
            thumbnail,
            badge: match media.kind {
                MediaKind::Video => Some("视频".to_owned()),
                MediaKind::Image => Some("图片".to_owned()),
            },
            description: (!post.text.is_empty()).then(|| post.text.clone()),
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        });
    }

    entries.push(SourceEntry {
        playback_id: None,
        details: None,
        id: format!("comments:{}:{}", post.id, folder_mid(folder_id)),
        name: "查看评论".to_owned(),
        kind: SourceEntryKind::Folder,
        size: None,
        modified_secs: None,
        duration: None,
        subtitle: Some("匿名查看该帖评论".to_owned()),
        variants: Vec::new(),
        thumbnail: None,
        badge: Some("评论".to_owned()),
        description: Some("查看这条帖子的公开评论和点赞/回复数量。".to_owned()),
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    });

    Ok(SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: RECOMMEND_SOURCE_ID.to_owned(),
        folder_id: Some(folder_id.to_owned()),
        parent_id: None,
        title: if post.text.is_empty() { post.title } else { clip(&post.text, 100) },
        entries,
        next_page: None,
        authenticated: false,
        auth_hint: Some("匿名浏览帖子内容；账号互动暂不可用。".to_owned()),
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    })
}

fn folder_mid(folder_id: &str) -> &str {
    folder_id.split(':').nth(2).unwrap_or("")
}

fn parse_post_card(card: &Value) -> Option<SourceEntry> {
    let id = first_id(card, &["id", "pid", "post_id", "postId"])?;
    let mid = card.pointer("/member/id")
        .or_else(|| card.pointer("/member/mid"))
        .or_else(|| card.get("mid"))
        .and_then(id_string)
        .unwrap_or_default();

    let content = first_text(card, &["content", "title", "description"]);
    let author = card.pointer("/member/nick_name")
        .or_else(|| card.pointer("/member/nickName"))
        .or_else(|| card.pointer("/member/name"))
        .or_else(|| card.pointer("/author/name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("皮友");
    let display_title = if content.is_empty() {
        format!("皮皮搞笑帖子 {id}")
    } else {
        clip(&content, 120)
    };

    let imgs = card.get("imgs").and_then(Value::as_array);
    let videos = card.get("videos").and_then(Value::as_object);
    let is_video = videos.is_some_and(|v| !v.is_empty())
        || imgs.is_some_and(|list| list.iter().any(|img| {
            img.get("video").is_some_and(|v| {
                v.as_bool() == Some(true) || v.as_i64() == Some(1) || v.as_str() == Some("1")
            })
        }));
    let has_images = imgs.is_some_and(|v| !v.is_empty());
    // A post opens as a detail folder. The nested page exposes its media assets
    // and a separate comments folder, so the feed remains browsable without login.
    let kind = SourceEntryKind::Folder;

    let thumbnail = imgs.and_then(|list| list.first()).and_then(|img| {
        let image_id = first_id(img, &["id", "image_id", "img_id"])?;
        let path = if is_video {
            format!("https://file.ippzone.com/img/frame/id/{image_id}")
        } else {
            format!("https://file.ippzone.com/img/view/id/{image_id}")
        };
        Some(RemoteResource {
            url: path,
            headers: vec![("Referer".into(), "https://h5.ippzone.com/".into())],
            origin_grant: None,
        })
    });

    let likes = number_text(card.get("likes").or_else(|| card.get("up")));
    let comments = number_text(card.get("reviews").or_else(|| card.get("review_count")));
    let views = number_text(card.get("view_num").or_else(|| card.get("viewNumber")));
    let mut meta = vec![author.to_owned()];
    if let Some(v) = views { meta.push(format!("{v} 浏览")); }
    if let Some(v) = likes { meta.push(format!("{v} 赞")); }
    if let Some(v) = comments { meta.push(format!("{v} 评论")); }

    Some(SourceEntry {
        playback_id: None,
        details: None,
        id: format!("post:{id}:{mid}"),
        name: display_title,
        kind,
        size: None,
        modified_secs: None,
        duration: None,
        subtitle: Some(meta.join(" · ")),
        variants: Vec::new(),
        thumbnail,
        badge: if is_video { Some("视频".to_owned()) } else if has_images { Some("图集".to_owned()) } else { Some("文字".to_owned()) },
        description: (!content.is_empty()).then_some(content),
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    })
}

fn first_id(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| value.get(*key).and_then(id_string))
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn id_string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned).or_else(|| {
        value.as_u64().map(|n| n.to_string())
    })
}

fn first_text(value: &Value, keys: &[&str]) -> String {
    keys.iter().find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned()
}

fn number_text(value: Option<&Value>) -> Option<String> {
    let n = value?.as_u64()?;
    Some(if n >= 10_000 {
        format!("{:.1}万", n as f64 / 10_000.0)
    } else {
        n.to_string()
    })
}

fn clip(text: &str, max_chars: usize) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut result = cleaned.chars().take(max_chars).collect::<String>();
    if cleaned.chars().count() > max_chars {
        result.push('…');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{parse_post_detail_page, parse_recommend_page, parse_search_page, recommend_request, search_request};
    use iris_plugin_sdk::{api::SourceEntryKind, serde_json::{self, json}};

    #[test]
    fn opens_multi_image_post_as_gallery_with_individual_assets() {
        let raw = json!({
            "data": { "post": {
                "id": 123,
                "content": "一组图片",
                "member": { "id": 42, "name": "皮友" },
                "imgs": [
                    { "id": 9001 },
                    { "id": 9002, "video": 1 }
                ],
                "videos": {
                    "9002": { "url": "https://cdn.ippzone.com/video/9002.mp4" }
                }
            }}
        });
        let page = parse_post_detail_page(&raw, "123", "post:123:42").unwrap();
        assert_eq!(page.entries.len(), 3);
        assert_eq!(page.entries[0].id, "asset:123:42:9001:0");
        assert_eq!(page.entries[1].id, "asset:123:42:9002:1");
        assert_eq!(page.entries[0].kind, SourceEntryKind::Photo);
        assert_eq!(page.entries[1].kind, SourceEntryKind::Video);
        assert_eq!(page.entries[0].subtitle.as_deref(), Some("皮友"));
        assert_eq!(page.entries[2].id, "comments:123:42");
        assert_eq!(page.entries[2].kind, SourceEntryKind::Folder);
    }

    #[test]
    fn builds_search_request_and_parses_search_results() {
        let first = search_request("猫猫", None);
        let first_value: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(first_value["q"], "猫猫");
        assert_eq!(first_value["next_cb"], "");
        assert_eq!(first_value["scenes_type"], 0);
        assert_eq!(first_value["from"], "search");

        let next = search_request("猫猫", Some("cursor-2"));
        let next_value: serde_json::Value = serde_json::from_str(&next).unwrap();
        assert_eq!(next_value["next_cb"], "cursor-2");

        let raw = json!({
            "code": 0,
            "data": {
                "list": [{
                    "id": 123,
                    "content": "猫猫帖子",
                    "mid": 42,
                    "member": { "id": 42, "name": "皮友" },
                    "imgs": [],
                    "videos": {}
                }],
                "next_cb": "search-cursor"
            }
        });
        let page = parse_search_page(&raw, "猫猫").unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].name, "猫猫帖子");
        assert_eq!(page.next_page.as_deref(), Some("search-cursor"));
    }

    #[test]
    fn builds_android_home_recommend_request() {
        let initial = recommend_request(None);
        let value: serde_json::Value = serde_json::from_str(&initial).unwrap();
        assert_eq!(value["filter"], "all");
        assert_eq!(value["direction"], "up");
        assert_eq!(value["tab"], "recommend");
        assert_eq!(value["scenes_type"], 10);
        assert_eq!(value["c_types"][0], 0);
        assert_eq!(value["c_types"][1], 101);
        assert_eq!(value["mode"], "youth");
        let next = recommend_request(Some("opaque-cursor"));
        let value: serde_json::Value = serde_json::from_str(&next).unwrap();
        assert_eq!(value["direction"], "down");
    }

    #[test]
    fn parses_feed_posts_and_opaque_continuation() {
        let raw = json!({
            "code": 0,
            "data": {
                "nextCb": "opaque-cursor",
                "jsonArray": [{
                    "id": 123,
                    "type": 2,
                    "content": "测试推荐帖子",
                    "mid": 42,
                    "member": { "id": 42, "nick_name": "皮友" },
                    "imgs": [{ "id": 9001 }],
                    "videos": {},
                    "likes": 12000,
                    "reviews": 9
                }]
            }
        });
        let page = parse_recommend_page(&raw, None).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].id, "post:123:42");
        assert_eq!(page.entries[0].name, "测试推荐帖子");
        assert_eq!(page.next_page.as_deref(), Some("down:opaque-cursor"));
        assert_eq!(page.entries[0].kind, iris_plugin_sdk::api::SourceEntryKind::Folder);
    }

    #[test]
    fn reports_unrecognized_feed_envelope_instead_of_returning_empty_success() {
        let raw = json!({ "code": 0, "data": { "unexpected": [] } });
        assert!(parse_recommend_page(&raw, None).is_err());
    }
}
