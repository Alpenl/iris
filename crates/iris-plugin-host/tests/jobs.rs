#[path = "jobs/fixture.rs"]
mod fixture;

use fixture::*;
use iris_api::v2::{Capability, DeliveryOutcome};
use iris_base::text::hex_encode;
use iris_core::ProfileMode;
use iris_plugin_host::{
    grants::Requester,
    install::InstallStore,
    jobs::{
        Counts, Dispatch, Error, Host, Jobs, Journal, Persistence, Pressure, Priority, Visibility,
    },
    manifest::ManifestIndex,
    session::Session,
};

#[test]
fn a_matching_manifest_cannot_substitute_for_an_installed_registration() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.current");
    let original = fx
        .host()
        .store
        .current(owner.id(), &fx.trust)
        .unwrap()
        .unwrap();
    let model = Sample::new(LOUD);
    let mut queue = jobs();
    let mut index = ManifestIndex::default();
    let inert = index.register(original.manifest_bytes()).unwrap();
    let plain = Host {
        index: &index,
        ..fx.host()
    };
    assert_eq!(
        queue.install(&plain, &inert, model.approval(), "CC0", model.bytes()),
        Err(Error::Denied)
    );
    // Both ZIPs are valid in isolation. The second local authority approved
    // a package with the same declaration and different executable bytes.
    let mut other = Fixture::new();
    other.register_with_wasm(owner.id(), b"\0asm\x01\0\0\0\0\x02\x01x");
    let changed = other
        .host()
        .store
        .current(owner.id(), &other.trust)
        .unwrap()
        .unwrap();
    assert_eq!(changed.manifest_bytes(), original.manifest_bytes());
    assert_ne!(changed.sha256(), original.sha256());
    let swapped = Host {
        index: &fx.index,
        ..other.host()
    };
    assert_eq!(
        queue.install(&swapped, &owner, model.approval(), "CC0", model.bytes()),
        Err(Error::Denied)
    );
    fx.host().store.set_pinned(&original, true).unwrap();
    assert_eq!(
        queue.install(&fx.host(), &owner, model.approval(), "CC0", model.bytes()),
        Err(Error::Denied)
    );
    assert_eq!(queue.bytes_in_use(), 0);
    assert!(fx.index.remove(&owner));
    let current = fx
        .host()
        .store
        .current(owner.id(), &fx.trust)
        .unwrap()
        .unwrap();
    let fresh = fx.index.register_installed(&current).unwrap();
    model.install(&fx, &mut queue, &fresh);
    assert_eq!(queue.bytes_in_use(), LOUD.len() + 12);

    // Keep the same store, registration and selection record. Replacing only
    // the retained archive must block a subsequent start with a fresh grant.
    let audio = Sample::audio(100, 1);
    let start = |queue: &mut Jobs| {
        let request = audio.request(&fresh, 7);
        let mut session = fx.authorize(&request);
        queue.start(&fx.host(), &mut session, request, Persistence::Temporary)
    };
    start(&mut queue).unwrap();
    assert!(queue.cancel(7));
    let retained = fx
        .temp
        .join("plugins")
        .join(hex_encode(&current.sha256()))
        .join("package.irisplugin");
    std::fs::write(retained, changed.archive_bytes()).unwrap();
    assert_eq!(start(&mut queue), Err(Error::Denied));
    assert_eq!(queue.bytes_in_use(), LOUD.len() + 12);
}

#[test]
fn finishing_local_counts_rechecks_the_retained_archive_after_the_last_slice() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.delayed");
    let mut queue = jobs();
    Sample::new(LOUD).install(&fx, &mut queue, &owner);
    let pcm = Sample::audio(-200, 1);
    let request = pcm.request(&owner, 9);
    let mut session = fx.authorize(&request);
    queue
        .start(&fx.host(), &mut session, request, Persistence::Temporary)
        .unwrap();
    assert_eq!(
        queue
            .advance(&fx.host(), Pressure::Idle)
            .unwrap()
            .unwrap()
            .frames,
        1
    );
    let installed = fx.host().store.selected(owner.id()).unwrap().unwrap();
    let retained = fx
        .temp
        .join("plugins")
        .join(hex_encode(&installed.sha256()))
        .join("package.irisplugin");
    std::fs::write(retained, b"unavailable").unwrap();
    assert_eq!(
        queue.finish(&fx.host(), 9, &mut session, SCOPE, None),
        Err(Error::Denied)
    );
    assert!(queue.cancel(9));
}

struct SwapOnCommit {
    records: Records,
    retained: std::path::PathBuf,
}
impl Journal for SwapOnCommit {
    fn load(&self, profile: u64, id: u64) -> Result<Option<(u64, Vec<u8>)>, Error> {
        self.records.load(profile, id)
    }

    fn commit(
        &mut self,
        profile: u64,
        id: u64,
        expected: Option<u64>,
        value: &[u8],
    ) -> Result<u64, Error> {
        let rev = self.records.commit(profile, id, expected, value)?;
        std::fs::write(&self.retained, b"changed after review").unwrap();
        Ok(rev)
    }
}

