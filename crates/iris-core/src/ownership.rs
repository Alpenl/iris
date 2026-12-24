//! Per-session playback state ownership, manual takeover, and automation conflict
//! arbitration (Issue #269: 01§06, 02§4.1-4.2, 06§10).
//!
//! Guarantees:
//! - Any user action on a controlled key immediately takes manual ownership for the
//!   current media item, even if the chosen value matches the previous automation value.
//! - Competing automation owners never silently overwrite each other (no last-writer-wins);
//!   conflicts are surfaced explicitly until the user picks a preferred owner.
//! - Releasing a plugin returns only the keys *still* owned by that plugin so callers
//!   never revert subsequent user edits.
//! - Media changes clear per-media takeover and active automation while retaining the
//!   user's explicit conflict preferences so future media are order-independent.

use std::collections::BTreeMap;

/// Playback/session state keys that may be controlled by user actions, presets,
/// or automation rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ControlledStateKey {
    PlaybackSpeed,
    AspectRatio,
    SubtitleSelection,
    Deinterlace,
    AudioEq,
}

impl ControlledStateKey {
    /// All controlled state keys in deterministic order.
    pub const ALL: [Self; 5] = [
        Self::PlaybackSpeed,
        Self::AspectRatio,
        Self::SubtitleSelection,
        Self::Deinterlace,
        Self::AudioEq,
    ];
}

/// A plain command belongs to the plugin. Only an explicitly identified rule
/// has a rule ID. A live package is bound to its installation and content.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AutomationOwner {
    pub plugin_id: String,
    pub rule_id: Option<String>,
    pub installation: Option<Box<(String, [u8; 32])>>,
}

impl AutomationOwner {
    pub fn new(plugin_id: impl Into<String>, rule_id: impl Into<String>) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            rule_id: Some(rule_id.into()),
            installation: None,
        }
    }

    pub fn plugin(plugin_id: impl Into<String>) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            rule_id: None,
            installation: None,
        }
    }

    pub fn for_installation(mut self, id: &str, digest: [u8; 32]) -> Self {
        self.installation = Some(Box::new((id.to_owned(), digest)));
        self
    }
}

/// Attribution for a state change targeting a [`ControlledStateKey`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateChangeSource {
    User,
    Preset(String),
    Automation { plugin_id: String, rule_id: String },
}

/// Arbitration outcome for an automation request on a [`ControlledStateKey`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomationOutcome {
    /// Request was granted and this owner now holds the key.
    Applied,
    /// A temporary hold is active. No player or ownership change has committed yet.
    Deferred,
    /// The player rejected the command. Ownership is unchanged.
    Failed,
    /// User manually took over this key for the current media; automation is ignored.
    IgnoredManualTakeover,
    /// Another owner holds this key and matches the user's explicit preference;
    /// keep the preferred owner active without re-prompting.
    IgnoredByPreference { preferred_owner: AutomationOwner },
    /// Two distinct automation owners contend for this key without an applicable
    /// user preference; current state was left untouched.
    ConflictPending {
        active_owner: AutomationOwner,
        challenger: AutomationOwner,
    },
}

impl AutomationOutcome {
    pub const fn is_applied(&self) -> bool {
        matches!(self, Self::Applied)
    }
}

/// Mutually-exclusive current ownership mode for a [`ControlledStateKey`].
///
/// Encoding the 3 modes as a closed enum makes illegal flag combinations
/// (such as simultaneous active automation and manual takeover) unrepresentable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum KeyOwnershipMode {
    #[default]
    Unowned,
    Automated(AutomationOwner),
    ManualTakeover,
}

/// Per-key ownership and arbitration metadata tracked by [`SessionOwnership`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyOwnershipState {
    mode: KeyOwnershipMode,
    user_preferred_owner: Option<AutomationOwner>,
}

impl KeyOwnershipState {
    pub const fn mode(&self) -> &KeyOwnershipMode {
        &self.mode
    }

    pub fn active_automation(&self) -> Option<&AutomationOwner> {
        match &self.mode {
            KeyOwnershipMode::Automated(owner) => Some(owner),
            KeyOwnershipMode::Unowned | KeyOwnershipMode::ManualTakeover => None,
        }
    }

