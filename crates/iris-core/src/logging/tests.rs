use super::event::EventBus;
use super::redact::redact_url;
use super::writer::{LogWriteStatus, RotatingFile, backup_path};
use super::{
    EVENT_SCHEMA_VERSION, EventLevel, TelemetryEvent, TelemetrySink, emit_session_start,
    format_log_line, redact_json, redact_text, register_sensitive_keys, should_flush_level,
    url_host,
};
use crate::test_util::TestDir;
use crate::vault::CredentialVault;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[test]
fn format_log_line_redacts_secrets_and_flushes_on_typed_levels() {
    let line = format_log_line(
        "2026-11-26T00:00:00.000Z",
        log::Level::Info,
        "iris_core::settings",
        format_args!(
            r"loaded C:\Users\alice\AppData\Iris\settings.conf from https://cdn.example/a?token=secret"
        ),
    );
    assert!(!line.contains("alice"), "leaked username: {line}");
    assert!(!line.contains("token=secret"), "leaked token: {line}");
    assert!(line.contains("<USER_HOME>"));
    assert!(line.contains("https://cdn.example/<redacted>"));
    assert!(!should_flush_level(log::Level::Info));
    assert!(!should_flush_level(log::Level::Debug));
    assert!(should_flush_level(log::Level::Warn));
    assert!(should_flush_level(log::Level::Error));
}

#[test]
fn portable_log_path_redirects_under_portable_data_unless_env_overrides() {
    use std::ffi::OsString;
    use std::path::PathBuf;

    let portable = PathBuf::from("/usb/iris/portable_data");
    let platform = PathBuf::from("/sys/logs/Iris");

    assert_eq!(
        super::resolve_log_path_with(None, None, Some(portable.clone()), Some(platform.clone())),
        Some(portable.join("logs").join("iris.log"))
    );
    assert_eq!(
        super::resolve_log_path_with(None, None, None, Some(platform.clone())),
        Some(platform.join("iris.log"))
    );
    assert_eq!(
        super::resolve_log_path_with(
            None,
            Some(OsString::from("/custom/logs")),
            Some(portable.clone()),
            Some(platform.clone()),
        ),
        Some(PathBuf::from("/custom/logs").join("iris.log"))
    );
    assert_eq!(
        super::resolve_log_path_with(
            Some(OsString::from("/explicit/iris.log")),
            Some(OsString::from("/custom/logs")),
            Some(portable),
            Some(platform),
        ),
        Some(PathBuf::from("/explicit/iris.log"))
    );
}

#[test]
fn rotating_file_rotates_on_size_limit_and_bounds_backups() {
    let dir = TestDir::new("log-rotate");
    let path = dir.join("iris.log");
    {
        let first = RotatingFile::open(path.clone(), 1024, 3).unwrap();
        first.write_bytes(&[b'a'; 1024], true);
        assert_eq!(first.status(), LogWriteStatus::default());
    }
    // Reopening a file already at max_bytes rotates it into iris.1.log.
    let second = RotatingFile::open(path.clone(), 1024, 3).unwrap();
    assert_eq!(std::fs::read(backup_path(&path, 1)).unwrap().len(), 1024);
    // Write enough chunks to trigger multiple mid-session rotations.
    let block = vec![b'x'; 600];
    for _ in 0..8 {
        second.write_bytes(&block, true);
        assert_eq!(second.status(), LogWriteStatus::default());
    }
    assert!(path.exists());
    assert!(backup_path(&path, 1).exists());
    assert!(backup_path(&path, 2).exists());
    assert!(backup_path(&path, 3).exists());
    assert!(!backup_path(&path, 4).exists());
}

