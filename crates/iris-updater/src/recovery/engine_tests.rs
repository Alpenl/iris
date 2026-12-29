use super::*;

const FIRST: Pair = Pair {
    program: Program {
        sequence: 4,
        tree: [4; 32],
    },
    data: Data {
        profile: 101,
        generation: 7,
        format: 1,
    },
};
const SECOND: Program = Program {
    sequence: 8,
    tree: [8; 32],
};
const READY: Readiness = Readiness {
    confirmed: true,
    playback_stopped: true,
    drafts_saved: true,
    jobs_resolved: true,
};

#[derive(Default)]
struct Site {
    copied: usize,
    trial_error: Option<Failure>,
    revoked: Option<Program>,
    withdrawn: Option<Program>,
    approved_profile: Option<Pair>,
    disabled: usize,
    fail_health: Option<u8>,
    revoke_after_probe: bool,
    revoke_during_copy: bool,
    revoke_during_final_validation: bool,
    original_failure_after_probe: Option<Failure>,
    probed: bool,
    withdraw_approval_after_probe: bool,
    generation: Option<u64>,
}

impl Authorization for Site {
    fn authorize(&mut self, program: Program) -> Result<()> {
        if self.revoked == Some(program) {
            Err(Failure::Trust)
        } else if self.withdrawn == Some(program) {
            Err(Failure::ProgramRevoked)
        } else {
            Ok(())
        }
    }
}

impl Launcher for Site {
    fn validate(&mut self, pair: Pair) -> Result<()> {
        assert_ne!(Some(pair.program), self.withdrawn);
        if self.probed
            && pair == FIRST
            && let Some(e) = self.original_failure_after_probe
        {
            return Err(e);
        }
        if self.probed && self.revoke_during_final_validation {
            self.revoked = Some(FIRST.program);
        }
        Ok(())
    }
    fn authorize_repair_source(&mut self, protected: Pair) -> Result<()> {
        if self.approved_profile == Some(protected) {
            Ok(())
        } else {
            Err(Failure::BadProfile)
        }
    }
    fn migrate_copy(&mut self, _: Data, _: u32) -> Result<u64> {
        self.copied += 1;
        if self.revoke_during_copy {
            self.revoked = Some(FIRST.program);
        }
        Ok(self.generation.unwrap_or(9))
    }
    fn probe(&mut self, pair: Pair) -> Result<Health> {
        self.probed = true;
        if let Some(error) = self.trial_error.take() {
            return Err(error);
        }
        if self.revoke_after_probe {
            self.revoked = Some(pair.program);
        }
        if self.withdraw_approval_after_probe {
            self.approved_profile = None;
        }
        Ok(Health {
            main_window: self.fail_health != Some(1),
            data_read_write: self.fail_health != Some(2),
            native_backend: self.fail_health != Some(3),
        })
    }
    fn disable_failed_extension(&mut self) -> Result<()> {
        self.disabled += 1;
        Ok(())
    }
}

#[test]
fn withdrawn_source_during_copy_cannot_silently_enter_trial() {
    let mut site = Site {
        revoke_during_copy: true,
        ..Site::default()
    };
    let mut publications = Vec::new();
    let result = State::initial(FIRST).install(SECOND, 2, Source::Current, READY, &mut site, |s| {
        publications.push(s);
        Ok(())
    });
    assert_eq!(result, Err(Failure::Trust));
    assert!(publications.is_empty());
}

#[test]
fn a_successful_trial_cannot_retire_a_damaged_source_pair() {
    for (format, reason) in [(1, Failure::Trust), (2, Failure::BadProfile)] {
        let mut site = Site {
            original_failure_after_probe: Some(reason),
            ..Site::default()
        };
        let mut state = State::initial(FIRST);
        let result = state.install(SECOND, format, Source::Current, READY, &mut site, |slot| {
            state = slot;
            Ok(())
        });
        assert_eq!(result, Err(reason));
        assert!(matches!(state.pending, Some(Pending::Trial(_))));
        assert_eq!(
            state.resume(&mut site),
            Startup::Repair {
                protected: FIRST,
                retained: None,
                reason
            }
        );
        site.original_failure_after_probe = None;
        assert_eq!(state.resume(&mut site), Startup::Active(FIRST));
    }
}

