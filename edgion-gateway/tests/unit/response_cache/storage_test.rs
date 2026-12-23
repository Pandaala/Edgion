use super::policy::MAX_FIELDS;
use super::*;
use crate::response_cache::tests::{fixture, response};

// Observe real LRU lookups in gateway callback tests without a production counter.
#[derive(Default)]
pub(super) struct EntryIndex {
    inner: DemandLru<Key, Arc<Entry>>,
    lookups: u64,
}

impl std::ops::Deref for EntryIndex {
    type Target = DemandLru<Key, Arc<Entry>>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl std::ops::DerefMut for EntryIndex {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl EntryIndex {
    pub(super) fn get(&mut self, key: &Key) -> Option<&Arc<Entry>> {
        self.lookups += 1;
        self.inner.get(key)
    }
}

#[test]
fn capture_and_reader_slices_allocate_nothing_and_charge_unused_capacity() {
    let (store, epoch, mut state) = fixture(1024);
    let header = response();
    state.capture(&header, Instant::now());
    let backing = Bytes::from(vec![b'x'; 1024 * 1024]);
    let tiny = backing.slice(300..303);
    let pointer = state.pending.as_ref().unwrap().entry.arena.as_ptr();
    let (_, stats) = crate::test_allocation_counter::count_allocation_stats(|| {
        state.push(Some(&tiny), false);
        state.push(Some(&tiny), true);
    });
    assert_eq!(stats.calls, 0);
    let pending = state.pending.as_ref().unwrap();
    assert_eq!(pending.entry.arena.as_ptr(), pointer);
    assert_eq!(pending.entry.arena.capacity(), 1024);
    assert_eq!(pending.entry.arena.len(), 6);
    assert_eq!(store.stats().1, 1024 + pending.entry.metadata.len() + ENTRY_CONTROL);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    assert_eq!(store.stats().1, 0);
    let hit = state.lookup().unwrap();
    let (_, allocations) = crate::test_allocation_counter::count_allocations(|| {
        for _ in 0..500 {
            assert_eq!(&hit.body.slice(0..3)[..], b"xxx");
        }
    });
    assert_eq!(allocations, 0);
    store.retire(&epoch);
    assert_eq!(store.stats().3, 0);
    assert_eq!(store.stats().2, 1);
    let pinned = hit.body.slice(0..1);
    drop(hit);
    drop(state);
    drop(epoch);
    assert!(
        store.stats().0 > store.stats().4,
        "reader slice retains the full arena charge"
    );
    drop(pinned);
    let (total, pending, readers, entries, baseline) = store.stats();
    assert_eq!((total, pending, readers, entries), (baseline, 0, 0, 0));
}

/// Body chunks and the expected published body; `None` means the fill is rejected.
type BodyCase<'a> = (&'a [&'a [u8]], Option<&'a [u8]>);

#[test]
fn arena_starts_empty_and_body_bounds_hold_without_reallocation() {
    let cases: [BodyCase; 4] = [
        (&[], Some(b"")),
        (&[b"abc", b"defgh"], Some(b"abcdefgh")),
        (&[b"abcdefgh", b"i"], None),
        (&[b"abcdefghi"], None),
    ];
    for (chunks, expected) in cases {
        let (store, _epoch, mut state) = fixture(8);
        let header = response();
        state.capture(&header, Instant::now());
        let pending = state.pending.as_ref().unwrap();
        let (pointer, capacity) = (pending.entry.arena.as_ptr(), pending.entry.arena.capacity());
        assert_eq!(pending.entry.arena.len(), 0, "the arena is reserved, not zero-filled");
        assert_eq!(capacity, 8);
        for chunk in chunks {
            state.push(Some(&Bytes::copy_from_slice(chunk)), false);
            if let Some(pending) = state.pending.as_ref() {
                assert_eq!(pending.entry.arena.as_ptr(), pointer);
                assert_eq!(pending.entry.arena.capacity(), capacity);
            }
        }
        state.push(None, true);
        let Some(expected) = expected else {
            assert!(state.pending.is_none(), "overflow past the cap discards the fill");
            assert_eq!(store.stats().1, 0, "the discarded fill releases its lease");
            continue;
        };
        state.push(Some(&Bytes::from_static(b"x")), false);
        assert!(state.pending.is_none(), "push after EOS discards the fill");
        state.capture(&header, Instant::now());
        for chunk in chunks {
            state.push(Some(&Bytes::copy_from_slice(chunk)), false);
        }
        state.push(None, true);
        assert!(state.seal_pending_headers(&header));
        assert!(state.prepare_publication(Some(&header)));
        state.publish();
        let hit = state.lookup().unwrap();
        assert_eq!(&hit.body[..], expected);
        assert_eq!(
            hit.header.headers.get("content-length").unwrap().as_bytes(),
            expected.len().to_string().as_bytes()
        );
        drop(hit);
        drop(state);
        assert_eq!(store.stats().1, 0);
    }
}

#[test]
fn private_eos_overflow_cancellation_and_retirement_never_publish() {
    for mode in 0..4 {
        let (store, epoch, mut state) = fixture(8);
        let header = response();
        state.capture(&header, Instant::now());
        state.push(Some(&Bytes::from_static(b"hello")), false);
        assert_eq!(store.stats().3, 0, "partial writer stays private");
        match mode {
            0 => state.abandon(),
            1 => state.push(Some(&Bytes::from_static(b"overflow")), true),
            2 => {
                state.push(None, true);
                store.retire(&epoch);
                state.publish();
            }
            _ => {
                state.push(None, true);
                let mut denied = header.clone();
                denied.insert_header("set-cookie", "test=1").unwrap();
                assert!(state.seal_pending_headers(&header));
                assert!(!state.prepare_publication(Some(&denied)));
            }
        }
        drop(state);
        drop(epoch);
        let (total, pending, readers, entries, baseline) = store.stats();
        assert_eq!((total, pending, readers, entries), (baseline, 0, 0, 0));
    }
}

/// A sealed fill whose body never saw EOS (for example an upstream stream
/// reset mid-body) is refused by the `complete` guard alone.
#[test]
fn sealed_fill_without_eos_is_refused_at_publication() {
    let (store, epoch, mut state) = fixture(1024);
    let header = response();
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"hello")), false);
    assert!(state.seal_pending_headers(&header));
    assert!(!state.prepare_publication(Some(&header)));
    assert_eq!(store.stats().3, 0);
    drop(state);
    drop(epoch);
    let (total, pending, readers, entries, baseline) = store.stats();
    assert_eq!((total, pending, readers, entries), (baseline, 0, 0, 0));
}

