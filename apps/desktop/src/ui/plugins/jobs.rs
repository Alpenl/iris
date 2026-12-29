//! Isolated M3-2g desktop exercise. Compiled only inside the devtools test
//! target. Uses the real profile writer, installation review, plugin center,
//! workflow grants and host CPU queue. Neither consumer executes guest code.
use super::{APPROVAL_LIMIT, SUMS_LIMIT, Source, checked_directory, read, supported};
use crate::{
    profile::{ProfileClient, ProfileWorker},
    ui::plugins::{Filters, Grant, PluginCenter, Status, catalog::Lease},
};
use iris_app::{Phase, Player, State};
use iris_base::{
    fs_util::new_file::content_sha256,
    rt::{CancelToken, ThreadRole, spawn_thread},
    text::hex_encode,
};
use iris_plugin_host::{
    Capability, ProfileMode,
    catalog::{LocalApproval, LocalTrust},
    grants::Scope,
    install::{InstallError, ReleaseVerifier},
    jobs::{
        Approval, Bytes, Control, Counts, Error, Host, Jobs, PCM_LINEAR, Persistence, Pressure,
        Priority, Progress, ReadPurpose, ReadScope, Request, ResourceId, Visibility,
    },
    manifest::{Manifest, Registration, parse_manifest},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    time::{Duration, Instant},
};

#[path = "jobs/restart.rs"]
mod restart;

const PAIR: [&str; 2] = ["sample.model-a", "sample.model-b"];
const LICENSE: &str = "CC0-1.0";
const MODEL: &[u8] = b"[-100,1,0]";
const UPDATE: &[u8] = b"[100,-1,0]";
const WAIT: Duration = Duration::from_secs(30);

// Match the full, independently expected declaration, including the absence
// of commands, network policy, optional surfaces and extra permissions.
fn declaration(id: &str) -> Manifest {
    let value = serde_json::json!({
        "id":id, "name":"Local model exercise", "version":"0.0.1",
        "api_version":"0.0.9", "protocol":2, "abi":2, "entry":"plugin.wasm",
        "permissions":["read_state","read_media_audio"]
    });
    parse_manifest(value.to_string().as_bytes()).unwrap()
}

pub(super) fn eligible(approval: &LocalApproval, manifest: &Manifest) -> bool {
    approval.plugin_id == manifest.id
        && approval.version == "0.0.1"
        && approval.repository == "offline/jobs-fixture"
        && expected_consumer(manifest)
}

fn expected_consumer(manifest: &Manifest) -> bool {
    PAIR.contains(&manifest.id.as_str())
        && serde_json::to_value(manifest).is_ok_and(|actual| {
            serde_json::to_value(declaration(&manifest.id)).is_ok_and(|expected| actual == expected)
        })
}

fn fixture_input(id: &str) -> PathBuf {
    assert!(PAIR.contains(&id));
    let selected = PathBuf::from(
        std::env::var_os("IRIS_JOBS_FIXTURE_DIR").expect("run install_jobs_pair first"),
    );
    let temp = std::env::temp_dir();
    let base = temp.canonicalize().unwrap();
    assert!(selected.is_absolute());
    assert!(selected.parent() == Some(temp.as_path()) || selected.parent() == Some(base.as_path()));
    let folder = base.join(selected.file_name().unwrap());
    checked_directory(&folder).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            folder.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let input = folder.join(id);
    for dir in [&input, &input.join("trust"), &input.join("release")] {
        checked_directory(dir).unwrap();
    }
    input
}

