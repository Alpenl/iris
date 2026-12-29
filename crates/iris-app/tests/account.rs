//! M4-1a exercises the public application API with two clients. The mock
//! service receives opaque change IDs only, never a sync record or filename.
#[path = "account/service.rs"]
mod service;

use iris_app::account::{
    Account, Action, Authority, Error, External, Granted, Id, Identity, Local, Methods, Provider,
    Reply, Request, Retention, Slot, Space, VaultError,
    sync::{
        self, Category, Coverage, Delivery, Key, LocalRow, PreviewError, Record, Snapshot, Stamp,
        Value,
    },
};
use iris_core::ProfileMode;
use service::{Mailbox, Receipt, isolated};
use std::{
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}

fn space(owner: u64) -> Space {
    Space {
        service: id(7),
        account: id(owner),
        space: id(90),
    }
}

fn later(now: Instant) -> Instant {
    now + Duration::from_secs(60)
}

const GOOGLE: Action = Action::Login(Provider::Google);
const GITHUB: Action = Action::Login(Provider::GitHub);

fn repository() -> External {
    External::PrivateRepository {
        installation: id(9),
        account: id(11),
        repository: id(12),
    }
}

fn source() -> External {
    External::Source {
        installation: id(9),
        service: id(7),
        account: id(11),
        endpoint: id(12),
    }
}

#[derive(Default)]
struct Vault {
    failure: Option<VaultError>,
    attempts: usize,
    retained: Vec<Slot>,
}

impl Vault {
    fn remember(&mut self, slot: Slot) -> Result<(), VaultError> {
        self.attempts += 1;
        if let Some(error) = self.failure {
            return Err(error);
        }
        // A successful secure write replaces precisely one local recipient.
        // Delayed cleanup below compares the full slot, including its revision.
        self.retained
            .retain(|prior| prior.local != slot.local || prior.authority != slot.authority);
        self.retained.push(slot);
        Ok(())
    }

    fn forget(&mut self, slot: Slot) {
        self.retained.retain(|prior| *prior != slot);
    }
}

type Answer<T> = iris_app::account::Response<Receiver<Result<T, Error>>>;
struct Attempt(Request, Answer<Reply>);

struct Client {
    account: Account,
    local: Local,
    vault: Vault,
}

impl Client {
    fn new(device: u64, mode: ProfileMode, configured: bool) -> Self {
        let local = Local {
            channel: id(1),
            profile: id(device + 100),
            device: id(device),
        };
        let service = configured.then(|| id(7));
        Self {
            local,
            account: Account::for_profile(mode, local, id(device + 200), service),
            vault: Vault::default(),
        }
    }

    fn begin(&mut self, service: &Mailbox, action: Action, now: Instant) -> Result<Attempt, Error> {
        let request = self.account.begin(action, now, later(now))?;
        if let Action::Login(provider) | Action::Bind(provider) = request.action() {
            self.account.accept_callback(&request, provider, now)?;
        }
        let origin = request.origin().map(|space| {
            let target = Authority::Iris(space);
            let lease = self.account.lease(target, now).unwrap();
            (
                space,
                self.account
                    .resolve(&lease, target, now)
                    .unwrap()
                    .credential,
            )
        });
        let answer = self.account.exchange(&request, now, |req| {
            let service_id = req.service();
            let device = req.local().device;
            service.call(move |s| s.exchange(action, device, service_id, origin, later(now)))
        })?;
        Ok(Attempt(request, answer))
    }

    fn finish(&mut self, attempt: Attempt, now: Instant) -> Result<Retention, Error> {
        let Attempt(request, reply) = attempt;
        self.account
            .finish_response(&request, reply.map(|rx| rx.recv().unwrap()), now, |slot| {
                self.vault.remember(slot)
            })
    }

    fn perform(
        &mut self,
        service: &Mailbox,
        action: Action,
        now: Instant,
    ) -> Result<Retention, Error> {
        let attempt = self.begin(service, action, now)?;
        self.finish(attempt, now)
    }

    fn clear(&mut self, service: &Mailbox, slot: Slot) {
        self.vault.forget(slot);
        service
            .call(move |s| s.revoke(slot.local.device, slot.authority, slot.credential))
            .recv()
            .unwrap();
    }

    fn sign_out(&mut self, service: &Mailbox) {
        if let Some(slot) = self.account.logout() {
            self.clear(service, slot);
        }
    }

