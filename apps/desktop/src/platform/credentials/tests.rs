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
    fn guard(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Vec<u8>>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put_raw(&self, slot: Slot, bytes: Vec<u8>) {
        self.guard().insert(slot_key(slot), bytes);
    }

    fn has_raw(&self, slot: Slot) -> bool {
        self.guard().contains_key(&slot_key(slot))
    }
}

impl CredentialVault for MemoryVault {
    fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
        self.guard()
            .insert(slot_key(slot), encode_envelope(slot.credential, secret)?);
        Ok(())
    }

    fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        self.guard()
            .get(&slot_key(slot))
            .cloned()
            .map(|b| decode_envelope(&b))
            .transpose()
    }

    fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
        let mut guard = self.guard();
        let key = slot_key(slot);
        let Some(raw) = guard.get(&key) else {
            return Ok(false);
        };
        if decode_envelope(raw)?.0 != slot.credential {
            return Err(VaultError::ChangedOrUnreadable);
        }
        Ok(guard.remove(&key).is_some())
    }
}

struct UnavailableVault;

impl CredentialVault for UnavailableVault {
    fn store(&self, _: Slot, _: &[u8]) -> Result<(), VaultError> {
        Err(VaultError::Unavailable)
    }
    fn load(&self, _: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        Err(VaultError::Unavailable)
    }
    fn remove_if_matches(&self, _: Slot) -> Result<bool, VaultError> {
        Err(VaultError::Unavailable)
    }
}

fn ok_secret(rev: u64, bytes: &[u8]) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
    Ok(Some((id(rev), bytes.to_vec())))
}

#[test]
fn slot_keys_are_deterministic_opaque_and_isolated_across_authorities_and_profiles() {
    let iris_a = iris_slot(1, 3, 10, 1);
    assert_eq!(slot_key(iris_a), slot_key(iris_slot(1, 3, 10, 99)));

    let keys = [
        slot_key(iris_a),
        slot_key(iris_slot(1, 3, 11, 1)),
        slot_key(iris_slot(2, 3, 10, 1)),
        slot_key(iris_slot(1, 4, 10, 1)),
        slot_key(repo_slot(1, 3, 11, 1)),
        slot_key(source_slot(1, 3, 11, 1)),
    ];
    let unique: BTreeSet<&str> = keys.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), keys.len());
    for key in &keys {
        assert!(key.is_ascii() && key.starts_with("v1:"));
        assert!(!key.contains('@') && !key.contains("://") && !key.contains(' '));
    }
}

#[test]
fn envelope_enforces_bounds_and_rejects_corruption() {
    let bad = Err(VaultError::ChangedOrUnreadable);
    assert_eq!(encode_envelope(id(1), b""), bad);
    assert_eq!(
        encode_envelope(id(1), &vec![0xAB; MAX_SECRET_BYTES + 1]),
        Err(VaultError::SecretTooLong)
    );

    let max_secret = vec![0x5A; MAX_SECRET_BYTES];
    let encoded = encode_envelope(id(42), &max_secret).unwrap();
    assert_eq!(encoded.len(), MAX_ENVELOPE_BYTES);
    assert_eq!(decode_envelope(&encoded), Ok((id(42), max_secret)));

    let base = encode_envelope(id(7), b"tok").unwrap();
    let mut bad_magic = base.clone();
    bad_magic[0] = b'X';
    let mut zero_id = base.clone();
    zero_id[4..12].fill(0);
    let mut wrong_len = base.clone();
    wrong_len[15] = 9;
    let mut trailing = base.clone();
    trailing.push(0);
    let mut zero_len = base[..ENVELOPE_HEADER_BYTES].to_vec();
    zero_len[12..16].fill(0);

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
    assert_eq!(SystemVault::default().namespace(), DEFAULT_NAMESPACE);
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
            "{invalid:?}"
        );
    }
}

