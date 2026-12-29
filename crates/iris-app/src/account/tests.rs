mod fields;
mod recovery;
mod sync;
use super::*;
use std::time::Duration;

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}
fn later(now: Instant) -> Instant {
    now + Duration::from_secs(60)
}

fn local() -> Local {
    Local {
        channel: id(1),
        profile: id(2),
        device: id(3),
    }
}
fn profile() -> Account {
    Account::for_profile(ProfileMode::Normal, local(), id(4), Some(id(5)))
}
fn space(account: u64) -> Space {
    Space {
        service: id(5),
        account: id(account),
        space: id(6),
    }
}

const GOOGLE: Provider = Provider::Google;
const GITHUB: Provider = Provider::GitHub;

// Only the test service sees an address. The client keys ownership by
// the verified principal even when both providers return the same address.
struct ServiceSubject {
    account: u64,
    email: &'static str,
    provider: Provider,
}

#[derive(Default)]
struct Service {
    exchanges: usize,
    saved: Vec<Slot>,
}
impl Service {
    fn subject(provider: Provider, account: u64) -> ServiceSubject {
        ServiceSubject {
            account,
            provider,
            email: "shared@example.invalid",
        }
    }

    fn reply(
        &mut self,
        request: &Request,
        provider: Provider,
        owner: u64,
        now: Instant,
    ) -> Result<Reply, Error> {
        self.exchanges += 1;
        let subject = Self::subject(provider, owner);
        let identity = Identity {
            space: space(subject.account),
            methods: Methods::Only(subject.provider),
        };
        if matches!(request.action(), Action::Bind(_)) && request.origin() != Some(identity.space) {
            Err(Error::OwnedElsewhere)
        } else {
            Ok(Reply {
                credential: id(31),
                device: request.local().device,
                expires_at: later(now),
                grant: Granted::Iris(identity),
            })
        }
    }

    fn answer(
        &mut self,
        account: &mut Account,
        request: &Request,
        provider: Provider,
        owner: u64,
        now: Instant,
    ) -> Result<Retention, Error> {
        account.accept_callback(request, provider, now)?;
        let result = self.reply(request, provider, owner, now);
        account.finish(request, result, now, |slot| {
            self.saved.push(slot);
            Ok(())
        })
    }
}

fn login(a: &mut Account, who: u64, now: Instant) -> Lease {
    let req = a.begin(Action::Login(GOOGLE), now, later(now)).unwrap();
    Service::default()
        .answer(a, &req, GOOGLE, who, now)
        .unwrap();
    a.lease(Authority::Iris(space(who)), now).unwrap()
}

#[test]
fn guest_has_no_background_requests_and_never_silently_binds() {
    let now = Instant::now();
    let mut account = Account::default();
    let mut server = Service::default();
    for action in [
        Action::Login(GITHUB),
        Action::Bind(GOOGLE),
        Action::Authorize(repository()),
    ] {
        assert!(account.begin(action, now, later(now)).is_err());
    }
    let mut account = Account::for_profile(ProfileMode::Normal, local(), id(4), None);
    assert!(
        account
            .begin(Action::Login(GITHUB), now, later(now))
            .is_err()
    );
    assert!(account.identity(now).is_none());
    let mut account = profile();
    assert!(
        account
            .begin(Action::Bind(GOOGLE), now, later(now))
            .is_err()
    );
    assert!(
        account
            .lease(Authority::External(repository()), now)
            .is_none()
    );
    assert_eq!(server.exchanges, 0);
    let req = account
        .begin(Action::Login(GITHUB), now, later(now))
        .unwrap();
    assert_eq!(
        server.answer(&mut account, &req, GITHUB, 11, now),
        Ok(Retention::System)
    );
    assert_eq!(server.exchanges, 1);
    assert_eq!(server.saved.len(), 1);
    assert!(
        account
            .lease(Authority::External(repository()), now)
            .is_none()
    );
}

