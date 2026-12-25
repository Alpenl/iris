//! Reservations cover queued, running and undelivered resources. Cancellation
//! never releases a reservation before its owner actually finishes.
use iris_api::v2::ErrorCode;
use iris_base::rt::budget;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum Resource {
    WasmBytes = 0,
    HostBytes,
    ControlStore,
    StreamStore,
    Task,
    Handle,
    Http,
    ControlHttp,
    WebSocket,
    Tcp,
    StreamRead,
    FileHash,
    TempBytes,
    Dns,
    Auth,
    PlaybackSession,
    StreamEntry,
    RelayWorker,
    OverlayCues,
    OverlayBytes,
    EnhancementTrack,
    AudioDecode,
}

impl Resource {
    const COUNT: usize = 22;

    const fn index(self) -> usize {
        self as usize
    }

    const fn from_index(index: usize) -> Self {
        match index {
            0 => Self::WasmBytes,
            1 => Self::HostBytes,
            2 => Self::ControlStore,
            3 => Self::StreamStore,
            4 => Self::Task,
            5 => Self::Handle,
            6 => Self::Http,
            7 => Self::ControlHttp,
            8 => Self::WebSocket,
            9 => Self::Tcp,
            10 => Self::StreamRead,
            11 => Self::FileHash,
            12 => Self::TempBytes,
            13 => Self::Dns,
            14 => Self::Auth,
            15 => Self::PlaybackSession,
            16 => Self::StreamEntry,
            17 => Self::RelayWorker,
            18 => Self::OverlayCues,
            19 => Self::OverlayBytes,
            20 => Self::EnhancementTrack,
            21 => Self::AudioDecode,
            _ => unreachable!(),
        }
    }
    pub(crate) const ALL: &'static [Self] = &[
        Self::WasmBytes,
        Self::HostBytes,
        Self::TempBytes,
        Self::OverlayBytes,
        Self::ControlStore,
        Self::StreamStore,
        Self::Task,
        Self::Handle,
        Self::Http,
        Self::ControlHttp,
        Self::WebSocket,
        Self::Tcp,
        Self::StreamRead,
        Self::FileHash,
        Self::AudioDecode,
        Self::Dns,
        Self::Auth,
        Self::PlaybackSession,
        Self::StreamEntry,
        Self::RelayWorker,
        Self::OverlayCues,
        Self::EnhancementTrack,
    ];

    pub(crate) const fn is_core_quota(self) -> bool {
        matches!(
            self,
            Self::WasmBytes
                | Self::HostBytes
                | Self::TempBytes
                | Self::Task
                | Self::Handle
                | Self::Http
        )
    }

    pub(crate) const fn display_meta(self) -> (&'static str, &'static str, bool) {
        match self {
            Self::WasmBytes => ("Wasm 内存", "Wasm Memory", true),
            Self::HostBytes => ("宿主内存", "Host Memory", true),
            Self::TempBytes => ("临时磁盘", "Temp Disk", true),
            Self::OverlayBytes => ("叠层内存", "Overlay Memory", true),
            Self::ControlStore => ("控制实例", "Control Instances", false),
            Self::StreamStore => ("流实例", "Stream Instances", false),
            Self::Task => ("异步任务", "Async Tasks", false),
            Self::Handle => ("活跃句柄", "Active Handles", false),
            Self::Http => ("HTTP 连接", "HTTP Connections", false),
            Self::ControlHttp => ("控制 HTTP", "Control HTTP", false),
            Self::WebSocket => ("WebSocket", "WebSocket", false),
            Self::Tcp => ("TCP 连接", "TCP Connections", false),
            Self::StreamRead => ("流读取", "Stream Reads", false),
            Self::FileHash => ("文件校验", "File Hashing", false),
            Self::AudioDecode => ("声音解码", "Audio Decoding", false),
            Self::Dns => ("DNS 解析", "DNS Lookups", false),
            Self::Auth => ("认证回调", "Auth Callbacks", false),
            Self::PlaybackSession => ("播放会话", "Playback Sessions", false),
            Self::StreamEntry => ("流清单条目", "Stream Entries", false),
            Self::RelayWorker => ("中继线程", "Relay Workers", false),
            Self::OverlayCues => ("弹幕/叠层条数", "Overlay Cues", false),
            Self::EnhancementTrack => ("外挂轨道", "Enhancement Tracks", false),
        }
    }

    fn limits(self) -> (u64, u64) {
        match self {
            Self::WasmBytes => (512 << 20, 1024 << 20),
            Self::HostBytes => (128 << 20, 512 << 20),
            Self::ControlStore => (
                budget::PLUGIN_CONTROL_STORES_PER_PLUGIN,
                budget::PLUGIN_CONTROL_STORES_GLOBAL,
            ),
            Self::StreamStore => (
                budget::PLUGIN_STREAM_STORES_PER_PLUGIN,
                budget::PLUGIN_STREAM_STORES_GLOBAL,
            ),
            Self::Task => (32, 128),
            Self::Handle => (128, 1024),
            Self::Http => (12, 68),
            Self::ControlHttp => (8, 56),
            Self::WebSocket | Self::Tcp => (
                budget::PLUGIN_SOCKET_PUMPS_PER_KIND_PLUGIN,
                budget::PLUGIN_SOCKET_PUMPS_PER_KIND_GLOBAL,
            ),
            Self::StreamRead => (8, 32),
            Self::FileHash | Self::AudioDecode => (1, 2),
            Self::TempBytes => (1 << 30, 4 << 30),
            Self::Dns => (
                budget::PLUGIN_ORIGIN_DNS_PER_PLUGIN,
                budget::PLUGIN_ORIGIN_DNS_GLOBAL,
            ),
            Self::Auth => (
                budget::PLUGIN_AUTH_CALLBACKS_PER_PLUGIN,
                budget::PLUGIN_AUTH_CALLBACKS_GLOBAL,
            ),
            Self::PlaybackSession => (
                budget::PLUGIN_RELAY_LISTENERS_PER_PLUGIN,
                budget::PLUGIN_RELAY_LISTENERS_GLOBAL,
            ),
            Self::StreamEntry => (45_000, 180_000),
            Self::RelayWorker => (
                budget::PLUGIN_RELAY_WORKERS_PER_RELAY as u64,
                budget::PLUGIN_RELAY_WORKERS_GLOBAL,
            ),
            Self::OverlayCues => (10_000, 40_000),
            Self::OverlayBytes => (4 << 20, 16 << 20),
            Self::EnhancementTrack => (8, 64),
        }
    }
}

