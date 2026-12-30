//! Parser for anonymous Pipi Gaoxiao share-post responses.
use iris_plugin_sdk::serde_json::Value;
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Image,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaItem {
    pub kind: MediaKind,
    pub id: String,
    pub url: String,
    pub cover: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPost {
    pub id: String,
    pub title: String,
    pub author: Option<String>,
    pub text: String,
    pub media: Vec<MediaItem>,
}

/// Remove characters rejected by Iris' text validators and keep a UTF-8 byte budget.
/// `single_line` is used for media titles and creator names; descriptions
/// may retain line feeds and tabs, but never carriage returns or bidi controls.
pub fn sanitize_source_text(raw: &str, max_bytes: usize, single_line: bool) -> String {
    let mut output = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.chars() {
        let bidi = matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        );
        if bidi || (ch.is_control() && (single_line || !matches!(ch, '\n' | '\t'))) {
            continue;
        }
        if output.len().saturating_add(ch.len_utf8()) > max_bytes {
            break;
        }
        output.push(ch);
    }
    output.trim().to_owned()
}

pub fn normalize_share_url(raw: &str) -> Result<String, String> {
    // Clipboard/share sheets may add invisible direction marks, whitespace,
    // Markdown wrappers, or escaped ampersands around an otherwise valid URL.
    let cleaned: String = raw
        .chars()
        .filter(|ch| !matches!(
            *ch,
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{200E}' | '\u{200F}'
                | '\u{202A}' | '\u{202B}' | '\u{202C}' | '\u{202D}' | '\u{202E}'
                | '\u{2066}' | '\u{2067}' | '\u{2068}' | '\u{2069}' | '\u{FEFF}'
        ))
        .collect();
    let cleaned = cleaned.trim();
    let start = cleaned
        .find("https://")
        .or_else(|| cleaned.find("http://"))
        .unwrap_or(0);
    let mut candidate = &cleaned[start..];
    let end = candidate
        .char_indices()
        .find(|(_, ch)| {
            ch.is_whitespace()
                || matches!(*ch, '"' | '\'' | '<' | '>' | '`' | '[' | ']')
        })
        .map(|(index, _)| index)
        .unwrap_or(candidate.len());
    candidate = &candidate[..end];
    candidate = candidate.trim_end_matches(|ch: char| {
        matches!(ch, ')' | '}' | '，' | '。' | ',' | ';' | '；' | '!' | '！')
    });
    let normalized = candidate.replace("\\&", "&");
    let normalized = if normalized.starts_with("h5.ippzone.com/")
        || normalized.starts_with("share.ippzone.com/")
        || normalized.starts_with("h5.pipigx.com/")
    {
        format!("https://{normalized}")
    } else {
        normalized
    };
    let mut parsed = Url::parse(&normalized).map_err(|_| "分享链接格式无效".to_owned())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("分享链接不能包含嵌入式账号信息".to_owned());
    }
    parsed.set_fragment(None);
    Ok(parsed.to_string())
}

