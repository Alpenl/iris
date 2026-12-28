//! Anonymous recommendation-feed parser for the Pipi Gaoxiao Android API.
use iris_plugin_sdk::{
    api::{RemoteResource, SourceEntryKind, v2::source::{SourceEntry, SourcePage}},
    serde_json::Value,
};

use crate::parser::{self, MediaKind};

pub const RECOMMEND_SOURCE_ID: &str = "recommend";
pub const TOPICS_FOLDER_ID: &str = "topics";
/// Public member profile request; Android sends mid, c_types, pid and scenes_type=8.
pub fn user_profile_request(member_id: &str, source_post_id: &str) -> String {
    iris_plugin_sdk::serde_json::json!({
        "mid": member_id.parse::<u64>().unwrap_or(0),
        "c_types": [1, 2, 101, 103, 104, 107, 108, 111],
        "pid": source_post_id.parse::<u64>().unwrap_or(0),
        "scenes_type": 8
    }).to_string()
}

/// Public user-post feed. The t value is the numeric continuation from PostListInfo.time.
pub fn user_posts_request(member_id: &str, cursor: Option<&str>) -> String {
    iris_plugin_sdk::serde_json::json!({
        "mid": member_id.parse::<u64>().unwrap_or(0),
        "t": cursor.and_then(|value| value.parse::<u64>().ok()).unwrap_or(0),
        "c_types": [1, 2, 111, 101, 103, 104, 107, 108],
        "tag_type": 0,
        "scenes_type": 4
    }).to_string()
}


pub fn topics_request(cursor: Option<&str>) -> String {
    iris_plugin_sdk::serde_json::json!({
        "next_cb": cursor.unwrap_or("")
    }).to_string()
}

pub fn topic_posts_request(topic_id: &str, cursor: Option<&str>) -> String {
    iris_plugin_sdk::serde_json::json!({
        "tid": topic_id.parse::<u64>().unwrap_or(0),
        "next_cb": cursor.unwrap_or(""),
        "folder_id": 0,
        "c_types": [1, 2, 111, 101, 103, 104, 107, 108],
        "pid": 0,
        "scenes_type": 2
    }).to_string()
}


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

