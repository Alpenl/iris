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

pub fn extract_post_identity(shared_url: &str) -> Result<(String, Option<String>), String> {
    let parsed = Url::parse(shared_url).map_err(|_| "分享链接格式无效".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") { return Err("分享链接协议无效".to_owned()); }
    let host = parsed.host_str().ok_or_else(|| "分享链接缺少域名".to_owned())?;
    if !(host == "ippzone.com"
        || host.ends_with(".ippzone.com")
        || host == "pipigx.com"
        || host.ends_with(".pipigx.com"))
    {
        return Err("这不是皮皮搞笑分享链接".to_owned());
    }

    let query_pid = parsed.query_pairs().find_map(|(k, v)| {
        (k == "pid" && v.chars().all(|c| c.is_ascii_digit())).then(|| v.into_owned())
    });
    let path_pid = parsed
        .path_segments()
        .and_then(|parts| {
            let parts: Vec<_> = parts.collect();
            let pos = parts.iter().position(|p| *p == "post")?;
            parts.get(pos + 1).map(|s| (*s).to_owned())
        })
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
    let pid = query_pid.or(path_pid).ok_or_else(|| "分享链接中找不到帖子 ID".to_owned())?;

    let mid = parsed.query_pairs().find_map(|(k, v)| {
        (k == "mid" && v.chars().all(|c| c.is_ascii_digit())).then(|| v.into_owned())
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
        .unwrap_or("")
        .trim()
        .to_owned();
    let author = post
        .pointer("/member/name")
        .or_else(|| post.pointer("/member/nickName"))
        .or_else(|| post.pointer("/user/name"))
        .or_else(|| post.pointer("/user/nickname"))
        .or_else(|| post.pointer("/author/name"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let title = if text.is_empty() {
        format!("皮皮搞笑 · {requested_pid}")
    } else {
        text.chars().take(100).collect()
    };

    let imgs = post.get("imgs").and_then(Value::as_array).cloned().unwrap_or_default();
    let videos = post.get("videos");
    let mut media = Vec::new();

    for img in &imgs {
        let id = img.get("id").map(value_as_id).unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let is_video = img.get("video").is_some_and(|v| {
            v.as_bool() == Some(true) || v.as_i64() == Some(1) || v.as_str() == Some("1")
        });

        if is_video {
            let video = videos
                .and_then(|v| v.get(&id))
                .ok_or_else(|| "帖子标记为视频，但视频数据缺失".to_owned())?;
            let url = ["url", "urlsrc", "urlext", "h5url", "urlwm"]
                .iter()
                .find_map(|key| video.get(*key).and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "帖子中没有可用的视频地址".to_owned())?;
            validate_media_url(url)?;
            let cover = cover_url(&id);
            media.push(MediaItem {
                kind: MediaKind::Video,
                id,
                url: url.to_owned(),
                cover,
            });
        } else if let Some(url) = image_url(img, &id) {
            if validate_media_url(&url).is_ok() {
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

fn api_error(raw: &Value) -> Option<String> {
    raw.get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| raw.pointer("/data/message").and_then(Value::as_str).map(str::to_owned))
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
            {
                return Some(url.to_owned());
            }
        }
    }
    Some(format!("https://file.ippzone.com/img/view/id/{id}"))
}

fn cover_url(id: &str) -> Option<String> {
    Some(format!("https://file.ippzone.com/img/frame/id/{id}"))
}

fn validate_media_url(raw: &str) -> Result<(), String> {
    let parsed = Url::parse(raw).map_err(|_| "媒体地址格式无效".to_owned())?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("拒绝不安全的媒体地址".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{MediaKind, extract_post_identity, parse_share_response};
    use iris_plugin_sdk::serde_json::json;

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
    }

    #[test]
    fn parses_video_post_and_prefers_clean_video_url() {
        let data = json!({
            "data": { "post": {
                "id": 123,
                "content": "一个测试帖子",
                "user": { "name": "皮友" },
                "imgs": [{ "id": 9001, "video": 1 }],
                "videos": { "9001": {
                    "url": "https://alfile.ippzone.com/video/test.mp4",
                    "urlwm": "https://alfile.ippzone.com/video/watermark.mp4"
                }}
            }}
        });
        let parsed = parse_share_response(&data, "123").unwrap();
        assert_eq!(parsed.media[0].kind, MediaKind::Video);
        assert!(parsed.media[0].url.ends_with("test.mp4"));
        assert_eq!(parsed.author.as_deref(), Some("皮友"));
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