async fn installed(root: &Path, client: &ProfileClient) -> PluginCenter {
    let profile = (client.profile_id(), client.session_id());
    let trust = LocalTrust::default();
    for dir in ["trust", "release"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    for id in PAIR {
        let input = fixture_input(id);
        let archive = format!("release/{id}-v0.0.1.irisplugin");
        for (name, limit) in [
            ("trust/approval.json", APPROVAL_LIMIT),
            ("release/SHA256SUMS", SUMS_LIMIT),
            ("release/SHA256SUMS.sig", 64),
            (archive.as_str(), 8192),
        ] {
            let (bytes, _) = read(&input.join(name), limit).unwrap();
            fs::write(root.join(name), bytes).unwrap();
        }
        let open = || {
            let authority = trust.clone();
            client
                .submit(move |db| {
                    Source::open(db.profile(), profile, None, authority, &CancelToken::new())
                })
                .unwrap()
                .recv()
        };
        let ordinary = open().await.unwrap().unwrap();
        assert!(matches!(
            ordinary.review(&CancelToken::new()),
            Err(InstallError::ReadOnly)
        ));
        let review = open()
            .await
            .unwrap()
            .unwrap()
            .review_for(&CancelToken::new(), super::ReviewKind::ModelExercise)
            .unwrap();
        assert_eq!(review.proof.approval.plugin_id, id);
        assert!(!supported(review.package.manifest()));
        assert!(trust.verify(id, "0.0.1").is_err());
        client
            .submit(move |db| review.install(db.profile(), &CancelToken::new()))
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();
    }
    scan(client, trust).await
}

async fn scan(client: &ProfileClient, trust: LocalTrust) -> PluginCenter {
    let profile = (client.profile_id(), client.session_id());
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust);
    let request = center.scan_request(profile).unwrap();
    let request = client
        .submit(move |db| request.open(db.profile().root()?))
        .unwrap()
        .recv()
        .await
        .unwrap()
        .unwrap();
    assert!(center.reconcile(request.read(&CancelToken::new()).unwrap()));
    center
}

fn resource(profile: u64, object: u64, revision: u64) -> ResourceId {
    ResourceId {
        profile,
        account: 0,
        source: 1,
        object,
        revision,
        representation: 1,
    }
}

fn scope(data: &[u8], expires: Instant) -> ReadScope {
    let len = data.len() as u64;
    ReadScope::new(len, ReadPurpose::Component, 0..len, expires, Instant::now()).unwrap()
}

fn install(
    queue: &mut Jobs,
    host: &Host<'_, LocalTrust>,
    owner: &Registration,
    profile: u64,
    revision: u64,
    accepted: &str,
) -> Result<(), Error> {
    let (data, digest) = match revision {
        1 => (
            MODEL,
            "f6c3872d3fbba057c6b180958159259f240c7d505ea3bffe5e0a147e0571f3ad",
        ),
        2 => (
            UPDATE,
            "38216e3c0a631e8315320d09da4456eb6db147eaa5f5fb807f62639e67270cda",
        ),
        _ => return Err(Error::Incompatible),
    };
    let sha256 = content_sha256(data);
    if hex_encode(&sha256) != digest {
        return Err(Error::Digest);
    }
    let id = resource(profile, 41, revision);
    let visibility = Visibility::PublicReadOnly;
    queue.install(
        host,
        owner,
        Approval {
            id: "sample.detector".into(),
            version: format!("0.0.{revision}"),
            variant: PCM_LINEAR.into(),
            license: LICENSE.into(),
            source: id,
            bytes: data.len(),
            visibility,
            sha256,
        },
        accepted,
        Bytes {
            id,
            visibility,
            data,
            scope: &scope(data, Instant::now() + WAIT),
        },
    )
}

// The foreground sends at most one 20 ms slice and waits for the progress
// receipt before the next decision. A blocked player is never queued here.
enum Turn {
    Slice(Pressure),
    RemoveFirstAndUpdate,
    Collect,
}

fn pressure(players: &[&Player], interacting: bool) -> Pressure {
    if players
        .iter()
        .any(|p| matches!(p.phase(), Phase::Opening | Phase::Playing))
    {
        Pressure::Playback
    } else if interacting {
        Pressure::Interactive
    } else {
        Pressure::Idle
    }
}