    fn stamp(&self, owner: u64, revision: u64) -> Stamp {
        Stamp {
            local: self.local,
            space: space(owner),
            revision: id(revision),
        }
    }

    fn offer(&mut self, service: &Mailbox, owner: u64, now: Instant) -> Pending {
        let local = self.stamp(owner, 2);
        let remote = self.stamp(owner, 3);
        // Deliberately reuse the same change ID under different accounts.
        let rows = [
            LocalRow {
                record: Record {
                    key: Key {
                        category: Category::Favorite,
                        id: id(1),
                    },
                    value: Some(Value::Favorite),
                },
                base: None,
                change: Some(id(41)),
            },
            LocalRow {
                record: Record {
                    key: Key {
                        category: Category::Bookmark,
                        id: id(2),
                    },
                    value: Some(Value::Bookmark(id(2))),
                },
                base: None,
                change: Some(id(42)),
            },
        ];
        let lease = self
            .account
            .lease(Authority::Iris(local.space), now)
            .unwrap();
        let preview = sync::preview(
            &self.account,
            lease,
            &[Category::Favorite],
            Snapshot {
                stamp: local,
                rows: &rows,
                coverage: Coverage::Full,
            },
            Snapshot {
                stamp: remote,
                rows: &[],
                coverage: Coverage::Full,
            },
            now,
        )
        .unwrap();
        assert_eq!(preview.review(&self.account, now).unwrap().omitted, 1);
        let batch = preview
            .confirm_pending(
                &mut self.account,
                local,
                remote,
                now,
                sync::Quota {
                    used: 0,
                    limit: 100,
                },
                &[sync::Cost {
                    change: id(41),
                    previous: 0,
                    next: 4,
                }],
            )
            .unwrap();
        let (delivery, answer) = batch
            .dispatch(&self.account, local, remote, now, |slot, ids| {
                let device = slot.local.device;
                let credential = slot.credential;
                let target = remote.space;
                let ids = ids.to_vec();
                service.call(move |s| s.receive(device, target, credential, ids))
            })
            .unwrap();
        Pending {
            local,
            remote,
            delivery,
            answer,
        }
    }
}

struct Pending {
    local: Stamp,
    remote: Stamp,
    delivery: Delivery,
    answer: Answer<Receipt>,
}

impl Pending {
    fn finish(
        self,
        client: &mut Client,
        now: Instant,
        commit: impl FnOnce(&[Id]) -> bool,
    ) -> Result<(), PreviewError> {
        let mut origin = self.remote;
        let response = self.answer.map(|answer| {
            let receipt = answer.recv().unwrap().unwrap();
            origin.local.device = receipt.device;
            origin.space = receipt.space;
            receipt.ids
        });
        self.delivery.acknowledge(
            &mut client.account,
            self.local,
            origin,
            now,
            response,
            commit,
        )
    }
}

#[test]
fn no_implicit_request_or_credential_probe_for_guests_or_disabled_modes() {
    let now = Instant::now();
    let report = isolated(|service| {
        for (mode, configured) in [
            (ProfileMode::Normal, false),
            (ProfileMode::Normal, true),
            (ProfileMode::Safe, true),
            (ProfileMode::Private, true),
        ] {
            let mut client = Client::new(101, mode, configured);
            assert!(client.account.identity(now).is_none());
            assert_eq!(client.account.pending_count(now), None);
            assert!(
                client
                    .account
                    .lease(Authority::Iris(space(10)), now)
                    .is_none()
            );
            if mode != ProfileMode::Normal || !configured {
                assert_eq!(client.perform(service, GOOGLE, now), Err(Error::Disabled));
                assert_eq!(client.perform(service, GITHUB, now), Err(Error::Disabled));
            }
            if mode != ProfileMode::Normal {
                for key in [repository(), source()] {
                    assert_eq!(
                        client.perform(service, Action::Authorize(key), now),
                        Err(Error::Disabled)
                    );
                }
            }
            assert_eq!(client.vault.attempts, 0);
        }
    });
    assert_eq!(report.requests, 0);
}