#[test]
fn changing_the_package_during_checkpoint_open_cannot_start_or_resume_inference() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.open");
    let mut queue = jobs();
    Sample::new(LOUD).install(&fx, &mut queue, &owner);
    let installed = fx.host().store.selected(owner.id()).unwrap().unwrap();
    let retained = fx
        .temp
        .join("plugins")
        .join(hex_encode(&installed.sha256()))
        .join("package.irisplugin");
    let original = std::fs::read(&retained).unwrap();
    let mut journal = SwapOnCommit {
        records: Records::default(),
        retained,
    };
    let audio = Sample::audio(120, 1);
    for revision in 1..=2 {
        let request = audio.request(&owner, 6);
        let mut source = fx.authorize(&request);
        let persistence = if revision == 1 {
            Persistence::Create {
                journal: &mut journal,
                recipient: None,
            }
        } else {
            Persistence::Resume {
                journal: &mut journal,
                recipient: None,
            }
        };
        let result = queue.start(&fx.host(), &mut source, request, persistence);
        let progress = queue.advance(&fx.host(), Pressure::Idle);
        assert_eq!((result, progress), (Err(Error::Denied), Ok(None)));
        assert!(queue.control(6).is_none());
        assert_eq!(queue.bytes_in_use(), LOUD.len() + 12);
        assert_eq!(journal.records.rows[&(1, 6)].0, revision);
        assert_eq!(
            queue
                .local_checkpoint(&journal, 6)
                .unwrap()
                .progress()
                .frames,
            0
        );
        std::fs::write(&journal.retained, &original).unwrap();
    }
    // Restoring the verified bytes cannot restart the old invocation.
    assert_eq!(queue.advance(&fx.host(), Pressure::Idle), Ok(None));
    let request = audio.request(&owner, 6);
    let mut source = fx.authorize(&request);
    queue
        .start(
            &fx.host(),
            &mut source,
            request,
            Persistence::Resume {
                journal: &mut journal.records,
                recipient: None,
            },
        )
        .unwrap();
    assert_eq!(
        queue
            .advance(&fx.host(), Pressure::Idle)
            .unwrap()
            .unwrap()
            .frames,
        1
    );
}

#[test]
fn a_completed_local_checkpoint_cannot_release_counts_to_a_replaced_package_or_run_twice() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.local");
    let mut queue = jobs();
    Sample::new(LOUD).install(&fx, &mut queue, &owner);
    let audio = Sample::audio(120, 1);
    let request = audio.request(&owner, 6);
    let mut source = fx.authorize(&request);
    let mut records = Records::default();
    queue
        .start(
            &fx.host(),
            &mut source,
            request,
            Persistence::Create {
                journal: &mut records,
                recipient: None,
            },
        )
        .unwrap();
    queue.advance(&fx.host(), Pressure::Idle).unwrap().unwrap();
    let selected = fx.host().store.selected(owner.id()).unwrap().unwrap();
    let retained = fx
        .temp
        .join("plugins")
        .join(hex_encode(&selected.sha256()))
        .join("package.irisplugin");
    let mut journal = SwapOnCommit { records, retained };
    assert_eq!(
        queue.finish(&fx.host(), 6, &mut source, SCOPE, Some(&mut journal)),
        Err(Error::Denied)
    );
    assert_eq!(queue.local_checkpoint(&journal, 6), Err(Error::Closed));
    assert_eq!(
        queue.finish(&fx.host(), 6, &mut source, SCOPE, Some(&mut journal)),
        Err(Error::Changed)
    );
    assert_eq!(journal.records.rows[&(1, 6)].0, 2);
}

#[test]
fn changed_package_blocks_checkpoint_review_and_delivery_even_during_the_final_commit() {
    for during_commit in [false, true] {
        let mut fx = Fixture::new();
        let owner = fx.register("sample.changed");
        let mut queue = jobs();
        Sample::new(LOUD).install(&fx, &mut queue, &owner);
        let audio = Sample::audio(120, 1);
        let request = audio.request(&owner, 6);
        let mut source = fx.authorize(&request);
        let mut records = Records::default();
        queue
            .start(
                &fx.host(),
                &mut source,
                request,
                Persistence::Create {
                    journal: &mut records,
                    recipient: Some(17),
                },
            )
            .unwrap();
        queue.advance(&fx.host(), Pressure::Idle).unwrap().unwrap();
        let review = queue.review(&fx.host(), 6, &source, SCOPE).unwrap();
        let mut outbound = Session::enabled(owner.clone(), SCOPE);
        for grant in review.grants() {
            outbound
                .grant(&fx.index, Requester::User, grant, expires())
                .unwrap();
        }
        let selected = fx.host().store.selected(owner.id()).unwrap().unwrap();
        let retained = fx
            .temp
            .join("plugins")
            .join(hex_encode(&selected.sha256()))
            .join("package.irisplugin");
        if !during_commit {
            std::fs::write(&retained, b"changed before checkpoint").unwrap();
            assert_eq!(
                queue.checkpoint(&fx.host(), 6, &mut records),
                Err(Error::Denied)
            );
            assert!(matches!(
                queue.review(&fx.host(), 6, &source, SCOPE),
                Err(Error::Denied)
            ));
        }
        let mut journal = SwapOnCommit { records, retained };
        let result = queue.send(
            &fx.host(),
            Dispatch {
                source: &mut source,
                outbound: &mut outbound,
                scope: SCOPE,
                journal: &mut journal,
            },
            review,
            |_, _| panic!("a stale package may never reach the transport"),
        );
        if during_commit {
            assert_eq!(result, Ok(DeliveryOutcome::Rejected));
        } else {
            assert_eq!(result, Err(Error::Denied));
            assert_eq!(journal.records.rows[&(1, 6)].0, 1);
        }
    }
}

