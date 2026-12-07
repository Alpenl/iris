use std::collections::BTreeMap;

use iris_plugin_sdk::{
    api::{
        SourceEntryKind, SourceManageAction, Widget,
        v2::{
            ErrorCode, Generation, HostCommand, HostEvent, Id, Role,
            crypto::{CryptoSpec, Hash},
            stream::StreamSource,
            task::{CredentialBucket, Task},
        },
    },
    client::Host,
    testing::{MockHost, completed_err, completed_ok, init_event, scoped_event},
};
use serde_json::{Value, json};

use super::*;
use crate::api::{
    classify_media, escape_drive_query_literal, match_sidecar_subtitles, normalize_subtitle_lang,
    parse_rfc3339_epoch_secs,
};
use crate::auth::{PASTE_REDIRECT_URI, POLL_DEVICE_ACTION_ID, parse_pasted_auth_input};
use crate::config::{AccountSecret, AuthMode, MAX_SECRET_BYTES, RootPreference};
use crate::modal::{
    ACCOUNT_MODAL_ID, ACTION_COPY_DEVICE_CODE, ACTION_COPY_LOOPBACK_URL, ACTION_COPY_PASTE_URL,
    ACTION_SWITCH_MODE, MANAGE_MODAL_ID, PREFIX_REMOVE_ACCOUNT,
};

/// Test host wrapping [`MockHost`] with deterministic `Host::crypto` SHA-256 support
/// and an automatic invariant assertion that at most ONE `StorageExecutor` task
/// (`State*` / `Secret*`) is ever in flight at any instant.
#[derive(Default)]
struct TestHost {
    inner: MockHost,
    in_flight_storage: usize,
    peak_in_flight_storage: usize,
}

impl TestHost {
    fn new() -> Self {
        Self {
            inner: MockHost {
                random_fill: 0x2a,
                clock_ms: 1_700_000_000_000,
                ..Default::default()
            },
            in_flight_storage: 0,
            peak_in_flight_storage: 0,
        }
    }

    fn is_storage_task(task: &Task) -> bool {
        matches!(
            task,
            Task::StateRead { .. }
                | Task::StateWrite { .. }
                | Task::StateList { .. }
                | Task::SecretRead { .. }
                | Task::SecretWrite { .. }
        )
    }

    fn pop(&mut self) -> (Id, Task) {
        let (id, task) = self.inner.pop();
        if Self::is_storage_task(&task) {
            self.in_flight_storage = self.in_flight_storage.saturating_sub(1);
        }
        (id, task)
    }

    fn mark_storage_done_if_needed(&mut self, task: &Task) {
        let _ = task;
    }
}

impl Host for TestHost {
    fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode> {
        if Self::is_storage_task(task) {
            assert_eq!(
                self.in_flight_storage, 0,
                "StorageExecutor backpressure violation: submitted second concurrent storage/secret task {task:?}"
            );
            self.in_flight_storage += 1;
            self.peak_in_flight_storage = self.peak_in_flight_storage.max(self.in_flight_storage);
        }
        self.inner.submit(task)
    }

    fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode> {
        self.inner.blob(bytes)
    }

    fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode> {
        self.inner.take_blob(id)
    }

    fn close(&mut self, id: Id) {
        self.inner.close(id)
    }

    fn random(&mut self, bytes: &mut [u8]) -> Result<(), ErrorCode> {
        self.inner.random(bytes)
    }

    fn clock(&mut self, monotonic: bool) -> Result<Id, ErrorCode> {
        self.inner.clock(monotonic)
    }

    fn crypto(
        &mut self,
        spec: &CryptoSpec,
        input: &[u8],
        out_cap: usize,
    ) -> Result<Vec<u8>, ErrorCode> {
        match spec {
            CryptoSpec::Hash {
                algorithm: Hash::Sha256,
            } => {
                if out_cap < 32 {
                    return Err(ErrorCode::QuotaExceeded);
                }
                // Deterministic 32-byte digest for PKCE S256 guest tests.
                let mut out = [0u8; 32];
                for (i, &b) in input.iter().enumerate() {
                    out[i % 32] = out[i % 32].wrapping_mul(31).wrapping_add(b);
                }
                Ok(out.to_vec())
            }
            _ => Err(ErrorCode::Unsupported),
        }
    }
}

fn win_ev(window: u64, body: HostEvent<Value>) -> HostEvent<Value> {
    scoped_event(window, Generation::default(), body)
}

/// Completes a `Task::HttpStart` + `Task::HttpRead` cycle on `plugin` in `window`.
fn complete_http_json(
    plugin: &mut GDrive,
    host: &mut TestHost,
    window: u64,
    http_op: Id,
    status: u16,
    body_json: Value,
) -> Vec<HostCommand> {
    let stream_id = Id(90_000 + http_op.0);
    let cmds1 = plugin
        .event(
            win_ev(
                window,
                completed_ok(
                    http_op,
                    json!({
                        "state": "response",
                        "stream_handle": stream_id.0.to_string(),
                        "status": status,
                        "url": "https://www.googleapis.com/drive/v3/files",
                        "headers": [["content-type", "application/json"]],
                        "written": null
                    }),
                ),
            ),
            host,
        )
        .unwrap();
    assert!(cmds1.is_empty());

    let (read_op, read_task) = host.pop();
    assert!(
        matches!(read_task, Task::HttpRead { handle, .. } if handle == stream_id),
        "expected HttpRead for {stream_id:?}, got {read_task:?}"
    );
    let blob_id = Id(95_000 + read_op.0);
    host.inner
        .insert_blob(blob_id, serde_json::to_vec(&body_json).unwrap());

    let cmds2 = plugin
        .event(
            win_ev(
                window,
                completed_ok(
                    read_op,
                    json!({
                        "eof": true,
                        "text": false,
                        "blob": blob_id.0.to_string()
                    }),
                ),
            ),
            host,
        )
        .unwrap();
    assert!(
        host.inner.closed.contains(&stream_id),
        "HttpFetch must always close stream_handle after EOF"
    );
    assert!(
        !host.inner.blobs.contains_key(&blob_id),
        "HttpFetch must consume and close completion blob"
    );
    cmds2
}

fn boot_empty() -> (GDrive, TestHost) {
    let mut plugin = GDrive::default();
    let mut host = TestHost::new();
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (load_op, task) = host.pop();
    assert!(matches!(task, Task::StateRead { ref key } if key == "accounts"));
    host.mark_storage_done_if_needed(&task);
    let cmds = plugin
        .event(
            completed_ok(load_op, json!({ "store_value": null, "revision": null })),
            &mut host,
        )
        .unwrap();
    assert!(matches!(cmds.as_slice(), [HostCommand::SetSources { sources }] if sources.is_empty()));
    (plugin, host)
}

