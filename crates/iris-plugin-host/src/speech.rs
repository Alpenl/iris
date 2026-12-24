//! Upload only host-decoded PCM to the manifest's exact endpoint after local consent.
use anyhow::{Context, Result, ensure};
use iris_api::SpeechService;
use iris_base::net::http_client::{
    self, AddressKind, ConnectionPolicy, HttpCancel, NetworkScope, address_kind,
};
use std::{
    any::Any,
    collections::BTreeMap,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;
struct Destination {
    url: Url,
    cancel: HttpCancel,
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
                    "https" => address_kind(addr.ip().to_canonical()) == AddressKind::Public,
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

pub struct Transcript {
    pub text: String,
    pub summary: Option<String>,
}

pub fn transcribe(service: &SpeechService, pcm: &[u8], cancel: &HttpCancel) -> Result<Transcript> {
    service.validate().map_err(anyhow::Error::msg)?;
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
    let mut body=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"segment.wav\"\r\nContent-Type: audio/wav\r\n\r\n",service.model).into_bytes();
    body.extend_from_slice(&audio);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let headers = BTreeMap::from([(
        "Content-Type".to_owned(),
        format!("multipart/form-data; boundary={boundary}"),
    )]);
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
        "model request failed"
    );
    let result: serde_json::Value = serde_json::from_slice(&http_client::read_bounded(
        &mut response,
        65536,
        false,
        cancel,
        deadline,
    )?)?;
    let parse = |key: &str| {
        result
            .get(key)?
            .as_str()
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
        text: parse("text").context("missing transcript")?,
        summary: parse("summary"),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn consent_does_not_follow_a_redirect_or_change_network_scope() {
        let local = Url::parse("http://127.0.0.1:8178/v1/audio/transcriptions").unwrap();
        let cancel = HttpCancel::default();
        let rule = Destination {
            url: local.clone(),
            cancel: cancel.clone(),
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
        };
        assert!(
            public
                .check_address(&remote, "127.0.0.1:443".parse().unwrap())
                .is_err()
        );
        cancel.cancel();
        assert!(rule.check_url(&local).is_err());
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