#[test]
fn signing_out_as_a_guest_does_not_cancel_independent_authorizations() {
    let now = Instant::now();
    let report = isolated(|service| {
        for configured in [false, true] {
            let mut client = Client::new(101, ProfileMode::Normal, configured);
            let media = source();
            let repository = repository();
            client
                .perform(service, Action::Authorize(media), now)
                .unwrap();
            let source = client
                .account
                .lease(Authority::External(media), now)
                .unwrap();
            let approval = client
                .begin(service, Action::Authorize(repository), now)
                .unwrap();
            client.sign_out(service);
            assert!(client.account.current(&source, now));
            assert_eq!(client.finish(approval, now), Ok(Retention::System));
            if configured {
                let login = client.begin(service, GITHUB, now).unwrap();
                client.sign_out(service);
                assert_eq!(client.finish(login, now), Err(Error::Stale));
            }
            assert!(client.account.current(&source, now));
            assert!(
                client
                    .account
                    .lease(Authority::External(repository), now)
                    .is_some()
            );
            assert!(client.account.identity(now).is_none());
            assert_eq!(client.vault.attempts, 2);
        }
    });
    assert_eq!(report.requests, 5);
    assert!(report.revoked.is_empty());
    assert!(report.deliveries.is_empty());
}

#[test]
fn two_clients_hold_late_login_and_sync_replies_across_account_switches() {
    let now = Instant::now();
    let report = isolated(|service| {
        let mut left = Client::new(101, ProfileMode::Normal, true);
        let mut right = Client::new(102, ProfileMode::Normal, true);
        let old_login = left.begin(service, GOOGLE, now).unwrap();
        left.sign_out(service);
        left.perform(service, GOOGLE, now).unwrap();
        right.perform(service, GITHUB, now).unwrap();
        let early = left.offer(service, 10, now);
        let other = right.offer(service, 11, now);
        assert_eq!(left.account.pending_count(now), Some(1));
        left.sign_out(service);
        assert_eq!(left.account.pending_count(now), None);
        left.perform(service, GITHUB, now).unwrap();
        assert_eq!(left.account.pending_count(now), Some(0));
        let own = left.offer(service, 11, now);
        let retained = left.vault.retained.clone();
        assert_eq!(left.finish(old_login, now), Err(Error::Stale));
        assert!(retained == left.vault.retained);
        assert_eq!(
            early.finish(&mut left, now, |_| panic!()),
            Err(PreviewError::Stale)
        );
        assert_eq!(left.account.pending_count(now), Some(1));
        assert!(left.account.identity(now).unwrap().space == space(11));
        assert_eq!(
            other.finish(&mut left, now, |_| panic!()),
            Err(PreviewError::Stale)
        );
        assert_eq!(right.account.pending_count(now), Some(1));
        own.finish(&mut left, now, |ids| ids == [id(41)]).unwrap();
        assert_eq!(left.account.pending_count(now), Some(0));

        left.sign_out(service);
        left.perform(service, GOOGLE, now).unwrap();
        // Login makes the old count visible. It cannot resend anything.
        assert_eq!(left.account.pending_count(now), Some(1));
        assert_eq!(right.account.pending_count(now), Some(1));
    });
    assert_eq!(report.deliveries.len(), 3);
    let mut sent = report.deliveries.into_iter();
    for (device, owner) in [(101, 10), (102, 11), (101, 11)] {
        let (actual_device, target, ids) = sent.next().unwrap();
        assert_eq!(actual_device, id(device));
        assert!(target == space(owner));
        assert_eq!(ids, [id(41)]);
    }
}

#[test]
fn same_email_does_not_grant_access_and_the_final_provider_stays_bound() {
    let now = Instant::now();
    let report = isolated(|service| {
        let mut alice = Client::new(101, ProfileMode::Normal, true);
        let mut bob = Client::new(102, ProfileMode::Normal, true);
        alice.perform(service, GOOGLE, now).unwrap();
        bob.perform(service, GITHUB, now).unwrap();
        assert_eq!(
            alice.perform(service, Action::Bind(Provider::GitHub), now),
            Err(Error::OwnedElsewhere)
        );
        assert_eq!(
            bob.perform(service, Action::Unbind(Provider::GitHub), now),
            Err(Error::LastProvider)
        );
        assert!(alice.account.identity(now).unwrap().space == space(10));
        assert!(bob.account.identity(now).unwrap().space == space(11));
        assert_eq!(alice.vault.attempts, 1);
        assert_eq!(bob.vault.attempts, 1);
    });
    assert_eq!(report.requests, 3);
}