pub fn recommend_request(cursor: Option<&str>, session_id: &str) -> String {
    // Mirrors RecommendListModel.N -> PostListService.loadRecommend.
    // The default Android NavigatorTag is ename="all", name="推荐".
    let direction = if cursor.is_some() { "down" } else { "up" };
    iris_plugin_sdk::serde_json::json!({
        "audio": false,
        "filter": "all",
        "auto": 0,
        "tab": "推荐",
        "direction": direction,
        "session_id": session_id,
        "c_types": [211, 213, 1, 2, 111, 101, 103, 104, 105, 215, 401, 501, 27],
        "mode": "youth",
        "buss_name": "global_rec",
        "scenes_type": 10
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

    // Expose the public topic square once at the top of the first feed page.
    if cursor.is_none() {
        entries.insert(0, topic_square_entry());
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


/// Parse the public member profile returned by /user/profile.
pub fn parse_user_profile_page(
    raw: &Value,
    member_id: &str,
    folder_id: &str,
) -> Result<SourcePage, String> {
    check_api_code(raw, "用户主页")?;
    let data = raw.get("data").unwrap_or(raw);
    let profile = data.get("profile")
        .or_else(|| data.get("memberDetail"))
        .or_else(|| data.get("member_detail"))
        .unwrap_or(data);
    let member = profile.get("memberInfoBean")
        .or_else(|| profile.get("member_info"))
        .or_else(|| profile.get("member"))
        .unwrap_or(profile);

    let nickname = first_text(member, &["nickName", "nick_name", "nickname", "name"]);
    let nickname = if nickname.is_empty() { format!("用户 {member_id}") } else { nickname };
    let avatar = member.get("avatarId")
        .or_else(|| member.get("avatar_id"))
        .and_then(|value| value.as_u64())
        .filter(|id| *id > 0)
        .map(|id| RemoteResource {
            url: format!("https://file.ippzone.com/account/avatar/id/{id}"),
            headers: vec![("Referer".into(), "https://h5.ippzone.com/".into())],
            origin_grant: None,
        });
    let signature = first_text(member, &["userSign", "user_sign", "signature", "intro"]);
    let gender = match member.get("gender").and_then(Value::as_i64) {
        Some(1) => Some("男"),
        Some(2) => Some("女"),
        _ => None,
    };
    let fans = number_text(member.get("fansCount").or_else(|| member.get("fans_count")));
    let follows = number_text(member.get("followCount").or_else(|| member.get("follow_count")));
    let likes = number_text(member.get("likeCount").or_else(|| member.get("like_count")));
    let mut summary = Vec::new();
    if let Some(value) = gender { summary.push(value.to_owned()); }
    if let Some(value) = fans { summary.push(format!("{value} 粉丝")); }
    if let Some(value) = follows { summary.push(format!("{value} 关注")); }
    if let Some(value) = likes { summary.push(format!("{value} 获赞")); }
    if !signature.is_empty() { summary.push(clip(&signature, 120)); }

    // MemberDetailJson contains topicInfoBeanList and tagBeanList; topic cards
    // expose topicID/topicName and UserTagBean exposes a text field in the APK.
    let mut user_tags = Vec::new();
    if let Some(tags) = profile.get("tagBeanList").or_else(|| profile.get("tag_bean_list")).and_then(Value::as_array) {
        for tag in tags.iter().take(12) {
            let label = first_text(tag, &["text", "name", "tagName"]);
            if !label.is_empty() { user_tags.push(clip(&label, 32)); }
        }
    }
    if let Some(tags) = member.get("userTagList").or_else(|| member.get("user_tag_list")).and_then(Value::as_array) {
        for tag in tags.iter().take(12) {
            let label = first_text(tag, &["text", "name", "tagName"]);
            let label = clip(&label, 32);
            if !label.is_empty() && !user_tags.contains(&label) {
                user_tags.push(label);
            }
        }
    }
    if !user_tags.is_empty() {
        summary.push(format!("标签：{}", user_tags.join("、")));
    }

    let posts_folder = format!("userposts:{member_id}");
    let mut entries = vec![SourceEntry {
        playback_id: None,
        details: None,
        id: posts_folder,
        name: "公开帖子".to_owned(),
        kind: SourceEntryKind::Folder,
        size: None,
        modified_secs: None,
        duration: None,
        subtitle: Some("查看该用户发布的帖子".to_owned()),
        variants: Vec::new(),
        thumbnail: avatar,
        badge: Some("帖子".to_owned()),
        description: Some("仅显示公开可访问内容。".to_owned()),
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    }];

    if let Some(topics) = profile.get("topicInfoBeanList")
        .or_else(|| profile.get("topic_info_bean_list"))
        .and_then(Value::as_array)
    {
        for topic in topics.iter().take(30) {
            if let Some(entry) = parse_topic_card(topic) {
                entries.push(entry);
            }
        }
    }

    let inline_posts = profile.pointer("/postListInfo/postList")
        .or_else(|| profile.pointer("/post_list_info/post_list"))
        .or_else(|| profile.get("postList").or_else(|| profile.get("posts")))
        .and_then(Value::as_array);
    if let Some(posts) = inline_posts {
        for item in posts.iter().take(20) {
            let card = item.get("post").or_else(|| item.get("data")).unwrap_or(item);
            if let Some(entry) = parse_post_card(card) {
                entries.push(entry);
            }
        }
    }

    Ok(SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: RECOMMEND_SOURCE_ID.to_owned(),
        folder_id: Some(folder_id.to_owned()),
        parent_id: None,
        title: format!("{nickname} 的主页"),
        entries,
        next_page: None,
        authenticated: false,
        auth_hint: Some(if summary.is_empty() {
            "匿名查看公开主页资料。".to_owned()
        } else {
            format!("公开资料：{}", summary.join(" · "))
        }),
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    })
}

/// Parse a user's public post list returned by /user/posts.
pub fn parse_user_posts_page(
    raw: &Value,
    member_id: &str,
    folder_id: &str,
) -> Result<SourcePage, String> {
    check_api_code(raw, "用户帖子")?;
    let data = raw.get("data").unwrap_or(raw);
    let list_info = data.get("postListInfo")
        .or_else(|| data.get("post_list_info"))
        .unwrap_or(data);
    let posts = list_info.get("postList")
        .or_else(|| list_info.get("post_list"))
        .or_else(|| list_info.get("jsonArray"))
        .or_else(|| list_info.get("list"))
        .or_else(|| data.get("jsonArray"))
        .or_else(|| data.get("list"))
        .or_else(|| data.get("posts"))
        .and_then(Value::as_array)
        .ok_or_else(|| "用户帖子接口返回的数据结构暂未识别（缺少帖子列表）".to_owned())?;

    let entries = posts.iter().take(60).filter_map(|item| {
        let card = item.get("post").or_else(|| item.get("data")).unwrap_or(item);
        parse_post_card(card)
    }).collect();

    let more = list_info.get("more")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| data.get("more").and_then(Value::as_i64).unwrap_or(0));
    let time = list_info.get("time")
        .or_else(|| list_info.get("next_t"))
        .or_else(|| data.get("time"))
        .or_else(|| data.get("next_t"))
        .and_then(|value| value.as_u64().map(|n| n.to_string()).or_else(|| value.as_str().map(str::to_owned)))
        .filter(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()));
    let next_page = if more > 0 { time } else { None };

    Ok(SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: RECOMMEND_SOURCE_ID.to_owned(),
        folder_id: Some(folder_id.to_owned()),
        parent_id: None,
        title: format!("用户 {member_id} · 公开帖子"),
        entries,
        next_page,
        authenticated: false,
        auth_hint: Some("匿名浏览该用户公开发布的帖子。".to_owned()),
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    })
}

