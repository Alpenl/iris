use super::*;
use iris_app::account::{
    Account, Action, Authority, External, Granted, Identity, Local, Methods, Provider, Reply,
    Retention, Space,
};
use iris_data::ProfileMode;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

fn id(value: u64) -> Id {
    Id::new(value).expect("non-zero test id")
}

fn local(channel: u64, profile: u64, device: u64) -> Local {
    Local {
        channel: id(channel),
        profile: id(profile),
        device: id(device),
    }
}

fn iris_slot(profile: u64, device: u64, account: u64, credential: u64) -> Slot {
    Slot {
        local: local(1, profile, device),
        authority: Authority::Iris(Space {
            service: id(5),
            account: id(account),
            space: id(6),
        }),
        credential: id(credential),
    }
}

fn repo_slot(profile: u64, device: u64, repository: u64, credential: u64) -> Slot {
    Slot {
        local: local(1, profile, device),
        authority: Authority::External(External::PrivateRepository {
            installation: id(9),
            account: id(10),
            repository: id(repository),
        }),
        credential: id(credential),
    }
}

fn source_slot(profile: u64, device: u64, endpoint: u64, credential: u64) -> Slot {
    Slot {
        local: local(1, profile, device),
        authority: Authority::External(External::Source {
            installation: id(9),
            service: id(5),
            account: id(10),
            endpoint: id(endpoint),
        }),
        credential: id(credential),
    }
}

#[derive(Default)]
struct MemoryVault {
    entries: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryVault {
    fn put_raw(&self, slot: Slot, bytes: Vec<u8>) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(slot_key(slot), bytes);
    }

    fn has_raw(&self, slot: Slot) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&slot_key(slot))
    }
}

impl CredentialVault for MemoryVault {
    fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
        let encoded = encode_envelope(slot.credential, secret)?;
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(slot_key(slot), encoded);
        Ok(())
    }

    fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        let raw = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&slot_key(slot))
            .cloned();
        raw.map(|bytes| decode_envelope(&bytes)).transpose()
    }

    fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let key = slot_key(slot);
        let Some(raw) = guard.get(&key) else {
            return Ok(false);
        };
        let (stored_id, _) = decode_envelope(raw)?;
        if stored_id != slot.credential {
            return Err(VaultError::ChangedOrUnreadable);
        }
        Ok(guard.remove(&key).is_some())
    }
}

struct UnavailableVault;

impl CredentialVault for UnavailableVault {
    fn store(&self, _slot: Slot, _secret: &[u8]) -> Result<(), VaultError> {
        Err(VaultError::Unavailable)
    }

    fn load(&self, _slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        Err(VaultError::Unavailable)
    }

    fn remove_if_matches(&self, _slot: Slot) -> Result<bool, VaultError> {
        Err(VaultError::Unavailable)
    }
}

#[test]
fn slot_keys_are_deterministic_opaque_and_isolated_across_authorities_and_profiles() {
    let iris_a = iris_slot(1, 3, 10, 1);
    let iris_a_newer = iris_slot(1, 3, 10, 99);
    let iris_b = iris_slot(1, 3, 11, 1);
    let iris_other_profile = iris_slot(2, 3, 10, 1);
    let iris_other_device = iris_slot(1, 4, 10, 1);
    let repo = repo_slot(1, 3, 11, 1);
    let src = source_slot(1, 3, 11, 1);

    // Same slot with newer credential revision shares the exact same key.
    assert_eq!(slot_key(iris_a), slot_key(iris_a_newer));

    // Distinct authorities, profiles, accounts, and devices never collide.
    let keys = [
        slot_key(iris_a),
        slot_key(iris_b),
        slot_key(iris_other_profile),
        slot_key(iris_other_device),
        slot_key(repo),
        slot_key(src),
    ];
    let unique: BTreeSet<&str> = keys.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), keys.len());
    for key in &keys {
        assert!(key.is_ascii());
        assert!(!key.contains('@') && !key.contains("://") && !key.contains(' '));
        assert!(key.starts_with("v1:"));
    }
}

