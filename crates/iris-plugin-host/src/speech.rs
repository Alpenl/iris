//! Upload only host-decoded PCM to the user's selected endpoint after local consent.
pub mod minutes;
pub mod voices;
use anyhow::{Context, Result, ensure};
use iris_api::SpeechService;
use iris_base::net::http_client::{
    self, AddressKind, ConnectionPolicy, HttpCancel, NetworkScope, address_kind,
};
use serde::Deserialize;
use std::{
    any::Any,
    collections::BTreeMap,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

const CODEX_TRANSCRIPTION_URL: &str = "https://chatgpt.com/backend-api/transcribe";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechEndpoint {
    pub endpoint: String,
    pub model: String,
    pub language: Option<String>,
    #[serde(default)]
    pub codex_login: bool,
}

impl SpeechEndpoint {
    /// Where the audio goes, short enough to read before agreeing to it.
    pub fn place(&self) -> String {
        if self.codex_login {
            return "本机 Codex 的 ChatGPT 登录".into();
        }
        let Ok(url) = Url::parse(&self.endpoint) else {
            return self.endpoint.clone();
        };
        let host = url.host_str().unwrap_or_default();
        let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
        format!("{}{host}{port}", if self.is_local() { "本机 " } else { "" })
    }
    /// A service on this computer may still pass the audio on.
    pub fn is_local(&self) -> bool {
        let Ok(url) = Url::parse(&self.endpoint) else {
            return false;
        };
        match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(name)) => name == "localhost",
            None => false,
        }
    }
    fn validate(&self) -> Result<()> {
        SpeechService {
            endpoint: self.endpoint.clone(),
            model: self.model.clone(),
        }
        .validate()
        .map_err(anyhow::Error::msg)?;
        ensure!(
            !self.codex_login || self.endpoint == CODEX_TRANSCRIPTION_URL,
            "Codex login requires the fixed ChatGPT transcription URL"
        );
        if let Some(language) = &self.language {
            ensure!(
                language.len() <= 35
                    && language.split('-').all(|part| !part.is_empty()
                        && part.len() <= 8
                        && part.bytes().all(|b| b.is_ascii_alphanumeric()))
                    && language
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphabetic),
                "invalid speech language"
            );
        }
        Ok(())
    }
}

/// Only host configuration may add destinations to the reviewed panel service.
/// Read once per consent card. Never retry a request on another service.
pub fn services(declared: SpeechService) -> Result<Vec<SpeechEndpoint>> {
    let data = iris_core::settings::path()
        .map(|path| {
            iris_base::fs_util::read_regular_file_bounded(
                &path.with_file_name("speech-endpoints.json"),
                16 * 1024,
            )
        })
        .transpose()?
        .flatten();
    service_list(declared, data.as_deref())
}

fn service_list(declared: SpeechService, data: Option<&[u8]>) -> Result<Vec<SpeechEndpoint>> {
    let declared = SpeechEndpoint {
        endpoint: declared.endpoint,
        model: declared.model,
        language: None,
        codex_login: false,
    };
    declared.validate()?;
    let mut choices = vec![declared];
    if let Some(data) = data {
        let configured: Vec<SpeechEndpoint> = serde_json::from_slice(data)?;
        ensure!(configured.len() <= 16, "too many speech services");
        for service in configured {
            service.validate()?;
            if !choices.contains(&service) {
                choices.push(service);
            }
        }
    }
    Ok(choices)
}

// Codex auth file fields adapted from the same MIT-licensed upstream as TranscribeResponse.
#[derive(Deserialize)]
struct CodexAuth {
    #[serde(alias = "authMode")]
    auth_mode: Option<String>,
    tokens: CodexTokens,
}

#[derive(Deserialize)]
struct CodexTokens {
    access_token: String,
    account_id: Option<String>,
}

fn codex_headers(headers: &mut BTreeMap<String, String>) -> Result<()> {
    let dir = std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")))
        .context("Codex configuration directory unavailable")?;
    let data = iris_base::fs_util::read_regular_file_bounded(&dir.join("auth.json"), 256 * 1024)
        .context("could not read Codex login")?
        .context("Codex login file unavailable")?;
    let auth: CodexAuth =
        serde_json::from_slice(&data).map_err(|_| anyhow::anyhow!("invalid Codex login file"))?;
    ensure!(
        auth.auth_mode
            .as_deref()
            .is_none_or(|mode| matches!(mode, "chatgpt" | "chatgpt_auth_tokens")),
        "Codex is not signed in with ChatGPT"
    );
    ensure!(
        !auth.tokens.access_token.is_empty()
            && auth
                .tokens
                .access_token
                .bytes()
                .all(|byte| byte.is_ascii_graphic()),
        "invalid Codex access token"
    );
    headers.insert(
        "Authorization".into(),
        format!("Bearer {}", auth.tokens.access_token),
    );
    headers.insert("Originator".into(), "Iris".into());
    if let Some(account_id) = auth.tokens.account_id {
        ensure!(
            !account_id.is_empty() && account_id.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid ChatGPT account ID"
        );
        headers.insert("ChatGPT-Account-Id".into(), account_id);
    }
    Ok(())
}

