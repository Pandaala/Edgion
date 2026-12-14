//! EdgionConfigData gateway store and ConfHandler
//!
//! ArcSwap-backed store with pre-indexed typed maps for zero-clone lookups.
//!
//! At conf change time (low frequency):
//!   ConfHandler receives `Arc<EdgionConfigData>` → builds a new Snapshot
//!   (raw + the compiled IpList index + region-table proofs) and swaps it atomically.
//!
//! At request time (high frequency):
//!   IpList consumers load a precompiled matcher. Selector and RegionRoute
//!   consumers load the raw entry and type-guard `ConfigEntry` dynamically;
//!   RegionRoute reads its matching validation proof in that same snapshot.

use super::super::conditions::ip_refs::IpListReadKey;
#[cfg(feature = "wasm")]
use crate::plugins::http::wasm::vm_manager::artifacts::{self, Slot};
use arc_swap::ArcSwap;
use edgion_resources::diagnostic::IpListUnavailable;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::LazyLock;

use edgion_algo::matcher::radix_ip::IpRadixMatcher;
use edgion_common::conf_sync::traits::ConfHandler;
use edgion_resources::resources::edgion_config_data::{ConfigEntry, EdgionConfigData, RegionTableValidation};

static GLOBAL_EDGION_CONFIG_DATA_STORE: LazyLock<EdgionConfigDataStore> = LazyLock::new(EdgionConfigDataStore::new);

pub fn get_global_edgion_config_data_store() -> &'static EdgionConfigDataStore {
    &GLOBAL_EDGION_CONFIG_DATA_STORE
}

pub(crate) fn capture_global_edgion_config_data_snapshot() -> EdgionConfigDataSnapshot {
    GLOBAL_EDGION_CONFIG_DATA_STORE.capture_snapshot()
}

pub fn create_edgion_config_data_handler() -> Box<dyn ConfHandler<EdgionConfigData> + Send + Sync> {
    Box::new(get_global_edgion_config_data_store())
}

/// Count EdgionConfigData entries in the global store.
pub fn count_edgion_config_data() -> usize {
    GLOBAL_EDGION_CONFIG_DATA_STORE.count()
}

/// Raw EdgionConfigData map. Key: "namespace/name" (e.g. "edgion-default/region-override").
type RawMap = HashMap<String, Arc<EdgionConfigData>>;

/// Typed index for `IpList` EdgionConfigData resources, keyed "namespace/name".
/// Each `IpList`'s groups are pre-compiled into one `IpRadixMatcher` at conf-change
/// time so the request path never rebuilds. A disabled (`spec.enable=false`) or
/// uncompilable IpList produces NO entry (treated as a missing reference).
type IpListMatcherMap = HashMap<String, Arc<IpRadixMatcher>>;

/// Typed indexes bundled with the raw map so they can be swapped atomically.
///
/// `IpList` needs a precompiled matcher. RegionRoute needs only a compact proof,
/// not a duplicate table. Selector uses the raw snapshot. Controller-expanded
/// variants need no Gateway index.
#[derive(Clone)]
struct TypedIndexes {
    #[cfg(feature = "wasm")]
    artifacts: HashMap<String, Arc<Slot>>,
    ip_list: IpListMatcherMap,
    /// Validation proof only; region data stays in the matching raw resource.
    region_tables: HashMap<String, RegionTableValidation>,
}

/// Atomic view of the store: raw map + derived typed indexes published together.
/// Holding raw and indexes in a single ArcSwap guarantees readers never observe a
/// new-indexes / old-raw (or vice versa) tear during a conf change.
struct Snapshot {
    raw: RawMap,
    indexes: TypedIndexes,
}

/// One owned, immutable EdgionConfigData generation for a complete authorization
/// decision. Raw Selector reads and every referenced matcher borrow must come from
/// this handle so a concurrent publication cannot tear the decision across epochs.
pub(crate) struct EdgionConfigDataSnapshot {
    inner: Arc<Snapshot>,
}