#[test]
fn pending_or_control_refusal_allocates_no_unadmitted_owner() {
    let store = Store::new(1024, 128 * 1024, 0);
    let epoch = store.epoch();
    let mut state = RequestState::arm(Arc::clone(&store), Arc::clone(&epoch), [1; 32]).unwrap();
    let before = store.stats().0;
    let header = response();
    let (_, allocations) = crate::test_allocation_counter::count_allocations(|| state.capture(&header, Instant::now()));
    assert_eq!(allocations, 0);
    assert!(state.pending.is_none());
    assert_eq!(store.stats().0, before);
    let tight = Store::new(8, STORE_CONTROL + epoch_control_bytes(), 16 * 1024);
    let epoch = tight.epoch();
    let (refused, allocations) = crate::test_allocation_counter::count_allocations(|| {
        RequestState::arm(Arc::clone(&tight), Arc::clone(&epoch), [2; 32])
    });
    assert!(refused.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn header_decode_and_owner_wrapper_requested_capacity_fit_precharged_work() {
    let (store, _epoch, mut state) = fixture(1024);
    let mut header = response();
    for number in 0..61 {
        header
            .append_header(
                http::HeaderName::from_bytes(format!("x-{number}").as_bytes()).unwrap(),
                "a",
            )
            .unwrap();
    }
    assert_eq!(header.headers.len(), MAX_FIELDS);
    state.capture(&header, Instant::now());
    state.push(None, true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    let (_, stats) = crate::test_allocation_counter::count_allocation_stats(|| state.publish());
    assert!(stats.requested_bytes <= INDEX_NODE + ENTRY_CONTROL);
    let (hit, stats) = crate::test_allocation_counter::count_allocation_stats(|| state.lookup().unwrap());
    assert!(stats.requested_bytes <= HEADER_WORK + READER_CONTROL);
    assert!(hit.header.headers.capacity() >= MAX_FIELDS);
    assert!(std::mem::size_of::<Entry>() + 16 <= ENTRY_CONTROL - INDEX_ENTRY);
    assert!(std::mem::size_of::<Reader>() + 128 <= READER_CONTROL);
    assert_eq!(
        hit.entry.arena.capacity(),
        0,
        "empty responses release the capture arena"
    );
    assert_eq!(store.stats().2, 1);
}

#[test]
fn suspended_intents_and_hit_header_refusal_preserve_exact_capacity_ledger() {
    let control = std::mem::size_of::<RequestState>() + 16;
    let store = Store::new(8, STORE_CONTROL + epoch_control_bytes() + control * 3, 32768);
    let epoch = store.epoch();
    let intents: Vec<_> = (0..3)
        .map(|_| RequestState::arm(store.clone(), epoch.clone(), [1; 32]).unwrap())
        .collect();
    let (refused, calls) =
        crate::test_allocation_counter::count_allocations(|| RequestState::arm(store.clone(), epoch.clone(), [2; 32]));
    assert!(refused.is_none());
    assert_eq!(calls, 0);
    drop(intents);
    assert!(RequestState::arm(store, epoch, [2; 32]).is_some());

    let store = Store::new(
        8,
        STORE_CONTROL + epoch_control_bytes() + INDEX_DRAIN_CONTROL + 12 * 1024,
        32768,
    );
    let epoch = store.epoch();
    let mut state = RequestState::arm(store.clone(), epoch, [1; 32]).unwrap();
    let header = response();
    state.capture(&header, Instant::now());
    state.push(None, true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    let before = store.stats();
    assert_eq!(before.3, 1, "the header decode is refused on a resident entry");
    let (hit, calls) = crate::test_allocation_counter::count_allocations(|| state.lookup());
    assert!(
        hit.is_none(),
        "header-work refusal is an optional miss before downstream commit"
    );
    assert_eq!(calls, 0);
    assert_eq!(store.stats(), before);
}

#[test]
fn default_pending_budget_bounds_full_arenas_before_allocation() {
    let store = Store::from_limits(&Default::default()).unwrap();
    let epoch = store.epoch();
    let header = response();
    let mut writers = Vec::new();
    for number in 0..32 {
        let mut state = RequestState::arm(store.clone(), epoch.clone(), [number; 32]).unwrap();
        let (_, allocations) =
            crate::test_allocation_counter::count_allocations(|| state.capture(&header, Instant::now()));
        if number == 31 {
            assert!(state.pending.is_none());
            assert_eq!(allocations, 0);
        } else {
            assert_eq!(state.pending.as_ref().unwrap().entry.arena.capacity(), MAX_BODY);
        }
        writers.push(state);
    }
    let metadata = writers[0].pending.as_ref().unwrap().entry.metadata.len();
    assert_eq!(store.stats().1, 31 * (MAX_BODY + metadata + ENTRY_CONTROL));
    drop(writers);
    assert_eq!(store.stats().1, 0);
}

#[test]
fn replacement_and_expiration_remove_visibility_but_retained_slice_pins_old_arena() {
    let (store, epoch, mut state) = fixture(1024);
    let mut header = response();
    header
        .insert_header(
            "date",
            httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(1)),
        )
        .unwrap();
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"old")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    let hit = state.lookup().unwrap();
    let retained = hit.body.slice(0..3);
    let before = store.stats().0;
    state.max_ttl = Duration::from_millis(5);
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"new")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    assert_eq!(store.stats().3, 1);
    assert!(
        store.stats().0 > before,
        "replacement keeps the evicted reader arena fully charged"
    );
    assert_eq!(&retained[..], b"old");
    std::thread::sleep(Duration::from_millis(10));
    assert!(state.lookup().is_none());
    assert_eq!(store.stats().3, 0);
    drop(hit);
    drop(state);
    drop(epoch);
    assert_eq!(store.stats().2, 1);
    assert!(store.stats().0 > store.stats().4);
    drop(retained);
    let (total, pending, readers, entries, infrastructure) = store.stats();
    assert_eq!((total, pending, readers, entries), (infrastructure, 0, 0, 0));
}

#[test]
fn metadata_and_reader_control_refusals_allocate_nothing_and_release_work_reservation() {
    let (_, _, mut state) = fixture(1024);
    let mut header = response();
    header
        .insert_header("x-too-large", "x".repeat(MAX_METADATA + 1))
        .unwrap();
    let (_, allocations) = crate::test_allocation_counter::count_allocations(|| state.capture(&header, Instant::now()));
    assert_eq!(allocations, 0);
    assert!(state.pending.is_none());

    let header = response();
    let metadata: usize = header
        .headers
        .iter()
        .map(|(name, value)| 6 + name.as_str().len() + value.len())
        .sum();
    let base = STORE_CONTROL
        + epoch_control_bytes()
        + INDEX_DRAIN_CONTROL
        + std::mem::size_of::<RequestState>()
        + 16
        + metadata
        + ENTRY_CONTROL;
    let store = Store::new(8, base + HEADER_WORK + READER_CONTROL - 1, 32768);
    let epoch = store.epoch();
    let mut state = RequestState::arm(store.clone(), epoch, [3; 32]).unwrap();
    let header = response();
    state.capture(&header, Instant::now());
    state.push(None, true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    assert_eq!(store.stats().0, base);
    let (hit, allocations) = crate::test_allocation_counter::count_allocations(|| state.lookup());
    assert!(hit.is_none());
    assert_eq!(allocations, 0);
    assert_eq!(
        store.stats().0,
        base,
        "header work lease rolls back when reader-control admission refuses"
    );
}

#[test]
fn corrupt_metadata_never_decodes_a_valid_prefix_and_rolls_back_all_temporary_leases() {
    let valid_tail = [0, 3, 0, 0, 0, 2, b'x', b'-', b'a', b'o', b'k'];
    let mut tails = (1..valid_tail.len())
        .map(|length| valid_tail[..length].to_vec())
        .collect::<Vec<_>>();
    tails.extend([
        vec![0, 1, 0, 0, 0, 1, b' ', b'x'],
        vec![0, 1, 0, 0, 0, 1, b'x', b'\n'],
        vec![0, 0, 0, 0, 0, 1, b'x'],
    ]);
    for tail in tails {
        let (store, _epoch, mut state) = fixture(1024);
        let baseline = store.stats().0;
        let header = response();
        state.capture(&header, Instant::now());
        state.push(Some(&Bytes::from_static(b"private")), true);
        assert!(state.seal_pending_headers(&header));
        assert!(state.prepare_publication(Some(&header)));
        state.publish();
        store.corrupt_tail(&tail);
        assert!(
            state.lookup().is_none(),
            "malformed suffix cannot be treated as clean metadata EOF: {tail:?}"
        );
        let (total, pending, readers, entries, _) = store.stats();
        assert_eq!((total, pending, readers, entries), (baseline, 0, 0, 0));
    }
}

#[test]
fn corrupt_body_bound_and_excess_metadata_fields_are_rejected_before_replay() {
    for corrupt_body in [false, true] {
        let (store, _epoch, mut state) = fixture(1024);
        let baseline = store.stats().0;
        let header = response();
        state.capture(&header, Instant::now());
        state.push(None, true);
        assert!(state.seal_pending_headers(&header));
        assert!(state.prepare_publication(Some(&header)));
        state.publish();
        let mut entry = store.index.lock().entries.remove(&[7; 32]).unwrap();
        let corrupt = Arc::get_mut(&mut entry).unwrap();
        if corrupt_body {
            corrupt.arena.reserve_exact(MAX_BODY + 1);
        } else {
            for _ in 0..MAX_FIELDS {
                corrupt.metadata.extend_from_slice(&[0, 1, 0, 0, 0, 1, b'x', b'a']);
            }
        }
        store.index.lock().entries.insert([7; 32], entry);
        assert!(state.lookup().is_none());
        assert_eq!(store.stats().0, baseline);
        assert_eq!(store.stats().3, 0);
    }
}

#[test]
fn stale_reader_corruption_veto_cannot_remove_a_newer_replacement() {
    let (store, _epoch, mut state) = fixture(1024);
    let header = response();
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"old")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    let old = Arc::clone(store.index.lock().entries.get(&[7; 32]).unwrap());
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"new")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    store.remove_if_current(&[7; 32], &old);
    assert_eq!(store.stats().3, 1);
    assert_eq!(&state.lookup().unwrap().body[..], b"new");
}

impl Store {
    pub(in crate::response_cache) fn publication_epoch(&self) -> PublicationEpoch {
        self.advance_epoch().0
    }

    pub(in crate::response_cache) fn lookup_count(&self) -> u64 {
        self.index.lock().entries.lookups
    }

    pub(in crate::response_cache) fn corrupt_tail(&self, tail: &[u8]) {
        let mut index = self.index.lock();
        let mut entry = index.entries.remove(&[7; 32]).unwrap();
        Arc::get_mut(&mut entry).unwrap().metadata.extend_from_slice(tail);
        index.entries.insert([7; 32], entry);
    }

