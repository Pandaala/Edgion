//! Process-wide byte admission and demand-allocated response recency index.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use edgion_algo::cache::DemandLru;
use parking_lot::Mutex;
use pingora_http::ResponseHeader;
use tokio::sync::Semaphore;

use super::policy::{self, Freshness, MAX_BODY, MAX_METADATA};

pub(super) type Key = [u8; 32];
// Covers the Store/Ledger allocations and Arc headers.
const STORE_CONTROL: usize = 4096;
const INDEX_NODE: usize = 2048;
// The supported B-tree stores up to 11 pairs and non-root internal nodes have
// at least 6 children. During destruction a partially drained path can
// remain allocated after its values have dropped their per-entry charges.
// Cover a full path for any addressable entry count, plus the root and split.
const INDEX_DRAIN_CONTROL: usize = INDEX_NODE * (2 + usize::MAX.ilog(6) as usize);
// DemandLru's B-tree controls for this fixed key/value layout; see the index
// allocation test. An entry keeps this conservative allowance even while pinned.
const INDEX_ENTRY: usize = 512;
const ENTRY_CONTROL: usize = 1024 + INDEX_ENTRY;
const MAX_EVICTIONS: usize = 32;
const READER_CONTROL: usize = 1024;
const MAX_FILL_WAITERS: usize = 32;
// An Arc<Fill>, one B-tree key/value and its share of node slack.
const FILL_CONTROL: usize = 1024;
// The semaphore waiter and timeout are inline in the suspended request future.
const WAITER_CONTROL: usize = 512;
const HEADER_WORK: usize = MAX_METADATA * 2 + policy::MAX_FIELDS * 512;

static STORE: OnceLock<Arc<Store>> = OnceLock::new();
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(0);

fn epoch_control_bytes() -> usize {
    std::mem::size_of::<Epoch>() + 16
}

#[derive(Clone, Default)]
pub(crate) struct PublicationEpoch {
    pub(crate) id: u64,
    pub(super) guard: Option<Arc<Epoch>>,
}

impl PublicationEpoch {
    fn active_guard(&self) -> Option<&Arc<Epoch>> {
        self.guard
            .as_ref()
            .filter(|epoch| self.id != 0 && epoch.active.load(Ordering::Acquire))
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active_guard().is_some()
    }

    pub(crate) fn is_initialized(&self) -> bool {
        self.guard.is_some()
    }
}

pub(crate) fn current_epoch() -> PublicationEpoch {
    STORE
        .get()
        .map_or_else(PublicationEpoch::default, |store| PublicationEpoch {
            id: 0,
            guard: Some(Arc::clone(&store.index.lock().epoch)),
        })
}

pub(crate) fn advance_epoch() -> (PublicationEpoch, RetiredIndex) {
    STORE.get().map_or_else(Default::default, |store| store.advance_epoch())
}

pub(crate) fn initialize(limits: &crate::cli::config::ResponseCacheLimits) -> Result<(), &'static str> {
    if STORE.get().is_some() {
        return Err("response_cache was already initialized");
    }
    let store = Store::from_limits(limits)?;
    STORE.set(store).map_err(|_| "response_cache was already initialized")
}

pub(crate) fn process_store() -> Option<&'static Arc<Store>> {
    STORE.get()
}

pub(crate) fn nominate(
    ctx: &mut crate::EdgionHttpContext,
    policy: &Arc<crate::plugins::http::response_cache::ResponseCachePolicy>,
    store: &Arc<Store>,
) -> crate::plugins::runtime::traits::session::ResponseCacheIntentAdmission {
    use crate::plugins::runtime::traits::session::ResponseCacheIntentAdmission as Admission;
    if !ctx.response_cache_route_stage || !ctx.request_info.in_request_body_stage || ctx.response_cache_bypassed {
        return Admission::Bypassed;
    }
    if let Some(state) = &ctx.response_cache {
        if state.intent.as_ref().is_some_and(|current| current.equivalent(policy)) {
            return Admission::AlreadyAdmitted;
        }
        ctx.response_cache = None;
        ctx.response_cache_bypassed = true;
        return Admission::Bypassed;
    }
    let Some(token) = ctx.listener_publication().map(|view| &view.cache_epoch) else {
        return Admission::Bypassed;
    };
    let Some(epoch) = token.active_guard() else {
        return Admission::Bypassed;
    };
    let Some(lease) = Lease::acquire(&store.ledger, std::mem::size_of::<RequestState>() + 16, false) else {
        return Admission::Bypassed;
    };
    let state = Box::new(RequestState {
        store: Arc::clone(store),
        epoch: Arc::clone(epoch),
        key: [0; 32],
        key_ready: false,
        public_get: false,
        header_certificate: None,
        intent: Some(Arc::clone(policy)),
        max_ttl: policy.max_ttl,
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
    });
    ctx.response_cache = Some(state);
    Admission::Admitted
}

#[derive(Default, serde::Serialize)]
pub(crate) struct Stats {
    pub infrastructure_bytes: usize,
    pub allocated_bytes: usize,
    pub pending_bytes: usize,
    pub entries: usize,
    pub reader_pins: usize,
}

pub(crate) fn snapshot_stats() -> Stats {
    STORE.get().map_or_else(Stats::default, |store| Stats {
        infrastructure_bytes: store.infrastructure,
        allocated_bytes: store.ledger.total.load(Ordering::Acquire),
        pending_bytes: store.ledger.pending.load(Ordering::Acquire),
        entries: store.index.lock().entries.len(),
        reader_pins: store.ledger.readers.load(Ordering::Acquire),
    })
}

