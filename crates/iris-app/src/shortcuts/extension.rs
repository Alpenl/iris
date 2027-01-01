//! Restoration is a user choice, separate from importing the old keymap,
//! installing a package, or granting access to the current content.
use super::{Bindings, Blocker, Chord, Command, Content, Error, Focus, Keymap, Preview, Route};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

impl Keymap {
    /// Import only this original action. Other customizations, unknown
    /// records and the active scheme belong to the destination profile.
    pub fn import_extension(
        &self,
        command: Command,
        original: &Bindings,
    ) -> Result<Preview, Error> {
        if !command.awaits_extension() {
            return Err(Error::Unavailable);
        }
        let mut next = self.clone();
        let mut row = original.row(command);
        if row.primary.is_none()
            && command.default_key(original.scheme) != command.default_key(self.scheme())
        {
            row.primary = Some(command.default_key(original.scheme).into());
        }
        next.source.set(command, &row);
        next.source.validate()?;
        next.edits.retain(|(_, cmd), _| *cmd != command);
        next.selected.retain(|_, cmd| *cmd != command);
        let mut preview = self.preview(next, true);
        preview
            .affected
            .retain(|entry| entry.command == command || entry.with == Blocker::Command(command));
        Ok(preview)
    }
}

/// Supply the currently authorized installation handle, never its published name.
pub enum Availability<'a, O> {
    Missing,
    Disabled,
    Locked,
    Ready(&'a O),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Missing,
    Declined,
    Disabled,
    Locked,
    Unbound,
    Conflict,
    AwaitingConfirmation,
    Restored,
}

struct Accepted<O> {
    owner: O,
    keys: Vec<String>,
}

pub struct Review<O> {
    owner: O,
    command: Command,
    content: Content,
    keymap: Arc<()>,
    state: Arc<()>,
}

pub struct ExtensionBindings<O> {
    epoch: Arc<()>,
    declined: BTreeSet<Command>,
    accepted: BTreeMap<(Command, Content), Accepted<O>>,
}

impl<O> Default for ExtensionBindings<O> {
    fn default() -> Self {
        Self {
            epoch: Arc::new(()),
            declined: BTreeSet::new(),
            accepted: BTreeMap::new(),
        }
    }
}

impl<O: Clone + Eq> ExtensionBindings<O> {
    pub fn status(
        &self,
        map: &Keymap,
        cmd: Command,
        content: Content,
        current: Availability<'_, O>,
    ) -> Status {
        if !cmd.awaits_extension() || !cmd.applies(content) {
            return Status::Unbound;
        }
        let owner = match current {
            Availability::Missing if self.declined.contains(&cmd) => return Status::Declined,
            Availability::Missing => return Status::Missing,
            Availability::Disabled => return Status::Disabled,
            Availability::Locked => return Status::Locked,
            Availability::Ready(owner) => owner,
        };
        let keys = map.recorded(cmd, content);
        if keys.is_empty() {
            return Status::Unbound;
        }
        if map
            .conflicts()
            .iter()
            .any(|e| e.content == content && (e.command == cmd || e.with == Blocker::Command(cmd)))
        {
            return Status::Conflict;
        }
        if self
            .accepted
            .get(&(cmd, content))
            .is_some_and(|s| &s.owner == owner && s.keys == keys)
        {
            Status::Restored
        } else {
            Status::AwaitingConfirmation
        }
    }

    pub fn decline(&mut self, command: Command) {
        if command.awaits_extension() {
            self.epoch = Arc::new(());
            self.accepted.retain(|(cmd, _), _| *cmd != command);
            self.declined.insert(command);
        }
    }

    /// Only declined prompts are suitable for a profile preference. Never
    /// persist live handles, accepted grants or confirmation tokens.
    pub fn declined(&self) -> impl Iterator<Item = Command> + '_ {
        self.declined.iter().copied()
    }

    pub fn review(
        &self,
        map: &Keymap,
        command: Command,
        content: Content,
        owner: &O,
    ) -> Result<Review<O>, Error> {
        (self.status(map, command, content, Availability::Ready(owner))
            == Status::AwaitingConfirmation)
            .then(|| Review {
                owner: owner.clone(),
                command,
                content,
                keymap: map.revision.clone(),
                state: self.epoch.clone(),
            })
            .ok_or(Error::Unavailable)
    }

    pub fn confirm(&mut self, map: &Keymap, review: Review<O>, owner: &O) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.epoch, &review.state)
            || !Arc::ptr_eq(&map.revision, &review.keymap)
            || owner != &review.owner
        {
            return Err(Error::Stale);
        }
        self.declined.remove(&review.command);
        let keys = map.recorded(review.command, review.content);
        self.accepted.insert(
            (review.command, review.content),
            Accepted {
                owner: review.owner,
                keys,
            },
        );
        self.epoch = Arc::new(());
        Ok(())
    }

    pub fn revoke(&mut self, owner: &O) {
        self.accepted.retain(|_, entry| &entry.owner != owner);
        self.epoch = Arc::new(());
    }

    /// Only consider a reserved key. Normal commands, composition, system
    /// keys and focused controls continue through the existing dispatcher.
    pub fn resolve(
        &self,
        map: &Keymap,
        content: Content,
        focus: Focus,
        key: &Chord,
        owner: &O,
    ) -> Option<Command> {
        if map.resolve(content, focus, key) != Route::Blocked {
            return None;
        }
        let key = key.on(map.host);
        self.accepted.iter().find_map(|(&(cmd, scope), accepted)| {
            (scope == content
                && &accepted.owner == owner
                && key.permits(cmd, focus, map.host)
                && accepted
                    .keys
                    .iter()
                    .any(|raw| Chord::parse(raw).is_ok_and(|c| c.on(map.host) == key))
                && self.status(map, cmd, scope, Availability::Ready(owner)) == Status::Restored)
                .then_some(cmd)
        })
    }
}

#[cfg(test)]
mod tests;
