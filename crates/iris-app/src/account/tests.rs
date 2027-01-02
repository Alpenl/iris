mod fields;
mod recovery;
mod sync;
use super::*;
use std::time::Duration;

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}
fn accepted(head: u64, changes: &[Id]) -> Result<super::sync::Receipt, super::sync::PreviewError> {
    Ok(super::sync::Receipt {
        revision: id(head),
        changes: changes.to_vec(),
    })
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

fn make_reply(credential: u64, expires_at: Instant, grant: Granted) -> Reply {
    Reply {
        credential: id(credential),
        device: local().device,
        expires_at,
        grant,
    }
}
fn iris_reply(account: u64, methods: Methods, now: Instant) -> Reply {
    make_reply(
        31,
        later(now),
        Granted::Iris(Identity {
            space: space(account),
            methods,
        }),
    )
}
fn ext_reply(target: External, now: Instant) -> Reply {
    make_reply(31, later(now), Granted::External(target))
}

fn begin(a: &mut Account, action: Action, now: Instant) -> Result<Request, Error> {
    a.begin(action, now, later(now))
}
fn login(a: &mut Account, who: u64, now: Instant) -> Lease {
    let req = begin(a, Action::Login(GOOGLE), now).unwrap();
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
        assert!(begin(&mut account, action, now).is_err());
    }
    let mut account = Account::for_profile(ProfileMode::Normal, local(), id(4), None);
    assert!(begin(&mut account, Action::Login(GITHUB), now).is_err());
    assert!(account.identity(now).is_none());
    let mut account = profile();
    assert!(begin(&mut account, Action::Bind(GOOGLE), now).is_err());
    let repo_auth = Authority::External(repository());
    assert!(account.lease(repo_auth, now).is_none());
    assert_eq!(server.exchanges, 0);
    let req = begin(&mut account, Action::Login(GITHUB), now).unwrap();
    assert_eq!(
        server.answer(&mut account, &req, GITHUB, 11, now),
        Ok(Retention::System)
    );
    assert_eq!((server.exchanges, server.saved.len()), (1, 1));
    assert!(account.lease(repo_auth, now).is_none());
}

#[test]
fn browser_state_is_single_use_and_bound_to_profile_provider_and_expiry() {
    let now = Instant::now();
    let mut a = profile();
    let mut other = Account::for_profile(ProfileMode::Normal, local(), id(7), Some(id(5)));
    let mut service = Service::default();
    let first = begin(&mut a, Action::Login(GOOGLE), now).unwrap();
    let other_req = begin(&mut other, Action::Login(GOOGLE), now).unwrap();
    assert!(service.answer(&mut other, &first, GOOGLE, 10, now).is_err());
    assert!(service.answer(&mut a, &first, GITHUB, 10, now).is_err());
    assert!(
        service
            .answer(&mut other, &other_req, GOOGLE, 10, later(now))
            .is_err()
    );
    assert_eq!(service.exchanges, 0);
    a.cancel(&first);
    let req = begin(&mut a, Action::Login(GOOGLE), now).unwrap();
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
    let (alice, bob) = (Service::subject(GOOGLE, 10), Service::subject(GITHUB, 11));
    assert_eq!(alice.email, bob.email);
    let original = login(&mut account, alice.account, now);
    assert!(begin(&mut account, Action::Login(GITHUB), now).is_err());
    assert_eq!(
        begin(&mut account, Action::Unbind(GOOGLE), now).err(),
        Some(Error::LastProvider)
    );
    let link = begin(&mut account, Action::Bind(GITHUB), now).unwrap();
    let mut server = Service::default();
    assert_eq!(
        server.answer(&mut account, &link, bob.provider, bob.account, now),
        Err(Error::OwnedElsewhere)
    );
    assert!(account.current(&original, now));
    assert!(server.saved.is_empty());

    // A successful HTTP response naming the other principal must also fail.
    let link = begin(&mut account, Action::Bind(GITHUB), now).unwrap();
    account.accept_callback(&link, GITHUB, now).unwrap();
    let other = make_reply(
        32,
        later(now),
        Granted::Iris(Identity {
            space: space(bob.account),
            methods: Methods::Both,
        }),
    );
    assert_eq!(
        account.finish(&link, Ok(other), now, |_| panic!()),
        Err(Error::OwnedElsewhere)
    );
    assert!(account.current(&original, now));

    for (action, provider, methods) in [
        (Action::Bind(GITHUB), GITHUB, Methods::Both),
        (Action::Unbind(GOOGLE), GOOGLE, Methods::Only(GITHUB)),
    ] {
        let req = begin(&mut account, action, now).unwrap();
        if matches!(action, Action::Bind(_)) {
            account.accept_callback(&req, provider, now).unwrap();
        }
        assert!(
            account
                .finish(&req, Ok(iris_reply(10, methods, now)), now, |_| Ok(()))
                .is_ok()
        );
    }
    assert_eq!(
        begin(&mut account, Action::Unbind(GITHUB), now).err(),
        Some(Error::LastProvider)
    );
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
    let mut reply = ext_reply(target, now);
    reply.device = req.local().device;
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
    assert!(revoked.authority == Authority::External(repository()) && !old.live(now));
    assert!(
        a.finish(
            &pending,
            Ok(ext_reply(repository(), now)),
            now,
            |_| panic!()
        )
        .is_err()
    );
    let fresh = authorize(&mut a, repository(), now);
    assert!(
        !a.current(&old, now)
            && a.current(&fresh, now)
            && a.current(&identity, now)
            && a.current(&source_grant, now)
    );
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
    assert!(slot.authority == Authority::Iris(space(10)) && !old.live(now));
    let b = login(&mut a, 11, now);
    assert!(
        a.finish(
            &pending,
            Ok(iris_reply(10, Methods::Both, now)),
            now,
            |_| panic!()
        )
        .is_err()
    );
    assert!(a.current(&b, now) && a.device_revoked(&b, now).is_some());
    let fresh = login(&mut a, 10, now);
    assert!(a.device_revoked(&old, now).is_none() && a.current(&fresh, now));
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
            assert_eq!(
                locked.begin(action, now, later(now)).err(),
                Some(Error::Disabled)
            );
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
        assert!(a.identity(now).is_none() && !req.live(now));
    }
    let req = a
        .begin(Action::Authorize(source(9)), now, later(now))
        .unwrap();
    assert!(
        a.finish(&req, Ok(ext_reply(source(7), now)), now, |_| panic!())
            .is_err()
    );
}

