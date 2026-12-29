//! The updater, the editor and each recovery pass run in separate instances
//! of the current test binary. No worker receives the previous one's result.
use super::*;
use engine::Pending;
use std::process::{self, Command, Stdio};
use std::time::{Duration, Instant};

const ROLE: &str = "IRIS_RECOVERY_TEST_ROLE";
pub(super) const INTERRUPTED: i32 = 85;
const PREFIX: &str = "iris-recovery-";
// None of the expected results is a normal test runner exit. An empty test
// selection, a panic and a timeout must all fail the parent.
const UNCHANGED: i32 = 41;
const PREPARED: i32 = 42;
const TRIAL: i32 = 43;
const COMMITTED: i32 = 44;
const WITHDRAWN: i32 = 45;
const REPAIR_TRIAL: i32 = 46;
const REPAIRED: i32 = 47;
const DENIED: i32 = 48;
const BAD_DATA: i32 = 49;
const INVALID_RECORD: i32 = 50;

fn run(root: &Path, role: &str, expected: i32) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "recovery::tests::restarts::cross_process_recovery",
            "--nocapture",
        ])
        .current_dir(root)
        .env_clear()
        .envs(
            [
                "SystemRoot",
                "TEMP",
                "TMP",
                "TMPDIR",
                "PATH",
                "LD_LIBRARY_PATH",
                "DYLD_LIBRARY_PATH",
            ]
            .into_iter()
            .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
        )
        .env(ROLE, role)
        .env("IRIS_RECOVERY_TEST_DIR", root.file_name().unwrap())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(expected), "failed in {role}");
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timed out in {role}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn write_until_interruption(root: &Path, role: &str) -> ! {
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    let mut lab = Lab::fresh(root);
    let mut c = lab.initialize();
    if role == "no-space" {
        lab.failure = Some(Failure::NoSpace);
        assert_eq!(lab.stage(&mut c).err(), Some(Failure::NoSpace));
        process::exit(INTERRUPTED);
    }
    let stage = lab.stage(&mut c).unwrap();
    assert_eq!(lab.requests, ["delta", "full"]);
    if role == "prepared" {
        // Exercise the actual transition and journal callback, then stop
        // between the two publications, before the launcher gets control.
        let offer = stage.offer();
        c.check_current(offer).unwrap();
        let _ = c.journal.state().unwrap().install(
            offer.program(),
            offer.format(),
            stage.source,
            READY,
            &mut lab,
            |s| {
                assert!(matches!(s.pending, Some(Pending::Prepared(_))));
                c.journal.publish(s)?;
                process::exit(INTERRUPTED)
            },
        );
        panic!("did not reach the prepared record");
    }
    lab.crash = role == "trial";
    if role == "failed-trial" {
        lab.failure = Some(Failure::Unhealthy);
    } else if role == "damaged-source" {
        lab.failure = Some(Failure::BadProfile);
    }
    let installed = c.install(stage, READY, &mut lab);
    match role {
        "committed" => assert_eq!(installed.unwrap().program.sequence, 8),
        "failed-trial" => assert_eq!(installed, Err(Failure::Unhealthy)),
        "damaged-source" => assert_eq!(installed, Err(Failure::BadProfile)),
        _ => panic!("unexpected return from {role}"),
    }
    // Deliberately bypass Drop while both the control lock and the selector
    // are live. Only the parent owns and cleans the temporary directory.
    process::exit(INTERRUPTED)
}

fn reopen(lab: &Lab) -> Coordinator {
    Coordinator::open(&lab.control(), target(), Mode::Offline).unwrap()
}

fn edit_then_exit(root: &Path, after_interruption: bool) -> ! {
    let mut lab = Lab::existing(root);
    let mut c = reopen(&lab);
    assert_eq!(
        c.journal.state().unwrap().pending.is_some(),
        after_interruption
    );
    let Startup::Active(pair) = c.resume(&mut lab).unwrap() else {
        panic!("no active pair")
    };
    assert_eq!(
        pair,
        if after_interruption {
            lab.old()
        } else {
            lab.upgraded()
        }
    );
    assert_eq!(c.journal.baseline().unwrap(), pair);
    let data = root.join(format!("d{}", pair.data.generation));
    fs::write(data.join("work"), EDITED).unwrap();
    fs::write(data.join("new-work"), NEW).unwrap();
    fs::write(data.join("attachment"), [0, 0xff, 0x17, 0x44]).unwrap();
    process::exit(INTERRUPTED)
}

fn check_work(data: &Path) {
    assert_eq!(fs::read(data.join("work")).unwrap(), EDITED);
    assert_eq!(fs::read(data.join("new-work")).unwrap(), NEW);
    assert_eq!(
        fs::read(data.join("attachment")).unwrap(),
        [0, 0xff, 0x17, 0x44]
    );
}

