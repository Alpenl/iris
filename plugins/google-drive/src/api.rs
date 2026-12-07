//! Pure Google Drive REST API v3 URL/query builders, JSON response models,
//! two-tier media classification, sidecar subtitle matching, and error translation.

use std::cmp::Ordering;
use std::path::Path;

use iris_plugin_sdk::{
    api::{
        RemoteResource, SourceEntryKind,
        v2::{
            ErrorCode,
            source::{BreadcrumbItem, SourceEntry},
            stream::Attachment,
        },
    },
    source::SourceEntryBuilder,
};
use serde::Deserialize;
use url::Url;

use crate::config::RootPreference;

pub const DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
pub const OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const OAUTH_DEVICE_URL: &str = "https://oauth2.googleapis.com/device/code";

pub const SCOPE_DRIVE_READONLY: &str = "https://www.googleapis.com/auth/drive.readonly";
pub const SCOPE_DRIVE_FILE: &str = "https://www.googleapis.com/auth/drive.file";

pub const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
pub const SHORTCUT_MIME: &str = "application/vnd.google-apps.shortcut";
pub const WORKSPACE_MIME_PREFIX: &str = "application/vnd.google-apps.";

pub const FILES_LIST_PAGE_SIZE: usize = 100;
pub const DRIVES_LIST_PAGE_SIZE: usize = 100;
pub const PARENT_SIBLING_PAGE_SIZE: usize = 300;
pub const MAX_EMPTY_PAGE_HOPS: usize = 3;
pub const MAX_SHORTCUT_HOPS: usize = 2;
pub const MAX_SUBTITLE_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_SUBTITLES_PER_STREAM: usize = 32;
pub const MAX_PLAYLIST_SIBLINGS: usize = 64;

const FILES_LIST_FIELDS: &str = "nextPageToken,files(id,name,mimeType,size,modifiedTime,parents,driveId,trashed,thumbnailLink,videoMediaMetadata(width,height,durationMillis),shortcutDetails(targetId,targetMimeType),capabilities(canDownload))";
const FILE_GET_FIELDS: &str = "id,name,mimeType,size,modifiedTime,parents,driveId,trashed,shortcutDetails(targetId,targetMimeType),videoMediaMetadata(width,height,durationMillis),capabilities(canDownload)";
const PARENT_LIST_FIELDS: &str = "files(id,name,mimeType,size,trashed,videoMediaMetadata(durationMillis),shortcutDetails(targetId,targetMimeType),capabilities(canDownload))";

/// Validates that a Google Drive `fileId` or `driveId` is safe for interpolation.
pub fn is_valid_drive_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Escapes a literal string for Google Drive `q` expressions:
/// strips ASCII control characters, escapes `\` -> `\\` first, then `'` -> `\'`.
pub fn escape_drive_query_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        if ch.is_ascii_control() {
            continue;
        }
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            _ => out.push(ch),
        }
    }
    out
}

