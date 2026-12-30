//! Anonymous guest bootstrap and recommendation-feed request/page helpers.
use std::collections::BTreeSet;

use base64::{Engine as _, engine::general_purpose::STANDARD};

use iris_plugin_sdk::{
    api::{RemoteResource, SourceEntryKind},
    api::v2::source::{MediaDetails, SourceEntry, SourcePage},
    client::Host,
    serde_json::{Value, json},
};

use crate::parser::{MediaKind, ParsedPost};

pub const SOURCE_ID: &str = "recommend";
pub const API_BASE: &str = "https://api.ippzone.com";
pub const USER_AGENT: &str = "okhttp/3.12.2 Zuiyou_lite/2.99.425 (Android/35)";
pub const H_UA: &str = "Mozilla/5.0 (Linux; Android 14; K) AppleWebKit/537.36 Chrome/132.0.0.0 Mobile Safari/537.36";

#[derive(Clone, Debug)]
pub struct GuestIdentity {
    pub uuid: String,
    pub did: String,
    pub mid: u64,
    pub token: String,
    pub pw: String,
}

#[derive(Clone, Debug)]
pub struct PendingIdentity {
    pub uuid: String,
    pub did: String,
}

#[derive(Clone, Debug)]
pub struct FeedMedia {
    pub post_id: String,
    pub media_id: String,
    pub index: usize,
    pub url: String,
    pub cover: Option<String>,
    pub title: String,
    pub description: String,
    pub author: Option<String>,
    pub kind: MediaKind,
    pub referer: String,
}

pub fn random_uuid_and_did(host: &mut impl Host) -> Result<PendingIdentity, iris_plugin_sdk::api::v2::ErrorCode> {
    use iris_plugin_sdk::api::v2::ErrorCode;
    let mut bytes = [0u8; 32];
    host.random(&mut bytes)?;
    let uuid_bytes: [u8; 16] = bytes[..16].try_into().map_err(|_| ErrorCode::Internal)?;
    let uuid = format_uuid(uuid_bytes);
    let did_bytes: [u8; 16] = bytes[16..].try_into().map_err(|_| ErrorCode::Internal)?;
    let did = encode_16_byte_identifier(did_bytes);
    bytes.fill(0);
    Ok(PendingIdentity { uuid, did })
}

/// The app's recommendation session identifier is a java.util.UUID v4 string.
pub fn random_session_id(
    host: &mut impl Host,
) -> Result<String, iris_plugin_sdk::api::v2::ErrorCode> {
    let mut bytes = [0u8; 16];
    host.random(&mut bytes)?;
    Ok(format_uuid(bytes))
}

fn format_uuid(mut bytes: [u8; 16]) -> String {
    // Match java.util.UUID.randomUUID(): RFC 4122 version 4 and variant bits.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11],
        bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn encode_16_byte_identifier(bytes: [u8; 16]) -> String {
    STANDARD.encode(bytes)
}

/// Read Unix milliseconds from Iris' host clock.
/// SystemTime::now() is not available on wasm32-unknown-unknown and panics there.
pub fn timestamp_ms(host: &mut impl Host) -> Result<u64, iris_plugin_sdk::api::v2::ErrorCode> {
    Ok(host.clock(false)?.0)
}

pub fn guest_request_body(identity: &PendingIdentity, timestamp: u64) -> String {
    json!({
        "uuid": identity.uuid,
        "h_av": "5.99.425",
        "h_pipi": "2.99.425",
        "h_dt": 0,
        "h_os": 35,
        "h_app": "zuiyou_lite",
        "h_model": "Pixel 6",
        "youth_mode": 0,
        "h_did": identity.did,
        "h_nt": 1,
        "h_m": 0,
        "h_ch": "none",
        "h_ts": timestamp,
        "token": "",
        "h_abi": "arm64",
        "android_id": "0123456789abcdef"
    }).to_string()
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).or_else(|| value.pointer(&format!("/data/{key}")))
}