fn check_edits(root: &Path) {
    check_work(&root.join("d9"));
    assert_eq!(fs::read(root.join("d7/work")).unwrap(), b"existing work");
    assert_eq!(fs::read(root.join("d7/media")).unwrap(), b"original");
    for excluded in ["media", "cache", "model", "grants"] {
        assert!(!root.join("d9").join(excluded).exists());
    }
}

// Every restart uses this same worker. It receives neither an expected
// transition nor a previous exit status. Inspect the real persisted state
// before resume consumes the pending phase, then verify the public decision.
fn recover(root: &Path) -> ! {
    let mut lab = Lab::existing(root);
    let mut c = match Coordinator::open(&lab.control(), target(), Mode::Offline) {
        Err(Failure::InvalidRecord) => process::exit(INVALID_RECORD),
        other => other.unwrap(),
    };
    let before = c.journal.state().unwrap();
    let startup = c.resume(&mut lab).unwrap();
    let after = c.journal.state().unwrap();
    assert_eq!(after.active, before.active);
    assert_eq!(after.retained, before.retained);
    assert!(lab.requests.is_empty());

    let first = lab.old();
    let next = lab.upgraded();
    let fixed = Pair {
        program: lab.repair_release().program,
        data: next.data,
    };
    let code = match startup {
        Startup::Active(pair) => {
            assert_eq!(pair, before.active);
            assert!(after.pending.is_none());
            if pair == first {
                assert!(before.retained.is_none());
                assert!(
                    c.journal
                        .current(8, sha256(&signed_fixture(&lab.release())))
                );
                match before.pending {
                    None => UNCHANGED,
                    Some(Pending::Prepared(p)) if p == next => PREPARED,
                    Some(Pending::Trial(p)) if p == next => TRIAL,
                    _ => panic!("unexpected uncommitted pair"),
                }
            } else if pair == next {
                assert_eq!(before.retained, Some(first));
                assert!(before.pending.is_none());
                COMMITTED
            } else {
                assert_eq!(pair, fixed);
                assert_eq!(before.retained, Some(next));
                assert!(before.pending.is_none());
                assert_eq!(lab.authorize(next.program), Err(Failure::ProgramRevoked));
                assert!(
                    c.journal
                        .current(12, sha256(&signed_fixture(&lab.repair_release())))
                );
                check_edits(root);
                REPAIRED
            }
        }
        Startup::Repair {
            protected,
            retained,
            reason,
        } => {
            assert_eq!(protected, before.active);
            assert_eq!(retained, before.retained);
            if reason != Failure::ProgramRevoked {
                assert_eq!(after, before);
            }
            match reason {
                Failure::Trust => DENIED,
                Failure::BadProfile => BAD_DATA,
                Failure::ProgramRevoked => {
                    assert_eq!(protected, next);
                    assert_eq!(retained, Some(first));
                    assert!(after.pending.is_none());
                    check_edits(root);
                    match before.pending {
                        None => WITHDRAWN,
                        Some(Pending::Trial(p)) if p == fixed => REPAIR_TRIAL,
                        _ => panic!("unexpected repair trial"),
                    }
                }
                _ => panic!("unexpected failure: {reason}"),
            }
        }
    };
    process::exit(code)
}

fn repair(root: &Path, role: &str) -> ! {
    let mut lab = Lab::existing(root);
    let mut c = Coordinator::open(&lab.control(), target(), Mode::Online).unwrap();
    let Startup::Repair {
        protected,
        retained,
        reason: Failure::ProgramRevoked,
    } = c.resume(&mut lab).unwrap()
    else {
        panic!("expected a withdrawn program")
    };
    assert_eq!(protected, lab.upgraded());
    assert_eq!(retained, Some(lab.old()));
    check_edits(root);
    let offer = |lab: &mut Lab, c: &mut Coordinator| {
        lab.request(
            c,
            Policy::Disabled,
            Request::DownloadNow,
            lab.repair_release(),
        )
        .unwrap()
    };
    let ordinary = offer(&mut lab, &mut c);
    assert_eq!(
        c.stage(ordinary, &mut lab).err(),
        Some(Failure::ProgramRevoked)
    );
    let stale = offer(&mut lab, &mut c);
    assert_eq!(
        c.stage_repair(lab.old(), stale, &mut lab).err(),
        Some(Failure::Replay)
    );
    assert!(lab.requests.is_empty());

    let replacement = offer(&mut lab, &mut c);
    let staged = c.stage_repair(protected, replacement, &mut lab).unwrap();
    assert_eq!(lab.requests, ["repair"]);
    lab.crash = role == "repair-trial";
    let ready = Readiness {
        confirmed: role != "unconfirmed",
        ..READY
    };
    let result = c.install(staged, ready, &mut lab);
    match role {
        "unconfirmed" => assert_eq!(result, Err(Failure::NotReady)),
        "bad-source" => assert_eq!(result, Err(Failure::BadProfile)),
        "repair" => assert_eq!(
            result.unwrap(),
            Pair {
                program: lab.repair_release().program,
                data: protected.data
            }
        ),
        _ => panic!("unexpected return from {role}"),
    }
    check_edits(root);
    process::exit(INTERRUPTED)
}

