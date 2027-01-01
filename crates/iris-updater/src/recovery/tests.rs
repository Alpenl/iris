//! Disposable files only. The test key never participates in a product feed.
use super::packages::sha256;
use super::*;
use crate::tests::{public_key, sign_manifest};
use ring::signature::Ed25519KeyPair;
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;

const MANIFEST: &str = "https://github.com/fixture/next/releases/download/test/feed.json";
const ORIGINAL: &[u8] = b"synthetic version four";
const FULL: &[u8] = b"synthetic version eight";
const REPAIR: &[u8] = b"synthetic repaired version twelve";
const EDITED: &[u8] = b"edited after upgrade";
const NEW: &[u8] = b"created after upgrade";
const BROKEN: &[u8] = b"broken ctrl";
use super::{TEST_READY as READY, test_host_target as target};

// Derive the expected digest from fixed signed inputs, never from whichever
// program directory happens to be present after an interruption.
fn expected_tree(bytes: &[u8]) -> Digest {
    let hex = crate::delta::hex_encode(&sha256(bytes));
    sha256(format!("F\tprogram\t{}\t{hex}\n", bytes.len()).as_bytes())
}

fn tree(root: &Path) -> Digest {
    let hex = crate::delta::compute_dir_canonical_tree_sha256(root).unwrap();
    std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
}

struct Lab {
    root: PathBuf,
    requests: Vec<&'static str>,
    failure: Option<Failure>,
    crash: bool,
}

impl Lab {
    fn existing(root: &Path) -> Self {
        Self {
            root: root.canonicalize().unwrap(),
            requests: vec![],
            failure: None,
            crash: false,
        }
    }

    fn fresh(root: &Path) -> Self {
        let lab = Self::existing(root);
        for slot in ["control", "p4", "d7"] {
            fs::create_dir(lab.root.join(slot)).unwrap();
        }
        for (path, content) in [
            ("p4/program", ORIGINAL),
            ("full", FULL),
            ("repair", REPAIR),
            ("delta", BROKEN),
            ("d7/work", b"existing work"),
            ("d7/cache", b"cache"),
            ("d7/model", b"model"),
            ("d7/media", b"original"),
            ("d7/grants", b"obsolete"),
            ("d7/format", b"1"),
        ] {
            fs::write(lab.root.join(path), content).unwrap();
        }
        lab
    }

    fn control(&self) -> PathBuf {
        self.root.join("control")
    }

    fn old(&self) -> Pair {
        Pair {
            program: Program {
                sequence: 4,
                tree: expected_tree(ORIGINAL),
            },
            data: Data {
                profile: 10,
                generation: 7,
                format: 1,
            },
        }
    }

    fn initialize(&mut self) -> Coordinator {
        Coordinator::initialize(&self.control(), target(), Mode::Online, self.old(), self).unwrap()
    }

    fn release(&self) -> Release {
        let package = |name: &str, input: &[u8]| Package {
            url: MANIFEST.replace("feed.json", name),
            sha256: sha256(input),
            size: input.len() as u64,
        };
        Release {
            target: target(),
            program: Program {
                sequence: 8,
                tree: expected_tree(FULL),
            },
            data_format: 2,
            full: package("full", FULL),
            delta: Some(Delta {
                base: self.old().program,
                package: package("delta", BROKEN),
            }),
        }
    }

    fn upgraded(&self) -> Pair {
        Pair {
            program: self.release().program,
            data: Data {
                profile: 10,
                generation: 9,
                format: 2,
            },
        }
    }

    fn repair_release(&self) -> Release {
        let mut release = self.release();
        release.program = Program {
            sequence: 12,
            tree: expected_tree(REPAIR),
        };
        release.full = Package {
            url: MANIFEST.replace("feed.json", "repair"),
            sha256: sha256(REPAIR),
            size: REPAIR.len() as u64,
        };
        release.delta.as_mut().unwrap().base = self.upgraded().program;
        release
    }