struct Ledger {
    total: AtomicUsize,
    pending: AtomicUsize,
    readers: AtomicUsize,
    limit: usize,
    pending_limit: usize,
}

fn reserve(counter: &AtomicUsize, amount: usize, limit: usize) -> bool {
    counter
        .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            current.checked_add(amount).filter(|next| *next <= limit)
        })
        .is_ok()
}

pub(super) struct Lease {
    ledger: Arc<Ledger>,
    amount: usize,
    pending: bool,
}

impl Lease {
    fn acquire(ledger: &Arc<Ledger>, amount: usize, pending: bool) -> Option<Self> {
        if !reserve(&ledger.total, amount, ledger.limit) {
            return None;
        }
        if pending && !reserve(&ledger.pending, amount, ledger.pending_limit) {
            ledger.total.fetch_sub(amount, Ordering::AcqRel);
            return None;
        }
        Some(Self {
            ledger: Arc::clone(ledger),
            amount,
            pending,
        })
    }

    fn refund(&mut self, amount: usize) {
        self.amount -= amount;
        if self.pending {
            self.ledger.pending.fetch_sub(amount, Ordering::AcqRel);
        }
        self.ledger.total.fetch_sub(amount, Ordering::AcqRel);
    }

    fn publish(&mut self) {
        if self.pending {
            self.ledger.pending.fetch_sub(self.amount, Ordering::AcqRel);
            self.pending = false;
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.pending {
            self.ledger.pending.fetch_sub(self.amount, Ordering::AcqRel);
        }
        self.ledger.total.fetch_sub(self.amount, Ordering::AcqRel);
    }
}

pub(super) struct Epoch {
    active: AtomicBool,
    _lease: Lease,
}

impl Epoch {
    fn admit(ledger: &Arc<Ledger>, active: bool) -> Option<Arc<Self>> {
        let lease = Lease::acquire(ledger, epoch_control_bytes(), false)?;
        Some(Arc::new(Self {
            active: AtomicBool::new(active),
            _lease: lease,
        }))
    }
}

#[cfg(not(test))]
type EntryIndex = DemandLru<Key, Arc<Entry>>;
#[cfg(test)]
use tests::EntryIndex;

struct Index {
    entries: EntryIndex,
    // Fields drop in declaration order. Keep the tree charged through its destruction.
    tree_control: Option<Lease>,
    visible_bytes: usize,
    epoch: Arc<Epoch>,
    fills: Fills,
}

#[derive(Default)]
struct Fills {
    by_key: BTreeMap<Key, Registration>,
    // Same B-tree node-size and residual destruction-path bound as the entry index.
    tree_control: Option<Lease>,
}

impl Fills {
    fn take(&mut self, key: &Key) -> Option<Registration> {
        let registration = self.by_key.remove(key)?;
        if self.by_key.is_empty() {
            self.by_key.clear();
            self.tree_control = None;
        }
        Some(registration)
    }
}

struct Fill {
    done: Semaphore,
    waiters: AtomicUsize,
    _lease: Lease,
}

struct Registration(Arc<Fill>);

impl Drop for Registration {
    fn drop(&mut self) {
        // Close is retained even if publication precedes a waiter's first poll.
        self.0.done.close();
    }
}

struct FillLeader {
    store: Arc<Store>,
    key: Key,
    fill: Arc<Fill>,
}

impl Drop for FillLeader {
    fn drop(&mut self) {
        let mut index = self.store.index.lock();
        let fills = &mut index.fills;
        if fills
            .by_key
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(&current.0, &self.fill))
        {
            let registration = fills.take(&self.key);
            drop(index);
            drop(registration);
        }
    }
}

pub(super) struct FillWaiter {
    fill: Arc<Fill>,
    _lease: Lease,
}

impl FillWaiter {
    pub(super) async fn wait(self) {
        let _ = self.fill.done.acquire().await;
    }
}

impl Drop for FillWaiter {
    fn drop(&mut self) {
        self.fill.waiters.fetch_sub(1, Ordering::AcqRel);
    }
}

#[expect(clippy::large_enum_variant, reason = "keep cache hits allocation-free at dispatch")]
pub(super) enum CacheLookup {
    Hit(Hit),
    Origin,
    Wait(FillWaiter),
}

/// The publisher owns the detached tree until it has exposed the new generation.
#[derive(Default)]
pub(crate) struct RetiredIndex {
    // Wake followers before reclaiming the potentially much larger response tree.
    _fills: Fills,
    _entries: EntryIndex,
    _tree_control: Option<Lease>,
}

impl Index {
    fn detach(&mut self) -> RetiredIndex {
        self.visible_bytes = 0;
        RetiredIndex {
            _entries: std::mem::take(&mut self.entries),
            _tree_control: self.tree_control.take(),
            _fills: std::mem::take(&mut self.fills),
        }
    }

    fn remove(&mut self, key: &Key) {
        if let Some(entry) = self.entries.remove(key) {
            self.visible_bytes -= entry._lease.amount;
            if self.entries.is_empty() {
                // BTreeMap can retain an empty root after its last removal.
                self.entries.clear();
                self.tree_control = None;
            }
        }
    }

    fn fresh_entry(&mut self, key: &Key) -> Option<Arc<Entry>> {
        let entry = self.entries.get(key)?;
        if entry.freshness.remaining(Instant::now()).is_some() {
            Some(Arc::clone(entry))
        } else {
            self.remove(key);
            None
        }
    }

