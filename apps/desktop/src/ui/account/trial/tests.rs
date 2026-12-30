use super::{Choice::*, Outcome::*, *};

#[test]
fn guest_queries_do_not_contact_even_the_mock_and_closed_openings_cannot_resume() {
    let now = Instant::now();
    assert!(Client::new(0, 2).is_none());
    assert!(Client::new(1, 0).is_none());
    let mut client = Client::new(1, 2).unwrap();
    assert!(client.owns(1, 2));
    assert!(!client.owns(1, 3));
    assert!(!client.owns(3, 2));
    assert!(client.summary(false, now).contains("访客 · 模拟请求 0"));
    assert!(
        client
            .summary(true, now)
            .contains("Guest · Mock requests 0")
    );
    for choice in [
        SignOut,
        SendEdit,
        ReturnEdit,
        ReturnLogin,
        Bind,
        Remove,
        RevokeRepo,
        RevokeSource,
    ] {
        assert!(!client.allows(choice, now));
        assert_eq!(client.act(choice, now), Rejected(Error::Stale));
    }
    assert_eq!(client.service.calls, 0);
    assert_eq!(client.act(Google, now), SessionOnly);
    assert_eq!(client.act(SendEdit, now), EditHeld);
    let authority = Authority::Iris(subject(Provider::Google));
    let lease = client.account.lease(authority, now).unwrap();
    let mut reopened = Client::new(1, 2).unwrap();
    assert_eq!(reopened.account.pending_count(now), None);
    assert_eq!(reopened.act(Google, now), SessionOnly);
    assert_eq!(reopened.account.pending_count(now), Some(0));
    assert!(!reopened.account.current(&lease, now));
    assert_eq!(reopened.act(ReturnEdit, now), Rejected(Error::Stale));
    drop(client);
    assert!(!reopened.account.current(&lease, now));
}

#[test]
fn late_login_and_favorite_do_not_relabel_a_as_b_or_silently_retry() {
    let now = Instant::now();
    let mut client = Client::new(1, 2).unwrap();
    assert_eq!(client.act(Google, now), SessionOnly);
    assert_eq!(client.act(GitHub, now), Rejected(Error::Stale));
    assert_eq!(client.act(SendEdit, now), EditHeld);
    assert_eq!(client.account.pending_count(now), Some(1));
    assert_eq!(client.act(SendEdit, now), Rejected(Error::Stale));
    assert_eq!(client.act(SignOut, now), SignedOut);
    assert_eq!(client.account.pending_count(now), None);
    assert!(!client.summary(true, now).contains("pending"));
    assert!(!client.summary(false, now).contains("待确认"));
    assert_eq!(client.act(CancelLogin, now), LoginHeld);
    assert_eq!(client.act(GitHub, now), SessionOnly);
    assert_eq!(client.service.calls, 4);
    assert_eq!(client.act(ReturnLogin, now), Rejected(Error::Stale));
    assert_eq!(client.act(ReturnEdit, now), Rejected(Error::Stale));
    assert_eq!(client.service.calls, 4);
    assert!(client.account.identity(now).unwrap().space == subject(Provider::GitHub));
    assert!(client.summary(false, now).contains("B · GitHub · 待确认 0"));
    assert_eq!(client.act(SendEdit, now), EditHeld);
    assert_eq!(client.act(ReturnEdit, now), Committed);
    assert_eq!(client.account.pending_count(now), Some(0));
    assert_eq!(client.act(SignOut, now), SignedOut);
    assert_eq!(client.act(Google, now), SessionOnly);
    assert_eq!(client.service.calls, 6);
    assert!(client.summary(true, now).contains("A · Google · 1 pending"));
    assert_eq!(client.act(SendEdit, now), EditHeld);
    assert_eq!(client.account.pending_count(now), Some(1));
    assert_eq!(client.act(ReturnEdit, now), Committed);
    assert_eq!(client.account.pending_count(now), Some(0));
    assert_eq!(client.act(ReturnEdit, now), Rejected(Error::Stale));
}

#[test]
fn grants_have_separate_lifetimes_and_do_not_replace_a_sign_in_method() {
    let (a, first_address) = provider_record(Provider::Google);
    let (b, other_address) = provider_record(Provider::GitHub);
    assert_ne!(a, b);
    assert_eq!(first_address, other_address);
    let now = Instant::now();
    let mut client = Client::new(1, 2).unwrap();
    assert_eq!(client.act(GrantSource, now), SessionOnly);
    assert_eq!(client.act(GrantRepo, now), SessionOnly);
    assert!(client.account.identity(now).is_none());
    let guest = client
        .account
        .lease(Authority::External(source()), now)
        .unwrap();
    assert_eq!(client.act(GitHub, now), SessionOnly);
    assert!(!client.account.current(&guest, now));
    let iris = client
        .account
        .lease(Authority::Iris(subject(Provider::GitHub)), now)
        .unwrap();
    let web = client
        .account
        .lease(Authority::External(source()), now)
        .unwrap();
    assert_eq!(client.act(RevokeRepo, now), Revoked);
    assert!(client.account.current(&web, now));
    assert!(
        client
            .summary(true, now)
            .contains("Repository off · Source on")
    );
    assert_eq!(client.act(GrantRepo, now), SessionOnly);
    assert_eq!(client.act(RevokeSource, now), Revoked);
    assert!(!client.account.current(&web, now));
    assert!(
        client
            .summary(false, now)
            .contains("私库已授权 · 来源未授权")
    );
    assert_eq!(client.act(Bind, now), Rejected(Error::OwnedElsewhere));
    assert!(!client.summary(false, now).contains(first_address));
    assert!(!client.summary(true, now).contains(first_address));
    assert_eq!(client.act(Remove, now), Rejected(Error::LastProvider));
    assert_eq!(client.service.calls, 5);
    assert!(client.account.current(&iris, now));
    assert_eq!(client.act(SignOut, now), SignedOut);
    assert!(!client.account.current(&iris, now));
    assert_eq!(client.act(RevokeRepo, now), Revoked);
    assert!(!client.granted(repository(), now));
}