#[test]
fn suspending_one_inference_preserves_progress_but_no_authority_over_its_successor() {
    let mut fx = Fixture::new();
    let first = fx.register("sample.interactive");
    let other = fx.register("sample.queued");
    let mut queue = jobs();
    let model = Sample::new(LOUD);
    for owner in [&first, &other] {
        model.install(&fx, &mut queue, owner);
    }
    let pcm = Sample::audio(-200, 3);
    let begin = |q: &mut Jobs, owner, id, priority| {
        let mut req = pcm.request(owner, id);
        req.priority = priority;
        let mut session = fx.authorize(&req);
        q.start(&fx.host(), &mut session, req, Persistence::Temporary)
            .unwrap();
        session
    };
    let mut background = begin(&mut queue, &other, 2, Priority::Background);
    let mut foreground = begin(&mut queue, &first, 1, Priority::Foreground);
    let request = queue.control(1).unwrap();
    let step = |q: &mut Jobs, pressure| {
        q.advance(&fx.host(), pressure)
            .unwrap()
            .map(|p| (p.id, p.frames))
    };
    assert_eq!(step(&mut queue, Pressure::Idle), Some((1, 1)));
    request.set_paused(true);
    assert!(request.paused());
    assert_eq!(step(&mut queue, Pressure::Interactive), None);
    assert_eq!(step(&mut queue, Pressure::Playback), None);
    assert_eq!(step(&mut queue, Pressure::Idle), Some((2, 1)));
    request.set_paused(false);
    assert_eq!(step(&mut queue, Pressure::Interactive), Some((1, 2)));
    request.set_paused(true);
    foreground.revoke(Capability::ReadMediaAudio);
    assert_eq!(step(&mut queue, Pressure::Playback), None);
    assert!(request.is_cancelled());
    assert!(queue.control(1).is_none());
    let mut fresh = begin(&mut queue, &first, 1, Priority::Foreground);
    request.set_paused(true);
    request.cancel();
    assert_eq!(step(&mut queue, Pressure::Idle), Some((1, 1)));
    let cancel = queue.control(1).unwrap();
    cancel.set_paused(true);
    cancel.cancel();
    assert_eq!(step(&mut queue, Pressure::Idle), Some((2, 2)));
    assert_eq!(
        queue.finish(&fx.host(), 1, &mut fresh, SCOPE, None),
        Err(Error::Changed)
    );
    assert_eq!(step(&mut queue, Pressure::Idle), Some((2, 3)));
    let ready = queue.control(2).unwrap();
    ready.set_paused(true);
    assert_eq!(
        queue.finish(&fx.host(), 2, &mut background, SCOPE, None),
        Err(Error::Pending)
    );
    ready.set_paused(false);
    assert_eq!(
        queue.finish(&fx.host(), 2, &mut background, SCOPE, None),
        Ok(Counts {
            frames: 3,
            positive: 3
        })
    );
    assert_eq!(queue.bytes_in_use(), LOUD.len() + 12);
}

#[test]
fn identical_archive_cannot_cross_store_or_profile_lifetimes() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.scoped");
    let original = fx
        .host()
        .store
        .current(owner.id(), &fx.trust)
        .unwrap()
        .unwrap();
    let reopened = InstallStore::open(&fx.temp.join("plugins"), ProfileMode::Normal).unwrap();
    let other = Fixture::new();
    let copy = other.temp.join("copy.irisplugin");
    std::fs::write(&copy, original.archive_bytes()).unwrap();
    let destination = other.host().store;
    let review = destination.review(&copy, &fx.trust).unwrap();
    destination.install(review, &fx.trust).unwrap();

    let model = Sample::new(LOUD);
    let mut queue = jobs();
    for store in [destination, &reopened] {
        let package = store.current(owner.id(), &fx.trust).unwrap().unwrap();
        assert_eq!(package.archive_bytes(), original.archive_bytes());
        let stale = Host { store, ..fx.host() };
        assert_eq!(
            queue.install(&stale, &owner, model.approval(), "CC0", model.bytes()),
            Err(Error::Denied)
        );
    }
    assert_eq!(queue.bytes_in_use(), 0);
    // Clones of the active handle retain the very same installation identity.
    let active = fx.host().store.clone();
    let current = Host {
        store: &active,
        ..fx.host()
    };
    queue
        .install(&current, &owner, model.approval(), "CC0", model.bytes())
        .unwrap();
    assert_eq!(queue.bytes_in_use(), LOUD.len() + 12);
}