#[test]
fn only_an_authenticated_owner_can_change_methods_and_sign_in_with_the_replacement() {
    let now = Instant::now();
    let report = service::with_github_owner(None, |service| {
        let mut owner = Client::new(101, ProfileMode::Normal, true);
        let mut peer = Client::new(102, ProfileMode::Normal, true);
        owner.perform(service, GOOGLE, now).unwrap();
        owner
            .perform(service, Action::Authorize(repository()), now)
            .unwrap();
        let initial = owner
            .account
            .lease(Authority::Iris(space(10)), now)
            .unwrap();
        let repo = owner
            .account
            .lease(Authority::External(repository()), now)
            .unwrap();
        let bind = Action::Bind(Provider::GitHub);
        let unbind = Action::Unbind(Provider::Google);
        let credential = owner
            .account
            .resolve(&initial, Authority::Iris(space(10)), now)
            .unwrap()
            .credential;
        let repo_credential = owner
            .account
            .resolve(&repo, Authority::External(repository()), now)
            .unwrap()
            .credential;
        let rejected = |device, handle| {
            let reply = service.call(move |s| {
                s.exchange(
                    bind,
                    device,
                    Some(id(7)),
                    Some((space(10), handle)),
                    later(now),
                )
            });
            assert!(matches!(reply.recv().unwrap(), Err(Error::WrongTarget)));
        };
        rejected(peer.local.device, credential);
        rejected(owner.local.device, repo_credential);
        assert_eq!(peer.perform(service, GITHUB, now), Err(Error::NotBound));

        owner.perform(service, bind, now).unwrap();
        assert!(!initial.live(now));
        assert!(owner.account.identity(now).unwrap().methods == Methods::Both);
        rejected(owner.local.device, credential);
        owner.perform(service, unbind, now).unwrap();
        assert!(owner.account.current(&repo, now));
        assert_eq!(owner.vault.retained.len(), 2);
        assert_eq!(
            owner.perform(service, Action::Unbind(Provider::GitHub), now),
            Err(Error::LastProvider)
        );
        let pending = owner
            .begin(service, Action::Authorize(source()), now)
            .unwrap();
        owner.sign_out(service);
        assert_eq!(owner.finish(pending, now), Err(Error::Stale));
        assert!(
            owner
                .account
                .lease(Authority::External(source()), now)
                .is_none()
        );
        assert!(!repo.live(now));
        assert_eq!(owner.vault.retained.len(), 1);
        assert!(
            owner
                .account
                .lease(Authority::External(repository()), now)
                .is_some()
        );
        assert_eq!(peer.perform(service, GOOGLE, now), Err(Error::NotBound));
        peer.perform(service, GITHUB, now).unwrap();
        let identity = peer.account.identity(now).unwrap();
        assert!(identity.space == space(10));
        assert!(identity.methods == Methods::Only(Provider::GitHub));
        assert!(
            peer.account
                .lease(Authority::External(repository()), now)
                .is_none()
        );
    });
    assert_eq!(report.revoked.len(), 1);
    assert!(report.deliveries.is_empty());
}

#[test]
fn private_repository_revocation_cannot_sign_out_iris_or_an_independent_source() {
    let now = Instant::now();
    let report = isolated(|service| {
        let mut client = Client::new(101, ProfileMode::Normal, true);
        let repo = repository();
        let source = source();
        client.perform(service, GITHUB, now).unwrap();
        let iris = client
            .account
            .lease(Authority::Iris(space(11)), now)
            .unwrap();
        assert!(
            client
                .account
                .lease(Authority::External(repo), now)
                .is_none()
        );
        client
            .perform(service, Action::Authorize(repo), now)
            .unwrap();
        client
            .perform(service, Action::Authorize(source), now)
            .unwrap();
        let old = client
            .account
            .lease(Authority::External(repo), now)
            .unwrap();
        let media = client
            .account
            .lease(Authority::External(source), now)
            .unwrap();
        assert!(
            client
                .account
                .resolve(&media, Authority::External(repo), now)
                .is_none()
        );
        let pending = client.begin(service, Action::Authorize(repo), now).unwrap();
        let slot = client.account.revoke(repo).unwrap();
        client.clear(service, slot);
        assert_eq!(client.finish(pending, now), Err(Error::Stale));
        assert!(!old.live(now));
        assert!(client.account.current(&iris, now));
        assert!(client.account.current(&media, now));
        assert_eq!(client.vault.retained.len(), 2);
        assert!(!client.vault.retained.contains(&slot));
    });
    assert_eq!(report.revoked.len(), 1);
}