    // Check bounded victims before mutating visibility. Credit a replacement
    // exactly once even when its previous value appears in the LRU prefix.
    fn insert(&mut self, key: Key, mut entry: Entry, visible_limit: usize) -> bool {
        let previous = self.entries.peek(&key).map_or(0, |old| old._lease.amount);
        let Some(room) = visible_limit.checked_sub(entry._lease.amount) else {
            return false;
        };
        let mut excess = (self.visible_bytes - previous).saturating_sub(room);
        let mut victims = 0;
        if excess > 0 {
            for (candidate, old) in self.entries.iter_lru().take(MAX_EVICTIONS) {
                if candidate != &key {
                    excess = excess.saturating_sub(old._lease.amount);
                    victims += 1;
                    if excess == 0 {
                        break;
                    }
                }
            }
            if excess > 0 {
                return false;
            }
        }
        // Insert also promotes an existing key beyond the victim prefix.
        // The global lease already covers both allocations during replacement.
        if self.tree_control.is_none() {
            let Some(control) = Lease::acquire(&entry._lease.ledger, INDEX_DRAIN_CONTROL, false) else {
                return false;
            };
            self.tree_control = Some(control);
        }
        entry._lease.publish();
        self.visible_bytes = self.visible_bytes - previous + entry._lease.amount;
        self.entries.insert(key, Arc::new(entry));
        for _ in 0..victims {
            let oldest = self.entries.pop_lru().expect("victims remain under the index lock");
            self.visible_bytes -= oldest._lease.amount;
        }
        true
    }
}

pub(crate) struct Store {
    index: Mutex<Index>,
    ledger: Arc<Ledger>,
    infrastructure: usize,
    body_cap: usize,
    visible_limit: usize,
}

impl Store {
    fn from_limits(limits: &crate::cli::config::ResponseCacheLimits) -> Result<Arc<Self>, &'static str> {
        limits.validate()?;
        Self::with_limits(limits.total_bytes, limits.total_bytes / 4, MAX_BODY)
    }

    fn with_limits(limit: usize, pending_limit: usize, body_cap: usize) -> Result<Arc<Self>, &'static str> {
        let ledger = Arc::new(Ledger {
            total: AtomicUsize::new(STORE_CONTROL),
            pending: AtomicUsize::new(0),
            readers: AtomicUsize::new(0),
            limit,
            pending_limit,
        });
        let epoch = Epoch::admit(&ledger, false).ok_or("response_cache initial epoch admission failed")?;
        Ok(Arc::new(Self {
            index: Mutex::new(Index {
                epoch,
                entries: EntryIndex::default(),
                tree_control: None,
                visible_bytes: 0,
                fills: Fills::default(),
            }),
            ledger,
            infrastructure: STORE_CONTROL + epoch_control_bytes(),
            body_cap,
            visible_limit: limit - limit.div_ceil(4),
        }))
    }

    fn advance_epoch(&self) -> (PublicationEpoch, RetiredIndex) {
        let id = NEXT_EPOCH
            .try_update(Ordering::AcqRel, Ordering::Acquire, |old| old.checked_add(1))
            .ok()
            .map(|old| old + 1);
        let candidate = id.and_then(|_| Epoch::admit(&self.ledger, true));
        let mut index = self.index.lock();
        index.epoch.active.store(false, Ordering::Release);
        if let Some(epoch) = candidate {
            index.epoch = epoch;
        }
        let retired = index.detach();
        let token = PublicationEpoch {
            id: id.unwrap_or(0),
            guard: Some(Arc::clone(&index.epoch)),
        };
        (token, retired)
    }

    pub(super) fn lookup(&self, key: &Key, epoch: &Epoch) -> Option<Hit> {
        let entry = {
            let mut index = self.index.lock();
            if !epoch.active.load(Ordering::Acquire) {
                return None;
            }
            index.fresh_entry(key)?
        };
        self.read_hit(key, entry)
    }

    fn read_hit(&self, key: &Key, entry: Arc<Entry>) -> Option<Hit> {
        let headers = Lease::acquire(&self.ledger, HEADER_WORK, false)?;
        let reader = Lease::acquire(&self.ledger, READER_CONTROL, false)?;
        let Some(mut header) = entry.decode() else {
            self.remove_if_current(key, &entry);
            return None;
        };
        header.remove_header("transfer-encoding");
        header
            .insert_header("content-length", entry.arena.len().to_string())
            .ok()?;
        self.ledger.readers.fetch_add(1, Ordering::AcqRel);
        let body = Bytes::from_owner(Reader {
            entry: Arc::clone(&entry),
            _lease: reader,
        });
        Some(Hit {
            header,
            body,
            entry,
            header_lease: Some(headers),
        })
    }

    fn remove_if_current(&self, key: &Key, expected: &Arc<Entry>) {
        let mut index = self.index.lock();
        if index
            .entries
            .peek(key)
            .is_some_and(|current| Arc::ptr_eq(current, expected))
        {
            index.remove(key);
        }
    }
}

pub(super) struct Entry {
    /// Capture reserves the declared length or the body cap. Published capacity equals the stored length.
    arena: Vec<u8>,
    metadata: Vec<u8>,
    pub(super) freshness: Freshness,
    public_get: bool,
    vary: super::key::VaryCertificate,
    _lease: Lease,
}