#[test]
fn public_payload_shared_private_pcm_separate_old_weights_release_after_last_consumer() {
    let mut fx = Fixture::new();
    let first = fx.register("sample.first");
    let second = fx.register("sample.second");
    let mut queue = jobs();
    let model = Sample::new(LOUD);
    model.install(&fx, &mut queue, &first);
    let size = queue.bytes_in_use();
    model.install(&fx, &mut queue, &second);
    assert_eq!(size, LOUD.len() + 12);
    assert_eq!(queue.bytes_in_use(), size);
    assert_eq!(queue.reclaimable(&first), 0);

    let soft = Sample::audio(10, 3);
    let mut loud = Sample::audio(-200, 3);
    loud.visibility = Visibility::Private;
    let mut a = fx.authorize(&soft.request(&first, 10));
    let mut b = fx.authorize(&loud.request(&second, 20));
    queue
        .start(
            &fx.host(),
            &mut a,
            soft.request(&first, 10),
            Persistence::Temporary,
        )
        .unwrap();
    queue
        .start(
            &fx.host(),
            &mut b,
            loud.request(&second, 20),
            Persistence::Temporary,
        )
        .unwrap();
    let step = |q: &mut Jobs| q.advance(&fx.host(), Pressure::Idle).unwrap().unwrap();
    assert_eq!(step(&mut queue).id, 10);
    assert_eq!(step(&mut queue).id, 20);
    assert_eq!(queue.reclaimable(&first), soft.data.len());
    assert_eq!(queue.uninstall(&first), soft.data.len());
    assert_eq!(
        queue.finish(&fx.host(), 10, &mut a, SCOPE, None),
        Err(Error::Changed)
    );

    let mut next = Sample::new(QUIET);
    next.id.revision = 2;
    next.install(&fx, &mut queue, &second);
    assert_eq!(
        queue.bytes_in_use(),
        size + QUIET.len() + 12 + loud.data.len()
    );
    assert_eq!(
        queue.install(&fx.host(), &second, model.approval(), "CC0", model.bytes()),
        Err(Error::Changed)
    );
    assert_eq!(step(&mut queue).frames, 2);
    assert_eq!(step(&mut queue).frames, 3);
    assert_eq!(
        queue.finish(&fx.host(), 20, &mut a, SCOPE, None),
        Err(Error::Denied)
    );
    assert_eq!(
        queue.finish(&fx.host(), 20, &mut b, SCOPE, None),
        Ok(Counts {
            frames: 3,
            positive: 3
        })
    );
    assert_eq!(queue.bytes_in_use(), QUIET.len() + 12);
    let mut updated = fx.authorize(&loud.request(&second, 21));
    queue
        .start(
            &fx.host(),
            &mut updated,
            loud.request(&second, 21),
            Persistence::Temporary,
        )
        .unwrap();
    for _ in 0..3 {
        step(&mut queue);
    }
    assert_eq!(
        queue
            .finish(&fx.host(), 21, &mut updated, SCOPE, None)
            .unwrap()
            .positive,
        0
    );
    assert_eq!(queue.uninstall(&second), QUIET.len() + 12);
    assert_eq!(queue.bytes_in_use(), 0);
}

#[test]
fn unreviewed_incompatible_and_over_budget_updates_cannot_replace_verified_data() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.decode");
    let model = Sample::new(LOUD);
    let mut q = Jobs::new(1, ProfileMode::Normal, LOUD.len() * 2 + 12).unwrap();
    assert!(Jobs::new(1, ProfileMode::Safe, 1024).is_err());
    assert!(Jobs::new(1, ProfileMode::Private, 1024).is_err());
    let install = |q: &mut Jobs, file: &Sample, approval, license: &str| {
        q.install(&fx.host(), &owner, approval, license, file.bytes())
    };
    let mut bad = model.approval();
    bad.sha256[0] ^= 1;
    assert_eq!(install(&mut q, &model, bad, "CC0"), Err(Error::Digest));
    assert_eq!(
        install(&mut q, &model, model.approval(), "other"),
        Err(Error::License)
    );
    let mut invalid = model.approval();
    invalid.variant = "dynamic".into();
    assert_eq!(
        install(&mut q, &model, invalid, "CC0"),
        Err(Error::Incompatible)
    );
    let script = Sample::new(b"[1,2,3,4]");
    assert_eq!(
        install(&mut q, &script, script.approval(), "CC0"),
        Err(Error::Incompatible)
    );
    assert_eq!(q.bytes_in_use(), 0);
    model.install(&fx, &mut q, &owner);
    let mut next = Sample::new(QUIET);
    next.id.revision = 2;
    assert_eq!(
        install(&mut q, &next, next.approval(), "CC0"),
        Err(Error::Budget)
    );
    assert_eq!(q.bytes_in_use(), LOUD.len() + 12);
}

#[test]
fn private_model_is_account_bound_and_never_shared_or_checkpointed() {
    let mut fx = Fixture::new();
    let a = fx.register("sample.private");
    let b = fx.register("sample.other");
    let mut queue = jobs();
    let mut model = Sample::new(LOUD);
    model.visibility = Visibility::Private;
    model.install(&fx, &mut queue, &a);
    model.install(&fx, &mut queue, &b);
    assert_eq!(queue.bytes_in_use(), (LOUD.len() + 12) * 2);
    let mut audio = Sample::audio(1000, 1);
    let mut local = fx.authorize(&audio.request(&a, 1));
    let mut journal = Records::default();
    assert_eq!(
        queue.start(
            &fx.host(),
            &mut local,
            audio.request(&a, 1),
            Persistence::Create {
                journal: &mut journal,
                recipient: Some(1)
            }
        ),
        Err(Error::Denied)
    );
    queue
        .start(
            &fx.host(),
            &mut local,
            audio.request(&a, 1),
            Persistence::Temporary,
        )
        .unwrap();
    queue.advance(&fx.host(), Pressure::Idle).unwrap();
    assert_eq!(
        queue.checkpoint(&fx.host(), 1, &mut journal),
        Err(Error::Denied)
    );
    assert!(queue.review(&fx.host(), 1, &local, SCOPE).is_err());
    assert!(journal.rows.is_empty());
    assert!(queue.cancel(1));
    audio.id.account += 1;
    let mut other = fx.authorize(&audio.request(&a, 2));
    assert_eq!(
        queue.start(
            &fx.host(),
            &mut other,
            audio.request(&a, 2),
            Persistence::Temporary
        ),
        Err(Error::Denied)
    );
    queue.uninstall(&a);
    Sample::new(LOUD).install(&fx, &mut queue, &a);
    audio.visibility = Visibility::Private;
    assert_eq!(
        queue.start(
            &fx.host(),
            &mut other,
            audio.request(&a, 2),
            Persistence::Create {
                journal: &mut journal,
                recipient: None
            }
        ),
        Err(Error::Denied)
    );
    assert!(journal.rows.is_empty());
}