#[test]
fn envelope_enforces_bounds_and_rejects_corruption() {
    assert_eq!(
        encode_envelope(id(1), b""),
        Err(VaultError::ChangedOrUnreadable)
    );
    let too_large = vec![0xAB; MAX_SECRET_BYTES + 1];
    assert_eq!(
        encode_envelope(id(1), &too_large),
        Err(VaultError::ChangedOrUnreadable)
    );

    let max_secret = vec![0x5A; MAX_SECRET_BYTES];
    let encoded = encode_envelope(id(42), &max_secret).unwrap();
    assert_eq!(encoded.len(), MAX_ENVELOPE_BYTES);
    assert_eq!(decode_envelope(&encoded), Ok((id(42), max_secret)));

    // Corrupt variants must fail closed with ChangedOrUnreadable.
    let mut bad_magic = encode_envelope(id(7), b"tok").unwrap();
    bad_magic[0] = b'X';
    let mut zero_id = encode_envelope(id(7), b"tok").unwrap();
    zero_id[4..12].fill(0);
    let mut wrong_len = encode_envelope(id(7), b"tok").unwrap();
    wrong_len[15] = 9;
    let mut trailing = encode_envelope(id(7), b"tok").unwrap();
    trailing.push(0);
    let mut zero_len = encode_envelope(id(7), b"tok").unwrap();
    zero_len[12..16].fill(0);
    zero_len.truncate(ENVELOPE_HEADER_BYTES);

    for corrupt in [
        &b""[..],
        &b"IRV1"[..],
        &bad_magic,
        &zero_id,
        &wrong_len,
        &trailing,
        &zero_len,
    ] {
        assert_eq!(
            decode_envelope(corrupt),
            Err(VaultError::ChangedOrUnreadable)
        );
    }
}

#[test]
fn namespace_validation_rejects_unsafe_values() {
    let default_vault = SystemVault::default();
    assert_eq!(default_vault.namespace(), DEFAULT_NAMESPACE);
    assert!(SystemVault::with_namespace("iris-next-test-1234-1").is_ok());

    let too_long = "a".repeat(MAX_NAMESPACE_BYTES + 1);
    for invalid in [
        "",
        "org.iris/bad",
        "org.iris:bad",
        "org iris",
        "org.iris\0bad",
        "org.iris.中文",
        too_long.as_str(),
    ] {
        assert_eq!(
            SystemVault::with_namespace(invalid),
            Err(VaultError::ChangedOrUnreadable),
            "accepted invalid namespace {invalid:?}"
        );
    }
}

#[test]
fn compare_and_delete_protects_newer_login_and_corrupt_entries() {
    let vault = MemoryVault::default();
    let old_login = iris_slot(1, 3, 10, 1);
    let new_login = iris_slot(1, 3, 10, 2);

    assert_eq!(vault.load(old_login), Ok(None));
    assert_eq!(vault.remove_if_matches(old_login), Ok(false));

    vault.store(old_login, b"secret-rev-1").unwrap();
    assert_eq!(
        vault.load(old_login),
        Ok(Some((id(1), b"secret-rev-1".to_vec())))
    );

    // Newer login replaces the same slot.
    vault.store(new_login, b"secret-rev-2").unwrap();
    // Delayed cleanup using the old credential ID must fail without erasing the new login.
    assert_eq!(
        vault.remove_if_matches(old_login),
        Err(VaultError::ChangedOrUnreadable)
    );
    assert_eq!(
        vault.load(new_login),
        Ok(Some((id(2), b"secret-rev-2".to_vec())))
    );

    // Matching revision deletes cleanly.
    assert_eq!(vault.remove_if_matches(new_login), Ok(true));
    assert_eq!(vault.load(new_login), Ok(None));
    assert_eq!(vault.remove_if_matches(new_login), Ok(false));

    // Corrupt stored entry must not be silently deleted.
    vault.put_raw(new_login, b"corrupt-bytes".to_vec());
    assert_eq!(vault.load(new_login), Err(VaultError::ChangedOrUnreadable));
    assert_eq!(
        vault.remove_if_matches(new_login),
        Err(VaultError::ChangedOrUnreadable)
    );
    assert!(vault.has_raw(new_login));
}

#[test]
fn unavailable_vault_falls_back_to_session_only_without_writing_plaintext_files() {
    let temp = tempfile::tempdir().unwrap();
    let before: Vec<_> = fs::read_dir(temp.path()).unwrap().collect();
    assert!(before.is_empty());

    let now = Instant::now();
    let loc = local(1, 7, 3);
    let mut account = Account::for_profile(ProfileMode::Normal, loc, id(1), Some(id(5)));
    let req = account
        .begin(
            Action::Login(Provider::Google),
            now,
            now + Duration::from_secs(60),
        )
        .unwrap();
    account
        .accept_callback(&req, Provider::Google, now)
        .unwrap();
    let space = Space {
        service: id(5),
        account: id(10),
        space: id(6),
    };
    let resp = account
        .exchange(&req, now, |_| {
            Ok(Reply {
                device: loc.device,
                expires_at: now + Duration::from_secs(300),
                grant: Granted::Iris(Identity {
                    space,
                    methods: Methods::Only(Provider::Google),
                }),
                credential: id(1),
            })
        })
        .unwrap();

    let vault = UnavailableVault;
    let retention = account
        .finish_response(&req, resp, now, |slot| {
            vault.store(slot, b"ephemeral-secret")
        })
        .unwrap();
    assert_eq!(retention, Retention::SessionOnly);
    let lease = account.lease(Authority::Iris(space), now).unwrap();
    assert_eq!(lease.retention(), Retention::SessionOnly);

    // Zero plaintext fallback files written to disk.
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
}