#[test]
fn no_vault_is_session_only_while_a_conflicting_slot_is_preserved() {
    let now = Instant::now();
    let mut account = profile();
    for failure in [
        VaultError::ChangedOrUnreadable,
        VaultError::SecretTooLong,
        VaultError::Unavailable,
    ] {
        let req = account
            .begin(Action::Login(GOOGLE), now, later(now))
            .unwrap();
        account.accept_callback(&req, GOOGLE, now).unwrap();
        let result = account.finish(
            &req,
            Ok(iris_reply(10, Methods::Only(GOOGLE), now)),
            now,
            |slot| {
                assert!(slot.local == local() && slot.authority == Authority::Iris(space(10)));
                assert_eq!(slot.credential, id(31));
                Err(failure)
            },
        );
        assert!(
            account
                .finish(&req, Err(Error::Unavailable), now, |_| panic!())
                .is_err()
        );
        match failure {
            VaultError::Unavailable | VaultError::SecretTooLong => {
                assert_eq!(result, Ok(Retention::SessionOnly));
                if failure == VaultError::SecretTooLong {
                    let lease = account.lease(Authority::Iris(space(10)), now).unwrap();
                    assert_eq!(lease.retention(), Retention::SessionOnly);
                    assert!(account.logout().is_some());
                }
            }
            VaultError::ChangedOrUnreadable => {
                assert_eq!(result, Err(Error::VaultConflict));
                assert!(account.identity(now).is_none());
            }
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
    assert!(!lease.live(now) && profile().identity(now).is_none());
}

#[test]
fn revoking_one_source_does_not_release_credentials_to_a_different_recipient() {
    let now = Instant::now();
    let mut a = Account::for_profile(ProfileMode::Normal, local(), id(4), None);
    let (one, two) = (
        authorize(&mut a, source(9), now),
        authorize(&mut a, source(8), now),
    );
    assert!(
        a.resolve(&one, Authority::External(source(8)), now)
            .is_none()
    );
    assert!(
        a.resolve(&one, Authority::External(source(9)), now)
            .is_some()
    );
    assert!(a.revoke(source(9)).is_some());
    assert!(!a.current(&one, now) && a.current(&two, now) && a.device_revoked(&two, now).is_none());
}

#[test]
fn recipients_and_profile_openings_stay_distinct_even_with_identical_handle_numbers() {
    let now = Instant::now();
    let mut account = profile();
    let repo = |i, a, r| External::PrivateRepository {
        installation: id(i),
        account: id(a),
        repository: id(r),
    };
    let media = |i, s, a, e| External::Source {
        installation: id(i),
        service: id(s),
        account: id(a),
        endpoint: id(e),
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
    let iris = login(&mut account, 10, now);
    let leases = recipients.map(|key| authorize(&mut account, key, now));
    for (key, lease) in recipients.into_iter().zip(&leases) {
        assert!(
            account
                .resolve(&iris, Authority::External(key), now)
                .is_none()
        );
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
    let loc = |c, p, d| Local {
        channel: id(c),
        profile: id(p),
        device: id(d),
    };
    for different in [loc(20, 2, 3), loc(1, 21, 3), loc(1, 2, 22), local()] {
        let mut reopened = Account::for_profile(ProfileMode::Normal, different, id(8), Some(id(5)));
        let target = Authority::External(repository());
        let fresh = authorize(&mut reopened, repository(), now);
        assert!(reopened.resolve(&leases[0], target, now).is_none());
        assert!(account.resolve(&fresh, target, now).is_none());
        assert!(reopened.resolve(&fresh, target, now).unwrap().local == different);
    }
    assert!(account.revoke(repository()).is_some());
    assert!(!account.current(&leases[0], now) && account.current(&iris, now));
    assert!(leases[1..].iter().all(|lease| account.current(lease, now)));
}

#[test]
fn signing_out_mid_login_rejects_old_reply_without_disturbing_new_request() {
    let now = Instant::now();
    let mut a = profile();
    let old = begin(&mut a, Action::Login(GOOGLE), now).unwrap();
    assert_eq!(
        begin(&mut a, Action::Login(GITHUB), now).err(),
        Some(Error::Busy)
    );
    assert_eq!((old.profile_session(), old.service()), (id(4), Some(id(5))));
    assert!(old.local() == local());
    a.accept_callback(&old, GOOGLE, now).unwrap();
    assert!(a.logout().is_none());
    let current = begin(&mut a, Action::Login(GITHUB), now).unwrap();
    assert_eq!(
        a.finish(
            &old,
            Ok(iris_reply(10, Methods::Only(GOOGLE), now)),
            now,
            |_| panic!()
        ),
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
    let mut request = begin(&mut a, Action::Authorize(repository()), now).unwrap();
    assert!(request.service().is_none());
    assert!(request.origin().is_none());
    assert!(a.revoke(repository()).is_none());
    assert!(!request.live(now));
    request = begin(&mut a, Action::Authorize(repository()), now).unwrap();
    let end = now + Duration::from_secs(1);
    let short = make_reply(32, end, Granted::External(repository()));
    a.finish(&request, Ok(short), now, |_| Ok(())).unwrap();
    assert!(a.lease(Authority::External(repository()), end).is_none());
    assert!(a.current(&iris, end));
}

#[test]
fn asynchronous_exchange_cannot_be_started_twice_or_completed_without_its_origin() {
    let now = Instant::now();
    let mut a = profile();
    let cancelled = a.begin(Action::Login(GOOGLE), now, later(now)).unwrap();
    assert_eq!(
        a.exchange(&cancelled, now, |_| panic!()).err(),
        Some(Error::WrongTarget)
    );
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
    assert_eq!(
        a.exchange(&current, now, |_| panic!()).err(),
        Some(Error::Stale)
    );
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
    assert!(!current.live(now) && a.identity(now).is_none() && a.pending_count(now).is_none());
}

#[test]
fn expired_session_requires_sign_out_before_logging_in_new_account() {
    let now = Instant::now();
    let mut account = profile();
    let lease_a = login(&mut account, 10, now);
    assert!(account.current(&lease_a, now));

    // Advance past account A's expiry: identity(now) is None, yet signed_in still
    // owns account A's vault slot so direct Login must fail with SignOutRequired.
    let expired = later(now) + Duration::from_secs(1);
    assert!(account.identity(expired).is_none());
    assert!(!account.current(&lease_a, expired));
    assert_eq!(
        begin(&mut account, Action::Login(GITHUB), expired).err(),
        Some(Error::SignOutRequired)
    );

    // Explicit logout returns account A's expired slot so the adapter can delete it
    // from the OS vault / session fallback before account B signs in.
    let slot_a = account
        .logout()
        .expect("expired session must yield its slot on logout");
    assert!(slot_a.authority == Authority::Iris(space(10)));
    assert!(account.logout().is_none());

    let req_b = begin(&mut account, Action::Login(GITHUB), expired).unwrap();
    let mut server = Service::default();
    assert_eq!(
        server.answer(&mut account, &req_b, GITHUB, 11, expired),
        Ok(Retention::System)
    );
    assert!(account.identity(expired).map(|i| i.space) == Some(space(11)));
}
