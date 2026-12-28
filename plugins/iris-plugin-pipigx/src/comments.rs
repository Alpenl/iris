//! Read-only comments support for public Pipi Gaoxiao posts.
use iris_plugin_sdk::{
    api::{SourceEntryKind, v2::source::{SourceEntry, SourcePage}},
    serde_json::Value,
};

use crate::catalog::RECOMMEND_SOURCE_ID;

pub fn comments_request(post_id: &str, cursor: Option<&str>) -> String {
    let mut request = iris_plugin_sdk::serde_json::json!({
        "pid": post_id.parse::<u64>().unwrap_or(0),
        "page": 0,
        "sort": "",
        "pre_rid": 0,
        "last_rid": 0,
        "jump_to_rid": 0,
        "scenes_type": 3,
        "action": "fullplayer",
        "audio": 1
    });
    if let Some(cursor) = cursor.filter(|value| !value.is_empty()) {
        request["next_cb"] = iris_plugin_sdk::serde_json::Value::String(cursor.to_owned());
    }
    request.to_string()
}

/// The Android client uses this endpoint for a comment's flat reply list.
/// Its request builder writes exactly pid, prid, and (when non-empty) next_cb.
pub fn sub_comments_request(post_id: &str, parent_review_id: &str, cursor: Option<&str>) -> String {
    let mut request = iris_plugin_sdk::serde_json::json!({
        "pid": post_id.parse::<u64>().unwrap_or(0),
        "prid": parent_review_id.parse::<u64>().unwrap_or(0)
    });
    if let Some(cursor) = cursor.filter(|value| !value.is_empty()) {
        request["next_cb"] = iris_plugin_sdk::serde_json::Value::String(cursor.to_owned());
    }
    request.to_string()
}

pub fn parse_comments_page(
    raw: &Value,
    post_id: &str,
    folder_id: &str,
    _cursor: Option<&str>,
) -> Result<SourcePage, String> {
    let code = raw.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        let message = raw.get("message")
            .or_else(|| raw.pointer("/data/message"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("皮皮搞笑评论接口暂时无法返回内容");
        return Err(format!("{message}（接口代码 {code}）"));
    }

    let data = raw.get("data").unwrap_or(raw);
    let comments = data.get("list")
        .or_else(|| data.get("commentList"))
        .or_else(|| data.get("comment_list"))
        .or_else(|| data.get("reviews"))
        .or_else(|| data.get("review_list"))
        .or_else(|| data.get("sub_reviews"))
        .or_else(|| data.get("subReviews"))
        .and_then(Value::as_array)
        .ok_or_else(|| "评论接口返回的数据结构暂未识别（缺少评论列表）".to_owned())?;

    let mut entries = Vec::with_capacity(comments.len().min(100));
    for item in comments.iter().take(100) {
        let comment = item.get("review")
            .or_else(|| item.get("comment"))
            .unwrap_or(item);
        // A comment without a numeric server ID cannot be opened as a reply folder.
        let Some(id) = first_id(comment, &["id", "_id", "comment_id", "commentId", "reviewId", "review_id"]) else {
            continue;
        };
        let content = first_text(comment, &["reviewContent", "review_content", "review", "content"]);
        let author = first_text(comment, &["mname", "nick_name", "nickName", "name"]);
        let author = if author.is_empty() { "匿名皮友".to_owned() } else { author };
        let likes = number_text(comment.get("upCount")
            .or_else(|| comment.get("likeCount"))
            .or_else(|| comment.get("likes"))
            .or_else(|| comment.get("up")));
        let replies = number_text(comment.get("subReviewCount")
            .or_else(|| comment.get("subreviewcnt"))
            .or_else(|| comment.get("sub_review_count")));
        let time = first_text(comment, &["ctDesc", "ct_desc", "time_desc"]);
        let mut meta = vec![author];
        if let Some(value) = likes { meta.push(format!("{value} 赞")); }
        if let Some(value) = replies { meta.push(format!("{value} 回复")); }
        if !time.is_empty() { meta.push(time); }

        let title = if content.is_empty() {
            format!("评论 {}", id)
        } else {
            clip(&content, 100)
        };
        entries.push(SourceEntry {
            playback_id: None,
            details: None,
            id: format!("comment:{post_id}:{id}"),
            name: title,
            kind: SourceEntryKind::Folder,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle: Some(meta.join(" · ")),
            variants: Vec::new(),
            thumbnail: None,
            badge: Some("评论".to_owned()),
            description: (!content.is_empty()).then_some(content),
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        });
    }

    let next_cursor = data.get("next_cb")
        .or_else(|| data.get("nextCB"))
        .or_else(|| data.get("nextCb"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let next_page = next_cursor;

    Ok(SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: RECOMMEND_SOURCE_ID.to_owned(),
        folder_id: Some(folder_id.to_owned()),
        parent_id: None,
        title: if folder_id.starts_with("comment:") { "评论回复".to_owned() } else { "帖子评论".to_owned() },
        entries,
        next_page,
        authenticated: false,
        auth_hint: Some("匿名查看公开评论；回复、点赞和发布评论暂未启用。".to_owned()),
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    })
}

fn first_id(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(id_string))
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn id_string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
        .or_else(|| value.as_u64().map(|n| n.to_string()))
}

fn first_text(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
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
    use super::{comments_request, parse_comments_page, sub_comments_request};
    use iris_plugin_sdk::serde_json::{self, json};

    #[test]
    fn builds_anonymous_comment_list_request() {
        let request = comments_request("123", None);
        let value: serde_json::Value = serde_json::from_str(&request).unwrap();
        assert_eq!(value["pid"], 123);
        assert_eq!(value["scenes_type"], 3);
        assert_eq!(value["action"], "fullplayer");
        assert!(value.get("next_cb").is_none());
        assert_eq!(value["sort"], "");
        assert_eq!(value["audio"], 1);
        assert_eq!(value["scenes_type"], 3);
        assert!(value.get("rids").is_none());

        let next = comments_request("123", Some("cursor"));
        let value: serde_json::Value = serde_json::from_str(&next).unwrap();
        assert_eq!(value["next_cb"], "cursor");
        assert!(value.get("rids").is_none());
    }

    #[test]
    fn builds_flat_reply_request_with_android_client_fields() {
        let first = sub_comments_request("123", "99", None);
        let value: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(value["pid"], 123);
        assert_eq!(value["prid"], 99);
        assert!(value.get("next_cb").is_none());

        let next = sub_comments_request("123", "99", Some("reply-cursor"));
        let value: serde_json::Value = serde_json::from_str(&next).unwrap();
        assert_eq!(value["pid"], 123);
        assert_eq!(value["prid"], 99);
        assert_eq!(value["next_cb"], "reply-cursor");
    }

    #[test]
    fn parses_comment_list_rows_and_cursor() {
        let raw = json!({
            "code": 0,
            "data": {
                "commentList": [{
                    "comment": {
                        "reviewId": 99,
                        "reviewContent": "这条评论内容",
                        "nickName": "评论用户",
                        "upCount": 12,
                        "subReviewCount": 3,
                        "ctDesc": "刚刚"
                    }
                }],
                "next_cb": "next-comment-page"
            }
        });
        let page = parse_comments_page(&raw, "123", "comments:123:42", None).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].id, "comment:123:99");
        assert_eq!(page.entries[0].name, "这条评论内容");
        assert!(page.entries[0].subtitle.as_deref().unwrap().contains("评论用户"));
        assert_eq!(page.next_page.as_deref(), Some("next-comment-page"));
    }
}