/// Parse the public topic-square response from /topic/tab_square.
pub fn parse_topics_page(raw: &Value, folder_id: &str) -> Result<SourcePage, String> {
    check_api_code(raw, "话题广场")?;
    let data = raw.get("data").unwrap_or(raw);
    let topics = data.get("list")
        .or_else(|| data.get("topics"))
        .or_else(|| data.get("topic_list"))
        .or_else(|| data.get("topicList"))
        .or_else(|| data.get("jsonArray"))
        .and_then(Value::as_array)
        .ok_or_else(|| "话题广场返回的数据结构暂未识别（缺少话题列表）".to_owned())?;

    let entries = topics.iter().take(80).filter_map(parse_topic_card).collect();
    let next_page = next_cursor(data);
    Ok(SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: RECOMMEND_SOURCE_ID.to_owned(),
        folder_id: Some(folder_id.to_owned()),
        parent_id: None,
        title: "皮皮搞笑 · 话题广场".to_owned(),
        entries,
        next_page,
        authenticated: false,
        auth_hint: Some("匿名浏览公开话题；关注和发帖功能暂未启用。".to_owned()),
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    })
}

/// Parse a topic's public posts from /topic/posts_list.
pub fn parse_topic_posts_page(
    raw: &Value,
    topic_id: &str,
    folder_id: &str,
) -> Result<SourcePage, String> {
    check_api_code(raw, "话题帖子")?;
    let data = raw.get("data").unwrap_or(raw);
    let posts = data.get("jsonArray")
        .or_else(|| data.get("posts"))
        .or_else(|| data.get("list"))
        .or_else(|| data.get("post_list"))
        .and_then(Value::as_array)
        .ok_or_else(|| "话题帖子返回的数据结构暂未识别（缺少帖子列表）".to_owned())?;
    let entries = posts.iter().take(60).filter_map(parse_post_card).collect();
    Ok(SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: RECOMMEND_SOURCE_ID.to_owned(),
        folder_id: Some(folder_id.to_owned()),
        parent_id: None,
        title: format!("话题 {topic_id}"),
        entries,
        next_page: next_cursor(data),
        authenticated: false,
        auth_hint: Some("匿名浏览该话题下的公开帖子。".to_owned()),
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    })
}

fn topic_square_entry() -> SourceEntry {
    SourceEntry {
        playback_id: None,
        details: None,
        id: TOPICS_FOLDER_ID.to_owned(),
        name: "话题广场".to_owned(),
        kind: SourceEntryKind::Folder,
        size: None,
        modified_secs: None,
        duration: None,
        subtitle: Some("发现公开话题".to_owned()),
        variants: Vec::new(),
        thumbnail: None,
        badge: Some("话题".to_owned()),
        description: Some("浏览话题并查看话题下的公开帖子。".to_owned()),
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    }
}

