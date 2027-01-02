//! Host-mediated subtitle translation contract fixture (`subtitle_translate`).
//!
//! The plugin holds no raw network capability and never receives source subtitle plaintext
//! inside Wasm memory. On a user-initiated `HostEvent::SubtitleTranslateRequest` it echoes the
//! opaque `source_blob` transfer reference ID back as `transfer_id` with a bounded JSON body
//! template containing `"{{subtitle}}"` (`HostCommand::ExecuteScopedSubtitleTransfer`). The host
//! substitutes the subtitle text in host memory and sends one pinned HTTPS request to the single
//! declared endpoint. When `HostEvent::SubtitleTransferCompleted` arrives, the plugin validates
//! the returned WebVTT and submits it once (`HostCommand::SubmitTranslatedSubtitle`). Logs never
//! contain subtitle text.
use std::collections::BTreeMap;

use iris_plugin_sdk::{
    api::v2::{
        ErrorCode, Generation, HostCommand, HostEvent, Id, LogLevel, enhance::SubtitleFormat,
    },
    client::Host,
    serde_json::{Value, json},
    workbench_view::{
        SUBTITLE_TEMPLATE_PLACEHOLDER, ScopedSubtitleTransferBuilder, submit_translated_subtitle,
    },
};

/// The only endpoint declared in `plugin.json` `subtitle_transfer.endpoints`.
pub const ENDPOINT: &str = "https://translate-a.example.invalid/v1/translate";
pub const MAX_SUBTITLE_BYTES: usize = 1024 * 1024;
const MAX_PENDING: usize = 8;

struct Pending {
    window: Option<Id>,
    transfer_id: Id,
    media: Id,
    generation: Generation,
    target_lang: String,
}

#[derive(Default)]
pub struct Translator {
    pending: BTreeMap<Id, Pending>,
}

fn log(level: LogLevel, message: impl Into<String>) -> HostCommand {
    HostCommand::Log {
        level,
        message: message.into(),
    }
}