    fn check(
        &mut self,
        coordinator: &mut Coordinator,
        policy: Policy,
        release: Release,
    ) -> Result<Offer> {
        self.request(coordinator, policy, Request::Automatic, release)
    }

    fn request(
        &mut self,
        coordinator: &mut Coordinator,
        policy: Policy,
        request: Request,
        release: Release,
    ) -> Result<Offer> {
        let key = Ed25519KeyPair::from_seed_unchecked(&[93; 32]).unwrap();
        let feed = Feed {
            policy,
            pinned_url: MANIFEST,
            next_keys: &[public_key(&key)],
        };
        let body = signed_fixture(&release);
        let signature = sign_manifest(&key, &body);
        let signed = Signed {
            source_url: MANIFEST,
            bytes: &body,
            signature: &signature,
        };
        coordinator.check(
            &feed,
            request,
            signed,
            |bytes| {
                assert_eq!(bytes, signed_fixture(&release));
                Ok(release)
            },
            self,
        )
    }

    fn stage(&mut self, coordinator: &mut Coordinator) -> Result<Staged> {
        let offer = self.check(coordinator, Policy::PreDownload, self.release())?;
        coordinator.stage(offer, self)
    }

    fn validate_profile(&self, data: Data) -> Result<()> {
        let dir = self.root.join(format!("d{}", data.generation));
        if data.profile != 10
            || !matches!((data.generation, data.format), (7, 1) | (9, 2))
            || !dir.join("work").is_file()
            || fs::read_to_string(dir.join("format"))? != data.format.to_string()
        {
            return Err(Failure::BadProfile);
        }
        Ok(())
    }
}

// A test-only projection that binds every tested field to the signed bytes.
// The production updater never guesses the encoding of a Next manifest.
fn signed_fixture(release: &Release) -> Vec<u8> {
    let package = |p: &Package| serde_json::json!([p.url, p.size, p.sha256]);
    let delta = release
        .delta
        .as_ref()
        .map(|d| (d.base.sequence, d.base.tree, package(&d.package)));
    serde_json::to_vec(&(
        &release.target,
        release.program.sequence,
        release.program.tree,
        release.data_format,
        package(&release.full),
        delta,
    ))
    .unwrap()
}

impl Authorization for Lab {
    fn authorize(&mut self, program: Program) -> Result<()> {
        if self.root.join("revoked").try_exists()? {
            Err(Failure::Trust)
        } else if self
            .root
            .join(format!("withdrawn-{}", program.sequence))
            .try_exists()?
        {
            Err(Failure::ProgramRevoked)
        } else {
            Ok(())
        }
    }
}

impl Artifacts for Lab {
    fn reserve(&mut self, _: Program, _: u32, _: u64) -> Result<()> {
        if self.failure == Some(Failure::NoSpace) {
            Err(Failure::NoSpace)
        } else {
            Ok(())
        }
    }
    fn check_base(&mut self, expected: Program) -> Result<()> {
        assert_eq!(self.authorize(expected), Ok(()));
        if expected == self.old().program && tree(&self.root.join("p4")) == expected.tree {
            Ok(())
        } else {
            Err(Failure::ChangedBase)
        }
    }
    fn package(&mut self, package: &Package) -> Result<File> {
        let name = match package.url.rsplit('/').next() {
            Some("delta") => "delta",
            Some("full") => "full",
            Some("repair") => "repair",
            _ => panic!("unexpected package"),
        };
        self.requests.push(name);
        if self.failure == Some(Failure::Cancelled) {
            return Err(Failure::Cancelled);
        }
        if self.failure == Some(Failure::ProgramRevoked) {
            fs::write(self.root.join("withdrawn-4"), b"withdrawn during transfer")?;
        }
        Ok(crate::open_regular_nofollow(&self.root.join(name))?)
    }
    fn rebuild(
        &mut self,
        input: &mut File,
        base: Option<Program>,
        target: Program,
    ) -> Result<Digest> {
        let mut bytes = vec![];
        input.read_to_end(&mut bytes)?;
        if let Some(expected) = base {
            assert_eq!(self.authorize(expected), Ok(()));
            let old = fs::read(self.root.join("p4/program"))?;
            bytes = crate::apply_binary_patch(&old, &bytes, &[], &[], FULL.len())
                .map_err(|_| Failure::DamagedPackage)?;
        }
        let slot = self.root.join(format!("p{}", target.sequence));
        if slot.try_exists()? {
            // A retried repair may reuse an identical, reverified immutable slot.
            if fs::read(slot.join("program"))? != bytes {
                return Err(Failure::Trust);
            }
        } else {
            fs::create_dir(&slot)?;
            fs::write(slot.join("program"), bytes)?;
        }
        Ok(tree(&slot))
    }
    fn verify_platform(&mut self, _: Program) -> Result<()> {
        if self.failure == Some(Failure::Trust) {
            Err(Failure::Trust)
        } else {
            Ok(())
        }
    }
}

