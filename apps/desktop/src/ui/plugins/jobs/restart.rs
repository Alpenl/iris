//! Reopen the same explicitly created, isolated profile. No grant, plugin
//! center, model selection, queue or work item survives between sessions.
use super::{
    APPROVAL_LIMIT, Bytes, Control, Counts, Error, Filters, Host, Instant, Jobs, LICENSE, Lease,
    LocalTrust, MODEL, PAIR, Persistence, PluginCenter, Pressure, Priority, ProfileClient,
    ProfileMode, ProfileWorker, Progress, ReadScope, Registration, Request, Status, ThreadRole,
    Visibility, WAIT, declaration, eligible, fixture_input, install, installed, read, resource,
    scan, scope, spawn_thread,
};
use crate::profile::{
    Location, SubmitError,
    journal::{Domain, SqliteJournal},
};
use crate::ui::plugins::offline::installation::Approval as PackageApproval;
use futures::executor::block_on;
use iris_plugin_host::{
    install::{InstallError, ReleaseVerifier, SelectedRelease},
    jobs::{Journal, LocalCheckpoint},
    session::Session,
};
use std::path::Path;

/// Synchronous Journal methods are invoked only by the dedicated plugin
/// worker, outside any executor. The writer receives a bounded SQLite
/// operation, never a model, decoder, archive inspection, or plugin.
struct Storage<'a> {
    client: &'a ProfileClient,
    id: u64,
    active: Option<(LocalTrust, SelectedRelease, Instant)>,
    control: Option<Control>,
}

impl<'a> Storage<'a> {
    fn local(client: &'a ProfileClient, id: u64) -> Self {
        Self {
            client,
            id,
            active: None,
            control: None,
        }
    }

    fn call<T: Send + 'static>(
        &self,
        profile: u64,
        id: u64,
        operation: impl FnOnce(&mut dyn Journal) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        if !self.client.persistent()
            || profile != self.client.profile_id()
            || id == 0
            || id != self.id
        {
            return Err(Error::Denied);
        }
        let scope = (profile, self.client.session_id());
        let active = self.active.clone();
        let control = self.control.clone();
        let pending = self
            .client
            .submit(move |db| {
                let mut rows = SqliteJournal::new(db, scope, Domain::Model, move || {
                    control.as_ref().is_none_or(|c| !c.is_cancelled())
                        && active.as_ref().is_none_or(|(trust, release, expires)| {
                            Instant::now() < *expires
                                && trust
                                    .verify(release.id(), release.version())
                                    .is_ok_and(|v| {
                                        v.sha256 == release.sha256()
                                            && &v.source == release.source()
                                    })
                        })
                });
                operation(&mut rows)
            })
            .map_err(|e| match e {
                SubmitError::Busy => Error::Pending,
                _ => Error::Journal,
            })?;
        block_on(pending.recv()).map_err(|_| Error::Unknown)?
    }
}

impl Journal for Storage<'_> {
    fn load(&self, profile: u64, id: u64) -> Result<Option<(u64, Vec<u8>)>, Error> {
        self.call(profile, id, move |rows| rows.load(profile, id))
    }

    fn commit(
        &mut self,
        profile: u64,
        id: u64,
        expected: Option<u64>,
        value: &[u8],
    ) -> Result<u64, Error> {
        if value.len() > 64 * 1024 {
            return Err(Error::Budget);
        }
        let value = value.to_vec();
        self.call(profile, id, move |rows| {
            rows.commit(profile, id, expected, &value)
        })
    }
}

fn open(root: &Path, profile: Option<u64>) -> ProfileWorker {
    let parent = root.to_path_buf();
    let location = match profile {
        Some(id) => Location::Reopen {
            parent,
            portable: false,
            expected: Some(id),
            inspect: false,
        },
        None => Location::Create {
            parent,
            portable: false,
        },
    };
    block_on(ProfileWorker::start_with(
        location,
        ProfileMode::Normal,
        |_, _| ((), None),
    ))
    .unwrap()
    .0
}

fn owner(center: &PluginCenter, id: &str) -> Registration {
    let snapshot = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let item = snapshot.items.iter().find(|r| r.owner.id() == id).unwrap();
    assert!(item.status == Status::Disabled);
    item.owner.registration().unwrap().clone()
}