    pub(in crate::response_cache) fn new(body_cap: usize, limit: usize, pending_limit: usize) -> Arc<Self> {
        Self::with_limits(limit, pending_limit, body_cap).unwrap()
    }

    pub(in crate::response_cache) fn epoch(&self) -> Arc<Epoch> {
        let index = self.index.lock();
        assert!(index.entries.is_empty());
        index.epoch.active.store(true, Ordering::Release);
        Arc::clone(&index.epoch)
    }
    pub(in crate::response_cache) fn retire(&self, epoch: &Epoch) {
        let mut index = self.index.lock();
        epoch.active.store(false, Ordering::Release);
        drop(index.detach());
    }
    pub(in crate::response_cache) fn stats(&self) -> (usize, usize, usize, usize, usize) {
        (
            self.ledger.total.load(Ordering::Acquire),
            self.ledger.pending.load(Ordering::Acquire),
            self.ledger.readers.load(Ordering::Acquire),
            self.index.lock().entries.len(),
            self.infrastructure,
        )
    }
}

impl RequestState {
    pub(in crate::response_cache) fn arm(store: Arc<Store>, epoch: Arc<Epoch>, key: Key) -> Option<Box<Self>> {
        let lease = Lease::acquire(&store.ledger, std::mem::size_of::<Self>() + 16, false)?;
        Some(Box::new(Self {
            store,
            epoch,
            key,
            max_ttl: Duration::from_secs(60),
            intent: None,
            key_ready: true,
            public_get: false,
            header_certificate: None,
            expected_origin: None,
            expected_authority: None,
            actual_authority: None,
            actual_discovery: None,
            actual_traffic: None,
            actual_tls: None,
            origin_invalid: false,
            leader: None,
            pending: None,
            delivered_header_lease: None,
            _lease: lease,
        }))
    }
    pub(in crate::response_cache) fn publish(&mut self) {
        let Some(pending) = self.take_pending() else {
            return;
        };
        self.publish_pending(pending);
    }
}

#[tokio::test]
async fn fill_admission_bounds_waiters_and_keeps_keys_independent() {
    let (store, epoch, mut first) = fixture(128);
    let mut peer = RequestState::arm(store.clone(), epoch.clone(), first.key).unwrap();
    let mut other = RequestState::arm(store.clone(), epoch.clone(), [8; 32]).unwrap();
    let baseline = store.stats();
    assert!(matches!(first.lookup_or_register(), CacheLookup::Origin));
    let after_leader = store.stats().1;
    let mut waiters = Vec::new();
    for _ in 0..MAX_FILL_WAITERS {
        let CacheLookup::Wait(waiter) = peer.lookup_or_register() else {
            panic!("same-key waiter should be admitted");
        };
        waiters.push(waiter);
    }
    assert!(matches!(peer.lookup_or_register(), CacheLookup::Origin));
    assert_eq!(store.stats().1, after_leader + MAX_FILL_WAITERS * WAITER_CONTROL);
    drop(waiters.pop());
    assert!(matches!(peer.lookup_or_register(), CacheLookup::Wait(_)));
    assert!(matches!(other.lookup_or_register(), CacheLookup::Origin));
    assert!(other.leader.is_some());
    // A failed capture must release waiters before the noncacheable body ends.
    let mut rejected = response();
    rejected.insert_header("cache-control", "no-store").unwrap();
    first.capture(&rejected, Instant::now());
    for waiter in waiters {
        tokio::time::timeout(Duration::from_secs(1), waiter.wait())
            .await
            .unwrap();
    }
    assert_eq!(store.index.lock().fills.by_key.len(), 1);
    assert!(peer.lookup().is_none());
    other.abandon();
    assert_eq!(store.stats(), baseline);
}

#[tokio::test]
async fn expired_entry_admits_one_replacement_and_followers_read_the_new_body() {
    let (store, epoch, mut leader) = fixture(128);
    let mut follower = RequestState::arm(store.clone(), epoch, leader.key).unwrap();
    let header = response();
    let publish = |state: &mut RequestState, body| {
        state.capture(&header, Instant::now());
        state.push(Some(&Bytes::from_static(body)), true);
        assert!(state.seal_pending_headers(&header));
        assert!(state.prepare_publication(Some(&header)));
        state.publish();
    };
    publish(&mut leader, b"old");
    {
        let mut index = store.index.lock();
        let mut old = index.entries.remove(&leader.key).unwrap();
        Arc::get_mut(&mut old).unwrap().freshness.lifetime = Duration::ZERO;
        index.entries.insert(leader.key, old);
    }
    assert!(matches!(leader.lookup_or_register(), CacheLookup::Origin));
    let CacheLookup::Wait(waiter) = follower.lookup_or_register() else {
        panic!("expired keys must have a single replacement fill");
    };
    publish(&mut leader, b"new");
    tokio::time::timeout(Duration::from_secs(1), waiter.wait())
        .await
        .unwrap();
    assert_eq!(follower.lookup().unwrap().body.as_ref(), b"new");
    assert_eq!(store.stats().1, 0);
}

#[tokio::test]
async fn retirement_wakes_waiters_and_old_guard_cannot_remove_new_fill() {
    let (store, epoch, mut first) = fixture(128);
    let mut peer = RequestState::arm(store.clone(), epoch.clone(), first.key).unwrap();
    assert!(matches!(first.lookup_or_register(), CacheLookup::Origin));
    let CacheLookup::Wait(waiter) = peer.lookup_or_register() else {
        panic!("waiter should be admitted");
    };
    let (new_epoch, retired) = store.advance_epoch();
    drop(retired);
    tokio::time::timeout(Duration::from_secs(1), waiter.wait())
        .await
        .unwrap();
    assert!(matches!(peer.lookup_or_register(), CacheLookup::Origin));
    let mut new_leader = RequestState::arm(store.clone(), new_epoch.guard.unwrap(), first.key).unwrap();
    assert!(matches!(new_leader.lookup_or_register(), CacheLookup::Origin));
    drop(first);
    assert_eq!(store.index.lock().fills.by_key.len(), 1);
    drop(new_leader);
    drop(peer);
    drop(epoch);
    assert_eq!(store.stats().0, store.infrastructure);
}

#[test]
fn full_pending_budget_skips_coordination_without_allocating_or_evicting() {
    let (store, _epoch, mut first) = fixture(128);
    let budget = Lease::acquire(&store.ledger, store.ledger.pending_limit, true).unwrap();
    let (result, allocations) = crate::test_allocation_counter::count_allocations(|| first.lookup_or_register());
    assert!(matches!(result, CacheLookup::Origin));
    assert_eq!(allocations, 0);
    assert!(first.leader.is_none());
    assert!(store.index.lock().fills.tree_control.is_none());
    drop(budget);
    assert_eq!(store.stats().1, 0);
}

#[test]
fn standing_epoch_refusal_aliases_then_replacement_charges_distinct_retired_guard() {
    let store = Store::new(8, 128 * 1024, 32768);
    let baseline = store.infrastructure;
    let old = store.publication_epoch();
    assert_ne!(old.id, 0);
    assert!(old.guard.as_ref().unwrap().active.load(Ordering::Acquire));
    assert_eq!(store.stats().0, baseline);
    let pressure = Lease::acquire(&store.ledger, store.ledger.limit - baseline, false).unwrap();
    let (refused, calls) = crate::test_allocation_counter::count_allocations(|| store.publication_epoch());
    assert_eq!(calls, 0, "refusal allocates no epoch owner");
    assert_ne!(refused.id, old.id);
    assert!(Arc::ptr_eq(
        old.guard.as_ref().unwrap(),
        refused.guard.as_ref().unwrap()
    ));
    assert!(!old.guard.as_ref().unwrap().active.load(Ordering::Acquire));
    drop(pressure);
    assert_eq!(store.stats().0, baseline, "aliases are not distinct allocations");
    let replacement = store.publication_epoch();
    assert_ne!(replacement.id, refused.id);
    assert!(!Arc::ptr_eq(
        old.guard.as_ref().unwrap(),
        replacement.guard.as_ref().unwrap()
    ));
    assert_eq!(store.stats().0, baseline + epoch_control_bytes());
    drop(refused);
    assert_eq!(store.stats().0, baseline + epoch_control_bytes());
    drop(old);
    assert_eq!(store.stats().0, baseline);
    let first_clone = replacement.clone();
    let second_clone = replacement.clone();
    assert_eq!(store.stats().0, baseline);
    let later = store.publication_epoch();
    assert_eq!(store.stats().0, baseline + epoch_control_bytes());
    drop(replacement);
    drop(first_clone);
    assert_eq!(store.stats().0, baseline + epoch_control_bytes());
    drop(second_clone);
    assert_eq!(store.stats().0, baseline);
    drop(later);
    assert_eq!(store.stats().0, baseline, "holder retains exactly one standing owner");
    assert!(std::mem::size_of::<Epoch>() + 16 <= epoch_control_bytes());
}