pub fn extract_post_identity(shared_url: &str) -> Result<(String, Option<String>), String> {
    let normalized = normalize_share_url(shared_url)?;
    let parsed = Url::parse(&normalized).map_err(|_| "分享链接格式无效".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("分享链接协议无效".to_owned());
    }
    let host = parsed.host_str().ok_or_else(|| "分享链接缺少域名".to_owned())?;
    if !(host == "ippzone.com"
        || host.ends_with(".ippzone.com")
        || host == "pipigx.com"
        || host.ends_with(".pipigx.com"))
    {
        return Err("这不是皮皮搞笑分享链接".to_owned());
    }

    let path_parts: Vec<_> = parsed.path_segments().map(|parts| parts.collect()).unwrap_or_default();
    let post_pos = path_parts.iter().position(|part| *part == "post")
        .ok_or_else(|| "这不是皮皮搞笑分享链接".to_owned())?;
    if post_pos == 0
        || !matches!(path_parts[post_pos - 1], "pp" | "spacey")
        || path_parts.len() != post_pos + 2
    {
        return Err("这不是皮皮搞笑分享链接".to_owned());
    }
    let path_pid = path_parts.get(post_pos + 1)
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .map(|value| (*value).to_owned())
        .ok_or_else(|| "分享链接中找不到有效的帖子 ID".to_owned())?;
    let query_pid = parsed.query_pairs().find_map(|(key, value)| {
        (key == "pid").then(|| value.into_owned())
    });
    if let Some(query_pid) = query_pid {
        if query_pid.is_empty()
            || !query_pid.bytes().all(|byte| byte.is_ascii_digit())
            || query_pid != path_pid
        {
            return Err("分享链接中的帖子 ID 不一致".to_owned());
        }
    }
    let pid = path_pid;

    let mid = parsed.query_pairs().find_map(|(k, v)| {
        (k == "mid" && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .then(|| v.into_owned())
    });
    Ok((pid, mid))
}

pub fn parse_share_response(raw: &Value, requested_pid: &str) -> Result<ParsedPost, String> {
    let parsed = parse_post_response(raw, requested_pid)?;
    if parsed.media.is_empty() {
        return Err("帖子没有找到可播放的视频或可显示的图片".to_owned());
    }
    Ok(parsed)
}

pub fn parse_post_response(raw: &Value, requested_pid: &str) -> Result<ParsedPost, String> {
    let post = raw
        .pointer("/data/post")
        .ok_or_else(|| api_error(raw).unwrap_or_else(|| "接口响应中缺少帖子内容".to_owned()))?;

    let response_id = post
        .get("id")
        .or_else(|| post.get("pid"))
        .map(value_as_id)
        .unwrap_or_default();
    if !response_id.is_empty() && response_id != requested_pid {
        return Err("接口返回的帖子 ID 与请求不一致，已拒绝播放".to_owned());
    }

    let text = post
        .get("content")
        .and_then(Value::as_str)
        .map(|value| sanitize_source_text(value, 8192, false))
        .unwrap_or_default();
    let author = post
        .pointer("/member/name")
        .or_else(|| post.pointer("/member/nickName"))
        .or_else(|| post.pointer("/user/name"))
        .or_else(|| post.pointer("/user/nickname"))
        .or_else(|| post.pointer("/author/name"))
        .and_then(Value::as_str)
        .map(|value| sanitize_source_text(value, 512, true))
        .filter(|value| !value.is_empty());
    let title = if text.is_empty() {
        format!("皮皮搞笑 · {requested_pid}")
    } else {
        sanitize_source_text(&text, 1000, true).chars().take(100).collect()
    };

    let imgs = post.get("imgs").and_then(Value::as_array).cloned().unwrap_or_default();
    let videos = post.get("videos");
    let mut media = Vec::new();

    for img in &imgs {
        let id = img.get("id").map(value_as_id).unwrap_or_default();
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let is_video = img.get("video").is_some_and(|v| {
            v.as_bool() == Some(true)
                || v.as_i64() == Some(1)
                || v.as_str() == Some("1")
                || v.is_object()
        }) || img.get("type").and_then(Value::as_str)
            .is_some_and(|value| value.eq_ignore_ascii_case("video"));

        if is_video {
            let video = video_for_id(videos, &id)
                .ok_or_else(|| "帖子标记为视频，但视频数据缺失".to_owned())?;
            let url = ["url", "urlsrc", "urlext", "h5url", "urlwm"]
                .iter()
                .find_map(|key| video.get(*key).and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "帖子中没有可用的视频地址".to_owned())?;
            let url = normalize_share_media_url(url)?;
            let thumb_id = video.get("thumb").map(value_as_id)
                .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
                .unwrap_or_else(|| id.clone());
            media.push(MediaItem {
                kind: MediaKind::Video,
                id,
                url,
                cover: cover_url(&thumb_id),
            });
        } else if let Some(raw_url) = image_url(img, &id) {
            if let Ok(url) = normalize_share_media_url(&raw_url) {
                media.push(MediaItem {
                    kind: MediaKind::Image,
                    id,
                    url,
                    cover: None,
                });
            }
        }
    }

    Ok(ParsedPost {
        id: requested_pid.to_owned(),
        title,
        author,
        text,
        media,
    })
}

fn video_for_id<'a>(videos: Option<&'a Value>, id: &str) -> Option<&'a Value> {
    let videos = videos?;
    videos.get(id).or_else(|| {
        videos.as_array()?.iter().find(|video| {
            video.get("id").map(value_as_id).as_deref() == Some(id)
        })
    })
}