impl Entry {
    fn decode(&self) -> Option<ResponseHeader> {
        if self.arena.capacity() > MAX_BODY || self.metadata.len() > MAX_METADATA {
            return None;
        }
        let mut header = ResponseHeader::build(200, Some(policy::MAX_FIELDS)).ok()?;
        for (index, field) in fields(&self.metadata).enumerate() {
            if index >= policy::MAX_FIELDS {
                return None;
            }
            let (name, value) = field.ok()?;
            header
                .append_header(http::HeaderName::from_bytes(name).ok()?, value)
                .ok()?;
        }
        if !self.vary.matches(&header.headers) {
            return None;
        }
        // Stored fields must still form the raw public-origin contract. A
        // syntactically valid HeaderMap alone does not establish integrity.
        if !policy::valid_origin_headers(&header, self.public_get) {
            return None;
        }
        Some(header)
    }

    fn matches_header_fields<const N: usize>(&self, header: &ResponseHeader, names: [&str; N]) -> bool {
        let mut stored = [None; N];
        // Keep the first matching value, but validate framing through the end
        // even after every requested field has been found.
        for field in fields(&self.metadata) {
            let Ok((key, value)) = field else {
                return false;
            };
            for (name, slot) in names.iter().zip(stored.iter_mut()) {
                if slot.is_none() && key.eq_ignore_ascii_case(name.as_bytes()) {
                    *slot = Some(value);
                }
            }
        }
        policy::supported_headers(header, self.public_get)
            && names.into_iter().zip(stored).all(|(name, expected)| {
                let mut actual = header.headers.get_all(name).iter();
                let first = actual.next().map(|value| value.as_bytes());
                actual.next().is_none() && first == expected
            })
    }

    pub(super) fn matches_contract(&self, header: &ResponseHeader) -> bool {
        self.matches_header_fields(header, ["cache-control", "date", "age"])
    }

    fn matches_final_transport_contract(&self, header: &ResponseHeader) -> bool {
        let mut dates = header.headers.get_all("date").iter();
        let valid_date = dates.next().is_some_and(|date| {
            date.to_str()
                .ok()
                .and_then(|date| httpdate::parse_http_date(date).ok())
                .is_some()
        }) && dates.next().is_none();
        valid_date && self.matches_header_fields(header, ["cache-control", "age"])
    }
}

fn fields(metadata: &[u8]) -> impl Iterator<Item = Result<(&[u8], &[u8]), ()>> {
    let mut remaining = metadata;
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        let field = (|| {
            let lengths = remaining.get(..6)?;
            let name_len = usize::from(u16::from_be_bytes([lengths[0], lengths[1]]));
            let value_len = u32::from_be_bytes([lengths[2], lengths[3], lengths[4], lengths[5]]) as usize;
            let name_end = 6usize.checked_add(name_len)?;
            let end = name_end.checked_add(value_len)?;
            let name = remaining.get(6..name_end)?;
            let value = remaining.get(name_end..end)?;
            remaining = remaining.get(end..)?;
            Some((name, value))
        })();
        if field.is_none() {
            remaining = &[];
        }
        Some(field.ok_or(()))
    })
}

struct Reader {
    entry: Arc<Entry>,
    _lease: Lease,
}

impl AsRef<[u8]> for Reader {
    fn as_ref(&self) -> &[u8] {
        &self.entry.arena
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self._lease.ledger.readers.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) struct Hit {
    pub(crate) header: ResponseHeader,
    pub(crate) body: Bytes,
    pub(super) entry: Arc<Entry>,
    header_lease: Option<Lease>,
}

pub(super) struct Pending {
    entry: Entry,
    has_declared_length: bool,
    complete: bool,
    pretransport_sealed: bool,
    leader: Option<FillLeader>,
}

impl Pending {
    fn create(
        store: &Store,
        header: &ResponseHeader,
        request_at: Instant,
        max_ttl: Duration,
        certificate: Option<&super::key::HeaderCertificate>,
        public_get: bool,
    ) -> Option<Self> {
        let vary = super::key::VaryCertificate::parse(&header.headers)?;
        if certificate.map_or(!vary.is_empty(), |certificate| !certificate.permits(&vary)) {
            return None;
        }
        let now = Instant::now();
        let freshness = Freshness::from_headers(header, request_at, now, SystemTime::now(), max_ttl, public_get)?;
        freshness.remaining(now)?;
        let mut size = 0usize;
        for (name, value) in &header.headers {
            size = size
                .checked_add(6)?
                .checked_add(name.as_str().len())?
                .checked_add(value.len())?;
        }
        if store.body_cap > MAX_BODY || size > MAX_METADATA || header.headers.contains_key("connection") {
            return None;
        }
        let declared_length = policy::declared_body_length(&header.headers).ok()?;
        let capacity = declared_length.unwrap_or(store.body_cap);
        if capacity > store.body_cap {
            return None;
        }
        let amount = capacity.checked_add(size)?.checked_add(ENTRY_CONTROL)?;
        let lease = Lease::acquire(&store.ledger, amount, true)?;
        let mut arena = Vec::new();
        arena.try_reserve_exact(capacity).ok()?;
        if arena.capacity() != capacity {
            return None;
        }
        let mut metadata = Vec::new();
        metadata.try_reserve_exact(size).ok()?;
        if metadata.capacity() != size {
            return None;
        }
        for (name, value) in &header.headers {
            metadata.extend_from_slice(&u16::try_from(name.as_str().len()).ok()?.to_be_bytes());
            metadata.extend_from_slice(&u32::try_from(value.len()).ok()?.to_be_bytes());
            metadata.extend_from_slice(name.as_str().as_bytes());
            metadata.extend_from_slice(value.as_bytes());
        }
        Some(Self {
            entry: Entry {
                arena,
                metadata,
                freshness,
                public_get,
                vary,
                _lease: lease,
            },
            has_declared_length: declared_length.is_some(),
            complete: false,
            pretransport_sealed: false,
            leader: None,
        })
    }

