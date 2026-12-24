//! System DNS lookup deduplication and bounded worker slots.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};

use crate::rt::{ThreadRole, budget, spawn_thread};

use super::super::{CONNECT_TIMEOUT, HttpPhase};
use super::{HttpCancel, NetworkScope, remaining_timeout};

enum LookupResult {
    Addresses(Vec<IpAddr>),
    Failed(io::ErrorKind),
    AddressLimit,
}

impl LookupResult {
    fn new(result: io::Result<impl Iterator<Item = SocketAddr>>) -> Self {
        const MAX_ADDRESSES: usize = 64;
        let addrs = match result {
            Ok(addrs) => addrs,
            Err(err) => return Self::Failed(err.kind()),
        };
        let ips: Vec<_> = addrs
            .take(MAX_ADDRESSES + 1)
            .map(|addr| addr.ip())
            .collect();
        if ips.len() > MAX_ADDRESSES {
            Self::AddressLimit
        } else {
            Self::Addresses(ips)
        }
    }

    fn for_waiter(&self) -> Result<Vec<IpAddr>> {
        match self {
            Self::Addresses(ips) => Ok(ips.clone()),
            Self::Failed(kind) => Err(io::Error::from(*kind)).context(HttpPhase::DnsLookup),
            Self::AddressLimit => bail!("system DNS result exceeds address limit"),
        }
    }
}

struct LookupState {
    result: Option<LookupResult>,
    waiters: usize,
    abandoned: bool,
    deadline: Instant,
}

struct Lookup {
    state: Mutex<LookupState>,
    ready: Condvar,
}

impl Lookup {
    fn try_join(&self, end: Instant) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.result.is_none() && !s.abandoned {
            s.waiters += 1;
            s.deadline = s.deadline.max(end);
            true
        } else {
            false
        }
    }
}

struct DnsThreadGuard;
static ACTIVE_DNS_THREADS: AtomicUsize = AtomicUsize::new(0);
impl Drop for DnsThreadGuard {
    fn drop(&mut self) {
        ACTIVE_DNS_THREADS.fetch_sub(1, Ordering::AcqRel);
    }
}

struct LookupWaiter(Arc<Lookup>);
impl Drop for LookupWaiter {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.waiters = state.waiters.saturating_sub(1);
        if state.waiters == 0 && state.result.is_none() {
            state.abandoned = true;
        }
    }
}

pub(super) fn resolve_system(
    host: &str,
    cancel: &HttpCancel,
    deadline: Option<Instant>,
    scope: &NetworkScope,
) -> Result<Vec<IpAddr>> {
    // The platform resolver preserves the hosts file, split DNS, Bonjour, and
    // OS-level TUN / Fake-IP / DNS64 adapters (such as Surge or Clash TUN).
    // Share one active lookup per host, and prune abandoned stalled lookups so
    // hung OS getaddrinfo calls cannot wedge the 16-slot active cap.
    const MAX_ACTIVE_LOOKUPS: usize = budget::SYSTEM_DNS_ACTIVE_LOOKUPS;
    const MAX_DNS_THREADS: usize = budget::SYSTEM_DNS_WORKERS_GLOBAL;
    static LOOKUPS: Mutex<BTreeMap<String, Arc<Lookup>>> = Mutex::new(BTreeMap::new());

    let end = Instant::now() + remaining_timeout(cancel, deadline, CONNECT_TIMEOUT)?;
    let mut pending = LOOKUPS.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    pending.retain(|_, entry| {
        let s = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
        s.result.is_none() && (s.waiters > 0 || (!s.abandoned && now < s.deadline))
    });

    let key = host.to_owned();
    let lookup = if let Some(existing) = pending.get(&key).cloned() {
        if existing.try_join(end) {
            existing
        } else {
            pending.remove(&key);
            spawn_dns_lookup(
                &mut pending,
                key,
                end,
                scope,
                MAX_ACTIVE_LOOKUPS,
                MAX_DNS_THREADS,
                &LOOKUPS,
            )?
        }
    } else {
        spawn_dns_lookup(
            &mut pending,
            key,
            end,
            scope,
            MAX_ACTIVE_LOOKUPS,
            MAX_DNS_THREADS,
            &LOOKUPS,
        )?
    };
    drop(pending);

    let _waiter = LookupWaiter(lookup.clone());
    let wake_lookup = lookup.clone();
    let _cancel_reg = cancel.register_callback(Arc::new(move || {
        let _guard = wake_lookup
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        wake_lookup.ready.notify_all();
    }))?;

    let mut state = lookup.state.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if let Some(result) = state.result.as_ref() {
            return result.for_waiter();
        }
        let left = remaining_timeout(cancel, Some(end), CONNECT_TIMEOUT)?;
        state = lookup
            .ready
            .wait_timeout(state, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn spawn_dns_lookup(
    pending: &mut BTreeMap<String, Arc<Lookup>>,
    hostname: String,
    end: Instant,
    scope: &NetworkScope,
    max_active: usize,
    max_threads: usize,
    lookups: &'static Mutex<BTreeMap<String, Arc<Lookup>>>,
) -> Result<Arc<Lookup>> {
    if pending.len() >= max_active {
        bail!("system DNS lookup limit reached");
    }
    ACTIVE_DNS_THREADS
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < max_threads).then_some(n + 1)
        })
        .map_err(|_| anyhow!("system DNS worker thread limit reached"))?;
    let thread_guard = DnsThreadGuard;
    let dns_reservation = scope.policy.as_ref().map(|p| p.reserve_dns()).transpose()?;
    let lookup = Arc::new(Lookup {
        state: Mutex::new(LookupState {
            result: None,
            waiters: 1,
            abandoned: false,
            deadline: end,
        }),
        ready: Condvar::new(),
    });
    let worker = lookup.clone();
    let pending_key = hostname.clone();
    spawn_thread(ThreadRole::SystemDnsWorker, move || {
        let _thread_guard = thread_guard;
        let _dns_reservation = dns_reservation;
        let result = LookupResult::new((hostname.as_str(), 0).to_socket_addrs());
        {
            let mut state = worker.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.result = Some(result);
        }
        worker.ready.notify_all();
        let mut map = lookups.lock().unwrap_or_else(PoisonError::into_inner);
        if map.get(&hostname).is_some_and(|e| Arc::ptr_eq(e, &worker)) {
            map.remove(&hostname);
        }
    })?;
    pending.insert(pending_key, lookup.clone());
    Ok(lookup)
}