pub fn parse_guest_response(
    value: &Value,
    identity: PendingIdentity,
) -> Result<GuestIdentity, String> {
    if value.get("ret").and_then(Value::as_i64).is_some_and(|ret| ret != 1) {
        let message = value.get("msg")
            .and_then(Value::as_str)
            .map(|value| crate::parser::sanitize_source_text(value, 1024, false))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "游客注册失败".to_owned());
        return Err(message);
    }
    let mid_value = field(value, "mid").ok_or_else(|| "游客注册没有返回账号 ID".to_owned())?;
    let mid = mid_value
        .as_u64()
        .or_else(|| mid_value.as_str().and_then(|raw| raw.parse().ok()))
        .ok_or_else(|| "游客注册返回的账号 ID 无效".to_owned())?;
    let token = field(value, "token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "游客注册没有返回访问令牌".to_owned())?
        .to_owned();
    let pw = field(value, "pw")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    Ok(GuestIdentity {
        uuid: identity.uuid,
        did: identity.did,
        mid,
        token,
        pw,
    })
}

pub fn recommend_request_body(
    guest: &GuestIdentity,
    session_id: &str,
    direction: &str,
    timestamp: u64,
) -> String {
    json!({
        "filter": "all",
        "auto": 0,
        "tab": "推荐",
        "direction": direction,
        "c_types": [211, 213, 1, 2, 111, 101, 103, 104, 105, 215, 401, 501, 220, 27],
        "audio": 1,
        "buss_name": "global_rec",
        "h_ua": H_UA,
        "manufacturer": "Google",
        "scenes_type": 1,
        "output_volume": 0.5,
        "h_av": "5.99.425",
        "h_pipi": "2.99.425",
        "h_dt": 0,
        "h_os": 35,
        "h_app": "zuiyou_lite",
        "h_model": "Pixel 6",
        "youth_mode": 0,
        "h_did": guest.did,
        "h_nt": 1,
        "h_m": guest.mid,
        "h_ch": "none",
        "h_ts": timestamp,
        "token": guest.token,
        "h_abi": "arm64",
        "android_id": "0123456789abcdef",
        "session_id": session_id,
        "from_page": "other",
        "cur_page": "other"
    }).to_string()
}