    pub const fn is_manual_takeover(&self) -> bool {
        matches!(self.mode, KeyOwnershipMode::ManualTakeover)
    }

    pub const fn is_owned_by_automation(&self) -> bool {
        matches!(self.mode, KeyOwnershipMode::Automated(_))
    }

    pub fn user_preferred_owner(&self) -> Option<&AutomationOwner> {
        self.user_preferred_owner.as_ref()
    }
}

/// Per-window playback state ownership table enforcing manual takeover,
/// deterministic conflict arbitration, and safe plugin teardown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionOwnership {
    keys: BTreeMap<ControlledStateKey, KeyOwnershipState>,
}

impl SessionOwnership {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a snapshot of ownership state for `key`.
    pub fn state_of(&self, key: ControlledStateKey) -> KeyOwnershipState {
        self.keys.get(&key).cloned().unwrap_or_default()
    }

    /// Commit only the key whose player operation completed. Other keys may
    /// have changed while a speed request waited for a held shortcut to end.
    pub fn commit_key_from(&mut self, key: ControlledStateKey, staged: &Self) {
        self.keys.insert(key, staged.state_of(key));
    }

    /// Returns the currently active automation owner for `key`, if any.
    pub fn active_owner(&self, key: ControlledStateKey) -> Option<&AutomationOwner> {
        self.keys
            .get(&key)
            .and_then(KeyOwnershipState::active_automation)
    }

    /// Returns the user's explicit preferred automation owner for `key`, if any.
    pub fn preferred_owner(&self, key: ControlledStateKey) -> Option<&AutomationOwner> {
        self.keys
            .get(&key)
            .and_then(KeyOwnershipState::user_preferred_owner)
    }

    /// Returns whether the user has manually taken over `key` for the current media.
    pub fn is_manual_takeover(&self, key: ControlledStateKey) -> bool {
        self.keys
            .get(&key)
            .is_some_and(KeyOwnershipState::is_manual_takeover)
    }

    /// Returns `true` when `key`'s current value was applied by an active automation
    /// rule and has not been superseded by a manual/preset change.
    pub fn is_owned_by_automation(&self, key: ControlledStateKey) -> bool {
        self.keys
            .get(&key)
            .is_some_and(KeyOwnershipState::is_owned_by_automation)
    }

    /// Returns whether playback speed is currently owned by an automation rule.
    ///
    /// Used by `persist_shutdown_baseline` so temporary automation speed overrides
    /// never pollute the user's persisted baseline speed in `settings.conf`.
    pub fn is_speed_owned_by_automation(&self) -> bool {
        self.is_owned_by_automation(ControlledStateKey::PlaybackSpeed)
    }

    fn take_manual_ownership(&mut self, key: ControlledStateKey) {
        self.keys.entry(key).or_default().mode = KeyOwnershipMode::ManualTakeover;
    }

    /// Records an explicit user change to `key`.
    ///
    /// Always switches to [`KeyOwnershipMode::ManualTakeover`] — even when the user
    /// picked the exact same value that automation had previously applied.
    pub fn record_user_change(&mut self, key: ControlledStateKey) {
        self.take_manual_ownership(key);
    }

    /// Records a workspace preset change to `key`.
    ///
    /// Releases any active automation ownership on `key` and prevents automation
    /// from immediately overriding the explicitly activated preset on the current media.
    pub fn record_preset_change(&mut self, key: ControlledStateKey) {
        self.take_manual_ownership(key);
    }

    /// Requests automation ownership of `key` on behalf of `owner`.
    pub fn request_automation(
        &mut self,
        key: ControlledStateKey,
        owner: AutomationOwner,
    ) -> AutomationOutcome {
        let entry = self.keys.entry(key).or_default();
        match &entry.mode {
            KeyOwnershipMode::ManualTakeover => AutomationOutcome::IgnoredManualTakeover,
            KeyOwnershipMode::Automated(active) if active != &owner => {
                if entry.user_preferred_owner.as_ref() == Some(&owner) {
                    entry.mode = KeyOwnershipMode::Automated(owner);
                    AutomationOutcome::Applied
                } else if entry.user_preferred_owner.as_ref() == Some(active) {
                    AutomationOutcome::IgnoredByPreference {
                        preferred_owner: active.clone(),
                    }
                } else {
                    AutomationOutcome::ConflictPending {
                        active_owner: active.clone(),
                        challenger: owner,
                    }
                }
            }
            KeyOwnershipMode::Unowned | KeyOwnershipMode::Automated(_) => {
                entry.mode = KeyOwnershipMode::Automated(owner);
                AutomationOutcome::Applied
            }
        }
    }