#[test]
fn browser_state_is_single_use_and_bound_to_profile_provider_and_expiry() {
    let now = Instant::now();
    let mut a = profile();
    let mut other = Account::for_profile(ProfileMode::Normal, local(), id(7), Some(id(5)));
    let mut service = Service::default();
    let first = a.begin(Action::Login(GOOGLE), now, later(now)).unwrap();
    let other_req = other.begin(Action::Login(GOOGLE), now, later(now)).unwrap();
    assert!(service.answer(&mut other, &first, GOOGLE, 10, now).is_err());
    assert!(service.answer(&mut a, &first, GITHUB, 10, now).is_err());
    assert!(
        service
            .answer(&mut other, &other_req, GOOGLE, 10, later(now))
            .is_err()
    );
    assert_eq!(service.exchanges, 0);
    a.cancel(&first);
    let req = a.begin(Action::Login(GOOGLE), now, later(now)).unwrap();
    assert!(!a.cancel(&first));
    assert!(service.answer(&mut a, &first, GOOGLE, 10, now).is_err());
    assert_eq!(a.accept_callback(&req, GOOGLE, now), Ok(()));
    assert!(a.accept_callback(&req, GOOGLE, now).is_err());
    assert!(a.cancel(&req));
    assert!(service.answer(&mut a, &req, GOOGLE, 10, now).is_err());
    assert!(service.saved.is_empty());
}

#[test]
fn identity_cannot_be_merged_by_email_or_lose_its_only_provider() {
    let now = Instant::now();
    let mut account = profile();
    let alice = Service::subject(GOOGLE, 10);
    let bob = Service::subject(GITHUB, 11);
    assert_eq!(alice.email, bob.email);
    let original = login(&mut account, alice.account, now);
    assert!(
        account
            .begin(Action::Login(GITHUB), now, later(now))
            .is_err()
    );
    assert!(matches!(
        account.begin(Action::Unbind(GOOGLE), now, later(now)),
        Err(Error::LastProvider)
    ));
    let link = account
        .begin(Action::Bind(GITHUB), now, later(now))
        .unwrap();
    let mut server = Service::default();
    assert_eq!(
        server.answer(&mut account, &link, bob.provider, bob.account, now),
        Err(Error::OwnedElsewhere)
    );
    assert!(account.current(&original, now));
    assert!(server.saved.is_empty());

    // A successful HTTP response naming the other principal must also fail.
    let link = account
        .begin(Action::Bind(GITHUB), now, later(now))
        .unwrap();
    account.accept_callback(&link, GITHUB, now).unwrap();
    let other = Reply {
        credential: id(32),
        device: local().device,
        expires_at: later(now),
        grant: Granted::Iris(Identity {
            space: space(bob.account),
            methods: Methods::Both,
        }),
    };
    assert_eq!(
        account.finish(&link, Ok(other), now, |_| panic!()),
        Err(Error::OwnedElsewhere)
    );
    assert!(account.current(&original, now));

    for (action, provider, methods) in [
        (Action::Bind(GITHUB), GITHUB, Methods::Both),
        (Action::Unbind(GOOGLE), GOOGLE, Methods::Only(GITHUB)),
    ] {
        let req = account.begin(action, now, later(now)).unwrap();
        if matches!(action, Action::Bind(_)) {
            account.accept_callback(&req, provider, now).unwrap();
        }
        let reply = Reply {
            credential: id(31),
            device: local().device,
            expires_at: later(now),
            grant: Granted::Iris(Identity {
                space: space(10),
                methods,
            }),
        };
        assert!(account.finish(&req, Ok(reply), now, |_| Ok(())).is_ok());
    }
    assert!(matches!(
        account.begin(Action::Unbind(GITHUB), now, later(now)),
        Err(Error::LastProvider)
    ));
}

fn repository() -> External {
    External::PrivateRepository {
        installation: id(9),
        account: id(10),
        repository: id(11),
    }
}
fn source(installation: u64) -> External {
    External::Source {
        installation: id(installation),
        account: id(10),
        service: id(5),
        endpoint: id(11),
    }
}
fn authorize(a: &mut Account, target: External, now: Instant) -> Lease {
    let req = a.begin(Action::Authorize(target), now, later(now)).unwrap();
    let reply = Reply {
        credential: id(31),
        device: req.local().device,
        expires_at: later(now),
        grant: Granted::External(target),
    };
    a.finish(&req, Ok(reply), now, |_| Ok(())).unwrap();
    a.lease(Authority::External(target), now).unwrap()
}

