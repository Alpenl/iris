//! Persistent recent-media list (`recent.tsv`) with optional sanitized display titles.
//!
//! Row format:
//! - `<hex_uri>` (untitled entry)
//! - `<hex_uri>\t<hex_title>` (entry with remembered human-readable title)

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::fs_util;
use crate::media_uri::MediaUri;
use crate::playlist::sanitize_single_line_title;

use super::{
    ExtraColumns, MAX_RECORD_KEY, RecentStore, RowStatus, Store, TsvReadOutcome, decode_media_key,
    push_hex, read_tsv,
    tsv::{decode_hex_bytes, read_tsv_reader},
    valid_extra_tail,
};

pub(super) const MAX_RECENT: usize = 20;
pub(super) const MAX_RECENT_TITLE_BYTES: usize = 256;

#[inline]
pub(super) fn sanitize_recent_title(raw: &str) -> Option<String> {
    sanitize_single_line_title(raw, MAX_RECENT_TITLE_BYTES)
}

fn decode_title(raw: &str) -> Option<(String, bool)> {
    let (bytes, rewrite) = decode_hex_bytes(raw, MAX_RECENT_TITLE_BYTES)?;
    let title = String::from_utf8(bytes).ok()?;
    if crate::playlist::is_clean_title(&title, MAX_RECENT_TITLE_BYTES) {
        Some((title, rewrite))
    } else {
        Some((sanitize_recent_title(&title)?, true))
    }
}

fn parse_recent_line(
    line: &str,
    out: &mut Vec<MediaUri>,
    titles: &mut HashMap<MediaUri, String>,
    extras: &mut ExtraColumns,
) -> RowStatus {
    let mut fields = line.splitn(3, '\t');
    let (Some(raw_uri), opt_title, extra) = (fields.next(), fields.next(), fields.next()) else {
        return RowStatus::Corrupt;
    };
    let raw_uri = raw_uri.trim();
    let Some((uri, key, mut needs_rewrite)) = decode_media_key(raw_uri) else {
        return RowStatus::Corrupt;
    };
    // Validate ALL remaining columns (`opt_title` and `extra`) BEFORE returning `NeedsRewrite`
    // on `!uri.may_share_identity()` or deduplication/truncation so corrupt rows always fail closed.
    if extra.is_some_and(|tail| !valid_extra_tail(tail)) {
        return RowStatus::Corrupt;
    }
    let title = match opt_title.map(str::trim) {
        None => None,
        Some("") if extra.is_some() => None,
        Some(raw_title) => {
            let Some((decoded, rewrite)) = decode_title(raw_title) else {
                return RowStatus::Corrupt;
            };
            needs_rewrite |= rewrite;
            Some(decoded)
        }
    };
    if !uri.may_share_identity() || out.len() >= MAX_RECENT || out.contains(&uri) {
        return RowStatus::NeedsRewrite;
    }
    if let Some(tail) = extra {
        extras.insert(key, tail.to_owned());
    }
    if let Some(title) = title {
        titles.insert(uri.clone(), title);
    }
    out.push(uri);
    if needs_rewrite {
        RowStatus::NeedsRewrite
    } else {
        RowStatus::Ok
    }
}

pub(super) fn read_recent(
    path: &Path,
    out: &mut Vec<MediaUri>,
    titles: &mut HashMap<MediaUri, String>,
    extras: &mut ExtraColumns,
) -> io::Result<TsvReadOutcome> {
    read_tsv(path, |line| parse_recent_line(line, out, titles, extras))
}

pub(super) fn validate_recent_bytes(bytes: &[u8]) -> Result<(), String> {
    let mut out = Vec::new();
    let mut titles = HashMap::new();
    let mut extras = ExtraColumns::new();
    let outcome = read_tsv_reader(io::Cursor::new(bytes), |line| {
        parse_recent_line(line, &mut out, &mut titles, &mut extras)
    })
    .map_err(|e| e.to_string())?;
    if outcome.corrupt {
        return Err("corrupt recent.tsv row".into());
    }
    Ok(())
}