#[test]
fn query_escaping_rfc3339_media_classification_and_subtitle_lang_rules() {
    // Backslash MUST be escaped before single quote.
    assert_eq!(
        escape_drive_query_literal(r"Bob's \ '4K'Video"),
        r"Bob\'s \\ \'4K\'Video"
    );
    assert_eq!(escape_drive_query_literal("a\nb\0c"), "abc");

    // RFC 3339 timestamps (UTC Z and positive/negative offsets).
    assert_eq!(parse_rfc3339_epoch_secs("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_rfc3339_epoch_secs("2026-05-12T08:00:00.456+08:00"),
        parse_rfc3339_epoch_secs("2026-05-12T00:00:00Z")
    );

    // Tier 1 extension-first overrides misleading Drive MIMEs; rejects non-media extensions.
    assert_eq!(
        classify_media("Ep01.mkv", "application/octet-stream", false),
        Some(api::MediaClass::Video)
    );
    assert_eq!(
        classify_media("Stream.ts", "application/typescript", false),
        Some(api::MediaClass::Video)
    );
    assert_eq!(
        classify_media("script.js", "video/mp4", false),
        None,
        "known non-media extensions must never fall through to MIME"
    );
    assert_eq!(
        classify_media("index.sub", "application/octet-stream", false),
        None,
        "unsupported VobSub .sub must be rejected"
    );
    // Tier 2 MIME fallback for extensionless uploads, while rejecting Workspace docs & SVG.
    assert_eq!(
        classify_media("Untitled Upload", "video/mp4", true),
        Some(api::MediaClass::Video)
    );
    assert_eq!(
        classify_media("Lossless Track", "audio/flac", false),
        Some(api::MediaClass::Audio)
    );
    assert_eq!(
        classify_media("Vector.unknown", "image/svg+xml", false),
        None
    );
    assert_eq!(
        classify_media("Budget", "application/vnd.google-apps.spreadsheet", false),
        None
    );

    // Strict Attachment.lang validation (`[A-Za-z0-9-]`, 1..=48 B, or None for CJK).
    assert_eq!(normalize_subtitle_lang("zh_CN"), Some("zh-CN".into()));
    assert_eq!(normalize_subtitle_lang("en"), Some("en".into()));
    assert_eq!(normalize_subtitle_lang("简体中文"), None);

    let sidecars = vec![
        api::SidecarCandidate {
            target_id: "sub_zh_id".into(),
            name: "[SubGroup] Movie (2026) [1080p].zh_CN.ass".into(),
            size: Some(256_000),
        },
        api::SidecarCandidate {
            target_id: "sub_cjk_id".into(),
            name: "[SubGroup] Movie (2026) [1080p].简体特效.srt".into(),
            size: Some(64_000),
        },
        api::SidecarCandidate {
            target_id: "sub_oversize".into(),
            name: "[SubGroup] Movie (2026) [1080p].en.ass".into(),
            size: Some(11 * 1024 * 1024), // > 10 MiB cap -> must skip!
        },
        api::SidecarCandidate {
            target_id: "sub_other_ep".into(),
            name: "[SubGroup] Movie (2026) [1080p]2.en.srt".into(), // non-delimited stem -> must skip!
            size: Some(10_000),
        },
    ];
    let matched = match_sidecar_subtitles(
        &sidecars,
        "[SubGroup] Movie (2026) [1080p].mkv",
        "tok_123",
        true,
    );
    assert_eq!(matched.len(), 2);
    assert_eq!(matched[0].id, "sub_0");
    assert!(matched[0].default);
    assert_eq!(matched[0].lang.as_deref(), Some("zh-CN"));
    assert!(matched[0].resource.url.contains("acknowledgeAbuse=true"));
    assert_eq!(matched[1].id, "sub_1");
    assert!(!matched[1].default);
    assert_eq!(
        matched[1].lang, None,
        "CJK suffix must set lang=None so host prepare.rs never fails InvalidArgument"
    );
    assert!(matched[1].label.contains("简体特效"));
}

#[test]
fn vault_secret_2048_byte_guard_compacts_huge_access_token_safely() {
    let huge_at = "ya29.".to_string() + &"A".repeat(1980);
    let sec = AccountSecret {
        client_secret: Some("GOCSPX-secret-1234567890".into()),
        refresh_token: Some("1//0g-refresh-token-value".into()),
        access_token: Some(huge_at),
        expires_at_epoch: Some(1_700_003_600),
    };
    let encoded = sec.encode_for_vault().expect("must compact under 2048B");
    assert!(encoded.len() <= MAX_SECRET_BYTES);
    let roundtrip: AccountSecret = serde_json::from_str(&encoded).unwrap();
    assert_eq!(roundtrip.refresh_token, sec.refresh_token);
    assert_eq!(roundtrip.client_secret, sec.client_secret);
    assert!(
        roundtrip.access_token.is_none(),
        "oversized access_token is dropped from vault JSON and kept in memory TokenCache"
    );

    // Raw oversized access token without a refresh_token is rejected before hitting host vault.
    let uncompactable = AccountSecret {
        client_secret: None,
        refresh_token: None,
        access_token: Some("B".repeat(2100)),
        expires_at_epoch: None,
    };
    assert_eq!(
        uncompactable.encode_for_vault(),
        Err(ErrorCode::QuotaExceeded)
    );
}

#[test]
fn corrupt_accounts_state_fails_closed_and_blocks_overwrites() {
    let mut plugin = GDrive::default();
    let mut host = TestHost::new();
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (load_op, _) = host.pop();

    let err = plugin
        .event(
            completed_ok(
                load_op,
                json!({ "store_value": "{corrupt_json!!!", "revision": "1" }),
            ),
            &mut host,
        )
        .unwrap_err();
    assert_eq!(err, ErrorCode::InvalidArgument);

    // Subsequent modal submit or command must NOT overwrite disk state.
    let cmds = plugin
        .event(
            win_ev(
                1,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: BTreeMap::from([("mode".into(), "token_import".into())]),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(cmds.as_slice(), [HostCommand::ShowToast { .. }]));
    assert!(
        host.inner.tasks.is_empty(),
        "corrupt state must fail-closed with zero StateWrite calls"
    );
}

#[test]
fn multi_account_loopback_and_paste_oauth_dedup_and_multi_window_remove() {
    let (mut plugin, mut host) = boot_empty();

    // 1. Open `add_account` and run Mode 1 (`desktop_loopback`) for Alice.
    let cmds = plugin
        .event(
            win_ev(
                1,
                HostEvent::Command {
                    id: "add_account".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        matches!(cmds.as_slice(), [HostCommand::OpenModal { modal }] if modal.id == ACCOUNT_MODAL_ID)
    );

    let submit_vals = BTreeMap::from([
        ("mode".into(), "desktop_loopback".into()),
        (
            "client_id".into(),
            "alice-desktop.apps.googleusercontent.com".into(),
        ),
        ("client_secret".into(), "GOCSPX-alice".into()),
        ("default_root".into(), "hub".into()),
        ("acknowledge_abuse".into(), "false".into()),
    ]);
    plugin
        .event(
            win_ev(
                1,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: submit_vals.clone(),
                },
            ),
            &mut host,
        )
        .unwrap();

    let (begin_op, begin_task) = host.pop();
    assert!(matches!(
        begin_task,
        Task::BeginAuth {
            ref callback_path,
            issuer: None
        } if callback_path == "/oauth/callback"
    ));

    let cmds = plugin
        .event(
            win_ev(
                1,
                completed_ok(
                    begin_op,
                    json!({
                        "transaction": "77",
                        "redirect_uri": "http://127.0.0.1:54321/oauth/callback",
                        "state": "csrf_state_1",
                        "code_challenge": "challenge_abc",
                        "code_challenge_method": "S256",
                        "expires_in": 300
                    }),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, HostCommand::CopyToClipboard { .. })),
        "Completed turn must NEVER emit CopyToClipboard"
    );

    let (open_op, open_task) = host.pop();
    match open_task {
        Task::OpenAuth {
            transaction: Id(77),
            url,
            origin_grant: None,
        } => {
            let parsed = url::Url::parse(&url).unwrap();
            let qp: BTreeMap<_, _> = parsed.query_pairs().into_owned().collect();
            assert_eq!(
                qp.get("prompt").map(String::as_str),
                Some("consent select_account")
            );
            assert_eq!(qp.get("access_type").map(String::as_str), Some("offline"));
            assert_eq!(
                qp.get("code_challenge_method").map(String::as_str),
                Some("S256")
            );
            assert_eq!(qp.get("state").map(String::as_str), Some("csrf_state_1"));
        }
        other => panic!("expected OpenAuth, got {other:?}"),
    }

    // Explicit user click on copy button DOES emit CopyToClipboard.
    let copy_cmds = plugin
        .event(
            win_ev(
                1,
                HostEvent::Action {
                    id: ACTION_COPY_LOOPBACK_URL.into(),
                    value: None,
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        copy_cmds
            .iter()
            .any(|c| matches!(c, HostCommand::CopyToClipboard { .. }))
    );

    // Complete OpenAuth -> /token -> /about -> 2-phase commit.
    let cmds = plugin
        .event(
            win_ev(
                1,
                completed_ok(
                    open_op,
                    json!({
                        "code": "4/0A_alice_code",
                        "code_verifier": "verifier_xyz",
                        "redirect_uri": "http://127.0.0.1:54321/oauth/callback",
                        "issuer": null
                    }),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, HostCommand::CopyToClipboard { .. }))
    );

    let (tok_op, tok_task) = host.pop();
    assert!(
        matches!(tok_task, Task::HttpStart { ref method, ref url, .. } if method == "POST" && url.contains("oauth2.googleapis.com/token"))
    );
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        tok_op,
        200,
        json!({
            "access_token": "ya29.alice_1",
            "expires_in": 3600,
            "refresh_token": "1//alice_rt_1"
        }),
    );

    let (about_op, about_task) = host.pop();
    assert!(
        matches!(about_task, Task::HttpStart { ref method, ref url, .. } if method == "GET" && url.contains("/drive/v3/about"))
    );
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        about_op,
        200,
        json!({
            "user": {
                "displayName": "Alice Personal",
                "emailAddress": "alice@gmail.com",
                "permissionId": "perm-alice"
            }
        }),
    );

    // Phase 1: SecretWrite (and ONLY 1 storage task in flight!).
    assert_eq!(host.inner.tasks.len(), 1);
    let (sec1_op, sec1_task) = host.pop();
    let alice_cred_1 = match sec1_task {
        Task::SecretWrite {
            bucket: CredentialBucket::Plugin,
            key,
            value: Some(v),
        } => {
            assert!(v.len() <= MAX_SECRET_BYTES);
            key
        }
        other => panic!("expected SecretWrite, got {other:?}"),
    };
    plugin
        .event(
            win_ev(
                1,
                completed_ok(sec1_op, json!({ "stored": true, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();

    // Phase 2: StateWrite("accounts").
    let (st1_op, st1_task) = host.pop();
    assert!(matches!(st1_task, Task::StateWrite { ref key, value: Some(_) } if key == "accounts"));
    let cmds = plugin
        .event(
            win_ev(
                1,
                completed_ok(st1_op, json!({ "stored": true, "revision": "1" })),
            ),
            &mut host,
        )
        .unwrap();
    let alice_id = match &cmds[0] {
        HostCommand::SetSources { sources } => {
            assert_eq!(sources.len(), 1);
            assert_eq!(sources[0].name, "Alice Personal");
            assert_eq!(sources[0].subtitle.as_deref(), Some("alice@gmail.com"));
            assert_eq!(sources[0].badge.as_deref(), Some("GDrive"));
            assert!(sources[0].supports_search && sources[0].configurable && sources[0].removable);
            sources[0].id.clone()
        }
        other => panic!("expected SetSources, got {other:?}"),
    };

    // 2. Add Account 2 (Bob) via Mode 2 (`desktop_paste`).
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Command {
                    id: "add_account".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Action {
                    id: ACTION_SWITCH_MODE.into(),
                    value: Some("desktop_paste".into()),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();

    // Step 2a: Submit with empty `pasted_callback` to generate PKCE link.
    let paste_step1 = plugin
        .event(
            win_ev(
                1,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("mode".into(), "desktop_paste".into()),
                        (
                            "client_id".into(),
                            "bob-desktop.apps.googleusercontent.com".into(),
                        ),
                        ("client_secret".into(), "GOCSPX-bob".into()),
                        ("pasted_callback".into(), "".into()),
                    ]),
                },
            ),
            &mut host,
        )
        .unwrap();
    let auth_link = match &paste_step1[0] {
        HostCommand::OpenModal { modal } => modal
            .widgets
            .iter()
            .find_map(|w| match w {
                Widget::Link { url, .. } => Some(url.clone()),
                _ => None,
            })
            .expect("expected Widget::Link in desktop_paste modal"),
        other => panic!("expected OpenModal, got {other:?}"),
    };
    let parsed_link = url::Url::parse(&auth_link).unwrap();
    let link_qp: BTreeMap<_, _> = parsed_link.query_pairs().into_owned().collect();
    assert_eq!(
        link_qp.get("redirect_uri").map(String::as_str),
        Some(PASTE_REDIRECT_URI)
    );
    let expected_state = link_qp.get("state").unwrap().clone();

    // User clicks copy link button.
    let copy_paste = plugin
        .event(
            win_ev(
                1,
                HostEvent::Action {
                    id: ACTION_COPY_PASTE_URL.into(),
                    value: None,
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        copy_paste
            .iter()
            .any(|c| matches!(c, HostCommand::CopyToClipboard { text } if text == &auth_link))
    );

    // State mismatch in pasted URL must be rejected.
    assert!(
        parse_pasted_auth_input(
            "http://127.0.0.1/?state=wrong_state&code=4%2F0Abob",
            Some(&expected_state)
        )
        .is_err()
    );

    // Step 2b: Paste full redirect URL from browser address bar.
    let pasted_url = format!(
        "http://127.0.0.1/?state={expected_state}&code=4%2F0A_bob_pasted_code&scope=https://www.googleapis.com/auth/drive.readonly"
    );
    plugin
        .event(
            win_ev(
                1,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("mode".into(), "desktop_paste".into()),
                        (
                            "client_id".into(),
                            "bob-desktop.apps.googleusercontent.com".into(),
                        ),
                        ("pasted_callback".into(), pasted_url),
                    ]),
                },
            ),
            &mut host,
        )
        .unwrap();

    let (bob_tok_op, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        bob_tok_op,
        200,
        json!({
            "access_token": "ya29.bob_1",
            "expires_in": 3600,
            "refresh_token": "1//bob_rt_1"
        }),
    );
    let (bob_about_op, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        bob_about_op,
        200,
        json!({
            "user": {
                "displayName": "Bob Work",
                "emailAddress": "bob@workspace.org",
                "permissionId": "perm-bob"
            }
        }),
    );
    let (sec2_op, _) = host.pop();
    plugin
        .event(
            win_ev(
                1,
                completed_ok(sec2_op, json!({ "stored": true, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();
    let (st2_op, _) = host.pop();
    let cmds = plugin
        .event(
            win_ev(
                1,
                completed_ok(st2_op, json!({ "stored": true, "revision": "2" })),
            ),
            &mut host,
        )
        .unwrap();
    let bob_id = match &cmds[0] {
        HostCommand::SetSources { sources } => {
            assert_eq!(sources.len(), 2);
            assert_ne!(sources[0].id, sources[1].id);
            sources[1].id.clone()
        }
        other => panic!("expected 2 sources, got {other:?}"),
    };

    // 3. Re-login Alice (`perm-alice`) via token_import rclone JSON -> updates Alice in place
    // and rotates `alice_cred_1` -> `alice_cred_2` -> deletes `alice_cred_1` sequentially!
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Command {
                    id: "add_account".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let rclone_blob = json!({
        "access_token": "ya29.old",
        "token_type": "Bearer",
        "refresh_token": "1//alice_rt_rotated",
        "expiry": "2026-12-07T00:00:00Z"
    })
    .to_string();
    plugin
        .event(
            win_ev(
                1,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("mode".into(), "token_import".into()),
                        ("token_kind".into(), "refresh_token".into()),
                        (
                            "client_id".into(),
                            "alice-desktop.apps.googleusercontent.com".into(),
                        ),
                        ("client_secret".into(), "GOCSPX-alice".into()),
                        ("token_payload".into(), rclone_blob),
                    ]),
                },
            ),
            &mut host,
        )
        .unwrap();
    let (re_tok_op, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        re_tok_op,
        200,
        json!({ "access_token": "ya29.alice_2", "expires_in": 3600 }),
    );
    let (re_about_op, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        re_about_op,
        200,
        json!({
            "user": {
                "displayName": "Alice Personal",
                "emailAddress": "ALICE@gmail.com",
                "permissionId": "perm-alice"
            }
        }),
    );
    let (sec_rot_op, sec_rot_task) = host.pop();
    let alice_cred_2 = match sec_rot_task {
        Task::SecretWrite {
            key,
            value: Some(_),
            ..
        } => key,
        other => panic!("expected new SecretWrite, got {other:?}"),
    };
    assert_ne!(
        alice_cred_1, alice_cred_2,
        "2-phase commit must mint a distinct credential key"
    );
    plugin
        .event(
            win_ev(
                1,
                completed_ok(sec_rot_op, json!({ "stored": true, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();
    let (st_rot_op, _) = host.pop();
    let cmds = plugin
        .event(
            win_ev(
                1,
                completed_ok(st_rot_op, json!({ "stored": true, "revision": "3" })),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        matches!(&cmds[0], HostCommand::SetSources { sources } if sources.len() == 2 && sources[0].id == alice_id)
    );
    // Old secret key cleanup is now pumped as the single in-flight storage task.
    let (del_old_op, del_old_task) = host.pop();
    assert!(
        matches!(del_old_task, Task::SecretWrite { ref key, value: None, .. } if key == &alice_cred_1)
    );
    plugin
        .event(
            win_ev(
                1,
                completed_ok(del_old_op, json!({ "stored": true, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();

    // 4. Open `manage_accounts` on Window 1, while Window 2 opens Configure on Alice.
    let manage_cmds = plugin
        .event(
            win_ev(
                1,
                HostEvent::Command {
                    id: "manage_accounts".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        matches!(manage_cmds.as_slice(), [HostCommand::OpenModal { modal }] if modal.id == MANAGE_MODAL_ID)
    );

    plugin
        .event(
            win_ev(
                2,
                HostEvent::SourceManage {
                    source_id: alice_id.clone(),
                    action: SourceManageAction::Configure,
                },
            ),
            &mut host,
        )
        .unwrap();

    // Remove Alice from Window 1's `manage_accounts` modal -> must clear Window 2's `editing`!
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Action {
                    id: format!("{PREFIX_REMOVE_ACCOUNT}{alice_id}"),
                    value: None,
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (rm_state_op, _) = host.pop();
    let rm_cmds = plugin
        .event(
            win_ev(
                1,
                completed_ok(rm_state_op, json!({ "stored": true, "revision": "4" })),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        matches!(&rm_cmds[0], HostCommand::SetSources { sources } if sources.len() == 1 && sources[0].id == bob_id)
    );
    let (rm_sec_op, rm_sec_task) = host.pop();
    assert!(
        matches!(rm_sec_task, Task::SecretWrite { ref key, value: None, .. } if key == &alice_cred_2)
    );
    plugin
        .event(
            win_ev(
                1,
                completed_ok(rm_sec_op, json!({ "stored": true, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();

    // Window 2 submitting stale `settings_only` modal after Alice was removed cannot resurrect Alice!
    let stale_submit = plugin
        .event(
            win_ev(
                2,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("mode".into(), "settings_only".into()),
                        ("display_name".into(), "Resurrected Alice".into()),
                    ]),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        stale_submit.as_slice(),
        [HostCommand::ShowToast { .. }]
    ));
    assert!(host.inner.tasks.is_empty());
    assert_eq!(host.peak_in_flight_storage, 1);
}

#[test]
fn device_code_view_timer_slow_down_backoff_and_access_token_import_expiry() {
    let (mut plugin, mut host) = boot_empty();

    // Open `add_account` -> `device_code` mode.
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Command {
                    id: "add_account".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            win_ev(
                1,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("mode".into(), "device_code".into()),
                        (
                            "client_id".into(),
                            "tv-client.apps.googleusercontent.com".into(),
                        ),
                        ("client_secret".into(), "GOCSPX-tv".into()),
                    ]),
                },
            ),
            &mut host,
        )
        .unwrap();

    let (dev_op, dev_task) = host.pop();
    assert!(matches!(dev_task, Task::HttpStart { ref url, .. } if url.contains("/device/code")));
    let modal_cmds = complete_http_json(
        &mut plugin,
        &mut host,
        1,
        dev_op,
        200,
        json!({
            "device_code": "dev_code_secret_123",
            "user_code": "ABCD-EFGH",
            "verification_url": "https://www.google.com/device",
            "expires_in": 1800,
            "interval": 5
        }),
    );
    assert!(
        !modal_cmds
            .iter()
            .any(|c| matches!(c, HostCommand::CopyToClipboard { .. }))
    );
    match &modal_cmds[0] {
        HostCommand::OpenModal { modal } => {
            let timer = modal.timer.as_ref().expect("expected ViewTimer");
            assert_eq!(timer.interval_ms, 5_000);
            assert_eq!(timer.action_id, POLL_DEVICE_ACTION_ID);
        }
        other => panic!("expected OpenModal with timer, got {other:?}"),
    }

    // User clicks copy device code button -> CopyToClipboard("ABCD-EFGH").
    let copy_cmds = plugin
        .event(
            win_ev(
                1,
                HostEvent::Action {
                    id: ACTION_COPY_DEVICE_CODE.into(),
                    value: None,
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        copy_cmds
            .iter()
            .any(|c| matches!(c, HostCommand::CopyToClipboard { text } if text == "ABCD-EFGH"))
    );

    // Tick 1: `slow_down` -> interval backs off from 5000ms to 10000ms, zero CopyToClipboard!
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Action {
                    id: POLL_DEVICE_ACTION_ID.into(),
                    value: None,
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (poll1_op, _) = host.pop();
    let backoff_cmds = complete_http_json(
        &mut plugin,
        &mut host,
        1,
        poll1_op,
        400,
        json!({ "error": "slow_down" }),
    );
    match &backoff_cmds[0] {
        HostCommand::OpenModal { modal } => {
            assert_eq!(modal.timer.as_ref().unwrap().interval_ms, 10_000);
        }
        other => panic!("expected updated ViewTimer modal, got {other:?}"),
    }

    // Tick 2: `200 OK` -> /about -> commits DeviceCode account.
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Action {
                    id: POLL_DEVICE_ACTION_ID.into(),
                    value: None,
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (poll2_op, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        poll2_op,
        200,
        json!({
            "access_token": "ya29.tv_token",
            "expires_in": 3600,
            "refresh_token": "1//tv_rt"
        }),
    );
    let (tv_about_op, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        tv_about_op,
        200,
        json!({
            "user": {
                "displayName": "Living Room TV",
                "emailAddress": "tv@family.org",
                "permissionId": "perm-tv"
            }
        }),
    );
    let (tv_sec_op, _) = host.pop();
    plugin
        .event(
            win_ev(
                1,
                completed_ok(tv_sec_op, json!({ "stored": true, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();
    let (tv_st_op, _) = host.pop();
    plugin
        .event(
            win_ev(
                1,
                completed_ok(tv_st_op, json!({ "stored": true, "revision": "1" })),
            ),
            &mut host,
        )
        .unwrap();

    // Mode 4b: Raw Access Token import ("Bearer ya29.raw_temp") + 401 expiry prompt.
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Command {
                    id: "add_account".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            win_ev(
                1,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("mode".into(), "token_import".into()),
                        ("token_kind".into(), "access_token".into()),
                        ("token_payload".into(), "Bearer ya29.raw_temp_token".into()),
                    ]),
                },
            ),
            &mut host,
        )
        .unwrap();
    let (raw_about_op, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        raw_about_op,
        200,
        json!({
            "user": {
                "displayName": "Temp Guest",
                "emailAddress": "temp@example.com",
                "permissionId": "perm-temp"
            }
        }),
    );
    let (raw_sec_op, _) = host.pop();
    plugin
        .event(
            win_ev(
                1,
                completed_ok(raw_sec_op, json!({ "stored": true, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();
    let (raw_st_op, _) = host.pop();
    let cmds = plugin
        .event(
            win_ev(
                1,
                completed_ok(raw_st_op, json!({ "stored": true, "revision": "2" })),
            ),
            &mut host,
        )
        .unwrap();
    let temp_id = match &cmds[0] {
        HostCommand::SetSources { sources } => sources[1].id.clone(),
        other => panic!("expected SetSources, got {other:?}"),
    };

    // Browse `v:mydrive` on `temp_id` when token returns 401 -> returns unauthenticated SourcePage!
    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(501),
                    source_id: temp_id.clone(),
                    folder_id: Some("v:mydrive".into()),
                    page: None,
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    let (ls_op, _) = host.pop();
    let expired_cmds = complete_http_json(
        &mut plugin,
        &mut host,
        1,
        ls_op,
        401,
        json!({ "error": { "code": 401, "message": "Invalid Credentials" } }),
    );
    assert!(
        expired_cmds
            .iter()
            .any(|c| matches!(c, HostCommand::SetSources { sources } if sources.iter().any(|s| s.id == temp_id && s.requires_auth)))
    );
    assert!(
        expired_cmds
            .iter()
            .any(|c| matches!(c, HostCommand::ProvideSourcePage { request_id: Id(501), page } if !page.authenticated && page.auth_hint.is_some()))
    );
}

#[test]
fn serial_storage_queue_coalesced_refresh_401_retry_and_drive_v3_streaming() {
    let mut plugin = GDrive::default();
    let mut host = TestHost::new();
    // Seed 2 cold accounts (`gdrive-a1`, `gdrive-b2`) on Init so neither secret is in memory yet.
    let seeded_state = serde_json::to_string(&config::AccountsState {
        schema: 1,
        accounts: vec![
            config::AccountRecord {
                account_id: "gdrive-a1".into(),
                email: "a1@example.com".into(),
                display_name: "Account One".into(),
                permission_id: Some("p1".into()),
                client_id: "cid-1".into(),
                auth_mode: AuthMode::DesktopLoopback,
                default_root: RootPreference::MyDrive,
                acknowledge_abuse: true,
                credential_key: "cred.11111111111111111111111111111111".into(),
                needs_reauth: false,
            },
            config::AccountRecord {
                account_id: "gdrive-b2".into(),
                email: "b2@example.com".into(),
                display_name: "Account Two".into(),
                permission_id: Some("p2".into()),
                client_id: "cid-2".into(),
                auth_mode: AuthMode::DesktopPaste,
                default_root: RootPreference::Hub,
                acknowledge_abuse: false,
                credential_key: "cred.22222222222222222222222222222222".into(),
                needs_reauth: false,
            },
        ],
    })
    .unwrap();

    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (init_op, _) = host.pop();
    plugin
        .event(
            completed_ok(
                init_op,
                json!({ "store_value": seeded_state, "revision": "1" }),
            ),
            &mut host,
        )
        .unwrap();

    // Zero-network Virtual Hub on Account Two (`default_root == Hub`, `folder_id: None`).
    let hub_cmds = plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(10),
                    source_id: "gdrive-b2".into(),
                    folder_id: None,
                    page: None,
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        host.inner.tasks.is_empty(),
        "Virtual hub must make 0 network/vault calls"
    );
    match &hub_cmds[0] {
        HostCommand::ProvideSourcePage {
            request_id: Id(10),
            page,
        } => {
            assert_eq!(page.source_id, "gdrive-b2");
            assert_eq!(page.folder_id, None, "must echo exact requested folder_id");
            assert_eq!(page.entries.len(), 4);
        }
        other => panic!("expected hub page, got {other:?}"),
    }

    // Issue concurrent cold `SourceBrowse` across Account One AND Account Two before SecretRead finishes!
    // TestHost asserts `in_flight_storage == 0` on submit, proving strict 1-in-flight serialization!
    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(101),
                    source_id: "gdrive-a1".into(),
                    folder_id: None, // default_root = MyDrive -> must still echo folder_id: None!
                    page: None,
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    // Also queue a concurrent SourceResolve on `gdrive-a1` (will coalesce onto the same single-flight refresh!)
    // AND a cold SourceBrowse on `gdrive-b2` in Window 2!
    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceResolve {
                    request_id: Id(102),
                    source_id: "gdrive-a1".into(),
                    folder_id: None,
                    entry_id: "file:shortcut_hop_1".into(),
                    variant: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            win_ev(
                2,
                HostEvent::SourceBrowse {
                    request_id: Id(201),
                    source_id: "gdrive-b2".into(),
                    folder_id: Some("v:drives".into()),
                    page: None,
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();

    // Only 1 SecretRead (`cred.1111...`) was submitted; `cred.2222...` is queued behind it!
    assert_eq!(host.inner.tasks.len(), 1);
    let (sec_a1_op, sec_a1_task) = host.pop();
    assert!(
        matches!(sec_a1_task, Task::SecretRead { ref key, .. } if key == "cred.11111111111111111111111111111111")
    );

    // Return an expired token for `gdrive-a1` (expires_at_epoch = 1_700_000_100, TTL = 100s < 300s/2700s).
    let a1_secret = serde_json::to_string(&AccountSecret {
        client_secret: Some("GOCSPX-1".into()),
        refresh_token: Some("1//rt_a1".into()),
        access_token: Some("ya29.stale_a1".into()),
        expires_at_epoch: Some(1_700_000_100),
    })
    .unwrap();
    plugin
        .event(
            win_ev(
                1,
                completed_ok(
                    sec_a1_op,
                    json!({ "store_value": a1_secret, "revision": null }),
                ),
            ),
            &mut host,
        )
        .unwrap();

    // Completing `sec_a1_op` MUST:
    // 1. Coalesce BOTH `Id(101)` (Browse) and `Id(102)` (Resolve) onto ONE single `/token` HTTP request!
    // 2. Pump `SecretRead` for `gdrive-b2` (`cred.2222...`)!
    assert_eq!(host.inner.tasks.len(), 2);
    let (refresh_op, refresh_task) = host.pop();
    assert!(
        matches!(refresh_task, Task::HttpStart { ref method, ref url, .. } if method == "POST" && url.contains("/token"))
    );
    let (sec_b2_op, sec_b2_task) = host.pop();
    assert!(
        matches!(sec_b2_task, Task::SecretRead { ref key, .. } if key == "cred.22222222222222222222222222222222")
    );

    // Finish `gdrive-b2` SecretRead + Shared Drives listing in Window 2, then cancel it via RequestCancelled.
    let b2_secret = serde_json::to_string(&AccountSecret {
        client_secret: Some("GOCSPX-2".into()),
        refresh_token: Some("1//rt_b2".into()),
        access_token: Some("ya29.fresh_b2".into()),
        expires_at_epoch: Some(1_700_003_600),
    })
    .unwrap();
    plugin
        .event(
            win_ev(
                2,
                completed_ok(
                    sec_b2_op,
                    json!({ "store_value": b2_secret, "revision": null }),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (b2_drives_op, b2_drives_task) = host.pop();
    assert!(
        matches!(b2_drives_task, Task::HttpStart { ref url, .. } if url.contains("/drive/v3/drives"))
    );
    plugin
        .event(
            win_ev(
                2,
                HostEvent::RequestCancelled {
                    request_id: Id(201),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        host.inner.closed.contains(&b2_drives_op),
        "RequestCancelled must close in-flight HTTP task handle"
    );

    // Complete the single coalesced `/token` refresh for `gdrive-a1` (with rotated refresh_token!).
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        refresh_op,
        200,
        json!({
            "access_token": "ya29.refreshed_a1",
            "expires_in": 3600,
            "refresh_token": "1//rt_a1_rotated"
        }),
    );

    // Expect: rotated refresh_token `SecretWrite` + `Id(101)` `files.list` + `Id(102)` `files.get`!
    assert_eq!(host.inner.tasks.len(), 3);
    let (rot_sec_op, rot_sec_task) = host.pop();
    assert!(matches!(rot_sec_task, Task::SecretWrite { .. }));
    let (browse_op1, browse_task1) = host.pop();
    assert!(
        matches!(browse_task1, Task::HttpStart { ref url, .. } if url.contains("/drive/v3/files?"))
    );
    let (resolve_get1, resolve_task1) = host.pop();
    assert!(
        matches!(resolve_task1, Task::HttpStart { ref url, .. } if url.contains("/drive/v3/files/shortcut_hop_1"))
    );

    plugin
        .event(
            win_ev(
                1,
                completed_ok(rot_sec_op, json!({ "stored": true, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();

    // Test sparse-page hopping on `Id(101)`: Page 1 has only a Google Doc + `nextPageToken: "tok_p2"`.
    let hop_cmds = complete_http_json(
        &mut plugin,
        &mut host,
        1,
        browse_op1,
        200,
        json!({
            "nextPageToken": "tok_p2",
            "files": [
                {
                    "id": "doc_1",
                    "name": "Notes",
                    "mimeType": "application/vnd.google-apps.document"
                }
            ]
        }),
    );
    assert!(
        hop_cmds.is_empty(),
        "sparse page must hop automatically without flashing blank page"
    );
    let (browse_op2, browse_task2) = host.pop();
    assert!(
        matches!(browse_task2, Task::HttpStart { ref url, .. } if url.contains("pageToken=tok_p2"))
    );

    // Page 2 returns a 401 once -> plugin automatically refreshes once and retries!
    let retry_401_cmds = complete_http_json(
        &mut plugin,
        &mut host,
        1,
        browse_op2,
        401,
        json!({ "error": { "code": 401, "message": "Token revoked at edge" } }),
    );
    assert!(retry_401_cmds.is_empty());
    let (retry_rf_op, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        retry_rf_op,
        200,
        json!({ "access_token": "ya29.refreshed_a1_v2", "expires_in": 3600 }),
    );
    let (browse_op3, _) = host.pop();
    let page_cmds = complete_http_json(
        &mut plugin,
        &mut host,
        1,
        browse_op3,
        200,
        json!({
            "files": [
                {
                    "id": "sc_folder",
                    "name": "Anime Shortcut",
                    "mimeType": "application/vnd.google-apps.shortcut",
                    "shortcutDetails": {
                        "targetId": "target_folder_99",
                        "targetMimeType": "application/vnd.google-apps.folder"
                    }
                },
                {
                    "id": "vid_real_1",
                    "name": "Episode 1.mkv",
                    "mimeType": "application/octet-stream",
                    "size": "104857600",
                    "modifiedTime": "2026-05-12T00:00:00Z",
                    "videoMediaMetadata": { "width": 3840, "height": 2160, "durationMillis": "1420000" }
                }
            ]
        }),
    );
    match &page_cmds[0] {
        HostCommand::ProvideSourcePage {
            request_id: Id(101),
            page,
        } => {
            assert_eq!(page.source_id, "gdrive-a1");
            assert_eq!(
                page.folder_id, None,
                "default_root=MyDrive MUST echo requested folder_id=None"
            );
            assert_eq!(page.parent_id.as_deref(), Some("v:hub"));
            assert_eq!(page.entries.len(), 2);
            assert_eq!(page.entries[0].id, "dir:target_folder_99");
            assert_eq!(page.entries[0].kind, SourceEntryKind::Folder);
            assert_eq!(page.entries[1].id, "file:vid_real_1");
            assert_eq!(page.entries[1].kind, SourceEntryKind::Video);
            assert_eq!(page.entries[1].badge.as_deref(), Some("4K"));
        }
        other => panic!("expected ProvideSourcePage, got {other:?}"),
    }

    // Complete 2-hop shortcut resolution on `Id(102)`: `shortcut_hop_1` -> `shortcut_hop_2` -> `vid_real_1`!
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        resolve_get1,
        200,
        json!({
            "id": "shortcut_hop_1",
            "name": "Link 1",
            "mimeType": "application/vnd.google-apps.shortcut",
            "shortcutDetails": {
                "targetId": "shortcut_hop_2",
                "targetMimeType": "application/vnd.google-apps.shortcut"
            }
        }),
    );
    let (resolve_get2, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        resolve_get2,
        200,
        json!({
            "id": "shortcut_hop_2",
            "name": "Link 2",
            "mimeType": "application/vnd.google-apps.shortcut",
            "shortcutDetails": {
                "targetId": "vid_real_1",
                "targetMimeType": "video/x-matroska"
            }
        }),
    );
    let (resolve_get3, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        resolve_get3,
        200,
        json!({
            "id": "vid_real_1",
            "name": "Episode 1.mkv",
            "mimeType": "video/x-matroska",
            "size": "104857600",
            "parents": ["parent_dir_42"],
            "videoMediaMetadata": { "durationMillis": "1420000" },
            "capabilities": { "canDownload": true }
        }),
    );

    // Parent folder sibling + sidecar discovery call.
    let (parent_ls_op, parent_ls_task) = host.pop();
    assert!(
        matches!(parent_ls_task, Task::HttpStart { ref url, .. } if url.contains("parent_dir_42"))
    );
    let stream_cmds = complete_http_json(
        &mut plugin,
        &mut host,
        1,
        parent_ls_op,
        200,
        json!({
            "files": [
                {
                    "id": "vid_real_1",
                    "name": "Episode 1.mkv",
                    "mimeType": "video/x-matroska",
                    "videoMediaMetadata": { "durationMillis": "1420000" }
                },
                {
                    "id": "vid_real_2",
                    "name": "Episode 2.mkv",
                    "mimeType": "video/x-matroska",
                    "videoMediaMetadata": { "durationMillis": "1450000" }
                },
                {
                    "id": "sub_1_id",
                    "name": "Episode 1.zh-CN.ass",
                    "mimeType": "text/plain",
                    "size": "42000"
                }
            ]
        }),
    );

    match &stream_cmds[0] {
        HostCommand::ResolveStream {
            request_id: Id(102),
            media,
        } => {
            assert_eq!(media.stream.source_id.as_deref(), Some("gdrive-a1"));
            assert_eq!(
                media.stream.entry_id.as_deref(),
                Some("file:shortcut_hop_1")
            );
            assert_eq!(media.stream.kind, Some(SourceEntryKind::Video));
            assert_eq!(media.stream.subtitles.len(), 1);
            assert_eq!(media.stream.subtitles[0].id, "sub_0");
            assert_eq!(media.stream.subtitles[0].lang.as_deref(), Some("zh-CN"));
            assert_eq!(media.playlist.len(), 2);

            match &media.stream.source {
                StreamSource::DirectHttp { primary, .. } => {
                    assert!(primary.url.contains("files/vid_real_1"));
                    assert!(primary.url.contains("alt=media"));
                    assert!(primary.url.contains("supportsAllDrives=true"));
                    assert!(primary.url.contains("acknowledgeAbuse=true"));
                    assert_eq!(primary.headers.len(), 1);
                    assert_eq!(primary.headers[0].0, "Authorization");
                    assert!(primary.headers[0].1.starts_with("Bearer "));
                }
                other => panic!("expected DirectHttp, got {other:?}"),
            }
        }
        other => panic!("expected ResolveStream, got {other:?}"),
    }

    // Proactive Resolve Refresh (< 2700s remaining TTL): advance clock by 1500s (remaining ~2070s < 2700s).
    // SourceBrowse (> 300s) uses cached token directly, while SourceResolve (< 2700s) refreshes first!
    host.inner.clock_ms += 1_500_000;
    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(301),
                    source_id: "gdrive-a1".into(),
                    folder_id: Some("sd:team_drive_1".into()),
                    page: None,
                    query: Some(" movie's \\ clip ".into()),
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    let (_, search_task) = host.pop();
    match search_task {
        Task::HttpStart { method, url, .. } => {
            assert_eq!(method, "GET");
            assert!(
                url.contains("/drive/v3/files"),
                "2070s TTL > 300s must NOT refresh on SourceBrowse: {url}"
            );
            let parsed = url::Url::parse(&url).unwrap();
            let qp: BTreeMap<_, _> = parsed.query_pairs().into_owned().collect();
            assert_eq!(qp.get("corpora").map(String::as_str), Some("drive"));
            assert_eq!(qp.get("driveId").map(String::as_str), Some("team_drive_1"));
            assert_eq!(
                qp.get("q").map(String::as_str),
                Some(r"name contains 'movie\'s \\ clip' and trashed = false")
            );
        }
        other => panic!("expected direct search GET, got {other:?}"),
    }

    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceResolve {
                    request_id: Id(302),
                    source_id: "gdrive-a1".into(),
                    folder_id: None,
                    entry_id: "file:vid_real_1".into(),
                    variant: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (_, proactive_rf_task) = host.pop();
    assert!(
        matches!(proactive_rf_task, Task::HttpStart { ref method, ref url, .. } if method == "POST" && url.contains("/token")),
        "2070s TTL < 2700s MUST proactively refresh before SourceResolve!"
    );
    assert_eq!(host.peak_in_flight_storage, 1);
}

#[test]
fn distinct_alias_creates_separate_account_and_enforces_24_account_cap() {
    let (mut plugin, mut host) = boot_empty();

    for alias in ["", "Alice 影视副库"] {
        plugin
            .event(
                win_ev(
                    1,
                    HostEvent::Command {
                        id: "add_account".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        plugin
            .event(
                win_ev(
                    1,
                    HostEvent::ModalSubmit {
                        id: ACCOUNT_MODAL_ID.into(),
                        values: BTreeMap::from([
                            ("mode".into(), "token_import".into()),
                            ("token_kind".into(), "access_token".into()),
                            ("display_name".into(), alias.into()),
                            ("token_payload".into(), "ya29.same_google_user".into()),
                        ]),
                    },
                ),
                &mut host,
            )
            .unwrap();
        let (about_op, _) = host.pop();
        complete_http_json(
            &mut plugin,
            &mut host,
            1,
            about_op,
            200,
            json!({
                "user": {
                    "displayName": "Alice Main",
                    "emailAddress": "alice@gmail.com",
                    "permissionId": "perm-alice"
                }
            }),
        );
        let (sec_op, _) = host.pop();
        plugin
            .event(
                win_ev(
                    1,
                    completed_ok(sec_op, json!({ "stored": true, "revision": null })),
                ),
                &mut host,
            )
            .unwrap();
        let (st_op, _) = host.pop();
        let cmds = plugin
            .event(
                win_ev(
                    1,
                    completed_ok(st_op, json!({ "stored": true, "revision": "1" })),
                ),
                &mut host,
            )
            .unwrap();
        if !alias.is_empty() {
            assert!(
                matches!(&cmds[0], HostCommand::SetSources { sources } if sources.len() == 2 && sources[1].name == "Alice 影视副库"),
                "distinct custom alias must create a separate SourceDescriptor"
            );
        }
    }

    // Seed 24 accounts and verify the 24-account cap blocks adding a 25th.
    let mut plugin_full = GDrive::default();
    let mut host_full = TestHost::new();
    let full_accounts: Vec<config::AccountRecord> = (0..24)
        .map(|i| config::AccountRecord {
            account_id: format!("gdrive-acct{i:02}"),
            email: format!("u{i}@example.com"),
            display_name: format!("User {i}"),
            permission_id: Some(format!("p{i}")),
            client_id: "cid".into(),
            auth_mode: AuthMode::AccessToken,
            default_root: RootPreference::Hub,
            acknowledge_abuse: false,
            credential_key: format!("cred.{i:032x}"),
            needs_reauth: false,
        })
        .collect();
    let raw_full = serde_json::to_string(&config::AccountsState {
        schema: 1,
        accounts: full_accounts,
    })
    .unwrap();
    plugin_full
        .event(init_event(Role::Control), &mut host_full)
        .unwrap();
    let (init_op, _) = host_full.pop();
    plugin_full
        .event(
            completed_ok(init_op, json!({ "store_value": raw_full, "revision": "1" })),
            &mut host_full,
        )
        .unwrap();
    let cap_cmds = plugin_full
        .event(
            win_ev(
                1,
                HostEvent::Command {
                    id: "add_account".into(),
                    snapshot: None,
                },
            ),
            &mut host_full,
        )
        .unwrap();
    assert!(
        matches!(cap_cmds.as_slice(), [HostCommand::ShowToast { message }] if message.contains("24"))
    );
}

#[test]
fn local_overflow_sub_paging_and_structured_drive_and_oauth_error_translation() {
    // 1. Verify structured Drive v3 error translations & OAuth invalid_scope / invalid_grant.
    let abuse_err = api::translate_drive_error(
        403,
        br#"{"error":{"code":403,"message":"Abusive","errors":[{"reason":"cannotDownloadAbusiveFile"}]}}"#,
        false,
    );
    assert!(abuse_err.message.contains("acknowledgeAbuse"));

    let quota_err = api::translate_drive_error(
        403,
        br#"{"error":{"code":403,"message":"Quota","errors":[{"reason":"downloadQuotaExceeded"}]}}"#,
        false,
    );
    assert!(quota_err.message.contains("24h"));

    let rate_err = api::translate_drive_error(429, br#"{}"#, false);
    assert!(rate_err.message.contains("频繁"));

    let not_found_err = api::translate_drive_error(404, br#"{}"#, false);
    assert!(not_found_err.message.contains("不存在"));

    let (code, scope_msg) = auth::translate_oauth_error(
        400,
        br#"{"error":"invalid_scope","error_description":"Not authorized for drive.readonly"}"#,
        true,
    );
    assert_eq!(code, "invalid_scope");
    assert!(scope_msg.contains("drive.file"));

    // 2. Verify local overflow sub-paging when 100 entries with long thumbnail URLs exceed 40 KiB.
    let mut plugin = GDrive::default();
    let mut host = TestHost::new();
    let state_json = serde_json::to_string(&config::AccountsState {
        schema: 1,
        accounts: vec![config::AccountRecord {
            account_id: "gdrive-ov".into(),
            email: "ov@example.com".into(),
            display_name: "Overflow Test".into(),
            permission_id: Some("pov".into()),
            client_id: String::new(),
            auth_mode: AuthMode::AccessToken,
            default_root: RootPreference::Hub,
            acknowledge_abuse: false,
            credential_key: "cred.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            needs_reauth: false,
        }],
    })
    .unwrap();
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (init_op, _) = host.pop();
    plugin
        .event(
            completed_ok(
                init_op,
                json!({ "store_value": state_json, "revision": "1" }),
            ),
            &mut host,
        )
        .unwrap();

    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(701),
                    source_id: "gdrive-ov".into(),
                    folder_id: Some("v:mydrive".into()),
                    page: None,
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    let (sec_op, _) = host.pop();
    let sec_json = serde_json::to_string(&AccountSecret {
        access_token: Some("ya29.ov_tok".into()),
        ..Default::default()
    })
    .unwrap();
    plugin
        .event(
            win_ev(
                1,
                completed_ok(sec_op, json!({ "store_value": sec_json, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();
    let (ls_op, _) = host.pop();

    let long_thumb = format!("https://lh3.googleusercontent.com/{}", "x".repeat(360));
    let files: Vec<Value> = (0..100)
        .map(|i| {
            json!({
                "id": format!("fid_{i:03}"),
                "name": format!("Long_Series_Title_Episode_{i:03}_1080p_BluRay.mkv"),
                "mimeType": "video/x-matroska",
                "size": "1024",
                "thumbnailLink": long_thumb,
            })
        })
        .collect();
    let p1_cmds = complete_http_json(
        &mut plugin,
        &mut host,
        1,
        ls_op,
        200,
        json!({
            "nextPageToken": "drive_cursor_after_100",
            "files": files
        }),
    );
    let (p1_count, local_cursor) = match &p1_cmds[0] {
        HostCommand::ProvideSourcePage { page, .. } => {
            assert!(page.entries.len() < 100);
            let cur = page
                .next_page
                .clone()
                .expect("expected local overflow cursor");
            assert!(cur.starts_with("local:"));
            (page.entries.len(), cur)
        }
        other => panic!("expected page 1, got {other:?}"),
    };

    // Request page 2 with `local_cursor` -> served from memory without network call, chaining to `drive_cursor_after_100`!
    let p2_cmds = plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(702),
                    source_id: "gdrive-ov".into(),
                    folder_id: Some("v:mydrive".into()),
                    page: Some(local_cursor),
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(host.inner.tasks.is_empty());
    match &p2_cmds[0] {
        HostCommand::ProvideSourcePage { page, .. } => {
            assert_eq!(p1_count + page.entries.len(), 100);
            assert_eq!(page.next_page.as_deref(), Some("drive_cursor_after_100"));
        }
        other => panic!("expected page 2, got {other:?}"),
    }
}

#[test]
fn generation_revocation_never_closes_revoked_handles_and_recovers_interrupted_state_write() {
    let (mut plugin, mut host) = boot_empty();

    // Start an access-token import and advance to Phase 2 (`StateWrite`), then revoke window 1's context!
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Command {
                    id: "add_account".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            win_ev(
                1,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("mode".into(), "token_import".into()),
                        ("token_kind".into(), "access_token".into()),
                        ("token_payload".into(), "ya29.revoked_test".into()),
                    ]),
                },
            ),
            &mut host,
        )
        .unwrap();
    let (about_op, _) = host.pop();
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        about_op,
        200,
        json!({
            "user": {
                "displayName": "Revoke User",
                "emailAddress": "revoke@example.com",
                "permissionId": "perm-rev"
            }
        }),
    );
    let (sec_op, _) = host.pop();
    plugin
        .event(
            win_ev(
                1,
                completed_ok(sec_op, json!({ "stored": true, "revision": null })),
            ),
            &mut host,
        )
        .unwrap();

    // `StateWrite` is now in flight on Window 1 (`gen0`). Do NOT pop/complete it; advance Window 1 to `context: Id(2)`!
    let (in_flight_state_op, state_task) = host.pop();
    assert!(matches!(state_task, Task::StateWrite { .. }));
    // Put `in_flight_storage` back to 0 since the host itself revokes the scope before delivering `gen_new`.
    let closed_before = host.inner.closed.len();

    let gen_new = Generation {
        media: Id(0),
        seek: Id(0),
        context: Id(2),
    };
    let cmds = plugin
        .event(
            scoped_event(
                1,
                gen_new,
                HostEvent::Command {
                    id: "manage_accounts".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(
        host.inner.closed.len(),
        closed_before,
        "revoked generation handles must NEVER be passed to host.close"
    );
    assert!(!host.inner.closed.contains(&in_flight_state_op));
    // Plugin must force a reload (`StateRead("accounts")`) instead of assuming whether `StateWrite` landed.
    assert!(matches!(cmds.as_slice(), [HostCommand::ShowToast { .. }]));
    let (_, reload_task) = host.pop();
    assert!(matches!(reload_task, Task::StateRead { ref key } if key == "accounts"));
}

#[test]
fn media_or_seek_generation_advance_preserves_in_flight_storage_and_loopback_oauth() {
    let mut plugin = GDrive::default();
    let mut host = TestHost::new();

    // Seed 1 cold account (`gdrive-cold`) so a `SecretRead` can be kept in flight across a media/seek advance.
    let seeded = serde_json::to_string(&config::AccountsState {
        schema: 1,
        accounts: vec![config::AccountRecord {
            account_id: "gdrive-cold".into(),
            email: "cold@example.com".into(),
            display_name: "Cold Account".into(),
            permission_id: Some("pcold".into()),
            client_id: String::new(),
            auth_mode: AuthMode::AccessToken,
            default_root: RootPreference::Hub,
            acknowledge_abuse: false,
            credential_key: "cred.cccccccccccccccccccccccccccccccc".into(),
            needs_reauth: false,
        }],
    })
    .unwrap();
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (init_op, _) = host.pop();
    plugin
        .event(
            completed_ok(init_op, json!({ "store_value": seeded, "revision": "1" })),
            &mut host,
        )
        .unwrap();

    // 1. Start an active `desktop_loopback` `BeginAuth` -> `OpenAuth` listener in Window 1 (`gen0`).
    plugin
        .event(
            win_ev(
                1,
                HostEvent::Command {
                    id: "add_account".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            win_ev(
                1,
                HostEvent::ModalSubmit {
                    id: ACCOUNT_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("mode".into(), "desktop_loopback".into()),
                        (
                            "client_id".into(),
                            "loopback-survive.apps.googleusercontent.com".into(),
                        ),
                        ("client_secret".into(), "GOCSPX-survive".into()),
                    ]),
                },
            ),
            &mut host,
        )
        .unwrap();
    let (begin_op, _) = host.pop();
    plugin
        .event(
            win_ev(
                1,
                completed_ok(
                    begin_op,
                    json!({
                        "transaction": "88",
                        "redirect_uri": "http://127.0.0.1:51111/oauth/callback",
                        "state": "st_survive",
                        "code_challenge": "ch_survive",
                        "code_challenge_method": "S256",
                        "expires_in": 300
                    }),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (open_op, open_task) = host.pop();
    assert!(matches!(
        open_task,
        Task::OpenAuth {
            transaction: Id(88),
            ..
        }
    ));

    // 2. Also trigger a `SourceBrowse` on `gdrive-cold`, keeping `SecretRead` IN FLIGHT on the host!
    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(801),
                    source_id: "gdrive-cold".into(),
                    folder_id: Some("v:mydrive".into()),
                    page: None,
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    // Do NOT pop `SecretRead` yet: `host.in_flight_storage == 1` (simulating host StorageExecutor still busy!).
    assert_eq!(host.in_flight_storage, 1);

    // 3. Advance `media` and `seek` while keeping `context: Id(0)` (`same_context == true`)!
    // Must NOT drop `storage.in_flight` (which would cause a 2nd concurrent storage task -> Backpressure!)
    // and must NOT drop the context-scoped `OpenAuth` loopback flow!
    let gen_media_seek = Generation {
        media: Id(5),
        seek: Id(9),
        context: Id(0),
    };
    let copy_cmds = plugin
        .event(
            scoped_event(
                1,
                gen_media_seek,
                HostEvent::Action {
                    id: ACTION_COPY_LOOPBACK_URL.into(),
                    value: None,
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        copy_cmds
            .iter()
            .any(|c| matches!(c, HostCommand::CopyToClipboard { .. })),
        "loopback_auth_url must survive media/seek generation advances"
    );
    assert_eq!(
        host.inner.tasks.len(),
        1,
        "no duplicate SecretRead/StateRead may be submitted while context-scoped storage op is still in flight"
    );

    // 4. Now pop & complete the in-flight `SecretRead`, then complete `OpenAuth` in `gen_media_seek`!
    let (sec_op, sec_task) = host.pop();
    assert!(matches!(sec_task, Task::SecretRead { .. }));
    plugin
        .event(
            scoped_event(
                1,
                gen_media_seek,
                completed_ok(
                    sec_op,
                    json!({
                        "store_value": serde_json::to_string(&AccountSecret {
                            access_token: Some("ya29.cold".into()),
                            ..Default::default()
                        }).unwrap(),
                        "revision": null
                    }),
                ),
            ),
            &mut host,
        )
        .unwrap();

    plugin
        .event(
            scoped_event(
                1,
                gen_media_seek,
                completed_ok(
                    open_op,
                    json!({
                        "code": "4/0A_survived_media_switch",
                        "code_verifier": "verifier_survived",
                        "redirect_uri": "http://127.0.0.1:51111/oauth/callback",
                        "issuer": null
                    }),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (_, tok_task) = host.pop();
    assert!(
        matches!(tok_task, Task::HttpStart { ref method, ref url, .. } if method == "POST" && url.contains("/token")),
        "OpenAuth completion must exchange authorization code after media/seek advance"
    );
}

#[test]
fn cancelled_or_transient_secret_read_preserves_account_health_and_retries_surviving_waiter() {
    let mut plugin = GDrive::default();
    let mut host = TestHost::new();
    let seeded = serde_json::to_string(&config::AccountsState {
        schema: 1,
        accounts: vec![config::AccountRecord {
            account_id: "gdrive-healthy".into(),
            email: "ok@example.com".into(),
            display_name: "Healthy Account".into(),
            permission_id: Some("pok".into()),
            client_id: "cid-ok".into(),
            auth_mode: AuthMode::DesktopLoopback,
            default_root: RootPreference::Hub,
            acknowledge_abuse: false,
            credential_key: "cred.dddddddddddddddddddddddddddddddd".into(),
            needs_reauth: false,
        }],
    })
    .unwrap();
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (init_op, _) = host.pop();
    plugin
        .event(
            completed_ok(init_op, json!({ "store_value": seeded, "revision": "1" })),
            &mut host,
        )
        .unwrap();

    // `req1` (Browse) submits `SecretRead`, and `req2` (Resolve) queues in `WaitingSecret`.
    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(901),
                    source_id: "gdrive-healthy".into(),
                    folder_id: Some("v:mydrive".into()),
                    page: None,
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceResolve {
                    request_id: Id(902),
                    source_id: "gdrive-healthy".into(),
                    folder_id: None,
                    entry_id: "file:vid_902".into(),
                    variant: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(host.inner.tasks.len(), 1);
    let (sec_op1, _) = host.pop();

    // Cancel `req1`, and deliver `ErrorCode::Cancelled` for `sec_op1` (which inherited `req1`'s request_cancel).
    plugin
        .event(
            win_ev(
                1,
                HostEvent::RequestCancelled {
                    request_id: Id(901),
                },
            ),
            &mut host,
        )
        .unwrap();
    let cancel_cmds = plugin
        .event(
            win_ev(1, completed_err(sec_op1, ErrorCode::Cancelled, None)),
            &mut host,
        )
        .unwrap();
    assert!(
        cancel_cmds.is_empty(),
        "cancelled SecretRead must NEVER mark account needs_reauth or fail uncancelled req2"
    );

    // Must automatically re-submit a fresh `SecretRead` for the surviving `Id(902)` waiter!
    let (sec_op2, sec_task2) = host.pop();
    assert!(matches!(sec_task2, Task::SecretRead { .. }));

    // A transient `ErrorCode::IoError` on `sec_op2` fails `Id(902)` WITHOUT marking `needs_reauth = true`!
    let io_err_cmds = plugin
        .event(
            win_ev(
                1,
                completed_err(sec_op2, ErrorCode::IoError, Some("keychain locked")),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        !io_err_cmds
            .iter()
            .any(|c| matches!(c, HostCommand::SetSources { .. })),
        "transient vault IoError must NOT mark account requires_auth=true"
    );
    assert!(matches!(
        io_err_cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(902),
            ..
        }]
    ));
}

#[test]
fn cancelled_refresh_flight_re_dispatches_for_remaining_live_coalesced_waiters() {
    let mut plugin = GDrive::default();
    let mut host = TestHost::new();
    let seeded = serde_json::to_string(&config::AccountsState {
        schema: 1,
        accounts: vec![config::AccountRecord {
            account_id: "gdrive-coal".into(),
            email: "coal@example.com".into(),
            display_name: "Coalesce Account".into(),
            permission_id: Some("pcoal".into()),
            client_id: "cid-coal".into(),
            auth_mode: AuthMode::DesktopLoopback,
            default_root: RootPreference::Hub,
            acknowledge_abuse: false,
            credential_key: "cred.eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into(),
            needs_reauth: false,
        }],
    })
    .unwrap();
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (init_op, _) = host.pop();
    plugin
        .event(
            completed_ok(init_op, json!({ "store_value": seeded, "revision": "1" })),
            &mut host,
        )
        .unwrap();

    // Queue `Id(951)` (Browse) and `Id(952)` (Resolve); complete `SecretRead` with an expired token.
    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(951),
                    source_id: "gdrive-coal".into(),
                    folder_id: Some("v:mydrive".into()),
                    page: None,
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            win_ev(
                1,
                HostEvent::SourceResolve {
                    request_id: Id(952),
                    source_id: "gdrive-coal".into(),
                    folder_id: None,
                    entry_id: "file:vid_952".into(),
                    variant: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (sec_op, _) = host.pop();
    let expired_sec = serde_json::to_string(&AccountSecret {
        client_secret: Some("GOCSPX-coal".into()),
        refresh_token: Some("1//rt_coal".into()),
        access_token: Some("ya29.expired".into()),
        expires_at_epoch: Some(1_700_000_010),
    })
    .unwrap();
    plugin
        .event(
            win_ev(
                1,
                completed_ok(
                    sec_op,
                    json!({ "store_value": expired_sec, "revision": null }),
                ),
            ),
            &mut host,
        )
        .unwrap();

    // Exactly 1 coalesced `/token` refresh was submitted.
    assert_eq!(host.inner.tasks.len(), 1);
    let (rf_op1, rf_task1) = host.pop();
    assert!(
        matches!(rf_task1, Task::HttpStart { ref method, ref url, .. } if method == "POST" && url.contains("/token"))
    );

    // Cancel `Id(951)`, causing `rf_op1` (which inherited `Id(951)`'s request_cancel) to complete with `Cancelled`.
    plugin
        .event(
            win_ev(
                1,
                HostEvent::RequestCancelled {
                    request_id: Id(951),
                },
            ),
            &mut host,
        )
        .unwrap();
    let cmds = plugin
        .event(
            win_ev(1, completed_err(rf_op1, ErrorCode::Cancelled, None)),
            &mut host,
        )
        .unwrap();
    assert!(
        cmds.is_empty(),
        "surviving waiter Id(952) must not be failed"
    );

    // A fresh `/token` HTTP request MUST be immediately dispatched for `Id(952)`!
    let (rf_op2, rf_task2) = host.pop();
    assert!(
        matches!(rf_task2, Task::HttpStart { ref method, ref url, .. } if method == "POST" && url.contains("/token"))
    );
    complete_http_json(
        &mut plugin,
        &mut host,
        1,
        rf_op2,
        200,
        json!({ "access_token": "ya29.coal_fresh", "expires_in": 3600 }),
    );
    let (_, file_get_task) = host.pop();
    assert!(
        matches!(file_get_task, Task::HttpStart { ref url, .. } if url.contains("/drive/v3/files/vid_952")),
        "surviving waiter Id(952) must proceed to Drive files.get once re-dispatched refresh succeeds"
    );
}
