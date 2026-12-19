//! Persistent recent-media list (`recent.tsv`) with optional sanitized display titles.
//!
//! Row format:
//! - `<hex_uri>` (untitled entry)
//! - `<hex_uri>\t<hex_title>` (entry with remembered human-readable title)

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::Path;

use crate::fs_util;
use crate::media_uri::MediaUri;

use super::{
    ExtraColumns, MAX_RECORD_KEY, RowStatus, Store, TsvReadOutcome, canonical_hex_matches,
    decode_any_media_uri, push_hex, read_tsv, tsv::decode_hex_bytes, valid_extra_tail,
};

pub(super) const MAX_RECENT: usize = 20;
pub(super) const MAX_RECENT_TITLE_BYTES: usize = 256;

/// Strips control characters and Unicode bidi overrides, collapses whitespace, and
/// bounds the UTF-8 byte length so each serialized TSV row fits well inside `MAX_LINE`.
pub(super) fn sanitize_recent_title(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(MAX_RECENT_TITLE_BYTES));
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_control() || is_bidi_format(ch) {
            if matches!(ch, '\t' | '\n' | '\r') && !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        let extra = usize::from(pending_space) + ch.len_utf8();
        if out.len() + extra > MAX_RECENT_TITLE_BYTES {
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    (!out.is_empty()).then_some(out)
}

fn is_bidi_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn media_uri_has_forbidden_char(uri: &MediaUri) -> bool {
    let has_forbidden = |text: &str| text.chars().any(|ch| ch.is_control() || is_bidi_format(ch));
    match uri {
        // Local paths are hex-encoded before reaching TSV and may legally contain
        // tabs/newlines on Unix. Their bytes never become a TSV field delimiter.
        MediaUri::Local(_) => false,
        MediaUri::HttpUrl(raw) => has_forbidden(raw),
        MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } => [plugin_id, source_id, entry_id]
            .into_iter()
            .any(|part| has_forbidden(part)),
    }
}

