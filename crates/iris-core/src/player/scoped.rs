//! Ready externally-scoped media admission. No plugin arguments become mpv options.

use std::sync::Arc;

use anyhow::{Result, ensure};
use iris_mpv::Mpv;

use super::machine::{MediaIdentity, OpeningTransport};
use super::{Chapter, Session};
use crate::library::Kind;
use crate::media_uri::MediaUri;
use crate::photo::Photo;
use crate::settings::Settings;

/// Demuxer profile admitted for an externally-scoped media stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamProfile {
    Hls,
}

/// Sealed loopback attachment prepared alongside a [`ScopedPlayback`].
#[derive(Clone, Debug)]
pub struct ScopedAttachment {
    pub id: String,
    pub url: String,
    pub label: String,
    pub lang: Option<String>,
    pub default: bool,
    pub audio: bool,
}

/// Host-side handle to an externally-scoped media relay (e.g. protocol-2 plugin stream).
pub trait ScopedStream: Send + Sync {
    fn root_url(&self) -> Result<String>;
    fn is_cancelled(&self) -> bool;
    fn advance_seek(&self) -> Result<()>;
    fn stop(&self);
}

struct EmptyScoped;
impl ScopedStream for EmptyScoped {
    fn root_url(&self) -> Result<String> {
        anyhow::bail!("no scoped stream")
    }
    fn is_cancelled(&self) -> bool {
        true
    }
    fn advance_seek(&self) -> Result<()> {
        Ok(())
    }
    fn stop(&self) {}
}

pub(super) fn empty_scoped() -> std::sync::Weak<dyn ScopedStream> {
    std::sync::Weak::<EmptyScoped>::new()
}

/// The application has already resolved history, user intent and provider defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScopedStart {
    pub position: f64,
    pub paused: bool,
}

impl ScopedStart {
    pub fn valid_position(seconds: f64) -> bool {
        (0.0..=super::time_parse::MAX_JUMP_SECONDS).contains(&seconds)
    }
}

/// Ready-to-open scoped media playback descriptor admitted by [`Session::open_scoped`].
pub struct ScopedPlayback {
    pub url: String,
    pub profile: Option<StreamProfile>,
    pub kind: Kind,
    pub title: String,
    pub is_live: bool,
    pub photo: Option<Photo>,
    pub attachments: Vec<ScopedAttachment>,
    /// Optional initial plugin chapter timeline (`(owner_installation_id, chapters)`).
    pub chapters: Option<(String, Vec<Chapter>)>,
    pub stream: Arc<dyn ScopedStream>,
}

const MAX_SCOPED_ATTACHMENTS: usize = 32;
const MAX_SCOPED_ATTACHMENT_URL_BYTES: usize = 16 * 1024;

fn has_forbidden_scoped_char(text: &str) -> bool {
    crate::text::has_control_or_bidi(text)
}

fn has_forbidden_scoped_url_char(url: &str) -> bool {
    let memory_payload = url
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("memory://"));
    if memory_payload {
        crate::text::has_disallowed_multiline_char(url)
    } else {
        crate::text::has_control_or_bidi(url)
    }
}

fn validate_scoped_attachments(attachments: &[ScopedAttachment]) -> Result<()> {
    ensure!(
        attachments.len() <= MAX_SCOPED_ATTACHMENTS,
        "too many scoped attachments"
    );
    for attachment in attachments {
        ensure!(
            !attachment.id.is_empty()
                && attachment.id.len() <= 110
                && !has_forbidden_scoped_char(&attachment.id),
            "invalid scoped attachment id"
        );
        ensure!(
            !attachment.url.is_empty()
                && attachment.url.len() <= MAX_SCOPED_ATTACHMENT_URL_BYTES
                && !has_forbidden_scoped_url_char(&attachment.url),
            "invalid scoped attachment URL"
        );
        ensure!(
            attachment.label.len() <= 256 && !has_forbidden_scoped_char(&attachment.label),
            "invalid scoped attachment label"
        );
        if let Some(lang) = &attachment.lang {
            ensure!(
                lang.len() <= 48
                    && lang
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
                "invalid scoped attachment language"
            );
        }
    }
    Ok(())
}

