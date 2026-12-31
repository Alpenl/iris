//! Window-independent shortcut policy. Build a proposed map before publishing
//! it. Persistence and the choice of the active window belong to the caller.
mod catalog;
mod chord;
pub mod extension;
mod gesture;

pub use catalog::{Command, Content, Group, Scheme};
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

#[derive(Clone, Debug)]
pub struct Keymap {
    host: Host,
    revision: Arc<()>,
    source: Bindings,
    // A content-specific reset suppresses only that inherited customization.
    edits: BTreeMap<(Content, Command), Row>,
    selected: BTreeMap<(Content, Chord), Command>,
    index: BTreeMap<(Content, Chord), Route>,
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
}

struct Claim {
    command: Command,
    raw: String,
    custom: bool,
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
            index: BTreeMap::new(),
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

    fn inherited(&self, cmd: Command, content: Content) -> Vec<Claim> {
        let row = self.row(cmd, content);
        let key = row.primary(cmd, self.scheme());
        let primary = (!key.is_empty()).then(|| Claim {
            command: cmd,
            raw: key.to_owned(),
            custom: row.primary.is_some(),
        });
        primary
            .into_iter()
            .chain(row.extras.into_iter().map(|raw| Claim {
                command: cmd,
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
        if !cmd.applies(content) {
            return Vec::new();
        }
        self.inherited(cmd, content)
            .into_iter()
            .map(|entry| entry.raw)
            .collect()
    }

    /// Show only keys that actually dispatch this command on this host.
    pub fn keys(&self, cmd: Command, content: Content) -> Vec<String> {
        let mut keys = Vec::new();
        for key in self
            .recorded(cmd, content)
            .iter()
            .map(String::as_str)
            .chain(match cmd {
                Command::OpenPalette => Some("secondary-shift-p"),
                Command::ToggleInfo => Some("secondary-i"),
                Command::Quit => Some("secondary-q"),
                _ => None,
            })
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

    pub fn resolve(&self, content: Content, focus: Focus, key: &Chord) -> Route {
        let key = key.on(self.host);
        if key.local(focus) {
            return Route::Local;
        }
        let result = match key.protected(self.host) {
            Some(HostKey::Palette) => Route::Command(Command::OpenPalette),
            Some(HostKey::Info) => Route::Command(Command::ToggleInfo),
            Some(HostKey::Quit) => Route::Command(Command::Quit),
            Some(other) => Route::Host(other),
            None => self
                .index
                .get(&(content, key.clone()))
                .copied()
                .unwrap_or(Route::Unbound),
        };
        match result {
            Route::Command(cmd) if !key.permits(cmd, focus, self.host) => Route::Local,
            Route::Blocked | Route::Unbound if focus == Focus::Text => Route::Local,
            other => other,
        }
    }

    fn rebuild(&mut self) {
        self.index.clear();
        self.conflicts.clear();
        for content in Content::ALL {
            let mut claims: BTreeMap<Chord, Vec<Claim>> = BTreeMap::new();
            for &cmd in Command::ALL {
                if !cmd.applies(content) {
                    continue;
                }
                for entry in self.inherited(cmd, content) {
                    let key = Chord::parse(&entry.raw)
                        .expect("validated shortcut")
                        .on(self.host);
                    if let Some(host) = key.protected(self.host) {
                        if !matches!(
                            (host, cmd),
                            (HostKey::Quit, Command::Quit)
                                | (HostKey::Palette, Command::OpenPalette)
                                | (HostKey::Info, Command::ToggleInfo)
                        ) {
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
            for (key, entries) in claims {
                let selected = self.selected.get(&(content, key.clone())).copied();
                let winner = choose(&entries, selected);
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
                    .filter(|command| !command.awaits_extension())
                    .map_or(Route::Blocked, Route::Command);
                self.index.insert((content, key), route);
            }
            // M2 also accepts '+' for default image zoom. Never steal a
            // recorded chord, or revive zoom after an explicit unbind.
            if content == Content::Image
                && self.index.get(&(content, Chord::parse("=").unwrap()))
                    == Some(&Route::Command(Command::ZoomIn))
                && self
                    .inherited(Command::ZoomIn, content)
                    .iter()
                    .any(|claim| !claim.custom)
            {
                self.index
                    .entry((content, Chord::parse("+").unwrap()))
                    .or_insert(Route::Command(Command::ZoomIn));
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
        if !proposal
            .next
            .index
            .iter()
            .filter(|((scope, _), _)| *scope == content)
            .eq(imported
                .index
                .iter()
                .filter(|((scope, _), _)| *scope == content))
        {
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
        let mut row = self.row(cmd, content);
        let mut chosen = None;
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
                let same = |key: &str| Chord::parse(key).is_ok_and(|k| k.on(self.host) == chord);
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
                    if self.index.get(&(content, chord.clone())) == Some(&Route::Blocked)
                        && Command::ALL.iter().any(|other| {
                            other.awaits_extension()
                                && self.recorded(*other, content).iter().any(|k| same(k))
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
        if row.extras.len() + usize::from(!row.primary(cmd, self.scheme()).is_empty())
            > MAX_BINDINGS
        {
            return Err(Error::TooMany);
        }
        next.edits.insert((content, cmd), row);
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
        for (&(_, command), row) in &self.edits {
            if Content::ALL
                .into_iter()
                .any(|other| command.applies(other) && self.row(command, other) != *row)
            {
                return Err(Error::Scoped);
            }
            out.set(command, row);
        }
        self.check_export(out, None)
    }

    /// An explicit export for one foreground context uses the same fields.
    /// Its caller must label the chosen context and retain that scope on import.
    pub fn export_for(&self, content: Content) -> Result<Bindings, Error> {
        let mut out = self.source.clone();
        out.gestures.retain(|(scope, _), _| *scope == content);
        for (&(scope, command), row) in &self.edits {
            if scope == content {
                out.set(command, row);
            }
        }
        self.check_export(out, Some(content))
    }

    fn check_export(&self, out: Bindings, scope: Option<Content>) -> Result<Bindings, Error> {
        if !self.edits.is_empty() {
            let roundtrip = self.import(out.clone())?;
            let other = roundtrip.candidate();
            let active =
                |(content, _): &(Content, Chord)| scope.is_none_or(|wanted| wanted == *content);
            if !self
                .index
                .iter()
                .filter(|(k, _)| active(k))
                .eq(other.index.iter().filter(|(k, _)| active(k)))
            {
                return Err(Error::Scoped);
            }
        }
        Ok(out)
    }

    /// Confirmation consumes the exact reviewed change. An ABA sequence or
    /// a proposal from a different window cannot replace current preferences.
    pub fn confirm(&mut self, preview: Preview) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.revision, &preview.previous) {
            return Err(Error::Stale);
        }
        *self = *preview.next;
        Ok(())
    }

    /// Clears all keyboard overrides, extras, per-content edits, and conflict
    /// selections while preserving the active scheme and pointer gestures.
    /// Returns `true` when any customization was removed.
    pub fn reset_all(&mut self) -> bool {
        let changed = !self.source.overrides.is_empty()
            || !self.source.extra_bindings.is_empty()
            || !self.edits.is_empty()
            || !self.selected.is_empty();
        if !changed {
            return false;
        }
        self.revision = Arc::new(());
        self.source.overrides.clear();
        self.source.extra_bindings.clear();
        self.edits.clear();
        self.selected.clear();
        self.rebuild();
        true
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
            if id.is_empty() || id.trim() != id || id.chars().any(chord::unsafe_char) {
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