/// Convert the Iris page cursor into an upstream direction and a fresh Iris cursor.
/// The upstream API only accepts "up"/"down", but Iris requires every next_page token
/// to be different from the cursor that produced the page.
pub fn recommend_page_request(cursor: Option<&str>) -> Result<(&'static str, String), &'static str> {
    match cursor {
        None => Ok(("up", "down:1".to_owned())),
        // Recover a view created by 0.9.4, which used the static "down" cursor.
        Some("down") => Ok(("down", "down:2".to_owned())),
        Some(value) => {
            let current = value
                .strip_prefix("down:")
                .and_then(|raw| raw.parse::<u32>().ok())
                .filter(|page| *page > 0)
                .ok_or("推荐页码游标无效")?;
            let next = current.checked_add(1).ok_or("推荐页码已超出范围")?;
            Ok(("down", format!("down:{next}")))
        }
    }
}

pub fn build_feed_page(
    posts: Vec<ParsedPost>,
    next_cursor: String,
) -> (SourcePage, Vec<(String, FeedMedia)>) {
    let mut entries = Vec::new();
    let mut cached = Vec::new();
    let mut seen_entry_ids = BTreeSet::new();

    for post in posts {
        let post_text = crate::parser::sanitize_source_text(&post.text, 512, false);
        let author = post.author.as_deref()
            .map(|value| crate::parser::sanitize_source_text(value, 512, true))
            .filter(|value| !value.is_empty());
        for (index, media) in post.media.iter().enumerate() {
            // Duplicate media IDs within one post represent repeated server data,
            // not separate items. Deduplicate before generating the index-based row ID.
            let media_key = format!("{}:{}", post.id, media.id);
            if !seen_entry_ids.insert(media_key) {
                continue;
            }
            let entry_id = format!("feed:{}:{}:{}", post.id, media.id, index);
            let kind = match media.kind {
                MediaKind::Video => SourceEntryKind::Video,
                MediaKind::Image => SourceEntryKind::Photo,
            };
            let label = match media.kind {
                MediaKind::Video => "视频",
                MediaKind::Image => "图片",
            };
            let title = if post_text.is_empty() {
                format!("{label} · {}", post.id)
            } else if post.media.len() == 1 {
                crate::parser::sanitize_source_text(&post_text, 900, true)
            } else {
                let excerpt = crate::parser::sanitize_source_text(&post_text, 700, true);
                format!("{} · {label} {}", excerpt, index + 1)
            };
            let referer = format!("https://h5.ippzone.com/pp/post/{}", post.id);
            let thumb_url = media.cover.as_deref().unwrap_or(&media.url);
            entries.push(SourceEntry {
                playback_id: None,
                details: Some(MediaDetails {
                    creator: author.clone(),
                    collection: None,
                    cover: None,
                    cover_revision: None,
                    unavailable_reason: None,
                }),
                id: entry_id.clone(),
                name: title.clone(),
                kind,
                size: None,
                modified_secs: None,
                duration: None,
                subtitle: author.clone(),
                variants: Vec::new(),
                thumbnail: Some(RemoteResource {
                    url: thumb_url.to_owned(),
                    headers: vec![("Referer".into(), referer.clone())],
                    origin_grant: None,
                }),
                badge: Some(label.to_owned()),
                description: (!post_text.is_empty()).then(|| post_text.clone()),
                watched_ratio: None,
                actions: Vec::new(),
                playable_folder: false,
            });
            cached.push((entry_id, FeedMedia {
                post_id: post.id.clone(),
                media_id: media.id.clone(),
                index,
                url: media.url.clone(),
                cover: media.cover.clone(),
                title,
                description: post_text.clone(),
                author: author.clone(),
                kind: media.kind,
                referer,
            }));
        }
    }

    let page = SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: SOURCE_ID.to_owned(),
        folder_id: None,
        parent_id: None,
        title: "皮皮搞笑 · 推荐".to_owned(),
        entries,
        // Pipi's recommendation endpoint advances using direction=down while
        // keeping the same session_id for the entire feed session.
        next_page: Some(next_cursor),
        authenticated: true,
        auth_hint: None,
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    };
    (page, cached)
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use super::{GuestIdentity, PendingIdentity, build_feed_page, guest_request_body, parse_guest_response, recommend_page_request, recommend_request_body};
    use crate::parser::{MediaItem, MediaKind, ParsedPost};
    use iris_plugin_sdk::{api::SourceEntryKind, serde_json::{self, json}};

    #[test]
    fn timestamp_uses_the_iris_host_unix_clock() {
        let mut host = iris_plugin_sdk::testing::MockHost::default();
        host.clock_ms = 1_798_500_123_456;
        assert_eq!(super::timestamp_ms(&mut host), Ok(1_798_500_123_456));
    }

    #[test]
    fn guest_bootstrap_and_feed_requests_include_native_metadata() {
        let pending = PendingIdentity {
            uuid: "b452b5d5-c090-4e8e-936a-0e00cc6a57cb".into(),
            did: "0123456789abcdef0123456789abcdef".into(),
        };
        let guest_body: serde_json::Value =
            serde_json::from_str(&guest_request_body(&pending, 1_798_448_396_791)).unwrap();
        assert_eq!(guest_body["uuid"], pending.uuid);
        assert_eq!(guest_body["h_did"], pending.did);
        assert_eq!(guest_body["h_abi"], "arm64");

        let guest = GuestIdentity {
            uuid: pending.uuid,
            did: pending.did,
            mid: 123456,
            token: "guest-token".into(),
            pw: "guest-pw".into(),
        };
        let feed_body: serde_json::Value = serde_json::from_str(
            &recommend_request_body(&guest, "feed-session", "up", 1_798_448_396_791)
        ).unwrap();
        assert_eq!(feed_body["direction"], "up");
        assert_eq!(feed_body["session_id"], "feed-session");
        assert_eq!(feed_body["h_m"], 123456);
        assert_eq!(feed_body["token"], "guest-token");
        assert_eq!(feed_body["h_did"], guest.did);
    }

    #[test]
    fn parses_guest_register_root_or_data_object() {
        for value in [
            json!({"ret":1,"mid":123,"token":"t","pw":"p"}),
            json!({"ret":1,"data":{"mid":123,"token":"t","pw":"p"}}),
        ] {
            let guest = parse_guest_response(
                &value,
                PendingIdentity { uuid:"u".into(), did:"d".into() }
            ).unwrap();
            assert_eq!(guest.mid, 123);
            assert_eq!(guest.token, "t");
            assert_eq!(guest.pw, "p");
        }
    }

    #[test]
    fn creates_playable_feed_entries_and_cache_keys() {
        let post = ParsedPost {
            id: "123".into(),
            title: "标题".into(),
            author: Some("皮友".into()),
            text: "视频和图片".into(),
            media: vec![
                MediaItem {
                    kind: MediaKind::Video,
                    id: "9001".into(),
                    url: "http://video03.szsttkj.com/video/test.mp4".into(),
                    cover: Some("http://file.ippzone.com/img/frame/id/9001".into()),
                },
                MediaItem {
                    kind: MediaKind::Image,
                    id: "9002".into(),
                    url: "http://file.ippzone.com/img/view/id/9002".into(),
                    cover: None,
                },
            ],
        };
        let (page, media) = build_feed_page(vec![post], "down:1".to_owned());
        assert_eq!(page.source_id, "recommend");
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.next_page.as_deref(), Some("down:1"));
        assert_eq!(page.entries[0].kind, SourceEntryKind::Video);
        assert_eq!(page.entries[1].kind, SourceEntryKind::Photo);
        assert_eq!(media[0].0, "feed:123:9001:0");
        assert_eq!(media[0].1.url, "http://video03.szsttkj.com/video/test.mp4");
    }

    #[test]
    fn recommendation_page_cursors_advance_and_never_repeat() {
        let (first_direction, first_cursor) = recommend_page_request(None).unwrap();
        assert_eq!(first_direction, "up");
        assert_eq!(first_cursor, "down:1");

        let (second_direction, second_cursor) =
            recommend_page_request(Some(&first_cursor)).unwrap();
        assert_eq!(second_direction, "down");
        assert_eq!(second_cursor, "down:2");

        let (third_direction, third_cursor) =
            recommend_page_request(Some(&second_cursor)).unwrap();
        assert_eq!(third_direction, "down");
        assert_eq!(third_cursor, "down:3");
        assert_ne!(first_cursor, second_cursor);
        assert_ne!(second_cursor, third_cursor);
    }

    #[test]
    fn recommendation_page_cursor_recovers_legacy_static_down_token() {
        assert_eq!(
            recommend_page_request(Some("down")).unwrap(),
            ("down", "down:2".to_owned())
        );
    }

    #[test]
    fn recommendation_page_cursor_rejects_invalid_tokens() {
        for cursor in ["", "up", "down:0", "down:abc", "down:-1"] {
            assert!(recommend_page_request(Some(cursor)).is_err(), "{cursor}");
        }
    }


    #[test]
    fn feed_page_sanitizes_untrusted_text_and_bounds_descriptions() {
        let long_text = format!("{}\u{202e}\u{0001}", "搞笑".repeat(400));
        let post = ParsedPost {
            id: "123".into(),
            title: "标题".into(),
            author: Some("作者\u{202e}\u{0001}".into()),
            text: long_text,
            media: vec![MediaItem {
                kind: MediaKind::Video,
                id: "9001".into(),
                url: "https://video03.szsttkj.com/a.mp4".into(),
                cover: None,
            }],
        };
        let (page, cached) = build_feed_page(vec![post], "down:1".to_owned());
        let entry = &page.entries[0];
        assert!(entry.description.as_ref().unwrap().len() <= 512);
        assert!(!entry.description.as_ref().unwrap().contains('\u{202e}'));
        assert_eq!(entry.subtitle.as_deref(), Some("作者"));
        assert_eq!(entry.details.as_ref().unwrap().creator.as_deref(), Some("作者"));
        assert!(!entry.name.contains('\u{202e}'));
        assert_eq!(cached[0].1.author.as_deref(), Some("作者"));
    }

    #[test]
    fn duplicate_feed_entry_ids_are_removed_before_page_validation() {
        let post = ParsedPost {
            id: "123".into(),
            title: "标题".into(),
            author: None,
            text: "内容".into(),
            media: vec![
                MediaItem { kind: MediaKind::Video, id: "9001".into(), url: "https://video03.szsttkj.com/a.mp4".into(), cover: None },
                MediaItem { kind: MediaKind::Video, id: "9001".into(), url: "https://video03.szsttkj.com/a.mp4".into(), cover: None },
            ],
        };
        let (page, cached) = build_feed_page(vec![post], "down:1".to_owned());
        assert_eq!(page.entries.len(), 1);
        assert_eq!(cached.len(), 1);
    }

    #[test]
    fn session_id_matches_java_uuid_v4_format() {
        assert_eq!(
            super::format_uuid([0u8; 16]),
            "00000000-0000-4000-8000-000000000000"
        );
    }

    #[test]
    fn device_id_uses_android_base64_no_wrap_format() {
        let bytes = [0x42u8; 16];
        let encoded = super::encode_16_byte_identifier(bytes);
        assert_eq!(encoded.len(), 24);
        assert!(encoded.ends_with("=="));
        let decoded = super::STANDARD.decode(encoded).unwrap();
        assert_eq!(decoded.as_slice(), &bytes[..]);
    }

}