/// Apply unique opens newest first. Move every existing row before making
/// room for additions, so even a promoted tail keeps its spelling and columns.
fn promote_recent<'a>(
    recent: &mut Vec<MediaUri>,
    opens: impl IntoIterator<Item = &'a MediaUri> + Clone,
) -> bool {
    let mut kept = 0;
    let mut added = 0;
    let mut moved = false;
    for uri in opens.clone() {
        if let Some(offset) = recent[kept..].iter().position(|item| item == uri) {
            recent[kept..=kept + offset].rotate_right(1);
            kept += 1;
            moved |= offset != 0;
        } else {
            added += 1;
        }
    }
    if added == 0 {
        return moved;
    }
    // Both callers supply at most MAX_RECENT distinct identities. The kept
    // prefix already has the requested order, with only new entries missing.
    recent.truncate(MAX_RECENT - added);
    for (index, uri) in opens.into_iter().enumerate() {
        if recent.get(index) != Some(uri) {
            recent.insert(index, uri.clone());
        }
    }
    true
}

// Only sanitized titles reach the in-memory maps and pending edit list.
fn set_title(titles: &mut HashMap<MediaUri, String>, uri: &MediaUri, title: &str) -> bool {
    if titles.get(uri).is_some_and(|old| old == title) {
        return false;
    }
    titles.insert(uri.clone(), title.to_owned());
    true
}

fn prune_recent_titles<T>(recent: &[MediaUri], titles: &mut HashMap<MediaUri, T>) {
    if titles.is_empty() {
        return;
    }
    let live: HashSet<_> = recent.iter().collect();
    titles.retain(|k, _| live.contains(k));
}

// A reopened row can leave the bounded push list before the next locked save.
#[derive(Debug)]
pub(super) enum RecentRemoval {
    Removed,
    Reopened,
}

/// A sibling may supply a title before we acquire the records lock.
#[derive(Debug)]
pub(super) enum TitleUpdate {
    Set(String),
    FillMissing(String),
}

/// One locked disk read, kept separate from local edits until the write succeeds.
/// Pruning must validate both files before deleting anything in either of them.
#[derive(Default)]
pub(super) struct RecentFile {
    original: Option<fs_util::FileStamp>,
    items: Vec<MediaUri>,
    titles: HashMap<MediaUri, String>,
    extras: ExtraColumns,
    changed: bool,
}

impl RecentFile {
    fn write(&mut self, path: &Path) -> io::Result<()> {
        let mut text = String::with_capacity(self.items.len() * 96);
        for uri in &self.items {
            let extra = uri.with_uri_str(|key| {
                push_hex(key.as_bytes(), &mut text);
                self.extras.get(key)
            });
            let title = self.titles.get(uri).filter(|t| !t.is_empty());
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
        crate::profile_restore::guard_store_write(path)?;
        let published = fs_util::atomic_write_at(path, text, self.original.as_ref())?;
        // The write succeeded even if the OS cannot provide a new identity.
        // Without a version, a later reopen must preserve the locked row.
        self.original = fs_util::FileStamp::published(path, published).ok();
        Ok(())
    }
}

impl RecentStore {
    // A profile import can replace the entire store. Distinct title tables
    // must not accidentally share a per-instance revision after that swap.
    fn titles_changed(&mut self) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.titles_revision = NEXT.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn replace_titles(&mut self, titles: HashMap<MediaUri, String>) {
        if self.titles != titles {
            self.titles = titles;
            self.titles_changed();
        }
    }

    pub(super) fn forget(&mut self, uri: &MediaUri) -> bool {
        let before = self.items.len();
        self.items.retain(|existing| existing != uri);
        if self.titles.remove(uri).is_some() {
            self.titles_changed();
        }
        self.pushes.retain(|existing| existing != uri);
        self.title_updates.remove(uri);
        self.items.len() != before
    }