impl Translator {
    pub fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        self.handle(None, event, host)
    }

    fn handle(
        &mut self,
        window: Option<Id>,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match event {
            HostEvent::Window { window, body, .. } => self.handle(Some(window), *body, host),
            HostEvent::SubtitleTranslateRequest {
                request_id,
                media,
                generation,
                source_lang,
                target_lang,
                format,
                source_blob,
                endpoint_index,
                ..
            } => {
                // In HostMediated mode, `source_blob` is an opaque transfer reference ID
                // (plaintext never enters Wasm memory). Do NOT call `take_blob(source_blob)` or
                // `close(source_blob)`; pass it verbatim as `transfer_id` with `{{subtitle}}`.
                let input_format = match format {
                    SubtitleFormat::WebVtt => "webvtt",
                    SubtitleFormat::SubRip => "srt",
                    SubtitleFormat::Ass => {
                        return Ok(vec![log(
                            LogLevel::Warn,
                            "unsupported subtitle format: ass",
                        )]);
                    }
                };
                if self.pending.contains_key(&request_id) || self.pending.len() >= MAX_PENDING {
                    return Ok(vec![log(
                        LogLevel::Warn,
                        "translation request rejected: busy",
                    )]);
                }
                let transfer_id = source_blob;
                let body = json!({
                    "source_lang": source_lang,
                    "target_lang": target_lang,
                    "input_format": input_format,
                    "output_format": "webvtt",
                    "text": SUBTITLE_TEMPLATE_PLACEHOLDER,
                });
                let command = match ScopedSubtitleTransferBuilder::for_route(
                    request_id,
                    transfer_id,
                    endpoint_index,
                    &[ENDPOINT],
                )?
                .header("Accept", "text/vtt")
                .into_json_command(host, &body)
                {
                    Ok(command) => command,
                    Err(code) => {
                        return Ok(vec![log(
                            LogLevel::Warn,
                            format!(
                                "translation payload rejected: {}",
                                iris_plugin_sdk::error_message(code)
                            ),
                        )]);
                    }
                };
                self.pending.insert(
                    request_id,
                    Pending {
                        window,
                        transfer_id,
                        media,
                        generation,
                        target_lang,
                    },
                );
                Ok(vec![command])
            }
            HostEvent::SubtitleTransferCompleted {
                request_id,
                transfer_id,
                status,
                response_blob,
                error_code,
                ..
            } => {
                let matches = self
                    .pending
                    .get(&request_id)
                    .is_some_and(|p| p.transfer_id == transfer_id);
                let pending = matches.then(|| self.pending.remove(&request_id)).flatten();
                let Some(pending) = pending else {
                    if let Some(blob) = response_blob {
                        host.close(blob);
                    }
                    return Ok(Vec::new());
                };
                let ok_status = status.is_some_and(|s| (200..300).contains(&s));
                let blob = match (error_code, ok_status, response_blob) {
                    (None, true, Some(blob)) => blob,
                    (_, _, leftover) => {
                        if let Some(blob) = leftover {
                            host.close(blob);
                        }
                        return Ok(vec![log(
                            LogLevel::Warn,
                            format!(
                                "translation transfer failed (status {status:?}, error {error_code:?})"
                            ),
                        )]);
                    }
                };
                let bytes = host.take_blob(blob)?;
                let text = match parse_webvtt(&bytes) {
                    Ok((text, _cues)) => text,
                    Err(reason) => {
                        return Ok(vec![log(
                            LogLevel::Warn,
                            format!("translated subtitle rejected: {reason}"),
                        )]);
                    }
                };
                let label = format!("{} (machine translation)", pending.target_lang);
                Ok(vec![submit_translated_subtitle(
                    host,
                    request_id,
                    pending.media,
                    pending.generation,
                    label,
                    pending.target_lang,
                    SubtitleFormat::WebVtt,
                    &text,
                )?])
            }
            HostEvent::RequestCancelled { request_id } => {
                self.pending.remove(&request_id);
                Ok(Vec::new())
            }
            HostEvent::WindowClosed { window } => {
                self.pending.retain(|_, p| p.window != Some(window));
                Ok(Vec::new())
            }
            HostEvent::MediaClosed { .. } => {
                if let Some(win) = window {
                    self.pending.retain(|_, p| p.window != Some(win));
                } else {
                    self.pending.clear();
                }
                Ok(Vec::new())
            }
            HostEvent::Shutdown => {
                self.pending.clear();
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        }
    }
}

/// Validates a translated WebVTT document (UTF-8, `WEBVTT` header, at least one cue timing
/// line, bounded size) and returns it with normalized LF line endings plus the cue count.
pub fn parse_webvtt(bytes: &[u8]) -> Result<(String, usize), &'static str> {
    if bytes.len() > MAX_SUBTITLE_BYTES {
        return Err("larger than 1 MiB");
    }
    let raw = std::str::from_utf8(bytes).map_err(|_| "not UTF-8")?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    if raw.contains('\0') {
        return Err("contains NUL");
    }
    let text = raw.replace("\r\n", "\n");
    let header = text.lines().next().ok_or("empty document")?;
    if !(header == "WEBVTT" || header.starts_with("WEBVTT ") || header.starts_with("WEBVTT\t")) {
        return Err("missing WEBVTT header");
    }
    let cues = text.lines().filter(|line| is_cue_timing(line)).count();
    if cues == 0 {
        return Err("no cues");
    }
    Ok((text, cues))
}

fn is_cue_timing(line: &str) -> bool {
    let Some((start, rest)) = line.split_once("-->") else {
        return false;
    };
    let end = rest.split_whitespace().next().unwrap_or("");
    is_timestamp(start.trim()) && is_timestamp(end)
}

fn is_timestamp(ts: &str) -> bool {
    let Some((clock, millis)) = ts.rsplit_once('.') else {
        return false;
    };
    let digits = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(millis, 3) {
        return false;
    }
    let parts: Vec<&str> = clock.split(':').collect();
    let (minutes, seconds) = match parts.as_slice() {
        [h, m, s] if !h.is_empty() && h.bytes().all(|b| b.is_ascii_digit()) => (*m, *s),
        [m, s] => (*m, *s),
        _ => return false,
    };
    digits(minutes, 2) && digits(seconds, 2) && minutes < "60" && seconds < "60"
}