impl Launcher for Lab {
    fn validate(&mut self, pair: Pair) -> Result<()> {
        assert_eq!(self.authorize(pair.program), Ok(()));
        let program = self.root.join(format!("p{}", pair.program.sequence));
        if !program.is_dir() || pair.program.tree != tree(&program) {
            return Err(Failure::Trust);
        }
        if self.failure == Some(Failure::InvalidRecord) {
            fs::write(
                self.control().join("update-pair.json"),
                b"changed during launch",
            )?;
        }
        if !matches!(
            (pair.program.sequence, pair.data.generation),
            (4, 7) | (8 | 12, 9)
        ) {
            return Err(Failure::BadProfile);
        }
        self.validate_profile(pair.data)
    }
    fn authorize_repair_source(&mut self, protected: Pair) -> Result<()> {
        if protected != self.upgraded()
            || self.authorize(protected.program) != Err(Failure::ProgramRevoked)
        {
            return Err(Failure::Trust);
        }
        self.validate_profile(protected.data)
    }
    fn migrate_copy(&mut self, source: Data, format: u32) -> Result<u64> {
        assert_eq!(source, self.old().data);
        let data = self.root.join("d9");
        fs::create_dir(&data)?;
        fs::copy(self.root.join("d7/work"), data.join("work"))?;
        fs::write(data.join("format"), format.to_string())?;
        Ok(9)
    }
    fn validate_migration(&mut self, source: Data, candidate: Data) -> Result<()> {
        let work = |data: Data| fs::read(self.root.join(format!("d{}/work", data.generation)));
        if work(source)? != work(candidate)? {
            return Err(Failure::BadProfile);
        }
        Ok(())
    }
    fn probe(&mut self, pair: Pair) -> Result<Health> {
        self.validate(pair)?;
        let work = self.root.join(format!("d{}/work", pair.data.generation));
        let mut file = File::options().read(true).write(true).open(work)?;
        let mut content = vec![];
        file.read_to_end(&mut content)?;
        let expected = if pair.program.sequence == 12 {
            EDITED
        } else {
            b"existing work"
        };
        if self.crash {
            std::process::exit(restarts::INTERRUPTED);
        }
        if self.failure == Some(Failure::BadProfile) {
            // The candidate still passes its own probe, but the protected
            // source is no longer readable as the recorded generation.
            assert_eq!(pair, self.upgraded());
            fs::write(self.root.join("d7/format"), b"unknown")?;
        }
        Ok(Health {
            main_window: self.failure != Some(Failure::Unhealthy),
            data_read_write: content == expected,
            native_backend: true,
        })
    }
    fn disable_failed_extension(&mut self) -> Result<()> {
        unreachable!()
    }
}