impl EdgionConfigDataSnapshot {
    /// Resolve one verified slot against the raw target and matcher from this generation.
    pub(crate) fn ip_list(&self, key: &IpListReadKey) -> Result<&IpRadixMatcher, IpListUnavailable> {
        use edgion_resources::resources::edgion_config_data::ConfigDataVisibility;
        use edgion_resources::resources::edgion_plugins::ip_reference_set::IpReadScope;

        if key.scope == IpReadScope::Denied {
            return Err(IpListUnavailable::Forbidden);
        }
        let (namespace, name) = key.key.split_once('/').ok_or(IpListUnavailable::Invalid)?;
        let data = self.get_raw_by_key(&key.key).ok_or(IpListUnavailable::Missing)?;
        if data.metadata.name.as_deref() != Some(name) || data.metadata.namespace.as_deref() != Some(namespace) {
            return Err(IpListUnavailable::Invalid);
        }
        if key.scope == IpReadScope::ClusterOnly && data.spec.visibility != ConfigDataVisibility::Cluster {
            return Err(IpListUnavailable::Forbidden);
        }
        if !matches!(data.spec.data, ConfigEntry::IpList(_)) {
            return Err(IpListUnavailable::WrongType);
        }
        if !data.spec.enable {
            return Err(IpListUnavailable::Disabled);
        }
        self.inner
            .indexes
            .ip_list
            .get(&key.key)
            .map(Arc::as_ref)
            .ok_or(IpListUnavailable::Invalid)
    }
    pub(crate) fn ip_list_matches(
        &self,
        key: &IpListReadKey,
        ip: Option<std::net::IpAddr>,
    ) -> Result<bool, IpListUnavailable> {
        self.ip_list(key)
            .map(|matcher| ip.is_some_and(|ip| matcher.contains(&ip)))
    }
    pub(crate) fn profile_index(
        &self,
        key: &str,
        default: &str,
        names: &HashMap<String, usize>,
    ) -> super::super::conditions::ip_refs::ProfileSelection {
        use super::super::conditions::ip_refs::ProfileSelection;
        match self.get_raw_by_key(key) {
            Some(data) if data.spec.enable => match &data.spec.data {
                ConfigEntry::Selector(selector) => names
                    .get(selector.active.as_deref().unwrap_or(default))
                    .copied()
                    .map(ProfileSelection::Selected)
                    .unwrap_or(ProfileSelection::UnknownProfile),
                _ => ProfileSelection::WrongType,
            },
            _ => ProfileSelection::Unavailable,
        }
    }
    #[cfg(feature = "wasm")]
    pub(crate) fn artifact(&self, key: &str) -> Option<&Arc<Slot>> {
        self.inner.indexes.artifacts.get(key)
    }
    pub(crate) fn get_raw_by_key(&self, key: &str) -> Option<&EdgionConfigData> {
        self.inner.raw.get(key).map(Arc::as_ref)
    }
}

pub struct EdgionConfigDataStore {
    /// Single ArcSwap holding the raw EdgionConfigData map together with all typed
    /// indexes derived from it. Writes (`replace_all` / `update`) build a fresh
    /// `Snapshot` and publish it with one store; readers always see a self-consistent
    /// view.
    ///
    /// Writer invariant: ConfHandler is driven by the single gRPC conf-sync task,
    /// so the load-clone-store RMW in `update` is race-free in practice. Adding a
    /// second writer would require external synchronization.
    writer: parking_lot::Mutex<()>,
    snapshot: ArcSwap<Snapshot>,
}

impl Default for EdgionConfigDataStore {
    fn default() -> Self {
        Self::new()
    }
}

impl EdgionConfigDataStore {
    pub fn new() -> Self {
        Self {
            writer: parking_lot::Mutex::new(()),
            snapshot: ArcSwap::from_pointee(Snapshot {
                raw: HashMap::new(),
                indexes: TypedIndexes {
                    #[cfg(feature = "wasm")]
                    artifacts: HashMap::new(),
                    ip_list: HashMap::new(),
                    region_tables: HashMap::new(),
                },
            }),
        }
    }

    // ── Audit / stats ───────────────────────────────────────────────────────

    /// Number of EdgionConfigData entries currently in the store.
    pub fn count(&self) -> usize {
        self.snapshot.load().raw.len()
    }

    /// Keys currently in the store (snapshot copy).
    #[allow(dead_code)] // Consumed by validator/sample-diagnostics; allow until then.
    pub fn keys(&self) -> Vec<String> {
        self.snapshot.load().raw.keys().cloned().collect()
    }

    // ── Typed getters (zero-clone, returns Arc) ─────────────────────────────

    /// Capture one immutable raw-plus-index generation. Authorization consumers
    /// retain this handle until every live reference in the decision resolves.
    pub(crate) fn capture_snapshot(&self) -> EdgionConfigDataSnapshot {
        EdgionConfigDataSnapshot {
            inner: self.snapshot.load_full(),
        }
    }

    /// Look up a raw `EdgionConfigData` entry by "namespace/name" key.
    /// Used by live Selector consumers; RegionRoute uses the paired proof getter.
    pub fn get_raw_by_key(&self, key: &str) -> Option<Arc<EdgionConfigData>> {
        let snap = self.snapshot.load();
        snap.raw.get(key).cloned()
    }