#[cfg(test)]
mod tests {
    use super::{HttpPhase, Lookup, LookupResult, LookupState, LookupWaiter};
    use std::io;
    use std::net::SocketAddr;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn shared_lookup_preserves_resolver_error_kind_without_private_message() {
        let error = io::Error::new(io::ErrorKind::TimedOut, "private.proxy.example");
        let result = LookupResult::new(Err::<std::iter::Empty<SocketAddr>, _>(error));
        for _ in 0..2 {
            let err = result.for_waiter().unwrap_err();
            assert_eq!(err.downcast_ref::<HttpPhase>(), Some(&HttpPhase::DnsLookup));
            assert_eq!(
                err.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::TimedOut
            );
            assert!(!format!("{err:#}").contains("private.proxy.example"));
        }
    }

    #[test]
    fn address_limit_is_not_a_resolver_failure() {
        let addr = SocketAddr::from(([127, 0, 0, 1], 0));
        let valid = LookupResult::new(Ok(std::iter::repeat_n(addr, 64)));
        assert_eq!(valid.for_waiter().unwrap().len(), 64);
        let oversized = LookupResult::new(Ok(std::iter::repeat(addr)));
        let err = oversized.for_waiter().unwrap_err();
        assert!(err.downcast_ref::<HttpPhase>().is_none());
        assert!(err.downcast_ref::<io::Error>().is_none());
    }

    impl Lookup {
        fn current_deadline(&self) -> Instant {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .deadline
        }

        fn is_abandoned(&self) -> bool {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .abandoned
        }
    }

    #[test]
    fn lookup_waiter_abandons_lookup_only_when_last_waiter_leaves() {
        let lookup = Arc::new(Lookup {
            state: Mutex::new(LookupState {
                result: None,
                waiters: 2,
                abandoned: false,
                deadline: Instant::now() + Duration::from_secs(5),
            }),
            ready: Condvar::new(),
        });
        let w1 = LookupWaiter(lookup.clone());
        let w2 = LookupWaiter(lookup.clone());
        drop(w1);
        assert!(!lookup.is_abandoned());
        drop(w2);
        assert!(lookup.is_abandoned());
    }

    #[test]
    fn joining_waiter_extends_live_worker_deadline_past_initial_caller_timeout() {
        let now = Instant::now();
        let short = now + Duration::from_millis(20);
        let extended = now + Duration::from_secs(10);
        let lookup = Arc::new(Lookup {
            state: Mutex::new(LookupState {
                result: None,
                waiters: 1,
                abandoned: false,
                deadline: short,
            }),
            ready: Condvar::new(),
        });
        let w1 = LookupWaiter(lookup.clone());
        assert_eq!(lookup.current_deadline(), short);

        assert!(lookup.try_join(extended));
        let w2 = LookupWaiter(lookup.clone());
        drop(w1);
        assert!(!lookup.is_abandoned());
        assert_eq!(lookup.current_deadline(), extended);
        drop(w2);
        assert!(lookup.is_abandoned());
        assert!(!lookup.try_join(extended));
    }

    #[test]
    fn try_join_rejects_lookup_marked_abandoned() {
        let lookup = Arc::new(Lookup {
            state: Mutex::new(LookupState {
                result: None,
                waiters: 0,
                abandoned: true,
                deadline: Instant::now() + Duration::from_secs(10),
            }),
            ready: Condvar::new(),
        });
        assert!(lookup.is_abandoned());
        assert!(!lookup.try_join(Instant::now() + Duration::from_secs(10)));
    }
}