struct Destination {
    url: Url,
    cancel: HttpCancel,
    codex_login: bool,
}
impl ConnectionPolicy for Destination {
    fn check_url(&self, url: &Url) -> Result<()> {
        ensure!(
            url == &self.url && !self.cancel.is_cancelled(),
            "destination not authorized"
        );
        Ok(())
    }
    fn check_address(&self, url: &Url, addr: SocketAddr) -> Result<()> {
        self.check_url(url)?;
        ensure!(
            url.port_or_known_default() == Some(addr.port())
                && match url.scheme() {
                    "http" => addr.ip() == std::net::Ipv4Addr::LOCALHOST && addr.port() >= 1024,
                    "https" => {
                        let ip = addr.ip().to_canonical();
                        address_kind(ip) == AddressKind::Public
                            // Surge resolves proxied names to 198.18/16. Only the fixed,
                            // certificate-verified Codex destination may use this route.
                            || (self.codex_login
                                && url.as_str() == CODEX_TRANSCRIPTION_URL
                                && matches!(ip, std::net::IpAddr::V4(ip) if ip.octets()[..2] == [198, 18]))
                    }
                    _ => false,
                },
            "address denied"
        );
        Ok(())
    }
    fn bypass_proxy(&self, _: &Url) -> bool {
        true
    }
    fn cancel(&self) -> &HttpCancel {
        &self.cancel
    }
    fn reserve_dns(&self) -> Result<Box<dyn Any + Send + Sync>> {
        Ok(Box::new(()))
    }
}

/// Seconds to decode ahead for `split`: the longest segment and the shortest one after it.
pub const LOOKAHEAD: f64 = 15.;
const LONGEST: usize = 10 * 32_000;
const SHORTEST: usize = 5 * 32_000;

/// How many bytes of `pcm` to send next. Cuts in the longest pause, so words stay whole, and
/// leaves enough for another segment, so a recording never ends on a scrap.
pub fn split(pcm: &[u8]) -> usize {
    const FRAME: usize = 640; // 20 ms
    if pcm.len() <= LONGEST {
        return pcm.len();
    }
    let end = LONGEST.min(pcm.len() - SHORTEST).max(SHORTEST + FRAME);
    let levels: Vec<f64> = pcm[SHORTEST..end]
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|frame| {
            let power: f64 = (frame.as_chunks::<2>().0.iter())
                .map(|&sample| f64::from(i16::from_le_bytes(sample)).powi(2))
                .sum();
            10. * (power / (FRAME / 2) as f64).max(1.).log10()
        })
        .collect();
    // A pause is quiet for this recording, whatever its noise floor is.
    let mut sorted = levels.clone();
    sorted.sort_by(f64::total_cmp);
    let (low, high) = (sorted[sorted.len() / 50], sorted[sorted.len() * 9 / 10]);
    let quiet = low + (high - low) * 0.25;
    let (mut start, mut longest) = (0, 0..0);
    for (i, &level) in levels.iter().enumerate() {
        if level > quiet {
            start = i + 1;
        } else if i + 1 - start > longest.len() {
            longest = start..i + 1;
        }
    }
    SHORTEST + (longest.start + longest.end) / 2 * FRAME
}

fn wav(pcm: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        !pcm.is_empty() && pcm.len() <= 480_000 && pcm.len().is_multiple_of(2),
        "invalid audio block"
    );
    let size = pcm.len() as u32;
    let mut result = Vec::with_capacity(pcm.len() + 44);
    result.extend_from_slice(b"RIFF");
    result.extend_from_slice(&(size + 36).to_le_bytes());
    result.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    result.extend_from_slice(&16_000_u32.to_le_bytes());
    result.extend_from_slice(&32_000_u32.to_le_bytes());
    result.extend_from_slice(b"\x02\0\x10\0data");
    result.extend_from_slice(&size.to_le_bytes());
    result.extend_from_slice(pcm);
    Ok(result)
}