    /// Read an overlay and its validation proof from exactly one generation.
    /// A missing proof for a present `regions` table means that table is invalid.
    pub fn get_region_route_by_key(&self, key: &str) -> Option<(Arc<EdgionConfigData>, Option<RegionTableValidation>)> {
        let snap = self.snapshot.load();
        snap.raw
            .get(key)
            .map(|raw| (Arc::clone(raw), snap.indexes.region_tables.get(key).copied()))
    }

    fn validate_region_table(data: &EdgionConfigData) -> Option<RegionTableValidation> {
        if !data.spec.enable {
            return None;
        }
        let ConfigEntry::ClusterRegionSetting(overlay) = &data.spec.data else {
            return None;
        };
        overlay.validation_proof().ok()
    }

    // ── Index rebuild ───────────────────────────────────────────────────────

    /// Build all typed indexes from a raw map during a full-set publication.
    fn build_indexes(raw: &RawMap) -> TypedIndexes {
        let mut ip_list = IpListMatcherMap::new();
        let mut region_tables = HashMap::new();

        for (key, ed) in raw {
            match &ed.spec.data {
                ConfigEntry::WasmArtifact(_) | ConfigEntry::Unsupported => {}
                ConfigEntry::KeyList(_) => {
                    // No typed index — no request-time consumer.
                }
                ConfigEntry::IpList(_) => {
                    if let Some(matcher) = Self::compile_ip_list(key, ed.as_ref()) {
                        ip_list.insert(key.clone(), matcher);
                    }
                }
                ConfigEntry::RequestAccessUrlAllowList(_) => {
                    // RequestAccessPolicy URL data is expanded by the Controller.
                    // No Gateway request-time index is built for this variant.
                }
                ConfigEntry::Selector(_) => {
                    // Active-profile selector. Not indexed — the GlobalConnectionIpRestriction
                    // plugin reads it via `get_raw_by_key` and type-guards inline.
                }
                ConfigEntry::ClusterRegionSetting(_) => {
                    if let Some(proof) = Self::validate_region_table(ed) {
                        region_tables.insert(key.clone(), proof);
                    }
                }
                ConfigEntry::Misc(_) => {
                    // Misc is an opaque escape hatch; no typed index is built for it.
                }
                ConfigEntry::ProxyProtocolTrust(_) => {
                    // Resolved by the Controller into GatewaySpec; the Gateway
                    // never builds a second EdgionConfigData runtime index.
                }
                ConfigEntry::WafRuleBundle(_) => {
                    // The Controller embeds the pinned source in EdgionPlugins;
                    // the Gateway compiles it with the complete WAF generation.
                }
                ConfigEntry::WafPolicy(_) => {
                    // The Controller resolves the selected policy into EdgionPlugins.
                }
            }
        }

        TypedIndexes {
            #[cfg(feature = "wasm")]
            artifacts: HashMap::new(),
            ip_list,
            region_tables,
        }
    }

    /// Compare the wire-visible value of two resources. Object field ordering is
    /// intentionally ignored; a serialization failure conservatively means changed.
    fn raw_semantically_equal(left: &Arc<EdgionConfigData>, right: &Arc<EdgionConfigData>) -> bool {
        if Arc::ptr_eq(left, right) {
            return true;
        }
        match (
            serde_json::to_value(left.as_ref()),
            serde_json::to_value(right.as_ref()),
        ) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
    }

    /// Whether two IpList resources have identical matcher inputs. Descriptions
    /// and envelope fields other than `enable` are not consumed by the compiler.
    fn ip_list_compiled_inputs_equal(left: &EdgionConfigData, right: &EdgionConfigData) -> bool {
        let (ConfigEntry::IpList(left_data), ConfigEntry::IpList(right_data)) = (&left.spec.data, &right.spec.data)
        else {
            return false;
        };
        left.spec.enable == right.spec.enable
            && left_data.items.len() == right_data.items.len()
            && left_data
                .items
                .iter()
                .zip(&right_data.items)
                .all(|(left, right)| left.name == right.name && left.cidrs == right.cidrs)
    }

    fn compile_ip_list(key: &str, ed: &EdgionConfigData) -> Option<Arc<IpRadixMatcher>> {
        use edgion_resources::matcher::ip_cidr_helpers::build_grouped_matcher_partial;

        let ConfigEntry::IpList(data) = &ed.spec.data else {
            return None;
        };
        if !ed.spec.enable {
            return None;
        }
        let (matcher, entry_errors) = build_grouped_matcher_partial(&data.items);
        for error in &entry_errors {
            tracing::warn!(
                component = "edgion_config_data_store",
                key = %key,
                entry = %error,
                "IpList entry skipped (partial-good); valid entries kept",
            );
        }
        Some(Arc::new(matcher))
    }

