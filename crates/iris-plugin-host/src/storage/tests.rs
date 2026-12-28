use super::*;
use crate::actor::{Executor, Operation, TaskContext};
use crate::instance::next_id;
use crate::network::{NetworkGrant, TransportKind};
use iris_api::v2::{
    Capability, NetworkDeclaration, Role,
    task::{CredentialBucket, Task},
};
use std::{collections::BTreeSet, sync::Arc};
const DIGEST: [u8; 32] = [7; 32];
const OWNER: &str = "0123456789abcdef0123456789abcdef";
struct Fixture {
    root: PathBuf,
    storage: Arc<Storage>,
    grant: NetworkGrant,
    executor: StorageExecutor,
    ledger: Ledger,
    vault: CredentialVault,
}
impl Fixture {
    fn new(capabilities: BTreeSet<Capability>) -> Self {
        let root = std::env::temp_dir().join(format!(
            "iris-v2-store-{}-{}",
            std::process::id(),
            next_id().unwrap()
        ));
        let ledger = Ledger::default();
        let vault = CredentialVault::in_memory();
        let storage = Arc::new(
            Storage::new(root.clone(), OWNER.into(), vault.clone(), ledger.clone()).unwrap(),
        );
        let grant = NetworkGrant::new(
            OWNER.into(),
            capabilities.clone(),
            NetworkDeclaration::default(),
            &ledger,
        )
        .unwrap();
        let executor = StorageExecutor::new(storage.clone(), grant.clone(), capabilities).unwrap();
        Self {
            root,
            storage,
            grant,
            executor,
            ledger,
            vault,
        }
    }
    fn staged(&self) -> Storage {
        Storage::new_with_staging(
            self.root.clone(),
            OWNER.into(),
            DIGEST,
            self.vault.clone(),
            self.ledger.clone(),
            true,
        )
        .unwrap()
    }
    fn context(&self) -> TaskContext {
        TaskContext {
            window: Some(Id(1)),
            ..TaskContext::test_control(1, OWNER, &self.ledger)
        }
    }
    fn run(&self, task: Task) -> Result<serde_json::Value, ErrorCode> {
        let Operation::Blocking(work) =
            self.executor
                .prepare(task, &BTreeMap::new(), self.context())?
        else {
            panic!("storage must run on worker");
        };
        work().map(|value| value.value)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.executor.stop();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn state_updates_merge_latest_revision_and_reject_corruption_without_overwrite() {
    let f = Fixture::new(BTreeSet::new());
    let baseline = f.ledger.used(None, Resource::HostBytes);
    let peer = Arc::new(
        Storage::new(
            f.root.clone(),
            OWNER.into(),
            f.vault.clone(),
            f.ledger.clone(),
        )
        .unwrap(),
    );
    let barrier = Arc::new(std::sync::Barrier::new(2));
    std::thread::scope(|scope| {
        for (store, key) in [(f.storage.clone(), "left"), (peer.clone(), "right")] {
            let barrier = barrier.clone();
            scope.spawn(move || {
                barrier.wait();
                store
                    .write_state(key, Some(key), &HttpCancel::default())
                    .unwrap();
            });
        }
    });
    let (value, revision) = peer.read_state("left", &HttpCancel::default()).unwrap();
    assert_eq!(value.as_deref(), Some("left"));
    assert_eq!(revision, Id(2));
    assert_eq!(
        peer.read_state("right", &HttpCancel::default())
            .unwrap()
            .0
            .as_deref(),
        Some("right")
    );
    let bytes = std::fs::read(&f.storage.files.path).unwrap();
    let cancel = HttpCancel::default();
    cancel.cancel();
    assert_eq!(
        peer.write_state("right", None, &cancel),
        Err(ErrorCode::Cancelled)
    );
    assert_eq!(std::fs::read(&f.storage.files.path).unwrap(), bytes);
    std::fs::write(&f.storage.files.path, b"corrupt").unwrap();
    assert!(
        peer.write_state("left", Some("lost"), &HttpCancel::default())
            .is_err()
    );
    assert_eq!(std::fs::read(&f.storage.files.path).unwrap(), b"corrupt");
    let mut wrong: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    wrong["installation"] = serde_json::json!("ffffffffffffffffffffffffffffffff");
    std::fs::write(&f.storage.files.path, serde_json::to_vec(&wrong).unwrap()).unwrap();
    assert!(peer.read_state("left", &HttpCancel::default()).is_err());
    assert_eq!(f.ledger.used(None, Resource::HostBytes), baseline);
}

#[test]
fn state_limit_failures_preserve_prior_record_and_serialized_values_are_readable() {
    let f = Fixture::new(BTreeSet::new());
    let text = "x".repeat(VALUE_BYTES);
    let max_chunks = STATE_BYTES / VALUE_BYTES;
    for i in 0..max_chunks {
        f.storage
            .write_state(&format!("key.{i}"), Some(&text), &HttpCancel::default())
            .unwrap();
    }
    let bytes = std::fs::read(&f.storage.files.path).unwrap();
    assert_eq!(
        f.storage
            .write_state("overflow", Some(&text), &HttpCancel::default()),
        Err(ErrorCode::QuotaExceeded)
    );
    assert_eq!(std::fs::read(&f.storage.files.path).unwrap(), bytes);
    assert_eq!(
        f.storage.write_state(
            "escaped",
            Some(&"\u{0001}".repeat(20000)),
            &HttpCancel::default()
        ),
        Err(ErrorCode::QuotaExceeded)
    );
    let result = f
        .run(Task::StateRead {
            key: "key.0".into(),
        })
        .unwrap();
    assert_eq!(result["store_value"], text);
    assert!(iris_core::bounded_json::encode(&result, iris_api::v2::MESSAGE_LIMIT - 1024).is_ok());
}

#[test]
fn staged_edits_and_recovery_require_the_same_confirmed_contents() {
    let f = Fixture::new(BTreeSet::new());
    let cancel = HttpCancel::default();
    f.storage
        .write_state("mode", Some("before"), &cancel)
        .unwrap();
    let candidate = f.staged();
    let path = &candidate.files.path;
    let original = std::fs::read_to_string(path).unwrap();
    let changed = original.replace("before", "edited");
    assert_ne!(original, changed);
    let replace = |contents: &str| {
        let other = f.root.join("other.json");
        std::fs::write(&other, contents).unwrap();
        std::fs::rename(&other, path).unwrap();
    };

    replace(&changed);
    assert_eq!(
        candidate.write_state("init", Some("first"), &cancel),
        Err(ErrorCode::StaleHandle)
    );
    assert!(!candidate.files.staged.exists());
    replace(&original);
    candidate
        .write_state("init", Some("first"), &cancel)
        .unwrap();
    candidate.verify_staged().unwrap();
    let staged = std::fs::read(&candidate.files.staged).unwrap();
    replace(&changed);
    assert_eq!(
        candidate.write_state("init", None, &cancel),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(candidate.verify_staged(), Err(ErrorCode::StaleHandle));
    assert_eq!(candidate.commit_staged(), Err(ErrorCode::StaleHandle));
    assert!(candidate.is_staged());
    let recover = || Storage::recover_staged_file(&f.root, OWNER, DIGEST, true);
    assert_eq!(recover(), Err(ErrorCode::StaleHandle));
    assert_eq!(std::fs::read_to_string(path).unwrap(), changed);
    assert_eq!(std::fs::read(&candidate.files.staged).unwrap(), staged);

    replace(&original);
    recover().unwrap();
    assert!(!candidate.files.staged.exists());
    assert_eq!(
        f.storage.read_state("init", &cancel).unwrap(),
        (Some("first".into()), Id(2))
    );
}

#[test]
fn a_missing_file_proof_can_only_create_state() {
    for existing in [false, true] {
        let f = Fixture::new(BTreeSet::new());
        let cancel = HttpCancel::default();
        if existing {
            f.storage
                .write_state("mode", Some("original"), &cancel)
                .unwrap();
        }
        let candidate = f.staged();
        candidate
            .write_state("mode", Some("updated"), &cancel)
            .unwrap();
        let path = &candidate.files.staged;
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        value.as_object_mut().unwrap().remove("base_file");
        let raw = serde_json::to_vec(&value).unwrap();
        std::fs::write(path, &raw).unwrap();

        let result = Storage::recover_staged_file(&f.root, OWNER, DIGEST, true);
        if existing {
            assert_eq!(result, Err(ErrorCode::StaleHandle));
            assert_eq!(std::fs::read(path).unwrap(), raw);
            assert_eq!(
                f.storage.read_state("mode", &cancel).unwrap(),
                (Some("original".into()), Id(1))
            );
        } else {
            result.unwrap();
            assert!(!path.exists());
            assert_eq!(
                f.storage.read_state("mode", &cancel).unwrap(),
                (Some("updated".into()), Id(1))
            );
        }
    }
}

#[test]
fn a_previous_init_cannot_adopt_another_base_for_the_same_digest() {
    let f = Fixture::new(BTreeSet::new());
    let cancel = HttpCancel::default();
    let previous = f.staged();
    f.storage
        .write_state("mode", Some("original"), &cancel)
        .unwrap();
    let current = f.staged();
    current
        .write_state("mode", Some("current"), &cancel)
        .unwrap();
    assert_eq!(
        previous.write_state("mode", None, &cancel),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(previous.verify_staged(), Err(ErrorCode::StaleHandle));
    assert_eq!(previous.commit_staged(), Err(ErrorCode::StaleHandle));
    current.commit_staged().unwrap();
    assert_eq!(
        f.storage.read_state("mode", &cancel).unwrap(),
        (Some("current".into()), Id(2))
    );
}

#[test]
fn staged_state_enforces_inner_limit_independently_of_its_envelope() {
    let f = Fixture::new(BTreeSet::new());
    let mut record = Record {
        schema: 1,
        installation: OWNER.into(),
        revision: Id(1),
        entries: (0..STATE_BYTES / VALUE_BYTES)
            .map(|i| (format!("key.{i}"), "x".repeat(VALUE_BYTES)))
            .collect(),
    };
    let original = serde_json::to_vec(&record).unwrap();
    std::fs::create_dir_all(&f.root).unwrap();
    std::fs::write(&f.storage.files.path, &original).unwrap();
    let candidate = f.staged();
    let cancel = HttpCancel::default();
    record.revision = Id(2);
    record.entries.insert("pad".into(), String::new());
    let mut pad = "y".repeat(STATE_BYTES - serde_json::to_vec(&record).unwrap().len());
    assert_eq!(candidate.write_state("pad", Some(&pad), &cancel), Ok(Id(2)));
    let full = std::fs::read(&candidate.files.staged).unwrap();
    assert!(full.len() > STATE_BYTES && full.len() < STAGED_STATE_BYTES);
    candidate.verify_staged().unwrap();
    pad.push('z');
    assert_eq!(
        candidate.write_state("pad", Some(&pad), &cancel),
        Err(ErrorCode::QuotaExceeded)
    );
    assert_eq!(std::fs::read(&candidate.files.staged).unwrap(), full);
    assert_eq!(std::fs::read(&f.storage.files.path).unwrap(), original);

    let mut invalid: StagedRecord = serde_json::from_slice(&full).unwrap();
    invalid.record.entries.insert("pad".into(), pad);
    let oversized = serde_json::to_vec(&invalid).unwrap();
    assert_eq!(oversized.len(), full.len() + 1);
    std::fs::write(&candidate.files.staged, &oversized).unwrap();
    assert_eq!(
        candidate.read_state("pad", &cancel),
        Err(ErrorCode::QuotaExceeded)
    );
    assert_eq!(
        candidate.list_state(None, &cancel),
        Err(ErrorCode::QuotaExceeded)
    );
    assert_eq!(
        candidate.write_state("pad", None, &cancel),
        Err(ErrorCode::QuotaExceeded)
    );
    assert_eq!(candidate.verify_staged(), Err(ErrorCode::QuotaExceeded));
    assert_eq!(candidate.commit_staged(), Err(ErrorCode::QuotaExceeded));
    assert_eq!(
        Storage::recover_staged_file(&f.root, OWNER, DIGEST, true),
        Err(ErrorCode::QuotaExceeded)
    );
    assert_eq!(std::fs::read(&candidate.files.staged).unwrap(), oversized);
    assert_eq!(std::fs::read(&f.storage.files.path).unwrap(), original);

    std::fs::write(&candidate.files.staged, &full).unwrap();
    candidate.commit_staged().unwrap();
    assert_eq!(
        std::fs::read(&f.storage.files.path).unwrap().len(),
        STATE_BYTES
    );
}

#[test]
fn staged_commit_includes_writes_after_verification_and_switches_destination() {
    let f = Fixture::new(BTreeSet::new());
    let candidate = f.staged();
    let cancel = HttpCancel::default();
    candidate
        .write_state("key", Some("first"), &cancel)
        .unwrap();
    candidate.verify_staged().unwrap();
    candidate.write_state("key", Some("last"), &cancel).unwrap();
    assert!(!f.storage.files.path.exists());
    candidate.commit_staged().unwrap();
    assert_eq!(
        f.storage.read_state("key", &cancel).unwrap(),
        (Some("last".into()), Id(2))
    );
    assert_eq!(candidate.write_state("key", None, &cancel), Ok(Id(3)));
    assert_eq!(f.storage.read_state("key", &cancel).unwrap(), (None, Id(3)));
    assert!(!candidate.files.staged.exists());
}

#[test]
fn state_list_filters_by_prefix_truncates_at_wire_budget_and_survives_media_switch() {
    let f = Fixture::new(BTreeSet::new());
    for key in ["alpha.1", "alpha.2", "beta.1"] {
        f.run(Task::StateWrite {
            key: key.into(),
            value: Some("ok".into()),
        })
        .unwrap();
    }
    let all = f.run(Task::StateList { prefix: None }).unwrap();
    assert_eq!(
        all["keys"],
        serde_json::json!(["alpha.1", "alpha.2", "beta.1"])
    );
    assert_eq!(all["truncated"], false);

    let prefixed = f
        .run(Task::StateList {
            prefix: Some("alpha.".into()),
        })
        .unwrap();
    assert_eq!(prefixed["keys"], serde_json::json!(["alpha.1", "alpha.2"]));
    assert_eq!(prefixed["truncated"], false);

    assert_eq!(
        f.run(Task::StateList {
            prefix: Some("bad..prefix".into()),
        }),
        Err(ErrorCode::InvalidArgument)
    );
    assert_eq!(
        f.run(Task::StateList {
            prefix: Some("bad/prefix".into()),
        }),
        Err(ErrorCode::InvalidArgument)
    );

    // Media-only generation advance keeps in-flight storage tasks alive; context change cancels.
    let gen0 = crate::scope::test_generation(1, 0, 1);
    let gen_next_media = crate::scope::test_generation(2, 0, 1);
    let gen_next_ctx = crate::scope::test_generation(2, 0, 2);
    f.executor.window_changed(Id(1), Some(gen0));
    let mut ctx = f.context();
    ctx.generation = gen0;
    let Operation::Blocking(work_media_switch) = f
        .executor
        .prepare(
            Task::StateRead {
                key: "alpha.1".into(),
            },
            &BTreeMap::new(),
            ctx,
        )
        .unwrap()
    else {
        panic!();
    };
    f.executor.window_changed(Id(1), Some(gen_next_media));
    assert_eq!(work_media_switch().unwrap().value["store_value"], "ok");

    let mut ctx2 = f.context();
    ctx2.generation = gen_next_media;
    let Operation::Blocking(work_ctx_switch) = f
        .executor
        .prepare(
            Task::StateRead {
                key: "alpha.1".into(),
            },
            &BTreeMap::new(),
            ctx2,
        )
        .unwrap()
    else {
        panic!();
    };
    f.executor.window_changed(Id(1), Some(gen_next_ctx));
    assert!(matches!(work_ctx_switch(), Err(ErrorCode::Cancelled)));

    // 512 max-length valid keys (64 bytes under `iris_api::is_valid_id`) list cleanly within
    // MESSAGE_LIMIT, and a tight wire budget truncates deterministically with `truncated = true`.
    let big = Fixture::new(BTreeSet::new());
    let pad = "k".repeat(60);
    for i in 0..512 {
        big.storage
            .write_state(&format!("{pad}.{i:03}"), Some("v"), &HttpCancel::default())
            .unwrap();
    }
    let listed = big.run(Task::StateList { prefix: None }).unwrap();
    assert_eq!(listed["truncated"], false);
    let keys = listed["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 512);
    assert!(iris_core::bounded_json::encode(&listed, iris_api::v2::MESSAGE_LIMIT - 1024).is_ok());

    let (bounded_keys, truncated) = big
        .storage
        .list_state_with_budget(None, 256, &HttpCancel::default())
        .unwrap();
    assert!(truncated);
    assert!(!bounded_keys.is_empty() && bounded_keys.len() < 512);
}

#[test]
fn credential_buckets_and_installation_identity_never_alias() {
    let f = Fixture::new(BTreeSet::from([
        Capability::MediaSource,
        Capability::NetHttp,
    ]));
    let origin = f
        .grant
        .confirm_origin(
            "https://example.com",
            TransportKind::Http,
            &["93.184.216.34".parse().unwrap()],
        )
        .unwrap();
    let other = f
        .grant
        .confirm_origin(
            "https://example.org",
            TransportKind::Http,
            &["93.184.216.34".parse().unwrap()],
        )
        .unwrap();
    let bucket = CredentialBucket::Origin {
        origin_grant: origin,
    };
    f.run(Task::SecretWrite {
        bucket: bucket.clone(),
        key: "token".into(),
        value: Some("private-token".into()),
    })
    .unwrap();
    assert!(
        !f.storage.files.path.exists(),
        "secrets must never enter the state database"
    );
    for empty in [
        CredentialBucket::Plugin,
        CredentialBucket::Origin {
            origin_grant: other,
        },
    ] {
        assert!(
            f.run(Task::SecretRead {
                bucket: empty,
                key: "token".into()
            })
            .unwrap()["store_value"]
                .is_null()
        );
    }
    assert_eq!(
        f.run(Task::SecretRead {
            bucket: bucket.clone(),
            key: "token".into()
        })
        .unwrap()["store_value"],
        "private-token"
    );
    // A different host grant for the same canonical Origin reaches the same
    // bucket; a different installation never reaches this vault scope.
    let same = f
        .grant
        .confirm_origin(
            "https://EXAMPLE.com:443",
            TransportKind::Http,
            &["93.184.216.34".parse().unwrap()],
        )
        .unwrap();
    assert_eq!(
        f.run(Task::SecretRead {
            bucket: CredentialBucket::Origin { origin_grant: same },
            key: "token".into()
        })
        .unwrap()["store_value"],
        "private-token"
    );
    let canonical = f.grant.confirmed_origin(same).unwrap().display();
    let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
    let hash = digest
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let key = format!("o.{hash}.token");
    assert_eq!(
        f.vault
            .try_get_secret(&f.storage.scope(), &key)
            .unwrap()
            .as_deref(),
        Some("private-token")
    );
    let replacement = Storage::new(
        f.root.clone(),
        "ffffffffffffffffffffffffffffffff".into(),
        f.vault.clone(),
        f.ledger.clone(),
    )
    .unwrap();
    assert!(
        f.vault
            .try_get_secret(&replacement.scope(), &key)
            .unwrap()
            .is_none()
    );
    // Reconfirmation already retired the old handle, while retaining the
    // canonical credential bucket behind the new live grant.
    assert_eq!(f.grant.revoke_origin(origin), Err(ErrorCode::StaleHandle));
    f.grant.revoke_origin(same).unwrap();
    assert_eq!(
        f.run(Task::SecretRead {
            bucket,
            key: "token".into()
        }),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(
        f.run(Task::SecretRead {
            bucket: CredentialBucket::Origin { origin_grant: same },
            key: "token".into(),
        }),
        Err(ErrorCode::StaleHandle)
    );
    let denied = Fixture::new(BTreeSet::new());
    assert_eq!(
        denied.run(Task::SecretRead {
            bucket: CredentialBucket::Plugin,
            key: "token".into()
        }),
        Err(ErrorCode::Denied)
    );
}

#[test]
fn queued_storage_work_holds_capacity_and_cancel_does_not_write() {
    let f = Fixture::new(BTreeSet::new());
    let baseline = f.ledger.used(None, Resource::HostBytes);
    let task = Task::StateWrite {
        key: "pending".into(),
        value: Some("must-not-commit".into()),
    };
    let Operation::Blocking(work) = f
        .executor
        .prepare(task.clone(), &BTreeMap::new(), f.context())
        .unwrap()
    else {
        panic!();
    };
    assert!(!f.executor.is_quiescent());
    assert_eq!(
        f.ledger.used(None, Resource::HostBytes),
        baseline + (2 << 20)
    );
    let queued: Vec<_> = (0..7)
        .map(|_| {
            f.executor
                .prepare(task.clone(), &BTreeMap::new(), f.context())
                .unwrap()
        })
        .collect();
    assert!(matches!(
        f.executor
            .prepare(task.clone(), &BTreeMap::new(), f.context()),
        Err(ErrorCode::Backpressure)
    ));
    f.executor.stop();
    assert!(!f.executor.is_quiescent());
    assert!(matches!(work(), Err(ErrorCode::Cancelled)));
    for operation in queued {
        let Operation::Blocking(work) = operation else {
            panic!()
        };
        assert!(matches!(work(), Err(ErrorCode::Cancelled)));
    }
    assert!(!f.storage.files.path.exists());
    assert!(f.executor.is_quiescent());
    assert_eq!(f.ledger.used(None, Resource::HostBytes), baseline);
    let mut context = f.context();
    context.role = Role::Stream;
    assert!(matches!(
        f.executor.prepare(task, &BTreeMap::new(), context),
        Err(ErrorCode::Denied)
    ));
}

#[test]
fn state_value_wire_budget_matches_serde_json_exactly() {
    for b in 0u8..=0x7F {
        let bytes = [b];
        let s = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(
            crate::json_len(s, usize::MAX).unwrap(),
            serde_json::to_vec(s).unwrap().len(),
            "mismatch for ASCII byte 0x{b:02x}"
        );
    }
    for sample in [
        "",
        "plain ascii 123",
        "quotes \" and backslash \\ and \n\r\t\u{0008}\u{000c}",
        "\u{0000}\u{0001}\u{001f}\u{007f}",
        "中文日本語🎬🚀",
        "mixed \"中文\"\t\u{000b}\\end",
    ] {
        assert_eq!(
            crate::json_len(sample, usize::MAX).unwrap(),
            serde_json::to_vec(sample).unwrap().len(),
            "mismatch for sample {sample:?}"
        );
    }
    let limit = iris_api::v2::MESSAGE_LIMIT - 4096;
    let mut value = "\u{0001}".repeat((limit - 2) / 6);
    value.push_str(&"x".repeat((limit - 2) % 6));
    assert_eq!(serde_json::to_vec(&value).unwrap().len(), limit);
    assert_eq!(validate_entry("a", Some(&value), VALUE_BYTES), Ok(()));
    value.push('x');
    assert_eq!(
        validate_entry("a", Some(&value), VALUE_BYTES),
        Err(ErrorCode::QuotaExceeded)
    );
}

#[cfg(unix)]
#[test]
fn linked_state_is_never_read_or_replaced_as_missing() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new(BTreeSet::new());
    let cancel = HttpCancel::default();
    f.storage
        .write_state("key", Some("value"), &cancel)
        .unwrap();
    let original = f.root.join("original");
    std::fs::rename(&f.storage.files.path, &original).unwrap();
    symlink(&original, &f.storage.files.path).unwrap();
    assert_eq!(
        f.storage.read_state("key", &cancel),
        Err(ErrorCode::IoError)
    );
    std::fs::remove_file(&original).unwrap();
    assert_eq!(
        f.storage.write_state("key", None, &cancel),
        Err(ErrorCode::IoError)
    );
    assert!(f.storage.files.path.is_symlink());
    std::fs::remove_file(&f.storage.files.path).unwrap();

    let candidate = f.staged();
    symlink(&original, &candidate.files.staged).unwrap();
    assert_eq!(candidate.verify_staged(), Err(ErrorCode::IoError));
    assert_eq!(candidate.commit_staged(), Err(ErrorCode::IoError));
    assert_eq!(
        candidate.write_state("key", None, &cancel),
        Err(ErrorCode::IoError)
    );
    assert!(candidate.files.staged.is_symlink());
    assert!(!candidate.files.path.exists());
}

#[test]
fn storage_executor_enforces_window_cap_stopped_and_global_context_cancel() {
    let f = Fixture::new(BTreeSet::new());
    f.run(Task::StateWrite {
        key: "k".into(),
        value: Some("v".into()),
    })
    .unwrap();

    // Global task cancels on global context advance.
    let gen0 = crate::scope::test_generation(1, 0, 1);
    let gen_next_ctx = crate::scope::test_generation(1, 0, 2);
    f.executor.generation_changed(gen0);
    let mut global_ctx = f.context();
    global_ctx.window = None;
    global_ctx.generation = gen0;
    let Operation::Blocking(work_global) = f
        .executor
        .prepare(
            Task::StateRead { key: "k".into() },
            &BTreeMap::new(),
            global_ctx,
        )
        .unwrap()
    else {
        panic!("expected blocking storage task");
    };
    f.executor.generation_changed(gen_next_ctx);
    assert!(matches!(work_global(), Err(ErrorCode::Cancelled)));

    // Enforces MAX_PLUGIN_WINDOWS cap via window_changed.
    for i in 1..=crate::MAX_PLUGIN_WINDOWS as u64 {
        f.executor.window_changed(Id(i), Some(gen0));
    }
    let overflow_win = Id(crate::MAX_PLUGIN_WINDOWS as u64 + 1);
    f.executor.window_changed(overflow_win, Some(gen0));
    let mut over_ctx = f.context();
    over_ctx.window = Some(overflow_win);
    over_ctx.generation = gen0;
    assert_eq!(
        f.executor
            .prepare(
                Task::StateRead { key: "k".into() },
                &BTreeMap::new(),
                over_ctx
            )
            .err(),
        Some(ErrorCode::QuotaExceeded)
    );

    // After stop(), window_changed is a no-op and prepare fails with Cancelled.
    f.executor.stop();
    f.executor.window_changed(Id(99), Some(gen0));
    let mut post_stop_ctx = f.context();
    post_stop_ctx.window = Some(Id(99));
    post_stop_ctx.generation = gen0;
    assert_eq!(
        f.executor
            .prepare(
                Task::StateRead { key: "k".into() },
                &BTreeMap::new(),
                post_stop_ctx
            )
            .err(),
        Some(ErrorCode::Cancelled)
    );
}