#[test]
fn playback_yields_interaction_prioritizes_foreground_and_revocation_releases_payloads() {
    let mut fx = Fixture::new();
    let a = fx.register("sample.batch");
    let b = fx.register("sample.front");
    let mut queue = jobs();
    let model = Sample::new(LOUD);
    model.install(&fx, &mut queue, &a);
    model.install(&fx, &mut queue, &b);
    let audio = Sample::audio(1000, 2);
    let mut background = fx.authorize(&audio.request(&a, 1));
    let mut front = audio.request(&b, 2);
    front.priority = Priority::Foreground;
    let mut foreground = fx.authorize(&front);
    queue
        .start(
            &fx.host(),
            &mut background,
            audio.request(&a, 1),
            Persistence::Temporary,
        )
        .unwrap();
    assert_eq!(queue.advance(&fx.host(), Pressure::Interactive), Ok(None));
    queue
        .start(&fx.host(), &mut foreground, front, Persistence::Temporary)
        .unwrap();
    assert_eq!(queue.advance(&fx.host(), Pressure::Playback), Ok(None));
    assert_eq!(
        queue
            .advance(&fx.host(), Pressure::Idle)
            .unwrap()
            .unwrap()
            .id,
        2
    );
    foreground.revoke(Capability::ReadMediaAudio);
    assert_eq!(queue.advance(&fx.host(), Pressure::Playback), Ok(None));
    assert_eq!(queue.bytes_in_use(), LOUD.len() + 12 + audio.data.len());
    fx.trust.revoke_version(a.id(), "0.0.1");
    assert_eq!(
        queue.advance(&fx.host(), Pressure::Idle),
        Err(Error::Denied)
    );
    assert_eq!(queue.bytes_in_use(), LOUD.len() + 12);
}

#[test]
fn cancelled_work_releases_the_slot_and_entire_pcm_budget_before_the_next_idle_turn() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.reclaim");
    let pcm = Sample::audio(-200, 750);
    let budget = LOUD.len() + 12 + pcm.data.len();
    let mut queue = Jobs::new(1, ProfileMode::Normal, budget).unwrap();
    Sample::new(LOUD).install(&fx, &mut queue, &owner);
    let req = pcm.request(&owner, 1);
    let mut first = fx.authorize(&req);
    queue
        .start(&fx.host(), &mut first, req, Persistence::Temporary)
        .unwrap();
    assert_eq!(queue.bytes_in_use(), budget);
    let stale = queue.control(1).unwrap();
    stale.set_paused(true);
    let mut second = fx.authorize(&pcm.request(&owner, 1));
    assert_eq!(
        queue.start(
            &fx.host(),
            &mut second,
            pcm.request(&owner, 1),
            Persistence::Temporary
        ),
        Err(Error::Pending)
    );
    stale.cancel();
    // No advance call between cancellation and submitting the same id again.
    queue
        .start(
            &fx.host(),
            &mut second,
            pcm.request(&owner, 1),
            Persistence::Temporary,
        )
        .unwrap();
    stale.cancel();
    assert_eq!(queue.bytes_in_use(), budget);
    assert_eq!(queue.advance(&fx.host(), Pressure::Playback), Ok(None));
    assert_eq!(queue.advance(&fx.host(), Pressure::Interactive), Ok(None));
    let current = queue.control(1).unwrap();
    assert!(!current.paused());
    current.cancel();
    let mut update = Sample::new(QUIET);
    update.id.revision = 2;
    update.install(&fx, &mut queue, &owner);
    assert_eq!(queue.bytes_in_use(), QUIET.len() + 12);
    assert_eq!(queue.uninstall(&owner), QUIET.len() + 12);
    assert_eq!(queue.bytes_in_use(), 0);
}

#[test]
fn a_stopped_invocation_does_not_block_discarding_the_reviewed_local_checkpoint() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.discard");
    let mut queue = jobs();
    Sample::new(LOUD).install(&fx, &mut queue, &owner);
    let pcm = Sample::audio(200, 2);
    let req = pcm.request(&owner, 3);
    let mut session = fx.authorize(&req);
    let mut journal = Records::default();
    queue
        .start(
            &fx.host(),
            &mut session,
            req,
            Persistence::Create {
                journal: &mut journal,
                recipient: None,
            },
        )
        .unwrap();
    let saved = queue.local_checkpoint(&journal, 3).unwrap();
    let current = queue.control(3).unwrap();
    assert_eq!(queue.cancel_local(&mut journal, saved), Err(Error::Pending));
    current.cancel();
    queue.cancel_local(&mut journal, saved).unwrap();
    assert_eq!(queue.local_checkpoint(&journal, 3), Err(Error::Closed));
    assert_eq!(queue.bytes_in_use(), LOUD.len() + 12);
}