#[test]
fn failed_trust_or_policy_never_exposes_an_offer() {
    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let mut c = lab.initialize();
    let key = Ed25519KeyPair::from_seed_unchecked(&[29; 32]).unwrap();
    let feed = Feed {
        policy: Policy::Notify,
        pinned_url: MANIFEST,
        next_keys: &[public_key(&key)],
    };
    for bad in [
        Feed {
            next_keys: &[],
            ..feed
        },
        Feed {
            pinned_url: crate::DEFAULT_LATEST_JSON_URL,
            ..feed
        },
    ] {
        assert_eq!(c.action(&bad, Request::Automatic), Err(Failure::Trust));
    }
    assert_eq!(c.action(&feed, Request::Automatic), Ok(Action::Notify));
    let body = b"signed bytes";
    let signature = sign_manifest(&key, body);
    for (source_url, bytes, sig) in [
        (MANIFEST, &body[..], &[][..]),
        (MANIFEST, b"changed", signature.as_slice()),
        (crate::DEFAULT_LATEST_JSON_URL, body, signature.as_slice()),
        (
            crate::DEFAULT_GITHUB_API_LATEST_URL,
            body,
            signature.as_slice(),
        ),
    ] {
        let signed = Signed {
            source_url,
            bytes,
            signature: sig,
        };
        assert!(matches!(
            c.check(
                &feed,
                Request::Automatic,
                signed,
                |_| unreachable!(),
                &mut lab
            ),
            Err(Failure::Trust)
        ));
    }
    for change in 0..10 {
        let mut r = lab.release();
        match change {
            0 => r.target.app_id = "io.github.alpenl.iris".into(),
            1 => r.target.channel = "stable".into(),
            2 => r.target.platform = if cfg!(windows) { "macos" } else { "windows" }.into(),
            3 => {
                r.target.arch = if r.target.arch == "x86_64" {
                    "arm64"
                } else {
                    "x86_64"
                }
                .into()
            }
            4 => r.target.install_type = "windows-setup".into(),
            5 => r.target.repository = "other/next".into(),
            6 => r.full.url = MANIFEST.replace("feed.json", "%2E%2E/other"),
            7 => r.full.size = crate::apply::MAX_ARCHIVE_BYTES + 1,
            8 => r.full.url = MANIFEST.to_owned(),
            _ => r.delta.as_mut().unwrap().package.url = crate::DEFAULT_LATEST_JSON_URL.into(),
        }
        assert!(matches!(
            lab.check(&mut c, Policy::Notify, r),
            Err(Failure::Trust)
        ));
    }
    assert!(matches!(
        lab.check(&mut c, Policy::Disabled, lab.release()),
        Err(Failure::Disabled)
    ));
    let offer = lab.check(&mut c, Policy::Notify, lab.release()).unwrap();
    assert_eq!(offer.action(), Action::Notify);
    assert!(matches!(c.stage(offer, &mut lab), Err(Failure::Disabled)));
    assert!(lab.requests.is_empty());
    assert_eq!(c.resume(&mut lab).unwrap(), Startup::Active(lab.old()));
}

#[test]
fn reopening_offline_cannot_install_a_ticket_acquired_online() {
    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let mut online = lab.initialize();
    let staged = lab.stage(&mut online).unwrap();
    drop(online);

    let mut offline = Coordinator::open(&lab.control(), target(), Mode::Offline).unwrap();
    let selector = lab.control().join("update-pair.json");
    let before = fs::read(&selector).unwrap();
    assert_eq!(
        offline.install(staged, READY, &mut lab),
        Err(Failure::Disabled)
    );
    assert_eq!(fs::read(selector).unwrap(), before);
    assert!(!lab.root.join("d9").exists());
    assert_eq!(
        offline.resume(&mut lab).unwrap(),
        Startup::Active(lab.old())
    );
}

