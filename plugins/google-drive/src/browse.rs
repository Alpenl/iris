//! Asynchronous Google Drive v3 browse, remote search, sparse-page hopping,
//! shortcut resolution, parent-folder sidecar subtitle matching, and `DirectHttp`
//! stream assembly.

use std::collections::BTreeSet;

use iris_plugin_sdk::{
    api::{
        RemoteResource, SourceEntryKind,
        v2::{
            ErrorCode, HostCommand, Id,
            source::{BreadcrumbItem, PlaylistEntry, SourceEntry},
        },
    },
    client::Host,
    source::{PageBuilder, SourceEntryBuilder, StreamBuilder},
};
use serde_json::Value;

use crate::api::{
    ClassifiedDriveItem, DriveErrorKind, DriveFile, DriveLocation, DrivesListResponse,
    FilesListResponse, MAX_EMPTY_PAGE_HOPS, MAX_PLAYLIST_SIBLINGS, MAX_SHORTCUT_HOPS,
    ResolvedLocation, SHORTCUT_MIME, SidecarCandidate, bearer_headers, build_drives_list_url,
    build_file_get_url, build_files_list_url, build_media_download_url, build_parent_siblings_url,
    classify_drive_file, classify_media, hub_virtual_entries, is_valid_drive_id,
    match_sidecar_subtitles, natural_cmp, parse_file_entry_id, resolve_location,
    translate_drive_error,
};
use crate::auth::{HttpFetch, HttpFetchStep};
use crate::config::{AccountRecord, clean_descriptor_text};

const LOCAL_CURSOR_PREFIX: &str = "local:";

pub fn source_error(request_id: Id, message: impl Into<String>) -> Vec<HostCommand> {
    vec![HostCommand::SourceError {
        request_id,
        message: message.into(),
    }]
}

pub fn source_failure(request_id: Id, code: ErrorCode) -> Vec<HostCommand> {
    source_error(
        request_id,
        format!(
            "Google Drive 请求失败：{}",
            iris_plugin_sdk::error_message(code)
        ),
    )
}

pub fn unauthenticated_page(
    request_id: Id,
    account: &AccountRecord,
    requested_folder_id: Option<String>,
    hint: impl Into<String>,
) -> Vec<HostCommand> {
    let page = PageBuilder::new(&account.account_id, &account.display_name)
        .folder_id(requested_folder_id)
        .authenticated(false, Some(hint.into()));
    vec![page.into_command(request_id)]
}

/// Builds the zero-network virtual root hub (`v:hub`) page, strictly echoing
/// `requested_folder_id` (`None` or `Some("v:hub")`) to satisfy host `accept_page`.
pub fn build_hub_page(
    request_id: Id,
    account: &AccountRecord,
    requested_folder_id: Option<String>,
    resolved: ResolvedLocation,
) -> Result<Vec<HostCommand>, ErrorCode> {
    if account.needs_reauth {
        return Ok(unauthenticated_page(
            request_id,
            account,
            requested_folder_id,
            "该 Google Drive 账号授权已失效，请在数据源设置中重新登录",
        ));
    }
    let mut page = PageBuilder::new(&account.account_id, resolved.title)
        .folder_id(requested_folder_id)
        .parent_id(resolved.parent_id)
        .breadcrumbs(resolved.breadcrumbs);
    for entry in hub_virtual_entries() {
        let _ = page.try_push(entry)?;
    }
    Ok(vec![page.into_command(request_id)])
}

/// Caches remaining entries from a single Drive API response if `PageBuilder`'s
/// 40 KiB JSON wire budget split a 100-item response across local sub-pages.
pub struct OverflowCache {
    pub serial: u64,
    pub source_id: String,
    pub requested_folder_id: Option<String>,
    pub query: Option<String>,
    pub title: String,
    pub parent_id: Option<String>,
    pub breadcrumbs: Vec<BreadcrumbItem>,
    pub entries: Vec<SourceEntry>,
    pub drive_next_page: Option<String>,
}

impl OverflowCache {
    pub fn is_local_cursor(cursor: &str) -> bool {
        cursor.starts_with(LOCAL_CURSOR_PREFIX)
    }