#[test]
fn reauthorizing_a_recipient_replaces_only_its_credential_revision() {
    let now = Instant::now();
    let report = isolated(|service| {
        let mut client = Client::new(101, ProfileMode::Normal, false);
        for key in [repository(), source()] {
            client
                .perform(service, Action::Authorize(key), now)
                .unwrap();
        }
        for key in [repository(), source()] {
            let target = Authority::External(key);
            let before = client.account.lease(target, now).unwrap();
            let original = client.account.resolve(&before, target, now).unwrap();
            client
                .perform(service, Action::Authorize(key), now)
                .unwrap();
            assert!(!before.live(now));
            let after = client.account.lease(target, now).unwrap();
            let current = client.account.resolve(&after, target, now).unwrap();
            assert_ne!(original.credential, current.credential);
            assert_eq!(client.vault.retained.len(), 2);
            assert!(!client.vault.retained.contains(&original));
            client.clear(service, original);
            assert!(client.vault.retained.contains(&current));
            assert!(client.account.current(&after, now));

            client.vault.failure = Some(VaultError::ChangedOrUnreadable);
            assert_eq!(
                client.perform(service, Action::Authorize(key), now),
                Err(Error::VaultConflict)
            );
            client.vault.failure = None;
            assert!(client.account.current(&after, now));
            assert!(client.vault.retained.contains(&current));
        }
    });
    assert_eq!(report.revoked.len(), 2);
    assert!(report.deliveries.is_empty());
}

#[test]
fn unavailable_vault_does_not_persist_handles_or_fall_back_to_local_files() {
    let now = Instant::now();
    let report = isolated(|service| {
        let mut client = Client::new(101, ProfileMode::Normal, true);
        client.vault.failure = Some(VaultError::Unavailable);
        assert_eq!(
            client.perform(service, GOOGLE, now),
            Ok(Retention::SessionOnly)
        );
        let lease = client
            .account
            .lease(Authority::Iris(space(10)), now)
            .unwrap();
        assert_eq!(lease.retention(), Retention::SessionOnly);
        let external = [repository(), source()].map(|key| {
            assert_eq!(
                client.perform(service, Action::Authorize(key), now),
                Ok(Retention::SessionOnly)
            );
            let grant = client.account.lease(Authority::External(key), now).unwrap();
            assert_eq!(grant.retention(), Retention::SessionOnly);
            grant
        });
        assert_eq!(client.vault.attempts, 3);
        assert!(client.vault.retained.is_empty());
        drop(client);
        assert!(!lease.live(now));
        assert!(external.iter().all(|grant| !grant.live(now)));
        let mut next = Client::new(101, ProfileMode::Normal, true);
        assert!(next.account.identity(now).is_none());
        for key in [repository(), source()] {
            assert!(next.account.lease(Authority::External(key), now).is_none());
        }
        next.vault.failure = Some(VaultError::ChangedOrUnreadable);
        assert_eq!(
            next.perform(service, GITHUB, now),
            Err(Error::VaultConflict)
        );
        assert!(next.account.identity(now).is_none());
        assert!(next.vault.retained.is_empty());
    });
    assert_eq!(report.requests, 4);
    assert!(report.deliveries.is_empty());
}

#[test]
fn routing_a_response_to_the_wrong_delivery_does_not_clear_a_matching_change_id() {
    let now = Instant::now();
    let report = isolated(|service| {
        let mut client = Client::new(101, ProfileMode::Normal, true);
        client.perform(service, GOOGLE, now).unwrap();
        let mut alice = client.offer(service, 10, now);
        client.sign_out(service);
        client.perform(service, GITHUB, now).unwrap();
        let mut bob = client.offer(service, 11, now);
        // Even if the adapter hands A's response to B's active delivery,
        // the verified origin from A's response must still match.
        std::mem::swap(&mut alice.answer, &mut bob.answer);
        assert_eq!(
            bob.finish(&mut client, now, |_| panic!()),
            Err(PreviewError::Stale)
        );
        assert_eq!(client.account.pending_count(now), Some(1));
    });
    assert_eq!(report.deliveries.len(), 2);
    assert_eq!(report.deliveries[0].2, report.deliveries[1].2);
}