fn api_error(raw: &Value) -> Option<String> {
    ["message", "msg"].iter()
        .find_map(|key| raw.get(*key).and_then(Value::as_str)
            .map(|value| sanitize_source_text(value, 1024, false))
            .filter(|value| !value.is_empty()))
        .or_else(|| {
            ["/data/message", "/data/msg"].iter()
                .find_map(|path| raw.pointer(path).and_then(Value::as_str)
                    .map(|value| sanitize_source_text(value, 1024, false))
                    .filter(|value| !value.is_empty()))
        })
}

fn value_as_id(value: &Value) -> String {
    value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string())
}

fn image_url(img: &Value, id: &str) -> Option<String> {
    if let Some(urls) = img.get("urls") {
        for size in ["origin", "540", "360"] {
            if let Some(url) = urls
                .get(size)
                .and_then(|v| v.get("urls"))
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(url.to_owned());
            }
        }
    }
    for key in ["url", "urlsrc", "url_origin", "urlwm"] {
        if let Some(url) = img.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Some(url.to_owned());
        }
    }
    Some(format!("https://file.ippzone.com/img/view/id/{id}"))
}

fn cover_url(id: &str) -> Option<String> {
    Some(format!("https://file.ippzone.com/img/frame/id/{id}"))
}


/// Match Iris' remote URL path policy before a URL is embedded in a SourcePage.
/// Reject dot segments and percent-encoded traversal, separators or controls.
fn has_unsafe_remote_path(path: &str) -> bool {
    if path.split('/').any(|segment| matches!(segment, "." | "..")) {
        return true;
    }
    let bytes = path.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        if index + 2 >= bytes.len() {
            return true;
        }
        let Some(high) = (bytes[index + 1] as char).to_digit(16) else {
            return true;
        };
        let Some(low) = (bytes[index + 2] as char).to_digit(16) else {
            return true;
        };
        let decoded = ((high << 4) | low) as u8;
        if matches!(decoded, b'.' | b'/' | b'\\\\' | 0x00..=0x1f | 0x7f) {
            return true;
        }
        index += 3;
    }
    false
}

fn normalize_share_media_url(raw: &str) -> Result<String, String> {
    let mut parsed = Url::parse(raw).map_err(|_| "媒体地址格式无效".to_owned())?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("拒绝不安全的媒体地址".to_owned());
    }
    // Store Url's canonical representation: spaces are percent-encoded and
    // fragments are omitted before Iris validates and fetches the resource.
    if has_unsafe_remote_path(parsed.path()) {
        return Err("媒体地址路径不符合 Iris 安全规则".to_owned());
    }
    parsed.set_fragment(None);
    Ok(parsed.to_string())
}