// Distinct from the private, temporary PCM exercise. This fixture consists
// solely of known public constant frames. Its bytes never enter the journal.
fn run_job(
    center: &mut PluginCenter,
    queue: &mut Jobs,
    client: &ProfileClient,
    plugin: &Registration,
    id: u64,
    resume: Option<LocalCheckpoint>,
) {
    let profile = (client.profile_id(), client.session_id());
    let (store, release, trust) = center.installation(profile, plugin).unwrap();
    let expires = Instant::now() + WAIT;
    let mut storage = Storage::local(client, id);
    storage.active = Some((trust.clone(), release, expires));
    let pcm: Vec<_> = [50_i16, -175, 250]
        .into_iter()
        .flat_map(|n| n.to_le_bytes().repeat(320))
        .collect();
    let read: ReadScope = scope(&pcm, expires);
    let media = resource(profile.0, 700 + id, 1);
    let request = || Request {
        id,
        owner: plugin,
        priority: Priority::Foreground,
        scope: iris_plugin_host::grants::Scope::normal(profile.0, 21, id, media.object),
        pcm: Bytes {
            id: media,
            visibility: Visibility::PublicReadOnly,
            data: &pcm,
            scope: &read,
        },
    };
    let (lease, session) = center
        .inspect(|index, _| {
            let host = Host {
                index,
                store: &store,
                trust: &trust,
            };
            install(queue, &host, plugin, profile.0, 1, LICENSE).unwrap();
            if let Some(checkpoint) = resume {
                let mut ungranted = Session::enabled(plugin.clone(), request().scope);
                assert_eq!(
                    queue.start(
                        &host,
                        &mut ungranted,
                        request(),
                        Persistence::ResumeLocal {
                            journal: &mut storage,
                            checkpoint,
                        }
                    ),
                    Err(Error::Denied)
                );
            }
            let (lease, mut session) = Lease::issue(
                index,
                plugin,
                request().scope,
                expires,
                [request().access()],
            )
            .unwrap();
            let persistence = match resume {
                None => Persistence::Create {
                    journal: &mut storage,
                    recipient: None,
                },
                Some(checkpoint) => Persistence::ResumeLocal {
                    journal: &mut storage,
                    checkpoint,
                },
            };
            queue
                .start(&host, &mut session, request(), persistence)
                .unwrap();
            (lease, session)
        })
        .unwrap();
    center.publish_activation(id, &lease, session).unwrap();
    let control = queue.control(id).unwrap();
    storage.control = Some(control.clone());
    center
        .edit(|index, sessions| {
            let host = Host {
                index,
                store: &store,
                trust: &trust,
            };
            assert_eq!(queue.advance(&host, Pressure::Playback), Ok(None));
            let step = |queue: &mut Jobs| {
                queue
                    .advance(&host, Pressure::Interactive)
                    .unwrap()
                    .unwrap()
            };
            if let Some(saved) = resume {
                assert_eq!(queue.cancel_local(&mut storage, saved), Err(Error::Changed));
                assert_eq!(
                    step(queue),
                    Progress {
                        id,
                        frames: 2,
                        total: 3
                    }
                );
                assert_eq!(
                    step(queue),
                    Progress {
                        id,
                        frames: 3,
                        total: 3
                    }
                );
                let current = sessions
                    .iter_mut()
                    .find(|s| lease.matches(index, s))
                    .unwrap();
                assert_eq!(
                    queue.finish(&host, id, current, lease.scope, Some(&mut storage)),
                    Ok(Counts {
                        frames: 3,
                        positive: 2
                    })
                );
            } else {
                let first = step(queue);
                assert_eq!(
                    first,
                    Progress {
                        id,
                        frames: 1,
                        total: 3
                    }
                );
                let paused = queue.pause_local(&host, &control, &mut storage).unwrap();
                assert_eq!(paused.progress(), first);
                assert_eq!(queue.advance(&host, Pressure::Idle), Ok(None));
            }
        })
        .unwrap();
    assert!(control.is_cancelled());
    assert!(center.release_activation(&lease.id));
    assert_eq!(queue.bytes_in_use(), MODEL.len() + 12);
}

fn pause_and_revoke(root: &Path, client: &ProfileClient) {
    let mut center = block_on(installed(root, client));
    let profile = (client.profile_id(), client.session_id());
    let mut queue = Jobs::new(profile.0, ProfileMode::Normal, 8192).unwrap();
    let [a, b] = PAIR.map(|id| owner(&center, id));
    run_job(&mut center, &mut queue, client, &a, 1, None);
    run_job(&mut center, &mut queue, client, &b, 2, None);
    let row = center.snapshot(ProfileMode::Normal, Filters::default(), Some(&b));
    let (store, _, trust) = center.installation(profile, &b).unwrap();
    assert!(center.revoke_fixture(profile, &row));
    let persisted = client
        .submit(move |db| {
            if (db.profile_id(), db.session_id()) != profile
                || !store.belongs_to(&db.profile().root()?.join("plugins"))
            {
                return Err(InstallError::Stale);
            }
            trust.persist_revocations(&store)
        })
        .unwrap();
    block_on(persisted.recv()).unwrap().unwrap();
    assert_eq!(queue.uninstall(&b), 0);
    assert_eq!(queue.uninstall(&a), MODEL.len() + 12);
    assert_eq!(queue.bytes_in_use(), 0);
    center.take_runner().shutdown().unwrap();
}