iris_plugin_sdk::export_typed_plugin!(Translator, |plugin, event| {
    plugin.event(event, &mut iris_plugin_sdk::client::WasmHost)
});

#[cfg(test)]
mod tests {
    use super::{ENDPOINT, Translator, parse_webvtt};
    use iris_plugin_sdk::{
        api::v2::{
            Capability, ErrorCode, Generation, HostCommand, HostEvent, Id, Manifest,
            SubtitleTransferMode, enhance::SubtitleFormat,
        },
        serde_json::{self, Value},
        testing::{
            MockHost, scoped_event, subtitle_transfer_completed_err,
            subtitle_transfer_completed_ok, subtitle_translate_request_host_mediated,
        },
    };

    const TRANSLATED: &str = "WEBVTT\r\n\r\n00:00:01.000 --> 00:00:03.000\r\n你好\r\n";

    fn generation() -> Generation {
        Generation {
            media: Id(7),
            seek: Id(2),
            context: Id(1),
        }
    }

    fn request(plugin: &mut Translator, host: &mut MockHost, request_id: u64) -> Id {
        let event = subtitle_translate_request_host_mediated(
            host,
            Id(request_id),
            Id(7),
            generation(),
            3,
            Some("en".into()),
            "zh-Hans",
            SubtitleFormat::WebVtt,
        );
        let source_blob = match &event {
            HostEvent::SubtitleTranslateRequest { source_blob, .. } => *source_blob,
            other => panic!("unexpected event: {other:?}"),
        };
        let cmds = plugin
            .event(scoped_event(1, generation(), event), host)
            .unwrap();
        // HostMediated contract: plugin must NEVER call take_blob or close on opaque source_blob.
        assert!(
            !host.taken_blobs.contains(&source_blob),
            "take_blob must not be called on HostMediated opaque source_blob"
        );
        assert!(
            !host.closed.contains(&source_blob),
            "close must not be called on HostMediated opaque source_blob"
        );
        let [
            command @ HostCommand::ExecuteScopedSubtitleTransfer {
                endpoint,
                transfer_id,
                request_id: rid,
                content_type,
                ..
            },
        ] = cmds.as_slice()
        else {
            panic!("expected one scoped transfer, got {cmds:?}");
        };
        assert_eq!(endpoint, ENDPOINT);
        assert_eq!(*rid, Id(request_id));
        assert_eq!(
            *transfer_id, source_blob,
            "transfer_id must echo opaque source_blob"
        );
        assert_eq!(content_type.as_deref(), Some("application/json"));
        let blobs = host
            .detach_command_blobs(std::slice::from_ref(command))
            .unwrap();
        let payload: Value = serde_json::from_slice(&blobs[0].1).unwrap();
        assert_eq!(payload["target_lang"], "zh-Hans");
        assert_eq!(payload["input_format"], "webvtt");
        assert_eq!(payload["output_format"], "webvtt");
        assert_eq!(payload["text"], "{{subtitle}}");
        *transfer_id
    }