const OPAQUE_FORMATS: &str = "mov,matroska,mpegts,mpeg,mpegvideo,avi,flv,ogg,mp3,aac,ac3,eac3,flac,wav,aiff,webvtt,srt,ass,yuv4mpegpipe,jpeg_pipe,png_pipe,webp_pipe,bmp_pipe,tiff_pipe,gif,ico,avif";

fn options(profile: Option<StreamProfile>) -> Vec<(&'static str, String)> {
    let (format, protocols, formats, references) = match profile {
        Some(StreamProfile::Hls) => (
            "hls",
            "http,tcp,crypto",
            "hls,mpegts,mov,aac,ac3,eac3,mp3,webvtt",
            true,
        ),
        None => ("", "http,tcp", OPAQUE_FORMATS, false),
    };
    vec![
        ("demuxer", "lavf".into()),
        ("demuxer-lavf-format", format.into()),
        (
            "access-references",
            if references { "yes" } else { "no" }.into(),
        ),
        (
            "demuxer-lavf-o",
            format!(
                "protocol_whitelist=%{}%{protocols},format_whitelist=%{}%{formats},enable_drefs=0,use_absolute_path=0,reconnect=1,reconnect_delay_max=2,reconnect_on_network_error=1,reconnect_on_http_error=%7%502,503",
                protocols.len(),
                formats.len()
            ),
        ),
        ("autoload-files", "no".into()),
        ("sub-auto", "no".into()),
        ("audio-file-auto", "no".into()),
        (
            "stream-lavf-o",
            "reconnect=1,reconnect_delay_max=2,reconnect_on_network_error=1,reconnect_on_http_error=%7%502,503".into(),
        ),
    ]
}

pub(super) fn restore_attachment_policy(mpv: &Mpv) -> Result<()> {
    for (key, value) in options(None) {
        mpv.set_property_string(&format!("file-local-options/{key}"), &value)?;
    }
    Ok(())
}

impl Session {
    pub fn open_scoped(
        &mut self,
        playback: Arc<ScopedPlayback>,
        uri: MediaUri,
        settings: &Settings,
        start: ScopedStart,
    ) -> Result<()> {
        self.open_scoped_inner(playback, uri, settings, start, true)
    }

    pub(super) fn reopen_scoped_after_gpu_reset(
        &mut self,
        playback: Arc<ScopedPlayback>,
        uri: MediaUri,
        settings: &Settings,
        resume: f64,
    ) -> Result<()> {
        let position = if playback.is_live { 0. } else { resume };
        self.open_scoped_inner(
            playback,
            uri,
            settings,
            ScopedStart {
                position,
                paused: false,
            },
            false,
        )
    }