#[tokio::test]
async fn response_cache_inflight_fills_follow_gateway_full_and_delta_reload() {
    use crate::plugins::publication::global_publisher;
    use edgion_resources::{Gateway, ResourceMeta};
    use std::collections::HashMap;
    crate::test_subprocess::assert_in_subprocess_async(
        "response_cache::storage::tests",
        "response_cache_inflight_fills_follow_gateway_full_and_delta_reload",
        "EDGION_CACHE_GATEWAY_FILL_CHILD",
        "run",
        || async {
            initialize(&Default::default()).unwrap();
            let handler = crate::runtime::create_gateway_handler();
            let mut gateway: Gateway = crate::test_current_status::from_value(serde_json::json!({
                "metadata":{"namespace":"apps","name":"edge","uid":"one"},
                "spec":{"gatewayClassName":"class","listeners":[{"name":"http","port":18600,"protocol":"HTTP"}]}
            }))
            .unwrap();
            let conflict = serde_json::json!({
                "type":"Accepted","status":"False","reason":"SharedListenerPolicyConflict",
                "message":"Conflicting listener policies","lastTransitionTime":"2026-01-01T00:00:00Z"
            });
            gateway.spec.current_status = Some(
                serde_json::from_value(serde_json::json!({
                    "conditions":[conflict],
                    "listeners":[{"name":"http","attachedRoutes":0,"supportedKinds":[],"conditions":[conflict]}]
                }))
                .unwrap(),
            );
            let batch = |g: &Gateway| HashMap::from([(g.key_name(), Arc::new(g.clone()))]);
            handler.full_set(&batch(&gateway));
            let token = global_publisher().snapshot().cache_epoch.clone();
            let store = process_store().unwrap();
            let start_fill = |key| {
                let mut state =
                    RequestState::arm(Arc::clone(store), Arc::clone(token.guard.as_ref().unwrap()), key).unwrap();
                let head = response();
                state.capture(&head, Instant::now());
                state.push(Some(&Bytes::from_static(b"ok")), true);
                assert!(state.seal_pending_headers(&head));
                assert!(state.prepare_publication(Some(&head)));
                state
            };
            let mut kept = start_fill([1; 32]);
            let mut retired = start_fill([2; 32]);
            let status = gateway.spec.current_status.as_mut().unwrap();
            let listener = &mut status.listeners.as_mut().unwrap()[0];
            listener.attached_routes += 1;
            for c in [&mut listener.conditions[0], &mut status.conditions.as_mut().unwrap()[0]] {
                c.last_transition_time = "2026-01-02T00:00:00Z".into();
            }
            handler.partial_update(HashMap::new(), batch(&gateway), Default::default());
            handler.full_set(&batch(&gateway));
            assert_eq!(global_publisher().snapshot().cache_epoch.id, token.id);
            kept.publish();
            assert_eq!(kept.lookup().unwrap().body.as_ref(), b"ok");

            // A fresh incarnation under the same key fences both old readers and writers.
            gateway.metadata.uid = Some("two".into());
            handler.full_set(&batch(&gateway));
            retired.publish();
            assert!(!token.is_active());
            assert!(kept.lookup().is_none());
            assert_eq!(store.stats().3, 0);

            let rejected = global_publisher().snapshot().cache_epoch.clone();
            let decision = &mut gateway
                .spec
                .current_status
                .as_mut()
                .unwrap()
                .listeners
                .as_mut()
                .unwrap()[0]
                .conditions[0];
            decision.status = "True".into();
            decision.reason = "Accepted".into();
            handler.partial_update(HashMap::new(), batch(&gateway), Default::default());
            assert!(!rejected.is_active());
        },
    )
    .await;
}

#[test]
fn retired_tree_releases_its_charge_independently_of_old_publication_guards() {
    let (store, old, mut state) = fixture(8);
    let body = Bytes::from_static(b"12345678");
    publish_body(&mut state, 1, &body);
    let weight = store.index.lock().visible_bytes;
    drop(state);
    let baseline = store.infrastructure;
    assert_eq!(store.stats().0, baseline + INDEX_DRAIN_CONTROL + weight);

    let (current, retired) = store.advance_epoch();
    let epoch = current.guard.as_ref().unwrap();
    assert!(epoch.active.load(Ordering::Acquire));
    assert!(!old.active.load(Ordering::Acquire));
    assert_eq!(store.stats().3, 0);
    let mut next = RequestState::arm(store.clone(), epoch.clone(), numbered_key(1)).unwrap();
    assert!(next.lookup().is_none());
    publish_body(&mut next, 1, &body);
    assert_eq!(
        next.lookup().unwrap().body,
        body,
        "new index can serve before old tree reclamation"
    );
    drop(next);
    let before = store.stats().0;
    drop(retired);
    assert_eq!(store.stats().0, before - INDEX_DRAIN_CONTROL - weight);

    store.index.lock().remove(&numbered_key(1));
    assert_eq!(store.stats().0, baseline + epoch_control_bytes());
    drop(old);
    assert_eq!(store.stats().0, baseline);
}

#[test]
fn held_empty_publications_pay_only_for_the_epoch_guards() {
    let store = Store::from_limits(&crate::cli::config::ResponseCacheLimits { total_bytes: 16 << 20 }).unwrap();
    let guards: Vec<_> = (0..512).map(|_| store.publication_epoch()).collect();
    assert!(guards
        .last()
        .unwrap()
        .guard
        .as_ref()
        .unwrap()
        .active
        .load(Ordering::Acquire));
    let distinct_retired = guards.len() - 1;
    assert_eq!(
        store.stats().0,
        store.infrastructure + distinct_retired * epoch_control_bytes()
    );
    assert!(store.stats().0 < 1024 * 1024);
    drop(guards);
    assert_eq!(store.stats().0, store.infrastructure);
}

#[test]
fn first_insert_requires_tree_control_before_allocating_the_root() {
    let (store, epoch, mut state) = fixture(8);
    let mut leader = RequestState::arm(store.clone(), epoch, state.key).unwrap();
    assert!(matches!(leader.lookup_or_register(), CacheLookup::Origin));
    let CacheLookup::Wait(waiter) = state.lookup_or_register() else {
        panic!("expected an in-flight registration");
    };
    let mut header = response();
    header.insert_header("content-length", "8").unwrap();
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"12345678")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    let available = store.ledger.limit - store.stats().0;
    let pressure = Lease::acquire(&store.ledger, available - (INDEX_DRAIN_CONTROL - 1), false).unwrap();
    let (_, calls) = crate::test_allocation_counter::count_allocations(|| state.publish());
    assert_eq!(calls, 0);
    assert_eq!(store.stats().3, 0);
    assert!(
        !waiter.fill.done.is_closed(),
        "failed bypass insertion must preserve the leader"
    );
    drop(leader);
    assert!(waiter.fill.done.is_closed());
    drop(waiter);
    drop(pressure);
    drop(state);
    assert_eq!(store.stats().0, store.infrastructure);
}

#[test]
fn refused_epoch_publication_clears_entries_and_fences_private_pending_commit() {
    let (store, old, mut state) = fixture(1024);
    let header = response();
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"first")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    assert_eq!(store.stats().3, 1);
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"pending")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    let pressure = Lease::acquire(&store.ledger, store.ledger.limit - store.stats().0, false).unwrap();
    let (token, calls) = crate::test_allocation_counter::count_allocations(|| store.publication_epoch());
    assert_eq!(calls, 0);
    assert!(!token.guard.as_ref().unwrap().active.load(Ordering::Acquire));
    assert!(!old.active.load(Ordering::Acquire));
    assert_eq!(store.stats().3, 0);
    state.publish();
    assert_eq!(store.stats().3, 0, "retired pending writer cannot resurrect visibility");
    assert!(state.lookup().is_none());
    drop(pressure);
    drop(state);
    drop(old);
    drop(token);
    let (total, pending, readers, entries, baseline) = store.stats();
    assert_eq!((total, pending, readers, entries), (baseline, 0, 0, 0));
}