#[test]
fn revocation_during_final_tree_check_still_blocks_commit() {
    let mut site = Site {
        revoke_during_final_validation: true,
        ..Site::default()
    };
    let mut state = State::initial(FIRST);
    let result = state.install(SECOND, 1, Source::Current, READY, &mut site, |s| {
        state = s;
        Ok(())
    });
    assert_eq!(result, Err(Failure::Trust));
    assert_eq!(state.active, FIRST);
    assert!(matches!(state.pending, Some(Pending::Trial(_))));
}

#[test]
fn forward_repair_requires_the_exact_withdrawal_and_separate_profile_approval() {
    let state = State::initial(FIRST);
    let repair = Source::Withdrawn(FIRST);
    let mut site = Site::default();
    let reject = |site: &mut Site, source, target, ready, error| {
        assert_eq!(
            state.install(target, 2, source, ready, site, |_| unreachable!()),
            Err(error)
        );
        assert_eq!(site.copied, 0);
    };
    reject(&mut site, repair, SECOND, READY, Failure::NotReady);
    site.withdrawn = Some(FIRST.program);
    reject(
        &mut site,
        Source::Current,
        SECOND,
        READY,
        Failure::ProgramRevoked,
    );
    reject(&mut site, repair, SECOND, READY, Failure::BadProfile);
    site.approved_profile = Some(FIRST);
    site.revoked = Some(FIRST.program);
    reject(&mut site, repair, SECOND, READY, Failure::Trust);
    site.revoked = Some(SECOND);
    reject(&mut site, repair, SECOND, READY, Failure::Trust);
    site.revoked = None;
    let mut wrong = FIRST;
    wrong.data.profile += 1;
    reject(
        &mut site,
        Source::Withdrawn(wrong),
        SECOND,
        READY,
        Failure::Replay,
    );
    reject(
        &mut site,
        repair,
        Program {
            tree: FIRST.program.tree,
            ..SECOND
        },
        READY,
        Failure::Replay,
    );
    reject(
        &mut site,
        repair,
        SECOND,
        Readiness {
            confirmed: false,
            ..READY
        },
        Failure::NotReady,
    );
    let mut published = state;
    let next = state
        .install(SECOND, 2, repair, READY, &mut site, |s| {
            published = s;
            Ok(())
        })
        .unwrap();
    assert_eq!(published.retained, Some(FIRST));
    assert_eq!(site.copied, 1);
    assert_eq!(next.data.generation, 9);
    assert_eq!(published.resume(&mut site), Startup::Active(next));
    assert_eq!(site.authorize(FIRST.program), Err(Failure::ProgramRevoked));
}

#[test]
fn losing_repair_approval_during_trial_keeps_user_edits_protected() {
    let mut site = Site {
        withdrawn: Some(FIRST.program),
        approved_profile: Some(FIRST),
        withdraw_approval_after_probe: true,
        ..Site::default()
    };
    let mut state = State::initial(FIRST);
    let result = state.install(SECOND, 1, Source::Withdrawn(FIRST), READY, &mut site, |s| {
        state = s;
        Ok(())
    });
    assert_eq!(result, Err(Failure::BadProfile));
    assert_eq!(site.copied, 0);
    assert!(matches!(state.pending, Some(Pending::Trial(_))));
    assert_eq!(
        state.resume(&mut site),
        Startup::Repair {
            protected: FIRST,
            retained: None,
            reason: Failure::ProgramRevoked,
        }
    );
}

