//! Window-independent shortcut policy. Build a proposed map before publishing
//! it. Persistence and the choice of the active window belong to the caller.
mod catalog;
mod checkpoint;
mod chord;
pub mod extension;
mod gesture;

pub use catalog::{Command, Content, Group, Scheme};
pub use checkpoint::{Keyboard, ScopedKeys};
use chord::FAST_SLOTS;
pub use chord::{Chord, Focus, Host, HostKey};
pub use gesture::{Gesture, GestureAction, GestureChange};
use std::{collections::BTreeMap, sync::Arc};

const MAX_BINDINGS: usize = 4;

/// The existing keymap fields. Unknown and unavailable targets are retained
/// for a lossless handoff, never looked up as executable commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bindings {
    pub scheme: Scheme,
    pub overrides: BTreeMap<String, String>,
    pub extra_bindings: BTreeMap<String, Vec<String>>,
    /// Each scope has a complete map. A missing gesture in it is disabled.
    pub gestures: BTreeMap<(Content, Gesture), GestureAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    TooMany,
    Protected(HostKey),
    Unavailable,
    Stale,
    /// A single flat keymap cannot represent different edits per content.
    Scoped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit<'a> {
    Replace(&'a str),
    Add(&'a str),
    Remove(&'a str),
    Disable,
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocker {
    Host(HostKey),
    Command(Command),
    Ambiguous,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub command: Command,
    pub content: Content,
    /// Preserve the imported spelling for review, including "tab" and "f6".
    pub key: String,
    pub with: Blocker,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Command(Command),
    Host(HostKey),
    /// The editor, modal or focused control owns the event.
    Local,
    /// A collision or a pending extension owns this key. Never fall through.
    Blocked,
    Unbound,
}

pub struct Preview {
    previous: Arc<()>,
    next: Box<Keymap>,
    affected: Vec<Conflict>,
    gestures: Vec<GestureChange>,
}

impl Preview {
    pub fn applies_to(&self, current: &Keymap) -> bool {
        Arc::ptr_eq(&current.revision, &self.previous)
    }

    pub fn conflicts(&self) -> &[Conflict] {
        &self.affected
    }

    pub fn gesture_changes(&self) -> &[GestureChange] {
        &self.gestures
    }

    /// The coordinator can validate and persist the proposal before commit.
    pub fn candidate(&self) -> &Keymap {
        &self.next
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScopeTable {
    fast: [Route; FAST_SLOTS],
    overflow: BTreeMap<Chord, Route>,
}

impl ScopeTable {
    fn new() -> Self {
        Self {
            fast: [Route::Unbound; FAST_SLOTS],
            overflow: BTreeMap::new(),
        }
    }
    fn clear(&mut self) {
        self.fast.fill(Route::Unbound);
        self.overflow.clear();
    }
    #[inline]
    fn get(&self, key: &Chord) -> Route {
        key.fast_slot().map_or_else(
            || self.overflow.get(key).copied().unwrap_or(Route::Unbound),
            |slot| self.fast[slot],
        )
    }
    fn insert(&mut self, key: Chord, route: Route) {
        match key.fast_slot() {
            Some(slot) => self.fast[slot] = route,
            None => {
                self.overflow.insert(key, route);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Keymap {
    host: Host,
    revision: Arc<()>,
    source: Bindings,
    // A content-specific reset suppresses only that inherited customization.
    edits: BTreeMap<(Content, Command), Row>,
    selected: BTreeMap<(Content, Chord), Command>,
    index: Box<[ScopeTable; 5]>,
    conflicts: Vec<Conflict>,
}

// None follows the scheme. An empty explicit primary disables the default.
// Keeping extras separate prevents adding a shortcut from pinning the default.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
struct Row {
    primary: Option<String>,
    extras: Vec<String>,
}

impl Row {
    fn primary(&self, cmd: Command, scheme: Scheme) -> &str {
        self.primary.as_deref().unwrap_or(cmd.default_key(scheme))
    }

    fn validate(&self, cmd: Command, scheme: Scheme) -> Result<(), Error> {
        let primary = self.primary(cmd, scheme);
        if self.extras.len() + usize::from(!primary.is_empty()) > MAX_BINDINGS {
            return Err(Error::TooMany);
        }
        if !primary.is_empty() {
            Chord::parse(primary)?;
        }
        for key in &self.extras {
            Chord::parse(key)?;
        }
        Ok(())
    }
}

struct Claim {
    command: Command,
    raw: String,
    custom: bool,
}

fn host_command(key: HostKey) -> Option<Command> {
    match key {
        HostKey::Palette => Some(Command::OpenPalette),
        HostKey::Info => Some(Command::ToggleInfo),
        HostKey::Quit => Some(Command::Quit),
        _ => None,
    }
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(Host::CURRENT, Scheme::Iris)
    }
}

impl Keymap {
    pub fn new(host: Host, scheme: Scheme) -> Self {
        let mut map = Self {
            host,
            revision: Arc::new(()),
            source: Bindings {
                scheme,
                ..Bindings::default()
            },
            edits: BTreeMap::new(),
            selected: BTreeMap::new(),
            index: Box::new(std::array::from_fn(|_| ScopeTable::new())),
            conflicts: Vec::new(),
        };
        map.rebuild();
        map
    }

    pub fn host(&self) -> Host {
        self.host
    }
    pub fn scheme(&self) -> Scheme {
        self.source.scheme
    }

    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    fn row(&self, cmd: Command, content: Content) -> Row {
        self.edits
            .get(&(content, cmd))
            .cloned()
            .unwrap_or_else(|| self.source.row(cmd))
    }

    fn inherited(&self, command: Command, content: Content) -> Vec<Claim> {
        let row = self.row(command, content);
        let key = row.primary(command, self.scheme());
        (!key.is_empty())
            .then(|| Claim {
                command,
                raw: key.to_owned(),
                custom: row.primary.is_some(),
            })
            .into_iter()
            .chain(row.extras.into_iter().map(|raw| Claim {
                command,
                raw,
                custom: true,
            }))
            .collect()
    }

    pub fn customized(&self, command: Command, content: Content) -> bool {
        let row = self.row(command, content);
        row.primary.is_some() || !row.extras.is_empty()
    }

    /// Includes displaced keys, for the settings editor and import review.
    pub fn recorded(&self, cmd: Command, content: Content) -> Vec<String> {
        if cmd.applies(content) {
            self.inherited(cmd, content)
                .into_iter()
                .map(|e| e.raw)
                .collect()
        } else {
            Vec::new()
        }
    }

    /// Show only keys that actually dispatch this command on this host.
    pub fn keys(&self, cmd: Command, content: Content) -> Vec<String> {
        let protected = match cmd {
            Command::OpenPalette => Some("secondary-shift-p"),
            Command::ToggleInfo => Some("secondary-i"),
            Command::Quit => Some("secondary-q"),
            _ => None,
        };
        let mut keys = Vec::new();
        for key in self
            .recorded(cmd, content)
            .iter()
            .map(String::as_str)
            .chain(protected)
        {
            if let Ok(chord) = Chord::parse(key)
                && self.resolve(content, Focus::Content, &chord) == Route::Command(cmd)
            {
                let hint = chord.display(self.host);
                if !keys.contains(&hint) {
                    keys.push(hint);
                }
            }
        }
        keys
    }

    #[inline]
    pub fn resolve(&self, content: Content, focus: Focus, key: &Chord) -> Route {
        let key = key.on(self.host);
        if key.local(focus) {
            return Route::Local;
        }
        let result = match key.protected(self.host) {
            Some(host) => host_command(host).map_or(Route::Host(host), Route::Command),
            None => self.index[content as usize].get(&key),
        };
        match result {
            Route::Command(cmd) if !key.permits(cmd, focus, self.host) => Route::Local,
            Route::Blocked | Route::Unbound if focus == Focus::Text => Route::Local,
            other => other,
        }
    }

    fn rebuild(&mut self) {
        self.index.iter_mut().for_each(ScopeTable::clear);
        self.conflicts.clear();
        for content in Content::ALL {
            let mut claims: BTreeMap<Chord, Vec<Claim>> = BTreeMap::new();
            for &cmd in Command::ALL.iter().filter(|c| c.applies(content)) {
                for entry in self.inherited(cmd, content) {
                    let key = Chord::parse(&entry.raw)
                        .expect("validated shortcut")
                        .on(self.host);
                    if let Some(host) = key.protected(self.host) {
                        if host_command(host) != Some(cmd) {
                            self.conflicts.push(Conflict {
                                command: cmd,
                                content,
                                key: entry.raw,
                                with: Blocker::Host(host),
                            });
                        }
                        continue;
                    }
                    let same = claims.entry(key).or_default();
                    if !same.iter().any(|prev| prev.command == cmd) {
                        same.push(entry);
                    }
                }
            }
            let scope_index = &mut self.index[content as usize];
            for (key, entries) in claims {
                let winner = choose(
                    &entries,
                    self.selected.get(&(content, key.clone())).copied(),
                );
                for entry in entries {
                    if Some(entry.command) != winner {
                        self.conflicts.push(Conflict {
                            command: entry.command,
                            content,
                            key: entry.raw,
                            with: winner.map_or(Blocker::Ambiguous, Blocker::Command),
                        });
                    }
                }
                let route = winner
                    .filter(|c| !c.awaits_extension())
                    .map_or(Route::Blocked, Route::Command);
                scope_index.insert(key, route);
            }
            // M2 also accepts '+' for default image zoom. Never steal a
            // recorded chord, or revive zoom after an explicit unbind.
            if content == Content::Image
                && self.index[content as usize].get(&Chord::parse("=").unwrap())
                    == Route::Command(Command::ZoomIn)
                && self
                    .inherited(Command::ZoomIn, content)
                    .iter()
                    .any(|claim| !claim.custom)
            {
                let plus = Chord::parse("+").unwrap();
                let slot = &mut self.index[content as usize];
                if slot.get(&plus) == Route::Unbound {
                    slot.insert(plus, Route::Command(Command::ZoomIn));
                }
            }
        }
    }

    fn preview(&self, mut next: Self, include_existing: bool) -> Preview {
        next.revision = Arc::new(());
        next.rebuild();
        let affected = next
            .conflicts
            .iter()
            .filter(|c| include_existing || !self.conflicts.contains(c))
            .cloned()
            .collect();
        Preview {
            previous: self.revision.clone(),
            gestures: self.gesture_changes(&next),
            next: Box::new(next),
            affected,
        }
    }

    /// Replacing an entire legacy profile is distinct from changing schemes.
    pub fn import(&self, bindings: Bindings) -> Result<Preview, Error> {
        bindings.validate()?;
        let mut next = self.clone();
        next.edits.clear();
        next.selected.clear();
        next.source = bindings;
        Ok(self.preview(next, true))
    }

    /// Import one projection without modifying any other context. Scheme
    /// changes and unknown dynamic targets are profile-wide and require
    /// review via the full import path.
    pub fn import_for(&self, content: Content, bindings: Bindings) -> Result<Preview, Error> {
        if self.scheme() != bindings.scheme
            || bindings.gestures.keys().any(|(scope, _)| *scope != content)
        {
            return Err(Error::Scoped);
        }
        let full = self.import(bindings)?;
        let imported = full.candidate();
        let foreign = |data: &Bindings| {
            data.overrides
                .keys()
                .chain(data.extra_bindings.keys())
                .filter(|k| Command::from_id(k).is_none())
                .any(|id| {
                    self.source.overrides.get(id) != imported.source.overrides.get(id)
                        || self.source.extra_bindings.get(id)
                            != imported.source.extra_bindings.get(id)
                })
        };
        if foreign(&self.source) || foreign(&imported.source) {
            return Err(Error::Scoped);
        }
        let mut next = self.clone();
        next.source
            .gestures
            .retain(|(scope, _), _| *scope != content);
        next.source.gestures.extend(&imported.source.gestures);
        next.selected.retain(|(scope, _), _| *scope != content);
        for &command in Command::ALL.iter().filter(|c| c.applies(content)) {
            let key = (content, command);
            let row = imported.source.row(command);
            if row == self.source.row(command) {
                next.edits.remove(&key);
            } else {
                next.edits.insert(key, row);
            }
        }
        let mut proposal = self.preview(next, true);
        if proposal.next.index[content as usize] != imported.index[content as usize] {
            return Err(Error::Scoped);
        }
        proposal.affected.retain(|c| c.content == content);
        Ok(proposal)
    }

    pub fn switch(&self, scheme: Scheme) -> Preview {
        let mut next = self.clone();
        next.source.scheme = scheme;
        // A scheme can add a primary to a previously unbound action.
        // Keep all four authored extras rather than inventing a fifth slot.
        for (id, extras) in &next.source.extra_bindings {
            if extras.len() == MAX_BINDINGS
                && Command::from_id(id).is_some_and(|cmd| !cmd.default_key(scheme).is_empty())
            {
                next.source.overrides.entry(id.clone()).or_default();
            }
        }
        for ((_, cmd), row) in &mut next.edits {
            if row.extras.len() == MAX_BINDINGS && !cmd.default_key(scheme).is_empty() {
                row.primary.get_or_insert_default();
            }
        }
        self.preview(next, true)
    }

    pub fn edit(&self, cmd: Command, content: Content, edit: Edit<'_>) -> Result<Preview, Error> {
        if !cmd.applies(content) || cmd.awaits_extension() {
            return Err(Error::Unavailable);
        }
        let mut next = self.clone();
        let (mut row, mut chosen) = (self.row(cmd, content), None);
        match edit {
            Edit::Reset => row = Row::default(),
            Edit::Disable => {
                row = Row {
                    primary: Some(String::new()),
                    extras: Vec::new(),
                }
            }
            Edit::Replace(raw) | Edit::Add(raw) | Edit::Remove(raw) => {
                let chord = Chord::parse(raw)?.on(self.host);
                let same = |k: &str| Chord::parse(k).is_ok_and(|c| c.on(self.host) == chord);
                let primary = same(row.primary(cmd, self.scheme()));
                let extra = row.extras.iter().any(|k| same(k));
                if matches!(edit, Edit::Remove(_)) {
                    if !primary && !extra {
                        return Err(Error::Invalid);
                    }
                    row.extras.retain(|k| !same(k));
                    if primary {
                        row.primary = Some(if row.extras.is_empty() {
                            String::new()
                        } else {
                            row.extras.remove(0)
                        });
                    }
                } else {
                    if let Some(host) = chord.protected(self.host) {
                        return Err(Error::Protected(host));
                    }
                    if self.index[content as usize].get(&chord) == Route::Blocked
                        && Command::ALL.iter().any(|o| {
                            o.awaits_extension()
                                && self.recorded(*o, content).iter().any(|k| same(k))
                        })
                    {
                        return Err(Error::Unavailable);
                    }
                    if matches!(edit, Edit::Replace(_)) {
                        row.extras.retain(|k| !same(k));
                        row.primary = Some(raw.into());
                    } else if !primary && !extra {
                        row.extras.push(raw.into());
                    }
                    chosen = Some(chord);
                }
            }
        }
        row.validate(cmd, self.scheme())?;
        if matches!(edit, Edit::Reset) && row == self.source.row(cmd) {
            next.edits.remove(&(content, cmd));
        } else {
            next.edits.insert((content, cmd), row);
        }
        let keys = next.recorded(cmd, content);
        next.selected.retain(|(scope, key), command| {
            *scope != content
                || *command != cmd
                || !matches!(edit, Edit::Reset)
                    && keys
                        .iter()
                        .any(|s| Chord::parse(s).is_ok_and(|k| k.on(self.host) == *key))
        });
        if let Some(key) = chosen {
            next.selected.insert((content, key), cmd);
        }
        Ok(self.preview(next, false))
    }

    /// Preserve old IDs, empty overrides and extras. A flat legacy file must
    /// never silently expand a video-only edit to audio or document playback.
    pub fn export(&self) -> Result<Bindings, Error> {
        let mut out = self.source.clone();
        for (&(_, cmd), row) in &self.edits {
            if Content::ALL
                .into_iter()
                .any(|c| cmd.applies(c) && self.row(cmd, c) != *row)
            {
                return Err(Error::Scoped);
            }
            out.set(cmd, row);
        }
        self.check_export(out, None)
    }

    /// An explicit export for one foreground context uses the same fields.
    pub fn export_for(&self, content: Content) -> Result<Bindings, Error> {
        let mut out = self.source.clone();
        out.gestures.retain(|(scope, _), _| *scope == content);
        for (&(scope, cmd), row) in &self.edits {
            if scope == content {
                out.set(cmd, row);
            }
        }
        self.check_export(out, Some(content))
    }

    fn check_export(&self, out: Bindings, scope: Option<Content>) -> Result<Bindings, Error> {
        if !self.edits.is_empty() {
            let roundtrip = self.import(out.clone())?;
            let other = roundtrip.candidate();
            let same = scope.map_or_else(
                || self.index == other.index,
                |w| self.index[w as usize] == other.index[w as usize],
            );
            if !same {
                return Err(Error::Scoped);
            }
        }
        Ok(out)
    }

    /// Confirmation consumes the exact reviewed change.
    pub fn confirm(&mut self, preview: Preview) -> Result<(), Error> {
        preview
            .applies_to(self)
            .then(|| *self = *preview.next)
            .ok_or(Error::Stale)
    }

    pub fn has_edits(&self) -> bool {
        !self.source.overrides.is_empty()
            || !self.source.extra_bindings.is_empty()
            || !self.edits.is_empty()
            || !self.selected.is_empty()
    }

    /// Clears all keyboard overrides, extras, per-content edits, and conflict
    /// selections while preserving the active scheme and pointer gestures.
    pub fn reset_all(&mut self) -> bool {
        if !self.has_edits() {
            return false;
        }
        *self = *self.preview_reset_all().next;
        true
    }

    pub fn preview_reset_all(&self) -> Preview {
        let mut next = self.clone();
        next.source.overrides.clear();
        next.source.extra_bindings.clear();
        next.edits.clear();
        next.selected.clear();
        self.preview(next, false)
    }
}

// A narrower explicit binding shadows a wider one only where both apply.
// Two equally specific imported overrides remain dormant until the user
// selects an owner. A pending extension's shortcut cannot be reassigned.
fn choose(claims: &[Claim], selected: Option<Command>) -> Option<Command> {
    if let Some(entry) = claims.iter().find(|entry| entry.command.awaits_extension()) {
        return Some(entry.command);
    }
    if let Some(winner) = selected
        && claims.iter().any(|entry| entry.command == winner)
    {
        return Some(winner);
    }
    if let [single] = claims {
        return Some(single.command);
    }
    claims.iter().find_map(|entry| {
        (entry.custom
            && claims.iter().all(|other| {
                !other.custom
                    || entry.command == other.command
                    || entry.command.narrower_than(other.command)
            }))
        .then_some(entry.command)
    })
}

impl Bindings {
    fn row(&self, command: Command) -> Row {
        Row {
            primary: self.overrides.get(command.id()).cloned(),
            extras: self
                .extra_bindings
                .get(command.id())
                .cloned()
                .unwrap_or_default(),
        }
    }

    fn set(&mut self, command: Command, row: &Row) {
        let id = command.id();
        if let Some(primary) = &row.primary {
            self.overrides.insert(id.into(), primary.clone());
        } else {
            self.overrides.remove(id);
        }
        if row.extras.is_empty() {
            self.extra_bindings.remove(id);
        } else {
            self.extra_bindings.insert(id.into(), row.extras.clone());
        }
    }

    fn validate(&self) -> Result<(), Error> {
        self.validate_gestures()?;
        for id in self.overrides.keys().chain(self.extra_bindings.keys()) {
            if id.is_empty() || id.trim() != id || iris_base::text::has_unsafe_line_char(id) {
                return Err(Error::Invalid);
            }
        }
        for key in self.overrides.values().filter(|k| !k.is_empty()) {
            Chord::parse(key)?;
        }
        for (id, extra) in &self.extra_bindings {
            let primary = self.overrides.get(id).map_or_else(
                || Command::from_id(id).is_some_and(|cmd| !cmd.default_key(self.scheme).is_empty()),
                |k| !k.is_empty(),
            );
            if extra.len() + usize::from(primary) > MAX_BINDINGS {
                return Err(Error::TooMany);
            }
            for key in extra {
                Chord::parse(key)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