// Adapted from codex-asr (MIT), Wangnov/codex-asr@e6ecdba0276e6a4e612c2dd61923bb23c20f48c7,
// src/lib.rs. See the workspace LICENSE-MIT for the upstream copyright.
#[derive(Debug, Deserialize)]
struct TranscribeResponse {
    text: Option<String>,
    #[serde(default)]
    summary: serde_json::Value,
}

pub struct Transcript {
    pub text: String,
    pub summary: Option<String>,
}

pub fn transcribe(service: &SpeechEndpoint, pcm: &[u8], cancel: &HttpCancel) -> Result<Transcript> {
    service.validate()?;
    let url = Url::parse(&service.endpoint)?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.query().is_none(),
        "invalid service"
    );
    let scope = NetworkScope::authorized(
        url.clone(),
        Arc::new(Destination {
            url: url.clone(),
            cancel: cancel.clone(),
            codex_login: service.codex_login,
        }),
    )?;
    let boundary = "IrisAudioSegment";
    let audio = wav(pcm)?;
    ensure!(
        !audio
            .windows(boundary.len())
            .any(|w| w == boundary.as_bytes()),
        "multipart collision"
    );
    let mut body = Vec::new();
    if !service.codex_login {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{}\r\n",
                service.model
            )
            .as_bytes(),
        );
    }
    // Optional language field adapted from codex-asr's transcribe_bytes.
    if let Some(language) = &service.language {
        body.extend_from_slice(format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{language}\r\n"
        ).as_bytes());
    }
    body.extend_from_slice(format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"segment.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    ).as_bytes());
    body.extend_from_slice(&audio);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let mut headers = BTreeMap::from([(
        "Content-Type".to_owned(),
        format!("multipart/form-data; boundary={boundary}"),
    )]);
    if service.codex_login {
        codex_headers(&mut headers)?;
    }
    let deadline = Instant::now() + Duration::from_secs(45);
    let mut response = http_client::open_stream_once(
        http_client::Request {
            method: "POST",
            url,
            body: Some(&body),
            range: None,
            headers: &headers,
        },
        &scope,
        cancel,
        deadline,
    )?;
    ensure!(
        (200..300).contains(&response.status),
        "model request failed (HTTP {})",
        response.status
    );
    let result: TranscribeResponse = serde_json::from_slice(&http_client::read_bounded(
        &mut response,
        65536,
        false,
        cancel,
        deadline,
    )?)?;
    let parse = |field: Option<&str>| {
        field
            .map(str::trim)
            .filter(|s| {
                s.len() <= 8192
                    && !s
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
            })
            .map(str::to_owned)
    };
    Ok(Transcript {
        text: parse(result.text.as_deref()).context("missing transcript")?,
        summary: parse(result.summary.as_str()),
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_choices_preserve_order_and_reject_invalid_lists() {
        let base = SpeechService {
            endpoint: "http://127.0.0.1:8178/transcribe".into(),
            model: "one".into(),
        };
        let mut other = base.clone();
        other.model = "two".into();
        let mut remote = other.clone();
        remote.endpoint = "https://speech.example.org/transcribe".into();
        let data = serde_json::to_vec(&[&other, &base, &remote, &other]).unwrap();
        let defaults = service_list(base.clone(), None).unwrap();
        assert_eq!(defaults.len(), 1);
        assert_eq!(defaults[0].endpoint, base.endpoint);
        assert_eq!(defaults[0].model, base.model);
        assert_eq!(defaults[0].language, None);
        let list = service_list(base.clone(), Some(&data)).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[1].model, other.model);
        assert_eq!(list[2].endpoint, remote.endpoint);

        let hinted = br#"[{"endpoint":"http://127.0.0.1:8178/transcribe","model":"one","language":"zh-CN"}]"#;
        let list = service_list(base.clone(), Some(hinted)).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].language.as_deref(), Some("zh-CN"));
        let too_many = serde_json::to_vec(&vec![base.clone(); 17]).unwrap();
        for bad in [
            too_many.as_slice(),
            br#"[{"endpoint":"http://127.0.0.1:8178/t","model":"ok"},{"endpoint":"http://example.org/t","model":"bad"}]"#,
            br#"[{"endpoint":"https://example.org/t","model":"ok","key":"bad"}]"#,
            br#"[{"endpoint":"https://example.org/t","model":"ok","language":"zh\r\n"}]"#,
            b"[",
        ] {
            assert!(service_list(base.clone(), Some(bad)).is_err());
        }
    }

    #[test]
    fn codex_login_is_tied_to_the_exact_transcription_url() {
        let mut endpoint = SpeechEndpoint {
            endpoint: CODEX_TRANSCRIPTION_URL.into(),
            model: "codex-asr".into(),
            language: Some("zh".into()),
            codex_login: true,
        };
        assert!(endpoint.validate().is_ok());
        for other in [
            "https://chatgpt.com/backend-api/transcribe/other",
            "https://chatgpt.com:8443/backend-api/transcribe",
            "https://api.example.org/backend-api/transcribe",
            "http://127.0.0.1:8178/backend-api/transcribe",
        ] {
            endpoint.endpoint = other.into();
            assert!(endpoint.validate().is_err());
            endpoint.codex_login = false;
            assert!(endpoint.validate().is_ok());
            endpoint.codex_login = true;
        }
    }

    #[test]
    fn consent_does_not_follow_a_redirect_or_change_network_scope() {
        let local = Url::parse("http://127.0.0.1:8178/v1/audio/transcriptions").unwrap();
        let cancel = HttpCancel::default();
        let rule = Destination {
            url: local.clone(),
            cancel: cancel.clone(),
            codex_login: false,
        };
        assert!(
            rule.check_address(&local, "127.0.0.1:8178".parse().unwrap())
                .is_ok()
        );
        assert!(
            rule.check_address(&local, "127.0.0.1:8179".parse().unwrap())
                .is_err()
        );
        assert!(
            rule.check_address(&local, "192.168.1.1:8178".parse().unwrap())
                .is_err()
        );
        assert!(rule.check_url(&local.join("/other").unwrap()).is_err());
        let remote = Url::parse("https://asr.example.org/v1").unwrap();
        let public = Destination {
            url: remote.clone(),
            cancel: cancel.clone(),
            codex_login: false,
        };
        assert!(
            public
                .check_address(&remote, "127.0.0.1:443".parse().unwrap())
                .is_err()
        );
        let codex_url = Url::parse(CODEX_TRANSCRIPTION_URL).unwrap();
        let fake_ip = "198.18.29.239:443".parse().unwrap();
        let codex = Destination {
            url: codex_url.clone(),
            cancel: cancel.clone(),
            codex_login: true,
        };
        assert!(codex.check_address(&codex_url, fake_ip).is_ok());
        assert!(
            codex
                .check_address(&codex_url, "192.168.1.1:443".parse().unwrap())
                .is_err()
        );
        assert!(public.check_address(&remote, fake_ip).is_err());
        cancel.cancel();
        assert!(rule.check_url(&local).is_err());
    }

    /// Speech-like noise with a hiss in the pauses, given in milliseconds.
    fn talk(ms: usize, pauses: &[std::ops::Range<usize>]) -> Vec<u8> {
        (0..ms * 16)
            .flat_map(|i| {
                let loud = if pauses.iter().any(|p| p.contains(&(i / 16))) {
                    40
                } else {
                    4000
                };
                (if i % 7 < 3 { loud } else { -loud } as i16).to_le_bytes()
            })
            .collect()
    }

    #[test]
    fn segments_end_in_the_longest_pause_and_leave_no_scrap() {
        let cut = |ms, pauses: &[_]| split(&talk(ms, pauses)) / 32;
        assert_eq!(cut(15_000, &[5500..5700, 7000..7600, 9000..9200]), 7300);
        // Pauses outside the range do not count, however long.
        assert_eq!(cut(15_000, &[2000..4000, 6000..6200, 11_000..13_000]), 6100);
        // The rest is short enough to send whole.
        assert_eq!(cut(10_000, &[5500..5700, 7000..7600]), 10_000);
        // A later pause would leave less than a segment behind.
        assert_eq!(cut(10_400, &[5100..5200, 8000..9000]), 5140);
        for ms in [10_001, 10_020, 12_000, 15_000] {
            let cut = cut(ms, &[]);
            assert!((5000..=10_000).contains(&cut) && ms - cut >= 4900, "{cut}");
        }
    }

    #[test]
    fn wav_is_mono_s16_and_bounded() {
        assert!(wav(&[]).is_err());
        assert!(wav(&[0]).is_err());
        assert!(wav(&vec![0; 480002]).is_err());
        let w = wav(&[7, 3]).unwrap();
        assert_eq!(w.len(), 46);
        assert_eq!(&w[24..28], &16000_u32.to_le_bytes());
        assert_eq!(&w[44..], &[7, 3]);
    }
}