type Counts = [u64; Resource::COUNT];

enum ReservationCounts {
    Inline {
        entries: [(Resource, u64); 4],
        len: u8,
    },
    Full(Box<Counts>),
}

impl ReservationCounts {
    const fn empty() -> Self {
        Self::Inline {
            entries: [(Resource::HostBytes, 0); 4],
            len: 0,
        }
    }

    fn from_slice(amounts: &[(Resource, u64)]) -> Result<Self, ErrorCode> {
        let mut counts = Self::empty();
        for &(kind, amount) in amounts {
            if amount == 0 {
                continue;
            }
            counts.add(kind, amount)?;
        }
        Ok(counts)
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Inline { len, .. } => *len == 0,
            Self::Full(arr) => arr.iter().all(|&n| n == 0),
        }
    }

    fn get(&self, kind: Resource) -> u64 {
        match self {
            Self::Inline { entries, len } => {
                for &(k, v) in &entries[..usize::from(*len)] {
                    if k == kind {
                        return v;
                    }
                }
                0
            }
            Self::Full(arr) => arr[kind.index()],
        }
    }

    fn add(&mut self, kind: Resource, amount: u64) -> Result<(), ErrorCode> {
        if amount == 0 {
            return Ok(());
        }
        match self {
            Self::Inline { entries, len } => {
                let n = usize::from(*len);
                for (k, v) in &mut entries[..n] {
                    if *k == kind {
                        *v = v.checked_add(amount).ok_or(ErrorCode::QuotaExceeded)?;
                        return Ok(());
                    }
                }
                if n < 4 {
                    entries[n] = (kind, amount);
                    *len += 1;
                    return Ok(());
                }
                let mut full = Box::new([0u64; Resource::COUNT]);
                for &(k, v) in &entries[..n] {
                    full[k.index()] = v;
                }
                full[kind.index()] = amount;
                *self = Self::Full(full);
                Ok(())
            }
            Self::Full(arr) => {
                let slot = &mut arr[kind.index()];
                *slot = slot.checked_add(amount).ok_or(ErrorCode::QuotaExceeded)?;
                Ok(())
            }
        }
    }

    fn for_each(&self, mut f: impl FnMut(Resource, u64)) {
        match self {
            Self::Inline { entries, len } => {
                for &(k, v) in &entries[..usize::from(*len)] {
                    if v > 0 {
                        f(k, v);
                    }
                }
            }
            Self::Full(arr) => {
                for (idx, &v) in arr.iter().enumerate() {
                    if v > 0 {
                        f(Resource::from_index(idx), v);
                    }
                }
            }
        }
    }
}

