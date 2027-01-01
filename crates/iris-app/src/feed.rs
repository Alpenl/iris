//! A finite, offline source for the native multi-view sample. Occurrences
//! belong to the list. A post or attachment may appear in several rows.
pub use iris_core::library::{Location, Mark};
use iris_core::resource::ResourceId;
use std::{collections::BTreeMap, sync::Arc};

const SOURCE: u64 = u64::from_be_bytes(*b"IRISFEED");
const PAGE: usize = 32;
pub const LIMIT: usize = 512;
pub const DRAFT_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    profile: u64,
    session: u64,
    revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub occurrence: u64,
    pub post: ResourceId,
    pub attachments: [ResourceId; 2],
}

impl Row {
    pub fn caption(self) -> String {
        format!(
            "{} · {}",
            self.post.object,
            match self.post.object % 4 {
                1 => "录音棚里的左右声道",
                2 => "对比两段测试脉冲",
                3 => "留意声音之间的停顿",
                _ => "试听不同频率的提示音",
            }
        )
    }
}

/// A durable locator is data, never a file, reader, login or grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Locator {
    pub version: u8,
    pub revision: u64,
    pub occurrence: u64,
    pub post: ResourceId,
    pub attachment: ResourceId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Prepend,
    Reverse,
    Remove(u64),
    SwapAttachments,
    More,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Stale,
    Limit,
    Missing,
    DifferentContent,
}

pub struct Feed {
    version: Version,
    next: u64,
    rows: Vec<Row>,
}

impl Feed {
    pub fn new(profile: u64, session: u64) -> Self {
        let mut feed = Self {
            version: Version {
                profile,
                session,
                revision: 1,
            },
            next: 1,
            rows: Vec::new(),
        };
        feed.rows = (0..PAGE).map(|_| feed.new_row()).collect();
        feed
    }

    fn new_row(&mut self) -> Row {
        let occurrence = self.next;
        self.next += 1;
        // The eighth item deliberately reposts the first of each group.
        let n = if occurrence.is_multiple_of(8) {
            occurrence - 7
        } else {
            occurrence
        };
        let item = |object| ResourceId {
            profile: self.version.profile,
            account: 0,
            source: SOURCE,
            object,
            revision: 1,
            representation: 1,
        };
        let base = (1 << 48) + 2 * n;
        Row {
            occurrence,
            post: item(n),
            attachments: [item(base), item(base + 1)],
        }
    }

    pub fn version(&self) -> Version {
        self.version
    }
    pub fn owns(&self, profile: u64, session: u64) -> bool {
        self.version.profile == profile && self.version.session == session
    }
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }
    pub fn index(&self, occurrence: u64) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| row.occurrence == occurrence)
    }
    pub fn resolve(&self, locator: Locator) -> Result<usize, Error> {
        if locator.version != 1 || !(1..=self.version.revision).contains(&locator.revision) {
            return Err(Error::Stale);
        }
        let index = self.index(locator.occurrence).ok_or(Error::Missing)?;
        let row = self.rows[index];
        if row.post != locator.post || !row.attachments.contains(&locator.attachment) {
            return Err(Error::DifferentContent);
        }
        Ok(index)
    }

    /// Revalidate authorizations separately from a saved locator. A callback
    /// made before a filter, refresh or re-login must never act on a new row.
    pub fn current(&self, version: Version, item: Locator) -> bool {
        self.version == version && item.revision == version.revision && self.resolve(item).is_ok()
    }

    /// Only this sample's prefix and account are eligible for its favorites.
    pub fn object(location: &Location) -> Option<u64> {
        match location {
            Location::Remote {
                source: SOURCE,
                account: 0,
                object,
            } => Some(*object),
            _ => None,
        }
    }

    /// The host captures the top row of each live view before this call.
    /// A missing row moves to a survivor in the old order, without modifying
    /// the user's saved locator. All other rows keep their exact occurrence.
    pub fn edit(&mut self, base: Version, edit: Edit, views: &mut [View]) -> Result<(), Error> {
        if base != self.version || views.iter().any(|view| !view.belongs_to(self)) {
            return Err(Error::Stale);
        }
        let revision = base.revision.checked_add(1).ok_or(Error::Limit)?;
        match edit {
            Edit::Prepend | Edit::More => {
                let count = if edit == Edit::More {
                    PAGE.min(LIMIT - self.rows.len())
                } else {
                    1
                };
                if count == 0
                    || self.rows.len() + count > LIMIT
                    || self.next + count as u64 >= 1 << 46
                {
                    return Err(Error::Limit);
                }
                for _ in 0..count {
                    let row = self.new_row();
                    if edit == Edit::Prepend {
                        self.rows.insert(0, row);
                    } else {
                        self.rows.push(row);
                    }
                }
            }
            Edit::Reverse => self.rows.reverse(),
            Edit::SwapAttachments => {
                for row in &mut self.rows {
                    row.attachments.swap(0, 1);
                }
            }
            Edit::Remove(id) => {
                let index = self.index(id).ok_or(Error::Missing)?;
                if self.rows.len() == 1 {
                    return Err(Error::Limit);
                }
                self.rows.remove(index);
                let next = self.rows[index.min(self.rows.len() - 1)];
                for view in views {
                    if view.drafts.contains_key(&id) {
                        Arc::make_mut(&mut view.drafts).remove(&id);
                    }
                    if view.selected == id {
                        view.select(next);
                        view.displaced = true;
                    }
                    if view.top == id {
                        view.top = next.occurrence;
                        view.inset = 0.;
                        view.displaced = true;
                    }
                    if view.expanded == Some(id) {
                        view.expanded = None;
                    }
                }
            }
        }
        self.version.revision = revision;
        Ok(())
    }
}