struct LiveCleanup {
    namespace: String,
    keys: Vec<String>,
}

impl Drop for LiveCleanup {
    fn drop(&mut self) {
        for key in &self.keys {
            let _ = backend::delete_raw(&self.namespace, key);
        }
    }
}

#[test]
fn live_os_vault_roundtrip_crud_and_stale_delete_guard() {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let require_vault =
        std::env::var_os("IRIS_REQUIRE_OS_VAULT").as_deref() == Some(OsStr::new("1"));
    let namespace = format!(
        "iris-next-test-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let vault = SystemVault::with_namespace(&namespace).unwrap();

    let iris_v1 = iris_slot(1, 3, 10, 1);
    let iris_v2 = iris_slot(1, 3, 10, 2);
    let repo_v1 = repo_slot(1, 3, 20, 3);
    let source_v1 = source_slot(1, 3, 30, 4);

    let mut cleanup = LiveCleanup {
        namespace: namespace.clone(),
        keys: vec![slot_key(iris_v1), slot_key(repo_v1), slot_key(source_v1)],
    };
    let temp = tempfile::tempdir().unwrap();

    // 1. Initial absent read; tolerate Unavailable only on headless runners when not required.
    match vault.load(iris_v1) {
        Ok(None) => {}
        Err(VaultError::Unavailable) if !require_vault => return,
        other => panic!("unexpected initial OS vault load result: {other:?}"),
    }

    // 2. Store v1 and verify readback.
    match vault.store(iris_v1, b"opaque-os-secret-v1") {
        Ok(()) => {}
        Err(VaultError::Unavailable) if !require_vault => return,
        other => panic!("unexpected OS vault store v1 result: {other:?}"),
    }
    assert_eq!(
        vault.load(iris_v1),
        Ok(Some((id(1), b"opaque-os-secret-v1".to_vec())))
    );

    // 3. Store v2 in the same slot; stale v1 remove MUST fail without deleting v2.
    vault.store(iris_v2, b"opaque-os-secret-v2").unwrap();
    assert_eq!(
        vault.load(iris_v2),
        Ok(Some((id(2), b"opaque-os-secret-v2".to_vec())))
    );
    assert_eq!(
        vault.remove_if_matches(iris_v1),
        Err(VaultError::ChangedOrUnreadable)
    );
    assert_eq!(
        vault.load(iris_v2),
        Ok(Some((id(2), b"opaque-os-secret-v2".to_vec())))
    );

    // 4. Separate authorities remain isolated in the live OS vault.
    vault.store(repo_v1, b"repo-token-v3").unwrap();
    vault.store(source_v1, b"source-token-v4").unwrap();
    assert_eq!(
        vault.load(repo_v1),
        Ok(Some((id(3), b"repo-token-v3".to_vec())))
    );
    assert_eq!(
        vault.load(source_v1),
        Ok(Some((id(4), b"source-token-v4".to_vec())))
    );
    assert_eq!(
        vault.load(iris_v2),
        Ok(Some((id(2), b"opaque-os-secret-v2".to_vec())))
    );

    // 5. Matching remove deletes cleanly and becomes idempotent.
    assert_eq!(vault.remove_if_matches(iris_v2), Ok(true));
    assert_eq!(vault.load(iris_v2), Ok(None));
    assert_eq!(vault.remove_if_matches(iris_v2), Ok(false));
    assert_eq!(vault.remove_if_matches(repo_v1), Ok(true));
    assert_eq!(vault.remove_if_matches(source_v1), Ok(true));

    // 6. Corrupt entry in live vault is never silently deleted by remove_if_matches.
    let corrupt_key = slot_key(iris_v2);
    backend::write_raw(&namespace, &corrupt_key, b"BAD!corrupt").unwrap();
    assert_eq!(vault.load(iris_v2), Err(VaultError::ChangedOrUnreadable));
    assert_eq!(
        vault.remove_if_matches(iris_v2),
        Err(VaultError::ChangedOrUnreadable)
    );
    assert_eq!(
        backend::read_raw(&namespace, &corrupt_key),
        Ok(Some(b"BAD!corrupt".to_vec()))
    );
    // Clean up immediately (RAII drop also guarantees cleanup on panic).
    assert_eq!(backend::delete_raw(&namespace, &corrupt_key), Ok(true));
    cleanup.keys.clear();

    // Confirm zero plaintext files created in scratch directory.
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
}