    /// Unified helper dispatching a [`StateChangeSource`] against `key`.
    pub fn record_change(
        &mut self,
        key: ControlledStateKey,
        source: StateChangeSource,
    ) -> AutomationOutcome {
        match source {
            StateChangeSource::User => {
                self.record_user_change(key);
                AutomationOutcome::Applied
            }
            StateChangeSource::Preset(_) => {
                self.record_preset_change(key);
                AutomationOutcome::Applied
            }
            StateChangeSource::Automation { plugin_id, rule_id } => {
                self.request_automation(key, AutomationOwner::new(plugin_id, rule_id))
            }
        }
    }

    /// Resolves a pending automation conflict on `key` by recording `chosen_owner`
    /// as the user's explicit preferred owner and granting it active ownership.
    pub fn resolve_conflict(&mut self, key: ControlledStateKey, chosen_owner: AutomationOwner) {
        let entry = self.keys.entry(key).or_default();
        entry.user_preferred_owner = Some(chosen_owner.clone());
        entry.mode = KeyOwnershipMode::Automated(chosen_owner);
    }

    /// Releases all keys currently owned by `plugin_id` (e.g. when a plugin is
    /// disabled, stopped, or unloaded), returning the exact keys that were STILL
    /// owned by `plugin_id` so the caller reverts only still-owned temporary
    /// overrides without ever clobbering subsequent user changes.
    pub fn release_owner(&mut self, plugin_id: &str) -> Vec<ControlledStateKey> {
        self.retain_owners(|_, owner| owner.plugin_id != plugin_id)
    }

    /// Invalidate active grants and preferences together when their installed
    /// author or declared control changes. Manual takeover is independent.
    pub fn retain_owners(
        &mut self,
        mut valid: impl FnMut(ControlledStateKey, &AutomationOwner) -> bool,
    ) -> Vec<ControlledStateKey> {
        let mut released = Vec::new();
        for (&key, entry) in &mut self.keys {
            if entry
                .user_preferred_owner
                .as_ref()
                .is_some_and(|owner| !valid(key, owner))
            {
                entry.user_preferred_owner = None;
            }
            if entry
                .active_automation()
                .is_some_and(|owner| !valid(key, owner))
            {
                entry.mode = KeyOwnershipMode::Unowned;
                released.push(key);
            }
        }
        released
    }