#[test]
fn scoped_grants_are_independent_and_revocation_fences_inflight_and_regranted_results() {
    let now = Instant::now();
    let mut a = profile();
    let identity = login(&mut a, 10, now);
    let source_grant = authorize(&mut a, source(9), now);
    let old = authorize(&mut a, repository(), now);
    assert!(a.lease(Authority::External(source(7)), now).is_none());
    assert!(!profile().current(&old, now));
    let pending = a
        .begin(Action::Authorize(repository()), now, later(now))
        .unwrap();
    let revoked = a.revoke(repository()).unwrap();
    assert!(revoked.authority == Authority::External(repository()));
    assert!(!old.live(now));
    let late = Reply {
        credential: id(31),
        device: local().device,
        expires_at: later(now),
        grant: Granted::External(repository()),
    };
    assert!(a.finish(&pending, Ok(late), now, |_| panic!()).is_err());
    let fresh = authorize(&mut a, repository(), now);
    assert!(!a.current(&old, now));
    assert!(a.current(&fresh, now));
    assert!(a.current(&identity, now));
    assert!(a.current(&source_grant, now));
    assert!(!a.current(&fresh, later(now)));
}

#[test]
fn logout_drops_login_exchange_and_old_device_receipts_even_after_signing_back_in() {
    let now = Instant::now();
    let mut a = profile();
    let old = login(&mut a, 10, now);
    let pending = a.begin(Action::Bind(GITHUB), now, later(now)).unwrap();
    a.accept_callback(&pending, GITHUB, now).unwrap();
    let slot = a.logout().unwrap();
    assert!(slot.authority == Authority::Iris(space(10)));
    assert!(!old.live(now));
    let b = login(&mut a, 11, now);
    let late = Reply {
        credential: id(31),
        device: local().device,
        expires_at: later(now),
        grant: Granted::Iris(Identity {
            space: space(10),
            methods: Methods::Both,
        }),
    };
    assert!(a.finish(&pending, Ok(late), now, |_| panic!()).is_err());
    assert!(a.current(&b, now));
    assert!(a.device_revoked(&b, now).is_some());
    let fresh = login(&mut a, 10, now);
    assert!(a.device_revoked(&old, now).is_none());
    assert!(a.current(&fresh, now));
}

#[test]
fn restricted_modes_cannot_use_the_normal_profile_even_if_desktop_supplies_its_ids() {
    let now = Instant::now();
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        let mut locked = Account::for_profile(mode, local(), id(4), Some(id(5)));
        for action in [
            Action::Login(GOOGLE),
            Action::Authorize(repository()),
            Action::Authorize(source(9)),
        ] {
            assert!(matches!(
                locked.begin(action, now, later(now)),
                Err(Error::Disabled)
            ));
        }
    }
}

#[test]
fn expired_and_wrong_target_replies_are_never_installed_even_in_a_session() {
    let now = Instant::now();
    let mut a = profile();
    for bad in 0..6 {
        let req = a.begin(Action::Login(GITHUB), now, later(now)).unwrap();
        if bad != 0 {
            a.accept_callback(&req, GITHUB, now).unwrap();
        }
        let mut identity = Identity {
            space: space(10),
            methods: Methods::Only(GITHUB),
        };
        if bad == 1 {
            identity.methods = Methods::Only(GOOGLE);
        }
        if bad == 2 {
            identity.space.service = id(17);
        }
        let reply = Reply {
            credential: id(31),
            device: if bad == 3 { id(9) } else { local().device },
            expires_at: if bad == 4 { now } else { later(now) },
            grant: Granted::Iris(identity),
        };
        let when = if bad == 5 { later(now) } else { now };
        assert!(a.finish(&req, Ok(reply), when, |_| panic!()).is_err());
        assert!(a.identity(now).is_none());
        assert!(!req.live(now));
    }
    let req = a
        .begin(Action::Authorize(source(9)), now, later(now))
        .unwrap();
    let reply = Reply {
        credential: id(31),
        device: local().device,
        expires_at: later(now),
        grant: Granted::External(source(7)),
    };
    assert!(a.finish(&req, Ok(reply), now, |_| panic!()).is_err());
}