/// Short-lived reading state is private to a pane. In particular, returning
/// from an attachment does not change the neighboring view or its bookmark.
#[derive(Clone)]
pub struct View {
    session: u64,
    selected: u64,
    attachment: ResourceId,
    top: u64,
    inset: f32,
    bookmark: Option<Locator>,
    drafts: Arc<BTreeMap<u64, Draft>>,
    pub expanded: Option<u64>,
    pub displaced: bool,
}

#[derive(Clone)]
struct Draft {
    post: ResourceId,
    text: Arc<str>,
}

impl View {
    pub fn new(feed: &Feed) -> Self {
        let row = feed.rows[0];
        Self {
            session: feed.version.session,
            selected: row.occurrence,
            attachment: row.attachments[0],
            top: row.occurrence,
            inset: 0.,
            bookmark: None,
            drafts: Arc::default(),
            expanded: None,
            displaced: false,
        }
    }
    pub fn selected(&self) -> u64 {
        self.selected
    }

    /// The player needs the cursor and viewport, never a copy of private text.
    pub fn return_point(&self) -> Self {
        Self {
            drafts: Arc::default(),
            bookmark: None,
            expanded: None,
            ..self.clone()
        }
    }

    // A persisted locator can resolve after a new sign-in. An old pane's
    // transient cursor, drafts and callbacks must not follow it.
    fn belongs_to(&self, feed: &Feed) -> bool {
        feed.owns(self.attachment.profile, self.session)
            && feed.rows.first().is_some_and(|row| {
                row.post.source == self.attachment.source
                    && row.post.account == self.attachment.account
            })
    }

    /// The pane owns at most one short local draft per live occurrence.
    /// A repost and the other side of a split view have their own drafts.
    pub fn draft(&self, feed: &Feed, row: Row) -> Option<&str> {
        let saved = self.drafts.get(&row.occurrence)?;
        (self.belongs_to(feed)
            && saved.post == row.post
            && feed
                .index(row.occurrence)
                .is_some_and(|index| feed.rows[index].post == saved.post))
        .then_some(&saved.text)
    }

    pub fn keep_draft(&mut self, feed: &Feed, target: Locator, text: &str) -> Result<(), Error> {
        if self.locator(feed) != Some(target) {
            return Err(Error::Stale);
        }
        if text.len() > DRAFT_BYTES || iris_base::text::has_unsafe_line_char(text) {
            return Err(Error::Limit);
        }
        let drafts = Arc::make_mut(&mut self.drafts);
        if text.is_empty() {
            drafts.remove(&target.occurrence);
        } else {
            drafts.insert(
                target.occurrence,
                Draft {
                    post: target.post,
                    text: Arc::from(text),
                },
            );
        }
        Ok(())
    }