    /// Compact only after clean completion. Both backing allocations coexist
    /// briefly, so the prospective copy must pass total and pending admission.
    fn compact_body(&mut self) -> Option<()> {
        let old_capacity = self.entry.arena.capacity();
        let len = self.entry.arena.len();
        if len != old_capacity {
            let lease = &mut self.entry._lease;
            let temporary = Lease::acquire(&lease.ledger, len, true)?;
            let mut compact = Vec::new();
            compact.try_reserve_exact(len).ok()?;
            if compact.capacity() != len {
                return None;
            }
            compact.extend_from_slice(&self.entry.arena);
            self.entry.arena = compact;
            lease.refund(old_capacity - len);
            drop(temporary);
        }
        Some(())
    }

    /// Copy only; all backing capacity was admitted before body callbacks started.
    fn push(&mut self, bytes: Option<&Bytes>, eos: bool) -> bool {
        let bytes = bytes.map_or(&[][..], Bytes::as_ref);
        let arena = &mut self.entry.arena;
        let remaining = arena.capacity() - arena.len();
        if self.complete || bytes.len() > remaining || (eos && self.has_declared_length && bytes.len() != remaining) {
            return false;
        }
        // Bounded by the pre-reserved capacity, so this never reallocates.
        arena.extend_from_slice(bytes);
        self.complete = eos;
        true
    }
}

pub(crate) struct RequestState {
    store: Arc<Store>,
    epoch: Arc<Epoch>,
    key: Key,
    max_ttl: Duration,
    intent: Option<Arc<crate::plugins::http::response_cache::ResponseCachePolicy>>,
    key_ready: bool,
    public_get: bool,
    header_certificate: Option<super::key::HeaderCertificate>,
    expected_origin: Option<super::key::OriginStamp>,
    expected_authority: Option<[u8; 32]>,
    actual_authority: Option<[u8; 32]>,
    actual_discovery: Option<super::key::DiscoveryStamp>,
    actual_traffic: Option<super::key::TrafficStamp>,
    actual_tls: Option<super::key::TlsStamp>,
    origin_invalid: bool,
    leader: Option<FillLeader>,
    pending: Option<Pending>,
    // Once decode transfers to the Session, retain its control charge for this context's lifetime.
    delivered_header_lease: Option<Lease>,
    _lease: Lease,
}

fn frame_request_target(
    key: &mut super::key::Builder,
    header: &pingora_http::RequestHeader,
    ctx: &crate::EdgionHttpContext,
    public_get: bool,
) -> Option<()> {
    if public_get {
        // Pingora may preserve a wire target that differs from the logical
        // route or a deferred query rewrite. Partition both representations.
        if !header.raw_path_is_utf8() {
            return None;
        }
        key.frame(header.uri.scheme_str().unwrap_or("").as_bytes())?;
        key.frame(header.raw_path())?;
    }
    // A terminal rewrite and a pending normalization can have identical
    // native and logical paths but send different targets on a cache miss.
    // Never read the transport query here, it may lag a plugin mutation.
    let target = if ctx.uri_finalized || ctx.forward_raw_path() {
        if !header.raw_path_is_utf8() {
            return None;
        }
        header.uri.path()
    } else {
        ctx.wire_path()
    };
    key.frame(if target == ctx.path() { b"" } else { target.as_bytes() })?;
    key.number(u64::from(ctx.query().is_some()))?;
    key.frame(header.method.as_str().as_bytes())?;
    key.frame(ctx.path().as_bytes())?;
    key.frame(ctx.query().unwrap_or("").as_bytes())
}

impl RequestState {
    pub(super) async fn bind(
        &mut self,
        session: &mut pingora_proxy::Session,
        ctx: &mut crate::EdgionHttpContext,
    ) -> Option<()> {
        use super::key::{Builder, Exclusions, OriginStamp, TlsResult, WORK_LIMIT};
        use crate::backends::discovery::get_service_discovery_coordinator;
        use crate::plugins::runtime::PingoraSessionAdapter;
        // C0 external fixtures construct a bound state directly. Production
        // intents reach this one tail binding only after successful plugins.
        if self.key_ready {
            return Some(());
        }
        let policy = self.intent.as_ref()?;
        let public_get = policy.share_public_get && session.req_header().method == http::Method::GET;
        let headers = &session.req_header().headers;
        let eligible = if public_get {
            ctx.public_cache_anonymous_get() && super::public_get_headers_eligible(headers)
        } else {
            super::policy::request_is_eligible(headers)
        };
        if !eligible {
            return None;
        }
        if !self.epoch.active.load(Ordering::Acquire) || self.origin_invalid {
            return None;
        }
        let _work = Lease::acquire(&self.store.ledger, WORK_LIMIT, false)?;
        let epoch_id = ctx.listener_publication()?.cache_epoch.id;
        if epoch_id == 0 || !ctx.plugin_scope()?.scope.available {
            return None;
        }
        // The key and cache-safety checks below cover only the leaf's plugins.
        // A delegated chain's ancestor plugins (for example a parent's auth)
        // are not yet part of them, so delegated requests are never cached.
        if ctx.delegated.is_some() {
            return None;
        }
        let route = Arc::clone(ctx.route_unit.as_ref()?);
        if route.backends.len() != 1 {
            return None;
        }
        let backend = &route.backends[0];
        if backend.weight.unwrap_or(1) <= 0 || backend.filters.as_ref().is_some_and(|filters| !filters.is_empty()) {
            return None;
        }
        let service = backend.permitted_service()?;
        let generation = get_service_discovery_coordinator().load_generation();
        let available = generation.available(service.key())?;
        if available
            .raw
            .service
            .spec
            .as_ref()
            .is_some_and(|spec| spec.type_.as_deref() == Some("ExternalName"))
        {
            return None;
        }
        let section = available.resolve_section(service.section()).ok()?;
        if section.ready_slots.is_empty() {
            return None;
        }
        let discovery = super::key::discovery_stamp(service, available, &section)?;
        let (tls_lookup, tls) = crate::backends::policy::query_backend_tls_policy_for_service_report(service);
        if tls.discovery != Some(discovery) || tls_lookup.is_invalid() {
            return None;
        }
        let traffic_snapshot = crate::backends::policy::get_backend_traffic_policy_store().snapshot();
        let effective = traffic_snapshot.get_effective(service.policy_target());
        if !crate::backends::policy::ancestor_admitted(
            &tls_lookup,
            effective.as_deref(),
            ctx.gateway_info.as_deref().map(|gateway| gateway.gateway_key()),
        ) {
            return None;
        }
        let traffic = super::key::traffic_stamp(traffic_snapshot.generation(), effective.as_deref())?;
        let authority = if let Some(compiled) = effective.as_ref().and_then(|policy| policy.upstream_authority.as_ref())
        {
            if !super::key::authority_is_eligible(compiled) {
                return None;
            }
            let adapter = PingoraSessionAdapter::new(session, ctx);
            Some(crate::backends::policy::backend_traffic::authority::render_authority(compiled, &adapter).ok()?)
        } else {
            None
        };
        let expected_authority = super::key::authority_stamp(authority.as_deref())?;
        let global = ctx.resolved_global_plugins();
        let gateway = ctx.resolved_gateway_plugins();
        let refs = ctx.resolved_route_ext_refs();
        if route.plugin_runtime.ext_ref_keys().len() != refs.as_ref().map_or(0, |refs| refs.len()) {
            return None;
        }
        let mut key = Builder::new();
        key.number(u64::from(public_get))?;
        // Conditional entries on the same rule can select different freshness limits.
        key.number(u64::try_from(policy.max_ttl.as_millis()).ok()?)?;
        if public_get {
            let listener = ctx.listener_publication()?.index.listener_key.as_ref()?;
            let gateway = ctx.gateway_info.as_ref()?;
            key.frame(listener.as_ref().as_bytes())?;
            key.frame(gateway.gateway_key().as_bytes())?;
            key.frame(gateway.listener_name.as_deref()?.as_bytes())?;
        }
        key.number(u64::from(authority.is_some()))?;
        if let Some(authority) = authority.as_ref() {
            key.frame(authority.as_bytes())?;
        }
        key.number(epoch_id)?;
        key.frame(route.resource_key.as_bytes())?;
        key.number(u64::try_from(route.matched_info.rule_id).ok()?)?;
        for group in [global.as_deref(), gateway.as_deref()] {
            key.number(group.map_or(0, |group| group.len()) as u64)?;
            for runtime in group.into_iter().flatten() {
                if !runtime.permits_cache_request(&session.req_header().headers, public_get) {
                    return None;
                }
                key.number(runtime.cache_identity())?;
            }
        }
        if !route
            .plugin_runtime
            .permits_cache_request(&session.req_header().headers, public_get)
        {
            return None;
        }
        key.number(route.plugin_runtime.cache_identity())?;
        key.number(refs.as_ref().map_or(0, |refs| refs.len()) as u64)?;
        for runtime in refs.as_deref().into_iter().flatten() {
            let runtime = runtime.as_ref()?;
            if !runtime.permits_cache_request(&session.req_header().headers, public_get) {
                return None;
            }
            key.number(runtime.cache_identity())?;
        }
        if !session.as_downstream_mut().is_body_done() {
            return None;
        }
        let header = session.req_header();
        frame_request_target(&mut key, header, ctx, public_get)?;
        let mut hosts = header.headers.get_all("host").iter();
        let host = hosts.next();
        if hosts.next().is_some() {
            return None;
        }
        if let Some(host) = host {
            if host.len() > super::key::MATERIAL_LIMIT || host.to_str().ok()?.parse::<http::uri::Authority>().is_err() {
                return None;
            }
        }
        key.frame(host.map_or(b"".as_slice(), |host| host.as_bytes()))?;
        key.frame(
            header
                .uri
                .authority()
                .map_or("", |authority| authority.as_str())
                .as_bytes(),
        )?;
        let header_certificate = if public_get {
            super::key::HeaderCertificate::default()
        } else {
            key.frame(ctx.request_info.remote_ip.as_bytes())?;
            key.frame(ctx.request_info.downstream_peer_ip.as_bytes())?;
            key.frame(ctx.request_info.x_forwarded_for.as_deref().unwrap_or("").as_bytes())?;
            key.frame(ctx.egc.remote_ip_header.as_str().as_bytes())?;
            key.headers(
                &header.headers,
                &ctx.request_info.trace_id,
                edgion_common::test_mode::is_integration_testing_mode(),
            )?
        };
        // The bounded header-name owner lives in its already admitted Box,
        // never in an ordinary request's suspended async future.
        self.header_certificate = Some(header_certificate);
        match header.method.as_str() {
            "GET" => {
                if ctx.request_info.body_declared != Some(false)
                    || ctx.request_body.cached_len().ok().flatten().unwrap_or(0) != 0
                {
                    return None;
                }
                key.frame(b"bodyless")?;
            }
            "POST" if policy.graphql_queries => {
                let proof = *ctx.response_cache_graphql_proof.get()?;
                if proof.operation != edgion_resources::graphql_request::GraphqlOperationType::Query
                    || ctx.request_body.generation() != Some(proof.generation)
                    || ctx.request_body.cached_len().ok()?? > 65536
                {
                    return None;
                }
                // A cache key is optional. Stop waiting for its digest at the
                // request deadline and leave request expiry to the proxy.
                let scan = crate::request_body::scan_before_deadline(
                    ctx.request_deadline_with_error(),
                    ctx.request_body.sha256_scan(65536),
                )
                .await
                .ok()?
                .ok()?;
                if ctx.request_body.generation() != Some(proof.generation) {
                    return None;
                }
                key.number(scan.bytes_scanned)?;
                key.frame(&scan.value)?;
                key.frame(&proof.name_digest)?;
            }
            _ => return None,
        }
        key.frame(service.namespace().as_bytes())?;
        key.frame(service.name().as_bytes())?;
        key.frame(&discovery.service)?;
        key.frame(&discovery.section)?;
        key.frame(&discovery.fingerprint)?;
        key.number(discovery.membership)?;
        key.number(traffic.generation)?;
        key.number(u64::from(traffic.result.is_some()))?;
        if let Some(result) = traffic.result {
            key.frame(&result)?;
        }
        key.number(tls.generation)?;
        match tls.result {
            TlsResult::Absent => key.frame(b"absent")?,
            TlsResult::Invalid => return None,
            TlsResult::Effective(profile) => {
                key.frame(b"effective")?;
                key.frame(&profile)?;
            }
        }
        if public_get || !policy.vary.is_empty() {
            let exclusions = Exclusions::parse(
                &session.req_header().headers,
                &ctx.request_info.trace_id,
                edgion_common::test_mode::is_integration_testing_mode(),
            )?;
            for source in &policy.vary {
                let edgion_resources::common::KeyGet::Header { name } = source else {
                    return None;
                };
                if exclusions.contains(name)
                    || (public_get && (name == "x-forwarded-for" || name == ctx.egc.remote_ip_header.as_str()))
                {
                    return None;
                }
                key.frame(name.as_bytes())?;
                self.header_certificate.as_mut()?.add(name)?;
                let headers = &session.req_header().headers;
                if public_get {
                    key.header_values(headers.get_all(name))?;
                } else {
                    // All present raw values were already hashed by Builder::headers.
                    let value = headers.get(name).and_then(|value| value.to_str().ok());
                    key.number(u64::from(value.is_some()))?;
                    key.frame(value.unwrap_or("").as_bytes())?;
                }
            }
        }
        self.key = key.finish();
        self.public_get = public_get;
        self.expected_origin = Some(OriginStamp {
            discovery,
            traffic,
            tls,
        });
        self.expected_authority = Some(expected_authority);
        self.key_ready = true;
        Some(())
    }