#[test]
fn no_vault_is_session_only_while_a_conflicting_slot_is_preserved() {
    let now = Instant::now();
    let mut account = profile();
    for failure in [VaultError::ChangedOrUnreadable, VaultError::Unavailable] {
        let req = account
            .begin(Action::Login(GOOGLE), now, later(now))
            .unwrap();
        account.accept_callback(&req, GOOGLE, now).unwrap();
        let reply = Reply {
            credential: id(31),
            device: local().device,
            expires_at: later(now),
            grant: Granted::Iris(Identity {
                space: space(10),
                methods: Methods::Only(GOOGLE),
            }),
        };
        let result = account.finish(&req, Ok(reply), now, |slot| {
            assert!(slot.local == local());
            assert!(slot.authority == Authority::Iris(space(10)));
            assert_eq!(slot.credential, id(31));
            Err(failure)
        });
        assert!(
            account
                .finish(&req, Err(Error::Unavailable), now, |_| panic!())
                .is_err()
        );
        if failure == VaultError::Unavailable {
            assert_eq!(result, Ok(Retention::SessionOnly));
        } else {
            assert_eq!(result, Err(Error::VaultConflict));
            assert!(account.identity(now).is_none());
        }
    }
    let lease = account.lease(Authority::Iris(space(10)), now).unwrap();
    assert_eq!(lease.retention(), Retention::SessionOnly);
    assert!(
        account
            .resolve(&lease, Authority::External(repository()), now)
            .is_none()
    );
    assert!(account.identity(later(now)).is_none());
    drop(account);
    assert!(!lease.live(now));
    assert!(profile().identity(now).is_none());
}

#[test]
fn revoking_one_source_does_not_release_credentials_to_a_different_recipient() {
    let now = Instant::now();
    let mut a = Account::for_profile(ProfileMode::Normal, local(), id(4), None);
    let one = authorize(&mut a, source(9), now);
    let two = authorize(&mut a, source(8), now);
    assert!(
        a.resolve(&one, Authority::External(source(8)), now)
            .is_none()
    );
    assert!(
        a.resolve(&one, Authority::External(source(9)), now)
            .is_some()
    );
    assert!(a.revoke(source(9)).is_some());
    assert!(!a.current(&one, now));
    assert!(a.current(&two, now));
    assert!(a.device_revoked(&two, now).is_none());
}

#[test]
fn recipients_and_profile_openings_stay_distinct_even_with_identical_handle_numbers() {
    let now = Instant::now();
    let mut account = profile();
    let repo = |installation, account, repository| External::PrivateRepository {
        installation: id(installation),
        account: id(account),
        repository: id(repository),
    };
    let media = |installation, service, account, endpoint| External::Source {
        installation: id(installation),
        service: id(service),
        account: id(account),
        endpoint: id(endpoint),
    };
    let recipients = [
        repository(),
        repo(8, 10, 11),
        repo(9, 12, 11),
        repo(9, 10, 13),
        source(9),
        media(8, 5, 10, 11),
        media(9, 6, 10, 11),
        media(9, 5, 12, 11),
        media(9, 5, 10, 13),
    ];
    // Both helpers deliberately issue the same synthetic credential ID.
    let iris = login(&mut account, 10, now);
    let leases = recipients.map(|key| authorize(&mut account, key, now));
    for (key, lease) in recipients.into_iter().zip(&leases) {
        let target = Authority::External(key);
        assert!(account.resolve(&iris, target, now).is_none());
        assert!(
            account
                .resolve(lease, Authority::Iris(space(10)), now)
                .is_none()
        );
        for other in recipients {
            assert_eq!(
                account
                    .resolve(lease, Authority::External(other), now)
                    .is_some(),
                key == other
            );
        }
    }
    for different in [
        Local {
            channel: id(20),
            ..local()
        },
        Local {
            profile: id(21),
            ..local()
        },
        Local {
            device: id(22),
            ..local()
        },
        local(),
    ] {
        let mut reopened = Account::for_profile(ProfileMode::Normal, different, id(8), Some(id(5)));
        let target = Authority::External(repository());
        let fresh = authorize(&mut reopened, repository(), now);
        assert!(reopened.resolve(&leases[0], target, now).is_none());
        assert!(account.resolve(&fresh, target, now).is_none());
        assert!(reopened.resolve(&fresh, target, now).unwrap().local == different);
    }
    assert!(account.revoke(repository()).is_some());
    assert!(!account.current(&leases[0], now));
    assert!(leases[1..].iter().all(|lease| account.current(lease, now)));
    assert!(account.current(&iris, now));
}

