//! Strict RFC 8216 subset policy and sealed-URI rewriter for authenticated HLS manifests,
//! backed by `iris_base::net::hls` syntax parsing.

use std::collections::HashMap;

use anyhow::{Result, anyhow, ensure};
use url::Url;

use iris_base::net::hls::{
    AttributeOptions, HlsLine, HlsLineOptions, has_hls_magic, parse_attributes, parse_lines,
};
use iris_base::net::http_client::validate_parsed_stream_url;

use super::{RouteKind, Routes};

const MAX_REWRITTEN_PLAYLIST: usize = 16 * 1024 * 1024;

pub(super) fn is_hls(prefix: &[u8]) -> bool {
    has_hls_magic(prefix)
}

pub(super) fn rewrite_playlist(input: &str, base: &Url, routes: &Routes) -> Result<String> {
    rewrite_playlist_inner(input, base, routes, None)
}

fn rewrite_playlist_inner(
    input: &str,
    base: &Url,
    routes: &Routes,
    mut extracted: Option<&mut Vec<String>>,
) -> Result<String> {
    let body = input.trim_start_matches('\u{feff}');
    ensure!(
        !body.chars().any(is_forbidden_hls_format),
        "HLS playlist contains forbidden bidi format controls"
    );
    let lines = parse_lines(input, HlsLineOptions::CORE_REWRITE).map_err(|e| anyhow!(e))?;
    let mut out = String::with_capacity(input.len().saturating_mul(2).min(MAX_REWRITTEN_PLAYLIST));
    out.push_str("#EXTM3U\n");
    ensure!(
        out.len() <= MAX_REWRITTEN_PLAYLIST,
        "rewritten playlist exceeds limit"
    );

    let mut variant = false;
    let mut cache = PlaylistCache::default();
    for item in lines {
        let line = item.map_err(|e| anyhow!(e))?;
        let before = out.len();
        match line {
            HlsLine::Empty => {}
            HlsLine::Comment(raw) => out.push_str(raw),
            HlsLine::Tag { raw, name, value } => {
                ensure!(
                    !(matches!(name, "#EXT-X-DEFINE" | "#EXT-X-CONTENT-STEERING")
                        && value.is_some()),
                    "unsupported HLS playlist indirection"
                );
                if name == "#EXT-X-STREAM-INF" && value.is_some() {
                    variant = true;
                }
                if let Some(attrs) = value
                    && name.starts_with("#EXT-X-")
                {
                    match name {
                        // Scalar tags never consult the attribute parser.
                        "#EXT-X-VERSION"
                        | "#EXT-X-TARGETDURATION"
                        | "#EXT-X-MEDIA-SEQUENCE"
                        | "#EXT-X-DISCONTINUITY-SEQUENCE"
                        | "#EXT-X-PLAYLIST-TYPE"
                        | "#EXT-X-BYTERANGE"
                        | "#EXT-X-PROGRAM-DATE-TIME"
                        | "#EXT-X-BITRATE" => out.push_str(raw),
                        "#EXT-X-STREAM-INF"
                        | "#EXT-X-KEY"
                        | "#EXT-X-MEDIA"
                        | "#EXT-X-MAP"
                        | "#EXT-X-START"
                        | "#EXT-X-DATERANGE"
                        | "#EXT-X-I-FRAME-STREAM-INF"
                        | "#EXT-X-IMAGE-STREAM-INF"
                        | "#EXT-X-SESSION-DATA"
                        | "#EXT-X-SESSION-KEY"
                        | "#EXT-X-PART"
                        | "#EXT-X-PART-INF"
                        | "#EXT-X-SERVER-CONTROL"
                        | "#EXT-X-SKIP"
                        | "#EXT-X-PRELOAD-HINT"
                        | "#EXT-X-RENDITION-REPORT" => {
                            out.push_str(name);
                            out.push(':');
                            rewrite_attributes(
                                name,
                                attrs,
                                base,
                                routes,
                                &mut cache,
                                &mut out,
                                extracted.as_deref_mut(),
                            )?;
                        }
                        // Preserve compatibility with private scalar extensions by
                        // skipping unrecognized tags before they reach the demuxer.
                        _ => continue,
                    }
                } else {
                    out.push_str(raw);
                }
            }
            HlsLine::Uri(reference) => {
                let (kind, ext) = if variant {
                    (RouteKind::Playlist, "m3u8")
                } else {
                    (RouteKind::Media, "ts")
                };
                cache.rewrite_reference(
                    reference,
                    kind,
                    ext,
                    base,
                    routes,
                    &mut out,
                    extracted.as_deref_mut(),
                )?;
                variant = false;
            }
        }
        ensure!(
            out.len() - before < 4096,
            "HLS line exceeds the demuxer limit"
        );
        out.push('\n');
        ensure!(
            out.len() <= MAX_REWRITTEN_PLAYLIST,
            "rewritten playlist exceeds limit"
        );
    }
    Ok(out)
}