    fn origin_matches(&self) -> bool {
        if self.intent.is_none() {
            return true;
        }
        !self.origin_invalid
            && self.expected_authority.is_some()
            && self.actual_authority == self.expected_authority
            && self.expected_origin.is_some_and(|expected| {
                self.actual_discovery == Some(expected.discovery)
                    && self.actual_traffic == Some(expected.traffic)
                    && self.actual_tls == Some(expected.tls)
            })
    }

    pub(crate) fn observe_authority(&mut self, result: Result<Option<&str>, ()>) {
        let stamp = result.ok().and_then(super::key::authority_stamp);
        if stamp.is_none()
            || self.actual_authority.is_some_and(|old| Some(old) != stamp)
            || self.expected_authority.is_some_and(|expected| Some(expected) != stamp)
        {
            self.origin_invalid = true;
            self.abandon();
        }
        self.actual_authority = stamp;
    }

    pub(super) fn record_discovery(&mut self, stamp: Option<super::key::DiscoveryStamp>) {
        if stamp.is_none()
            || self.actual_discovery.is_some_and(|old| Some(old) != stamp)
            || self
                .expected_origin
                .is_some_and(|expected| Some(expected.discovery) != stamp)
        {
            self.origin_invalid = true;
            self.abandon();
        }
        self.actual_discovery = stamp;
    }