#[test]
fn an_explicit_pause_survives_restart_and_stale_controls_cannot_cancel_its_successor() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.pause");
    let model = Sample::new(LOUD);
    let mut audio = Sample::audio(-200, 3);
    let mut journal = Records::default();
    let mut queue = jobs();
    model.install(&fx, &mut queue, &owner);
    let mut active = fx.authorize(&audio.request(&owner, 8));
    queue
        .start(
            &fx.host(),
            &mut active,
            audio.request(&owner, 8),
            Persistence::Create {
                journal: &mut journal,
                recipient: None,
            },
        )
        .unwrap();
    let old = queue.control(8).unwrap();
    let first = queue.advance(&fx.host(), Pressure::Idle).unwrap().unwrap();

    journal.fail_revision = Some(2);
    assert_eq!(
        queue.pause_local(&fx.host(), &old, &mut journal),
        Err(Error::Journal)
    );
    assert!(old.paused());
    assert_eq!(queue.advance(&fx.host(), Pressure::Idle), Ok(None));
    assert_eq!(
        queue
            .local_checkpoint(&journal, 8)
            .unwrap()
            .progress()
            .frames,
        0
    );
    journal.fail_revision = None;
    let saved = queue.pause_local(&fx.host(), &old, &mut journal).unwrap();
    assert_eq!(saved.progress(), first);
    assert!(old.is_cancelled());
    assert_eq!(queue.bytes_in_use(), LOUD.len() + 12);
    drop(active);
    drop(queue);

    let mut queue = jobs();
    model.install(&fx, &mut queue, &owner);
    assert_eq!(queue.local_checkpoint(&journal, 8).unwrap(), saved);
    let mut fresh = fx.authorize(&audio.request(&owner, 8));
    assert_eq!(
        queue.start(
            &fx.host(),
            &mut fresh,
            audio.request(&owner, 8),
            Persistence::Resume {
                journal: &mut journal,
                recipient: None
            }
        ),
        Err(Error::Denied)
    );
    let resume =
        |q: &mut Jobs, grant: &mut Session, data: &Sample, rows: &mut Records, checkpoint| {
            q.start(
                &fx.host(),
                grant,
                data.request(&owner, 8),
                Persistence::ResumeLocal {
                    journal: rows,
                    checkpoint,
                },
            )
        };
    audio.data[0] ^= 1;
    assert_eq!(
        resume(&mut queue, &mut fresh, &audio, &mut journal, saved),
        Err(Error::Changed)
    );
    audio.data[0] ^= 1;
    resume(&mut queue, &mut fresh, &audio, &mut journal, saved).unwrap();
    assert_eq!(
        queue.pause_local(&fx.host(), &old, &mut journal),
        Err(Error::Changed)
    );
    assert_eq!(queue.cancel_local(&mut journal, saved), Err(Error::Changed));
    assert_eq!(
        queue
            .advance(&fx.host(), Pressure::Idle)
            .unwrap()
            .unwrap()
            .frames,
        2
    );
    let second = queue.control(8).unwrap();
    let newer = queue
        .pause_local(&fx.host(), &second, &mut journal)
        .unwrap();
    assert_eq!(
        resume(&mut queue, &mut fresh, &audio, &mut journal, saved),
        Err(Error::Changed)
    );
    assert_eq!(queue.cancel_local(&mut journal, saved), Err(Error::Changed));
    assert_eq!(newer.progress().frames, 2);

    let mut another = Jobs::new(2, ProfileMode::Normal, 8192).unwrap();
    assert_eq!(
        another.cancel_local(&mut journal, newer),
        Err(Error::Denied)
    );
    assert_eq!(queue.local_checkpoint(&journal, 8).unwrap(), newer);
    queue.cancel_local(&mut journal, newer).unwrap();
    assert_eq!(queue.local_checkpoint(&journal, 8), Err(Error::Closed));
    assert_eq!(
        resume(&mut queue, &mut fresh, &audio, &mut journal, newer),
        Err(Error::Closed)
    );
    assert_eq!(queue.cancel_local(&mut journal, newer), Err(Error::Closed));
    assert_eq!(queue.uninstall(&owner), LOUD.len() + 12);
    assert_eq!(queue.bytes_in_use(), 0);
}

#[test]
fn pause_local_revalidation_failure_removes_invalid_work_and_releases_budget() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.pause_revoke");
    let model = Sample::new(LOUD);
    let audio = Sample::audio(-200, 3);
    let mut journal = Records::default();
    let mut queue = jobs();
    model.install(&fx, &mut queue, &owner);
    let mut active = fx.authorize(&audio.request(&owner, 42));
    queue
        .start(
            &fx.host(),
            &mut active,
            audio.request(&owner, 42),
            Persistence::Create {
                journal: &mut journal,
                recipient: None,
            },
        )
        .unwrap();
    let saved = queue.local_checkpoint(&journal, 42).unwrap();
    let control = queue.control(42).unwrap();
    assert_eq!(queue.bytes_in_use(), LOUD.len() + 12 + audio.data.len());

    // Revoke the release in LocalTrust while session remains live, then call pause_local.
    fx.trust.revoke_version(owner.id(), "0.0.1");
    assert_eq!(
        queue.pause_local(&fx.host(), &control, &mut journal),
        Err(Error::Denied)
    );
    assert!(
        control.is_cancelled(),
        "invalid work control must be cancelled when pause_local revalidation fails"
    );
    assert_eq!(
        queue.bytes_in_use(),
        LOUD.len() + 12,
        "PCM budget must be released immediately on pause_local revalidation failure"
    );
    assert_eq!(queue.advance(&fx.host(), Pressure::Idle), Ok(None));
    queue
        .cancel_local(&mut journal, saved)
        .expect("discarding local checkpoint must not be blocked by zombie paused work");
}