#[test]
fn first_launch_failure_reopens_both_old_slots_without_replaying_older_feeds() {
    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let mut c = lab.initialize();
    let stage = lab.stage(&mut c).unwrap();
    assert_eq!(lab.requests, ["delta", "full"]);
    lab.failure = Some(Failure::Unhealthy);
    assert_eq!(c.install(stage, READY, &mut lab), Err(Failure::Unhealthy));
    drop(c);
    let mut reopened = Coordinator::open(&lab.control(), target(), Mode::Online).unwrap();
    assert_eq!(
        reopened.resume(&mut lab).unwrap(),
        Startup::Active(lab.old())
    );
    for sequence in [4, 6, 8] {
        let mut other = lab.release();
        other.program = Program {
            sequence,
            tree: [3; 32],
        };
        assert!(matches!(
            lab.check(&mut reopened, Policy::Notify, other),
            Err(Failure::Replay)
        ));
    }
    assert!(
        lab.check(&mut reopened, Policy::Notify, lab.release())
            .is_ok()
    );
    assert_eq!(
        fs::read(lab.root.join("d7/work")).unwrap(),
        b"existing work"
    );
}

#[test]
fn commit_protects_new_records_and_honors_live_revocations() {
    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let mut c = lab.initialize();
    let staged = lab.stage(&mut c).unwrap();
    let next = c.install(staged, READY, &mut lab).unwrap();
    assert_eq!(next.program.sequence, 8);
    for name in ["media", "cache", "model", "grants"] {
        assert!(
            lab.root.join("d7").join(name).is_file() && !lab.root.join("d9").join(name).exists()
        );
    }
    fs::write(lab.root.join("d9/after-commit"), b"new work").unwrap();
    fs::write(lab.root.join("d9/work"), b"revised work").unwrap();
    drop(c);
    let mut reopened = Coordinator::open(&lab.control(), target(), Mode::Offline).unwrap();
    assert_eq!(reopened.resume(&mut lab).unwrap(), Startup::Active(next));
    assert!(matches!(lab.stage(&mut reopened), Err(Failure::Disabled)));
    fs::write(lab.root.join("revoked"), b"device and grants").unwrap();
    let repair = Startup::Repair {
        protected: next,
        retained: Some(lab.old()),
        reason: Failure::Trust,
    };
    assert_eq!(reopened.resume(&mut lab).unwrap(), repair);
    assert_eq!(reopened.resume(&mut lab).unwrap(), repair);
    assert_eq!(
        fs::read(lab.root.join("d9/after-commit")).unwrap(),
        b"new work"
    );
    assert_eq!(fs::read(lab.root.join("d9/work")).unwrap(), b"revised work");
    assert_eq!(
        fs::read(lab.root.join("d7/work")).unwrap(),
        b"existing work"
    );
}

#[test]
fn cancellation_space_and_signature_failures_stop_without_switch() {
    for (failure, expected) in [
        (Failure::Cancelled, 1),
        (Failure::NoSpace, 0),
        (Failure::Trust, 2),
        (Failure::DamagedPackage, 2),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut lab = Lab::fresh(temp.path());
        let mut c = lab.initialize();
        if failure == Failure::DamagedPackage {
            fs::write(lab.root.join("full"), vec![0; FULL.len()]).unwrap();
        }
        lab.failure = Some(failure);
        assert_eq!(lab.stage(&mut c).err(), Some(failure));
        assert_eq!(lab.requests.len(), expected);
        assert_eq!(c.resume(&mut lab).unwrap(), Startup::Active(lab.old()));
        assert!(!lab.root.join("d9").exists());
    }
}