async fn run(
    client: ProfileClient,
    root: PathBuf,
    controls: SyncSender<[Control; 2]>,
    turns: Receiver<Turn>,
    receipts: SyncSender<Option<Progress>>,
) -> Counts {
    let profile = (client.profile_id(), client.session_id());
    let mut center = installed(&root, &client).await;
    let snapshot = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    assert_eq!(snapshot.items.len(), 2);
    let owners = PAIR.map(|id| {
        let item = snapshot.items.iter().find(|i| i.owner.id() == id).unwrap();
        assert!(
            item.status == Status::Disabled
                && item
                    .permissions
                    .iter()
                    .all(|(_, grant)| *grant == Grant::None)
        );
        item.owner.registration().unwrap().clone()
    });
    let (store, _, trust) = center.installation(profile, &owners[0]).unwrap();
    let mut queue = Jobs::new(profile.0, ProfileMode::Normal, 8192).unwrap();
    let mut leases = Vec::new();
    let expires = Instant::now() + WAIT;
    const PCM_BYTES: usize = 3 * 320 * 2;
    for (i, owner) in owners.iter().enumerate() {
        let view = i as u64 + 1;
        let data: Vec<_> = [100_i16, -101, 200]
            .into_iter()
            .flat_map(|n| n.to_le_bytes().repeat(320))
            .collect();
        let id = resource(profile.0, 80 + view, 1);
        let request = Request {
            id: view,
            owner,
            scope: Scope::normal(profile.0, 11, view, id.object),
            pcm: Bytes {
                id,
                visibility: Visibility::Private,
                data: &data,
                scope: &scope(&data, expires),
            },
            priority: if i == 0 {
                Priority::Background
            } else {
                Priority::Foreground
            },
        };
        let (lease, session) = center
            .inspect(|index, _| {
                let host = Host {
                    index,
                    store: &store,
                    trust: &trust,
                };
                assert_eq!(
                    install(&mut queue, &host, owner, profile.0, 1, ""),
                    Err(Error::License)
                );
                install(&mut queue, &host, owner, profile.0, 1, LICENSE).unwrap();
                assert_eq!(queue.bytes_in_use(), MODEL.len() + 12 + i * PCM_BYTES);
                let (lease, mut session) =
                    Lease::issue(index, owner, request.scope, expires, [request.access()]).unwrap();
                assert!(!session.has_grant(owner, Capability::ReadState));
                assert!(!session.has_grant(owner, Capability::NetHttp));
                queue
                    .start(&host, &mut session, request, Persistence::Temporary)
                    .unwrap();
                (lease, session)
            })
            .unwrap();
        center.publish_activation(view, &lease, session).unwrap();
        leases.push(lease);
    }
    assert_eq!(queue.reclaimable(&owners[0]), PCM_BYTES);
    controls
        .send([queue.control(1).unwrap(), queue.control(2).unwrap()])
        .unwrap();
    loop {
        let progress = match turns.recv_timeout(WAIT).unwrap() {
            Turn::Slice(pressure) => center
                .inspect(|index, _| {
                    queue.advance(
                        &Host {
                            index,
                            store: &store,
                            trust: &trust,
                        },
                        pressure,
                    )
                })
                .unwrap()
                .unwrap(),
            Turn::RemoveFirstAndUpdate => {
                let row =
                    center.snapshot(ProfileMode::Normal, Filters::default(), Some(&owners[0]));
                let selected = center.selected_release(profile, &row).unwrap();
                assert!(center.retire_selection(profile, &row, &selected, false));
                let writer = store.clone();
                client
                    .submit(move |db| {
                        if (db.profile_id(), db.session_id()) != profile
                            || !writer.belongs_to(&db.profile().root()?.join("plugins"))
                        {
                            return Err(InstallError::Stale);
                        }
                        writer.uninstall(&selected)
                    })
                    .unwrap()
                    .recv()
                    .await
                    .unwrap()
                    .unwrap();
                assert!(store.selected(PAIR[0]).unwrap().is_none());
                assert!(queue.control(1).is_none());
                queue.uninstall(&owners[0]);
                center
                    .inspect(|index, _| {
                        let host = Host {
                            index,
                            store: &store,
                            trust: &trust,
                        };
                        install(&mut queue, &host, &owners[1], profile.0, 2, LICENSE).unwrap();
                    })
                    .unwrap();
                assert_eq!(
                    queue.bytes_in_use(),
                    MODEL.len() + UPDATE.len() + 24 + PCM_BYTES
                );
                None
            }
            Turn::Collect => break,
        };
        receipts.send(progress).unwrap();
    }
    let lease = &leases[1];
    let counts = center
        .edit(|index, sessions| {
            let session = sessions
                .iter_mut()
                .find(|s| lease.matches(index, s))
                .unwrap();
            queue.finish(
                &Host {
                    index,
                    store: &store,
                    trust: &trust,
                },
                2,
                session,
                lease.scope,
                None,
            )
        })
        .unwrap()
        .unwrap();
    assert_eq!(queue.bytes_in_use(), UPDATE.len() + 12);
    assert!(center.release_activation(&lease.id));
    assert_eq!(queue.uninstall(&owners[1]), UPDATE.len() + 12);
    assert_eq!(queue.bytes_in_use(), 0);
    center.take_runner().shutdown().unwrap();
    counts
}