#[test]
fn response_cache_missing_or_drifting_actual_origin_evidence_never_admits_or_publishes_arena() {
    use super::super::key::{DiscoveryStamp, OriginStamp, TlsResult, TlsStamp, TrafficStamp};
    use crate::plugins::http::response_cache::ResponseCachePolicy;
    let discovery = DiscoveryStamp {
        fingerprint: [1; 32],
        membership: 7,
        service: [2; 32],
        section: [3; 32],
    };
    let traffic = TrafficStamp {
        generation: 4,
        result: None,
    };
    let tls = TlsStamp {
        generation: 5,
        discovery: Some(discovery),
        result: TlsResult::Absent,
    };
    let expected = OriginStamp {
        discovery,
        traffic,
        tls,
    };
    let (_, _, mut state) = fixture(1024);
    state.intent = Some(ResponseCachePolicy::compile(&edgion_resources::ResponseCacheConfig::default()).unwrap());
    state.expected_origin = Some(expected);
    state.expected_authority = super::super::key::authority_stamp(None);
    let header = response();
    state.capture(&header, Instant::now());
    assert!(
        state.pending.is_none(),
        "expected labels alone are not consumed-origin evidence"
    );
    state.record_discovery(Some(discovery));
    state.record_tls(tls);
    state.record_traffic(Some(traffic));
    state.observe_authority(Ok(None));
    state.capture(&header, Instant::now());
    assert!(state.pending.is_some());
    assert!(state.seal_pending_headers(&header));
    state.push(None, true);
    state.record_traffic(Some(TrafficStamp {
        generation: 6,
        result: Some([8; 32]),
    }));
    assert!(
        state.pending.is_none(),
        "later actual absent-to-present lookup abandons private fill"
    );
    state.record_traffic(Some(traffic));
    state.capture(&header, Instant::now());
    assert!(
        state.pending.is_none(),
        "drift bypass is permanent even if a later read matches"
    );
    assert!(!state.seal_pending_headers(&header));
    assert!(!state.prepare_publication(Some(&header)));
    assert_eq!(state.store.stats().3, 0);
}

#[test]
fn response_cache_authority_actual_absence_result_error_and_drift_fence_publication() {
    use super::super::key::{authority_stamp, DiscoveryStamp, OriginStamp, TlsResult, TlsStamp, TrafficStamp};
    use crate::plugins::http::response_cache::ResponseCachePolicy;
    for actual in [
        Ok(None),
        Ok(Some("tenant.sandbox.internal")),
        Ok(Some("other.sandbox.internal")),
        Err(()),
    ] {
        let (_, _, mut state) = fixture(1024);
        let discovery = DiscoveryStamp {
            fingerprint: [1; 32],
            membership: 7,
            service: [2; 32],
            section: [3; 32],
        };
        let traffic = TrafficStamp {
            generation: 4,
            result: None,
        };
        let tls = TlsStamp {
            generation: 5,
            discovery: Some(discovery),
            result: TlsResult::Absent,
        };
        state.intent = Some(ResponseCachePolicy::compile(&edgion_resources::ResponseCacheConfig::default()).unwrap());
        state.expected_origin = Some(OriginStamp {
            discovery,
            traffic,
            tls,
        });
        state.expected_authority = authority_stamp(Some("tenant.sandbox.internal"));
        state.record_discovery(Some(discovery));
        state.record_traffic(Some(traffic));
        state.record_tls(tls);
        state.capture(&response(), Instant::now());
        assert!(state.pending.is_none(), "unreported actual authority cannot fill");
        state.observe_authority(actual);
        state.capture(&response(), Instant::now());
        if actual == Ok(Some("tenant.sandbox.internal")) {
            assert!(state.pending.is_some());
            assert!(state.seal_pending_headers(&response()));
            state.push(None, true);
            state.observe_authority(Ok(None));
            assert!(state.pending.is_none(), "later absence discards the admitted arena");
            state.observe_authority(Ok(Some("tenant.sandbox.internal")));
            state.capture(&response(), Instant::now());
        }
        assert!(state.pending.is_none());
        assert!(!state.seal_pending_headers(&response()));
        assert!(!state.prepare_publication(Some(&response())));
        assert_eq!(state.store.stats().3, 0);
    }
}

#[test]
fn response_cache_vary_requires_hashed_header_certificate_and_decode_integrity() {
    use super::super::key::HeaderCertificate;
    let (store, _, mut state) = fixture(1024);
    let mut header = response();
    header.insert_header("vary", "X-Public").unwrap();
    state.capture(&header, Instant::now());
    assert!(state.pending.is_none(), "no key certificate cannot admit a Vary writer");
    let mut certificate = HeaderCertificate::default();
    certificate.add("x-public").unwrap();
    state.header_certificate = Some(certificate);
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"public")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    assert_eq!(&state.lookup().unwrap().body[..], b"public");
    store.corrupt_tail(&[
        0, 4, 0, 0, 0, 7, b'v', b'a', b'r', b'y', b'x', b'-', b'o', b't', b'h', b'e', b'r',
    ]);
    assert!(
        state.lookup().is_none(),
        "valid but changed Vary metadata is corrupt before replay"
    );
    assert_eq!(store.stats().3, 0);
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"selected")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    let mut hit = state.lookup().unwrap();
    hit.header.insert_header("vary", "x-private").unwrap();
    state.retain_header_charge(&mut hit);
    assert_eq!(
        store.stats().3,
        0,
        "current unsupported response Vary evicts the selected entry"
    );
    assert_eq!(
        &hit.body[..],
        b"selected",
        "selected processed payload remains available exactly once"
    );
}

#[test]
fn response_cache_startup_store_empty_baseline_includes_actual_index_and_standing_epoch_capacity() {
    let limits = crate::cli::config::ResponseCacheLimits::default();
    let infrastructure = STORE_CONTROL + epoch_control_bytes();
    let (store, allocation) =
        crate::test_allocation_counter::count_allocation_stats(|| Store::from_limits(&limits).unwrap());
    assert!(allocation.requested_bytes <= infrastructure);
    assert_eq!(store.stats(), (infrastructure, 0, 0, 0, infrastructure));
    assert!(!store.index.lock().epoch.active.load(Ordering::Acquire));
    assert_eq!(store.body_cap, MAX_BODY);
    if isize::BITS >= 64 {
        let large = crate::cli::config::ResponseCacheLimits { total_bytes: 2 << 30 };
        let (large_store, large_alloc) =
            crate::test_allocation_counter::count_allocation_stats(|| Store::from_limits(&large).unwrap());
        assert_eq!(large_store.stats(), store.stats());
        assert_eq!(
            large_alloc, allocation,
            "the index is demand allocated at either ceiling"
        );
    }
    let mut invalid = limits;
    invalid.total_bytes = 1;
    let (refused, calls) = crate::test_allocation_counter::count_allocations(|| Store::from_limits(&invalid));
    assert!(refused.is_err());
    assert_eq!(calls, 0, "invalid physical limits fail before owner allocation");
}

#[test]
fn pretransport_seal_preserves_strict_headers_and_origin_freshness() {
    let (store, _, mut state) = fixture(1024);
    let mut header = response();
    header
        .insert_header(
            "date",
            httpdate::fmt_http_date(SystemTime::now() - Duration::from_secs(5)),
        )
        .unwrap();
    state.capture(&header, Instant::now());
    state.push(None, true);
    assert!(
        !state.prepare_publication(Some(&header)),
        "unsealed fills are never published"
    );
    assert_eq!(store.stats().1, 0);
    state.capture(&header, Instant::now());
    assert!(state.seal_pending_headers(&header));
    state.push(None, true);
    let mut transported = header.clone();
    transported
        .insert_header("date", httpdate::fmt_http_date(SystemTime::now()))
        .unwrap();
    let entry = &state.pending.as_ref().unwrap().entry;
    assert!(!entry.matches_contract(&transported), "generic integrity remains exact");
    assert!(entry.matches_final_transport_contract(&transported));
    let remaining = entry.freshness.remaining(Instant::now()).unwrap();
    assert!(
        remaining <= Duration::from_secs(55),
        "transport Date cannot refresh origin TTL"
    );
    assert!(state.prepare_publication(Some(&transported)));
    state.publish();
    let hit = state.lookup().unwrap();
    assert!(
        hit.entry.freshness.age(Instant::now()).unwrap() >= Duration::from_secs(5),
        "replay Age is derived from stored origin freshness"
    );
    drop(hit);
    state.capture(&header, Instant::now());
    assert!(state.seal_pending_headers(&header));
    state.capture(&header, Instant::now());
    state.push(None, true);
    assert!(
        !state.prepare_publication(Some(&transported)),
        "recapture invalidates previous seal"
    );
}

#[test]
fn sealed_transport_rejects_every_change_except_valid_singleton_date() {
    for case in 0..8 {
        let (store, _, mut state) = fixture(1024);
        let header = response();
        state.capture(&header, Instant::now());
        assert!(state.seal_pending_headers(&header));
        state.push(None, true);
        let mut final_header = header.clone();
        match case {
            0 => {
                final_header.remove_header("date");
            }
            1 => {
                final_header.insert_header("date", "invalid").unwrap();
            }
            2 => {
                final_header
                    .append_header("date", "Tue, 14 Nov 2023 22:13:20 GMT")
                    .unwrap();
            }
            3 => {
                final_header
                    .insert_header("cache-control", "public, max-age=30")
                    .unwrap();
            }
            4 => {
                final_header.insert_header("age", "1").unwrap();
            }
            5 => {
                final_header.set_status(201).unwrap();
            }
            6 => {
                final_header.insert_header("set-cookie", "session=fixed").unwrap();
            }
            _ => {
                state.pending.as_mut().unwrap().entry.metadata.push(0);
            }
        }
        assert!(!state.prepare_publication(Some(&final_header)), "case {case}");
        assert_eq!(store.stats().1, 0, "case {case} releases pending ownership");
        assert_eq!(store.stats().3, 0);
    }
}