///Builds `Authorization: Bearer <token>` header without any host-managed range/encoding headers.
pub fn bearer_headers(access_token: &str) -> Vec<(String, String)> {
    vec![("Authorization".into(), format!("Bearer {access_token}"))]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriveLocation {
    Hub,
    MyDrive,
    SharedWithMe,
    Starred,
    SharedDrives,
    SharedDriveRoot { drive_id: String },
    SharedDriveFolder { drive_id: String, folder_id: String },
    Folder { folder_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLocation {
    pub location: DriveLocation,
    pub title: String,
    pub parent_id: Option<String>,
    pub breadcrumbs: Vec<BreadcrumbItem>,
}

pub fn resolve_location(
    account_name: &str,
    requested_folder_id: Option<&str>,
    default_root: &RootPreference,
) -> Result<ResolvedLocation, ErrorCode> {
    let hub_crumb = || BreadcrumbItem {
        folder_id: Some("v:hub".into()),
        label: "全部位置".into(),
    };
    match requested_folder_id {
        None => match default_root {
            RootPreference::Hub => Ok(ResolvedLocation {
                location: DriveLocation::Hub,
                title: account_name.to_owned(),
                parent_id: None,
                breadcrumbs: vec![BreadcrumbItem {
                    folder_id: None,
                    label: account_name.to_owned(),
                }],
            }),
            RootPreference::MyDrive => Ok(ResolvedLocation {
                location: DriveLocation::MyDrive,
                title: "我的云端硬盘".into(),
                parent_id: Some("v:hub".into()),
                breadcrumbs: vec![
                    hub_crumb(),
                    BreadcrumbItem {
                        folder_id: Some("v:mydrive".into()),
                        label: "我的云端硬盘".into(),
                    },
                ],
            }),
            RootPreference::SharedWithMe => Ok(ResolvedLocation {
                location: DriveLocation::SharedWithMe,
                title: "与我共享".into(),
                parent_id: Some("v:hub".into()),
                breadcrumbs: vec![
                    hub_crumb(),
                    BreadcrumbItem {
                        folder_id: Some("v:shared".into()),
                        label: "与我共享".into(),
                    },
                ],
            }),
            RootPreference::Starred => Ok(ResolvedLocation {
                location: DriveLocation::Starred,
                title: "已加星标".into(),
                parent_id: Some("v:hub".into()),
                breadcrumbs: vec![
                    hub_crumb(),
                    BreadcrumbItem {
                        folder_id: Some("v:starred".into()),
                        label: "已加星标".into(),
                    },
                ],
            }),
            RootPreference::SharedDrives => Ok(ResolvedLocation {
                location: DriveLocation::SharedDrives,
                title: "共享云端硬盘".into(),
                parent_id: Some("v:hub".into()),
                breadcrumbs: vec![
                    hub_crumb(),
                    BreadcrumbItem {
                        folder_id: Some("v:drives".into()),
                        label: "共享云端硬盘".into(),
                    },
                ],
            }),
            RootPreference::Folder { id } => {
                if !is_valid_drive_id(id) {
                    return Err(ErrorCode::InvalidArgument);
                }
                Ok(ResolvedLocation {
                    location: DriveLocation::Folder {
                        folder_id: id.clone(),
                    },
                    title: account_name.to_owned(),
                    parent_id: Some("v:hub".into()),
                    breadcrumbs: vec![
                        hub_crumb(),
                        BreadcrumbItem {
                            folder_id: Some(format!("dir:{id}")),
                            label: account_name.to_owned(),
                        },
                    ],
                })
            }
        },
        Some("v:hub") => Ok(ResolvedLocation {
            location: DriveLocation::Hub,
            title: account_name.to_owned(),
            parent_id: None,
            breadcrumbs: vec![BreadcrumbItem {
                folder_id: Some("v:hub".into()),
                label: "全部位置".into(),
            }],
        }),
        Some("v:mydrive") => Ok(ResolvedLocation {
            location: DriveLocation::MyDrive,
            title: "我的云端硬盘".into(),
            parent_id: Some("v:hub".into()),
            breadcrumbs: vec![
                hub_crumb(),
                BreadcrumbItem {
                    folder_id: Some("v:mydrive".into()),
                    label: "我的云端硬盘".into(),
                },
            ],
        }),
        Some("v:shared") => Ok(ResolvedLocation {
            location: DriveLocation::SharedWithMe,
            title: "与我共享".into(),
            parent_id: Some("v:hub".into()),
            breadcrumbs: vec![
                hub_crumb(),
                BreadcrumbItem {
                    folder_id: Some("v:shared".into()),
                    label: "与我共享".into(),
                },
            ],
        }),
        Some("v:starred") => Ok(ResolvedLocation {
            location: DriveLocation::Starred,
            title: "已加星标".into(),
            parent_id: Some("v:hub".into()),
            breadcrumbs: vec![
                hub_crumb(),
                BreadcrumbItem {
                    folder_id: Some("v:starred".into()),
                    label: "已加星标".into(),
                },
            ],
        }),
        Some("v:drives") => Ok(ResolvedLocation {
            location: DriveLocation::SharedDrives,
            title: "共享云端硬盘".into(),
            parent_id: Some("v:hub".into()),
            breadcrumbs: vec![
                hub_crumb(),
                BreadcrumbItem {
                    folder_id: Some("v:drives".into()),
                    label: "共享云端硬盘".into(),
                },
            ],
        }),
        Some(raw) => {
            if let Some(rest) = raw.strip_prefix("sd:") {
                if let Some((drive_id, folder_id)) = rest.split_once(':') {
                    if !is_valid_drive_id(drive_id) || !is_valid_drive_id(folder_id) {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    Ok(ResolvedLocation {
                        location: DriveLocation::SharedDriveFolder {
                            drive_id: drive_id.to_owned(),
                            folder_id: folder_id.to_owned(),
                        },
                        title: "共享云端硬盘目录".into(),
                        parent_id: Some(format!("sd:{drive_id}")),
                        breadcrumbs: vec![
                            hub_crumb(),
                            BreadcrumbItem {
                                folder_id: Some("v:drives".into()),
                                label: "共享云端硬盘".into(),
                            },
                            BreadcrumbItem {
                                folder_id: Some(format!("sd:{drive_id}")),
                                label: "驱动器根目录".into(),
                            },
                        ],
                    })
                } else {
                    if !is_valid_drive_id(rest) {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    Ok(ResolvedLocation {
                        location: DriveLocation::SharedDriveRoot {
                            drive_id: rest.to_owned(),
                        },
                        title: "共享云端硬盘".into(),
                        parent_id: Some("v:drives".into()),
                        breadcrumbs: vec![
                            hub_crumb(),
                            BreadcrumbItem {
                                folder_id: Some("v:drives".into()),
                                label: "共享云端硬盘".into(),
                            },
                            BreadcrumbItem {
                                folder_id: Some(format!("sd:{rest}")),
                                label: "驱动器根目录".into(),
                            },
                        ],
                    })
                }
            } else if let Some(folder_id) = raw.strip_prefix("dir:") {
                if !is_valid_drive_id(folder_id) {
                    return Err(ErrorCode::InvalidArgument);
                }
                Ok(ResolvedLocation {
                    location: DriveLocation::Folder {
                        folder_id: folder_id.to_owned(),
                    },
                    title: "云端目录".into(),
                    parent_id: Some("v:mydrive".into()),
                    breadcrumbs: vec![
                        hub_crumb(),
                        BreadcrumbItem {
                            folder_id: Some("v:mydrive".into()),
                            label: "我的云端硬盘".into(),
                        },
                    ],
                })
            } else {
                Err(ErrorCode::InvalidArgument)
            }
        }
    }
}

pub fn hub_virtual_entries() -> Vec<SourceEntry> {
    vec![
        SourceEntryBuilder::folder("v:mydrive", "我的云端硬盘 (My Drive)")
            .description("浏览个人 Google 云端硬盘根目录下的全部文件夹与媒体")
            .build(),
        SourceEntryBuilder::folder("v:shared", "与我共享 (Shared with me)")
            .description("其他用户共享给当前账号的视频、音乐、图片与目录")
            .build(),
        SourceEntryBuilder::folder("v:starred", "已加星标 (Starred)")
            .description("在 Google Drive 中标记星标的常用目录与媒体文件")
            .build(),
        SourceEntryBuilder::folder("v:drives", "共享云端硬盘 (Shared Drives)")
            .description("Google Workspace / 团队共享云端硬盘列表")
            .build(),
    ]
}

pub fn parse_file_entry_id(entry_id: &str) -> Result<String, ErrorCode> {
    let raw = entry_id.strip_prefix("file:").unwrap_or(entry_id);
    if !is_valid_drive_id(raw) {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(raw.to_owned())
}

pub fn build_about_url() -> String {
    let mut url = Url::parse(&format!("{DRIVE_API_BASE}/about")).expect("valid static base");
    url.query_pairs_mut().append_pair(
        "fields",
        "user(displayName,emailAddress,permissionId,photoLink),storageQuota(limit,usage)",
    );
    url.into()
}

pub fn build_drives_list_url(page_token: Option<&str>) -> String {
    let mut url = Url::parse(&format!("{DRIVE_API_BASE}/drives")).expect("valid static base");
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("pageSize", &DRIVES_LIST_PAGE_SIZE.to_string());
        qp.append_pair("fields", "nextPageToken,drives(id,name)");
        if let Some(tok) = page_token.filter(|t| !t.is_empty()) {
            qp.append_pair("pageToken", tok);
        }
    }
    url.into()
}

pub fn build_files_list_url(
    location: &DriveLocation,
    query: Option<&str>,
    page_token: Option<&str>,
) -> Result<String, ErrorCode> {
    let trimmed_query = query.map(str::trim).filter(|q| !q.is_empty());
    let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files")).expect("valid static base");
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("pageSize", &FILES_LIST_PAGE_SIZE.to_string());
        qp.append_pair("supportsAllDrives", "true");
        qp.append_pair("includeItemsFromAllDrives", "true");
        qp.append_pair("orderBy", "folder,name_natural");
        qp.append_pair("fields", FILES_LIST_FIELDS);

        if let Some(search_raw) = trimmed_query {
            let escaped = escape_drive_query_literal(search_raw);
            if escaped.is_empty() {
                return Err(ErrorCode::InvalidArgument);
            }
            let q = format!("name contains '{escaped}' and trashed = false");
            match location {
                DriveLocation::SharedDriveRoot { drive_id }
                | DriveLocation::SharedDriveFolder { drive_id, .. } => {
                    if !is_valid_drive_id(drive_id) {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    qp.append_pair("corpora", "drive");
                    qp.append_pair("driveId", drive_id);
                }
                _ => {
                    qp.append_pair("corpora", "user");
                }
            }
            qp.append_pair("q", &q);
        } else {
            match location {
                DriveLocation::Hub | DriveLocation::SharedDrives => {
                    return Err(ErrorCode::InvalidArgument);
                }
                DriveLocation::MyDrive => {
                    qp.append_pair("corpora", "user");
                    qp.append_pair("q", "'root' in parents and trashed = false");
                }
                DriveLocation::SharedWithMe => {
                    qp.append_pair("corpora", "user");
                    qp.append_pair("q", "sharedWithMe = true and trashed = false");
                }
                DriveLocation::Starred => {
                    qp.append_pair("corpora", "user");
                    qp.append_pair("q", "starred = true and trashed = false");
                }
                DriveLocation::SharedDriveRoot { drive_id } => {
                    if !is_valid_drive_id(drive_id) {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    qp.append_pair("corpora", "drive");
                    qp.append_pair("driveId", drive_id);
                    qp.append_pair("q", &format!("'{drive_id}' in parents and trashed = false"));
                }
                DriveLocation::SharedDriveFolder {
                    drive_id,
                    folder_id,
                } => {
                    if !is_valid_drive_id(drive_id) || !is_valid_drive_id(folder_id) {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    qp.append_pair("corpora", "drive");
                    qp.append_pair("driveId", drive_id);
                    qp.append_pair(
                        "q",
                        &format!("'{folder_id}' in parents and trashed = false"),
                    );
                }
                DriveLocation::Folder { folder_id } => {
                    if !is_valid_drive_id(folder_id) {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    qp.append_pair("corpora", "user");
                    qp.append_pair(
                        "q",
                        &format!("'{folder_id}' in parents and trashed = false"),
                    );
                }
            }
        }

        if let Some(tok) = page_token.filter(|t| !t.is_empty()) {
            qp.append_pair("pageToken", tok);
        }
    }
    Ok(url.into())
}

pub fn build_file_get_url(file_id: &str) -> Result<String, ErrorCode> {
    if !is_valid_drive_id(file_id) {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))
        .map_err(|_| ErrorCode::Internal)?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("supportsAllDrives", "true");
        qp.append_pair("fields", FILE_GET_FIELDS);
    }
    Ok(url.into())
}

pub fn build_parent_siblings_url(
    parent_id: &str,
    drive_id: Option<&str>,
) -> Result<String, ErrorCode> {
    if !is_valid_drive_id(parent_id) {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files")).expect("valid static base");
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("pageSize", &PARENT_SIBLING_PAGE_SIZE.to_string());
        qp.append_pair("supportsAllDrives", "true");
        qp.append_pair("includeItemsFromAllDrives", "true");
        qp.append_pair("orderBy", "folder,name_natural");
        if let Some(did) = drive_id.filter(|d| !d.is_empty()) {
            if !is_valid_drive_id(did) {
                return Err(ErrorCode::InvalidArgument);
            }
            qp.append_pair("corpora", "drive");
            qp.append_pair("driveId", did);
        } else {
            qp.append_pair("corpora", "user");
        }
        qp.append_pair(
            "q",
            &format!("'{parent_id}' in parents and trashed = false"),
        );
        qp.append_pair("fields", PARENT_LIST_FIELDS);
    }
    Ok(url.into())
}

pub fn build_media_download_url(
    file_id: &str,
    acknowledge_abuse: bool,
) -> Result<String, ErrorCode> {
    if !is_valid_drive_id(file_id) {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))
        .map_err(|_| ErrorCode::Internal)?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("alt", "media");
        qp.append_pair("supportsAllDrives", "true");
        if acknowledge_abuse {
            qp.append_pair("acknowledgeAbuse", "true");
        }
    }
    Ok(url.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaClass {
    Video,
    Audio,
    Photo,
    Subtitle,
}

impl MediaClass {
    pub fn into_entry_kind(self) -> Option<SourceEntryKind> {
        match self {
            Self::Video => Some(SourceEntryKind::Video),
            Self::Audio => Some(SourceEntryKind::Audio),
            Self::Photo => Some(SourceEntryKind::Photo),
            Self::Subtitle => None,
        }
    }
}

/// Two-tier media classification:
/// Tier 1 matches canonical `iris-core::library` / `iris-plugin-webdav` extensions and
/// rejects known non-media extensions immediately; Tier 2 falls back to Drive `mimeType`
/// for extensionless or uncommon containers.
pub fn classify_media(
    name: &str,
    effective_mime: &str,
    has_video_meta: bool,
) -> Option<MediaClass> {
    if effective_mime.starts_with(WORKSPACE_MIME_PREFIX) {
        return None;
    }

    if let Some(ext_os) = Path::new(name).extension().and_then(|e| e.to_str()) {
        let ext = ext_os.to_ascii_lowercase();
        match ext.as_str() {
            "mp4" | "m4v" | "mkv" | "mov" | "webm" | "avi" | "ts" | "m2ts" | "flv" | "wmv"
            | "mpg" | "mpeg" => return Some(MediaClass::Video),
            "jpg" | "jpeg" | "png" | "webp" | "gif" | "heic" | "heif" | "avif" | "tif" | "tiff"
            | "bmp" => return Some(MediaClass::Photo),
            "mp3" | "flac" | "wav" | "m4a" | "aac" | "ogg" | "opus" | "alac" | "aiff" | "wma" => {
                return Some(MediaClass::Audio);
            }
            "srt" | "vtt" | "ass" | "ssa" => return Some(MediaClass::Subtitle),
            // Known non-media or unsupported sidecar extensions must never fall through to MIME.
            "pdf" | "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "txt" | "md" | "nfo"
            | "json" | "xml" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "log" | "csv" | "tsv"
            | "html" | "htm" | "css" | "js" | "mjs" | "cjs" | "jsx" | "tsx" | "py" | "rs"
            | "go" | "c" | "cpp" | "h" | "hpp" | "java" | "exe" | "msi" | "dmg" | "pkg" | "deb"
            | "rpm" | "apk" | "iso" | "bin" | "dll" | "so" | "dylib" | "doc" | "docx" | "xls"
            | "xlsx" | "ppt" | "pptx" | "sub" | "idx" | "sup" | "lrc" | "torrent" | "sfv"
            | "md5" | "sha256" | "db" | "sqlite" => return None,
            _ => {}
        }
    }

    let mime = effective_mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime.starts_with("video/") || mime == "application/x-matroska" {
        Some(MediaClass::Video)
    } else if mime.starts_with("audio/") || (mime == "application/ogg" && !has_video_meta) {
        Some(MediaClass::Audio)
    } else if mime == "application/ogg" && has_video_meta {
        Some(MediaClass::Video)
    } else if mime.starts_with("image/")
        && !matches!(
            mime.as_str(),
            "image/svg+xml"
                | "image/vnd.adobe.photoshop"
                | "image/x-xcf"
                | "image/vnd.dwg"
                | "image/x-icon"
        )
    {
        Some(MediaClass::Photo)
    } else if matches!(
        mime.as_str(),
        "text/vtt" | "application/x-subrip" | "text/x-ssa" | "text/x-ass"
    ) {
        Some(MediaClass::Subtitle)
    } else {
        None
    }
}

/// Natural filename comparison (`ep2` before `ep10`), matching `iris-plugin-webdav::media::natural_cmp`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut ra, mut rb) = (a, b);
    loop {
        match (ra.chars().next(), rb.chars().next()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let (m, rest_a) = take_digits(ra);
                let (n, rest_b) = take_digits(rb);
                ra = rest_a;
                rb = rest_b;
                let (m, n) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
                let ord = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                let ord = c.to_lowercase().cmp(d.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                ra = &ra[c.len_utf8()..];
                rb = &rb[d.len_utf8()..];
            }
        }
    }
}

fn take_digits(s: &str) -> (&str, &str) {
    let end = s
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(s.len());
    (&s[..end], &s[end..])
}

/// Parses an RFC 3339 timestamp (`2026-05-12T08:30:45.123Z` or `+08:00`) into Unix epoch seconds.
pub fn parse_rfc3339_epoch_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.len() < 20 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time_part = s.get(11..)?;
    if time_part.len() < 9 {
        return None;
    }
    let tb = time_part.as_bytes();
    if tb[2] != b':' || tb[5] != b':' {
        return None;
    }
    let hour: i64 = time_part.get(0..2)?.parse().ok()?;
    let minute: i64 = time_part.get(3..5)?.parse().ok()?;
    let second: i64 = time_part.get(6..8)?.parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }

    let mut rest = time_part.get(8..)?;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot
            .bytes()
            .position(|c| !c.is_ascii_digit())
            .unwrap_or(after_dot.len());
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }

    let offset_secs: i64 = if matches!(rest, "Z" | "z") {
        0
    } else if rest.len() == 6
        && matches!(rest.as_bytes()[0], b'+' | b'-')
        && rest.as_bytes()[3] == b':'
    {
        let sign = if rest.as_bytes()[0] == b'+' { 1 } else { -1 };
        let oh: i64 = rest.get(1..3)?.parse().ok()?;
        let om: i64 = rest.get(4..6)?.parse().ok()?;
        if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let total = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second.min(59))?
        .checked_sub(offset_secs)?;
    u64::try_from(total).ok()
}

/// Howard Hinnant's civil-to-days algorithm (days relative to 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutResponse {
    pub user: AboutUser,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutUser {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub email_address: String,
    #[serde(default)]
    pub permission_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DrivesListResponse {
    #[serde(default)]
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub drives: Vec<SharedDriveItem>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedDriveItem {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesListResponse {
    #[serde(default)]
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub files: Vec<DriveFile>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub modified_time: Option<String>,
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(default)]
    pub drive_id: Option<String>,
    #[serde(default)]
    pub trashed: Option<bool>,
    #[serde(default)]
    pub thumbnail_link: Option<String>,
    #[serde(default)]
    pub video_media_metadata: Option<VideoMediaMetadata>,
    #[serde(default)]
    pub shortcut_details: Option<ShortcutDetails>,
    #[serde(default)]
    pub capabilities: Option<FileCapabilities>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoMediaMetadata {
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub duration_millis: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutDetails {
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub target_mime_type: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileCapabilities {
    #[serde(default)]
    pub can_download: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct SidecarCandidate {
    pub target_id: String,
    pub name: String,
    pub size: Option<u64>,
}

#[derive(Clone, Debug)]
pub enum ClassifiedDriveItem {
    Folder(SourceEntry),
    Media {
        entry: SourceEntry,
        kind: SourceEntryKind,
        target_id: String,
    },
    Subtitle(SidecarCandidate),
}

fn sanitize_single_line(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}') {
            continue;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

/// Classifies a `DriveFile` from `files.list` into a `SourceEntry` (Folder or Media)
/// or a `SidecarCandidate` (Subtitle), resolving 1-hop shortcuts and filtering out
/// trashed items and Google Workspace non-binary documents.
pub fn classify_drive_file(
    file: &DriveFile,
    shared_drive_context: Option<&str>,
    access_token: &str,
) -> Option<ClassifiedDriveItem> {
    if file.trashed == Some(true) || !is_valid_drive_id(&file.id) {
        return None;
    }
    let clean_name = sanitize_single_line(file.name.trim(), 1024);
    if clean_name.is_empty() {
        return None;
    }

    let (target_id, effective_mime, is_shortcut) = if file.mime_type == SHORTCUT_MIME {
        let details = file.shortcut_details.as_ref()?;
        let tid = details.target_id.as_deref()?;
        let tmime = details.target_mime_type.as_deref()?;
        if !is_valid_drive_id(tid) || tmime == SHORTCUT_MIME {
            return None;
        }
        (tid, tmime, true)
    } else {
        (file.id.as_str(), file.mime_type.as_str(), false)
    };

    let modified_secs = file
        .modified_time
        .as_deref()
        .and_then(parse_rfc3339_epoch_secs)
        .unwrap_or(0);

    if effective_mime == FOLDER_MIME {
        let folder_entry_id = if is_shortcut {
            format!("dir:{target_id}")
        } else if let Some(sd_id) = shared_drive_context.filter(|id| is_valid_drive_id(id)) {
            format!("sd:{sd_id}:{target_id}")
        } else if let Some(sd_id) = file.drive_id.as_deref().filter(|id| is_valid_drive_id(id)) {
            format!("sd:{sd_id}:{target_id}")
        } else {
            format!("dir:{target_id}")
        };
        let mut builder = SourceEntryBuilder::folder(folder_entry_id, clean_name)
            .modified_secs_nonzero(modified_secs);
        if is_shortcut {
            builder = builder.badge("快捷方式");
        }
        return Some(ClassifiedDriveItem::Folder(builder.build()));
    }

    if effective_mime.starts_with(WORKSPACE_MIME_PREFIX) {
        return None;
    }

    let size_bytes = file.size.as_deref().and_then(|s| s.parse::<u64>().ok());
    let has_video_meta = file.video_media_metadata.is_some();
    let media_class = classify_media(&clean_name, effective_mime, has_video_meta)?;

    if media_class == MediaClass::Subtitle {
        if file
            .capabilities
            .as_ref()
            .and_then(|c| c.can_download)
            .is_some_and(|can| !can)
        {
            return None;
        }
        return Some(ClassifiedDriveItem::Subtitle(SidecarCandidate {
            target_id: target_id.to_owned(),
            name: clean_name,
            size: size_bytes,
        }));
    }

    let kind = media_class.into_entry_kind()?;
    let entry_id = format!("file:{target_id}");
    let mut builder =
        SourceEntryBuilder::media(entry_id, clean_name, kind).modified_secs_nonzero(modified_secs);
    if let Some(sz) = size_bytes {
        builder = builder.size(sz);
    }
    if let Some(meta) = &file.video_media_metadata {
        if let Some(ms) = meta
            .duration_millis
            .as_deref()
            .and_then(|d| d.parse::<u64>().ok())
        {
            let secs = (ms as f64) / 1000.0;
            if secs.is_finite() && (0.0..=7.0 * 86_400.0).contains(&secs) {
                builder = builder.duration(secs);
            }
        }
        if is_shortcut {
            builder = builder.badge("快捷方式");
        } else if let (Some(w), Some(h)) = (meta.width, meta.height) {
            if w >= 3800 || h >= 2100 {
                builder = builder.badge("4K");
            } else if w >= 1900 || h >= 1060 {
                builder = builder.badge("1080P");
            }
        }
    } else if is_shortcut {
        builder = builder.badge("快捷方式");
    }

    if let Some(thumb_url) = file.thumbnail_link.as_deref()
        && thumb_url.starts_with("https://")
        && thumb_url.len() <= 4096
        && Url::parse(thumb_url).is_ok()
    {
        builder = builder.thumbnail(RemoteResource {
            url: thumb_url.to_owned(),
            headers: bearer_headers(access_token),
            origin_grant: None,
        });
    }

    Some(ClassifiedDriveItem::Media {
        entry: builder.build(),
        kind,
        target_id: target_id.to_owned(),
    })
}

fn split_stem_and_ext(filename: &str) -> Option<(&str, &str)> {
    let dot = filename.rfind('.')?;
    if dot == 0 || dot + 1 >= filename.len() {
        return None;
    }
    Some((&filename[..dot], &filename[dot + 1..]))
}

/// Case-insensitive Unicode-safe prefix match: if `sub_stem` begins with `video_stem`
/// case-insensitively, returns the remaining tail slice of `sub_stem`.
fn strip_stem_prefix_ci<'a>(sub_stem: &'a str, video_stem: &str) -> Option<&'a str> {
    let mut sub_chars = sub_stem.char_indices();
    for vc in video_stem.chars() {
        let (_, sc) = sub_chars.next()?;
        if !sc.to_lowercase().eq(vc.to_lowercase()) {
            return None;
        }
    }
    match sub_chars.next() {
        Some((byte_idx, _)) => Some(&sub_stem[byte_idx..]),
        None => Some(""),
    }
}

/// Normalizes a subtitle language suffix into a host-valid `Attachment.lang`
/// (`1..=48` ASCII `[A-Za-z0-9-]`, alphanumeric endpoints) or `None` if non-ASCII/descriptive.
pub fn normalize_subtitle_lang(raw_suffix: &str) -> Option<String> {
    let trimmed = raw_suffix.trim_matches(['.', '_', '-', ' ']);
    if trimmed.is_empty() || trimmed.len() > 48 || !trimmed.is_ascii() {
        return None;
    }
    let normalized: String = trimmed
        .chars()
        .map(|c| if c == '_' { '-' } else { c })
        .collect();
    let bytes = normalized.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes[bytes.len() - 1].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    {
        return None;
    }
    Some(normalized)
}

/// Matches parent-folder sidecar subtitles against `video_name` and produces validated
/// `Attachment` descriptors (`<= 10 MiB`, `<= 32` tracks, strict ASCII `lang` or `None`).
pub fn match_sidecar_subtitles(
    candidates: &[SidecarCandidate],
    video_name: &str,
    access_token: &str,
    acknowledge_abuse: bool,
) -> Vec<Attachment> {
    let video_stem = split_stem_and_ext(video_name)
        .map(|(stem, _)| stem)
        .unwrap_or(video_name);
    if video_stem.is_empty() {
        return Vec::new();
    }

    struct Matched<'a> {
        cand: &'a SidecarCandidate,
        ext_upper: String,
        suffix: String,
    }

    let mut matched: Vec<Matched<'_>> = candidates
        .iter()
        .filter_map(|cand| {
            if cand.size.is_some_and(|sz| sz > MAX_SUBTITLE_BYTES) {
                return None;
            }
            let (sub_stem, ext) = split_stem_and_ext(&cand.name)?;
            let ext_low = ext.to_ascii_lowercase();
            if !matches!(ext_low.as_str(), "srt" | "vtt" | "ass" | "ssa") {
                return None;
            }
            let tail = strip_stem_prefix_ci(sub_stem, video_stem)?;
            let suffix = if tail.is_empty() {
                String::new()
            } else {
                let first = tail.chars().next()?;
                if !matches!(first, '.' | '_' | '-' | ' ') {
                    return None;
                }
                tail[first.len_utf8()..]
                    .trim_matches(['.', '_', '-', ' '])
                    .to_owned()
            };
            Some(Matched {
                cand,
                ext_upper: ext_low.to_ascii_uppercase(),
                suffix,
            })
        })
        .collect();

    matched.sort_by(|a, b| natural_cmp(&a.cand.name, &b.cand.name));

    let headers = bearer_headers(access_token);
    let mut out = Vec::new();
    for item in matched.into_iter().take(MAX_SUBTITLES_PER_STREAM) {
        let Ok(url) = build_media_download_url(&item.cand.target_id, acknowledge_abuse) else {
            continue;
        };
        let idx = out.len();
        let lang = normalize_subtitle_lang(&item.suffix);
        let raw_label = if item.suffix.is_empty() {
            format!("外挂字幕 ({})", item.ext_upper)
        } else {
            format!("{} ({})", item.suffix, item.ext_upper)
        };
        let label = sanitize_single_line(&raw_label, 256);
        out.push(Attachment {
            id: format!("sub_{idx}"),
            label: if label.is_empty() {
                format!("sub_{idx}")
            } else {
                label
            },
            lang,
            resource: RemoteResource {
                url,
                headers: headers.clone(),
                origin_grant: None,
            },
            default: idx == 0,
        });
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriveErrorKind {
    Unauthorized,
    CannotDownloadAbusiveFile,
    DownloadQuotaExceeded,
    RateLimited,
    NotFound,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveApiError {
    pub kind: DriveErrorKind,
    pub message: String,
}

#[derive(Deserialize)]
struct GoogleErrorEnvelope {
    error: GoogleErrorBody,
}

#[derive(Deserialize)]
struct GoogleErrorBody {
    #[serde(default)]
    message: String,
    #[serde(default)]
    errors: Vec<GoogleErrorDetail>,
}

#[derive(Deserialize)]
struct GoogleErrorDetail {
    #[serde(default)]
    reason: String,
}

pub fn translate_drive_error(status: u16, body: &[u8], acknowledge_abuse: bool) -> DriveApiError {
    let parsed = serde_json::from_slice::<GoogleErrorEnvelope>(body).ok();
    let reason = parsed
        .as_ref()
        .and_then(|e| e.error.errors.first())
        .map(|d| d.reason.as_str())
        .unwrap_or("");
    let detail_msg = parsed
        .as_ref()
        .map(|e| sanitize_single_line(e.error.message.trim(), 240))
        .unwrap_or_default();

    if status == 401 || reason == "authError" {
        return DriveApiError {
            kind: DriveErrorKind::Unauthorized,
            message: "Google Drive 访问令牌已过期或无效，请重新授权".into(),
        };
    }
    if status == 429 || matches!(reason, "rateLimitExceeded" | "userRateLimitExceeded") {
        return DriveApiError {
            kind: DriveErrorKind::RateLimited,
            message: "Google Drive API 请求过于频繁，请稍后重试".into(),
        };
    }
    if status == 403 && reason == "cannotDownloadAbusiveFile" {
        let msg = if acknowledge_abuse {
            "该文件被 Google Drive 阻止下载（风险标记文件）".into()
        } else {
            "该文件被 Google 标记为潜在风险文件；如需播放，请在账号设置中开启「允许下载被标记风险的文件 (acknowledgeAbuse)」".into()
        };
        return DriveApiError {
            kind: DriveErrorKind::CannotDownloadAbusiveFile,
            message: msg,
        };
    }
    if status == 403 && reason == "downloadQuotaExceeded" {
        return DriveApiError {
            kind: DriveErrorKind::DownloadQuotaExceeded,
            message: "该 Google Drive 文件今日下载/播放配额已耗尽 (24h 限制)".into(),
        };
    }
    if status == 404 || reason == "notFound" {
        return DriveApiError {
            kind: DriveErrorKind::NotFound,
            message: "文件或目录不存在，或当前账号无权访问".into(),
        };
    }
    let fallback = if detail_msg.is_empty() {
        format!("Google Drive 请求失败 (HTTP {status})")
    } else {
        format!("Google Drive 请求失败 (HTTP {status})：{detail_msg}")
    };
    DriveApiError {
        kind: DriveErrorKind::Other,
        message: fallback,
    }
}