fn rechecked(client: &ProfileClient) -> PluginCenter {
    let trust = LocalTrust::default();
    {
        let mut unverified = block_on(scan(client, trust.clone()));
        let rows = unverified.snapshot(ProfileMode::Normal, Filters::default(), None);
        assert_eq!(rows.items.len(), 2);
        assert!(
            rows.items
                .iter()
                .all(|r| r.status == Status::Unverified && r.owner.registration().is_none())
        );
        unverified.take_runner().shutdown().unwrap();
    }
    // Explicitly select the two original independent approvals again. The
    // profile stored only denials. Do not import either package again.
    for id in PAIR {
        let input = fixture_input(id);
        let (raw, _) = read(&input.join("trust/approval.json"), APPROVAL_LIMIT).unwrap();
        let approval = PackageApproval::decode(&raw).unwrap();
        assert!(eligible(&approval, &declaration(id)));
        let decision = trust.approve_local(approval, &input.join("release"));
        if id == PAIR[0] {
            decision.unwrap();
        } else {
            assert!(matches!(decision, Err(InstallError::Revoked)));
        }
    }
    let center = block_on(scan(client, trust));
    let rows = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let blocked = rows.items.iter().find(|r| r.owner.id() == PAIR[1]).unwrap();
    assert!(blocked.status == Status::Unverified && blocked.owner.registration().is_none());
    center
}

fn resume_and_discard(client: &ProfileClient) {
    let profile = (client.profile_id(), client.session_id());
    let mut queue = Jobs::new(profile.0, ProfileMode::Normal, 8192).unwrap();
    let [first, second] = [1, 2].map(|id| {
        let saved = queue
            .local_checkpoint(&Storage::local(client, id), id)
            .unwrap();
        assert_eq!(
            saved.progress(),
            Progress {
                id,
                frames: 1,
                total: 3
            }
        );
        saved
    });
    assert_eq!(queue.bytes_in_use(), 0);
    let mut center = rechecked(client);
    let a = owner(&center, PAIR[0]);
    let (store, _, _) = center.installation(profile, &a).unwrap();
    run_job(&mut center, &mut queue, client, &a, 1, Some(first));
    for id in PAIR {
        let mut row = center.snapshot(ProfileMode::Normal, Filters::default(), None);
        row.selected = row.items.iter().position(|i| i.owner.id() == id).unwrap();
        let selected = center.selected_release(profile, &row).unwrap();
        assert_eq!(selected.id(), id);
        assert!(center.retire_selection(profile, &row, &selected, false));
        let writer = store.clone();
        let pending = client
            .submit(move |db| {
                if (db.profile_id(), db.session_id()) != profile
                    || !writer.belongs_to(&db.profile().root()?.join("plugins"))
                {
                    return Err(InstallError::Stale);
                }
                writer.uninstall(&selected)
            })
            .unwrap();
        block_on(pending.recv()).unwrap().unwrap();
        assert!(store.selected(id).unwrap().is_none());
        if id == PAIR[0] {
            assert_eq!(queue.uninstall(&a), MODEL.len() + 12);
        }
    }
    queue
        .cancel_local(&mut Storage::local(client, 2), second)
        .unwrap();
    assert_eq!(queue.bytes_in_use(), 0);
    center.take_runner().shutdown().unwrap();
}

#[test]
fn temporary_profile_cannot_persist_or_read_local_model_jobs() {
    let temp = tempfile::tempdir().unwrap();
    let worker = block_on(ProfileWorker::start(
        temp.path().to_path_buf(),
        ProfileMode::Normal,
    ))
    .unwrap();
    let client = worker.client();
    assert!(!client.persistent());
    let mut storage = Storage::local(&client, 1);
    assert_eq!(storage.load(client.profile_id(), 1), Err(Error::Denied));
    assert_eq!(
        storage.commit(client.profile_id(), 1, None, b"zero"),
        Err(Error::Denied)
    );
    worker.shutdown().unwrap();
}

#[test]
#[ignore = "requires a fresh signed IRIS_JOBS_FIXTURE_DIR from install_jobs_pair"]
fn signed_model_jobs_restart_with_fresh_grants_and_terminal_cancellation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    spawn_thread(ThreadRole::PluginPoolWorker, move || {
        let worker = open(&root, None);
        let profile = worker.client().profile_id();
        let previous = worker.client().session_id();
        pause_and_revoke(&root, &worker.client());
        worker.shutdown().unwrap();

        let worker = open(&root, Some(profile));
        assert_ne!(worker.client().session_id(), previous);
        resume_and_discard(&worker.client());
        worker.shutdown().unwrap();

        let worker = open(&root, Some(profile));
        let client = worker.client();
        let queue = Jobs::new(profile, ProfileMode::Normal, 8192).unwrap();
        for id in [1, 2] {
            assert_eq!(
                queue.local_checkpoint(&Storage::local(&client, id), id),
                Err(Error::Closed)
            );
        }
        worker.shutdown().unwrap();
    })
    .unwrap()
    .join()
    .unwrap();
}