    #[test]
    fn request_runs_one_scoped_transfer_and_submits_translation_once() {
        let mut plugin = Translator::default();
        let mut host = MockHost::default();
        let transfer_id = request(&mut plugin, &mut host, 10);
        assert!(
            host.blobs.is_empty(),
            "source and payload blobs must be consumed"
        );

        let done = subtitle_transfer_completed_ok(
            &mut host,
            Id(10),
            transfer_id,
            200,
            TRANSLATED.as_bytes(),
        );
        let cmds = plugin
            .event(scoped_event(1, generation(), done), &mut host)
            .unwrap();
        let [
            command @ HostCommand::SubmitTranslatedSubtitle {
                request_id,
                media,
                generation: g,
                lang,
                format,
                ..
            },
        ] = cmds.as_slice()
        else {
            panic!("expected one submitted subtitle, got {cmds:?}");
        };
        assert_eq!((*request_id, *media, *g), (Id(10), Id(7), generation()));
        assert_eq!(lang, "zh-Hans");
        assert_eq!(*format, SubtitleFormat::WebVtt);
        let blobs = host
            .detach_command_blobs(std::slice::from_ref(command))
            .unwrap();
        let text = String::from_utf8(blobs[0].1.clone()).unwrap();
        assert!(text.starts_with("WEBVTT\n") && text.contains("你好") && !text.contains('\r'));
        assert!(host.blobs.is_empty());

        // A replayed completion for the same request yields zero submissions.
        let replay = subtitle_transfer_completed_ok(
            &mut host,
            Id(10),
            transfer_id,
            200,
            TRANSLATED.as_bytes(),
        );
        assert!(plugin.event(replay, &mut host).unwrap().is_empty());
        assert!(
            host.blobs.is_empty(),
            "replayed response blob must be closed"
        );
    }

    #[test]
    fn mismatched_failed_or_invalid_completions_never_submit() {
        let mut plugin = Translator::default();
        let mut host = MockHost::default();
        let transfer_id = request(&mut plugin, &mut host, 20);

        // Wrong transfer id: ignored, request stays pending.
        let wrong =
            subtitle_transfer_completed_ok(&mut host, Id(20), Id(999), 200, TRANSLATED.as_bytes());
        assert!(plugin.event(wrong, &mut host).unwrap().is_empty());
        assert!(host.blobs.is_empty());

        // Invalid body: rejected with a text-free log.
        let invalid =
            subtitle_transfer_completed_ok(&mut host, Id(20), transfer_id, 200, b"Hello there");
        let cmds = plugin.event(invalid, &mut host).unwrap();
        assert!(matches!(
            cmds.as_slice(),
            [HostCommand::Log { message, .. }] if message.contains("WEBVTT") && !message.contains("Hello")
        ));

        // Host-denied transfer: log only.
        let transfer_id = request(&mut plugin, &mut host, 21);
        let denied =
            subtitle_transfer_completed_err(Id(21), transfer_id, ErrorCode::Denied, Some("denied"));
        let cmds = plugin.event(denied, &mut host).unwrap();
        assert!(matches!(cmds.as_slice(), [HostCommand::Log { .. }]));

        // Non-2xx status with a body: blob closed, nothing submitted.
        let transfer_id = request(&mut plugin, &mut host, 22);
        let failed = subtitle_transfer_completed_ok(&mut host, Id(22), transfer_id, 503, b"busy");
        let cmds = plugin.event(failed, &mut host).unwrap();
        assert!(matches!(cmds.as_slice(), [HostCommand::Log { .. }]));
        assert!(host.blobs.is_empty());
    }

    #[test]
    fn ass_requests_are_refused_without_touching_opaque_transfer_ref() {
        let mut plugin = Translator::default();
        let mut host = MockHost::default();
        let event = subtitle_translate_request_host_mediated(
            &mut host,
            Id(30),
            Id(7),
            generation(),
            1,
            None,
            "ja",
            SubtitleFormat::Ass,
        );
        let source_blob = match &event {
            HostEvent::SubtitleTranslateRequest { source_blob, .. } => *source_blob,
            other => panic!("unexpected event: {other:?}"),
        };
        let cmds = plugin.event(event, &mut host).unwrap();
        assert!(matches!(cmds.as_slice(), [HostCommand::Log { .. }]));
        assert!(!host.taken_blobs.contains(&source_blob));
        assert!(!host.closed.contains(&source_blob));
        assert!(host.blobs.is_empty());
    }