#[test]
fn crash_at_each_published_state_never_mixes_the_pair() {
    let mut site = Site::default();
    let mut states = Vec::new();
    let next = State::initial(FIRST)
        .install(SECOND, 2, Source::Current, READY, &mut site, |s| {
            states.push(s);
            Ok(())
        })
        .unwrap();
    assert_eq!(site.copied, 1);
    assert_eq!(states.len(), 3);
    for s in &states[..2] {
        assert_eq!(s.resume(&mut site), Startup::Active(FIRST));
    }
    assert_eq!(next.program, SECOND);
    assert_eq!(next.data.generation, 9);
    assert_eq!(states[2].resume(&mut site), Startup::Active(next));
    site.revoked = Some(SECOND);
    assert_eq!(
        states[2].resume(&mut site),
        Startup::Repair {
            protected: next,
            retained: Some(FIRST),
            reason: Failure::Trust
        }
    );
    site.revoked = Some(FIRST.program);
    assert!(matches!(
        states[1].resume(&mut site),
        Startup::Repair {
            protected: FIRST,
            reason: Failure::Trust,
            ..
        }
    ));
}

#[test]
fn local_policy_requires_an_exact_choice_and_never_activates_offline_work() {
    for (name, expected) in [
        ("notify", Policy::Notify),
        ("pre-download", Policy::PreDownload),
        ("disabled", Policy::Disabled),
    ] {
        let choice = Policy::from_preference(name.as_bytes()).unwrap();
        assert_eq!(choice, expected);
        assert_eq!(choice.preference(), name);
        for request in [Request::Automatic, Request::CheckNow, Request::DownloadNow] {
            assert_eq!(choice.action(Mode::Offline, request), Action::Stop);
        }
    }
    for invalid in [
        b"".as_slice(),
        b"disabled\n",
        b"pre-downloa",
        b"notify\0disabled",
        b"Notify",
        b"auto_update=on",
        b"off",
        b"\xff",
    ] {
        assert_eq!(
            Policy::from_preference(invalid),
            Err(Failure::InvalidRecord)
        );
    }
}

#[test]
fn automatic_policy_and_offline_precedence() {
    use Action::{Notify, Stage, Stop};
    use Mode::{Offline, Online, Restricted};
    use Request::{Automatic, CheckNow, DownloadNow};
    assert_eq!(Policy::default(), Policy::Notify);
    for (policy, automatic) in [
        (Policy::Disabled, Stop),
        (Policy::Notify, Notify),
        (Policy::PreDownload, Stage),
    ] {
        assert_eq!(policy.action(Online, Automatic), automatic);
        assert_eq!(policy.action(Online, CheckNow), Notify);
        assert_eq!(policy.action(Online, DownloadNow), Stage);
        for request in [Automatic, CheckNow, DownloadNow] {
            assert_eq!(policy.action(Offline, request), Stop);
            assert_eq!(policy.action(Restricted, request), Stop);
        }
    }
}

#[test]
fn not_ready_or_invalid_new_generation_never_enters_trial() {
    let state = State::initial(FIRST);
    let mut site = Site::default();
    for ready in [
        Readiness {
            confirmed: false,
            ..READY
        },
        Readiness {
            playback_stopped: false,
            ..READY
        },
        Readiness {
            drafts_saved: false,
            ..READY
        },
        Readiness {
            jobs_resolved: false,
            ..READY
        },
    ] {
        assert_eq!(
            state.install(
                SECOND,
                2,
                Source::Current,
                ready,
                &mut site,
                |_| unreachable!()
            ),
            Err(Failure::NotReady)
        );
    }
    for (program, format) in [(FIRST.program, 2), (SECOND, 0)] {
        assert_eq!(
            state.install(
                program,
                format,
                Source::Current,
                READY,
                &mut site,
                |_| unreachable!()
            ),
            Err(Failure::Replay)
        );
    }
    site.revoked = Some(SECOND);
    assert_eq!(
        state.install(
            SECOND,
            2,
            Source::Current,
            READY,
            &mut site,
            |_| unreachable!()
        ),
        Err(Failure::Trust)
    );
    assert_eq!(site.copied, 0);
    site.revoked = None;
    for generation in [0, FIRST.data.generation] {
        site.generation = Some(generation);
        assert_eq!(
            state.install(
                SECOND,
                2,
                Source::Current,
                READY,
                &mut site,
                |_| unreachable!()
            ),
            Err(Failure::BadProfile)
        );
    }
}