    pub(super) fn record_traffic(&mut self, stamp: Option<super::key::TrafficStamp>) {
        if stamp.is_none()
            || self.actual_traffic.is_some_and(|old| Some(old) != stamp)
            || self
                .expected_origin
                .is_some_and(|expected| Some(expected.traffic) != stamp)
        {
            self.origin_invalid = true;
            self.abandon();
        }
        self.actual_traffic = stamp;
    }

    pub(super) fn record_tls(&mut self, stamp: super::key::TlsStamp) {
        if self.actual_tls.is_some_and(|old| old != stamp)
            || self.expected_origin.is_some_and(|expected| expected.tls != stamp)
        {
            self.origin_invalid = true;
            self.abandon();
        }
        self.actual_tls = Some(stamp);
    }

    pub(super) fn lookup(&self) -> Option<Hit> {
        self.key_ready
            .then(|| self.store.lookup(&self.key, &self.epoch))
            .flatten()
    }

    pub(super) fn lookup_or_register(&mut self) -> CacheLookup {
        if !self.key_ready || self.leader.is_some() {
            return CacheLookup::Origin;
        }
        let mut index = self.store.index.lock();
        if !self.epoch.active.load(Ordering::Acquire) {
            return CacheLookup::Origin;
        }
        if let Some(entry) = index.fresh_entry(&self.key) {
            drop(index);
            return self
                .store
                .read_hit(&self.key, entry)
                .map_or(CacheLookup::Origin, CacheLookup::Hit);
        }

        let fills = &mut index.fills;
        if let Some(registration) = fills.by_key.get(&self.key) {
            let fill = &registration.0;
            let Some(lease) = Lease::acquire(&self.store.ledger, WAITER_CONTROL, true) else {
                return CacheLookup::Origin;
            };
            if !reserve(&fill.waiters, 1, MAX_FILL_WAITERS) {
                return CacheLookup::Origin;
            }
            return CacheLookup::Wait(FillWaiter {
                fill: Arc::clone(fill),
                _lease: lease,
            });
        }
        let Some(lease) = Lease::acquire(&self.store.ledger, FILL_CONTROL, true) else {
            return CacheLookup::Origin;
        };
        if fills.tree_control.is_none() {
            let Some(control) = Lease::acquire(&self.store.ledger, INDEX_DRAIN_CONTROL, true) else {
                return CacheLookup::Origin;
            };
            fills.tree_control = Some(control);
        }
        let fill = Arc::new(Fill {
            done: Semaphore::new(0),
            waiters: AtomicUsize::new(0),
            _lease: lease,
        });
        fills.by_key.insert(self.key, Registration(Arc::clone(&fill)));
        self.leader = Some(FillLeader {
            store: Arc::clone(&self.store),
            key: self.key,
            fill,
        });
        CacheLookup::Origin
    }