    /// Resets per-media ownership back to [`KeyOwnershipMode::Unowned`] for a newly
    /// opened media item while retaining explicit `user_preferred_owner` conflict resolutions.
    pub fn on_media_changed(&mut self) {
        for entry in self.keys.values_mut() {
            entry.mode = KeyOwnershipMode::Unowned;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AutomationOutcome, AutomationOwner, ControlledStateKey, SessionOwnership, StateChangeSource,
    };

    fn owner(plugin: &str, rule: &str) -> AutomationOwner {
        AutomationOwner::new(plugin, rule)
    }

    #[test]
    fn user_same_value_change_triggers_manual_takeover_and_clears_automation_ownership() {
        let mut own = SessionOwnership::new();
        let auto_speed = owner("community.auto-speed", "anime-1.5x");

        assert_eq!(
            own.request_automation(ControlledStateKey::PlaybackSpeed, auto_speed.clone()),
            AutomationOutcome::Applied
        );
        assert!(own.is_speed_owned_by_automation());
        assert!(!own.is_manual_takeover(ControlledStateKey::PlaybackSpeed));

        // User explicitly selects 1.5x (same numeric value as automation!).
        // Ownership MUST still switch to manual takeover so automation backs off
        // and shutdown baseline persistence treats the value as user-owned.
        own.record_user_change(ControlledStateKey::PlaybackSpeed);
        assert!(own.is_manual_takeover(ControlledStateKey::PlaybackSpeed));
        assert!(!own.is_speed_owned_by_automation());
        assert_eq!(own.active_owner(ControlledStateKey::PlaybackSpeed), None);

        // Subsequent automation attempts (same or different owner) are ignored.
        assert_eq!(
            own.request_automation(ControlledStateKey::PlaybackSpeed, auto_speed),
            AutomationOutcome::IgnoredManualTakeover
        );
        assert_eq!(
            own.request_automation(
                ControlledStateKey::PlaybackSpeed,
                owner("community.other", "lecture-2x")
            ),
            AutomationOutcome::IgnoredManualTakeover
        );
    }

    #[test]
    fn competing_automation_surfaces_conflict_instead_of_last_writer_wins() {
        let mut own = SessionOwnership::new();
        let plugin_a = owner("community.a", "rule-1");
        let plugin_b = owner("community.b", "rule-1");

        assert_eq!(
            own.request_automation(ControlledStateKey::AspectRatio, plugin_a.clone()),
            AutomationOutcome::Applied
        );

        // Second distinct owner must NOT overwrite plugin_a; state remains untouched.
        assert_eq!(
            own.request_automation(ControlledStateKey::AspectRatio, plugin_b.clone()),
            AutomationOutcome::ConflictPending {
                active_owner: plugin_a.clone(),
                challenger: plugin_b.clone(),
            }
        );
        assert_eq!(
            own.active_owner(ControlledStateKey::AspectRatio),
            Some(&plugin_a)
        );
        assert!(own.is_owned_by_automation(ControlledStateKey::AspectRatio));

        // Same active owner re-applying is allowed without conflict.
        assert_eq!(
            own.request_automation(ControlledStateKey::AspectRatio, plugin_a.clone()),
            AutomationOutcome::Applied
        );

        // User resolves conflict in favor of plugin_b.
        own.resolve_conflict(ControlledStateKey::AspectRatio, plugin_b.clone());
        assert_eq!(
            own.active_owner(ControlledStateKey::AspectRatio),
            Some(&plugin_b)
        );
        assert_eq!(
            own.preferred_owner(ControlledStateKey::AspectRatio),
            Some(&plugin_b)
        );

        // Now plugin_a challenging plugin_b is ignored by preference (no new conflict).
        assert_eq!(
            own.request_automation(ControlledStateKey::AspectRatio, plugin_a),
            AutomationOutcome::IgnoredByPreference {
                preferred_owner: plugin_b.clone(),
            }
        );
        assert_eq!(
            own.active_owner(ControlledStateKey::AspectRatio),
            Some(&plugin_b)
        );
    }

    #[test]
    fn resolved_preference_is_order_independent_across_media_changes() {
        let plugin_a = owner("community.a", "fast");
        let plugin_b = owner("community.b", "slow");

        // Scenario 1: A arrives first, B arrives second -> user picks A -> next media: A then B.
        let mut order_ab = SessionOwnership::new();
        assert_eq!(
            order_ab.request_automation(ControlledStateKey::PlaybackSpeed, plugin_a.clone()),
            AutomationOutcome::Applied
        );
        assert!(matches!(
            order_ab.request_automation(ControlledStateKey::PlaybackSpeed, plugin_b.clone()),
            AutomationOutcome::ConflictPending { .. }
        ));
        order_ab.resolve_conflict(ControlledStateKey::PlaybackSpeed, plugin_a.clone());
        order_ab.on_media_changed();
        assert_eq!(
            order_ab.request_automation(ControlledStateKey::PlaybackSpeed, plugin_a.clone()),
            AutomationOutcome::Applied
        );
        assert_eq!(
            order_ab.request_automation(ControlledStateKey::PlaybackSpeed, plugin_b.clone()),
            AutomationOutcome::IgnoredByPreference {
                preferred_owner: plugin_a.clone(),
            }
        );

        // Scenario 2: Same preference for A, but on next media B arrives BEFORE A!
        let mut order_ba = SessionOwnership::new();
        order_ba.resolve_conflict(ControlledStateKey::PlaybackSpeed, plugin_a.clone());
        order_ba.on_media_changed();
        assert_eq!(
            order_ba.request_automation(ControlledStateKey::PlaybackSpeed, plugin_b.clone()),
            AutomationOutcome::Applied
        );
        assert_eq!(
            order_ba.request_automation(ControlledStateKey::PlaybackSpeed, plugin_a.clone()),
            AutomationOutcome::Applied
        );

        // Both arrival orders converge to the exact same owner and state.
        assert_eq!(
            order_ab.state_of(ControlledStateKey::PlaybackSpeed),
            order_ba.state_of(ControlledStateKey::PlaybackSpeed)
        );
        assert_eq!(
            order_ba.active_owner(ControlledStateKey::PlaybackSpeed),
            Some(&plugin_a)
        );

        // Even with a preferred owner set, manual takeover on a media item still wins.
        order_ba.record_user_change(ControlledStateKey::PlaybackSpeed);
        assert_eq!(
            order_ba.request_automation(ControlledStateKey::PlaybackSpeed, plugin_a),
            AutomationOutcome::IgnoredManualTakeover
        );
    }

    #[test]
    fn release_owner_reverts_only_still_owned_keys_and_preserves_user_edits() {
        let mut own = SessionOwnership::new();
        let a_speed = owner("community.a", "speed");
        let a_aspect = owner("community.a", "aspect");
        let a_sub = owner("community.a", "sub");
        let b_eq = owner("community.b", "eq");

        assert!(
            own.request_automation(ControlledStateKey::PlaybackSpeed, a_speed)
                .is_applied()
        );
        assert!(
            own.request_automation(ControlledStateKey::AspectRatio, a_aspect)
                .is_applied()
        );
        assert!(
            own.request_automation(ControlledStateKey::SubtitleSelection, a_sub)
                .is_applied()
        );
        assert!(
            own.request_automation(ControlledStateKey::AudioEq, b_eq.clone())
                .is_applied()
        );

        // User takes over AspectRatio; preset takes over SubtitleSelection.
        own.record_user_change(ControlledStateKey::AspectRatio);
        own.record_preset_change(ControlledStateKey::SubtitleSelection);

        // Releasing community.a MUST return ONLY PlaybackSpeed (not AspectRatio, SubtitleSelection, or AudioEq).
        let released = own.release_owner("community.a");
        assert_eq!(released, vec![ControlledStateKey::PlaybackSpeed]);
        assert!(!own.is_speed_owned_by_automation());
        assert_eq!(own.active_owner(ControlledStateKey::PlaybackSpeed), None);
        assert!(own.is_manual_takeover(ControlledStateKey::AspectRatio));
        assert_eq!(own.active_owner(ControlledStateKey::AudioEq), Some(&b_eq));

        // Second release is idempotent.
        assert!(own.release_owner("community.a").is_empty());
    }

    #[test]
    fn on_media_changed_resets_per_media_takeover_and_active_owner_but_keeps_preferences() {
        let mut own = SessionOwnership::new();
        let preferred = owner("community.preferred", "deint");

        own.resolve_conflict(ControlledStateKey::Deinterlace, preferred.clone());
        own.record_user_change(ControlledStateKey::Deinterlace);
        assert!(own.is_manual_takeover(ControlledStateKey::Deinterlace));
        assert!(!own.is_owned_by_automation(ControlledStateKey::Deinterlace));

        own.on_media_changed();
        assert!(!own.is_manual_takeover(ControlledStateKey::Deinterlace));
        assert_eq!(own.active_owner(ControlledStateKey::Deinterlace), None);
        assert!(!own.is_owned_by_automation(ControlledStateKey::Deinterlace));
        assert_eq!(
            own.preferred_owner(ControlledStateKey::Deinterlace),
            Some(&preferred)
        );

        // Unified StateChangeSource dispatch works cleanly after media reset.
        assert_eq!(
            own.record_change(
                ControlledStateKey::Deinterlace,
                StateChangeSource::Automation {
                    plugin_id: "community.preferred".into(),
                    rule_id: "deint".into(),
                },
            ),
            AutomationOutcome::Applied
        );
        assert!(own.is_owned_by_automation(ControlledStateKey::Deinterlace));

        assert_eq!(
            own.record_change(
                ControlledStateKey::Deinterlace,
                StateChangeSource::Preset("cinema".into()),
            ),
            AutomationOutcome::Applied
        );
        assert!(!own.is_owned_by_automation(ControlledStateKey::Deinterlace));
        assert!(own.is_manual_takeover(ControlledStateKey::Deinterlace));
    }
}