    fn apply_changed_entry(
        raw: &mut RawMap,
        indexes: &mut TypedIndexes,
        key: String,
        value: Arc<EdgionConfigData>,
        allow_typed_reuse: bool,
    ) {
        #[cfg(feature = "wasm")]
        Self::reconcile(&mut indexes.artifacts, &key, &value, allow_typed_reuse);
        let previous = raw.insert(key.clone(), Arc::clone(&value));
        let previous_ip_list = indexes.ip_list.remove(&key);
        indexes.region_tables.remove(&key);

        match &value.spec.data {
            ConfigEntry::IpList(_) => {
                let reusable = allow_typed_reuse
                    && previous
                        .as_ref()
                        .is_some_and(|previous| Self::ip_list_compiled_inputs_equal(previous.as_ref(), value.as_ref()));
                if reusable {
                    if let Some(matcher) = previous_ip_list {
                        indexes.ip_list.insert(key, matcher);
                        return;
                    }
                }
                if let Some(matcher) = Self::compile_ip_list(&key, value.as_ref()) {
                    indexes.ip_list.insert(key, matcher);
                }
            }
            ConfigEntry::ClusterRegionSetting(_) => {
                if let Some(proof) = Self::validate_region_table(&value) {
                    indexes.region_tables.insert(key, proof);
                }
            }
            ConfigEntry::KeyList(_)
            | ConfigEntry::RequestAccessUrlAllowList(_)
            | ConfigEntry::Selector(_)
            | ConfigEntry::Misc(_)
            | ConfigEntry::ProxyProtocolTrust(_)
            | ConfigEntry::WafRuleBundle(_)
            | ConfigEntry::WafPolicy(_)
            | ConfigEntry::WasmArtifact(_)
            | ConfigEntry::Unsupported => {}
        }
    }

    /// Apply one compressed change batch while preserving add/update generation
    /// semantics. Returns `None` when the batch has no wire-visible effect.
    fn build_incremental_snapshot(
        current: &Snapshot,
        add: &RawMap,
        update: &RawMap,
        remove: &HashSet<String>,
    ) -> Option<Arc<Snapshot>> {
        let mut raw = current.raw.clone();
        let mut indexes = TypedIndexes {
            #[cfg(feature = "wasm")]
            artifacts: current.indexes.artifacts.clone(),
            ip_list: current.indexes.ip_list.clone(),
            region_tables: current.indexes.region_tables.clone(),
        };
        let mut changed = false;

        for key in remove {
            changed |= raw.remove(key).is_some();
            #[cfg(feature = "wasm")]
            indexes.artifacts.remove(key);
            indexes.ip_list.remove(key);
            indexes.region_tables.remove(key);
        }

        // Add wins over update for a defensive conflicting batch. A compressed
        // delete-then-create is represented as add-only and must never reuse the
        // deleted generation's typed value, even when its content is identical.
        for (key, value) in update {
            if add.contains_key(key) {
                continue;
            }
            if raw
                .get(key)
                .is_some_and(|previous| Self::raw_semantically_equal(previous, value))
            {
                continue;
            }
            Self::apply_changed_entry(&mut raw, &mut indexes, key.clone(), Arc::clone(value), true);
            changed = true;
        }
        for (key, value) in add {
            Self::apply_changed_entry(&mut raw, &mut indexes, key.clone(), Arc::clone(value), false);
            changed = true;
        }

        changed.then(|| Arc::new(Snapshot { raw, indexes }))
    }

    /// Insert or overwrite a single [`EdgionConfigData`] entry in the store.
    ///
    /// This method is only available in `#[cfg(test)]` builds. It uses an **atomic**
    /// `rcu` (compare-and-swap with retry) rather than a plain load-store, so concurrent
    /// inserts from parallel test threads — including tests in *other* files sharing the
    /// process-global store — accumulate instead of clobbering each other (no lost update).
    /// Tests must still use unique keys to avoid overwriting each other's intended values.
    #[cfg(test)]
    pub fn insert_raw_for_test(&self, key: impl Into<String>, data: Arc<EdgionConfigData>) {
        let key = key.into();
        self.snapshot.rcu(|cur| {
            let update = [(key.clone(), Arc::clone(&data))].into_iter().collect();
            Self::build_incremental_snapshot(cur, &HashMap::new(), &update, &HashSet::new())
                .unwrap_or_else(|| Arc::clone(cur))
        });
    }