/// Parse the recommendation endpoint's data.list into playable posts.
/// Feed items may contain text-only cards, images, videos, or mixed albums.
pub fn parse_recommend_response(raw: &Value) -> Result<Vec<ParsedPost>, String> {
    let list = raw
        .pointer("/data/list")
        .and_then(Value::as_array)
        .or_else(|| raw.pointer("/list").and_then(Value::as_array))
        .ok_or_else(|| api_error(raw).unwrap_or_else(|| "推荐接口没有返回内容列表".to_owned()))?;

    let mut posts = Vec::new();
    for item in list {
        let id = item
            .get("id")
            .or_else(|| item.get("_id"))
            .or_else(|| item.get("pid"))
            .map(value_as_id)
            .unwrap_or_default();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }

        let text = item
            .get("content")
            .and_then(Value::as_str)
            .map(|value| sanitize_source_text(value, 8192, false))
            .unwrap_or_default();
        let author = item
            .pointer("/member/name")
            .or_else(|| item.pointer("/member/nickname"))
            .and_then(Value::as_str)
            .map(|value| sanitize_source_text(value, 512, true))
            .filter(|value| !value.is_empty());
        let imgs = item.get("imgs").and_then(Value::as_array);
        let videos = item.get("videos");
        let mut media = Vec::new();

        if let Some(imgs) = imgs {
            for img in imgs {
                let media_id = img.get("id").map(value_as_id).unwrap_or_default();
                if media_id.is_empty() || !media_id.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let is_video = img.get("video").is_some_and(|v| {
                    v.as_bool() == Some(true)
                        || v.as_i64() == Some(1)
                        || v.as_str() == Some("1")
                        || v.is_object()
                }) || img.get("type").and_then(Value::as_str)
                    .is_some_and(|v| v.eq_ignore_ascii_case("video"));

                if is_video {
                    let Some(video) = video_for_id(videos, &media_id) else {
                        continue;
                    };
                    let url = ["urlsrc", "url", "urlext", "h5url", "urlwm"]
                        .iter()
                        .find_map(|key| video.get(*key).and_then(Value::as_str))
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            video.pointer("/qualities/0/urls/0/url").and_then(Value::as_str)
                        });
                    let Some(url) = url.and_then(|raw| normalize_feed_media_url(raw).ok()) else {
                        continue;
                    };
                    let cover = video
                        .get("cover_urls")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                        .and_then(|raw| normalize_feed_media_url(raw).ok())
                        .or_else(|| cover_url(&media_id));
                    media.push(MediaItem {
                        kind: MediaKind::Video,
                        id: media_id,
                        url,
                        cover,
                    });
                } else if let Some(raw_url) = image_url(img, &media_id) {
                    if let Ok(url) = normalize_feed_media_url(&raw_url) {
                        media.push(MediaItem {
                            kind: MediaKind::Image,
                            id: media_id,
                            url,
                            cover: None,
                        });
                    }
                }
            }
        }

        if !media.is_empty() {
            let title = if text.is_empty() {
                format!("皮皮搞笑 · {id}")
            } else {
                text.chars().take(100).collect()
            };
            posts.push(ParsedPost {
                id,
                title,
                author,
                text,
                media,
            });
        }
    }

    if posts.is_empty() {
        return Err("推荐列表中暂时没有可播放的视频或图片".to_owned());
    }
    Ok(posts)
}

fn normalize_feed_media_url(raw: &str) -> Result<String, String> {
    let mut parsed = Url::parse(raw).map_err(|_| "媒体地址格式无效".to_owned())?;
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let trusted = host == "ippzone.com"
        || host.ends_with(".ippzone.com")
        || host == "pipigx.com"
        || host.ends_with(".pipigx.com")
        || host == "szsttkj.com"
        || host.ends_with(".szsttkj.com");
    if !matches!(parsed.scheme(), "http" | "https")
        || !trusted
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("拒绝不可信的媒体地址".to_owned());
    }
    if has_unsafe_remote_path(parsed.path()) {
        return Err("媒体地址路径不符合 Iris 安全规则".to_owned());
    }
    parsed.set_fragment(None);
    Ok(parsed.to_string())
}

#[cfg(test)]
mod tests {
    use super::{MediaKind, extract_post_identity, parse_share_response};
    use iris_plugin_sdk::serde_json::json;




    #[test]
    fn remote_media_urls_reject_iris_forbidden_path_encodings() {
        for path in [
            "/a/../b.mp4",
            "/a/%2e%2e/b.mp4",
            "/a%2fb.mp4",
            "/a%5cb.mp4",
            "/a%00b.mp4",
            "/a/%zz/b.mp4",
        ] {
            assert!(super::has_unsafe_remote_path(path), "{path}");
        }
        assert!(!super::has_unsafe_remote_path("/video/a%20b.mp4"));
    }