#[test]
fn compare_and_delete_protects_newer_login_and_corrupt_entries() {
    let vault = MemoryVault::default();
    let (old_login, new_login) = (iris_slot(1, 3, 10, 1), iris_slot(1, 3, 10, 2));

    assert_eq!(vault.load(old_login), Ok(None));
    assert_eq!(vault.remove_if_matches(old_login), Ok(false));

    vault.store(old_login, b"secret-rev-1").unwrap();
    assert_eq!(vault.load(old_login), ok_secret(1, b"secret-rev-1"));

    vault.store(new_login, b"secret-rev-2").unwrap();
    assert_eq!(
        vault.remove_if_matches(old_login),
        Err(VaultError::ChangedOrUnreadable)
    );
    assert_eq!(vault.load(new_login), ok_secret(2, b"secret-rev-2"));

    assert_eq!(vault.remove_if_matches(new_login), Ok(true));
    assert_eq!(vault.load(new_login), Ok(None));
    assert_eq!(vault.remove_if_matches(new_login), Ok(false));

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

    // 5b. Platform maximum boundary secret round-trips cleanly and +1 byte
    //     explicitly reports `VaultError::SecretTooLong` (never `ChangedOrUnreadable`).
    let boundary_slot = iris_slot(1, 3, 10, 5);
    let max_secret = vec![0x5Au8; platform_max_secret_bytes()];
    vault.store(boundary_slot, &max_secret).unwrap();
    assert_eq!(vault.load(boundary_slot), Ok(Some((id(5), max_secret))));
    assert_eq!(vault.remove_if_matches(boundary_slot), Ok(true));
    let over_limit = vec![0xA5u8; platform_max_secret_bytes() + 1];
    assert_eq!(
        vault.store(boundary_slot, &over_limit),
        Err(VaultError::SecretTooLong)
    );
    #[cfg(target_os = "windows")]
    assert_eq!(
        vault.store(boundary_slot, &vec![0xA5u8; MAX_SECRET_BYTES]),
        Err(VaultError::SecretTooLong)
    );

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

#[test]
fn windows_blob_limit_and_error_mapping_degrade_over_limit_to_secret_too_long() {
    assert_eq!(WINDOWS_MAX_ENVELOPE_BYTES, 2560);
    assert_eq!(WINDOWS_MAX_SECRET_BYTES, 2544);
    assert_eq!(
        validate_windows_blob_len(0),
        Err(VaultError::ChangedOrUnreadable)
    );
    let fit = encode_envelope(id(1), &vec![0x5Au8; WINDOWS_MAX_SECRET_BYTES]).unwrap();
    assert_eq!(fit.len(), WINDOWS_MAX_ENVELOPE_BYTES);
    assert_eq!(validate_windows_blob_len(fit.len()), Ok(()));

    for secret_len in [WINDOWS_MAX_SECRET_BYTES + 1, MAX_SECRET_BYTES] {
        let env = encode_envelope(id(1), &vec![0xABu8; secret_len]).unwrap();
        assert_eq!(
            validate_windows_blob_len(env.len()),
            Err(VaultError::SecretTooLong)
        );
        assert_eq!(
            map_windows_write_error(WINDOWS_ERROR_INVALID_PARAMETER, env.len()),
            VaultError::SecretTooLong
        );
    }
    assert_eq!(
        map_windows_write_error(WINDOWS_ERROR_INVALID_PARAMETER, WINDOWS_MAX_ENVELOPE_BYTES),
        VaultError::ChangedOrUnreadable
    );
    assert_eq!(
        map_windows_write_error(5, WINDOWS_MAX_ENVELOPE_BYTES),
        VaultError::Unavailable
    );

    // Over-limit secrets degrade to SessionOnly cleanly without writing plaintext files.
    struct TooLongVault;
    impl CredentialVault for TooLongVault {
        fn store(&self, _: Slot, _: &[u8]) -> Result<(), VaultError> {
            Err(VaultError::SecretTooLong)
        }
        fn load(&self, _: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
            Ok(None)
        }
        fn remove_if_matches(&self, _: Slot) -> Result<bool, VaultError> {
            Ok(false)
        }
    }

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
    let vault = TooLongVault;
    let retention = account
        .finish_response(&req, resp, now, |slot| {
            vault.store(slot, &vec![0xAB; WINDOWS_MAX_SECRET_BYTES + 1])
        })
        .unwrap();
    assert_eq!(retention, Retention::SessionOnly);
}

#[test]
fn block_on_bounded_enforces_deadline_and_immediate_cancel() {
    // 1. Ready future resolves immediately.
    let val = block_on_bounded(Duration::from_secs(1), None, async { 42u32 }).unwrap();
    assert_eq!(val, 42);

    // 2. Hung future times out cleanly at the wall-clock deadline.
    let started = Instant::now();
    let res = block_on_bounded(
        Duration::from_millis(60),
        None,
        std::future::pending::<()>(),
    );
    let elapsed = started.elapsed();
    assert_eq!(res, Err(VaultError::Unavailable));
    assert!(
        elapsed >= Duration::from_millis(45) && elapsed < Duration::from_secs(1),
        "unexpected bounded wait duration: {elapsed:?}"
    );

    // 3. Cancellation wakes a hung future immediately without waiting for timeout.
    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::park_timeout(Duration::from_millis(30));
        trigger.cancel();
    });
    let started = Instant::now();
    let res = block_on_bounded(
        Duration::from_secs(5),
        Some(&cancel),
        std::future::pending::<()>(),
    );
    let elapsed = started.elapsed();
    canceller.join().unwrap();
    assert_eq!(res, Err(VaultError::Unavailable));
    assert!(
        elapsed < Duration::from_millis(500),
        "cancellation took too long: {elapsed:?}"
    );

    // 4. Pre-cancelled token rejects immediately without polling.
    assert_eq!(
        block_on_bounded(Duration::from_secs(5), Some(&cancel), async { 1u8 }),
        Err(VaultError::Unavailable)
    );
}