fn is_forbidden_hls_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200E}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Bounded, zero-network HLS playlist parser entry point for differential fuzz tests.
#[doc(hidden)]
pub mod fuzz_hls {
    use anyhow::Result;
    use url::Url;

    use super::super::Routes;

    /// Parses `input` against `base_url` via `iris-core`'s playlist rewriter and returns
    /// all extracted and validated upstream URIs in encounter order.
    pub fn parse_and_extract_uris(input: &str, base_url: &str) -> Result<Vec<String>> {
        let base = Url::parse(base_url)?;
        let routes = Routes::new("127.0.0.1:9898".parse().unwrap())?;
        let mut uris = Vec::new();
        let _ = super::rewrite_playlist_inner(input, &base, &routes, Some(&mut uris))?;
        Ok(uris)
    }
}

#[derive(Default)]
struct PlaylistCache<'a> {
    by_ref: HashMap<(&'a str, &'static str, &'static str), usize>,
    by_url: HashMap<(Url, &'static str, &'static str), usize>,
    entries: Vec<(String, String)>,
}

impl<'a> PlaylistCache<'a> {
    #[allow(clippy::too_many_arguments)]
    fn rewrite_reference(
        &mut self,
        reference: &'a str,
        kind: RouteKind,
        extension: &'static str,
        base: &Url,
        routes: &Routes,
        out: &mut String,
        extracted: Option<&mut Vec<String>>,
    ) -> Result<()> {
        let tag = kind.tag();
        if let Some(&idx) = self.by_ref.get(&(reference, tag, extension)) {
            let (url_str, local) = &self.entries[idx];
            if let Some(sink) = extracted {
                sink.push(url_str.clone());
            }
            out.push_str(local);
            return Ok(());
        }
        let url = validate_parsed_stream_url(base.join(reference)?)?;
        let idx = if let Some(&existing) = self.by_url.get(&(url.clone(), tag, extension)) {
            existing
        } else {
            let local = routes.seal(&url, kind, extension)?;
            let url_str = url.as_str().to_owned();
            let idx = self.entries.len();
            self.entries.push((url_str, local));
            self.by_url.insert((url, tag, extension), idx);
            idx
        };
        self.by_ref.insert((reference, tag, extension), idx);
        let (url_str, local) = &self.entries[idx];
        if let Some(sink) = extracted {
            sink.push(url_str.clone());
        }
        out.push_str(local);
        Ok(())
    }
}

/// Rewrite complete URI attributes using `iris_base::net::hls::parse_attributes` (RFC 8216 §4.2).
fn rewrite_attributes<'a>(
    tag: &str,
    attrs: &'a str,
    base: &Url,
    routes: &Routes,
    cache: &mut PlaylistCache<'a>,
    out: &mut String,
    mut extracted: Option<&mut Vec<String>>,
) -> Result<()> {
    let parsed = parse_attributes(attrs, AttributeOptions::CORE_REWRITE).map_err(|e| anyhow!(e))?;
    for (idx, attr) in parsed.into_iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(attr.name);
        out.push('=');
        if attr.quoted {
            out.push('"');
        }
        if attr.name == "URI" || attr.name.ends_with("-URI") {
            ensure!(
                attr.quoted && !attr.value.is_empty(),
                "invalid HLS URI attribute"
            );
            let (kind, fallback) = match tag {
                "#EXT-X-MEDIA"
                | "#EXT-X-I-FRAME-STREAM-INF"
                | "#EXT-X-IMAGE-STREAM-INF"
                | "#EXT-X-RENDITION-REPORT" => (RouteKind::Playlist, "m3u8"),
                "#EXT-X-KEY" | "#EXT-X-SESSION-KEY" => (RouteKind::Key, "key"),
                "#EXT-X-MAP" => (RouteKind::Media, "mp4"),
                _ => (RouteKind::Media, "ts"),
            };
            cache.rewrite_reference(
                attr.value,
                kind,
                fallback,
                base,
                routes,
                out,
                extracted.as_deref_mut(),
            )?;
        } else {
            out.push_str(attr.value);
        }
        if attr.quoted {
            out.push('"');
        }
        ensure!(
            out.len() <= MAX_REWRITTEN_PLAYLIST,
            "rewritten playlist exceeds limit"
        );
    }
    Ok(())
}