    pub(super) fn read_locked(&mut self, dir: &Path) -> io::Result<RecentFile> {
        let path = dir.join("recent.tsv");
        let mut file = RecentFile::default();
        match read_recent(&path, &mut file.items, &mut file.titles, &mut file.extras) {
            Ok(outcome) if !outcome.corrupt => {
                file.original = outcome.original;
                file.changed = outcome.needs_rewrite;
                Ok(file)
            }
            Ok(_) => {
                log::warn!(
                    "parsing recent list from {} failed; keeping file intact and blocking writes",
                    path.display()
                );
                self.write_guard.mark_load_error();
                // Only salvage a partial list at first load. A failed refresh
                // cannot replace the last accepted list or erase pending opens.
                if self.refresh && self.items.is_empty() && !self.has_pending_edits() {
                    self.items = file.items;
                    self.replace_titles(file.titles);
                }
                self.refresh = false;
                Err(io::ErrorKind::InvalidData.into())
            }
            Err(e) => {
                if self.refresh {
                    self.write_guard.mark_load_error();
                    self.refresh = false;
                }
                Err(e)
            }
        }
    }

    pub(super) fn commit(
        &mut self,
        dir: &Path,
        mut file: RecentFile,
        prune: &HashSet<&MediaUri>,
    ) -> io::Result<()> {
        let before = file.items.len();
        file.items.retain(|uri| {
            if prune.contains(uri) {
                return false;
            }
            match self.removals.get(uri) {
                None => true,
                Some(RecentRemoval::Removed) => false,
                Some(RecentRemoval::Reopened) => {
                    // Recreate only the row we removed. A newer disk version
                    // may contain a sibling's replacement and its unknown columns.
                    if self.accepted.is_none() || self.accepted != file.original {
                        return true;
                    }
                    file.titles.remove(uri);
                    uri.with_uri_str(|key| file.extras.remove(key));
                    false
                }
            }
        });
        file.changed |= file.items.len() != before;
        file.changed |= promote_recent(
            &mut file.items,
            self.pushes.iter().filter(|uri| !prune.contains(uri)),
        );
        for (uri, update) in &self.title_updates {
            if file.items.contains(uri) {
                let title = match update {
                    TitleUpdate::FillMissing(_) if file.titles.contains_key(uri) => continue,
                    TitleUpdate::Set(title) | TitleUpdate::FillMissing(title) => title,
                };
                file.changed |= set_title(&mut file.titles, uri, title);
            }
        }
        if file.changed {
            prune_recent_titles(&file.items, &mut file.titles);
        }
        let write = if file.changed {
            file.write(&dir.join("recent.tsv"))
        } else {
            Ok(())
        };
        // A valid read is useful even when a canonical rewrite fails.
        // Never publish a failed prune or queue its removals for a retry.
        if write.is_ok() || (self.refresh && prune.is_empty()) {
            self.write_guard.clear();
            self.items = file.items;
            self.replace_titles(file.titles);
        }
        write?;
        self.accepted = file.original;
        self.pushes.clear();
        self.removals.clear();
        self.title_updates.clear();
        self.refresh = false;
        Ok(())
    }
}

impl Store {
    pub fn recent(&self) -> &[MediaUri] {
        &self.recent.items
    }

    pub fn recent_title(&self, uri: &MediaUri) -> Option<&str> {
        self.recent.titles.get(uri).map(String::as_str)
    }

    /// Process-local identity for the current display titles, independent of recency order.
    pub fn recent_titles_revision(&self) -> u64 {
        self.recent.titles_revision
    }

    pub fn recent_display_name(&self, uri: &MediaUri) -> String {
        self.recent_title(uri)
            .map(str::to_owned)
            .unwrap_or_else(|| uri.display_name())
    }

    pub fn push_recent(&mut self, uri: &MediaUri) {
        self.push_recent_with_title(uri, None);
    }

    pub fn push_recent_with_title(&mut self, uri: &MediaUri, title: Option<&str>) {
        if uri.may_share_identity()
            && !uri.has_forbidden_non_local_char()
            && uri.with_uri_str(|key| key.len() <= MAX_RECORD_KEY)
        {
            if let Some(removal) = self.recent.removals.get_mut(uri) {
                *removal = RecentRemoval::Reopened;
            }
            promote_recent(&mut self.recent.items, [uri]);
            promote_recent(&mut self.recent.pushes, [uri]);
            // Opens and catalog backfills share one pending title per key.
            // An untitled reopen preserves the most recent nonempty title.
            let count = self.recent.titles.len();
            let mut changed = false;
            if let Some(clean) = title.and_then(sanitize_recent_title) {
                changed = set_title(&mut self.recent.titles, uri, &clean);
                self.recent
                    .title_updates
                    .insert(uri.clone(), TitleUpdate::Set(clean));
            }
            prune_recent_titles(&self.recent.items, &mut self.recent.titles);
            if changed || self.recent.titles.len() != count {
                self.recent.titles_changed();
            }
            prune_recent_titles(&self.recent.items, &mut self.recent.title_updates);
            self.save();
        }
    }