#[test]
fn failed_writes_and_reopens_are_counted_until_a_real_write_recovers() {
    let dir = TestDir::new("log-write-recovery");
    let path = dir.join("iris.log");
    let saved = dir.join("saved.log");
    let writer = RotatingFile::open(path.clone(), 1024, 1).unwrap();
    writer.write_bytes(&[b'a'; 600], true);

    writer.reopen_read_only();
    writer.write_bytes(b"failed", true);
    writer.flush();
    writer.write_bytes(&[], true);
    assert_eq!(
        writer.status(),
        LogWriteStatus {
            failures: 1,
            last_write_failed: true
        }
    );
    assert_eq!(std::fs::read(&path).unwrap(), &[b'a'; 600]);

    // A directory in place of the file prevents the retry from opening it.
    std::fs::rename(&path, &saved).unwrap();
    std::fs::create_dir(&path).unwrap();
    writer.write_bytes(b"still failing", false);
    assert_eq!(
        writer.status(),
        LogWriteStatus {
            failures: 2,
            last_write_failed: true
        }
    );

    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(saved, &path).unwrap();
    writer.write_bytes(b"back", false);
    let recovered = LogWriteStatus {
        failures: 2,
        last_write_failed: false,
    };
    assert_eq!(writer.status(), recovered);
    writer.write_bytes(&[b'b'; 600], true);
    assert_eq!(writer.status(), recovered);
    let backup = std::fs::read(backup_path(&path, 1)).unwrap();
    assert_eq!(&backup[..600], &[b'a'; 600]);
    assert_eq!(&backup[600..], b"back");
    assert_eq!(std::fs::read(&path).unwrap(), &[b'b'; 600]);
}

#[test]
fn reopening_a_log_only_separates_unterminated_lines() {
    let dir = TestDir::new("log-line-boundary");
    let path = dir.join("iris.log");
    for (before, after) in [
        ("", "new\nnext\n"),
        ("complete\n", "complete\nnew\nnext\n"),
        ("complete\npartial", "complete\npartial\nnew\nnext\n"),
    ] {
        std::fs::write(&path, before).unwrap();
        let writer = RotatingFile::open(path.clone(), 1024, 1).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        writer.write_bytes(b"new\n", true);
        writer.write_bytes(b"next\n", true);
        assert_eq!(writer.status(), LogWriteStatus::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
    }
}

#[test]
fn separating_a_partial_line_counts_toward_rotation_without_prefixing_the_new_file() {
    let dir = TestDir::new("log-line-rotation");
    let path = dir.join("events.jsonl");
    let fragment = [b'x'; 1021];
    std::fs::write(&path, fragment).unwrap();
    let writer = RotatingFile::open(path.clone(), 1024, 1).unwrap();
    writer.write_bytes(b"{}\n", true);
    assert_eq!(writer.status(), LogWriteStatus::default());
    assert_eq!(std::fs::read(backup_path(&path, 1)).unwrap(), fragment);
    assert_eq!(std::fs::read(path).unwrap(), b"{}\n");
}

#[cfg(unix)]
#[test]
fn append_only_log_still_accepts_writes_when_tail_inspection_is_unavailable() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TestDir::new("log-write-only");
    let path = dir.join("iris.log");
    std::fs::write(&path, b"before\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).unwrap();
    let writer = RotatingFile::open(path.clone(), 1024, 1).unwrap();
    writer.write_bytes(b"after\n", true);
    assert_eq!(writer.status(), LogWriteStatus::default());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"before\nafter\n");
}