fn decode_hex_utf8(hex_text: &str, max_bytes: usize) -> Option<String> {
    let bytes = decode_hex_bytes(hex_text, max_bytes)?;
    if bytes.is_empty() || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

pub(super) fn read_recent(
    path: &Path,
    out: &mut Vec<MediaUri>,
    titles: &mut BTreeMap<String, String>,
    extras: &mut ExtraColumns,
) -> io::Result<TsvReadOutcome> {
    read_tsv(path, |line| {
        let mut fields = line.splitn(3, '\t');
        let (Some(raw_uri), opt_title, extra) = (fields.next(), fields.next(), fields.next())
        else {
            return RowStatus::Corrupt;
        };
        let raw_uri = raw_uri.trim();
        let Some(uri) = decode_any_media_uri(raw_uri) else {
            return RowStatus::Corrupt;
        };
        let key = uri.to_uri_string();
        if key.is_empty() || key.len() > MAX_RECORD_KEY {
            return RowStatus::Corrupt;
        }
        if media_uri_has_forbidden_char(&uri) {
            return RowStatus::Corrupt;
        }
        if !uri.may_share_identity() {
            return RowStatus::NeedsRewrite;
        }
        // Validate the whole public row before deduplication or truncation can
        // authorize a rewrite. A rejected row must not change the first row.
        if extra.is_some_and(|tail| !valid_extra_tail(tail)) {
            return RowStatus::Corrupt;
        }
        let mut needs_rewrite = !canonical_hex_matches(raw_uri, &key);
        let title = match opt_title.map(str::trim) {
            None => None,
            Some("") if extra.is_some() => None,
            Some(raw_title) => {
                let Some(decoded) = decode_hex_utf8(raw_title, MAX_RECENT_TITLE_BYTES)
                    .and_then(|s| sanitize_recent_title(&s))
                else {
                    return RowStatus::Corrupt;
                };
                needs_rewrite |= !canonical_hex_matches(raw_title, &decoded);
                Some(decoded)
            }
        };
        if out.len() >= MAX_RECENT || out.contains(&uri) {
            return RowStatus::NeedsRewrite;
        }
        if let Some(tail) = extra {
            extras.insert(key.clone(), tail.to_owned());
        }
        if let Some(title) = title {
            titles.insert(key, title);
        }
        out.push(uri);
        if needs_rewrite {
            RowStatus::NeedsRewrite
        } else {
            RowStatus::Ok
        }
    })
}

pub(super) fn write_recent(
    path: &Path,
    recent: &[MediaUri],
    titles: &BTreeMap<String, String>,
    extras: &ExtraColumns,
) -> io::Result<()> {
    let mut text = String::with_capacity(recent.len() * 96);
    for uri in recent {
        let key = uri.to_uri_string();
        push_hex(key.as_bytes(), &mut text);
        let title = titles.get(&key).filter(|t| !t.is_empty());
        let extra = extras.get(&key);
        if title.is_some() || extra.is_some() {
            text.push('\t');
            if let Some(title) = title {
                push_hex(title.as_bytes(), &mut text);
            }
            if let Some(extra) = extra {
                text.push('\t');
                text.push_str(extra);
            }
        }
        text.push('\n');
    }
    fs_util::atomic_write(path, text)
}

pub(super) fn promote_recent(
    recent: &mut Vec<MediaUri>,
    titles: &mut BTreeMap<String, String>,
    uri: &MediaUri,
    title: Option<&str>,
) -> bool {
    let mut changed = false;
    let key = uri.to_uri_string();
    if let Some(clean) = title.and_then(sanitize_recent_title)
        && titles.get(&key).map(String::as_str) != Some(clean.as_str())
    {
        titles.insert(key, clean);
        changed = true;
    }
    if recent.first() != Some(uri) {
        recent.retain(|existing| existing != uri);
        recent.insert(0, uri.clone());
        recent.truncate(MAX_RECENT);
        changed = true;
    }
    if changed {
        prune_recent_titles(recent, titles);
    }
    changed
}

pub(super) fn set_existing_recent_title(
    recent: &[MediaUri],
    titles: &mut BTreeMap<String, String>,
    key: &str,
    title: &str,
) -> bool {
    let Some(clean) = sanitize_recent_title(title) else {
        return false;
    };
    if !recent.iter().any(|u| u.to_uri_string() == key) {
        return false;
    }
    if titles.get(key).map(String::as_str) == Some(clean.as_str()) {
        return false;
    }
    titles.insert(key.to_owned(), clean);
    true
}

pub(super) fn prune_recent_titles(recent: &[MediaUri], titles: &mut BTreeMap<String, String>) {
    if titles.is_empty() {
        return;
    }
    let live: HashSet<String> = recent.iter().map(MediaUri::to_uri_string).collect();
    titles.retain(|k, _| live.contains(k));
}

pub(super) fn backfill_plugin_titles<'a>(
    recent: &[MediaUri],
    titles: &mut BTreeMap<String, String>,
    updates: &mut BTreeMap<String, String>,
    plugin_id: &str,
    source_id: &str,
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> bool {
    if !recent.iter().any(|u| {
        matches!(
            u,
            MediaUri::Plugin {
                plugin_id: pid,
                source_id: sid,
                ..
            } if pid == plugin_id && sid == source_id
        )
    }) {
        return false;
    }
    let mut by_entry: BTreeMap<&str, &str> = BTreeMap::new();
    for (entry_id, name) in entries {
        if !entry_id.is_empty() && !name.trim().is_empty() {
            by_entry.entry(entry_id).or_insert(name);
        }
    }
    if by_entry.is_empty() {
        return false;
    }
    let mut changed = false;
    for uri in recent {
        let MediaUri::Plugin {
            plugin_id: pid,
            source_id: sid,
            entry_id,
        } = uri
        else {
            continue;
        };
        if pid != plugin_id || sid != source_id {
            continue;
        }
        let Some(&name) = by_entry.get(entry_id.as_str()) else {
            continue;
        };
        let key = uri.to_uri_string();
        if set_existing_recent_title(recent, titles, &key, name)
            && let Some(clean) = titles.get(&key).cloned()
        {
            updates.insert(key, clean);
            changed = true;
        }
    }
    changed
}

pub(super) enum RecentSyncOutcome {
    Synced(Vec<MediaUri>, BTreeMap<String, String>),
    WriteBlocked(Vec<MediaUri>, BTreeMap<String, String>),
}

pub(super) fn sync_recent_files(
    dir: &Path,
    clear_all_recent: bool,
    removals: &HashSet<MediaUri>,
    pushes: &[(MediaUri, Option<String>)],
    title_updates: &BTreeMap<String, String>,
) -> io::Result<RecentSyncOutcome> {
    let path = dir.join("recent.tsv");
    let mut recent = Vec::new();
    let mut titles = BTreeMap::new();
    let mut extras = ExtraColumns::new();
    let current_outcome = read_recent(&path, &mut recent, &mut titles, &mut extras)?;
    if current_outcome.corrupt {
        log::warn!(
            "parsing recent list from {} failed; keeping file intact and blocking writes",
            path.display()
        );
        return Ok(RecentSyncOutcome::WriteBlocked(recent, titles));
    }
    let mut changed = current_outcome.needs_rewrite;
    if clear_all_recent && (!recent.is_empty() || !titles.is_empty()) {
        recent.clear();
        titles.clear();
        extras.clear();
        changed = true;
    }
    if !removals.is_empty() {
        let before = recent.len();
        recent.retain(|uri| !removals.contains(uri));
        if recent.len() != before {
            changed = true;
        }
        for uri in removals {
            let key = uri.to_uri_string();
            changed |= titles.remove(&key).is_some();
            changed |= extras.remove(&key).is_some();
        }
    }
    for (uri, title) in pushes.iter().rev() {
        changed |= promote_recent(&mut recent, &mut titles, uri, title.as_deref());
    }
    for (key, title) in title_updates {
        changed |= set_existing_recent_title(&recent, &mut titles, key, title);
    }
    prune_recent_titles(&recent, &mut titles);
    if changed {
        write_recent(&path, &recent, &titles, &extras)?;
    }
    Ok(RecentSyncOutcome::Synced(recent, titles))
}

impl Store {
    pub fn recent(&self) -> &[MediaUri] {
        &self.recent
    }

    pub fn recent_title(&self, uri: &MediaUri) -> Option<&str> {
        self.recent_titles
            .get(&uri.to_uri_string())
            .map(String::as_str)
    }

    pub fn recent_display_name(&self, uri: &MediaUri) -> String {
        self.recent_title(uri)
            .map(str::to_owned)
            .unwrap_or_else(|| uri.display_name())
    }

    pub(super) fn sync_recent(&mut self, dir: &Path) -> io::Result<()> {
        if self.recent_write_blocked && !self.refresh_recent {
            return Ok(());
        }
        let outcome = match sync_recent_files(
            dir,
            false,
            &self.recent_removals,
            &self.recent_pushes,
            &self.recent_title_updates,
        ) {
            Ok(outcome) => outcome,
            Err(e) => {
                if self.refresh_recent {
                    self.recent_write_blocked = true;
                    self.refresh_recent = false;
                }
                return Err(e);
            }
        };
        match outcome {
            RecentSyncOutcome::WriteBlocked(recent, titles) => {
                self.recent_write_blocked = true;
                if self.refresh_recent {
                    self.recent = recent;
                    self.recent_titles = titles;
                    self.refresh_recent = false;
                }
                Ok(())
            }
            RecentSyncOutcome::Synced(recent, titles) => {
                self.recent_write_blocked = false;
                self.recent = recent;
                self.recent_titles = titles;
                self.recent_pushes.clear();
                self.recent_removals.clear();
                self.recent_title_updates.clear();
                self.refresh_recent = false;
                Ok(())
            }
        }
    }

    pub fn push_recent(&mut self, uri: &MediaUri) {
        self.push_recent_with_title(uri, None);
    }

    pub fn push_recent_with_title(&mut self, uri: &MediaUri, title: Option<&str>) {
        if uri.may_share_identity()
            && !media_uri_has_forbidden_char(uri)
            && uri.to_uri_string().len() <= MAX_RECORD_KEY
        {
            self.recent_removals.remove(uri);
            let clean = title.and_then(sanitize_recent_title);
            promote_recent(
                &mut self.recent,
                &mut self.recent_titles,
                uri,
                clean.as_deref(),
            );
            if let Some(pos) = self.recent_pushes.iter().position(|(u, _)| u == uri) {
                let (_, prev_title) = self.recent_pushes.remove(pos);
                self.recent_pushes
                    .insert(0, (uri.clone(), clean.or(prev_title)));
            } else {
                self.recent_pushes.insert(0, (uri.clone(), clean));
                self.recent_pushes.truncate(MAX_RECENT);
            }
            self.save();
        }
    }

    /// Removes a single entry from `recent.tsv` without affecting unrelated recent items.
    pub fn remove_recent(&mut self, uri: &MediaUri) -> bool {
        let key = uri.to_uri_string();
        let before = self.recent.len();
        self.recent.retain(|existing| existing != uri);
        let removed = self.recent.len() != before;
        self.recent_titles.remove(&key);
        self.recent_pushes.retain(|(existing, _)| existing != uri);
        self.recent_title_updates.remove(&key);
        if removed {
            self.recent_removals.insert(uri.clone());
            self.save();
        }
        removed
    }

    pub fn push_recent_path(&mut self, path: &Path) {
        self.push_recent(&MediaUri::from(path));
    }

    /// Backfills display titles for existing recent plugin entries when a catalog page loads
    /// (without reordering recency or overwriting titles from unrelated sources).
    pub fn backfill_plugin_recent_titles<'a>(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> bool {
        let changed = backfill_plugin_titles(
            &self.recent,
            &mut self.recent_titles,
            &mut self.recent_title_updates,
            plugin_id,
            source_id,
            entries,
        );
        if changed {
            self.save();
        }
        changed
    }

    /// Commit an explicit clear under the same lock as normal recent edits.
    /// Never leave a failed clear queued for a later save: it would erase items
    /// opened after the user was told the operation failed.
    pub fn clear_recent(&mut self) -> io::Result<()> {
        if self.recent_write_blocked {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let dir = self.target_dir().ok_or(io::ErrorKind::NotFound)?;
        let _lock = fs_util::lock_file(&dir.join("records.lock"))?;
        match sync_recent_files(&dir, true, &HashSet::new(), &[], &BTreeMap::new())? {
            RecentSyncOutcome::WriteBlocked(..) => {
                self.recent_write_blocked = true;
                Err(io::ErrorKind::InvalidData.into())
            }
            RecentSyncOutcome::Synced(..) => {
                self.observe_recent_clear();
                Ok(())
            }
        }
    }

    /// Mirror a completed clear before processing another open in this window.
    /// There is no second disk clear, so newer records remain intact.
    pub fn observe_recent_clear(&mut self) {
        self.recent.clear();
        self.recent_titles.clear();
        self.recent_pushes.clear();
        self.recent_removals.clear();
        self.recent_title_updates.clear();
        // A sibling could clear a file repaired after this window's read failed.
        // Recheck both files under the lock before accepting new edits on disk.
        self.refresh_recent = self.recent_write_blocked;
    }
}
