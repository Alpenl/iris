//! One stored ZIP32. The receipt commits to the timeline, optional caption
//! and stop reason. The timeline commits to the exact TS payloads. It is
//! integrity metadata, not a publisher signature or an access credential.
use super::{
    super::{MAX_MANIFEST_BYTES, MAX_SEGMENT_BYTES, MAX_VOD_BYTES, playlist, transport},
    Capture, End, MAX_CAPTION_BYTES, Result, Summary, caption_text,
};
use crate::resources::{
    ReadError::{Changed, Denied, InvalidResponse as Invalid, LimitExceeded},
    archive::Archive,
};
use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};
use iris_core::history::valid_digest;
use std::io::{Cursor, Write};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const INDEX: &str = "index.m3u8";
const CAPTION: &str = "captions.vtt";
const RECEIPT_LIMIT: usize = 512;

fn digest(bytes: &[u8]) -> String {
    hex_encode(&content_sha256(bytes))
}

fn name(receipt: &[u8]) -> String {
    format!("Iris-HLS-{}.tsv", digest(receipt))
}

pub fn is_index(archive: &Archive, leaf: &str) -> bool {
    if !archive.permits_offline_playback() {
        return false;
    }
    leaf.strip_prefix("Iris-HLS-")
        .and_then(|s| s.strip_suffix(".tsv"))
        .is_some_and(valid_digest)
}

fn receipt(end: End, timeline: &[u8], caption: &[u8]) -> String {
    let status = match end {
        End::Vod => "vod".to_owned(),
        End::EndList => "endlist".to_owned(),
        End::Limit => "limit".to_owned(),
        End::Stalled => "stalled".to_owned(),
        End::Gap { first, last } => format!("gap\t{first}\t{last}"),
    };
    let mut text = format!("Iris HLS 1\n{status}\n{INDEX}\t{}\n", digest(timeline));
    if !caption.is_empty() {
        text.push_str(&format!("{CAPTION}\t{}\n", digest(caption)));
    }
    text
}

impl Capture {
    pub(super) fn pack(
        &self,
        end: End,
        caption: &[u8],
        check: impl Fn() -> Result<()>,
    ) -> Result<Vec<u8>> {
        let first = &self.grants[0].plan.playlist;
        let mut timeline = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:{}\n#EXT-X-PLAYLIST-TYPE:VOD\n",
            first.target.as_secs(),
            first.sequence
        );
        for part in &self.parts {
            timeline.push_str(&format!(
                "#EXTINF:{}.{:06},\n{}\n",
                part.duration.as_secs(),
                part.duration.subsec_micros(),
                part.name
            ));
        }
        timeline.push_str("#EXT-X-ENDLIST\n");
        let selection = receipt(end, timeline.as_bytes(), caption);
        let capacity = self.media.len() + caption.len() + super::INDEX_BUDGET as usize;
        let mut zip = ZipWriter::new(Cursor::new(Vec::with_capacity(capacity)));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut put = |leaf: &str, bytes: &[u8]| -> Result<()> {
            check()?;
            zip.start_file(leaf, options).map_err(|_| Invalid)?;
            zip.write_all(bytes).map_err(|_| Invalid)
        };
        put(&name(selection.as_bytes()), selection.as_bytes())?;
        put(INDEX, timeline.as_bytes())?;
        for part in &self.parts {
            put(&part.name, &self.media[part.range.clone()])?;
        }
        if !caption.is_empty() {
            put(CAPTION, caption)?;
        }
        let bytes = zip.finish().map_err(|_| Invalid)?.into_inner();
        if bytes.len() > capacity {
            return Err(LimitExceeded);
        }
        Ok(bytes)
    }
}

pub struct Playback {
    pub summary: Summary,
    pub media: Vec<u8>,
    pub subtitle: Option<String>,
}

fn stop(record: &[u8], timeline: &playlist::Playlist) -> Result<End> {
    let status = std::str::from_utf8(record)
        .ok()
        .and_then(|t| t.lines().nth(1))
        .ok_or(Invalid)?;
    let end = match status {
        "vod" => End::Vod,
        "endlist" => End::EndList,
        "limit" => End::Limit,
        "stalled" => End::Stalled,
        other => {
            let (a, b) = other
                .strip_prefix("gap\t")
                .and_then(|v| v.split_once('\t'))
                .ok_or(Invalid)?;
            let first = a.parse().map_err(|_| Invalid)?;
            let last = b.parse().map_err(|_| Invalid)?;
            if first > last
                || timeline.sequence.checked_add(timeline.names.len() as u64) != Some(first)
            {
                return Err(Invalid);
            }
            End::Gap { first, last }
        }
    };
    if end != End::Vod
        && timeline.duration > std::time::Duration::from_secs(super::MAX_RECORDING_SECS)
    {
        return Err(LimitExceeded);
    }
    Ok(end)
}

/// Consume only explicitly opened local data. No network, filesystem paths,
/// arbitrary playlist interpreter, extraction tree or cached permission.
pub fn verify(archive: &Archive) -> Result<Playback> {
    if !archive.permits_offline_playback() {
        return Err(Denied);
    }
    let entries = archive.entries()?;
    let [first, index, rest @ ..] = entries else {
        return Err(Invalid);
    };
    if !is_index(archive, &first.name)
        || index.name != INDEX
        || entries.iter().any(|e| e.size == 0 || !e.is_stored())
    {
        return Err(Invalid);
    }
    let record = archive.read(0, RECEIPT_LIMIT)?;
    if name(&record) != first.name {
        return Err(Changed);
    }
    let manifest = archive.read(1, MAX_MANIFEST_BYTES)?;
    let timeline = playlist::parse(&manifest)?;
    if timeline.live {
        return Err(Invalid);
    }
    let end = stop(&record, &timeline)?;
    let count = timeline.names.len();
    let caption = match rest.get(count..) {
        Some([]) => Vec::new(),
        Some([entry]) if end == End::Vod && entry.name == CAPTION => {
            archive.read(count + 2, MAX_CAPTION_BYTES)?
        }
        _ => return Err(Invalid),
    };
    if receipt(end, &manifest, &caption).as_bytes() != record {
        return Err(Changed);
    }
    let subtitle = if caption.is_empty() {
        None
    } else {
        Some(caption_text(&caption)?.to_owned())
    };
    let mut media = Vec::new();
    let mut transport = transport::Transport::default();
    for (index, leaf) in timeline.names.iter().enumerate() {
        let entry = &rest[index];
        if entry.name != *leaf {
            return Err(Changed);
        }
        if entry.size > MAX_SEGMENT_BYTES as u64
            || media.len() + entry.size as usize > MAX_VOD_BYTES
        {
            return Err(LimitExceeded);
        }
        let segment = archive.read(index + 2, MAX_SEGMENT_BYTES)?;
        if leaf.strip_suffix(".ts") != Some(&digest(&segment)) {
            return Err(Changed);
        }
        transport.segment(&segment, || {
            archive
                .is_active()
                .then_some(())
                .ok_or(crate::resources::ReadError::Revoked)
        })?;
        media.extend_from_slice(&segment);
    }
    archive.check()?;
    let summary = Summary {
        segments: count,
        end,
        duration: timeline.duration,
        bytes: archive.size(),
        subtitles: subtitle.is_some(),
    };
    Ok(Playback {
        summary,
        media,
        subtitle,
    })
}