    fn open_scoped_inner(
        &mut self,
        playback: Arc<ScopedPlayback>,
        uri: MediaUri,
        settings: &Settings,
        start: ScopedStart,
        user_open: bool,
    ) -> Result<()> {
        ensure!(
            !matches!(uri, MediaUri::Local(_)),
            "plugin media cannot adopt a local identity"
        );
        ensure!(
            ScopedStart::valid_position(start.position),
            "invalid stream start position"
        );
        ensure!(
            !playback.is_live || start.position == 0.,
            "cannot seek a live stream"
        );
        ensure!(!playback.stream.is_cancelled(), "playback session expired");
        validate_scoped_attachments(&playback.attachments)?;
        if let Some((_, chapters)) = &playback.chapters {
            super::enhance::validate_plugin_chapters(chapters)?;
        }
        let same_stream = self
            .machine
            .source
            .scoped_playback()
            .is_some_and(|old| Arc::ptr_eq(old, &playback));
        if user_open && same_stream {
            playback.stream.advance_seek()?;
        }
        let unpause = !start.paused && self.should_unpause_on_open(playback.kind, user_open);
        self.reset_backend_for_load()?;
        self.machine.on_eof = settings.on_eof;
        let mut owned = options(playback.profile);
        if playback.kind == Kind::Photo {
            owned.extend(self.photo_load_options(playback.photo.as_ref()));
        } else {
            if playback.kind == Kind::Audio {
                owned.push(("audio-display", "no".into()));
            }
            if start.position > 0. {
                owned.push(("start", format!("+{:.3}", start.position)));
            }
        }
        // mpv's pause property is global. Apply it before loadfile so a paused quality
        // change cannot emit audio while the replacement is opening.
        if start.paused {
            self.mpv.set_property_string("pause", "yes")?;
        }
        owned.push((
            "loop-file",
            self.machine.loop_value(playback.is_live).into(),
        ));
        let opts: Vec<_> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let old_relay = self.event_pump.set_relay(Default::default());
        let old_scope = self.event_pump.set_scoped(Arc::downgrade(&playback.stream));
        let id = match self
            .mpv
            .loadfile_with_options(&playback.url, "replace", &opts)
        {
            Ok(id) => id,
            Err(error) => {
                self.event_pump.set_relay(old_relay);
                self.event_pump.set_scoped(old_scope);
                return Err(error.into());
            }
        };
        let pending_tracks = playback.attachments.clone();
        let pending_chapters = user_open.then(|| playback.chapters.clone()).flatten();
        let profile_label = match playback.profile {
            Some(StreamProfile::Hls) => "hls",
            None => "direct",
        };
        let attachment_count = playback.attachments.len();
        let kind = playback.kind;
        let is_live = playback.is_live;
        let title = (!playback.title.trim().is_empty()).then(|| playback.title.clone());
        let photo = playback.photo.clone();
        self.prepare_enhancements_for_load();
        let ops = self.machine.begin_load(
            id,
            MediaIdentity {
                local_path: None,
                uri: uri.to_uri_string(),
                title,
                private_identity: false,
                kind,
                photo,
            },
            is_live,
            OpeningTransport::PluginScoped {
                playback,
                pending_tracks,
                pending_chapters,
            },
            unpause,
        );
        if start.paused {
            self.machine.state.paused = true;
        }
        let _ = self.run_ops(ops);
        crate::logging::event(
            crate::logging::EventLevel::Info,
            "player",
            "media_open",
            serde_json::json!({
                "source": "plugin_scoped",
                "kind": format!("{kind:?}"),
                "profile": profile_label,
                "is_live": is_live,
                "has_resume": start.position > 0.,
                "attachments": attachment_count,
            }),
        );
        Ok(())
    }

    pub fn scoped_stream(&self) -> Option<Arc<dyn ScopedStream>> {
        self.machine.source.scoped_stream()
    }

    pub fn release_scoped(&mut self) {
        if self.machine.source.is_plugin_scoped() {
            if let Err(err) = self.stop() {
                log::warn!("stopping scoped playback failed: {err:#}");
                self.discard_scoped();
            }
            return;
        }
        self.event_pump.set_scoped(empty_scoped());
    }

    pub(super) fn discard_scoped(&mut self) {
        if self.machine.source.is_plugin_scoped() {
            self.enhancements.tracks.clear();
            self.enhancements.monitor_lut = None;
            self.enhancements.loading_luts.clear();
            self.finish_transition_to_idle(false);
        } else {
            self.event_pump.set_scoped(empty_scoped());
        }
    }
}

#[cfg(test)]
#[path = "scoped/tests/lifecycle.rs"]
mod tests;

#[cfg(test)]
mod validation_tests {
    use super::{ScopedAttachment, validate_scoped_attachments};

    fn valid_attachment() -> ScopedAttachment {
        ScopedAttachment {
            id: "sub-1".into(),
            url: "memory://WEBVTT\n".into(),
            label: "English".into(),
            lang: Some("en".into()),
            default: false,
            audio: false,
        }
    }

    #[test]
    fn scoped_attachment_validation_rejects_controls_bidi_bad_languages_and_overflow() {
        let mut control = valid_attachment();
        control.label = "bad\u{202e}label".into();
        assert!(validate_scoped_attachments(&[control]).is_err());

        let mut bad_lang = valid_attachment();
        bad_lang.lang = Some("en_US".into());
        assert!(validate_scoped_attachments(&[bad_lang]).is_err());

        let mut too_many = Vec::new();
        for _ in 0..33 {
            too_many.push(valid_attachment());
        }
        assert!(validate_scoped_attachments(&too_many).is_err());

        let memory = valid_attachment();
        assert!(validate_scoped_attachments(&[memory]).is_ok());

        let mut nul_memory = valid_attachment();
        nul_memory.url = "memory://WEBVTT\0".into();
        assert!(validate_scoped_attachments(&[nul_memory]).is_err());

        let mut http_newline = valid_attachment();
        http_newline.url = "https://example.invalid/sub\n".into();
        assert!(validate_scoped_attachments(&[http_newline]).is_err());
    }
}