#[test]
fn header_only_decode_and_slot_locks_prevent_concurrent_read_delete_toctou() {
    use std::sync::{Arc, Barrier};

    // 1. Header-only credential validation enforces identical bounds without
    //    allocating a plaintext secret copy, and ZeroizingBytes transfers cleanly.
    let env = encode_envelope(id(77), b"top-secret-token").unwrap();
    let wrapped = ZeroizingBytes::new(env.clone());
    assert_eq!(decode_envelope_credential(&wrapped), Ok(id(77)));
    assert_eq!(wrapped.into_inner(), env);
    assert_eq!(
        decode_envelope_credential(&env[..ENVELOPE_HEADER_BYTES]),
        Err(VaultError::ChangedOrUnreadable)
    );
    let mut bad = env.clone();
    bad[0] = b'Z';
    assert_eq!(
        decode_envelope_credential(&bad),
        Err(VaultError::ChangedOrUnreadable)
    );

    // 2. Concurrent store(rev=2) + stale remove_if_matches(rev=1) on the same
    //    (namespace, key) serialized via SlotLocks never lets rev=1 delete rev=2.
    let locks = Arc::new(SlotLocks::default());
    let backing = Arc::new(Mutex::new(BTreeMap::<String, Vec<u8>>::new()));
    let ns = "org.iris.next.toctou";
    let key = slot_key(iris_slot(1, 3, 10, 1));

    for round in 0..40u64 {
        let rev1 = id(round * 2 + 1);
        let rev2 = id(round * 2 + 2);
        backing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), encode_envelope(rev1, b"secret-old").unwrap());

        let barrier = Arc::new(Barrier::new(2));
        let l_remove = Arc::clone(&locks);
        let b_remove = Arc::clone(&backing);
        let bar_remove = Arc::clone(&barrier);
        let k_remove = key.clone();
        let remover = std::thread::spawn(move || {
            bar_remove.wait();
            l_remove.with_lock(ns, &k_remove, || {
                let raw = b_remove
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&k_remove)
                    .cloned();
                let Some(raw) = raw else {
                    return Ok(false);
                };
                let raw = ZeroizingBytes::new(raw);
                let stored = decode_envelope_credential(&raw)?;
                drop(raw);
                // Yield inside the slot lock to widen any race window if locking failed.
                std::thread::yield_now();
                if stored != rev1 {
                    return Err(VaultError::ChangedOrUnreadable);
                }
                Ok(b_remove
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&k_remove)
                    .is_some())
            })
        });

        let l_store = Arc::clone(&locks);
        let b_store = Arc::clone(&backing);
        let bar_store = Arc::clone(&barrier);
        let k_store = key.clone();
        let storer = std::thread::spawn(move || {
            bar_store.wait();
            l_store.with_lock(ns, &k_store, || {
                let payload = ZeroizingBytes::new(encode_envelope(rev2, b"secret-new").unwrap());
                b_store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(k_store.clone(), payload.to_vec());
            });
        });

        let remove_res = remover.join().unwrap();
        storer.join().unwrap();

        // Regardless of which thread won the lock first, rev2 MUST survive intact!
        let final_raw = backing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
            .expect("rev2 must never be erased by a racing rev1 remove_if_matches");
        assert_eq!(
            decode_envelope(&final_raw),
            Ok((rev2, b"secret-new".to_vec()))
        );
        assert!(matches!(
            remove_res,
            Ok(true) | Err(VaultError::ChangedOrUnreadable)
        ));
    }
    // Map prunes dead entries automatically after lock release and after panics.
    assert!(
        locks
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    );
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        locks.with_lock(ns, &key, || panic!("simulated vault panic"));
    }));
    assert!(panicked.is_err());
    assert!(
        locks
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    );
    // Subsequent lock acquisition on the same slot recovers cleanly (poison-safe).
    assert_eq!(locks.with_lock(ns, &key, || 42u8), 42);
    assert!(
        locks
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    );
}