#[test]
fn trial_health_and_revocation_fail_closed_without_snapshotting_same_format() {
    for gate in 1..=4 {
        let mut site = Site {
            fail_health: Some(gate),
            revoke_after_probe: gate == 4,
            ..Site::default()
        };
        let mut state = State::initial(FIRST);
        let failed = state.install(SECOND, 1, Source::Current, READY, &mut site, |s| {
            state = s;
            Ok(())
        });
        assert_eq!(
            failed,
            Err(if gate == 4 {
                Failure::Trust
            } else {
                Failure::Unhealthy
            })
        );
        assert_eq!(site.copied, 0);
        assert_eq!(site.disabled, 0);
        assert_eq!(state.resume(&mut site), Startup::Active(FIRST));
    }
    let mut site = Site {
        trial_error: Some(Failure::OptionalExtension),
        ..Site::default()
    };
    let active = State::initial(FIRST)
        .install(SECOND, 1, Source::Current, READY, &mut site, |_| Ok(()))
        .unwrap();
    assert_eq!(site.disabled, 1);
    assert_eq!(active.data, FIRST.data);
    assert_eq!(site.copied, 0);
}

#[test]
fn failed_publication_never_transfers_write_ownership() {
    for fault in 0..3 {
        let mut site = Site::default();
        let mut state = State::initial(FIRST);
        let mut count = 0;
        let result = state.install(SECOND, 2, Source::Current, READY, &mut site, |s| {
            if count == fault {
                return Err(Failure::NoSpace);
            }
            count += 1;
            state = s;
            Ok(())
        });
        assert_eq!(result, Err(Failure::NoSpace));
        assert_eq!(state.resume(&mut site), Startup::Active(FIRST));
    }
}

#[test]
fn only_matching_smaller_delta_with_recoverable_damage_can_retry_once() {
    let package = |size| Package {
        url: String::new(),
        size,
        sha256: [1; 32],
    };
    let full = package(6);
    let delta = |size| Delta {
        base: FIRST.program,
        package: package(size),
    };
    let wrong = Program {
        tree: [0; 32],
        ..FIRST.program
    };
    let mut successful = 0;
    transfer(FIRST.program, &full, Some(&delta(1)), |_, base| {
        successful += 1;
        assert_eq!(base, Some(FIRST.program));
        Ok(())
    })
    .unwrap();
    assert_eq!(successful, 1);
    for d in [
        delta(6),
        delta(10),
        Delta {
            base: wrong,
            ..delta(1)
        },
    ] {
        transfer(FIRST.program, &full, Some(&d), |p, base| {
            assert!(std::ptr::eq(p, &full));
            assert_eq!(base, None);
            Ok(())
        })
        .unwrap();
    }
    for (error, expected) in [
        (Failure::DamagedPackage, 2),
        (Failure::ChangedBase, 2),
        (Failure::Cancelled, 1),
        (Failure::Trust, 1),
        (Failure::ProgramRevoked, 1),
        (Failure::NoSpace, 1),
        (Failure::Replay, 1),
    ] {
        let mut calls = 0;
        let attempt = transfer(FIRST.program, &full, Some(&delta(1)), |p, base| {
            calls += 1;
            assert_eq!(base.is_some(), calls == 1);
            assert_eq!(std::ptr::eq(p, &full), calls == 2);
            Err(error)
        });
        assert_eq!(attempt, Err(error));
        assert_eq!(calls, expected);
    }
}