#[test]
fn pretransport_plugin_header_mutation_discards_fill_and_expired_origin_stays_uncacheable() {
    for name in ["date", "cache-control", "age"] {
        let (store, _, mut state) = fixture(1024);
        let header = response();
        state.capture(&header, Instant::now());
        let mut changed = header.clone();
        changed
            .insert_header(
                name,
                match name {
                    "date" => "Tue, 14 Nov 2023 22:13:20 GMT",
                    "cache-control" => "public, max-age=30",
                    _ => "1",
                },
            )
            .unwrap();
        assert!(!state.seal_pending_headers(&changed));
        assert_eq!(store.stats().1, 0);
    }
    let (_, _, mut state) = fixture(1024);
    let mut stale = response();
    stale
        .insert_header(
            "date",
            httpdate::fmt_http_date(SystemTime::now() - Duration::from_secs(120)),
        )
        .unwrap();
    state.capture(&stale, Instant::now());
    assert!(
        state.pending.is_none(),
        "fresh transport Date cannot rescue stale origin admission"
    );
}

#[test]
fn contract_scans_preserve_first_fields_and_reject_every_malformed_suffix() {
    fn encode(records: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut encoded = Vec::new();
        for (name, value) in records {
            encoded.extend_from_slice(&(name.len() as u16).to_be_bytes());
            encoded.extend_from_slice(&(value.len() as u32).to_be_bytes());
            encoded.extend_from_slice(name);
            encoded.extend_from_slice(value);
        }
        encoded
    }
    fn reference(entry: &Entry, header: &ResponseHeader, names: &[&str]) -> bool {
        fields(&entry.metadata).all(|field| field.is_ok())
            && policy::supported_headers(header, entry.public_get)
            && names.iter().all(|name| {
                let mut actual = header.headers.get_all(*name).iter();
                let first = actual.next().map(|value| value.as_bytes());
                actual.next().is_none()
                    && first
                        == fields(&entry.metadata)
                            .filter_map(Result::ok)
                            .find(|(key, _)| key.eq_ignore_ascii_case(name.as_bytes()))
                            .map(|(_, value)| value)
            })
    }
    fn final_reference(entry: &Entry, header: &ResponseHeader) -> bool {
        let mut dates = header.headers.get_all("date").iter();
        let valid_date = dates.next().is_some_and(|date| {
            date.to_str()
                .ok()
                .and_then(|date| httpdate::parse_http_date(date).ok())
                .is_some()
        }) && dates.next().is_none();
        valid_date && reference(entry, header, &["cache-control", "age"])
    }

    let (_, _, mut state) = fixture(1024);
    let original = response();
    state.capture(&original, Instant::now());
    let entry = &mut state.pending.as_mut().unwrap().entry;
    let records: Vec<_> = fields(&entry.metadata)
        .map(|field| {
            let (name, value) = field.unwrap();
            (name.to_vec(), value.to_vec())
        })
        .collect();
    let mut variants = vec![encode(&records), Vec::new()];
    let mut reversed = records.clone();
    reversed.reverse();
    variants.push(encode(&reversed));
    let upper: Vec<_> = records
        .iter()
        .map(|(name, value)| (name.to_ascii_uppercase(), value.clone()))
        .collect();
    variants.push(encode(&upper));
    for name in ["cache-control", "date", "age"] {
        for value in [b"".as_slice(), b"different"] {
            for first in [false, true] {
                let mut changed = records.clone();
                changed.insert(
                    if first { 0 } else { changed.len() },
                    (name.as_bytes().to_vec(), value.to_vec()),
                );
                variants.push(encode(&changed));
            }
        }
        variants.push(encode(
            &records
                .iter()
                .filter(|(key, _)| key != name.as_bytes())
                .cloned()
                .collect::<Vec<_>>(),
        ));
    }
    for prefix in 1..entry.metadata.len() {
        variants.push(entry.metadata[..prefix].to_vec());
    }
    let mut complete_records = records.clone();
    complete_records.push((b"age".to_vec(), b"0".to_vec()));
    let complete = encode(&complete_records);
    variants.push(complete.clone());
    for prefix in [&entry.metadata, &complete] {
        for tail in [vec![0], vec![0, 1, 255, 255, 255, 255, b'x'], vec![0, 0, 0, 0, 0, 0]] {
            let mut changed = prefix.clone();
            changed.extend_from_slice(&tail);
            variants.push(changed);
        }
    }

    let mut headers = vec![original.clone()];
    for name in ["cache-control", "date", "age"] {
        let mut missing = original.clone();
        missing.remove_header(name);
        headers.push(missing);
        for value in ["", "different", "0"] {
            let mut changed = original.clone();
            changed.insert_header(name, value).unwrap();
            headers.push(changed.clone());
            changed.append_header(name, value).unwrap();
            headers.push(changed);
        }
    }
    let mut forbidden = original.clone();
    forbidden.insert_header("set-cookie", "x=y").unwrap();
    headers.push(forbidden);
    let mut other_status = original.clone();
    other_status.set_status(403).unwrap();
    headers.push(other_status);
    let mut transported = original.clone();
    transported
        .insert_header("date", "Sun, 06 Nov 1994 08:49:37 GMT")
        .unwrap();
    headers.push(transported);

    for (metadata_index, metadata) in variants.into_iter().enumerate() {
        entry.metadata = metadata;
        for (header_index, header) in headers.iter().enumerate() {
            let expected = (
                reference(entry, header, &["cache-control", "date", "age"]),
                final_reference(entry, header),
            );
            let (actual, allocations) = crate::test_allocation_counter::count_allocations(|| {
                (
                    entry.matches_contract(header),
                    entry.matches_final_transport_contract(header),
                )
            });
            assert_eq!(actual, expected, "metadata {metadata_index}, header {header_index}");
            assert_eq!(allocations, 0, "contract validation must remain allocation-free");
        }
    }
}

#[test]
fn decoded_origin_integrity_does_not_recompute_or_replace_stored_freshness() {
    let (_store, _epoch, mut state) = fixture(8);
    state.capture(&response(), Instant::now());
    let mut entry = state.pending.take().unwrap().entry;
    let origin_at = entry.freshness.header_at;
    // Decode validates metadata; lookup separately enforces the stored expiry.
    entry.freshness.initial_age = Duration::MAX;
    entry.freshness.lifetime = Duration::ZERO;

    let mut cases = Vec::new();
    for date in ["Sun, 06 Nov 1994 08:49:37 GMT", "Fri, 31 Dec 9999 23:59:59 GMT"] {
        for age in [None, Some("0"), Some("18446744073709551615")] {
            let mut header = response();
            header.insert_header("date", date).unwrap();
            header.remove_header("age");
            if let Some(age) = age {
                header.insert_header("age", age).unwrap();
            }
            cases.push((header, true));
        }
    }
    for (name, value) in [
        ("date", "invalid"),
        ("age", "18446744073709551616"),
        ("age", " 1"),
        ("cache-control", "private,max-age=60"),
        ("vary", "*"),
        ("set-cookie", "token=test"),
    ] {
        let mut header = response();
        header.insert_header(name, value).unwrap();
        cases.push((header, false));
    }
    for name in ["date", "cache-control"] {
        let mut header = response();
        header.remove_header(name);
        cases.push((header, false));
    }
    for name in ["date", "age", "cache-control"] {
        let mut header = response();
        let value = if name == "age" {
            header.insert_header(name, "0").unwrap();
            http::HeaderValue::from_static("0")
        } else {
            header.headers.get(name).unwrap().clone()
        };
        header.append_header(name, value).unwrap();
        cases.push((header, false));
    }
    for name in ["date", "age"] {
        let mut header = response();
        header
            .insert_header(name, http::HeaderValue::from_bytes(&[0xff]).unwrap())
            .unwrap();
        cases.push((header, false));
    }

    for (index, (header, valid)) in cases.into_iter().enumerate() {
        entry.metadata.clear();
        for (name, value) in &header.headers {
            entry
                .metadata
                .extend_from_slice(&u16::try_from(name.as_str().len()).unwrap().to_be_bytes());
            entry
                .metadata
                .extend_from_slice(&u32::try_from(value.len()).unwrap().to_be_bytes());
            entry.metadata.extend_from_slice(name.as_str().as_bytes());
            entry.metadata.extend_from_slice(value.as_bytes());
        }
        assert_eq!(entry.decode().is_some(), valid, "case {index}");
        assert_eq!(entry.freshness.header_at, origin_at);
        assert_eq!(entry.freshness.initial_age, Duration::MAX);
        assert_eq!(entry.freshness.lifetime, Duration::ZERO);
        assert!(entry.freshness.remaining(Instant::now()).is_none());
    }
}