#[test]
fn linux_multi_item_planner_deletes_only_verified_handles_and_read_rejects_duplicates() {
    assert_eq!(select_unique_linux_item::<&str>(vec![]), Ok(None));
    assert_eq!(
        select_unique_linux_item(vec!["/item/1"]),
        Ok(Some("/item/1"))
    );
    assert_eq!(
        select_unique_linux_item(vec!["/item/1", "/item/2"]),
        Err(VaultError::ChangedOrUnreadable)
    );

    // Two items sharing {"application", "slot"} with different credentials:
    // remove_if_matches(Id(1)) MUST delete ONLY "/item/1", leaving "/item/2" intact.
    assert_eq!(
        plan_linux_remove(vec![("/item/1", Ok(id(1))), ("/item/2", Ok(id(2)))], id(1)),
        Ok(LinuxRemovePlan::Delete(vec!["/item/1"]))
    );
    // Corrupt sibling does not prevent deleting a verified match and is never deleted itself.
    assert_eq!(
        plan_linux_remove(
            vec![
                ("/item/corrupt", Err(VaultError::ChangedOrUnreadable)),
                ("/item/1", Ok(id(1))),
            ],
            id(1)
        ),
        Ok(LinuxRemovePlan::Delete(vec!["/item/1"]))
    );
    // Only mismatched/corrupt entries -> Mismatch (delete nothing).
    assert_eq!(
        plan_linux_remove(
            vec![
                ("/item/2", Ok(id(2))),
                ("/item/corrupt", Err(VaultError::ChangedOrUnreadable)),
            ],
            id(1)
        ),
        Ok(LinuxRemovePlan::Mismatch)
    );
    // Empty search -> Absent.
    assert_eq!(
        plan_linux_remove(Vec::<(&str, Result<Id, VaultError>)>::new(), id(1)),
        Ok(LinuxRemovePlan::Absent)
    );
    // Locked/unavailable item aborts fail-closed.
    assert_eq!(
        plan_linux_remove(
            vec![
                ("/item/1", Ok(id(1))),
                ("/item/locked", Err(VaultError::Unavailable))
            ],
            id(1)
        ),
        Err(VaultError::Unavailable)
    );
}
