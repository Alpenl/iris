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
        let answer = self.account.exchange(&request, now, |req| {
            let service_id = req.service();
            let origin = req.origin();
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
            assert_eq!(client.vault.attempts, 0);
        }
    });
    assert_eq!(report.requests, 0);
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
fn private_repository_revocation_cannot_sign_out_iris_or_an_independent_source() {
    let now = Instant::now();
    let report = isolated(|service| {
        let mut client = Client::new(101, ProfileMode::Normal, true);
        let repo = External::PrivateRepository {
            installation: id(9),
            account: id(11),
            repository: id(12),
        };
        let source = External::Source {
            installation: id(9),
            service: id(7),
            account: id(11),
            endpoint: id(12),
        };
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
        assert_eq!(client.vault.attempts, 1);
        assert!(client.vault.retained.is_empty());
        drop(client);
        assert!(!lease.live(now));
        let mut next = Client::new(101, ProfileMode::Normal, true);
        assert!(next.account.identity(now).is_none());
        next.vault.failure = Some(VaultError::ChangedOrUnreadable);
        assert_eq!(
            next.perform(service, GITHUB, now),
            Err(Error::VaultConflict)
        );
        assert!(next.account.identity(now).is_none());
        assert!(next.vault.retained.is_empty());
    });
    assert_eq!(report.requests, 2);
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