    pub fn serve_slice(
        &self,
        request_id: Id,
        source_id: &str,
        requested_folder_id: Option<&str>,
        query: Option<&str>,
        cursor: &str,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let rest = cursor
            .strip_prefix(LOCAL_CURSOR_PREFIX)
            .ok_or(ErrorCode::InvalidArgument)?;
        let (serial_str, offset_str) = rest.split_once(':').ok_or(ErrorCode::InvalidArgument)?;
        let serial: u64 = serial_str.parse().map_err(|_| ErrorCode::InvalidArgument)?;
        let offset: usize = offset_str.parse().map_err(|_| ErrorCode::InvalidArgument)?;

        if serial != self.serial
            || source_id != self.source_id
            || requested_folder_id != self.requested_folder_id.as_deref()
            || normalize_opt_query(query) != self.query.as_deref()
            || offset == 0
            || offset >= self.entries.len()
        {
            return Err(ErrorCode::StaleHandle);
        }

        let (cmd, _) = build_bounded_page(
            request_id,
            &self.source_id,
            self.requested_folder_id.clone(),
            &self.title,
            self.parent_id.clone(),
            self.breadcrumbs.clone(),
            &self.entries,
            offset,
            self.serial,
            self.drive_next_page.clone(),
        )?;
        Ok(vec![cmd])
    }
}

#[allow(clippy::too_many_arguments)]
fn build_bounded_page(
    request_id: Id,
    source_id: &str,
    requested_folder_id: Option<String>,
    title: &str,
    parent_id: Option<String>,
    breadcrumbs: Vec<BreadcrumbItem>,
    all_entries: &[SourceEntry],
    offset: usize,
    serial: u64,
    drive_next_page: Option<String>,
) -> Result<(HostCommand, bool), ErrorCode> {
    let mut builder = PageBuilder::new(source_id, title)
        .folder_id(requested_folder_id)
        .parent_id(parent_id)
        .breadcrumbs(breadcrumbs);

    let mut pushed = 0usize;
    let mut overflowed = false;
    for entry in all_entries.iter().skip(offset) {
        if !builder.try_push(entry.clone())? {
            overflowed = true;
            break;
        }
        pushed += 1;
    }
    if overflowed && pushed == 0 {
        return Err(ErrorCode::QuotaExceeded);
    }

    let next_cursor = if overflowed {
        Some(format!("{LOCAL_CURSOR_PREFIX}{serial}:{}", offset + pushed))
    } else {
        drive_next_page.filter(|t| !t.is_empty())
    };
    builder = builder.next_page(next_cursor);
    Ok((builder.into_command(request_id), overflowed))
}

pub fn normalize_opt_query(q: Option<&str>) -> Option<&str> {
    q.map(str::trim).filter(|s| !s.is_empty())
}

#[derive(Clone, Debug)]
pub enum JobIntent {
    Browse {
        requested_folder_id: Option<String>,
        resolved: ResolvedLocation,
        page_token: Option<String>,
        query: Option<String>,
    },
    Resolve {
        requested_entry_id: String,
        initial_file_id: String,
    },
}