#[test]
fn withdrawals_block_pending_transfers_and_previously_verified_archives() {
    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let mut c = lab.initialize();
    lab.failure = Some(Failure::ProgramRevoked);
    assert_eq!(lab.stage(&mut c).err(), Some(Failure::ProgramRevoked));
    assert_eq!(lab.requests, ["delta"]);
    assert!(!lab.root.join("p8").exists());
    assert!(!lab.root.join("d9").exists());
    assert!(matches!(
        c.resume(&mut lab).unwrap(),
        Startup::Repair {
            reason: Failure::ProgramRevoked,
            ..
        }
    ));

    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let mut c = lab.initialize();
    let stage = lab.stage(&mut c).unwrap();
    fs::write(lab.root.join("withdrawn-8"), b"withdrawn after prefetch").unwrap();
    assert_eq!(
        c.install(stage, READY, &mut lab),
        Err(Failure::ProgramRevoked)
    );
    assert_eq!(lab.stage(&mut c).err(), Some(Failure::ProgramRevoked));
    assert_eq!(lab.requests, ["delta", "full"]);
    assert_eq!(c.resume(&mut lab).unwrap(), Startup::Active(lab.old()));
    assert!(!lab.root.join("d9").exists());
}

#[test]
fn selector_changed_during_program_validation_cannot_authorize_a_launch() {
    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let mut c = lab.initialize();
    lab.failure = Some(Failure::InvalidRecord);
    assert!(c.resume(&mut lab).is_err());
    assert_eq!(
        fs::read(lab.control().join("update-pair.json")).unwrap(),
        b"changed during launch"
    );
    assert_eq!(
        fs::read(lab.root.join("d7/work")).unwrap(),
        b"existing work"
    );
}

#[test]
fn restricted_and_managed_installs_never_open_the_journal() {
    let temp = tempfile::tempdir().unwrap();
    let lab = Lab::fresh(temp.path());
    for (platform, arch, kind) in [
        ("macos", "arm64", "store"),
        ("linux", "x86_64", "package-manager"),
        ("linux", "x86_64", "linux-extracted"),
        ("linux", "arm64", "linux-appimage"),
    ] {
        let mut external = target();
        external.platform = platform.into();
        external.arch = arch.into();
        external.install_type = kind.into();
        assert!(matches!(
            Coordinator::open(&lab.control(), external, Mode::Online),
            Err(Failure::Disabled)
        ));
    }
    assert!(matches!(
        Coordinator::open(&lab.control(), target(), Mode::Restricted),
        Err(Failure::Disabled)
    ));
    let legacy = Target {
        repository: "Alpenl/iris".into(),
        ..target()
    };
    assert!(matches!(
        Coordinator::open(&lab.control(), legacy, Mode::Online),
        Err(Failure::Trust)
    ));
    assert_eq!(fs::read_dir(lab.control()).unwrap().count(), 0);
}

#[test]
fn stale_tickets_and_corrupt_or_substituted_selectors_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let mut c = lab.initialize();
    assert!(Coordinator::open(&lab.control(), target(), Mode::Online).is_err());
    let stage = lab.stage(&mut c).unwrap();
    let mut newer = lab.release();
    newer.program.sequence += 1;
    lab.check(&mut c, Policy::Notify, newer).unwrap();
    assert_eq!(c.install(stage, READY, &mut lab), Err(Failure::Replay));
    let file = lab.control().join("update-pair.json");
    fs::write(&file, b"{").unwrap();
    assert!(c.resume(&mut lab).is_err());
    // Hold a duplicate descriptor to the same open file description (matching a
    // concurrent Unix fork before O_CLOEXEC exec) across drop to confirm Drop
    // explicitly unlocks the OS file lock rather than relying on last-close.
    let _inherited_fd = c.journal.clone_lock();
    drop(c);
    assert_eq!(
        Coordinator::open(&lab.control(), target(), Mode::Online).map(|_| ()),
        Err(Failure::InvalidRecord)
    );
    assert!(
        Coordinator::initialize(&lab.control(), target(), Mode::Online, lab.old(), &mut lab)
            .is_err()
    );
    assert_eq!(fs::read(file).unwrap(), b"{");
}

mod inspection;
mod restarts;