#[test]
fn model_consumers_are_exclusive_to_the_isolated_exercise() {
    for id in PAIR {
        let mut manifest = declaration(id);
        assert!(expected_consumer(&manifest));
        assert!(!supported(&manifest));
        manifest.permissions.push(Capability::NetHttp);
        assert!(!expected_consumer(&manifest));
        assert!(!supported(&manifest));
        let mut changed = declaration(id);
        changed.version = "0.0.2".into();
        assert!(!expected_consumer(&changed));
        let mut stale = declaration(id);
        stale.permissions.remove(0);
        assert!(!expected_consumer(&stale));
    }
    assert!(!expected_consumer(&declaration("sample.other")));
}

#[test]
fn playback_in_another_window_preempts_even_an_interactive_turn() {
    let idle = Player::default();
    let mut active = Player::default();
    assert!(pressure(&[&idle, &active], false) == Pressure::Idle);
    let media = active.open("synthetic.wav".into()).unwrap().id();
    assert!(pressure(&[&idle, &active], true) == Pressure::Playback);
    assert!(active.observe(
        media,
        State {
            paused: false,
            ..State::default()
        }
    ));
    assert!(pressure(&[&idle, &active], false) == Pressure::Playback);
    assert!(active.observe(
        media,
        State {
            paused: true,
            ..State::default()
        }
    ));
    assert!(pressure(&[&idle, &active], true) == Pressure::Interactive);
}

#[test]
#[ignore = "requires a fresh signed IRIS_JOBS_FIXTURE_DIR from install_jobs_pair"]
fn signed_model_pair_yields_to_playback_and_reclaims_on_cancel() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let writer =
        futures::executor::block_on(ProfileWorker::start(root.clone(), ProfileMode::Normal))
            .unwrap();
    let client = writer.client();
    let (controls, handles) = sync_channel(1);
    let (turn, turns) = sync_channel(1);
    let (receipts, outputs) = sync_channel(1);
    let worker = spawn_thread(ThreadRole::PluginPoolWorker, move || {
        futures::executor::block_on(run(client, root, controls, turns, receipts))
    })
    .unwrap();

    let [background, foreground] = handles.recv_timeout(WAIT).unwrap();
    let step = |pressure| {
        turn.send(Turn::Slice(pressure)).unwrap();
        outputs
            .recv_timeout(WAIT)
            .unwrap()
            .map(|s| (s.id, s.frames, s.total))
    };
    let mut player = Player::default();
    let media = player.open("synthetic.wav".into()).unwrap().id();
    assert_eq!(step(pressure(&[&player], false)), None);
    assert!(player.observe(
        media,
        State {
            paused: false,
            ..State::default()
        }
    ));
    assert_eq!(step(pressure(&[&player], true)), None);
    assert!(player.observe(
        media,
        State {
            paused: true,
            ..State::default()
        }
    ));
    assert_eq!(step(pressure(&[&player], true)), Some((2, 1, 3)));
    foreground.set_paused(true);
    assert_eq!(step(pressure(&[&player], true)), None);
    assert_eq!(step(pressure(&[&player], false)), Some((1, 1, 3)));

    background.cancel();
    assert!(background.is_cancelled());
    turn.send(Turn::RemoveFirstAndUpdate).unwrap();
    assert_eq!(outputs.recv_timeout(WAIT).unwrap(), None);
    assert_eq!(step(pressure(&[&player], false)), None);
    assert!(!foreground.is_cancelled());
    foreground.set_paused(false);
    assert_eq!(step(pressure(&[&player], false)), Some((2, 2, 3)));
    assert_eq!(step(pressure(&[&player], false)), Some((2, 3, 3)));

    turn.send(Turn::Collect).unwrap();
    // Only the original weights classify -101 and +200 as positive.
    assert_eq!(
        worker.join().unwrap(),
        Counts {
            frames: 3,
            positive: 2
        }
    );
    assert!(foreground.is_cancelled());
    writer.shutdown().unwrap();
}