#[test]
fn local_pause_and_discard_never_capture_private_or_outbound_work() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.explicit");
    let mut queue = jobs();
    Sample::new(LOUD).install(&fx, &mut queue, &owner);
    let mut journal = Records::default();
    let mut input = Sample::audio(180, 2);
    let mut session = fx.authorize(&input.request(&owner, 17));
    input.visibility = Visibility::Private;
    queue
        .start(
            &fx.host(),
            &mut session,
            input.request(&owner, 17),
            Persistence::Temporary,
        )
        .unwrap();
    let control = queue.control(17).unwrap();
    assert_eq!(
        queue.pause_local(&fx.host(), &control, &mut journal),
        Err(Error::Denied)
    );
    assert!(journal.rows.is_empty());
    assert!(!control.paused());
    assert!(queue.cancel(17));
    input.visibility = Visibility::PublicReadOnly;
    queue
        .start(
            &fx.host(),
            &mut session,
            input.request(&owner, 17),
            Persistence::Create {
                journal: &mut journal,
                recipient: Some(91),
            },
        )
        .unwrap();
    let control = queue.control(17).unwrap();
    assert_eq!(
        queue.pause_local(&fx.host(), &control, &mut journal),
        Err(Error::Denied)
    );
    assert_eq!(queue.local_checkpoint(&journal, 17), Err(Error::Denied));
    assert!(!control.paused());
    assert_eq!(journal.rows[&(1, 17)].0, 1);
    let mut partial: serde_json::Value = serde_json::from_slice(&journal.rows[&(1, 17)].1).unwrap();
    partial["definition"]
        .as_object_mut()
        .unwrap()
        .remove("recipient");
    journal.rows.get_mut(&(1, 17)).unwrap().1 = serde_json::to_vec(&partial).unwrap();
    assert_eq!(queue.local_checkpoint(&journal, 17), Err(Error::Journal));
}

#[test]
fn restart_requires_fresh_grant_unmodified_bytes_exact_model_and_valid_progress() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.resume");
    let model = Sample::new(LOUD);
    let mut audio = Sample::audio(1000, 3);
    let mut journal = Records::default();
    let mut local = fx.authorize(&audio.request(&owner, 7));
    {
        let mut q = jobs();
        model.install(&fx, &mut q, &owner);
        q.start(
            &fx.host(),
            &mut local,
            audio.request(&owner, 7),
            Persistence::Create {
                journal: &mut journal,
                recipient: None,
            },
        )
        .unwrap();
        q.advance(&fx.host(), Pressure::Idle).unwrap();
        q.checkpoint(&fx.host(), 7, &mut journal).unwrap();
        q.advance(&fx.host(), Pressure::Idle).unwrap();
        local.revoke(Capability::ReadMediaAudio);
        assert_eq!(
            q.checkpoint(&fx.host(), 7, &mut journal),
            Err(Error::Denied)
        );
    }
    let mut q = jobs();
    model.install(&fx, &mut q, &owner);
    let resume = |q: &mut Jobs, session: &mut Session, audio: &Sample, journal: &mut Records| {
        q.start(
            &fx.host(),
            session,
            audio.request(&owner, 7),
            Persistence::Resume {
                journal,
                recipient: None,
            },
        )
    };
    assert_eq!(
        resume(&mut q, &mut local, &audio, &mut journal),
        Err(Error::Denied)
    );
    let mut fresh = fx.authorize(&audio.request(&owner, 7));
    audio.data[0] ^= 1;
    assert_eq!(
        resume(&mut q, &mut fresh, &audio, &mut journal),
        Err(Error::Changed)
    );
    audio.data[0] ^= 1;
    let mut changed = Sample::new(QUIET);
    changed.id.revision = 2;
    changed.install(&fx, &mut q, &owner);
    assert_eq!(
        resume(&mut q, &mut fresh, &audio, &mut journal),
        Err(Error::Changed)
    );
    let mut q = jobs();
    model.install(&fx, &mut q, &owner);
    let stored = journal.rows[&(1, 7)].1.clone();
    let mut corrupt: serde_json::Value = serde_json::from_slice(&stored).unwrap();
    corrupt["counts"]["frames"] = 100.into();
    journal.rows.get_mut(&(1, 7)).unwrap().1 = serde_json::to_vec(&corrupt).unwrap();
    assert_eq!(
        resume(&mut q, &mut fresh, &audio, &mut journal),
        Err(Error::Journal)
    );
    journal.rows.get_mut(&(1, 7)).unwrap().1 = stored;
    resume(&mut q, &mut fresh, &audio, &mut journal).unwrap();
    assert_eq!(
        q.advance(&fx.host(), Pressure::Idle)
            .unwrap()
            .unwrap()
            .frames,
        2
    );
    q.advance(&fx.host(), Pressure::Idle).unwrap();
    assert_eq!(
        q.finish(&fx.host(), 7, &mut fresh, SCOPE, Some(&mut journal)),
        Ok(Counts {
            frames: 3,
            positive: 3
        })
    );
    assert_eq!(
        resume(&mut q, &mut fresh, &audio, &mut journal),
        Err(Error::Closed)
    );
    let mut terminal: serde_json::Value = serde_json::from_slice(&journal.rows[&(1, 7)].1).unwrap();
    terminal.as_object_mut().unwrap().remove("status");
    journal.rows.get_mut(&(1, 7)).unwrap().1 = serde_json::to_vec(&terminal).unwrap();
    assert_eq!(
        resume(&mut q, &mut fresh, &audio, &mut journal),
        Err(Error::Journal)
    );
}