    #[cfg(feature = "wasm")]
    fn reconcile(map: &mut HashMap<String, Arc<Slot>>, key: &str, value: &EdgionConfigData, reuse: bool) {
        let previous = map.remove(key);
        if !matches!(value.spec.data, ConfigEntry::WasmArtifact(_)) {
            return;
        }
        let ns = value.metadata.namespace.as_deref().unwrap_or("default");
        if key != format!("{ns}/{}", value.metadata.name.as_deref().unwrap_or("")) {
            return;
        }
        if let Some(slot) = Slot::reconcile(value, previous.as_ref().filter(|_| reuse)) {
            map.insert(key.to_owned(), slot);
        }
    }
    #[cfg(feature = "wasm")]
    fn signal(&self, previous: &Snapshot) {
        let next = self.snapshot.load_full();
        let new = &next.indexes.artifacts;
        for (key, old) in &previous.indexes.artifacts {
            if new.get(key).is_none_or(|v| !Arc::ptr_eq(v, old)) {
                old.cancel();
                if !new.contains_key(key) {
                    artifacts::notify(key)
                }
            }
        }
        for (key, slot) in new {
            if previous
                .indexes
                .artifacts
                .get(key)
                .is_none_or(|v| !Arc::ptr_eq(v, slot))
                || previous.raw[key].spec.visibility != next.raw[key].spec.visibility
            {
                slot.start(key, next.raw[key].clone());
                artifacts::notify(key)
            }
        }
    }
    #[cfg(feature = "wasm")]
    pub(crate) fn refresh_artifacts(&self) {
        let _guard = self.writer.lock();
        let previous = self.snapshot.load_full();
        // Missing or invalid inherited TLS material can leave no eligible
        // slot. A repaired global default must also wake those descriptors.
        let mut indexes = previous.indexes.clone();
        for (key, raw) in &previous.raw {
            if matches!(&raw.spec.data, ConfigEntry::WasmArtifact(a) if a.source.url.is_some() || a.source.url_secret_ref.is_some())
            {
                Self::reconcile(&mut indexes.artifacts, key, raw, true);
            }
        }
        self.snapshot.store(Arc::new(Snapshot {
            raw: previous.raw.clone(),
            indexes,
        }));
        self.signal(&previous);
    }
    fn replace_all(&self, data: RawMap) {
        let _guard = self.writer.lock();
        let indexes = Self::build_indexes(&data);
        #[cfg(feature = "wasm")]
        let previous = self.snapshot.load_full();
        #[cfg(feature = "wasm")]
        let indexes = {
            let mut indexes = indexes;
            for (key, value) in &data {
                if let Some(old) = previous.indexes.artifacts.get(key).filter(|_| {
                    value.metadata.uid.is_some() || previous.raw.get(key).is_some_and(|v| Arc::ptr_eq(v, value))
                }) {
                    indexes.artifacts.insert(key.clone(), old.clone());
                }
                Self::reconcile(&mut indexes.artifacts, key, value, true);
            }
            indexes
        };
        self.snapshot.store(Arc::new(Snapshot { raw: data, indexes }));
        #[cfg(feature = "wasm")]
        self.signal(&previous);
    }

    fn update(&self, add: RawMap, update: RawMap, remove: &HashSet<String>) {
        let _guard = self.writer.lock();
        #[cfg(feature = "wasm")]
        let previous = self.snapshot.load_full();
        // Compare-and-swap so a concurrent writer's entries are never lost.
        self.snapshot.rcu(|current| {
            Self::build_incremental_snapshot(current, &add, &update, remove).unwrap_or_else(|| Arc::clone(current))
        });
        #[cfg(feature = "wasm")]
        self.signal(&previous);
    }
}

// ── ConfHandler ─────────────────────────────────────────────────────────────

impl ConfHandler<EdgionConfigData> for EdgionConfigDataStore {
    fn full_set(&self, data: &HashMap<String, Arc<EdgionConfigData>>) {
        tracing::info!(component = "edgion_config_data_store", cnt = data.len(), "full set");
        self.replace_all(data.clone());
    }

    fn partial_update(
        &self,
        add: HashMap<String, Arc<EdgionConfigData>>,
        update: HashMap<String, Arc<EdgionConfigData>>,
        remove: HashSet<String>,
    ) {
        tracing::info!(
            component = "edgion_config_data_store",
            add = add.len(),
            update = update.len(),
            rm = remove.len(),
            "partial update"
        );
        self.update(add, update, &remove);
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/runtime/edgion_config_data/conf_handler_test/stats_tests.rs"]
mod stats_tests;