    pub fn select(&mut self, row: Row) {
        if row.post.profile != self.attachment.profile
            || row.post.source != self.attachment.source
            || row.post.account != self.attachment.account
        {
            return;
        }
        if self.selected != row.occurrence {
            self.attachment = row.attachments[0];
        }
        self.selected = row.occurrence;
        self.displaced = false;
    }
    pub fn next_attachment(&mut self, feed: &Feed) {
        if self.belongs_to(feed)
            && let Some(row) = feed.index(self.selected).map(|i| feed.rows[i])
        {
            self.attachment = row.attachments[usize::from(row.attachments[0] == self.attachment)];
        }
    }
    /// Capture a row by occurrence. An already selected row retains its
    /// chosen attachment even when the source has changed the display order.
    pub fn row_locator(&self, feed: &Feed, occurrence: u64) -> Option<Locator> {
        if !self.belongs_to(feed) {
            return None;
        }
        let row = feed.rows[feed.index(occurrence)?];
        let attachment = if occurrence == self.selected {
            if !row.attachments.contains(&self.attachment) {
                return None;
            }
            self.attachment
        } else {
            row.attachments[0]
        };
        Some(Locator {
            version: 1,
            revision: feed.version.revision,
            occurrence,
            post: row.post,
            attachment,
        })
    }

    pub fn locator(&self, feed: &Feed) -> Option<Locator> {
        self.row_locator(feed, self.selected)
    }
    /// Expand only one preview per pane. Reopening an unselected expanded
    /// row uses its first attachment. An existing preview can stay in place.
    pub fn expanded_locator(&self, feed: &Feed) -> Option<Locator> {
        self.row_locator(feed, self.expanded?)
    }
    /// A finished image may follow its row through a reorder. Never use
    /// the captured index to remeasure another occurrence of the same post.
    pub fn preview_index(&self, feed: &Feed, saved: Locator) -> Option<usize> {
        if !self.belongs_to(feed)
            || self.expanded != Some(saved.occurrence)
            || (self.selected == saved.occurrence && self.attachment != saved.attachment)
        {
            return None;
        }
        feed.resolve(saved).ok()
    }
    pub fn save(&mut self, feed: &Feed) {
        if let Some(item) = self.locator(feed) {
            self.bookmark = Some(item);
        }
    }
    pub fn restore(&mut self, feed: &Feed) -> Result<usize, Error> {
        let saved = self.bookmark.ok_or(Error::Missing)?;
        self.go_to(feed, saved)
    }

    /// A row interaction must still belong to the rendering session and
    /// revision. Only explicit navigation to a saved position may rebase.
    pub fn select_current(
        &mut self,
        feed: &Feed,
        version: Version,
        item: Locator,
    ) -> Result<usize, Error> {
        if !feed.current(version, item) {
            return Err(Error::Stale);
        }
        self.go_to(feed, item)
    }
    fn go_to(&mut self, feed: &Feed, saved: Locator) -> Result<usize, Error> {
        if !self.belongs_to(feed) {
            return Err(Error::Stale);
        }
        let index = feed.resolve(saved)?;
        self.select(feed.rows[index]);
        self.attachment = saved.attachment;
        Ok(index)
    }
    /// A user can save a new bookmark or expand another row during playback.
    /// Restore only the cursor and viewport, never the entire prior view.
    pub fn back(&mut self, feed: &Feed, saved: Locator, origin: &View) -> Result<usize, Error> {
        if !origin.belongs_to(feed)
            || origin.selected != saved.occurrence
            || origin.attachment != saved.attachment
        {
            return Err(Error::Stale);
        }
        let index = self.go_to(feed, saved)?;
        let (top, inset) = origin.top(feed).unwrap_or((index, 0.));
        self.remember_top(feed, top, inset);
        Ok(index)
    }
    pub fn remember_top(&mut self, feed: &Feed, index: usize, inset: f32) {
        if self.belongs_to(feed)
            && let Some(row) = feed.rows.get(index)
        {
            self.top = row.occurrence;
            self.inset = if inset.is_finite() { inset.max(0.) } else { 0. };
        }
    }
    pub fn top(&self, feed: &Feed) -> Option<(usize, f32)> {
        self.belongs_to(feed)
            .then(|| Some((feed.index(self.top)?, self.inset)))
            .flatten()
    }
}

#[cfg(test)]
#[path = "feed/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/probes/feed/player.rs"]
mod player;
