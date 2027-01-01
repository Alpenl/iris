//! The frozen editor used two different hashes. A media document's filename
//! is SHA-256(uri). Each explicit time link uses SHA-256(asset_dir || uri),
//! even when no frame has ever been stored. Never open a URI from the text.
use super::{Database, Draft, References, Result, Version, asset_group, sha};
use crate::import::media;
use iris_base::text::hex_encode;
use iris_core::library::Location;
use ring::digest::{Context, SHA256};
use std::collections::{HashMap, HashSet};

#[derive(Default, PartialEq, Eq)]
pub(super) struct Links {
    pub linked: usize,
    pub unresolved: usize,
}

fn prefixes(version: &Version) -> Vec<Context> {
    let path = version
        .source
        .root
        .join("notes")
        .join(asset_group(&version.stem))
        .join(sha(version.stem.as_bytes()));
    let context = |bytes: &[u8]| {
        let mut hash = Context::new(&SHA256);
        hash.update(bytes);
        hash
    };
    let bytes = path.as_os_str().as_encoded_bytes();
    #[cfg(windows)]
    {
        // Windows canonicalize() adds a verbatim drive prefix, but the old
        // APPDATA path may have been an ordinary absolute drive path.
        if let Some(plain) = bytes.strip_prefix(br"\\?\")
            && matches!(plain, [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..])
        {
            return vec![context(bytes), context(plain)];
        }
    }
    vec![context(bytes)]
}

pub(super) fn resolve(
    db: &Database<'_>,
    version: &Version,
    markdown: String,
) -> Result<(Draft, Links)> {
    let stem = &version.stem;
    let general = stem == "notes";
    let refs = References::read(&markdown);
    let wanted: HashSet<_> = refs
        .times
        .iter()
        .filter_map(|t| t.media.as_deref())
        .collect();
    let mut destinations = HashMap::new();
    let mut matched = None;
    if !general || !wanted.is_empty() {
        let index = media::library(db)?;
        let prefixes = prefixes(version);
        let mut uri = String::new();
        for entry in index.view().entries() {
            let Location::Local(file) = &entry.location else {
                continue;
            };
            if !media::local_uri_into(&file.path, &mut uri) {
                continue;
            }
            if !general {
                if sha(uri.as_bytes()) != *stem {
                    continue;
                }
                if matched.is_some() {
                    // This document is tied to a single URI. A second cut
                    // invalidates its binding and any links from that URI.
                    matched = None;
                    destinations.clear();
                    break;
                }
                matched = Some((entry.key, uri.clone()));
            }
            if !wanted.is_empty() {
                for prefix in &prefixes {
                    let mut hash = prefix.clone();
                    hash.update(uri.as_bytes());
                    let token = hex_encode(hash.finish().as_ref());
                    if wanted.contains(token.as_str()) {
                        // A second cut at this path makes the old URI ambiguous,
                        // even if only one of the two cuts is currently online.
                        destinations
                            .entry(token)
                            .and_modify(|v| *v = None)
                            .or_insert(Some(file.digest));
                    }
                }
            }
        }
    }
    let bound = matched.as_ref().map(|(key, uri)| (*key, uri.as_str()));
    let mut links = Links::default();
    let text = refs.bind_times(|token| {
        if let Some(Some(digest)) = destinations.get(token) {
            links.linked += 1;
            Some(hex_encode(digest))
        } else {
            links.unresolved += 1;
            None
        }
    });
    let draft = Draft::legacy_document(db, stem, text, bound)?;
    Ok((draft, links))
}
