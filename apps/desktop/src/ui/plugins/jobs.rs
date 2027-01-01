//! Ordinary Normal-mode local model / data-pack manager and playback-priority
//! CPU queue. Lazily initialized per Normal profile so idle sessions allocate
//! zero queue state or worker threads.
use iris_app::{Phase, Player};
#[cfg(test)]
use iris_plugin_host::{
    ProfileMode,
    grants::Scope,
    highlights::DeliveryOutcome,
    install::ReleaseVerifier,
    jobs::{
        Approval, Bytes, Counts, Dispatch, Error, Host, Journal, Persistence, Progress, Request,
        Review,
    },
    session::Session,
};
use iris_plugin_host::{
    jobs::{Control, Jobs, Pressure},
    manifest::Registration,
};
use std::collections::BTreeMap;

#[cfg(all(test, feature = "devtools"))]
mod devtools_exercise;
#[cfg(all(test, feature = "devtools"))]
pub(in crate::ui::plugins) use devtools_exercise::eligible;

/// Playback in any window always preempts background & foreground CPU model
/// slices so high-bitrate playback stays stutter-free.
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

/// Host-owned Normal-mode local model / data-pack manager backed by
/// `iris_plugin_host::jobs::Jobs`.
pub(super) struct ModelQueue {
    jobs: Jobs,
    controls: BTreeMap<u64, Control>,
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
            controls: BTreeMap::new(),
            last_pressure: Pressure::Idle,
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.jobs.bytes_in_use() == 0 && self.controls.is_empty()
    }

    pub(super) fn note_pressure(&mut self, pressure: Pressure) {
        self.last_pressure = pressure;
    }

    pub(super) fn uninstall(&mut self, owner: &Registration) -> usize {
        let freed = self.jobs.uninstall(owner);
        self.controls
            .retain(|id, _| self.jobs.control(*id).is_some());
        freed
    }

    #[cfg(test)]
    pub(super) fn last_pressure(&self) -> Pressure {
        self.last_pressure
    }

    #[cfg(test)]
    pub(super) fn bytes_in_use(&self) -> usize {
        self.jobs.bytes_in_use()
    }

    #[cfg(test)]
    pub(super) fn reclaimable(&self, owner: &Registration) -> usize {
        self.jobs.reclaimable(owner)
    }

    #[cfg(test)]
    pub(super) fn install(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        owner: &Registration,
        approval: Approval,
        accepted_license: &str,
        file: Bytes<'_>,
    ) -> Result<(), Error> {
        self.jobs
            .install(host, owner, approval, accepted_license, file)
    }

    #[cfg(test)]
    pub(super) fn start(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        session: &mut Session,
        request: Request<'_>,
        persistence: Persistence<'_>,
    ) -> Result<Control, Error> {
        let id = request.id;
        self.jobs.start(host, session, request, persistence)?;
        let control = self.jobs.control(id).ok_or(Error::Changed)?;
        self.controls.insert(id, control.clone());
        Ok(control)
    }

    #[cfg(test)]
    pub(super) fn advance(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        pressure: Pressure,
    ) -> Result<Option<Progress>, Error> {
        self.last_pressure = pressure;
        let progress = self.jobs.advance(host, pressure)?;
        self.controls
            .retain(|id, _| self.jobs.control(*id).is_some());
        Ok(progress)
    }

    #[cfg(test)]
    pub(super) fn finish(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        id: u64,
        session: &mut Session,
        scope: Scope,
        journal: Option<&mut dyn Journal>,
    ) -> Result<Counts, Error> {
        let counts = self.jobs.finish(host, id, session, scope, journal)?;
        self.controls.remove(&id);
        Ok(counts)
    }

    #[cfg(test)]
    pub(super) fn review(
        &self,
        host: &Host<'_, impl ReleaseVerifier>,
        id: u64,
        source: &Session,
        scope: Scope,
    ) -> Result<Review, Error> {
        self.jobs.review(host, id, source, scope)
    }

    #[cfg(test)]
    pub(super) fn send(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        dispatch: Dispatch<'_>,
        review: Review,
        send: impl FnOnce(u64, &[u8]) -> DeliveryOutcome,
    ) -> Result<DeliveryOutcome, Error> {
        let outcome = self.jobs.send(host, dispatch, review, send)?;
        self.controls
            .retain(|id, _| self.jobs.control(*id).is_some());
        Ok(outcome)
    }

    #[cfg(test)]
    pub(super) fn reconcile(
        &self,
        journal: &mut dyn Journal,
        id: u64,
        recipient: u64,
        receipt: DeliveryOutcome,
    ) -> Result<(), Error> {
        self.jobs.reconcile(journal, id, recipient, receipt)
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::ui::plugins::PluginCenter;
    use iris_app::State;
    use iris_base::fs_util::new_file::content_sha256;
    use iris_plugin_host::{
        grants::Requester,
        install::{InstallError, InstallStore, VerifiedRelease, VerifiedSource},
        jobs::{PCM_LINEAR, Priority, ReadPurpose, ReadScope, ResourceId, Visibility},
        manifest::ManifestIndex,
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
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let len = data.len() as u32;
            let nlen = name.len() as u16;
            out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
            out.extend_from_slice(&20_u16.to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes());
            out.extend_from_slice(&0x0021_u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
            central.extend_from_slice(&0x0314_u16.to_le_bytes());
            central.extend_from_slice(&20_u16.to_le_bytes());
            central.extend_from_slice(&0_u16.to_le_bytes());
            central.extend_from_slice(&0_u16.to_le_bytes());
            central.extend_from_slice(&0_u16.to_le_bytes());
            central.extend_from_slice(&0x0021_u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&nlen.to_le_bytes());
            central.extend_from_slice(&0_u16.to_le_bytes());
            central.extend_from_slice(&0_u16.to_le_bytes());
            central.extend_from_slice(&0_u16.to_le_bytes());
            central.extend_from_slice(&0_u16.to_le_bytes());
            central.extend_from_slice(&0_u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        let cd_len = central.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out
    }

    #[derive(Default)]
    struct TestTrust {
        releases: Mutex<Map<(String, String), Result<VerifiedRelease, InstallError>>>,
    }

    impl TestTrust {
        fn allow(&self, id: &str, version: &str, sha256: [u8; 32]) {
            let now = SystemTime::now();
            self.releases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    (id.to_owned(), version.to_owned()),
                    Ok(VerifiedRelease {
                        source: VerifiedSource {
                            repository: "test/models".into(),
                            publisher: "0".repeat(64),
                            official: false,
                        },
                        plugin_id: id.to_owned(),
                        version: version.to_owned(),
                        sha256,
                        valid_until: now + Duration::from_secs(3600),
                    }),
                );
        }

        fn revoke(&self, id: &str, version: &str) {
            self.releases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    (id.to_owned(), version.to_owned()),
                    Err(InstallError::Revoked),
                );
        }
    }

    impl ReleaseVerifier for TestTrust {
        fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError> {
            self.releases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&(id.to_owned(), version.to_owned()))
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
            let current = self.rows.get(&(profile, id)).map(|(rev, _)| *rev);
            if current != expected {
                return Err(Error::Changed);
            }
            let next = current.unwrap_or(0) + 1;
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
            "id": id,
            "name": "Local model consumer",
            "version": "0.0.1",
            "api_version": "0.0.9",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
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
        let review = store.review(&path, trust).unwrap();
        store.install(review, trust).unwrap();
        let package = store.current(id, trust).unwrap().unwrap();
        index.register_installed(&package).unwrap()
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

    fn bytes<'a>(
        id: ResourceId,
        visibility: Visibility,
        scope: &'a ReadScope,
        data: &'a [u8],
    ) -> Bytes<'a> {
        Bytes {
            id,
            visibility,
            scope,
            data,
        }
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

    fn pcm_req<'a>(
        id: u64,
        owner: &'a Registration,
        scope: Scope,
        res: ResourceId,
        pcm: (Visibility, &'a ReadScope, &'a [u8]),
        priority: Priority,
    ) -> Request<'a> {
        Request {
            id,
            owner,
            scope,
            pcm: bytes(res, pcm.0, pcm.1, pcm.2),
            priority,
        }
    }

    fn granted_session(
        index: &ManifestIndex,
        owner: &Registration,
        scope: Scope,
        access: iris_plugin_host::grants::Access,
        expires: Instant,
    ) -> Session {
        let mut session = Session::enabled(owner.clone(), scope);
        session
            .grant(index, Requester::User, access, expires)
            .unwrap();
        session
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

        // Lazy center has zero models allocated initially
        let mut center = PluginCenter::for_profile(ProfileMode::Normal);
        assert!(!center.has_active_models());
        let queue = center.models_mut(profile, 8192).unwrap();
        let host = Host {
            index: &index,
            store: &store,
            trust: &trust,
        };
        let expires = Instant::now() + Duration::from_secs(60);
        let model_res_1 = resource(profile, 0, 10, 1);
        let scope_v1 = read_scope(MODEL_V1, expires);
        let v1_bytes = || bytes(model_res_1, Visibility::PublicReadOnly, &scope_v1, MODEL_V1);
        let approval_v1 = model_approval(
            "sample.detector",
            "0.0.1",
            model_res_1,
            Visibility::PublicReadOnly,
            MODEL_V1,
        );

        // 1. SHA-256 verification, license acceptance & byte quota
        let mut bad_sha = approval_v1.clone();
        bad_sha.sha256[0] ^= 0xff;
        assert_eq!(
            queue.install(&host, &owner_a, bad_sha, LICENSE, v1_bytes()),
            Err(Error::Digest)
        );
        assert_eq!(
            queue.install(
                &host,
                &owner_a,
                approval_v1.clone(),
                "WRONG-LICENSE",
                v1_bytes(),
            ),
            Err(Error::License)
        );
        let mut tiny = ModelQueue::new(profile, ProfileMode::Normal, 8).unwrap();
        assert_eq!(
            tiny.install(&host, &owner_a, approval_v1.clone(), LICENSE, v1_bytes()),
            Err(Error::Budget)
        );

        // 2. PublicReadOnly dedup across sibling plugins A and B
        queue
            .install(&host, &owner_a, approval_v1.clone(), LICENSE, v1_bytes())
            .unwrap();
        let after_a = queue.bytes_in_use();
        queue
            .install(&host, &owner_b, approval_v1, LICENSE, v1_bytes())
            .unwrap();
        assert_eq!(queue.bytes_in_use(), after_a);
        assert_eq!(queue.reclaimable(&owner_a), 0);

        // 3. Start jobs for A (Background) and B (Foreground); verify playback
        //    priority preemption + active job version pinning across A uninstall
        //    and B model upgrade to v0.0.2.
        let pcm: Vec<u8> = [100_i16, -101, 200]
            .into_iter()
            .flat_map(|n| n.to_le_bytes().repeat(320))
            .collect();
        let pcm_scope = read_scope(&pcm, expires);
        let res_a = resource(profile, 0, 81, 1);
        let res_b = resource(profile, 0, 82, 1);
        let scope_a = Scope::normal(profile, 1, 1, res_a.object);
        let scope_b = Scope::normal(profile, 1, 2, res_b.object);
        let req_a = pcm_req(
            1,
            &owner_a,
            scope_a,
            res_a,
            (Visibility::Private, &pcm_scope, &pcm),
            Priority::Background,
        );
        let req_b = pcm_req(
            2,
            &owner_b,
            scope_b,
            res_b,
            (Visibility::Private, &pcm_scope, &pcm),
            Priority::Foreground,
        );
        let mut session_a = granted_session(&index, &owner_a, scope_a, req_a.access(), expires);
        let mut session_b = granted_session(&index, &owner_b, scope_b, req_b.access(), expires);
        let _ctl_a = queue
            .start(&host, &mut session_a, req_a, Persistence::Temporary)
            .unwrap();
        let _ctl_b = queue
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
        assert!(pressure(&[&player], false) == Pressure::Playback);
        assert_eq!(queue.advance(&host, pressure(&[&player], false)), Ok(None));

        // Pause playback -> Interactive runs Foreground (B) first
        assert!(player.observe(
            load,
            State {
                paused: true,
                ..State::default()
            }
        ));
        assert_eq!(
            queue.advance(&host, pressure(&[&player], true)),
            Ok(Some(Progress {
                id: 2,
                frames: 1,
                total: 3,
            }))
        );

        // Uninstall A and upgrade B's model to v0.0.2 while B's job 2 is active
        queue.uninstall(&owner_a);
        let model_res_2 = resource(profile, 0, 10, 2);
        let scope_v2 = read_scope(MODEL_V2, expires);
        queue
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
                bytes(model_res_2, Visibility::PublicReadOnly, &scope_v2, MODEL_V2),
            )
            .unwrap();
        for frames in [2, 3] {
            assert_eq!(
                queue.advance(&host, Pressure::Idle),
                Ok(Some(Progress {
                    id: 2,
                    frames,
                    total: 3,
                }))
            );
        }
        // Active job 2 stayed pinned to v0.0.1 weights (`[-100, 1, 0]` -> 2 positives)
        let counts = queue
            .finish(&host, 2, &mut session_b, scope_b, None)
            .unwrap();
        assert_eq!(
            counts,
            Counts {
                frames: 3,
                positive: 2,
            }
        );

        // 4. Private input isolation: private model for account 7 rejects input from account 8
        let mut private_queue = ModelQueue::new(profile, ProfileMode::Normal, 8192).unwrap();
        let priv_model_res = resource(profile, 7, 50, 1);
        private_queue
            .install(
                &host,
                &owner_b,
                model_approval(
                    "sample.private",
                    "0.0.1",
                    priv_model_res,
                    Visibility::Private,
                    MODEL_V1,
                ),
                LICENSE,
                bytes(priv_model_res, Visibility::Private, &scope_v1, MODEL_V1),
            )
            .unwrap();
        let cross_account_res = resource(profile, 8, 83, 1);
        let cross_scope = Scope::normal(profile, 1, 3, cross_account_res.object);
        let cross_req = pcm_req(
            3,
            &owner_b,
            cross_scope,
            cross_account_res,
            (Visibility::Private, &pcm_scope, &pcm),
            Priority::Foreground,
        );
        let mut cross_session =
            granted_session(&index, &owner_b, cross_scope, cross_req.access(), expires);
        assert!(matches!(
            private_queue.start(&host, &mut cross_session, cross_req, Persistence::Temporary),
            Err(Error::Denied)
        ));

        // 5. Unknown external outcome dedup + revocation blocking across restarts
        let mut journal = MemoryJournal::default();
        let pub_res = resource(profile, 0, 84, 1);
        let pub_scope = Scope::normal(profile, 1, 4, pub_res.object);
        let make_pub_req = |id| {
            pcm_req(
                id,
                &owner_b,
                pub_scope,
                pub_res,
                (Visibility::PublicReadOnly, &pcm_scope, &pcm),
                Priority::Foreground,
            )
        };
        let pub_req = make_pub_req(4);
        let mut src_session =
            granted_session(&index, &owner_b, pub_scope, pub_req.access(), expires);
        queue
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
            queue.advance(&host, Pressure::Idle).unwrap();
        }
        let review = queue.review(&host, 4, &src_session, pub_scope).unwrap();
        let mut out_session = Session::enabled(owner_b.clone(), pub_scope);
        for grant in review.grants() {
            out_session
                .grant(&index, Requester::User, grant, expires)
                .unwrap();
        }
        let outcome = queue
            .send(
                &host,
                Dispatch {
                    scope: pub_scope,
                    source: &mut src_session,
                    outbound: &mut out_session,
                    journal: &mut journal,
                },
                review,
                |_, _| DeliveryOutcome::Unknown,
            )
            .unwrap();
        assert_eq!(outcome, DeliveryOutcome::Unknown);

        // Attempting to resume an Unknown-outcome delivery is blocked (zero duplicate send!)
        assert!(matches!(
            queue.start(
                &host,
                &mut src_session,
                make_pub_req(4),
                Persistence::Resume {
                    journal: &mut journal,
                    recipient: Some(9001),
                },
            ),
            Err(Error::Unknown)
        ));
        // Explicit receipt closes the uncertain operation permanently
        queue
            .reconcile(&mut journal, 4, 9001, DeliveryOutcome::Completed)
            .unwrap();

        // Revoking owner_b immediately blocks further model work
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
            queue.start(
                &host,
                &mut revoked_session,
                after_revoke_req,
                Persistence::Temporary
            ),
            Err(Error::Denied)
        ));
        let _ = queue.last_pressure();
    }
}