#[test]
fn request_target_key_uses_logical_query_before_transport_barrier() {
    let mut ctx = crate::EdgionHttpContext::new();
    ctx.request_info.normalized_current_path = "/cache".into();
    ctx.request_query.capture(Some("token=secret&keep=1".into())).unwrap();
    let stale = pingora_http::RequestHeader::build("GET", b"/cache?token=secret&keep=1", None).unwrap();
    ctx.request_query.remove_current_names(&["token"]).unwrap();
    let key = |header: &pingora_http::RequestHeader, context: &crate::EdgionHttpContext| {
        let mut builder = super::super::key::Builder::new();
        frame_request_target(&mut builder, header, context, false).unwrap();
        builder.finish()
    };
    let mut clean = crate::EdgionHttpContext::new();
    clean.request_info.normalized_current_path = "/cache".into();
    clean.request_query.capture(Some("keep=1".into())).unwrap();
    let clean_header = pingora_http::RequestHeader::build("GET", b"/cache?keep=1", None).unwrap();
    assert_eq!(key(&stale, &ctx), key(&clean_header, &clean));
    clean.request_query.replace_raw(Some("keep=2".into())).unwrap();
    assert_ne!(key(&stale, &ctx), key(&clean_header, &clean));
    assert_eq!(stale.uri.query(), Some("token=secret&keep=1"));
    assert!(ctx.request_query.projection_is_dirty());
}

#[test]
fn public_get_key_partitions_wire_target_and_logical_query() {
    let mut ctx = crate::EdgionHttpContext::new();
    ctx.request_info.normalized_current_path = "/catalog".into();
    ctx.request_query.capture(None).unwrap();
    let key = |target: &[u8], ctx: &crate::EdgionHttpContext| {
        let header = pingora_http::RequestHeader::build("GET", target, None).unwrap();
        let mut builder = super::super::key::Builder::new();
        frame_request_target(&mut builder, &header, ctx, true)?;
        Some(builder.finish())
    };
    let plain = key(b"/catalog", &ctx).unwrap();
    let pending = key(b"//catalog", &ctx).unwrap();
    assert_ne!(pending, plain);
    ctx.uri_finalized = true;
    assert_ne!(key(b"//catalog", &ctx), Some(pending));
    assert_eq!(key(b"/catalog", &ctx), Some(plain));
    ctx.uri_finalized = false;
    assert_ne!(key(b"/catalog?", &ctx), Some(plain));
    assert_eq!(key(b"/catalog?q=\xff", &ctx), None);
    ctx.request_query.replace_raw(Some("page=2".into())).unwrap();
    assert_ne!(key(b"/catalog", &ctx), Some(plain));
}

#[test]
fn public_get_freshness_profile_survives_seal_publication_and_lookup() {
    let (_store, _epoch, mut state) = fixture(16);
    state.max_ttl = Duration::from_secs(30);
    let mut header = response();
    header
        .insert_header("cache-control", "s-maxage=45, public, max-age=1")
        .unwrap();
    header.insert_header("age", "3").unwrap();

    state.capture(&header, Instant::now());
    assert!(state.pending.is_none(), "conservative mode refuses s-maxage");
    state.public_get = true;
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"catalog")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    let hit = state.lookup().expect("decode must use the admitted public GET profile");
    assert_eq!(hit.entry.freshness.lifetime, Duration::from_secs(30));
    assert!(hit.entry.freshness.initial_age >= Duration::from_secs(3));
    assert_eq!(&hit.body[..], b"catalog");

    state.capture(&header, Instant::now());
    let mut changed = header.clone();
    changed
        .insert_header("cache-control", "public, max-age=60, s-maxage=0")
        .unwrap();
    assert!(
        !state.seal_pending_headers(&changed),
        "the final header must still match"
    );
    state.capture(&changed, Instant::now());
    assert!(state.pending.is_none(), "max-age cannot override zero s-maxage");
}

fn numbered_key(id: u32) -> Key {
    let mut key = [0; 32];
    key[..4].copy_from_slice(&id.to_be_bytes());
    key
}

fn publish_body(state: &mut RequestState, id: u32, body: &Bytes) {
    state.key = numbered_key(id);
    let header = response();
    state.capture(&header, Instant::now());
    state.push(Some(body), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
}

#[test]
fn cached_body_owns_exact_capacity_and_compaction_precharges_the_copy() {
    let cap = 2048;
    let (store, _, mut state) = fixture(cap);
    let header = response();
    state.capture(&header, Instant::now());
    let charge = store.stats().1;
    let metadata = state.pending.as_ref().unwrap().entry.metadata.len();
    assert_eq!(charge, cap + metadata + ENTRY_CONTROL);
    let body = Bytes::from_static(b"hello");
    state.push(Some(&body), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    let before = store.stats();
    let hit = state.lookup().unwrap();
    assert_eq!(hit.entry.arena.capacity(), body.len());
    assert_eq!(hit.entry.metadata.capacity(), metadata);
    assert_eq!(hit.entry._lease.amount, ENTRY_CONTROL + metadata + body.len());
    drop(hit);
    assert_eq!(before, store.stats());

    // There is room to capture and publish a full buffer, but the pending
    // allowance is one byte short of the peak required to compact a short one.
    let store = Store::new(cap, 1024 * 1024, charge + body.len() - 1);
    let epoch = store.epoch();
    let mut state = RequestState::arm(store.clone(), epoch, numbered_key(1)).unwrap();
    let full_body = Bytes::from(vec![0; cap]);
    state.capture(&header, Instant::now());
    let original = state.pending.as_ref().unwrap().entry.arena.as_ptr();
    state.push(Some(&full_body), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    let hit = state.lookup().unwrap();
    assert_eq!(
        hit.entry.arena.as_ptr(),
        original,
        "an exact buffer moves into the index"
    );
    drop(hit);
    let before = store.stats();
    publish_body(&mut state, 1, &body);
    assert_eq!(store.stats(), before, "refused compaction releases the entire writer");
    assert_eq!(state.lookup().unwrap().body, full_body, "previous entry still visible");
}

#[test]
fn byte_lru_promotes_hits_and_reader_pins_survive_eviction() {
    let cap = 48 * 1024;
    let store = Store::new(cap, 512 * 1024, 128 * 1024);
    let epoch = store.epoch();
    let mut state = RequestState::arm(store.clone(), epoch.clone(), numbered_key(0)).unwrap();
    let body = Bytes::from(vec![0; cap]);
    publish_body(&mut state, 0, &body);
    publish_body(&mut state, 1, &body);
    let hit = state.lookup().unwrap();
    let pinned = hit.body.slice(0..5);
    let weight = hit.entry._lease.amount;
    drop(hit);
    state.key = numbered_key(0);
    drop(state.lookup().unwrap());
    let capacity = u32::try_from(store.visible_limit / weight).unwrap();
    for id in 2..=capacity {
        publish_body(&mut state, id, &body);
    }
    let index = store.index.lock();
    assert_eq!(index.entries.len(), capacity as usize);
    assert!(
        index.entries.peek(&numbered_key(1)).is_none(),
        "older pinned data is evicted"
    );
    assert!(
        index.entries.peek(&numbered_key(0)).is_some(),
        "hit promoted the other key"
    );
    assert_eq!(index.visible_bytes, capacity as usize * weight);
    drop(index);
    let before = store.stats();
    assert_eq!(before.1, 0);
    assert_eq!(before.2, 1);
    assert_eq!(&pinned[..], &[0; 5]);
    drop(pinned);
    assert_eq!(store.stats().0, before.0 - weight - READER_CONTROL);
}

#[test]
fn bounded_eviction_refuses_oversized_replacement_without_removing_victims() {
    let cap = 96 * 1024;
    let store = Store::new(cap, 1024 * 1024, 256 * 1024);
    let epoch = store.epoch();
    let mut state = RequestState::arm(store.clone(), epoch.clone(), numbered_key(0)).unwrap();
    let small = Bytes::from_static(b"x");
    publish_body(&mut state, 0, &small);
    let weight = store.index.lock().visible_bytes;
    let count = u32::try_from(store.visible_limit / weight).unwrap();
    for id in 1..count {
        publish_body(&mut state, id, &small);
    }
    let before = store.stats();
    let large = Bytes::from(vec![1; cap]);
    publish_body(&mut state, 0, &large);
    assert_eq!(before, store.stats(), "planning failed before any deletion");
    assert_eq!(
        store.index.lock().entries.iter_lru().next().unwrap().0,
        &numbered_key(0)
    );
    assert_eq!(state.lookup().unwrap().body, small);

    // A replacement can be oldest in the victim prefix. Preserve it, charge
    // only its size increase, and evict the next least recent as required.
    let increment = Bytes::from(vec![2; weight * 2]);
    publish_body(&mut state, 1, &increment);
    assert_eq!(state.lookup().unwrap().body, increment);
    let index = store.index.lock();
    assert!(index.entries.peek(&numbered_key(0)).is_some());
    assert!(index.entries.peek(&numbered_key(2)).is_none());
    assert!(index.visible_bytes <= store.visible_limit);
    assert_eq!(
        index.visible_bytes,
        index
            .entries
            .iter_lru()
            .map(|(_, entry)| entry._lease.amount)
            .sum::<usize>()
    );
}

#[test]
fn concurrent_fills_share_one_pending_budget_and_roll_back_on_cancellation() {
    const WRITERS: usize = 12;
    let store = Store::from_limits(&crate::cli::config::ResponseCacheLimits { total_bytes: 16 << 20 }).unwrap();
    let epoch = store.epoch();
    let start = std::sync::Barrier::new(WRITERS);
    let writers: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..WRITERS)
            .map(|id| {
                let (store, epoch, start) = (store.clone(), epoch.clone(), &start);
                scope.spawn(move || {
                    start.wait();
                    let mut state = RequestState::arm(store, epoch, numbered_key(id as u32)).unwrap();
                    state.capture(&response(), Instant::now());
                    state
                })
            })
            .collect();
        workers.into_iter().map(|worker| worker.join().unwrap()).collect()
    });
    assert_eq!(writers.iter().filter(|state| state.pending.is_some()).count(), 3);
    let (total, pending, _, entries, _) = store.stats();
    assert!(total <= store.ledger.limit && pending <= store.ledger.pending_limit);
    assert_eq!(entries, 0);
    drop(writers);
    let base = store.infrastructure;
    assert_eq!(store.stats(), (base, 0, 0, 0, base));
}