fn worker(role: &str) -> ! {
    let root = std::env::current_dir().unwrap().canonicalize().unwrap();
    let tmp = std::env::temp_dir().canonicalize().unwrap();
    assert_eq!(root.parent(), Some(tmp.as_path()));
    let name = root.file_name().unwrap();
    assert!(name.to_string_lossy().starts_with(PREFIX));
    assert_eq!(name, std::env::var_os("IRIS_RECOVERY_TEST_DIR").unwrap());
    match role {
        "no-space" | "prepared" | "trial" | "failed-trial" | "damaged-source" | "committed" => {
            write_until_interruption(&root, role)
        }
        "edit" | "edit-on-recovery" => edit_then_exit(&root, role == "edit-on-recovery"),
        "recover" => recover(&root),
        "unconfirmed" | "bad-source" | "repair-trial" | "repair" => repair(&root, role),
        _ => panic!("unknown recovery worker"),
    }
}

fn sandbox() -> tempfile::TempDir {
    tempfile::Builder::new().prefix(PREFIX).tempdir().unwrap()
}

#[test]
fn cross_process_recovery() {
    if let Some(role) = std::env::var_os(ROLE) {
        worker(role.to_str().unwrap());
    }
    for (writer, observed) in [
        ("no-space", UNCHANGED),
        ("prepared", PREPARED),
        ("trial", TRIAL),
        ("failed-trial", TRIAL),
        ("committed", COMMITTED),
    ] {
        let temp = sandbox();
        let root = temp.path();
        run(root, writer, INTERRUPTED);
        // A diagnostic in the parent sees only the persisted state. It
        // must leave the pending step available for the real restart.
        let control = root.canonicalize().unwrap().join("control");
        let selected = inspection::inspect(&control).unwrap();
        assert_eq!(selected.sequence, if observed == COMMITTED { 8 } else { 4 });
        assert_eq!(
            selected.data_format,
            if observed == COMMITTED { 2 } else { 1 }
        );
        assert_eq!(selected.retained, observed == COMMITTED);
        assert_eq!(
            selected.phase,
            match observed {
                PREPARED => status::Phase::Prepared(8),
                TRIAL => status::Phase::Trial(8),
                _ => status::Phase::Selected,
            }
        );
        run(root, "recover", observed);
        run(
            root,
            "recover",
            if observed == COMMITTED {
                COMMITTED
            } else {
                UNCHANGED
            },
        );
        assert_eq!(fs::read(root.join("p4/program")).unwrap(), ORIGINAL);
        assert_eq!(fs::read(root.join("d7/work")).unwrap(), b"existing work");
        assert_eq!(fs::read(root.join("d7/media")).unwrap(), b"original");
        if writer == "no-space" {
            assert!(!root.join("p8").exists());
            assert!(!root.join("d9").exists());
        } else {
            assert_eq!(fs::read(root.join("p8/program")).unwrap(), FULL);
            assert_eq!(fs::read(root.join("d9/work")).unwrap(), b"existing work");
        }
    }
}

#[test]
fn a_healthy_trial_does_not_commit_over_a_damaged_source() {
    let temp = sandbox();
    let root = temp.path();
    run(root, "damaged-source", INTERRUPTED);
    let control = root.canonicalize().unwrap().join("control");
    let state = inspection::inspect(&control).unwrap();
    assert_eq!((state.sequence, state.data_format), (4, 1));
    assert_eq!(state.phase, status::Phase::Trial(8));
    run(root, "recover", BAD_DATA);
    assert_eq!(inspection::inspect(&control).unwrap(), state);
    assert_eq!(fs::read(root.join("d7/format")).unwrap(), b"unknown");
    assert_eq!(fs::read(root.join("d7/work")).unwrap(), b"existing work");
    assert_eq!(fs::read(root.join("d9/work")).unwrap(), b"existing work");
}