    #[test]
    fn webvtt_parser_requires_header_and_valid_timing() {
        assert_eq!(parse_webvtt(TRANSLATED.as_bytes()).unwrap().1, 1);
        assert!(
            parse_webvtt(
                "\u{feff}WEBVTT - title\n\n01:02:03.004 --> 01:02:04.000 align:start\nx\n"
                    .as_bytes()
            )
            .is_ok()
        );
        for bad in [
            "",
            "1\n00:00:01,000 --> 00:00:02,000\nsrt\n",
            "WEBVTT\n\nno cues here\n",
            "WEBVTT\n\n00:61.000 --> 00:62.000\nbad minutes\n",
        ] {
            assert!(parse_webvtt(bad.as_bytes()).is_err(), "{bad:?}");
        }
        assert!(parse_webvtt(&vec![b'a'; super::MAX_SUBTITLE_BYTES + 1]).is_err());
    }

    #[test]
    fn manifest_declares_host_mediated_transfer_without_raw_network() {
        let manifest: Manifest = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        manifest.validate().unwrap();
        assert_eq!(manifest.permissions, vec![Capability::SubtitleTranslate]);
        let transfer = manifest.subtitle_transfer.expect("subtitle_transfer");
        assert_eq!(transfer.mode, SubtitleTransferMode::HostMediated);
        assert_eq!(transfer.endpoints, vec![ENDPOINT.to_owned()]);
    }

    fn request_in_window(
        plugin: &mut Translator,
        host: &mut MockHost,
        window: u64,
        request_id: u64,
    ) -> Vec<HostCommand> {
        let event = subtitle_translate_request_host_mediated(
            host,
            Id(request_id),
            Id(7),
            generation(),
            3,
            Some("en".into()),
            "zh-Hans",
            SubtitleFormat::WebVtt,
        );
        plugin
            .event(scoped_event(window, generation(), event), host)
            .unwrap()
    }

    #[test]
    fn request_cancelled_window_closed_and_media_closed_reclaim_pending_quota() {
        let mut plugin = Translator::default();
        let mut host = MockHost::default();

        // 1. 8 cancelled requests must reclaim all 8 slots so the 9th request still runs.
        for id in 1..=8 {
            let cmds = request_in_window(&mut plugin, &mut host, 1, id);
            assert!(matches!(
                cmds.as_slice(),
                [HostCommand::ExecuteScopedSubtitleTransfer { .. }]
            ));
            let _ = host.detach_command_blobs(&cmds).unwrap();
            plugin
                .event(
                    scoped_event(
                        1,
                        generation(),
                        HostEvent::RequestCancelled { request_id: Id(id) },
                    ),
                    &mut host,
                )
                .unwrap();
        }
        let ninth = request_in_window(&mut plugin, &mut host, 1, 9);
        assert!(matches!(
            ninth.as_slice(),
            [HostCommand::ExecuteScopedSubtitleTransfer { .. }]
        ));
        let _ = host.detach_command_blobs(&ninth).unwrap();

        // 2. Fill remaining 7 slots on window 2 -> 9th active concurrent request hits busy cap.
        for id in 10..=16 {
            let cmds = request_in_window(&mut plugin, &mut host, 2, id);
            assert!(matches!(
                cmds.as_slice(),
                [HostCommand::ExecuteScopedSubtitleTransfer { .. }]
            ));
            let _ = host.detach_command_blobs(&cmds).unwrap();
        }
        let busy = request_in_window(&mut plugin, &mut host, 2, 17);
        assert!(matches!(
            busy.as_slice(),
            [HostCommand::Log { message, .. }] if message.contains("busy")
        ));

        // 3. MediaClosed on window 1 frees only window 1's slot (preserving window 2's 7 slots).
        plugin
            .event(
                scoped_event(
                    1,
                    generation(),
                    HostEvent::MediaClosed {
                        generation: generation(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert_eq!(plugin.pending.len(), 7);

        // 4. WindowClosed on window 2 frees all 7 slots on window 2.
        plugin
            .event(HostEvent::WindowClosed { window: Id(2) }, &mut host)
            .unwrap();
        assert!(plugin.pending.is_empty());
        let resumed = request_in_window(&mut plugin, &mut host, 3, 18);
        assert!(matches!(
            resumed.as_slice(),
            [HostCommand::ExecuteScopedSubtitleTransfer { .. }]
        ));
    }
}