#[test]
fn redaction_strips_user_paths_url_tokens_and_secret_fields() {
    assert_eq!(
        url_host("https://user:pass@upos-hz.bilivideo.com:8443/path/video.m4s?sign=secret"),
        "upos-hz.bilivideo.com:8443"
    );
    assert_eq!(
        redact_url("https://upos-hz.bilivideo.com/upgcxcode/video.m4s?auth_key=abc&e=123"),
        "https://upos-hz.bilivideo.com/<redacted>"
    );
    let sample = r"Failed opening C:\Users\alice\Videos\secret.mkv via https://cdn.example/v.m4s?token=xyz with Cookie: SESSDATA=12345; bili_jct=999";
    let clean = redact_text(sample);
    assert!(!clean.contains("alice"), "leaked username: {clean}");
    assert!(!clean.contains("token=xyz"), "leaked query token: {clean}");
    assert!(!clean.contains("12345"), "leaked SESSDATA: {clean}");
    assert!(!clean.contains("999"), "leaked bili_jct: {clean}");
    assert!(clean.contains("<USER_HOME>\\Videos\\secret.mkv"));
    assert!(clean.contains("https://cdn.example/<redacted>"));

    let unix = redact_text("open /Users/bob/Movies/clip.mp4 and /home/charlie/a.mkv");
    assert!(!unix.contains("bob"));
    assert!(!unix.contains("charlie"));
    assert!(unix.contains("<USER_HOME>/Movies/clip.mp4"));
    assert!(unix.contains("<USER_HOME>/a.mkv"));

    // R1-H03 regressions: spaces after `=`, quoted values, JSON in text, full-line Cookie/Set-Cookie,
    // and adjacent home-path / secret after `/Users/<name>/`.
    assert_eq!(redact_text("token= secret"), "token= <redacted>");
    assert_eq!(redact_text(r#"token="secret""#), r#"token="<redacted>""#);
    assert_eq!(redact_text("password='my secret'"), "password='<redacted>'");
    assert_eq!(
        redact_text(r#"{"token": "secret", "host": "ok"}"#),
        r#"{"token": "<redacted>", "host": "ok"}"#
    );
    assert_eq!(
        redact_text(r#"{"cookie": "a=1; b=2", "host": "ok"}"#),
        r#"{"cookie": "<redacted>", "host": "ok"}"#
    );
    assert_eq!(redact_text("Cookie: a=1; b=2"), "Cookie: <redacted>");
    assert_eq!(
        redact_text("Set-Cookie: sid=1; HttpOnly\nnext=ok"),
        "Set-Cookie: <redacted>\nnext=ok"
    );
    assert_eq!(
        redact_text("Authorization: Token ghp_secret_pat_123"),
        "Authorization: <redacted>"
    );
    assert_eq!(
        redact_text(r#"Authorization: Digest username="alice", response="deadbeef""#),
        "Authorization: <redacted>"
    );
    assert_eq!(
        redact_text("Authorization: OAuth oauth_token=sec_1, oauth_signature=sec_2"),
        "Authorization: <redacted>"
    );
    assert_eq!(
        redact_text("Proxy-Authorization: NTLM TlRMTVNTUAABAAA\r\nHost: example.com"),
        "Proxy-Authorization: <redacted>\r\nHost: example.com"
    );
    assert_eq!(
        redact_text(r"/Users/alice/C:\Users\bob\video.mp4"),
        r"<USER_HOME>/<USER_HOME>\video.mp4"
    );
    assert_eq!(
        redact_text("/Users/alice/token=secret"),
        "<USER_HOME>/token=<redacted>"
    );

    let payload = redact_json(json!({
        "host": "upos.bilivideo.com",
        "token": "should-never-appear",
        "nested": {
            "url": "https://cdn.example/a?sig=topsecret",
            "cookie_header": "SESSDATA=raw"
        }
    }));
    let serialized = payload.to_string();
    assert!(!serialized.contains("should-never-appear"));
    assert!(!serialized.contains("topsecret"));
    assert!(!serialized.contains("raw"));
    assert_eq!(payload["host"], "upos.bilivideo.com");
}

#[test]
fn redaction_covers_generic_csrf_and_session_id_names() {
    // Bilibili-style form bodies carry the `bili_jct` value as a bare `csrf` field.
    assert_eq!(
        redact_text("aid=1&csrf=999&ok=1"),
        "aid=1&csrf=<redacted>&ok=1"
    );
    assert_eq!(redact_text("xsrf=abc"), "xsrf=<redacted>");
    assert_eq!(
        redact_text("PHPSESSID=abc; JSESSIONID=def; ASP.NET_SessionId=ghi"),
        "PHPSESSID=<redacted>; JSESSIONID=<redacted>; ASP.NET_SessionId=<redacted>"
    );
    // Numeric stream session ids in structured events stay readable.
    let payload = redact_json(json!({"session": 5, "csrf": "999", "X-Csrf": "1"}));
    assert_eq!(payload["session"], 5);
    assert_eq!(payload["csrf"], "<redacted>");
    assert_eq!(payload["X-Csrf"], "<redacted>");
}

#[test]
fn redaction_covers_ipv6_urls_delimited_userinfo_escaped_json_and_hyphen_underscore_keys() {
    // (a) IPv6 bracketed literals, balanced/unbalanced path delimiters, and Basic Auth userinfo.
    assert_eq!(
        redact_text("fetch http://[2001:db8::1]:8080/play?ticket=secret_v6 failed"),
        "fetch http://[2001:db8::1]:8080/<redacted> failed"
    );
    assert_eq!(
        redact_text("[url=http://[2001:db8::1]:8080/play?ticket=secret_v6]"),
        "[url=http://[2001:db8::1]:8080/<redacted>]"
    );
    assert_eq!(
        redact_text("(https://cdn.example/Movie_(2026)_[1080p]/it's_ep1.mkv?ticket=secret_path)"),
        "(https://cdn.example/<redacted>)"
    );
    let basic_auth = redact_text(
        "dav error ('https://admin:pa)ss]w'0rd@nas.example:8443/dav/file.mkv?ticket=sec')",
    );
    assert!(!basic_auth.contains("pa)"), "{basic_auth}");
    assert!(!basic_auth.contains("ss]"), "{basic_auth}");
    assert!(!basic_auth.contains("w'0rd"), "{basic_auth}");
    assert!(!basic_auth.contains("ticket=sec"), "{basic_auth}");
    assert_eq!(
        basic_auth,
        "dav error ('https://nas.example:8443/<redacted>')"
    );

    // (b) Debug-formatted / nested JSON strings with escaped quotes `\"` and inner `\\\"`.
    let nested = format!(
        "{:?}",
        r#"{"token": "secret_123", "quote_secret": "sec\"ret", "host": "ok"}"#
    );
    let redacted_nested = redact_text(&nested);
    assert!(!redacted_nested.contains("secret_123"), "{redacted_nested}");
    assert!(!redacted_nested.contains("sec\\"), "{redacted_nested}");
    assert!(
        redacted_nested.contains(r#"\"host\": \"ok\""#),
        "{redacted_nested}"
    );
    assert_eq!(
        redacted_nested,
        r#""{\"token\": \"<redacted>\", \"quote_secret\": \"<redacted>\", \"host\": \"ok\"}""#
    );

    // (c) & (d) Hyphenated (`x-api-key`) and underscore-containing (`client_secret`, `csrf_token`, `id_token`) keys.
    assert_eq!(
        redact_text(r#"{"x-api-key": "k_live_secret", "host": "api.example"}"#),
        r#"{"x-api-key": "<redacted>", "host": "api.example"}"#
    );
    assert_eq!(
        redact_text("X-Api-Key: k_live_secret\nHost: api.example"),
        "X-Api-Key: <redacted>\nHost: api.example"
    );
    assert_eq!(
        redact_text("client_secret=cs_999&csrf_token=csrf_888&id_token=eyJ_777&monkey=ok"),
        "client_secret=<redacted>&csrf_token=<redacted>&id_token=<redacted>&monkey=ok"
    );
    let json_obj = redact_json(json!({
        "X-Api-Key": "k_live_secret",
        "client_secret": "cs_999",
        "csrf_token": "csrf_888",
        "id_token": "eyJ_777",
        "debug_body": r#"{"x-api-key": "nested_key", "id_token": "nested_jwt"}"#,
        "host": "api.example"
    }));
    let dumped = json_obj.to_string();
    for secret in [
        "k_live_secret",
        "cs_999",
        "csrf_888",
        "eyJ_777",
        "nested_key",
        "nested_jwt",
    ] {
        assert!(!dumped.contains(secret), "leaked {secret}: {dumped}");
    }
    assert_eq!(json_obj["host"], "api.example");
}

struct MemorySink(Mutex<Vec<TelemetryEvent>>);
impl TelemetrySink for MemorySink {
    fn record(&self, event: &TelemetryEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

#[test]
fn structured_event_bus_writes_valid_redacted_jsonl_and_notifies_custom_sinks() {
    let dir = TestDir::new("log-jsonl");
    let events_path = dir.join("events.jsonl");
    let rotating = Arc::new(RotatingFile::open(events_path.clone(), 4096, 2).unwrap());
    let bus = EventBus::new();
    bus.set_jsonl_file(rotating);
    let mem = Arc::new(MemorySink(Mutex::new(Vec::new())));
    bus.register_sink(mem.clone());

    let e1 = bus.emit(
        EventLevel::Info,
        "stream",
        "upstream_resumed",
        json!({
            "host": "upos.bilivideo.com",
            "offset": 1024,
            "detail": r"path C:\Users\tester\clip.mp4 https://a.test/x?auth_key=leak",
        }),
    );
    let e2 = bus.emit(
        EventLevel::Warn,
        "player",
        "hwdec_changed",
        json!({ "from": "d3d11va", "to": "no" }),
    );
    bus.flush();

    assert_eq!(e1.schema, EVENT_SCHEMA_VERSION);
    assert_eq!(e1.seq, 1);
    assert_eq!(e2.seq, 2);
    assert_eq!(e1.session_id, e2.session_id);
    assert_eq!(e1.session_id.len(), 32);

    let captured = mem.0.lock().unwrap();
    assert_eq!(captured.len(), 2);
    let raw = std::fs::read_to_string(&events_path).unwrap();
    let lines: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["category"], "stream");
    assert_eq!(lines[0]["event"], "upstream_resumed");
    assert_eq!(lines[0]["fields"]["offset"], 1024);
    assert!(!lines[0].to_string().contains("tester"));
    assert!(!lines[0].to_string().contains("auth_key=leak"));
    assert_eq!(lines[1]["level"], "warn");
    assert_eq!(lines[1]["fields"]["to"], "no");
}

#[test]
fn jsonl_failure_keeps_redacted_sink_delivery_and_never_replays_failed_events() {
    let dir = TestDir::new("log-jsonl-write-recovery");
    let path = dir.join("events.jsonl");
    let file = Arc::new(RotatingFile::open(path.clone(), 4096, 1).unwrap());
    let bus = EventBus::new();
    assert_eq!(bus.file_status(), None);
    bus.set_jsonl_file(file.clone());
    let mem = Arc::new(MemorySink(Mutex::new(Vec::new())));
    bus.register_sink(mem.clone());
    assert_eq!(bus.file_status(), Some(LogWriteStatus::default()));

    file.reopen_read_only();
    let fields = json!({ "token": "secret-value", "url": "https://example.org/?key=secret-value" });
    let failed = bus.emit(EventLevel::Error, "test", "first", fields.clone());
    bus.flush();
    assert_eq!(
        bus.file_status(),
        Some(LogWriteStatus {
            failures: 1,
            last_write_failed: true
        })
    );
    assert!(std::fs::read(&path).unwrap().is_empty());
    assert_eq!(failed.fields["token"], "<redacted>");
    assert_eq!(mem.0.lock().unwrap().len(), 1);

    let recovered = bus.emit(EventLevel::Info, "test", "second", fields);
    bus.flush();
    assert_eq!(
        bus.file_status(),
        Some(LogWriteStatus {
            failures: 1,
            last_write_failed: false
        })
    );
    let captured = mem.0.lock().unwrap();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].seq, failed.seq);
    assert_eq!(captured[1].seq, recovered.seq);
    assert!(
        !serde_json::to_string(&*captured)
            .unwrap()
            .contains("secret-value")
    );
    let written: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(written, serde_json::to_value(recovered).unwrap());
}

#[test]
fn jsonl_partial_write_cannot_swallow_the_first_recovered_event() {
    let dir = TestDir::new("log-jsonl-partial");
    let path = dir.join("events.jsonl");
    let file = Arc::new(RotatingFile::open(path.clone(), 4096, 1).unwrap());
    let bus = EventBus::new();
    bus.set_jsonl_file(file.clone());
    let first = bus.emit(EventLevel::Info, "test", "before", json!({}));
    bus.flush();
    let mut prefix = std::fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&prefix).unwrap(),
        serde_json::to_value(first).unwrap()
    );

    // Force an I/O failure and leave the same bytes a short write followed
    // by ENOSPC would have left, including a truncated multibyte character.
    file.reopen_read_only();
    let _ = bus.emit(EventLevel::Info, "test", "dropped", json!({}));
    bus.flush();
    prefix.extend_from_slice(b"{\"event\":\"\xe4\xb8");
    std::fs::write(&path, &prefix).unwrap();
    assert_eq!(
        file.status(),
        LogWriteStatus {
            failures: 1,
            last_write_failed: true
        }
    );
    let recovered = bus.emit(EventLevel::Info, "test", "after", json!({}));
    bus.flush();
    assert_eq!(
        file.status(),
        LogWriteStatus {
            failures: 1,
            last_write_failed: false
        }
    );
    let bytes = std::fs::read(path).unwrap();
    prefix.push(b'\n');
    let line = bytes
        .strip_prefix(prefix.as_slice())
        .expect("preserve the damaged line");
    assert_eq!(
        serde_json::from_slice::<Value>(line).unwrap(),
        serde_json::to_value(recovered).unwrap()
    );
}

#[test]
fn concurrent_event_writes_produce_clean_uncorrupted_jsonl() {
    let dir = TestDir::new("log-concurrent");
    let events_path = dir.join("events.jsonl");
    let rotating = Arc::new(RotatingFile::open(events_path.clone(), 64 * 1024, 2).unwrap());
    let bus = Arc::new(EventBus::new());
    bus.set_jsonl_file(rotating);

    let handles: Vec<_> = (0..4)
        .map(|t| {
            let bus = bus.clone();
            std::thread::spawn(move || {
                for i in 0..25 {
                    bus.emit(
                        EventLevel::Info,
                        "test",
                        "concurrent_tick",
                        json!({ "thread": t, "iter": i }),
                    );
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    bus.flush();

    let raw = std::fs::read_to_string(&events_path).unwrap();
    let lines: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 100);
}

#[test]
fn plugin_declared_sensitive_keys_and_vault_secret_values_redact_without_hardcoded_host_names() {
    // 1. Plugin-specific key names are declared via manifest/registration rather than hardcoded in host.
    assert_eq!(
        redact_text("custom_plugin_sid=bili_live_val_42"),
        "custom_plugin_sid=bili_live_val_42"
    );
    register_sensitive_keys(["custom_plugin_sid", "sessdata", "bili_jct"]);
    assert_eq!(
        redact_text("custom_plugin_sid=bili_live_val_42; SESSDATA=sec_99; bili_jct=csrf_11"),
        "custom_plugin_sid=<redacted>; SESSDATA=<redacted>; bili_jct=<redacted>"
    );
    let json_val = redact_json(json!({
        "Custom_Plugin_Sid": "bili_live_val_42",
        "ok_field": "visible"
    }));
    assert_eq!(json_val["Custom_Plugin_Sid"], "<redacted>");
    assert_eq!(json_val["ok_field"], "visible");

    // 2. CredentialVault automatically registers secret values so bare/keyless leaks are scrubbed.
    let vault = CredentialVault::in_memory();
    let opaque_secret = "opaque-vault-credential-value-987654321";
    vault
        .set_secret("plugin.custom", "arbitrary_slot", Some(opaque_secret))
        .unwrap();
    let scrubbed_text = redact_text(&format!(
        "upstream rejected header {opaque_secret} on retry"
    ));
    assert!(!scrubbed_text.contains(opaque_secret), "{scrubbed_text}");
    assert_eq!(
        scrubbed_text,
        "upstream rejected header <redacted> on retry"
    );

    let scrubbed_json = redact_json(json!({
        "unrecognized_field": format!("raw={opaque_secret}"),
        "safe": "unchanged"
    }));
    assert!(!scrubbed_json.to_string().contains(opaque_secret));
    assert_eq!(scrubbed_json["unrecognized_field"], "raw=<redacted>");
    assert_eq!(scrubbed_json["safe"], "unchanged");
}

#[test]
fn failed_log_rotation_appends_instead_of_truncating_active_log() {
    let dir = TestDir::new("log-rotate-fail-safe");
    let path = dir.join("iris.log");
    let first_backup = backup_path(&path, 1);
    std::fs::create_dir(&first_backup).unwrap();
    std::fs::write(first_backup.join("blocker"), b"keep").unwrap();

    let writer = RotatingFile::open(path.clone(), 1024, 1).unwrap();
    writer.write_bytes(&[b'a'; 900], true);
    // Crossing max_bytes fails to rename over the non-empty backup dir and must append rather than truncate.
    writer.write_bytes(&[b'b'; 300], true);
    assert_eq!(writer.status(), LogWriteStatus::default());

    let content = std::fs::read(&path).unwrap();
    assert_eq!(content.len(), 1200);
    assert!(content[..900].iter().all(|&b| b == b'a'));
    assert!(content[900..].iter().all(|&b| b == b'b'));
}

#[test]
fn generic_diagnostic_key_sign_sig_fields_are_not_over_redacted() {
    assert_eq!(
        redact_text("keymap key=space sign=+1 sig=SIGTERM"),
        "keymap key=space sign=+1 sig=SIGTERM"
    );
    let obj = redact_json(json!({
        "key": "space",
        "sign": "positive",
        "sig": "SIGTERM",
        "api_key": "secret_api",
        "signature": "secret_sig"
    }));
    assert_eq!(obj["key"], "space");
    assert_eq!(obj["sign"], "positive");
    assert_eq!(obj["sig"], "SIGTERM");
    assert_eq!(obj["api_key"], "<redacted>");
    assert_eq!(obj["signature"], "<redacted>");
}

#[test]
fn rotating_file_buffers_unflushed_writes_and_flushes_on_demand_or_drop() {
    let dir = TestDir::new("log-buffered-flush");
    let path = dir.join("iris.log");
    {
        let writer = RotatingFile::open(path.clone(), 4096, 2).unwrap();
        // Unflushed info-level write stays in user-space BufWriter instead of hitting disk per line.
        writer.write_bytes(b"info-1\n", false);
        assert!(std::fs::read(&path).unwrap().is_empty());

        // Warn/Error flush persists both prior buffered lines and the new line immediately.
        writer.write_bytes(b"warn-1\n", true);
        assert_eq!(std::fs::read(&path).unwrap(), b"info-1\nwarn-1\n");

        // Explicit flush persists buffered lines.
        writer.write_bytes(b"info-2\n", false);
        assert_eq!(std::fs::read(&path).unwrap(), b"info-1\nwarn-1\n");
        writer.flush();
        assert_eq!(std::fs::read(&path).unwrap(), b"info-1\nwarn-1\ninfo-2\n");

        // Remaining buffered bytes flush cleanly when RotatingFile drops.
        writer.write_bytes(b"info-3\n", false);
        assert_eq!(std::fs::read(&path).unwrap(), b"info-1\nwarn-1\ninfo-2\n");
        assert_eq!(writer.status(), LogWriteStatus::default());
    }
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"info-1\nwarn-1\ninfo-2\ninfo-3\n"
    );
}

#[test]
fn rotating_file_flushes_buffered_bytes_before_rotation_with_accurate_accounting() {
    let dir = TestDir::new("log-buffered-rotate");
    let path = dir.join("iris.log");
    let writer = RotatingFile::open(path.clone(), 1024, 2).unwrap();

    // First 600 bytes stay buffered; active file on disk is still empty.
    writer.write_bytes(&[b'a'; 600], false);
    assert!(std::fs::read(&path).unwrap().is_empty());

    // Second 600 bytes cross max_bytes (1024): buffered bytes must flush before rename,
    // while the new file buffers its own write until flushed.
    writer.write_bytes(&[b'b'; 600], false);
    assert_eq!(writer.status(), LogWriteStatus::default());
    assert_eq!(std::fs::read(backup_path(&path, 1)).unwrap(), &[b'a'; 600]);
    assert!(std::fs::read(&path).unwrap().is_empty());

    writer.flush();
    assert_eq!(std::fs::read(&path).unwrap(), &[b'b'; 600]);
    assert_eq!(writer.status(), LogWriteStatus::default());
}

#[test]
fn session_start_event_flushes_events_jsonl_immediately_on_startup() {
    let dir = TestDir::new("log-session-start-flush");
    let path = dir.join("events.jsonl");
    let file = Arc::new(RotatingFile::open(path.clone(), 4096, 1).unwrap());
    let bus = EventBus::new();
    bus.set_jsonl_file(file);

    emit_session_start(&bus, true, true);
    let raw = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["event"], "session_start");
    assert_eq!(lines[0]["fields"]["text_log_ready"], true);
    assert_eq!(lines[0]["fields"]["events_log_ready"], true);

    // Subsequent ordinary Info events remain buffered until flush.
    let _ = bus.emit(EventLevel::Info, "player", "media_open", json!({}));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    bus.flush();
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2);
}
