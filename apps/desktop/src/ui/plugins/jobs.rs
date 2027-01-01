//! Ordinary Normal-mode local model / data-pack manager and playback-priority
//! CPU queue. Lazily initialized per Normal profile so idle sessions allocate
//! zero queue state or worker threads.
use iris_app::{Phase, Player};
#[cfg(test)]
use iris_plugin_host::{ProfileMode, jobs::Error};
use iris_plugin_host::{
    jobs::{Jobs, Pressure},
    manifest::Registration,
};

#[cfg(all(test, feature = "devtools"))]
mod devtools_exercise;
#[cfg(all(test, feature = "devtools"))]
pub(in crate::ui::plugins) use devtools_exercise::eligible;

pub(super) fn pressure(players: &[&Player], interacting: bool) -> Pressure {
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

pub(super) struct ModelQueue {
    jobs: Jobs,
    last_pressure: Pressure,
}

impl ModelQueue {
    #[cfg(test)]
    pub(super) fn new(
        profile: u64,
        mode: ProfileMode,
        payload_budget: usize,
    ) -> Result<Self, Error> {
        Ok(Self {
            jobs: Jobs::new(profile, mode, payload_budget)?,
            last_pressure: Pressure::Idle,
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.jobs.bytes_in_use() == 0
    }

    pub(super) fn note_pressure(&mut self, pressure: Pressure) {
        self.last_pressure = pressure;
    }

    pub(super) fn uninstall(&mut self, owner: &Registration) -> usize {
        self.jobs.uninstall(owner)
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::ui::plugins::PluginCenter;
    use iris_app::State;
    use iris_base::fs_util::new_file::content_sha256;
    use iris_plugin_host::{
        grants::{Requester, Scope},
        highlights::DeliveryOutcome,
        install::{InstallError, InstallStore, ReleaseVerifier, VerifiedRelease, VerifiedSource},
        jobs::{
            Approval, Bytes, Counts, Dispatch, Host, Journal, PCM_LINEAR, Persistence, Priority,
            Progress, ReadPurpose, ReadScope, Request, ResourceId, Visibility,
        },
        manifest::ManifestIndex,
        session::Session,
    };
    use std::{
        collections::BTreeMap as Map,
        fs,
        path::Path,
        sync::Mutex,
        time::{Duration, Instant, SystemTime},
    };

    const LICENSE: &str = "CC0-1.0";
    const MODEL_V1: &[u8] = b"[-100,1,0]";
    const MODEL_V2: &[u8] = b"[100,-1,0]";

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffff_u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
            }
        }
        !crc
    }

    fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let push16 = |b: &mut Vec<u8>, v: &[u16]| {
            v.iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()))
        };
        let push32 = |b: &mut Vec<u8>, v: &[u32]| {
            v.iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()))
        };
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for &(name, data) in entries {
            let (offset, crc, len, nlen) = (
                out.len() as u32,
                crc32(data),
                data.len() as u32,
                name.len() as u16,
            );
            push32(&mut out, &[0x0403_4b50]);
            push16(&mut out, &[20, 0, 0, 0, 0x0021]);
            push32(&mut out, &[crc, len, len]);
            push16(&mut out, &[nlen, 0]);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);

            push32(&mut central, &[0x0201_4b50]);
            push16(&mut central, &[0x0314, 20, 0, 0, 0, 0x0021]);
            push32(&mut central, &[crc, len, len]);
            push16(&mut central, &[nlen, 0, 0, 0, 0]);
            push32(&mut central, &[0, offset]);
            central.extend_from_slice(name.as_bytes());
        }
        let (cd_offset, cd_len, count) =
            (out.len() as u32, central.len() as u32, entries.len() as u16);
        out.extend_from_slice(&central);
        push32(&mut out, &[0x0605_4b50]);
        push16(&mut out, &[0, 0, count, count]);
        push32(&mut out, &[cd_len, cd_offset]);
        push16(&mut out, &[0]);
        out
    }

    #[derive(Default)]
    struct TestTrust {
        releases: Mutex<Map<(String, String), Result<VerifiedRelease, InstallError>>>,
    }

    impl TestTrust {
        fn allow(&self, id: &str, version: &str, sha256: [u8; 32]) {
            let source = VerifiedSource {
                repository: "test/models".into(),
                publisher: "0".repeat(64),
                official: false,
            };
            let rel = VerifiedRelease {
                source,
                plugin_id: id.into(),
                version: version.into(),
                sha256,
                valid_until: SystemTime::now() + Duration::from_secs(3600),
            };
            self.releases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert((id.into(), version.into()), Ok(rel));
        }

        fn revoke(&self, id: &str, version: &str) {
            self.releases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert((id.into(), version.into()), Err(InstallError::Revoked));
        }
    }

    impl ReleaseVerifier for TestTrust {
        fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError> {
            self.releases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&(id.into(), version.into()))
                .cloned()
                .unwrap_or(Err(InstallError::Untrusted))
        }
    }

    #[derive(Default)]
    struct MemoryJournal {
        rows: Map<(u64, u64), (u64, Vec<u8>)>,
    }

    impl Journal for MemoryJournal {
        fn load(&self, profile: u64, id: u64) -> Result<Option<(u64, Vec<u8>)>, Error> {
            Ok(self.rows.get(&(profile, id)).cloned())
        }

        fn commit(
            &mut self,
            profile: u64,
            id: u64,
            expected: Option<u64>,
            value: &[u8],
        ) -> Result<u64, Error> {
            let cur = self.rows.get(&(profile, id)).map(|(rev, _)| *rev);
            if cur != expected {
                return Err(Error::Changed);
            }
            let next = cur.unwrap_or(0) + 1;
            self.rows.insert((profile, id), (next, value.to_vec()));
            Ok(next)
        }
    }

    fn install_pkg(
        root: &Path,
        store: &InstallStore,
        trust: &TestTrust,
        index: &mut ManifestIndex,
        id: &str,
    ) -> Registration {
        let manifest = serde_json::to_vec(&serde_json::json!({
            "id": id, "name": "Local model consumer", "version": "0.0.1",
            "api_version": "0.0.9", "protocol": 2, "abi": 2, "entry": "plugin.wasm",
            "subscribe_events": ["content"],
            "permissions": ["read_state", "read_media_audio", "ui_modal", "net_http", "upload_selection"]
        }))
        .unwrap();
        let archive = stored_zip(&[
            ("plugin.json", &manifest),
            ("plugin.wasm", b"\x00asm\x01\x00\x00\x00"),
        ]);
        let path = root.join(format!("{id}-v0.0.1.irisplugin"));
        fs::write(&path, &archive).unwrap();
        trust.allow(id, "0.0.1", content_sha256(&archive));
        store
            .install(store.review(&path, trust).unwrap(), trust)
            .unwrap();
        index
            .register_installed(&store.current(id, trust).unwrap().unwrap())
            .unwrap()
    }

    fn resource(profile: u64, account: u64, object: u64, revision: u64) -> ResourceId {
        ResourceId {
            profile,
            account,
            source: 1,
            object,
            revision,
            representation: 1,
        }
    }

    fn read_scope(data: &[u8], expires: Instant) -> ReadScope {
        let len = data.len() as u64;
        ReadScope::new(len, ReadPurpose::Component, 0..len, expires, Instant::now()).unwrap()
    }

    fn model_approval(
        id: &str,
        version: &str,
        source: ResourceId,
        visibility: Visibility,
        data: &[u8],
    ) -> Approval {
        Approval {
            id: id.into(),
            version: version.into(),
            variant: PCM_LINEAR.into(),
            license: LICENSE.into(),
            source,
            visibility,
            bytes: data.len(),
            sha256: content_sha256(data),
        }
    }

    fn granted_session(
        index: &ManifestIndex,
        owner: &Registration,
        scope: Scope,
        access: iris_plugin_host::grants::Access,
        expires: Instant,
    ) -> Session {
        let mut s = Session::enabled(owner.clone(), scope);
        s.grant(index, Requester::User, access, expires).unwrap();
        s
    }

    #[test]
    fn ordinary_model_queue_verifies_dedups_pins_isolates_throttles_and_dedups_unknown_outcomes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let plugins_dir = root.join("plugins");
        fs::create_dir(&plugins_dir).unwrap();
        let store = InstallStore::open(&plugins_dir, ProfileMode::Normal).unwrap();
        let trust = TestTrust::default();
        let mut index = ManifestIndex::default();
        let owner_a = install_pkg(&root, &store, &trust, &mut index, "sample.model-a");
        let owner_b = install_pkg(&root, &store, &trust, &mut index, "sample.model-b");
        let profile = 42_u64;

        let mut center = PluginCenter::for_profile(ProfileMode::Normal);
        assert!(!center.has_active_models());
        let queue = center.models_mut(profile, 8192).unwrap();
        queue.note_pressure(Pressure::Idle);
        assert!(matches!(queue.last_pressure, Pressure::Idle));
        let host = Host {
            index: &index,
            store: &store,
            trust: &trust,
        };
        let expires = Instant::now() + Duration::from_secs(60);
        let model_res_1 = resource(profile, 0, 10, 1);
        let scope_v1 = read_scope(MODEL_V1, expires);
        let v1_bytes = || Bytes {
            id: model_res_1,
            visibility: Visibility::PublicReadOnly,
            scope: &scope_v1,
            data: MODEL_V1,
        };
        let approval_v1 = model_approval(
            "sample.detector",
            "0.0.1",
            model_res_1,
            Visibility::PublicReadOnly,
            MODEL_V1,
        );

        let mut bad_sha = approval_v1.clone();
        bad_sha.sha256[0] ^= 0xff;
        assert_eq!(
            queue
                .jobs
                .install(&host, &owner_a, bad_sha, LICENSE, v1_bytes()),
            Err(Error::Digest)
        );
        assert_eq!(
            queue
                .jobs
                .install(&host, &owner_a, approval_v1.clone(), "WRONG", v1_bytes()),
            Err(Error::License)
        );
        let mut tiny = ModelQueue::new(profile, ProfileMode::Normal, 8).unwrap();
        assert_eq!(
            tiny.jobs
                .install(&host, &owner_a, approval_v1.clone(), LICENSE, v1_bytes()),
            Err(Error::Budget)
        );

        queue
            .jobs
            .install(&host, &owner_a, approval_v1.clone(), LICENSE, v1_bytes())
            .unwrap();
        let after_a = queue.jobs.bytes_in_use();
        queue
            .jobs
            .install(&host, &owner_b, approval_v1, LICENSE, v1_bytes())
            .unwrap();
        assert_eq!(
            (queue.jobs.bytes_in_use(), queue.jobs.reclaimable(&owner_a)),
            (after_a, 0)
        );

        let pcm: Vec<u8> = [100_i16, -101, 200]
            .into_iter()
            .flat_map(|n| n.to_le_bytes().repeat(320))
            .collect();
        let pcm_scope = read_scope(&pcm, expires);
        let make_req = |id, owner, sc, res, vis, prio| Request {
            id,
            owner,
            scope: sc,
            pcm: Bytes {
                id: res,
                visibility: vis,
                scope: &pcm_scope,
                data: &pcm,
            },
            priority: prio,
        };
        let (res_a, res_b) = (resource(profile, 0, 81, 1), resource(profile, 0, 82, 1));
        let (scope_a, scope_b) = (
            Scope::normal(profile, 1, 1, res_a.object),
            Scope::normal(profile, 1, 2, res_b.object),
        );
        let req_a = make_req(
            1,
            &owner_a,
            scope_a,
            res_a,
            Visibility::Private,
            Priority::Background,
        );
        let req_b = make_req(
            2,
            &owner_b,
            scope_b,
            res_b,
            Visibility::Private,
            Priority::Foreground,
        );
        let mut session_a = granted_session(&index, &owner_a, scope_a, req_a.access(), expires);
        let mut session_b = granted_session(&index, &owner_b, scope_b, req_b.access(), expires);
        queue
            .jobs
            .start(&host, &mut session_a, req_a, Persistence::Temporary)
            .unwrap();
        queue
            .jobs
            .start(&host, &mut session_b, req_b, Persistence::Temporary)
            .unwrap();

        let mut player = Player::default();
        let load = player.open("high-bitrate.mkv".into()).unwrap().id();
        assert!(player.observe(
            load,
            State {
                paused: false,
                ..State::default()
            }
        ));
        assert_eq!(
            queue.jobs.advance(&host, pressure(&[&player], false)),
            Ok(None)
        );
        assert!(player.observe(
            load,
            State {
                paused: true,
                ..State::default()
            }
        ));
        assert_eq!(
            queue.jobs.advance(&host, pressure(&[&player], true)),
            Ok(Some(Progress {
                id: 2,
                frames: 1,
                total: 3
            }))
        );

        queue.uninstall(&owner_a);
        let model_res_2 = resource(profile, 0, 10, 2);
        let scope_v2 = read_scope(MODEL_V2, expires);
        queue
            .jobs
            .install(
                &host,
                &owner_b,
                model_approval(
                    "sample.detector",
                    "0.0.2",
                    model_res_2,
                    Visibility::PublicReadOnly,
                    MODEL_V2,
                ),
                LICENSE,
                Bytes {
                    id: model_res_2,
                    visibility: Visibility::PublicReadOnly,
                    scope: &scope_v2,
                    data: MODEL_V2,
                },
            )
            .unwrap();
        for frames in [2, 3] {
            assert_eq!(
                queue.jobs.advance(&host, Pressure::Idle),
                Ok(Some(Progress {
                    id: 2,
                    frames,
                    total: 3
                }))
            );
        }
        assert_eq!(
            queue
                .jobs
                .finish(&host, 2, &mut session_b, scope_b, None)
                .unwrap(),
            Counts {
                frames: 3,
                positive: 2
            }
        );

        let mut private_queue = ModelQueue::new(profile, ProfileMode::Normal, 8192).unwrap();
        let priv_res = resource(profile, 7, 50, 1);
        private_queue
            .jobs
            .install(
                &host,
                &owner_b,
                model_approval(
                    "sample.private",
                    "0.0.1",
                    priv_res,
                    Visibility::Private,
                    MODEL_V1,
                ),
                LICENSE,
                Bytes {
                    id: priv_res,
                    visibility: Visibility::Private,
                    scope: &scope_v1,
                    data: MODEL_V1,
                },
            )
            .unwrap();
        let cross_res = resource(profile, 8, 83, 1);
        let cross_scope = Scope::normal(profile, 1, 3, cross_res.object);
        let cross_req = make_req(
            3,
            &owner_b,
            cross_scope,
            cross_res,
            Visibility::Private,
            Priority::Foreground,
        );
        let mut cross_session =
            granted_session(&index, &owner_b, cross_scope, cross_req.access(), expires);
        assert!(matches!(
            private_queue
                .jobs
                .start(&host, &mut cross_session, cross_req, Persistence::Temporary),
            Err(Error::Denied)
        ));

        let mut journal = MemoryJournal::default();
        let pub_res = resource(profile, 0, 84, 1);
        let pub_scope = Scope::normal(profile, 1, 4, pub_res.object);
        let make_pub_req = |id| {
            make_req(
                id,
                &owner_b,
                pub_scope,
                pub_res,
                Visibility::PublicReadOnly,
                Priority::Foreground,
            )
        };
        let pub_req = make_pub_req(4);
        let mut src_session =
            granted_session(&index, &owner_b, pub_scope, pub_req.access(), expires);
        queue
            .jobs
            .start(
                &host,
                &mut src_session,
                pub_req,
                Persistence::Create {
                    journal: &mut journal,
                    recipient: Some(9001),
                },
            )
            .unwrap();
        for _ in 0..3 {
            queue.jobs.advance(&host, Pressure::Idle).unwrap();
        }
        let review = queue
            .jobs
            .review(&host, 4, &src_session, pub_scope)
            .unwrap();
        let mut out_session = Session::enabled(owner_b.clone(), pub_scope);
        for grant in review.grants() {
            out_session
                .grant(&index, Requester::User, grant, expires)
                .unwrap();
        }
        let dispatch = Dispatch {
            scope: pub_scope,
            source: &mut src_session,
            outbound: &mut out_session,
            journal: &mut journal,
        };
        assert_eq!(
            queue
                .jobs
                .send(&host, dispatch, review, |_, _| DeliveryOutcome::Unknown)
                .unwrap(),
            DeliveryOutcome::Unknown
        );
        assert!(matches!(
            queue.jobs.start(
                &host,
                &mut src_session,
                make_pub_req(4),
                Persistence::Resume {
                    journal: &mut journal,
                    recipient: Some(9001)
                }
            ),
            Err(Error::Unknown)
        ));
        queue
            .jobs
            .reconcile(&mut journal, 4, 9001, DeliveryOutcome::Completed)
            .unwrap();

        trust.revoke("sample.model-b", "0.0.1");
        let after_revoke_req = make_pub_req(5);
        let mut revoked_session = granted_session(
            &index,
            &owner_b,
            pub_scope,
            after_revoke_req.access(),
            expires,
        );
        assert!(matches!(
            queue.jobs.start(
                &host,
                &mut revoked_session,
                after_revoke_req,
                Persistence::Temporary
            ),
            Err(Error::Denied)
        ));
    }
}