fn parse_topic_card(card: &Value) -> Option<SourceEntry> {
    let id = first_id(card, &["id", "tid", "topicID", "topicId", "topic_id"])?;
    let name = first_text(card, &["topicName", "topic_name", "tName", "name", "title"]);
    if name.is_empty() {
        return None;
    }
    let description = first_text(card, &["description", "intro", "content", "desc"]);
    Some(SourceEntry {
        playback_id: None,
        details: None,
        id: format!("topic:{id}"),
        name: clip(&name, 100),
        kind: SourceEntryKind::Folder,
        size: None,
        modified_secs: None,
        duration: None,
        subtitle: Some(if description.is_empty() { "打开查看话题帖子".to_owned() } else { clip(&description, 100) }),
        variants: Vec::new(),
        thumbnail: None,
        badge: Some("话题".to_owned()),
        description: (!description.is_empty()).then_some(description),
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    })
}

fn check_api_code(raw: &Value, label: &str) -> Result<(), String> {
    let code = raw.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code == 0 {
        return Ok(());
    }
    let message = raw.get("message")
        .or_else(|| raw.pointer("/data/message"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("接口暂时无法返回内容");
    Err(format!("{label}接口错误：{message}（接口代码 {code}）"))
}

fn next_cursor(data: &Value) -> Option<String> {
    data.get("next_cb")
        .or_else(|| data.get("nextCB"))
        .or_else(|| data.get("nextCb"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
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

    let member_id = folder_mid(folder_id);
    if !member_id.is_empty() && member_id.bytes().all(|b| b.is_ascii_digit()) {
        entries.push(SourceEntry {
            playback_id: None,
            details: None,
            id: format!("user:{member_id}:{}", post.id),
            name: "作者主页".to_owned(),
            kind: SourceEntryKind::Folder,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle: post.author.clone(),
            variants: Vec::new(),
            thumbnail: None,
            badge: Some("作者".to_owned()),
            description: Some("查看作者公开资料和发布的帖子。".to_owned()),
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

    let imgs = card.get("imgs")
        .or_else(|| card.get("images"))
        .and_then(Value::as_array);
    let videos = card.get("videos")
        .or_else(|| card.get("videoJsons"))
        .or_else(|| card.get("video_jsons"))
        .and_then(Value::as_object);
    let is_video = videos.is_some_and(|v| !v.is_empty())
        || imgs.is_some_and(|list| list.iter().any(|img| {
            img.get("video").is_some_and(|v| {
                v.as_bool() == Some(true) || v.as_i64() == Some(1) || v.as_str() == Some("1")
            })
            || img.get("videoStatus").and_then(Value::as_i64).is_some_and(|value| value != 0)
            || img.get("mp4Id").and_then(Value::as_u64).is_some_and(|value| value != 0)
            || img.get("videoBean").is_some_and(|value| !value.is_null())
        }));
    let has_images = imgs.is_some_and(|v| !v.is_empty());
    // A post opens as a detail folder. The nested page exposes its media assets
    // and a separate comments folder, so the feed remains browsable without login.
    let kind = SourceEntryKind::Folder;

    let video_thumb_id = videos.and_then(|items| {
        items.values().find_map(|video| first_id(video, &["thumbId", "thumb_id"]))
    });
    let image_thumb_id = imgs.and_then(|list| {
        list.first().and_then(|img| first_id(img, &["id", "image_id", "img_id"]))
    });
    let thumbnail = video_thumb_id.or(image_thumb_id).map(|image_id| RemoteResource {
        url: format!("https://file.ippzone.com/img/view/id/{image_id}"),
        headers: vec![("Referer".into(), "https://h5.ippzone.com/".into())],
        origin_grant: None,
    });

    let likes = number_text(card.get("upCount")
        .or_else(|| card.get("likeCount"))
        .or_else(|| card.get("likes"))
        .or_else(|| card.get("up")));
    let comments = number_text(card.get("reviewCount")
        .or_else(|| card.get("reviews"))
        .or_else(|| card.get("review_count")));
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
    use super::{
        parse_post_detail_page, parse_recommend_page, parse_search_page, parse_topics_page,
        parse_topic_posts_page, parse_user_profile_page, parse_user_posts_page,
        recommend_request, search_request, topic_posts_request, topics_request,
        user_profile_request, user_posts_request, TOPICS_FOLDER_ID,
    };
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
        assert_eq!(page.entries.len(), 4);
        assert_eq!(page.entries[0].id, "asset:123:42:9001:0");
        assert_eq!(page.entries[1].id, "asset:123:42:9002:1");
        assert_eq!(page.entries[0].kind, SourceEntryKind::Photo);
        assert_eq!(page.entries[1].kind, SourceEntryKind::Video);
        assert_eq!(page.entries[0].subtitle.as_deref(), Some("皮友"));
        assert_eq!(page.entries[2].id, "user:42:123");
        assert_eq!(page.entries[2].name, "作者主页");
        assert_eq!(page.entries[2].kind, SourceEntryKind::Folder);
        assert_eq!(page.entries[3].id, "comments:123:42");
        assert_eq!(page.entries[3].kind, SourceEntryKind::Folder);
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
    fn parses_android_post_data_bean_field_names() {
        let raw = json!({
            "code": 0,
            "data": {
                "list": [{
                    "postId": 321,
                    "content": "真实字段的帖子",
                    "mid": 42,
                    "member": { "id": 42, "nickName": "安卓皮友" },
                    "images": [{
                        "id": 8001,
                        "videoStatus": 1,
                        "mp4Id": 9001
                    }],
                    "videoJsons": {
                        "8001": {
                            "url": "https://cdn.example/video.mp4",
                            "thumbId": 8500
                        }
                    },
                    "upCount": 23,
                    "reviewCount": 7,
                    "viewNumber": 456
                }]
            }
        });
        let page = parse_search_page(&raw, "真实字段").unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].id, "post:321:42");
        assert_eq!(page.entries[0].name, "真实字段的帖子");
        assert_eq!(page.entries[0].badge.as_deref(), Some("视频"));
        assert!(page.entries[0].subtitle.as_deref().unwrap().contains("23 赞"));
        assert!(page.entries[0].subtitle.as_deref().unwrap().contains("7 评论"));
        assert!(page.entries[0].subtitle.as_deref().unwrap().contains("456 浏览"));
        assert_eq!(
            page.entries[0].thumbnail.as_ref().map(|resource| resource.url.as_str()),
            Some("https://file.ippzone.com/img/view/id/8500")
        );
    }

    #[test]
    fn builds_android_home_recommend_request() {
        let initial = recommend_request(None, "00000000-0000-4000-8000-000000000001");
        let value: serde_json::Value = serde_json::from_str(&initial).unwrap();
        assert_eq!(value["filter"], "all");
        assert_eq!(value["direction"], "up");
        assert_eq!(value["tab"], "推荐");
        assert_eq!(value["session_id"], "00000000-0000-4000-8000-000000000001");
        assert_eq!(value["scenes_type"], 10);
        assert_eq!(value["audio"], false);
        assert_eq!(value["c_types"][0], 211);
        assert_eq!(value["c_types"][2], 1);
        assert_eq!(value["c_types"][12], 27);
        assert_eq!(value["mode"], "youth");
        let next = recommend_request(Some("opaque-cursor"), "00000000-0000-4000-8000-000000000001");
        let value: serde_json::Value = serde_json::from_str(&next).unwrap();
        assert_eq!(value["direction"], "down");
        assert_eq!(value["session_id"], "00000000-0000-4000-8000-000000000001");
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
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].id, TOPICS_FOLDER_ID);
        assert_eq!(page.entries[0].name, "话题广场");
        assert_eq!(page.entries[0].kind, iris_plugin_sdk::api::SourceEntryKind::Folder);
        assert_eq!(page.entries[1].id, "post:123:42");
        assert_eq!(page.entries[1].name, "测试推荐帖子");
        assert_eq!(page.next_page.as_deref(), Some("down:opaque-cursor"));
        assert_eq!(page.entries[1].kind, iris_plugin_sdk::api::SourceEntryKind::Folder);
    }

    #[test]
    fn builds_user_profile_and_public_posts_requests() {
        let profile = user_profile_request("42", "123");
        let value: serde_json::Value = serde_json::from_str(&profile).unwrap();
        assert_eq!(value["mid"], 42);
        assert_eq!(value["pid"], 123);
        assert_eq!(value["scenes_type"], 8);
        assert_eq!(value["c_types"][0], 1);
        assert_eq!(value["c_types"][7], 111);

        let first = user_posts_request("42", None);
        let value: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(value["mid"], 42);
        assert_eq!(value["t"], 0);
        assert_eq!(value["tag_type"], 0);
        assert_eq!(value["scenes_type"], 4);
        assert_eq!(value["c_types"][2], 111);

        let next = user_posts_request("42", Some("1700000000"));
        let value: serde_json::Value = serde_json::from_str(&next).unwrap();
        assert_eq!(value["t"], 1_700_000_000);
    }

    #[test]
    fn parses_public_user_profile_and_user_posts() {
        let profile = json!({
            "code": 0,
            "data": {
                "memberInfoBean": {
                    "id": 42,
                    "nickName": "皮友甲",
                    "avatarId": 123456,
                    "gender": 1,
                    "userTagList": [{ "text": "摄影" }, { "text": "旅行" }],
                    "fansCount": 12000,
                    "followCount": 33,
                    "likeCount": 456,
                    "userSign": "分享日常"
                },
                "tagBeanList": [
                    { "text": "摄影" },
                    { "text": "日常" }
                ],
                "topicInfoBeanList": [
                    { "topicID": 777, "topicName": "猫猫日常" }
                ],
                "postListInfo": { "total": 88 }
            }
        });
        let page = parse_user_profile_page(&profile, "42", "user:42:123").unwrap();
        assert_eq!(page.title, "皮友甲 的主页");
        assert!(page.auth_hint.as_deref().unwrap().contains("1.2万 粉丝"));
        assert_eq!(page.entries[0].id, "userposts:42");
        assert_eq!(
            page.entries[0].thumbnail.as_ref().map(|resource| resource.url.as_str()),
            Some("https://file.ippzone.com/account/avatar/id/123456")
        );
        assert!(page.auth_hint.as_deref().unwrap().contains("标签：摄影、日常、旅行"));
        assert_eq!(page.entries[1].id, "topic:777");
        assert_eq!(page.entries[1].name, "猫猫日常");

        let posts = json!({
            "code": 0,
            "data": {
                "postListInfo": {
                    "postList": [{
                        "id": 123,
                        "mid": 42,
                        "content": "用户公开帖子",
                        "member": { "id": 42, "nick_name": "皮友甲" },
                        "imgs": [],
                        "videos": {}
                    }],
                    "more": 1,
                    "time": 1700000000
                }
            }
        });
        let page = parse_user_posts_page(&posts, "42", "userposts:42").unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].id, "post:123:42");
        assert_eq!(page.next_page.as_deref(), Some("1700000000"));
    }

    #[test]
    fn builds_topic_square_and_topic_posts_requests() {
        let first = topics_request(None);
        let value: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(value["next_cb"], "");

        let next = topics_request(Some("topic-cursor"));
        let value: serde_json::Value = serde_json::from_str(&next).unwrap();
        assert_eq!(value["next_cb"], "topic-cursor");

        let posts = topic_posts_request("777", Some("post-cursor"));
        let value: serde_json::Value = serde_json::from_str(&posts).unwrap();
        assert_eq!(value["tid"], 777);
        assert_eq!(value["next_cb"], "post-cursor");
        assert_eq!(value["folder_id"], 0);
        assert_eq!(value["pid"], 0);
        assert_eq!(value["scenes_type"], 2);
        assert_eq!(value["c_types"][0], 1);
        assert_eq!(value["c_types"][2], 111);
    }

    #[test]
    fn parses_topics_and_their_post_feed() {
        let topics = json!({
            "code": 0,
            "data": {
                "list": [{
                    "tid": 777,
                    "topicName": "猫猫日常",
                    "description": "分享可爱的猫咪"
                }],
                "next_cb": "topic-next"
            }
        });
        let page = parse_topics_page(&topics, "topics").unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].id, "topic:777");
        assert_eq!(page.entries[0].name, "猫猫日常");
        assert_eq!(page.next_page.as_deref(), Some("topic-next"));

        let posts = json!({
            "code": 0,
            "data": {
                "list": [{
                    "id": 123,
                    "mid": 42,
                    "content": "猫咪帖子",
                    "member": { "id": 42, "nick_name": "皮友" },
                    "imgs": [],
                    "videos": {}
                }],
                "next_cb": "post-next"
            }
        });
        let page = parse_topic_posts_page(&posts, "777", "topic:777").unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].id, "post:123:42");
        assert_eq!(page.next_page.as_deref(), Some("post-next"));
    }

    #[test]
    fn reports_unrecognized_feed_envelope_instead_of_returning_empty_success() {
        let raw = json!({ "code": 0, "data": { "unexpected": [] } });
        assert!(parse_recommend_page(&raw, None).is_err());
    }
}
