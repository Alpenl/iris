//! One bounded range per exact selected HTTP representation. No URL key,
//! persistent data, speculative read or transfer from a preview into a save.
use super::ReadHandle;
use crate::resources::ReadPurpose;
use iris_base::rt::{CancelCallbackRegistration, CancelToken};
use std::{
    ops::Range,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

struct Block {
    owner: CancelToken,
    approved: Range<u64>,
    purpose: ReadPurpose,
    fresh_until: Instant,
    start: u64,
    bytes: Vec<u8>,
    _cleanup: CancelCallbackRegistration,
}

#[derive(Default)]
struct State {
    epoch: Arc<()>,
    block: Option<Block>,
}

#[derive(Default)]
pub(super) struct Cache(Arc<Mutex<State>>);

impl Cache {
    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = State::default();
    }

    /// A miss returns a publication ticket. Clearing while a read is in
    /// progress prevents that result from refilling the reclaimed slot.
    pub fn lookup(&self, reader: &ReadHandle, request: &Range<u64>) -> (Arc<()>, Option<Vec<u8>>) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(block) = &state.block {
            if block.owner.is_cancelled()
                || Instant::now() >= block.fresh_until
                || !reader.cacheable()
            {
                state.block = None;
            } else if !request.is_empty()
                && reader.check().is_ok()
                && block.approved == reader.range()
                && block.purpose == reader.purpose()
                // A resumed save always obtains a new grant. Its first new
                // range must revalidate at the origin even if another active
                // save has just read those bytes.
                && (block.purpose != ReadPurpose::Download || block.owner.same_token(&reader.cancel))
                && request.start >= block.start
                && request.end - block.start <= block.bytes.len() as u64
            {
                let start = (request.start - block.start) as usize;
                let end = (request.end - block.start) as usize;
                return (state.epoch.clone(), Some(block.bytes[start..end].to_vec()));
            }
        }
        (state.epoch.clone(), None)
    }

    pub fn remember(
        &self,
        reader: &ReadHandle,
        ticket: &Arc<()>,
        start: u64,
        bytes: &[u8],
        until: Instant,
    ) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !Arc::ptr_eq(&state.epoch, ticket)
            || Instant::now() >= until
            || reader.check().is_err()
            || reader.scope.select(start, bytes.len()).is_err()
            || !reader.cacheable()
        {
            return;
        }
        let owner = reader.cancellation();
        let weak = Arc::downgrade(&self.0);
        let Ok(cleanup) = owner.register_callback(Arc::new(move || {
            if let Some(shared) = weak.upgrade() {
                let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
                if state
                    .block
                    .as_ref()
                    .is_some_and(|block| block.owner.is_cancelled())
                {
                    state.block = None;
                }
            }
        })) else {
            return;
        };
        state.block = Some(Block {
            owner,
            approved: reader.range(),
            purpose: reader.purpose(),
            fresh_until: until.min(reader.scope.expires()),
            start,
            bytes: bytes.to_vec(),
            _cleanup: cleanup,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::{ReadSource, ResourceId};
    use std::time::Duration;

    fn source() -> ReadSource {
        ReadSource::from_bytes(
            ResourceId {
                profile: 1,
                account: 1,
                source: 1,
                object: 1,
                revision: 1,
                representation: 1,
            },
            Arc::from(&b"abcdefgh"[..]),
        )
    }

    #[test]
    fn a_hit_is_a_subrange_only_and_cannot_become_a_download() {
        let source = source();
        let expires = Instant::now() + Duration::from_secs(60);
        let create = |purpose, bytes| source.grant(purpose, bytes, expires).unwrap();
        let a = create(ReadPurpose::Preview, 0..8);
        let b = create(ReadPurpose::Preview, 0..8);
        let save = create(ReadPurpose::Download, 0..8);
        let short = create(ReadPurpose::Preview, 2..5);
        let cache = Cache::default();
        let (ticket, hit) = cache.lookup(&a, &(2..5));
        assert!(hit.is_none());
        cache.remember(&a, &ticket, 2, b"cde", expires);
        assert_eq!(cache.lookup(&b, &(3..5)).1.unwrap(), b"de");
        assert!(cache.lookup(&save, &(2..5)).1.is_none());
        assert!(cache.lookup(&short, &(2..5)).1.is_none());
        assert!(cache.lookup(&a, &(1..5)).1.is_none());
        assert!(cache.lookup(&a, &(3..6)).1.is_none());
        a.revoke();
        assert!(cache.0.lock().unwrap().block.is_none());
        assert!(b.check().is_ok());
        cache.remember(&save, &ticket, 2, b"cde", expires);
        assert!(cache.lookup(&save, &(2..5)).1.is_some());
        let fresh = create(ReadPurpose::Download, 0..8);
        assert!(cache.lookup(&fresh, &(2..5)).1.is_none());
    }

    #[test]
    fn clearing_in_flight_cannot_refill_or_reenable_the_slot() {
        let source = source();
        let expires = Instant::now() + Duration::from_secs(60);
        let reader = source.grant(ReadPurpose::Open, 0..8, expires).unwrap();
        let cache = Cache::default();
        let (ticket, _) = cache.lookup(&reader, &(0..8));
        cache.clear();
        cache.remember(&reader, &ticket, 0, b"abcdefgh", expires);
        let (next, hit) = cache.lookup(&reader, &(0..8));
        assert!(hit.is_none());
        cache.remember(&reader, &next, 0, b"abcdefgh", Instant::now());
        assert!(cache.lookup(&reader, &(0..8)).1.is_none());
        cache.remember(&reader, &next, 0, b"abcdefgh", expires);
        assert!(cache.lookup(&reader, &(0..8)).1.is_some());
        let _source = source.no_store();
        assert!(cache.lookup(&reader, &(0..8)).1.is_none());
        cache.remember(&reader, &next, 0, b"abcdefgh", expires);
        assert!(cache.0.lock().unwrap().block.is_none());
    }
}