#[test]
fn expired_snapshot_never_clears_the_pending_change() {
    let now = Instant::now();
    let mut client = Client::new(1, 2).unwrap();
    assert_eq!(client.act(Google, now), SessionOnly);
    assert_eq!(client.act(SendEdit, now), EditHeld);
    let later = now + LIFETIME;
    assert_eq!(client.account.pending_count(later), None);
    assert_eq!(client.act(ReturnEdit, later), Rejected(Error::Stale));
    assert_eq!(client.act(Google, later), SessionOnly);
    assert_eq!(client.account.pending_count(later), Some(1));
}

#[test]
fn each_action_has_a_stable_control_and_translated_labels() {
    let mut ids = std::collections::BTreeSet::new();
    for choice in Choice::ALL {
        assert!(ids.insert(choice.id()));
        let (zh, en) = choice.names();
        assert!(!zh.is_ascii());
        assert!(!en.is_empty() && en.replace('·', "").is_ascii());
    }
    for result in [
        SystemStored,
        SessionOnly,
        SignedOut,
        Revoked,
        LoginHeld,
        EditHeld,
        Committed,
        Rejected(Error::Stale),
        Rejected(Error::LastProvider),
        Rejected(Error::OwnedElsewhere),
    ] {
        assert_ne!(result.text(true), result.text(false));
    }
}

#[test]
fn vault_wired_trial_exercises_system_retention_and_stale_delete_protection() {
    use crate::platform::credentials::{decode_envelope, encode_envelope, slot_key};
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Default)]
    struct SharedVault(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);

    impl CredentialVault for SharedVault {
        fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
            let encoded = encode_envelope(slot.credential, secret)?;
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(slot_key(slot), encoded);
            Ok(())
        }
        fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&slot_key(slot))
                .map(|raw| decode_envelope(raw))
                .transpose()
        }
        fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
            let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let key = slot_key(slot);
            let Some(raw) = guard.get(&key) else {
                return Ok(false);
            };
            let (stored, _) = decode_envelope(raw)?;
            if stored != slot.credential {
                return Err(VaultError::ChangedOrUnreadable);
            }
            Ok(guard.remove(&key).is_some())
        }
    }

    let now = Instant::now();
    let shared = SharedVault::default();
    let mut client = Client::with_vault(1, 2, Box::new(shared.clone())).unwrap();
    // Construction never probes or writes to the vault.
    assert!(
        shared
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    );

    assert_eq!(client.act(Google, now), SystemStored);
    let iris_lease = client
        .account
        .lease(Authority::Iris(subject(Provider::Google)), now)
        .unwrap();
    assert_eq!(iris_lease.retention(), Retention::System);
    let iris_slot = client
        .account
        .resolve(&iris_lease, Authority::Iris(subject(Provider::Google)), now)
        .unwrap();
    assert_eq!(
        shared.load(iris_slot).unwrap().map(|(rev, _)| rev),
        Some(iris_slot.credential)
    );

    // Grant & revoke external repo and source independently.
    assert_eq!(client.act(GrantRepo, now), SystemStored);
    assert_eq!(client.act(GrantSource, now), SystemStored);
    assert_eq!(shared.0.lock().unwrap_or_else(|e| e.into_inner()).len(), 3);
    assert_eq!(client.act(RevokeRepo, now), Revoked);
    assert_eq!(client.act(RevokeSource, now), Revoked);
    assert_eq!(shared.0.lock().unwrap_or_else(|e| e.into_inner()).len(), 1);

    // Simulate a newer login overwriting the same slot before this client signs out.
    let newer_slot = Slot {
        credential: id(999),
        ..iris_slot
    };
    shared.store(newer_slot, b"newer-session-secret").unwrap();
    assert_eq!(client.act(SignOut, now), Rejected(Error::VaultConflict));
    // Newer login's secret survived the stale SignOut!
    assert_eq!(
        shared.load(newer_slot),
        Ok(Some((id(999), b"newer-session-secret".to_vec())))
    );
    // Matching deletion clears it cleanly.
    assert_eq!(shared.remove_if_matches(newer_slot), Ok(true));
    assert!(
        shared
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    );
}

#[test]
fn summary_card_renders_without_touching_service_or_vault() {
    use crate::ui::kit::Appearance;

    let now = Instant::now();
    let client = Client::new(1, 2).unwrap();
    for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
        let a = Appearance::default().with_theme(id).unwrap();
        let _ = summary_card(&client, a, now, false);
        let _ = summary_card(&client, a, now, true);
    }
    assert_eq!(client.service.calls, 0);
}