#[test]
fn index_root_and_per_entry_allowances_cover_tree_growth() {
    let value = Arc::new(());
    let mut index = DemandLru::new();
    let mut bytes = 0;
    for id in 0..8192 {
        let (_, allocation) = crate::test_allocation_counter::count_allocation_stats(|| {
            index.insert(numbered_key(id), value.clone());
        });
        bytes += allocation.requested_bytes;
        assert!(bytes <= INDEX_NODE + index.len() * INDEX_ENTRY);
    }
}

#[test]
fn known_lengths_admit_overlapping_small_fills_and_publish_the_reserved_buffer() {
    let store = Store::from_limits(&crate::cli::config::ResponseCacheLimits { total_bytes: 16 << 20 }).unwrap();
    let epoch = store.epoch();
    let mut header = response();
    header.insert_header("content-length", "5").unwrap();
    let mut writers = Vec::new();
    for id in 0..64 {
        let mut state = RequestState::arm(store.clone(), epoch.clone(), numbered_key(id)).unwrap();
        state.capture(&header, Instant::now());
        assert_eq!(state.pending.as_ref().unwrap().entry.arena.capacity(), 5);
        writers.push(state);
    }
    let metadata = writers[0].pending.as_ref().unwrap().entry.metadata.capacity();
    assert_eq!(store.stats().1, 64 * (ENTRY_CONTROL + metadata + 5));
    let mut writer = writers.pop().unwrap();
    drop(writers);
    let buffer = writer.pending.as_ref().unwrap().entry.arena.as_ptr();
    writer.push(Some(&Bytes::from_static(b"he")), false);
    writer.push(Some(&Bytes::from_static(b"llo")), true);
    assert!(writer.seal_pending_headers(&header));
    assert!(writer.prepare_publication(Some(&header)));
    writer.publish();
    let hit = writer.lookup().unwrap();
    assert_eq!(hit.body.as_ref(), b"hello");
    assert_eq!(hit.entry.arena.as_ptr(), buffer);
    assert_eq!(store.stats().1, 0);
}

#[test]
fn invalid_or_unfulfillable_content_length_discards_only_the_fill() {
    let (store, _, mut state) = fixture(8);
    let baseline = store.stats();
    for (length, duplicate, chunked) in [
        ("9", false, false), // Over the per-object cap.
        ("+5", false, false),
        ("5, 5", false, false),
        ("18446744073709551616", false, false),
        ("5", true, false),
        ("5", false, true),
    ] {
        let mut header = response();
        header.insert_header("content-length", length).unwrap();
        if duplicate {
            header.append_header("content-length", length).unwrap();
        }
        if chunked {
            header.insert_header("transfer-encoding", "chunked").unwrap();
        }
        let (_, calls) = crate::test_allocation_counter::count_allocations(|| state.capture(&header, Instant::now()));
        assert_eq!(calls, 0);
        assert!(state.pending.is_none());
        assert_eq!(store.stats(), baseline);
    }

    let mut header = response();
    header.insert_header("content-length", "5").unwrap();
    for body in [b"abc".as_slice(), b"abcdef"] {
        state.capture(&header, Instant::now());
        assert!(state.pending.is_some());
        state.push(Some(&Bytes::from_static(body)), true);
        assert!(state.pending.is_none());
        assert_eq!(store.stats(), baseline);
    }
    header.insert_header("content-length", "0").unwrap();
    state.capture(&header, Instant::now());
    assert_eq!(state.pending.as_ref().unwrap().entry.arena.capacity(), 0);
    state.push(None, true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    state.publish();
    assert!(state.lookup().unwrap().body.is_empty());
}

#[test]
fn fill_expired_during_final_delivery_skips_compaction() {
    let (store, _, mut state) = fixture(1024);
    let baseline = store.stats();
    let header = response();
    state.capture(&header, Instant::now());
    state.push(Some(&Bytes::from_static(b"hi")), true);
    assert!(state.seal_pending_headers(&header));
    assert!(state.prepare_publication(Some(&header)));
    let mut pending = state.take_pending().unwrap();
    pending.entry.freshness.lifetime = Duration::ZERO;
    let (_, calls) = crate::test_allocation_counter::count_allocations(|| state.publish_pending(pending));
    assert_eq!(calls, 0, "expired bytes must not be copied");
    assert_eq!(store.stats(), baseline);
}

#[test]
fn cache_key_partitions_final_targets_that_share_a_match_path() {
    let mut ctx = crate::EdgionHttpContext::new();
    ctx.request_info.normalized_current_path = "/files/key".into();
    let key = |path: &[u8], ctx: &crate::EdgionHttpContext| {
        let header = pingora_http::RequestHeader::build("GET", path, None).unwrap();
        let mut builder = super::super::key::Builder::new();
        frame_request_target(&mut builder, &header, ctx, false).unwrap();
        builder.finish()
    };
    assert_eq!(key(b"/files//key", &ctx), key(b"/files/key", &ctx));
    ctx.uri_finalized = true;
    assert_ne!(key(b"/files//key", &ctx), key(b"/files/key", &ctx));

    ctx.uri_finalized = false;
    let publisher = crate::plugins::publication::PluginPublisher::new();
    let config = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"cache-paths"},
        "spec":{"pathNormalization":{"forwardPath":"Raw"}}
    }))
    .unwrap();
    publisher.replace_gateway_configs(std::collections::HashMap::from([(
        "cache-paths".into(),
        Arc::new(config),
    )]));
    let class = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"cache"},
        "spec":{"controllerName":"edgion.io/gateway-controller","parametersRef":{
            "group":"edgion.io","kind":"EdgionGatewayConfig","name":"cache-paths"}}
    }))
    .unwrap();
    publisher.replace_gateway_classes(std::collections::HashMap::from([("cache".into(), Arc::new(class))]));
    let gateway = crate::test_current_status::from_value(serde_json::json!({
        "metadata":{"name":"cache","namespace":"test"},
        "spec":{"gatewayClassName":"cache","listeners":[{"name":"web","protocol":"HTTP","port":18081}]}
    }))
    .unwrap();
    publisher.replace_gateways(std::collections::HashMap::from([(
        "test/cache".into(),
        crate::plugins::publication::inputs::GatewayInput::from_gateway(&gateway),
    )]));
    ctx.capture_listener_publication(
        publisher
            .snapshot()
            .http_listener(&edgion_resources::ListenerKey("0.0.0.0:18081/HTTP".into())),
    );
    assert!(ctx.forward_raw_path());
    assert_ne!(key(b"/files//key", &ctx), key(b"/files/key", &ctx));
}