    pub(super) fn capture(&mut self, header: &ResponseHeader, request_at: Instant) {
        self.pending = None;
        if self.key_ready && self.origin_matches() && self.epoch.active.load(Ordering::Acquire) {
            self.pending = Pending::create(
                &self.store,
                header,
                request_at,
                self.max_ttl,
                self.header_certificate.as_ref(),
                self.public_get,
            );
        }
        let leader = self.leader.take();
        if let Some(pending) = self.pending.as_mut() {
            pending.leader = leader;
        }
    }

    pub(super) fn push(&mut self, bytes: Option<&Bytes>, eos: bool) {
        if self.pending.as_mut().is_some_and(|pending| !pending.push(bytes, eos)) {
            self.pending = None;
        }
    }

    pub(super) fn abandon(&mut self) {
        self.pending = None;
        self.leader = None;
    }

    fn permitted_vary(&self, header: &ResponseHeader) -> bool {
        super::key::VaryCertificate::parse(&header.headers).is_some_and(|vary| {
            self.header_certificate
                .as_ref()
                .map_or(vary.is_empty(), |certificate| certificate.permits(&vary))
        })
    }

    pub(super) fn retain_header_charge(&mut self, hit: &mut Hit) {
        if !hit.entry.matches_contract(&hit.header) || !self.permitted_vary(&hit.header) {
            self.store.remove_if_current(&self.key, &hit.entry);
        }
        self.delivered_header_lease = hit.header_lease.take();
    }

    pub(super) fn seal_pending_headers(&mut self, chosen_header: &ResponseHeader) -> bool {
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        pending.pretransport_sealed = false;
        if !pending.entry.matches_contract(chosen_header) || !self.permitted_vary(chosen_header) {
            self.abandon();
            return false;
        }
        if let Some(pending) = self.pending.as_mut() {
            pending.pretransport_sealed = true;
            true
        } else {
            false
        }
    }

    pub(super) fn prepare_publication(&mut self, final_header: Option<&ResponseHeader>) -> bool {
        if self.pending.as_ref().is_none_or(|pending| {
            !pending.complete
                || !pending.pretransport_sealed
                || final_header.is_none_or(|header| {
                    !pending.entry.matches_final_transport_contract(header) || !self.permitted_vary(header)
                })
        }) || !self.origin_matches()
            || !self.epoch.active.load(Ordering::Acquire)
        {
            self.abandon();
            return false;
        }
        true
    }

    pub(super) fn take_pending(&mut self) -> Option<Pending> {
        self.pending.take()
    }

    pub(super) fn publish_pending(&mut self, mut pending: Pending) {
        if !pending.complete
            || !self.epoch.active.load(Ordering::Acquire)
            || pending.entry.freshness.remaining(Instant::now()).is_none()
            || pending.compact_body().is_none()
        {
            return;
        }
        let mut index = self.store.index.lock();
        if self.epoch.active.load(Ordering::Acquire)
            && pending.entry.freshness.remaining(Instant::now()).is_some()
            && index.insert(self.key, pending.entry, self.store.visible_limit)
        {
            // A bypassed request can publish before the registered leader.
            let registration = index.fills.take(&self.key);
            drop(index);
            drop(registration);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/response_cache/storage_test.rs"]
mod tests;
