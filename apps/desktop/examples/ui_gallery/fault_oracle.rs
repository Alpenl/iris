//! Independent checks for observations taken after the window closed. Never
//! tell the detector which fault the caller attempted to inject.
pub(super) const SEED: u32 = 0x4952_4953;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Fault {
    Entity,
    Name,
    Callback,
}

impl Fault {
    pub(super) const ALL: [Self; 3] = [Self::Entity, Self::Name, Self::Callback];

    // Same number of real frame callbacks before delivery in both trials.
    pub(super) fn frames(self) -> u32 {
        2 + ((SEED >> (self as u32 * 8)) & 3)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Evidence {
    pub alive: bool,
    pub releases: u8,
    pub named: bool,
    pub stale: u32,
    pub fresh: u32,
}

#[derive(Debug, Eq, PartialEq)]
enum Failure {
    Detected(Fault),
    Invalid,
}

impl Evidence {
    fn check(self) -> Result<(), Failure> {
        use Failure::*;
        match (
            self.alive,
            self.releases,
            self.named,
            self.stale,
            self.fresh,
        ) {
            (false, 1, true, 0, 1) => Ok(()),
            (true, 0, true, 0, 1) => Err(Detected(Fault::Entity)),
            (false, 1, false, 0, 1) => Err(Detected(Fault::Name)),
            (false, 1, true, 1, 1) => Err(Detected(Fault::Callback)),
            _ => Err(Invalid),
        }
    }

    pub(super) fn verify(self, injected: Option<Fault>) -> Result<(), &'static str> {
        match (self.check(), injected) {
            (Ok(()), None) => Ok(()),
            (Err(Failure::Detected(found)), Some(wanted)) if found == wanted => Ok(()),
            (Ok(()), Some(_)) => Err("injected fault escaped detection"),
            (Err(Failure::Invalid), _) => Err("inconsistent or multiple failures"),
            _ => Err("unexpected failure"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAN: Evidence = Evidence {
        alive: false,
        releases: 1,
        named: true,
        stale: 0,
        fresh: 1,
    };

    #[test]
    fn each_breakage_must_fail_only_its_own_assertion_before_repair() {
        let broken = [
            Evidence {
                alive: true,
                releases: 0,
                ..CLEAN
            },
            Evidence {
                named: false,
                ..CLEAN
            },
            Evidence { stale: 1, ..CLEAN },
        ];
        for (fault, evidence) in Fault::ALL.into_iter().zip(broken) {
            assert_eq!(evidence.check(), Err(Failure::Detected(fault)));
            assert_eq!(evidence.verify(Some(fault)), Ok(()));
            assert!(evidence.verify(None).is_err());
            assert!(CLEAN.verify(Some(fault)).is_err());
            for other in Fault::ALL.into_iter().filter(|other| *other != fault) {
                assert!(evidence.verify(Some(other)).is_err());
            }
            assert_eq!(CLEAN.verify(None), Ok(()));
        }
    }

    #[test]
    fn ignored_actions_lost_observers_and_compound_faults_are_never_accepted() {
        for invalid in [
            Evidence { fresh: 0, ..CLEAN },
            Evidence { fresh: 2, ..CLEAN },
            Evidence { stale: 2, ..CLEAN },
            Evidence {
                named: false,
                stale: 1,
                ..CLEAN
            },
            Evidence {
                releases: 0,
                ..CLEAN
            },
            Evidence {
                releases: 2,
                ..CLEAN
            },
            Evidence {
                alive: true,
                ..CLEAN
            },
        ] {
            assert_eq!(invalid.check(), Err(Failure::Invalid));
            assert!(invalid.verify(None).is_err());
            for fault in Fault::ALL {
                assert!(invalid.verify(Some(fault)).is_err());
            }
        }
    }

    #[test]
    fn replay_uses_the_same_schedule_for_each_pair() {
        assert_eq!(SEED, 0x4952_4953);
        assert_eq!(Fault::ALL.map(Fault::frames), [5, 3, 4]);
    }
}