    #[test]
    fn source_text_sanitization_matches_iris_validation_and_utf8_budget() {
        let raw = "标题\u{202e}\u{0001}\n内容\r\t后续";
        assert_eq!(super::sanitize_source_text(raw, 64, false), "标题\n内容\t后续");
        assert_eq!(super::sanitize_source_text(raw, 64, true), "标题内容后续");
        assert_eq!(super::sanitize_source_text("中".repeat(20).as_str(), 10, true), "中中中");
    }

    #[test]
    fn media_urls_are_canonicalized_before_returning_them_to_iris() {
        let normalized = super::normalize_feed_media_url(
            "http://video03.szsttkj.com/video/a b.mp4#frame"
        ).unwrap();
        assert_eq!(normalized, "http://video03.szsttkj.com/video/a%20b.mp4");
        assert!(super::normalize_feed_media_url("https://attacker.example/a.mp4").is_err());
    }

    #[test]
    fn parses_recommend_feed_posts_with_video_and_images() {
        let data = json!({
            "ret": 1,
            "data": { "list": [
                {
                    "id": "905987639842",
                    "content": "一张图片",
                    "member": { "name": "皮友A" },
                    "imgs": [{
                        "id": "2540171207",
                        "video": 0,
                        "urls": {
                            "origin": { "urls": ["http://file.ippzone.com/img/view/id/2540171207/sz/src"] }
                        }
                    }],
                    "c_type": 1
                },
                {
                    "id": "906054757772",
                    "content": "一个视频",
                    "member": { "name": "皮友B" },
                    "imgs": [{ "id": "2540185755", "video": 1 }],
                    "videos": {
                        "2540185755": {
                            "url": "http://video03.szsttkj.com/video/test",
                            "urlsrc": "http://video03.szsttkj.com/video/test",
                            "cover_urls": ["http://file.ippzone.com/img/frame/id/2540185755"]
                        }
                    },
                    "c_type": 1
                },
                { "id": 123, "content": "纯文字帖子", "imgs": [], "c_type": 1 }
            ]}
        });
        let posts = super::parse_recommend_response(&data).unwrap();
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].media[0].kind, MediaKind::Image);
        assert_eq!(posts[1].media[0].kind, MediaKind::Video);
        assert_eq!(posts[1].media[0].url, "http://video03.szsttkj.com/video/test");
        assert_eq!(posts[1].author.as_deref(), Some("皮友B"));
    }

    #[test]
    fn rejects_untrusted_recommendation_media_hosts() {
        let data = json!({
            "data": { "list": [{
                "id": 123,
                "imgs": [{ "id": 456, "url": "https://attacker.example/video.mp4" }]
            }]}
        });
        assert!(super::parse_recommend_response(&data).is_err());
    }

    #[test]
    fn parses_the_real_pipi_spacey_share_link_even_with_clipboard_wrappers() {
        let url = "https://h5.ippzone.com/spacey/post/905870230587?zy_to=copy_link&share_count=1&m=7b4b8f51f7611342c100eebab2e45211&app=&type=post&did=bc0131d83ec3eceb&mid=8281720543066&pid=905870230587";
        assert_eq!(
            extract_post_identity(url).unwrap(),
            ("905870230587".to_owned(), Some("8281720543066".to_owned()))
        );
        assert_eq!(
            extract_post_identity(&format!("  \u{FEFF}<{url}>\u{200B}  ")).unwrap(),
            ("905870230587".to_owned(), Some("8281720543066".to_owned()))
        );
        assert_eq!(
            extract_post_identity(&format!("[{url}]({url})")).unwrap(),
            ("905870230587".to_owned(), Some("8281720543066".to_owned()))
        );
    }

    #[test]
    fn parses_old_and_new_share_urls() {
        assert_eq!(
            extract_post_identity("https://h5.ippzone.com/pp/post/123?pid=123&type=post").unwrap(),
            ("123".to_owned(), None)
        );
        assert_eq!(
            extract_post_identity("https://h5.ippzone.com/spacey/post/456?pid=456&mid=789").unwrap(),
            ("456".to_owned(), Some("789".to_owned()))
        );
        assert!(extract_post_identity("https://h5.ippzone.com/user/post/456?pid=456").is_err());
        assert!(extract_post_identity("https://h5.ippzone.com/pp/post/123?pid=456").is_err());
        assert!(extract_post_identity("https://h5.ippzone.com/not-a-post?pid=123").is_err());
        assert!(extract_post_identity("https://h5.ippzone.com/pp/post/123/extra?pid=123").is_err());
    }

    #[test]
    fn parses_video_post_and_uses_api_thumb_for_cover() {
        let data = json!({
            "data": { "post": {
                "id": 123,
                "content": "一个测试帖子",
                "user": { "name": "皮友" },
                "imgs": [{ "id": 9001, "video": 1 }],
                "videos": { "9001": {
                    "url": "https://alfile.ippzone.com/video/test.mp4",
                    "urlwm": "https://alfile.ippzone.com/video/watermark.mp4",
                    "thumb": 7001
                }}
            }}
        });
        let parsed = parse_share_response(&data, "123").unwrap();
        assert_eq!(parsed.media[0].kind, MediaKind::Video);
        assert!(parsed.media[0].url.ends_with("test.mp4"));
        assert_eq!(parsed.media[0].cover.as_deref(), Some("https://file.ippzone.com/img/frame/id/7001"));
        assert_eq!(parsed.author.as_deref(), Some("皮友"));
    }

    #[test]
    fn parses_video_array_response_and_direct_image_url() {
        let data = json!({
            "data": { "post": {
                "id": 123,
                "imgs": [
                    { "id": 9001, "video": true },
                    { "id": 9002, "url": "https://file.ippzone.com/images/9002.jpg" }
                ],
                "videos": [{ "id": 9001, "url": "https://cdn.ippzone.com/a.mp4" }]
            }}
        });
        let parsed = parse_share_response(&data, "123").unwrap();
        assert_eq!(parsed.media.len(), 2);
        assert_eq!(parsed.media[0].kind, MediaKind::Video);
        assert_eq!(parsed.media[1].url, "https://file.ippzone.com/images/9002.jpg");
    }

    #[test]
    fn parses_single_images_and_multi_image_albums() {
        let data = json!({
            "data": { "post": {
                "id": 321,
                "content": "图片图集",
                "member": { "name": "皮友" },
                "imgs": [
                    {
                        "id": 8001,
                        "urls": {
                            "origin": { "urls": ["https://file.ippzone.com/original/8001.jpg"] }
                        }
                    },
                    { "id": 8002 }
                ]
            }}
        });
        let parsed = parse_share_response(&data, "321").unwrap();
        assert_eq!(parsed.media.len(), 2);
        assert_eq!(parsed.media[0].kind, MediaKind::Image);
        assert_eq!(parsed.media[0].url, "https://file.ippzone.com/original/8001.jpg");
        assert_eq!(parsed.media[1].kind, MediaKind::Image);
        assert_eq!(parsed.media[1].url, "https://file.ippzone.com/img/view/id/8002");
    }

    #[test]
    fn surfaces_api_error_message() {
        let data = json!({ "code": 1, "msg": "帖子不存在" });
        assert_eq!(parse_share_response(&data, "123").unwrap_err(), "帖子不存在");
    }

    #[test]
    fn rejects_mismatched_post_id() {
        let data = json!({
            "data": { "post": {
                "id": 999,
                "imgs": [{ "id": 1, "video": 1 }],
                "videos": { "1": { "url": "https://cdn.ippzone.com/a.mp4" } }
            }}
        });
        assert!(parse_share_response(&data, "123").is_err());
    }
}