#[test]
fn signing_out_mid_login_rejects_old_reply_without_disturbing_new_request() {
    let now = Instant::now();
    let mut a = profile();
    let old = a.begin(Action::Login(GOOGLE), now, later(now)).unwrap();
    assert!(matches!(
        a.begin(Action::Login(GITHUB), now, later(now)),
        Err(Error::Busy)
    ));
    assert_eq!(old.profile_session(), id(4));
    assert!(old.local() == local());
    assert_eq!(old.service(), Some(id(5)));
    a.accept_callback(&old, GOOGLE, now).unwrap();
    assert!(a.logout().is_none());
    let current = a.begin(Action::Login(GITHUB), now, later(now)).unwrap();
    let old_reply = Reply {
        credential: id(31),
        device: local().device,
        expires_at: later(now),
        grant: Granted::Iris(Identity {
            space: space(10),
            methods: Methods::Only(GOOGLE),
        }),
    };
    assert_eq!(
        a.finish(&old, Ok(old_reply), now, |_| panic!()),
        Err(Error::Stale)
    );
    assert!(current.live(now));
    let mut service = Service::default();
    assert!(service.answer(&mut a, &current, GITHUB, 11, now).is_ok());
    assert!(a.identity(now).unwrap().space == space(11));
    assert_eq!(service.saved.len(), 1);
}

#[test]
fn revoking_pending_authorization_and_expiring_a_repository_are_local_to_it() {
    let now = Instant::now();
    let mut a = profile();
    let iris = login(&mut a, 10, now);
    let mut request = a
        .begin(Action::Authorize(repository()), now, later(now))
        .unwrap();
    assert_eq!(request.service(), None);
    assert!(request.origin().is_none());
    assert!(a.revoke(repository()).is_none());
    assert!(!request.live(now));
    request = a
        .begin(Action::Authorize(repository()), now, later(now))
        .unwrap();
    let end = now + Duration::from_secs(1);
    let short = Reply {
        credential: id(32),
        device: local().device,
        expires_at: end,
        grant: Granted::External(repository()),
    };
    a.finish(&request, Ok(short), now, |_| Ok(())).unwrap();
    assert!(a.lease(Authority::External(repository()), end).is_none());
    assert!(a.current(&iris, end));
}

#[test]
fn asynchronous_exchange_cannot_be_started_twice_or_completed_without_its_origin() {
    let now = Instant::now();
    let mut a = profile();
    let cancelled = a.begin(Action::Login(GOOGLE), now, later(now)).unwrap();
    assert!(matches!(
        a.exchange(&cancelled, now, |_| panic!()),
        Err(Error::WrongTarget)
    ));
    a.accept_callback(&cancelled, GOOGLE, now).unwrap();
    let late = a
        .exchange(&cancelled, now, |_| Err(Error::Unavailable))
        .unwrap();
    assert!(a.cancel(&cancelled));

    let current = a.begin(Action::Login(GOOGLE), now, later(now)).unwrap();
    a.accept_callback(&current, GOOGLE, now).unwrap();
    let actual = a
        .exchange(&current, now, |_| Err(Error::Unavailable))
        .unwrap();
    assert!(matches!(
        a.exchange(&current, now, |_| panic!()),
        Err(Error::Stale)
    ));
    assert_eq!(
        a.finish(&current, Err(Error::Unavailable), now, |_| panic!()),
        Err(Error::Stale)
    );
    assert_eq!(
        a.finish_response(&current, late, now, |_| panic!()),
        Err(Error::Stale)
    );
    assert!(current.live(now));
    assert_eq!(
        a.finish_response(&current, actual, now, |_| panic!()),
        Err(Error::Unavailable)
    );
    assert!(!current.live(now));
    assert!(a.identity(now).is_none());
    assert_eq!(a.pending_count(now), None);
}