#[test]
fn relogin_to_the_same_account_cannot_turn_a_delayed_ack_into_a_fresh_one() {
    let now = Instant::now();
    isolated(|service| {
        let mut client = Client::new(101, ProfileMode::Normal, true);
        client.perform(service, GOOGLE, now).unwrap();
        let mut old = client.offer(service, 10, now);
        client.sign_out(service);
        client.perform(service, GOOGLE, now).unwrap();
        let mut fresh = client.offer(service, 10, now);
        // Same device, space, both revisions and change IDs. Only the
        // originating transport operation can distinguish these replies.
        std::mem::swap(&mut old.answer, &mut fresh.answer);
        assert_eq!(
            fresh.finish(&mut client, now, |_| true),
            Err(PreviewError::Stale)
        );
        assert_eq!(client.account.pending_count(now), Some(1));
    });
}

#[test]
fn swapping_same_provider_replies_cannot_install_a_cancelled_grant() {
    let now = Instant::now();
    isolated(|service| {
        let mut client = Client::new(101, ProfileMode::Normal, true);
        let mut cancelled = client.begin(service, GOOGLE, now).unwrap();
        client.sign_out(service);
        let mut current = client.begin(service, GOOGLE, now).unwrap();
        std::mem::swap(&mut cancelled.1, &mut current.1);
        assert_eq!(client.finish(current, now), Err(Error::Stale));
        assert!(client.account.identity(now).is_none());
        assert_eq!(client.vault.attempts, 0);
    });
}

#[test]
fn two_clients_reconnect_with_different_viewing_sessions_then_revoke_one_device() {
    let now = Instant::now();
    let report = isolated(|service| {
        let mut first = Client::new(101, ProfileMode::Normal, true);
        let mut second = Client::new(102, ProfileMode::Normal, true);
        first.perform(service, GOOGLE, now).unwrap();
        second.perform(service, GOOGLE, now).unwrap();

        // Peer content is a paired local fixture, never service data.
        let progress = |session, millis| Record {
            key: Key {
                category: Category::Progress,
                id: id(18),
            },
            value: Some(Value::Progress {
                session: id(session),
                millis,
            }),
        };
        let hour = progress(1, 3_600_000);
        let rewatch = progress(2, 300_000);
        let categories = &[Category::Progress];
        let reconnect = |client: &mut Client, own, peer| {
            let local = client.stamp(10, 4);
            let remote = client.stamp(10, 8);
            let edits = [LocalRow {
                record: own,
                base: Some(id(2)),
                change: Some(id(5)),
            }];
            let pulled = [sync::RemoteRow {
                record: peer,
                revision: id(6),
            }];
            let compare = |coverage| {
                sync::preview(
                    &client.account,
                    client
                        .account
                        .lease(Authority::Iris(space(10)), now)
                        .unwrap(),
                    categories,
                    Snapshot {
                        stamp: local,
                        rows: &edits,
                        coverage: Coverage::Full,
                    },
                    Snapshot {
                        stamp: remote,
                        rows: &pulled,
                        coverage,
                    },
                    now,
                )
            };
            assert!(matches!(
                compare(Coverage::CursorExpired),
                Err(PreviewError::FullSnapshotRequired)
            ));
            let plan = compare(Coverage::Full).unwrap();
            assert_eq!(plan.review(&client.account, now).unwrap().conflicts(), 1);
            plan.merge(&mut client.account, local, remote, now, &[], |rows| {
                assert!(rows[0].local == edits[0]);
                assert!(rows[0].alternate == Some(pulled[0]));
                Some(id(5))
            })
            .unwrap()
        };
        let a = reconnect(&mut first, hour, rewatch);
        let b = reconnect(&mut second, rewatch, hour);
        assert!(
            a.resume(&second.account, second.stamp(10, 5), categories, now)
                .is_err()
        );
        assert!(
            a.resume(&first.account, first.stamp(10, 5), categories, now)
                .is_ok()
        );
        let lease = first
            .account
            .lease(Authority::Iris(space(10)), now)
            .unwrap();
        let slot = first.account.device_revoked(&lease, now).unwrap();
        first.clear(service, slot);
        assert!(
            a.resume(&first.account, first.stamp(10, 5), categories, now)
                .is_err()
        );
        assert!(
            b.resume(&second.account, second.stamp(10, 5), categories, now)
                .is_ok()
        );
        let rejected = service
            .call(move |s| s.receive(slot.local.device, space(10), slot.credential, vec![id(5)]));
        assert!(matches!(rejected.recv().unwrap(), Err(Error::WrongTarget)));
        first.perform(service, GITHUB, now).unwrap();
        assert!(
            a.resume(&first.account, first.stamp(11, 5), categories, now)
                .is_err()
        );
    });
    assert_eq!(report.revoked.len(), 1);
    assert!(report.deliveries.is_empty());
}