    /// Removes a single entry from `recent.tsv` without affecting unrelated recent items.
    pub fn remove_recent(&mut self, uri: &MediaUri) -> bool {
        let removed = self.recent.forget(uri);
        if removed {
            self.recent
                .removals
                .insert(uri.clone(), RecentRemoval::Removed);
            self.save();
        }
        removed
    }

    pub fn push_recent_path(&mut self, path: &Path) {
        self.push_recent(&MediaUri::from(path));
    }

    /// Each page row supplies (row ID, playback ID, name). Prefer a direct row
    /// in either order. An alias may only supply a missing title.
    pub fn backfill_plugin_recent_titles<'a>(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        entries: impl IntoIterator<Item = (&'a str, &'a str, &'a str), IntoIter: Clone>,
    ) -> bool {
        let entries = entries.into_iter();
        let mut changed = false;
        let mut pending = false;
        for uri in &self.recent.items {
            let MediaUri::Plugin {
                plugin_id: pid,
                source_id: sid,
                entry_id,
            } = uri
            else {
                continue;
            };
            if pid != plugin_id || sid != source_id || entry_id.is_empty() {
                continue;
            }
            let Some((row, id, name)) = entries
                .clone()
                .filter(|(_, id, name)| *id == entry_id.as_str() && !name.trim().is_empty())
                .min_by_key(|(row, id, _)| row != id)
            else {
                continue;
            };
            // A direct row supersedes a pending alias even when their text matches.
            let direct = row == id;
            let promote = direct
                && matches!(
                    self.recent.title_updates.get(uri),
                    Some(TitleUpdate::FillMissing(_))
                );
            if !promote
                && self
                    .recent
                    .titles
                    .get(uri)
                    .is_some_and(|old| !direct || old == name)
            {
                continue;
            }
            let Some(clean) = sanitize_recent_title(name) else {
                continue;
            };
            if set_title(&mut self.recent.titles, uri, &clean) {
                changed = true;
            } else if !promote {
                continue;
            }
            let update = if direct {
                TitleUpdate::Set(clean)
            } else {
                TitleUpdate::FillMissing(clean)
            };
            self.recent.title_updates.insert(uri.clone(), update);
            pending = true;
        }
        if changed {
            self.recent.titles_changed();
        }
        if pending {
            self.save();
        }
        changed
    }

    /// Commit an explicit clear under the same lock as normal recent edits.
    /// Never leave a failed clear queued for a later save: it would erase items
    /// opened after the user was told the operation failed.
    pub fn clear_recent(&mut self) -> io::Result<()> {
        if self.recent.write_guard.is_blocked() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let dir = self.target_dir().ok_or(io::ErrorKind::NotFound)?;
        let _lock = fs_util::lock_file(&dir.join("records.lock"))?;
        let mut file = self.recent.read_locked(&dir)?;
        if file.changed || !file.items.is_empty() {
            file.items.clear();
            file.write(&dir.join("recent.tsv"))?;
        }
        self.observe_recent_clear();
        Ok(())
    }

    /// Mirror a completed clear before processing another open in this window.
    /// There is no second disk clear, so newer records remain intact.
    pub fn observe_recent_clear(&mut self) {
        self.recent.accepted = None;
        self.recent.items.clear();
        self.recent.replace_titles(HashMap::new());
        self.recent.pushes.clear();
        self.recent.removals.clear();
        self.recent.title_updates.clear();
        // A sibling could clear a file repaired after this window's read failed.
        // Recheck both files under the lock before accepting new edits on disk.
        self.recent.refresh = self.recent.write_guard.is_blocked();
    }
}