#[test]
fn first_write_after_interruption_belongs_only_to_the_recovered_pair() {
    for writer in ["prepared", "trial", "failed-trial"] {
        let temp = sandbox();
        let root = temp.path();
        run(root, writer, INTERRUPTED);
        // The first real resume both retires the pending selector and edits
        // the selected work. Crash again without a graceful shutdown.
        run(root, "edit-on-recovery", INTERRUPTED);
        let control = root.canonicalize().unwrap().join("control");
        let selector = control.join("update-pair.json");
        let selected = fs::read(&selector).unwrap();
        let check = || {
            check_work(&root.join("d7"));
            assert_eq!(fs::read(root.join("d7/media")).unwrap(), b"original");
            assert_eq!(fs::read(root.join("d9/work")).unwrap(), b"existing work");
            assert!(!root.join("d9/new-work").try_exists().unwrap());
            assert!(!root.join("d9/attachment").try_exists().unwrap());
            assert_eq!(fs::read(&selector).unwrap(), selected);
        };
        check();
        let lock = control.join("update-pair.lock");
        let saved = root.join("saved-lock");
        fs::rename(&lock, &saved).unwrap();
        assert_eq!(inspection::inspect(&control), Err(Failure::InvalidRecord));
        run(root, "recover", INVALID_RECORD);
        assert!(!lock.try_exists().unwrap());
        check();
        fs::rename(saved, lock).unwrap();
        run(root, "recover", UNCHANGED);
        check();
        // Even a complete trial copy now predates the user's edits.
        fs::write(root.join("d7/format"), b"unknown").unwrap();
        run(root, "recover", BAD_DATA);
        check();
    }
}

#[test]
fn interrupted_trial_cannot_promote_itself_when_the_old_pair_is_damaged() {
    for (relative, observed) in [
        ("p4/program", DENIED),
        ("d7/format", BAD_DATA),
        ("control/update-pair.json", INVALID_RECORD),
    ] {
        let temp = sandbox();
        let root = temp.path();
        run(root, "trial", INTERRUPTED);
        fs::write(root.join(relative), b"damaged").unwrap();
        let selector = root.join("control/update-pair.json");
        let before = fs::read(&selector).unwrap();
        run(root, "recover", observed);
        assert_eq!(fs::read(selector).unwrap(), before);
        assert_eq!(fs::read(root.join("d7/work")).unwrap(), b"existing work");
        assert_eq!(fs::read(root.join("d9/work")).unwrap(), b"existing work");
    }
}

#[test]
fn withdrawn_after_edits_requires_confirmed_full_repair_even_after_another_crash() {
    let temp = sandbox();
    let root = temp.path();
    run(root, "committed", INTERRUPTED);
    run(root, "edit", INTERRUPTED);
    run(root, "recover", COMMITTED);
    check_edits(root);
    fs::write(root.join("withdrawn-8"), b"withdrawn").unwrap();
    fs::rename(root.join("p8"), root.join("quarantined")).unwrap();
    run(root, "recover", WITHDRAWN);
    run(root, "unconfirmed", INTERRUPTED);
    run(root, "recover", WITHDRAWN);
    run(root, "repair-trial", INTERRUPTED);
    assert_eq!(
        inspection::inspect(&root.canonicalize().unwrap().join("control")).unwrap(),
        status::Selection {
            sequence: 8,
            data_format: 2,
            retained: true,
            phase: status::Phase::Trial(12)
        }
    );
    check_edits(root);
    run(root, "recover", REPAIR_TRIAL);
    run(root, "recover", WITHDRAWN);
    run(root, "repair", INTERRUPTED);
    run(root, "recover", REPAIRED);
    run(root, "recover", REPAIRED);
    fs::write(root.join("revoked"), b"device and grants").unwrap();
    run(root, "recover", DENIED);
    assert_eq!(fs::read(root.join("withdrawn-8")).unwrap(), b"withdrawn");
    assert_eq!(fs::read(root.join("quarantined/program")).unwrap(), FULL);
    assert!(!root.join("p8").exists());
    assert_eq!(fs::read(root.join("p12/program")).unwrap(), REPAIR);
    check_edits(root);
}

#[test]
fn revoked_program_does_not_authorize_an_incompatible_profile() {
    let temp = sandbox();
    let root = temp.path();
    run(root, "committed", INTERRUPTED);
    run(root, "edit", INTERRUPTED);
    fs::write(root.join("withdrawn-8"), b"withdrawn").unwrap();
    fs::write(root.join("d9/format"), b"999").unwrap();
    run(root, "bad-source", INTERRUPTED);
    run(root, "recover", WITHDRAWN);
    assert_eq!(fs::read(root.join("d9/format")).unwrap(), b"999");
    check_edits(root);
}