/// Tracks workers that can outlive an accepted task (notably system DNS).
#[derive(Clone, Default)]
pub(crate) struct Activity(Arc<AtomicUsize>);
pub(crate) struct ActivityLease(Arc<AtomicUsize>);
impl Activity {
    pub(crate) fn start(&self) -> ActivityLease {
        self.0.fetch_add(1, Ordering::AcqRel);
        ActivityLease(self.0.clone())
    }
    pub(crate) fn is_idle(&self) -> bool {
        self.0.load(Ordering::Acquire) == 0
    }
}
impl Drop for ActivityLease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
struct State {
    global: Counts,
    plugins: BTreeMap<Arc<str>, Counts>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            global: [0; Resource::COUNT],
            plugins: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Ledger(Arc<Mutex<State>>);

/// Non-cloneable ownership token; transfers move the token with the resource.
pub(crate) struct Reservation {
    ledger: Ledger,
    owner: Arc<str>,
    counts: ReservationCounts,
}

impl Reservation {
    /// Allocate a distinct lifetime under exactly the same installation.
    pub(crate) fn sibling(&self) -> Result<Self, ErrorCode> {
        self.ledger.reserve(&self.owner, &[])
    }

    /// Replace one exclusively owned resident snapshot. The caller separately
    /// reserves scratch memory while constructing the replacement. On rejection
    /// neither the old lease nor any counter changes.
    pub(crate) fn replace(&mut self, amounts: &[(Resource, u64)]) -> Result<(), ErrorCode> {
        let counts = ReservationCounts::from_slice(amounts)?;
        if counts.is_empty() && self.counts.is_empty() {
            return Ok(());
        }
        let mut state = self.ledger.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut check_err = None;
        counts.for_each(|kind, amount| {
            if check_err.is_some() {
                return;
            }
            let idx = kind.index();
            let old = self.counts.get(kind);
            let per = state
                .plugins
                .get(self.owner.as_ref())
                .map_or(0, |p| p[idx])
                - old;
            let all = state.global[idx] - old;
            let (max_per, max_all) = kind.limits();
            if amount > max_per.saturating_sub(per) || amount > max_all.saturating_sub(all) {
                log::warn!(
                    "plugin ledger replace quota exceeded: owner={} kind={kind:?} requested={amount} plugin_used={per}/{max_per} global_used={all}/{max_all}",
                    self.owner
                );
                check_err = Some(ErrorCode::QuotaExceeded);
            }
        });
        if let Some(err) = check_err {
            return Err(err);
        }
        let State { global, plugins } = &mut *state;
        if !self.counts.is_empty() {
            if let Some(plugin) = plugins.get_mut(self.owner.as_ref()) {
                self.counts.for_each(|kind, old| {
                    let idx = kind.index();
                    global[idx] -= old;
                    plugin[idx] -= old;
                });
            } else {
                self.counts.for_each(|kind, old| {
                    global[kind.index()] -= old;
                });
            }
        }
        if !counts.is_empty() {
            let plugin = plugins
                .entry(self.owner.clone())
                .or_insert([0; Resource::COUNT]);
            counts.for_each(|kind, amount| {
                let idx = kind.index();
                global[idx] += amount;
                plugin[idx] += amount;
            });
        } else if plugins
            .get(self.owner.as_ref())
            .is_some_and(|p| p.iter().all(|&n| n == 0))
        {
            plugins.remove(self.owner.as_ref());
        }
        self.counts = counts;
        Ok(())
    }
    /// Atomically grow an existing lease before allocating/writing more data.
    pub(crate) fn extend(&mut self, amounts: &[(Resource, u64)]) -> Result<(), ErrorCode> {
        let mut extra = self.ledger.reserve(&self.owner, amounts)?;
        // Validate non-overflowing merge before detaching `extra` so failure never leaks quota.
        let mut overflow = false;
        extra.counts.for_each(|kind, amount| {
            if self.counts.get(kind).checked_add(amount).is_none() {
                overflow = true;
            }
        });
        if overflow {
            return Err(ErrorCode::QuotaExceeded);
        }
        let taken = std::mem::replace(&mut extra.counts, ReservationCounts::empty());
        taken.for_each(|kind, amount| {
            let _ = self.counts.add(kind, amount);
        });
        Ok(())
    }
}

impl Ledger {
    pub(crate) fn reserve(
        &self,
        owner: &str,
        amounts: &[(Resource, u64)],
    ) -> Result<Reservation, ErrorCode> {
        let counts = ReservationCounts::from_slice(amounts)?;
        if counts.is_empty() {
            return Ok(Reservation {
                ledger: self.clone(),
                owner: Arc::from(owner),
                counts,
            });
        }
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let existing_counts = state.plugins.get(owner);
        let mut check_err = None;
        counts.for_each(|kind, amount| {
            if check_err.is_some() {
                return;
            }
            let idx = kind.index();
            let (per_plugin, global) = kind.limits();
            let plugin_used = existing_counts.map_or(0, |p| p[idx]);
            let global_used = state.global[idx];
            if amount > per_plugin.saturating_sub(plugin_used)
                || amount > global.saturating_sub(global_used)
            {
                log::warn!(
                    "plugin ledger reserve quota exceeded: owner={owner} kind={kind:?} requested={amount} plugin_used={plugin_used}/{per_plugin} global_used={global_used}/{global}"
                );
                check_err = Some(ErrorCode::QuotaExceeded);
            }
        });
        if let Some(err) = check_err {
            return Err(err);
        }
        let State { global, plugins } = &mut *state;
        let owner_key = if let Some((existing_key, _)) = plugins.get_key_value(owner) {
            let key = existing_key.clone();
            if let Some(plugin) = plugins.get_mut(owner) {
                counts.for_each(|kind, amount| {
                    let idx = kind.index();
                    global[idx] += amount;
                    plugin[idx] += amount;
                });
            }
            key
        } else {
            let key: Arc<str> = Arc::from(owner);
            let mut plugin = [0u64; Resource::COUNT];
            counts.for_each(|kind, amount| {
                let idx = kind.index();
                global[idx] += amount;
                plugin[idx] += amount;
            });
            plugins.insert(key.clone(), plugin);
            key
        };
        Ok(Reservation {
            ledger: self.clone(),
            owner: owner_key,
            counts,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.global.iter().all(|&value| value == 0)
    }

    pub(crate) fn used(&self, owner: Option<&str>, kind: Resource) -> u64 {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let idx = kind.index();
        match owner {
            Some(owner) => state.plugins.get(owner).map_or(0, |p| p[idx]),
            None => state.global[idx],
        }
    }

    /// Snapshots live per-plugin resource reservations alongside per-plugin limits
    /// for all core quotas plus any currently non-zero specialized resource.
    pub(crate) fn owner_quotas(&self, owner: &str) -> Vec<(Resource, u64, u64)> {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let counts = state.plugins.get(owner);
        Resource::ALL
            .iter()
            .copied()
            .filter_map(|kind| {
                let used = counts.map_or(0, |p| p[kind.index()]);
                if kind.is_core_quota() || used > 0 {
                    let (per_plugin, _) = kind.limits();
                    Some((kind, used, per_plugin))
                } else {
                    None
                }
            })
            .collect()
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.counts.is_empty() {
            return;
        }
        let mut state = self.ledger.0.lock().unwrap_or_else(PoisonError::into_inner);
        let State { global, plugins } = &mut *state;
        let mut empty_plugin = false;
        if let Some(plugin) = plugins.get_mut(self.owner.as_ref()) {
            self.counts.for_each(|kind, amount| {
                let idx = kind.index();
                global[idx] -= amount;
                plugin[idx] -= amount;
            });
            empty_plugin = plugin.iter().all(|&n| n == 0);
        } else {
            self.counts.for_each(|kind, amount| {
                global[kind.index()] -= amount;
            });
        }
        if empty_plugin {
            plugins.remove(self.owner.as_ref());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reservations_are_atomic_across_instances_and_return_on_drop() {
        let ledger = Ledger::default();
        let hold = ledger.reserve("p", &[(Resource::Handle, 128)]).unwrap();
        assert!(
            ledger
                .reserve("p", &[(Resource::Task, 1), (Resource::Handle, 1)])
                .is_err()
        );
        assert_eq!(ledger.used(None, Resource::Task), 0);
        assert!(ledger.reserve("other", &[(Resource::Handle, 1)]).is_ok());
        drop(hold);
        assert_eq!(ledger.used(None, Resource::Handle), 0);
    }
    #[test]
    fn control_http_cannot_consume_reserved_stream_capacity() {
        let ledger = Ledger::default();
        let holds: Vec<_> = (0..7)
            .map(|n| {
                ledger
                    .reserve(
                        &n.to_string(),
                        &[(Resource::Http, 8), (Resource::ControlHttp, 8)],
                    )
                    .unwrap()
            })
            .collect();
        assert!(
            ledger
                .reserve("next", &[(Resource::Http, 1), (Resource::ControlHttp, 1)])
                .is_err()
        );
        assert!(ledger.reserve("stream", &[(Resource::Http, 8)]).is_ok());
        drop(holds);
        assert_eq!(ledger.used(None, Resource::Http), 0);
    }

    #[test]
    fn owner_quotas_reports_core_and_active_resources_and_drops_on_release() {
        let ledger = Ledger::default();
        let initial = ledger.owner_quotas("inst-a");
        assert_eq!(initial.len(), 6);
        assert!(
            initial
                .iter()
                .all(|(k, used, limit)| { k.is_core_quota() && *used == 0 && *limit > 0 })
        );

        let hold = ledger
            .reserve(
                "inst-a",
                &[
                    (Resource::HostBytes, 4 << 20),
                    (Resource::Task, 2),
                    (Resource::OverlayCues, 150),
                ],
            )
            .unwrap();
        let active = ledger.owner_quotas("inst-a");
        assert_eq!(active.len(), 7);
        assert!(
            active
                .iter()
                .any(|&(k, used, _)| k == Resource::HostBytes && used == 4 << 20)
        );
        assert!(
            active
                .iter()
                .any(|&(k, used, _)| k == Resource::Task && used == 2)
        );
        assert!(
            active
                .iter()
                .any(|&(k, used, limit)| k == Resource::OverlayCues
                    && used == 150
                    && limit == 10_000)
        );
        // Other owners remain isolated.
        assert!(
            ledger
                .owner_quotas("inst-b")
                .iter()
                .all(|(_, used, _)| *used == 0)
        );

        drop(hold);
        let after = ledger.owner_quotas("inst-a");
        assert_eq!(after.len(), 6);
        assert!(after.iter().all(|(_, used, _)| *used == 0));
    }
}