impl JobIntent {
    pub fn is_resolve(&self) -> bool {
        matches!(self, Self::Resolve { .. })
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedTargetFile {
    pub id: String,
    pub name: String,
    pub kind: SourceEntryKind,
    pub duration: Option<f64>,
    pub parent_id: Option<String>,
    pub drive_id: Option<String>,
}

pub enum JobStage {
    WaitingSecret,
    WaitingRefresh,
    ListingDrives {
        access_token: String,
        fetch: HttpFetch,
    },
    ListingFiles {
        access_token: String,
        empty_hops: usize,
        seen_tokens: BTreeSet<String>,
        fetch: HttpFetch,
    },
    GettingFile {
        access_token: String,
        current_id: String,
        hops: usize,
        visited: BTreeSet<String>,
        fetch: HttpFetch,
    },
    ListingParent {
        access_token: String,
        target: Box<ResolvedTargetFile>,
        fetch: HttpFetch,
    },
}

pub struct Job {
    pub request_id: Id,
    pub account_id: String,
    pub intent: JobIntent,
    pub stage: JobStage,
    pub retried_401: bool,
}

pub enum JobOutcome {
    Pending(Option<Id>),
    NeedRefreshRetry,
    AuthInvalid(String),
    Finished {
        commands: Vec<HostCommand>,
        overflow: Option<Box<OverflowCache>>,
    },
}

impl Job {
    pub fn new_browse(
        request_id: Id,
        account: &AccountRecord,
        requested_folder_id: Option<String>,
        page: Option<String>,
        query: Option<String>,
    ) -> Result<Self, ErrorCode> {
        let resolved = resolve_location(
            &account.display_name,
            requested_folder_id.as_deref(),
            &account.default_root,
        )?;
        let clean_query = query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_owned);
        let clean_page = page.filter(|p| !p.is_empty());
        Ok(Self {
            request_id,
            account_id: account.account_id.clone(),
            intent: JobIntent::Browse {
                requested_folder_id,
                resolved,
                page_token: clean_page,
                query: clean_query,
            },
            stage: JobStage::WaitingSecret,
            retried_401: false,
        })
    }

    pub fn new_resolve(
        request_id: Id,
        account_id: String,
        entry_id: String,
    ) -> Result<Self, ErrorCode> {
        let initial_file_id = parse_file_entry_id(&entry_id)?;
        Ok(Self {
            request_id,
            account_id,
            intent: JobIntent::Resolve {
                requested_entry_id: entry_id,
                initial_file_id,
            },
            stage: JobStage::WaitingSecret,
            retried_401: false,
        })
    }

    pub fn same_active_browse(&self, intent: &JobIntent) -> bool {
        match (&self.intent, intent) {
            (
                JobIntent::Browse {
                    requested_folder_id: f1,
                    page_token: p1,
                    query: q1,
                    ..
                },
                JobIntent::Browse {
                    requested_folder_id: f2,
                    page_token: p2,
                    query: q2,
                    ..
                },
            ) => f1 == f2 && p1 == p2 && q1 == q2,
            _ => false,
        }
    }

    /// Launches the initial Google Drive v3 HTTP call once a valid `access_token` is available.
    pub fn begin_with_token(
        &mut self,
        access_token: String,
        host: &mut impl Host,
    ) -> Result<Id, ErrorCode> {
        let headers = bearer_headers(&access_token);
        match &self.intent {
            JobIntent::Browse {
                resolved,
                page_token,
                query,
                ..
            } => {
                if query.is_none() && resolved.location == DriveLocation::SharedDrives {
                    let url = build_drives_list_url(page_token.as_deref());
                    let (fetch, op) = HttpFetch::start_get(url, headers, host)?;
                    self.stage = JobStage::ListingDrives {
                        access_token,
                        fetch,
                    };
                    Ok(op)
                } else {
                    let url = build_files_list_url(
                        &resolved.location,
                        query.as_deref(),
                        page_token.as_deref(),
                    )?;
                    let mut seen_tokens = BTreeSet::new();
                    if let Some(pt) = page_token {
                        seen_tokens.insert(pt.clone());
                    }
                    let (fetch, op) = HttpFetch::start_get(url, headers, host)?;
                    self.stage = JobStage::ListingFiles {
                        access_token,
                        empty_hops: 0,
                        seen_tokens,
                        fetch,
                    };
                    Ok(op)
                }
            }
            JobIntent::Resolve {
                initial_file_id, ..
            } => {
                let url = build_file_get_url(initial_file_id)?;
                let mut visited = BTreeSet::new();
                visited.insert(initial_file_id.clone());
                let (fetch, op) = HttpFetch::start_get(url, headers, host)?;
                self.stage = JobStage::GettingFile {
                    access_token,
                    current_id: initial_file_id.clone(),
                    hops: 0,
                    visited,
                    fetch,
                };
                Ok(op)
            }
        }
    }

    pub fn on_http_completed(
        &mut self,
        account: &AccountRecord,
        can_refresh: bool,
        next_serial: &mut u64,
        result: Value,
        host: &mut impl Host,
    ) -> Result<JobOutcome, ErrorCode> {
        let step = match &mut self.stage {
            JobStage::ListingDrives { fetch, .. }
            | JobStage::ListingFiles { fetch, .. }
            | JobStage::GettingFile { fetch, .. }
            | JobStage::ListingParent { fetch, .. } => {
                fetch.on_completed(result, host).map_err(|(code, _)| code)?
            }
            JobStage::WaitingSecret | JobStage::WaitingRefresh => {
                return Err(ErrorCode::BadState);
            }
        };

        let HttpFetchStep::Done { status, body } = step else {
            let HttpFetchStep::Continue(next_op) = step else {
                unreachable!()
            };
            return Ok(JobOutcome::Pending(Some(next_op)));
        };

        if status == 401 {
            if !self.retried_401 && can_refresh {
                self.retried_401 = true;
                self.stage = JobStage::WaitingRefresh;
                return Ok(JobOutcome::NeedRefreshRetry);
            }
            let hint = if can_refresh {
                "Google Drive 访问令牌续期后仍被拒绝，请在数据源设置中重新授权"
            } else {
                "临时 Access Token 已过期，请重新导入或切换为 OAuth 刷新令牌模式"
            };
            return Ok(JobOutcome::AuthInvalid(hint.into()));
        }

        // Take ownership of current stage to transition cleanly.
        let prev_stage = std::mem::replace(&mut self.stage, JobStage::WaitingSecret);
        match prev_stage {
            JobStage::ListingDrives { .. } => {
                if !(200..300).contains(&status) {
                    let err = translate_drive_error(status, &body, account.acknowledge_abuse);
                    return Ok(JobOutcome::Finished {
                        commands: source_error(self.request_id, err.message),
                        overflow: None,
                    });
                }
                let parsed: DrivesListResponse =
                    serde_json::from_slice(&body).map_err(|_| ErrorCode::InvalidArgument)?;
                let JobIntent::Browse {
                    requested_folder_id,
                    resolved,
                    query,
                    ..
                } = &self.intent
                else {
                    return Err(ErrorCode::BadState);
                };

                let mut entries: Vec<SourceEntry> = parsed
                    .drives
                    .into_iter()
                    .filter(|d| is_valid_drive_id(&d.id))
                    .map(|d| {
                        let title = clean_descriptor_text(d.name.trim(), 512);
                        SourceEntryBuilder::folder(
                            format!("sd:{}", d.id),
                            if title.is_empty() { d.id } else { title },
                        )
                        .badge("共享盘")
                        .build()
                    })
                    .collect();
                entries.sort_by(|a, b| natural_cmp(&a.name, &b.name));

                *next_serial = next_serial.wrapping_add(1).max(1);
                let serial = *next_serial;
                let (cmd, overflowed) = build_bounded_page(
                    self.request_id,
                    &account.account_id,
                    requested_folder_id.clone(),
                    &resolved.title,
                    resolved.parent_id.clone(),
                    resolved.breadcrumbs.clone(),
                    &entries,
                    0,
                    serial,
                    parsed.next_page_token.clone(),
                )?;
                let overflow = overflowed.then(|| {
                    Box::new(OverflowCache {
                        serial,
                        source_id: account.account_id.clone(),
                        requested_folder_id: requested_folder_id.clone(),
                        query: query.clone(),
                        title: resolved.title.clone(),
                        parent_id: resolved.parent_id.clone(),
                        breadcrumbs: resolved.breadcrumbs.clone(),
                        entries,
                        drive_next_page: parsed.next_page_token,
                    })
                });
                Ok(JobOutcome::Finished {
                    commands: vec![cmd],
                    overflow,
                })
            }

            JobStage::ListingFiles {
                access_token,
                empty_hops,
                mut seen_tokens,
                ..
            } => {
                if !(200..300).contains(&status) {
                    let err = translate_drive_error(status, &body, account.acknowledge_abuse);
                    if err.kind == DriveErrorKind::Unauthorized {
                        return Ok(JobOutcome::AuthInvalid(err.message));
                    }
                    return Ok(JobOutcome::Finished {
                        commands: source_error(self.request_id, err.message),
                        overflow: None,
                    });
                }
                let parsed: FilesListResponse =
                    serde_json::from_slice(&body).map_err(|_| ErrorCode::InvalidArgument)?;
                let JobIntent::Browse {
                    requested_folder_id,
                    resolved,
                    query,
                    ..
                } = &self.intent
                else {
                    return Err(ErrorCode::BadState);
                };

                let sd_ctx = match &resolved.location {
                    DriveLocation::SharedDriveRoot { drive_id }
                    | DriveLocation::SharedDriveFolder { drive_id, .. } => Some(drive_id.as_str()),
                    _ => None,
                };

                let mut folders = Vec::new();
                let mut media = Vec::new();
                for file in &parsed.files {
                    match classify_drive_file(file, sd_ctx, &access_token) {
                        Some(ClassifiedDriveItem::Folder(entry)) => folders.push(entry),
                        Some(ClassifiedDriveItem::Media { entry, .. }) => media.push(entry),
                        Some(ClassifiedDriveItem::Subtitle(_)) | None => {}
                    }
                }

                // Sparse-page guard: if all items on this Drive page were non-media / Workspace docs
                // and a fresh `nextPageToken` exists, advance up to `MAX_EMPTY_PAGE_HOPS` (3).
                if folders.is_empty()
                    && media.is_empty()
                    && empty_hops < MAX_EMPTY_PAGE_HOPS
                    && let Some(next_tok) =
                        parsed.next_page_token.as_deref().filter(|t| !t.is_empty())
                    && seen_tokens.insert(next_tok.to_owned())
                {
                    let url =
                        build_files_list_url(&resolved.location, query.as_deref(), Some(next_tok))?;
                    let (fetch, op) =
                        HttpFetch::start_get(url, bearer_headers(&access_token), host)?;
                    self.stage = JobStage::ListingFiles {
                        access_token,
                        empty_hops: empty_hops + 1,
                        seen_tokens,
                        fetch,
                    };
                    return Ok(JobOutcome::Pending(Some(op)));
                }

                folders.sort_by(|a, b| natural_cmp(&a.name, &b.name));
                media.sort_by(|a, b| natural_cmp(&a.name, &b.name));
                folders.extend(media);
                let entries = folders;

                let page_title = match query.as_deref() {
                    Some(q) => format!("搜索：{q}"),
                    None => resolved.title.clone(),
                };

                let next_token = parsed
                    .next_page_token
                    .filter(|t| !t.is_empty() && !seen_tokens.contains(t));

                *next_serial = next_serial.wrapping_add(1).max(1);
                let serial = *next_serial;
                let (cmd, overflowed) = build_bounded_page(
                    self.request_id,
                    &account.account_id,
                    requested_folder_id.clone(),
                    &page_title,
                    resolved.parent_id.clone(),
                    resolved.breadcrumbs.clone(),
                    &entries,
                    0,
                    serial,
                    next_token.clone(),
                )?;
                let overflow = overflowed.then(|| {
                    Box::new(OverflowCache {
                        serial,
                        source_id: account.account_id.clone(),
                        requested_folder_id: requested_folder_id.clone(),
                        query: query.clone(),
                        title: page_title,
                        parent_id: resolved.parent_id.clone(),
                        breadcrumbs: resolved.breadcrumbs.clone(),
                        entries,
                        drive_next_page: next_token,
                    })
                });
                Ok(JobOutcome::Finished {
                    commands: vec![cmd],
                    overflow,
                })
            }

            JobStage::GettingFile {
                access_token,
                hops,
                mut visited,
                ..
            } => {
                if !(200..300).contains(&status) {
                    let err = translate_drive_error(status, &body, account.acknowledge_abuse);
                    if err.kind == DriveErrorKind::Unauthorized {
                        return Ok(JobOutcome::AuthInvalid(err.message));
                    }
                    return Ok(JobOutcome::Finished {
                        commands: source_error(self.request_id, err.message),
                        overflow: None,
                    });
                }
                let file: DriveFile =
                    serde_json::from_slice(&body).map_err(|_| ErrorCode::InvalidArgument)?;
                if file.trashed == Some(true) {
                    return Ok(JobOutcome::Finished {
                        commands: source_error(self.request_id, "该文件已移入 Google Drive 回收站"),
                        overflow: None,
                    });
                }

                if file.mime_type == SHORTCUT_MIME {
                    if hops >= MAX_SHORTCUT_HOPS {
                        return Ok(JobOutcome::Finished {
                            commands: source_error(
                                self.request_id,
                                "Google Drive 快捷方式嵌套超过 2 层，无法解析目标文件",
                            ),
                            overflow: None,
                        });
                    }
                    let Some(target_id) = file
                        .shortcut_details
                        .as_ref()
                        .and_then(|d| d.target_id.as_deref())
                        .filter(|id| is_valid_drive_id(id))
                    else {
                        return Ok(JobOutcome::Finished {
                            commands: source_error(
                                self.request_id,
                                "快捷方式缺少有效的目标文件 ID",
                            ),
                            overflow: None,
                        });
                    };
                    if !visited.insert(target_id.to_owned()) {
                        return Ok(JobOutcome::Finished {
                            commands: source_error(
                                self.request_id,
                                "检测到循环指向的 Google Drive 快捷方式",
                            ),
                            overflow: None,
                        });
                    }
                    let url = build_file_get_url(target_id)?;
                    let (fetch, op) =
                        HttpFetch::start_get(url, bearer_headers(&access_token), host)?;
                    self.stage = JobStage::GettingFile {
                        access_token,
                        current_id: target_id.to_owned(),
                        hops: hops + 1,
                        visited,
                        fetch,
                    };
                    return Ok(JobOutcome::Pending(Some(op)));
                }

                if file
                    .capabilities
                    .as_ref()
                    .and_then(|c| c.can_download)
                    .is_some_and(|can| !can)
                {
                    return Ok(JobOutcome::Finished {
                        commands: source_error(
                            self.request_id,
                            "该 Google Drive 文件受共享权限限制，禁止下载与媒体串流",
                        ),
                        overflow: None,
                    });
                }

                let clean_name = clean_descriptor_text(file.name.trim(), 1024);
                let Some(kind) = classify_media(
                    &clean_name,
                    &file.mime_type,
                    file.video_media_metadata.is_some(),
                )
                .and_then(|c| c.into_entry_kind()) else {
                    return Ok(JobOutcome::Finished {
                        commands: source_error(
                            self.request_id,
                            "该文件不是受支持的二进制音视频或图片（Google 文档/表格等非二进制文件不支持串流）",
                        ),
                        overflow: None,
                    });
                };

                let duration = file
                    .video_media_metadata
                    .as_ref()
                    .and_then(|m| m.duration_millis.as_deref())
                    .and_then(|ms| ms.parse::<u64>().ok())
                    .map(|ms| (ms as f64) / 1000.0)
                    .filter(|s| s.is_finite() && (0.0..=7.0 * 86_400.0).contains(s));

                let parent_id = file.parents.into_iter().find(|pid| is_valid_drive_id(pid));
                let drive_id = file.drive_id.filter(|did| is_valid_drive_id(did));

                let target = Box::new(ResolvedTargetFile {
                    id: file.id,
                    name: if clean_name.is_empty() {
                        "Google Drive Media".into()
                    } else {
                        clean_name
                    },
                    kind,
                    duration,
                    parent_id,
                    drive_id,
                });

                if let Some(pid) = target.parent_id.as_deref() {
                    let url = build_parent_siblings_url(pid, target.drive_id.as_deref())?;
                    let (fetch, op) =
                        HttpFetch::start_get(url, bearer_headers(&access_token), host)?;
                    self.stage = JobStage::ListingParent {
                        access_token,
                        target,
                        fetch,
                    };
                    Ok(JobOutcome::Pending(Some(op)))
                } else {
                    let cmd =
                        self.assemble_resolved_stream(account, &access_token, &target, &[], &[])?;
                    Ok(JobOutcome::Finished {
                        commands: vec![cmd],
                        overflow: None,
                    })
                }
            }

            JobStage::ListingParent {
                access_token,
                target,
                ..
            } => {
                let mut subtitles: Vec<SidecarCandidate> = Vec::new();
                let mut siblings: Vec<(String, String, Option<f64>)> = Vec::new();

                if (200..300).contains(&status)
                    && let Ok(parsed) = serde_json::from_slice::<FilesListResponse>(&body)
                {
                    let sd_ctx = target.drive_id.as_deref();
                    for item in &parsed.files {
                        match classify_drive_file(item, sd_ctx, &access_token) {
                            Some(ClassifiedDriveItem::Subtitle(sub)) => subtitles.push(sub),
                            Some(ClassifiedDriveItem::Media {
                                entry,
                                kind,
                                target_id,
                            }) if kind == target.kind => {
                                siblings.push((target_id, entry.name, entry.duration));
                            }
                            _ => {}
                        }
                    }
                }

                let cmd = self.assemble_resolved_stream(
                    account,
                    &access_token,
                    &target,
                    &subtitles,
                    &siblings,
                )?;
                Ok(JobOutcome::Finished {
                    commands: vec![cmd],
                    overflow: None,
                })
            }

            JobStage::WaitingSecret | JobStage::WaitingRefresh => Err(ErrorCode::BadState),
        }
    }

    fn assemble_resolved_stream(
        &self,
        account: &AccountRecord,
        access_token: &str,
        target: &ResolvedTargetFile,
        subtitles: &[SidecarCandidate],
        raw_siblings: &[(String, String, Option<f64>)],
    ) -> Result<HostCommand, ErrorCode> {
        let JobIntent::Resolve {
            requested_entry_id, ..
        } = &self.intent
        else {
            return Err(ErrorCode::BadState);
        };

        let media_url = build_media_download_url(&target.id, account.acknowledge_abuse)?;
        let primary = RemoteResource {
            url: media_url,
            headers: bearer_headers(access_token),
            origin_grant: None,
        };

        let mut stream = StreamBuilder::direct_http(primary)
            .source_entry(&account.account_id, requested_entry_id)
            .title(&target.name)
            .kind(target.kind);

        if target.kind == SourceEntryKind::Video {
            let matched = match_sidecar_subtitles(
                subtitles,
                &target.name,
                access_token,
                account.acknowledge_abuse,
            );
            for sub in matched {
                if !stream.try_push_subtitle(sub, 48 * 1024)? {
                    break;
                }
            }
        }

        let mut siblings: Vec<(String, String, Option<f64>)> = raw_siblings.to_vec();
        if !siblings.iter().any(|(tid, _, _)| tid == &target.id) {
            siblings.push((target.id.clone(), target.name.clone(), target.duration));
        }
        siblings.sort_by(|a, b| natural_cmp(&a.1, &b.1));

        let current_idx = siblings
            .iter()
            .position(|(tid, _, _)| tid == &target.id)
            .unwrap_or(0);
        let start = current_idx.saturating_sub(16);
        for (tid, title, duration) in siblings.into_iter().skip(start).take(MAX_PLAYLIST_SIBLINGS) {
            let entry_id = if tid == target.id {
                requested_entry_id.clone()
            } else {
                format!("file:{tid}")
            };
            let entry = PlaylistEntry {
                source_id: account.account_id.clone(),
                entry_id,
                title,
                kind: Some(target.kind),
                duration,
                subtitle: None,
            };
            if !stream.try_push_playlist_entry(entry, 56 * 1024)? {
                break;
            }
        }

        Ok(stream.into_command(self.request_id))
    }

    pub fn cancel(self, host: &mut impl Host) {
        match self.stage {
            JobStage::WaitingSecret | JobStage::WaitingRefresh => {}
            JobStage::ListingDrives { fetch, .. }
            | JobStage::ListingFiles { fetch, .. }
            | JobStage::GettingFile { fetch, .. }
            | JobStage::ListingParent { fetch, .. } => fetch.cancel(host),
        }
    }
}