#[test]
fn resumed_instance_fences_old_review_and_can_deliver_once_after_fresh_consent() {
    let mut fx = Fixture::new();
    let owner = fx.register("sample.fence");
    let model = Sample::new(LOUD);
    let audio = Sample::audio(900, 1);
    let mut journal = Records::default();
    let mut original = jobs();
    let mut source = fx.authorize(&audio.request(&owner, 3));
    model.install(&fx, &mut original, &owner);
    original
        .start(
            &fx.host(),
            &mut source,
            audio.request(&owner, 3),
            Persistence::Create {
                journal: &mut journal,
                recipient: Some(9),
            },
        )
        .unwrap();
    original.advance(&fx.host(), Pressure::Idle).unwrap();
    original.checkpoint(&fx.host(), 3, &mut journal).unwrap();
    let old = original.review(&fx.host(), 3, &source, SCOPE).unwrap();
    let mut outbound = Session::enabled(owner.clone(), SCOPE);
    for grant in old.grants() {
        outbound
            .grant(&fx.index, Requester::User, grant, expires())
            .unwrap();
    }
    let mut restarted = jobs();
    let mut fresh = fx.authorize(&audio.request(&owner, 3));
    model.install(&fx, &mut restarted, &owner);
    let resume = |q: &mut Jobs, source: &mut Session, journal: &mut Records, recipient| {
        q.start(
            &fx.host(),
            source,
            audio.request(&owner, 3),
            Persistence::Resume {
                journal,
                recipient: Some(recipient),
            },
        )
    };
    assert_eq!(
        resume(&mut restarted, &mut fresh, &mut journal, 10),
        Err(Error::Changed)
    );
    resume(&mut restarted, &mut fresh, &mut journal, 9).unwrap();
    let mut calls = 0;
    let mut send = |q: &mut Jobs,
                    source: &mut Session,
                    outbound: &mut Session,
                    journal: &mut Records,
                    review| {
        q.send(
            &fx.host(),
            Dispatch {
                scope: SCOPE,
                source,
                outbound,
                journal,
            },
            review,
            |_, _| {
                calls += 1;
                DeliveryOutcome::Completed
            },
        )
    };
    assert_eq!(
        send(&mut original, &mut source, &mut outbound, &mut journal, old),
        Err(Error::Changed)
    );
    let current = restarted.review(&fx.host(), 3, &fresh, SCOPE).unwrap();
    assert_eq!(
        send(
            &mut restarted,
            &mut fresh,
            &mut outbound,
            &mut journal,
            current
        ),
        Err(Error::Denied)
    );
    let current = restarted.review(&fx.host(), 3, &fresh, SCOPE).unwrap();
    for grant in current.grants() {
        outbound
            .grant(&fx.index, Requester::User, grant, expires())
            .unwrap();
    }
    assert_eq!(
        send(
            &mut restarted,
            &mut fresh,
            &mut outbound,
            &mut journal,
            current
        ),
        Ok(DeliveryOutcome::Completed)
    );
    assert_eq!(calls, 1);
    assert_eq!(
        resume(&mut restarted, &mut fresh, &mut journal, 9),
        Err(Error::Closed)
    );
}

#[test]
fn write_ahead_fence_blocks_duplicate_upload_after_cancellation_or_lost_receipt() {
    for fail_revision in [None, Some(2), Some(3)] {
        let mut fx = Fixture::new();
        let owner = fx.register("sample.export");
        let audio = Sample::audio(-5000, 1);
        let mut source = fx.authorize(&audio.request(&owner, 12));
        let mut outbound = Session::enabled(owner.clone(), SCOPE);
        let mut journal = Records {
            fail_revision,
            ..Records::default()
        };
        let mut q = jobs();
        Sample::new(LOUD).install(&fx, &mut q, &owner);
        q.start(
            &fx.host(),
            &mut source,
            audio.request(&owner, 12),
            Persistence::Create {
                journal: &mut journal,
                recipient: Some(9),
            },
        )
        .unwrap();
        q.advance(&fx.host(), Pressure::Idle).unwrap();
        let review = q.review(&fx.host(), 12, &source, SCOPE).unwrap();
        assert_eq!(review.recipient(), 9);
        assert_eq!(review.bytes(), br#"{"frames":1,"positive":1}"#);
        for grant in review.grants() {
            assert!(
                source
                    .grant(&fx.index, Requester::User, grant, expires())
                    .is_err()
            );
            outbound
                .grant(&fx.index, Requester::User, grant, expires())
                .unwrap();
        }
        let mut calls = 0;
        let cancel = q.cancellation(12).unwrap();
        let result = q.send(
            &fx.host(),
            Dispatch {
                scope: SCOPE,
                source: &mut source,
                outbound: &mut outbound,
                journal: &mut journal,
            },
            review,
            |recipient, _| {
                assert_eq!(recipient, 9);
                calls += 1;
                // Cancellation after the handoff does not prove non-delivery.
                if fail_revision.is_none() {
                    assert!(cancel.cancel());
                    DeliveryOutcome::Unknown
                } else {
                    DeliveryOutcome::Completed
                }
            },
        );
        if fail_revision == Some(2) {
            assert_eq!(calls, 0);
            assert_eq!(result, Err(Error::Journal));
            continue;
        }
        assert_eq!(result, Ok(DeliveryOutcome::Unknown));
        assert_eq!(calls, 1);
        journal.fail_revision = None;
        let mut restarted = jobs();
        Sample::new(LOUD).install(&fx, &mut restarted, &owner);
        let resume = |journal: &mut Records, queue: &mut Jobs, source: &mut Session| {
            queue.start(
                &fx.host(),
                source,
                audio.request(&owner, 12),
                Persistence::Resume {
                    journal,
                    recipient: Some(9),
                },
            )
        };
        assert_eq!(
            resume(&mut journal, &mut restarted, &mut source),
            Err(Error::Unknown)
        );
        assert_eq!(
            restarted.start(
                &fx.host(),
                &mut source,
                audio.request(&owner, 12),
                Persistence::Create {
                    journal: &mut journal,
                    recipient: Some(9)
                }
            ),
            Err(Error::Changed)
        );
        assert!(
            restarted
                .reconcile(&mut journal, 12, 8, DeliveryOutcome::Completed)
                .is_err()
        );
        restarted
            .reconcile(&mut journal, 12, 9, DeliveryOutcome::Completed)
            .unwrap();
        assert_eq!(
            resume(&mut journal, &mut restarted, &mut source),
            Err(Error::Closed)
        );
        assert_eq!(calls, 1);
    }
}
