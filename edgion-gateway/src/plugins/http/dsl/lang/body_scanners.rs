//! DSL-specific streaming regex and JSON scanners.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::OnceLock;

use edgion_dsl::json_path::{DefiniteJsonPath, JsonPathSegment};
use regex_automata::dfa::{dense, Automaton};
use regex_automata::util::primitives::StateID;
use regex_automata::Input;
use serde::de::{DeserializeSeed, Error as _, MapAccess, SeqAccess, Visitor};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::request_body::BodyReadError;
use crate::request_body::{BodyOperationError, ReadBodyScanner, ScanControl, TextBodyScanner};

use edgion_dsl::value::Value;

pub(crate) struct StreamingRegexScanner {
    dfa: Arc<dense::DFA<Vec<u32>>>,
    state: StateID,
    matched: bool,
}

impl StreamingRegexScanner {
    pub(crate) fn new(dfa: Arc<dense::DFA<Vec<u32>>>) -> Result<Self, BodyOperationError> {
        let state = dfa
            .start_state_forward(&Input::new(b""))
            .map_err(|_| BodyOperationError::Body(BodyReadError::Incomplete))?;
        Ok(Self {
            dfa,
            state,
            matched: false,
        })
    }
}

impl TextBodyScanner for StreamingRegexScanner {
    type Output = bool;

    fn push(&mut self, chunk: &str) -> Result<ScanControl, BodyOperationError> {
        for &byte in chunk.as_bytes() {
            self.state = self.dfa.next_state(self.state, byte);
            if self.dfa.is_match_state(self.state) {
                self.matched = true;
                return Ok(ScanControl::Stop);
            }
        }
        Ok(ScanControl::Continue)
    }

    fn finish(mut self) -> Result<Self::Output, BodyOperationError> {
        self.state = self.dfa.next_eoi_state(self.state);
        Ok(self.matched || self.dfa.is_match_state(self.state))
    }
}

#[derive(Debug, Clone)]
pub(crate) enum JsonScanValue {
    Value(Value),
    Missing,
    TooLong,
    KeyLimit,
}

/// Bounds owned-string JSON scans. Body scans run on the request-body scan
/// lane and are bounded by its shared permit instead.
static JSON_SCAN_LIMITER: OnceLock<Arc<Semaphore>> = OnceLock::new();

async fn acquire_json_scan_permit() -> Result<OwnedSemaphorePermit, BodyOperationError> {
    Arc::clone(JSON_SCAN_LIMITER.get_or_init(|| Arc::new(Semaphore::new(32))))
        .acquire_owned()
        .await
        .map_err(|_| BodyOperationError::Body(BodyReadError::Incomplete))
}

/// Pull-based definite-path JSON scanner over a request body.
pub(crate) struct JsonPathScanner {
    path: Arc<DefiniteJsonPath>,
    limit: usize,
}

impl JsonPathScanner {
    pub(crate) fn new(path: Arc<DefiniteJsonPath>, limit: usize) -> Self {
        Self { path, limit }
    }
}

impl ReadBodyScanner for JsonPathScanner {
    type Output = JsonScanValue;

    fn scan<R: Read>(self, reader: R) -> Self::Output {
        parse_json(
            serde_json::Deserializer::from_reader(reader),
            self.path.segments(),
            self.limit,
        )
    }
}

impl JsonPathScanner {
    pub(crate) async fn scan_owned(
        input: Arc<str>,
        path: Arc<DefiniteJsonPath>,
        limit: usize,
    ) -> Result<JsonScanValue, BodyOperationError> {
        let permit = acquire_json_scan_permit().await?;
        crate::request_body::run_blocking_scan(move || {
            let _permit = permit;
            Ok(parse_json(
                serde_json::Deserializer::from_slice(input.as_bytes()),
                path.segments(),
                limit,
            ))
        })
        .await
    }
}

#[derive(Debug)]
struct MutableJsonSelectNode {
    capture: Option<usize>,
    members: BTreeMap<String, MutableJsonSelectNode>,
    indices: BTreeMap<u64, MutableJsonSelectNode>,
}

impl MutableJsonSelectNode {
    fn new() -> Self {
        Self {
            capture: None,
            members: BTreeMap::new(),
            indices: BTreeMap::new(),
        }
    }

    fn insert(&mut self, path: &DefiniteJsonPath, next_capture: &mut usize) -> usize {
        let mut node = self;
        for segment in path.segments() {
            node = match segment {
                JsonPathSegment::Member(member) => node.members.entry(member.clone()).or_insert_with(Self::new),
                JsonPathSegment::Index(index) => node.indices.entry(*index).or_insert_with(Self::new),
            };
        }
        *node.capture.get_or_insert_with(|| {
            let capture = *next_capture;
            *next_capture += 1;
            capture
        })
    }

    fn freeze(self) -> Arc<JsonSelectNode> {
        let members: BTreeMap<Arc<str>, Arc<JsonSelectNode>> = self
            .members
            .into_iter()
            .map(|(member, node)| (Arc::from(member), node.freeze()))
            .collect();
        let indices: BTreeMap<u64, Arc<JsonSelectNode>> = self
            .indices
            .into_iter()
            .map(|(index, node)| (index, node.freeze()))
            .collect::<BTreeMap<_, _>>();
        Arc::new(JsonSelectNode {
            capture: self.capture,
            members,
            indices,
        })
    }
}

#[derive(Debug)]
struct JsonSelectNode {
    capture: Option<usize>,
    members: BTreeMap<Arc<str>, Arc<JsonSelectNode>>,
    indices: BTreeMap<u64, Arc<JsonSelectNode>>,
}

#[derive(Debug)]
pub(crate) struct JsonSelectPlan {
    root: Arc<JsonSelectNode>,
    outputs: Arc<[(Arc<str>, usize)]>,
    capture_count: usize,
}

impl JsonSelectPlan {
    pub(crate) fn new(entries: impl IntoIterator<Item = (String, DefiniteJsonPath)>) -> Self {
        let mut root = MutableJsonSelectNode::new();
        let mut capture_count = 0usize;
        let outputs = entries
            .into_iter()
            .map(|(name, path)| {
                let capture = root.insert(&path, &mut capture_count);
                (Arc::from(name), capture)
            })
            .collect::<Vec<_>>();
        Self {
            root: root.freeze(),
            outputs: outputs.into(),
            capture_count,
        }
    }

    pub(crate) fn outputs(&self) -> &[(Arc<str>, usize)] {
        &self.outputs
    }
}

/// Pull-based multi-path JSON scanner over a request body.
pub(crate) struct JsonSelectScanner {
    plan: Arc<JsonSelectPlan>,
    limit: usize,
}

impl JsonSelectScanner {
    pub(crate) fn new(plan: Arc<JsonSelectPlan>, limit: usize) -> Self {
        Self { plan, limit }
    }
}

impl ReadBodyScanner for JsonSelectScanner {
    type Output = Vec<JsonScanValue>;

    fn scan<R: Read>(self, reader: R) -> Self::Output {
        parse_json_select(reader, &self.plan, self.limit)
    }
}

fn parse_json<'de, R>(
    mut deserializer: serde_json::Deserializer<R>,
    segments: &[JsonPathSegment],
    limit: usize,
) -> JsonScanValue
where
    R: serde_json::de::Read<'de>,
{
    let budget = KeyBudget::default();
    let result = SelectSeed {
        budget: &budget,
        segments,
        index: 0,
        limit,
    }
    .deserialize(&mut deserializer);
    match result {
        Ok(value) if deserializer.end().is_ok() => value,
        _ if budget.exceeded.get() => JsonScanValue::KeyLimit,
        _ => JsonScanValue::Missing,
    }
}

#[derive(Clone, Copy)]
struct SelectSeed<'a> {
    budget: &'a KeyBudget,
    segments: &'a [JsonPathSegment],
    index: usize,
    limit: usize,
}

impl<'de> DeserializeSeed<'de> for SelectSeed<'_> {
    type Value = JsonScanValue;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if self.index == self.segments.len() {
            return CaptureSeed {
                limit: self.limit,
                budget: self.budget,
            }
            .deserialize(deserializer);
        }
        deserializer.deserialize_any(SelectVisitor { seed: self })
    }
}

struct SelectVisitor<'a> {
    seed: SelectSeed<'a>,
}

impl<'de> Visitor<'de> for SelectVisitor<'_> {
    type Value = JsonScanValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a valid JSON value")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let expected = match &self.seed.segments[self.seed.index] {
            JsonPathSegment::Member(name) => Some(name.as_str()),
            _ => None,
        };
        let mut keys = ObjectKeys::new(self.seed.budget, None);
        let mut selected = JsonScanValue::Missing;
        while let Some(key) = map.next_key_seed(&mut keys)? {
            if Some(key.as_ref()) == expected {
                selected = map.next_value_seed(SelectSeed {
                    index: self.seed.index + 1,
                    ..self.seed
                })?;
            } else {
                map.next_value_seed(ValidateOnly(self.seed.budget))?;
            }
        }
        Ok(selected)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let JsonPathSegment::Index(expected) = self.seed.segments[self.seed.index] else {
            while seq.next_element_seed(ValidateOnly(self.seed.budget))?.is_some() {}
            return Ok(JsonScanValue::Missing);
        };
        let mut index = 0u64;
        while index < expected {
            if seq.next_element_seed(ValidateOnly(self.seed.budget))?.is_none() {
                return Ok(JsonScanValue::Missing);
            }
            index += 1;
        }
        let Some(selected) = seq.next_element_seed(SelectSeed {
            index: self.seed.index + 1,
            ..self.seed
        })?
        else {
            return Ok(JsonScanValue::Missing);
        };
        while seq.next_element_seed(ValidateOnly(self.seed.budget))?.is_some() {}
        Ok(selected)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Missing)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Missing)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Missing)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Missing)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Missing)
    }
    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Missing)
    }
    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Missing)
    }
}

// Bound live decoded names across all open objects. The per-entry charge
// also limits tiny keys independently of allocator and hash table rounding.
pub(crate) const JSON_KEY_BUDGET: usize = 1024 * 1024;
const KEY_ENTRY_CHARGE: usize = 64;

#[derive(Default)]
struct KeyBudget {
    used: Cell<usize>,
    exceeded: Cell<bool>,
}

struct ObjectKeys<'a> {
    budget: &'a KeyBudget,
    baseline: usize,
    // Keep single-member objects off the hash table allocation path.
    first: Option<Arc<str>>,
    rest: HashSet<Arc<str>>,
    plan: Option<&'a JsonSelectNode>,
}

impl<'a> ObjectKeys<'a> {
    fn new(budget: &'a KeyBudget, plan: Option<&'a JsonSelectNode>) -> Self {
        Self {
            budget,
            baseline: budget.used.get(),
            first: None,
            rest: HashSet::new(),
            plan,
        }
    }
}

impl Drop for ObjectKeys<'_> {
    fn drop(&mut self) {
        self.budget.used.set(self.baseline);
    }
}

impl<'de> DeserializeSeed<'de> for &mut ObjectKeys<'_> {
    type Value = Arc<str>;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for &mut ObjectKeys<'_> {
    type Value = Arc<str>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON object key")
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        if self.first.as_deref() == Some(value) {
            return Err(E::custom("duplicate JSON key"));
        }
        let used = self
            .budget
            .used
            .get()
            .saturating_add(KEY_ENTRY_CHARGE)
            .saturating_add(value.len());
        if used > JSON_KEY_BUDGET {
            if self.rest.contains(value) {
                return Err(E::custom("duplicate JSON key"));
            }
            self.budget.exceeded.set(true);
            return Err(E::custom("JSON key budget exceeded"));
        }
        let key = self
            .plan
            .and_then(|node| node.members.get_key_value(value))
            .map_or_else(|| Arc::<str>::from(value), |(key, _)| Arc::clone(key));
        if self.first.is_none() {
            self.first = Some(Arc::clone(&key));
        } else if !self.rest.insert(Arc::clone(&key)) {
            return Err(E::custom("duplicate JSON key"));
        }
        self.budget.used.set(used);
        Ok(key)
    }
}

// IgnoredAny skips entire subtrees without visiting their object keys.
#[derive(Clone, Copy)]
struct ValidateOnly<'a>(&'a KeyBudget);

impl<'de> DeserializeSeed<'de> for ValidateOnly<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ValidateOnly<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut keys = ObjectKeys::new(self.0, None);
        while map.next_key_seed(&mut keys)?.is_some() {
            map.next_value_seed(self)?;
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(self)?.is_some() {}
        Ok(())
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}

struct JsonSelectState {
    values: Vec<JsonScanValue>,
    retained_bytes: usize,
    limit: usize,
}

impl JsonSelectState {
    fn new(capture_count: usize, limit: usize) -> Self {
        Self {
            values: vec![JsonScanValue::Missing; capture_count],
            retained_bytes: 0,
            limit,
        }
    }

    fn set(&mut self, capture: usize, value: JsonScanValue) {
        let Some(slot) = self.values.get_mut(capture) else {
            return;
        };

        let bytes = match &value {
            JsonScanValue::Value(Value::Str(value)) => value.len(),
            _ => 0,
        };
        if matches!(value, JsonScanValue::TooLong)
            || self
                .retained_bytes
                .checked_add(bytes)
                .is_none_or(|total| total > self.limit)
        {
            *slot = JsonScanValue::TooLong;
        } else {
            self.retained_bytes += bytes;
            *slot = value;
        }
    }
}

fn parse_json_select<R: Read>(reader: R, plan: &JsonSelectPlan, limit: usize) -> Vec<JsonScanValue> {
    let mut deserializer = serde_json::Deserializer::from_reader(reader);
    let state = RefCell::new(JsonSelectState::new(plan.capture_count, limit));
    let budget = KeyBudget::default();
    let result = JsonSelectSeed {
        budget: &budget,
        node: &plan.root,
        state: &state,
        emit_to_parent: false,
        limit,
    }
    .deserialize(&mut deserializer);
    if result.is_err() || deserializer.end().is_err() {
        let failure = if budget.exceeded.get() {
            JsonScanValue::KeyLimit
        } else {
            JsonScanValue::Missing
        };
        return vec![failure; plan.capture_count];
    }
    state.into_inner().values
}

#[derive(Clone)]
struct JsonSelectSeed<'a> {
    budget: &'a KeyBudget,
    node: &'a JsonSelectNode,
    state: &'a RefCell<JsonSelectState>,
    emit_to_parent: bool,
    limit: usize,
}

impl<'de> DeserializeSeed<'de> for JsonSelectSeed<'_> {
    type Value = BoundedJson;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let capture = self.node.capture;
        let value = deserializer.deserialize_any(JsonSelectVisitor {
            budget: self.budget,
            node: self.node,
            state: self.state,
            capture_current: capture.is_some(),
            emit_to_parent: self.emit_to_parent,
            limit: self.limit,
        })?;
        if let Some(capture) = capture {
            self.state.borrow_mut().set(capture, value.captured);
        }
        if self.emit_to_parent {
            Ok(value.encoded)
        } else {
            Ok(BoundedJson::new(self.limit))
        }
    }
}

struct JsonSelectValue {
    encoded: BoundedJson,
    captured: JsonScanValue,
}

struct JsonSelectVisitor<'a> {
    budget: &'a KeyBudget,
    node: &'a JsonSelectNode,
    state: &'a RefCell<JsonSelectState>,
    capture_current: bool,
    emit_to_parent: bool,
    limit: usize,
}

impl JsonSelectVisitor<'_> {
    fn scalar(self, captured: JsonScanValue, encoded: &[u8]) -> JsonSelectValue {
        JsonSelectValue {
            encoded: if self.emit_to_parent {
                BoundedJson::from_bytes(self.limit, encoded)
            } else {
                BoundedJson::new(self.limit)
            },
            captured,
        }
    }

    fn finish_container(self, mut encoded: BoundedJson) -> JsonSelectValue {
        let captured = if self.capture_current {
            if self.emit_to_parent {
                encoded.to_scan_value()
            } else {
                std::mem::replace(&mut encoded, BoundedJson::new(self.limit)).into_scan_value()
            }
        } else {
            JsonScanValue::Missing
        };
        JsonSelectValue { encoded, captured }
    }
}

impl<'de> Visitor<'de> for JsonSelectVisitor<'_> {
    type Value = JsonSelectValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a valid JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        let encoded = if value { b"true" as &[u8] } else { b"false" };
        Ok(self.scalar(JsonScanValue::Value(Value::Bool(value)), encoded))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        if !self.emit_to_parent {
            return Ok(self.scalar(JsonScanValue::Value(Value::Int(value)), b""));
        }
        let encoded = value.to_string();
        Ok(self.scalar(JsonScanValue::Value(Value::Int(value)), encoded.as_bytes()))
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
        if let Ok(value) = i64::try_from(value) {
            return self.visit_i64(value);
        }
        let encoded = value.to_string();
        let captured = match i64::try_from(value) {
            Ok(value) => JsonScanValue::Value(Value::Int(value)),
            Err(_) if encoded.len() > self.limit => JsonScanValue::TooLong,
            Err(_) => JsonScanValue::Value(Value::Str(Arc::from(encoded.as_str()))),
        };
        Ok(self.scalar(captured, encoded.as_bytes()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        let encoded = json_float_string(value);
        let captured = if encoded.len() > self.limit {
            JsonScanValue::TooLong
        } else {
            JsonScanValue::Value(Value::Str(Arc::from(encoded.as_str())))
        };
        Ok(self.scalar(captured, encoded.as_bytes()))
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        let captured = if !self.capture_current {
            JsonScanValue::Missing
        } else if value.len() > self.limit {
            JsonScanValue::TooLong
        } else {
            JsonScanValue::Value(Value::Str(Arc::from(value)))
        };
        let mut encoded = BoundedJson::new(self.limit);
        if self.emit_to_parent {
            serde_json::to_writer(&mut encoded, &value).map_err(E::custom)?;
        }
        Ok(JsonSelectValue { encoded, captured })
    }

    fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
        self.visit_str(&value)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(self.scalar(JsonScanValue::Value(Value::Nil), b"null"))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(self.scalar(JsonScanValue::Value(Value::Nil), b"null"))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut output = BoundedJson::new(self.limit);
        let encode_current = self.emit_to_parent || self.capture_current;
        if encode_current {
            output.push(b"[");
        }
        let mut index = 0u64;
        let mut first = true;
        loop {
            let selected = self.node.indices.get(&index).map(AsRef::as_ref);
            let retain_for_parent = encode_current && !output.oversized;
            let value = match selected {
                Some(node) => seq.next_element_seed(JsonSelectSeed {
                    budget: self.budget,
                    node,
                    state: self.state,
                    emit_to_parent: retain_for_parent,
                    limit: self.limit,
                })?,
                None if retain_for_parent => seq.next_element_seed(BoundedSeed {
                    limit: self.limit,
                    budget: self.budget,
                })?,
                None => {
                    if seq.next_element_seed(ValidateOnly(self.budget))?.is_some() {
                        Some(BoundedJson::new(self.limit))
                    } else {
                        None
                    }
                }
            };
            let Some(value) = value else {
                break;
            };
            if retain_for_parent {
                if !first {
                    output.push(b",");
                }
                first = false;
                output.push_value(value);
            }
            index = index.saturating_add(1);
        }
        if encode_current {
            output.push(b"]");
        }
        Ok(self.finish_container(output))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let encode_current = self.emit_to_parent || self.capture_current;
        let mut output = BoundedMapAccumulator::new(self.limit);
        let mut keys = ObjectKeys::new(self.budget, Some(self.node));
        while let Some(key) = map.next_key_seed(&mut keys)? {
            if encode_current
                && output.accepts_candidates()
                && !encoded_string_fits(&key, self.limit).map_err(A::Error::custom)?
            {
                output.mark_irreversible();
            }
            let retain_for_parent = encode_current && output.accepts_candidates();
            let value = match self.node.members.get(&key) {
                Some(node) => map.next_value_seed(JsonSelectSeed {
                    budget: self.budget,
                    node,
                    state: self.state,
                    emit_to_parent: retain_for_parent,
                    limit: self.limit,
                })?,
                None if retain_for_parent => map.next_value_seed(BoundedSeed {
                    limit: self.limit,
                    budget: self.budget,
                })?,
                None => {
                    map.next_value_seed(ValidateOnly(self.budget))?;
                    BoundedJson::new(self.limit)
                }
            };
            if retain_for_parent {
                output.insert(key, value).map_err(A::Error::custom)?;
            }
        }

        let encoded = if encode_current {
            output.finish().map_err(A::Error::custom)?
        } else {
            BoundedJson::new(self.limit)
        };
        Ok(self.finish_container(encoded))
    }
}

struct CaptureSeed<'a> {
    budget: &'a KeyBudget,
    limit: usize,
}

impl<'de> DeserializeSeed<'de> for CaptureSeed<'_> {
    type Value = JsonScanValue;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(CaptureVisitor {
            limit: self.limit,
            budget: self.budget,
        })
    }
}

struct CaptureVisitor<'a> {
    budget: &'a KeyBudget,
    limit: usize,
}

fn json_float_string(value: f64) -> String {
    serde_json::Number::from_f64(value).map_or_else(|| value.to_string(), |number| number.to_string())
}

impl<'de> Visitor<'de> for CaptureVisitor<'_> {
    type Value = JsonScanValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a valid JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Value(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Value(Value::Int(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(match i64::try_from(value) {
            Ok(value) => JsonScanValue::Value(Value::Int(value)),
            Err(_) => {
                let value = value.to_string();
                if value.len() > self.limit {
                    JsonScanValue::TooLong
                } else {
                    JsonScanValue::Value(Value::Str(value.into()))
                }
            }
        })
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        let value = json_float_string(value);
        Ok(if value.len() > self.limit {
            JsonScanValue::TooLong
        } else {
            JsonScanValue::Value(Value::Str(value.into()))
        })
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(if value.len() > self.limit {
            JsonScanValue::TooLong
        } else {
            JsonScanValue::Value(Value::Str(value.into()))
        })
    }

    fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
        self.visit_str(&value)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Value(Value::Nil))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(JsonScanValue::Value(Value::Nil))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut output = BoundedJson::new(self.limit);
        output.push(b"[");
        let mut first = true;
        loop {
            if output.oversized {
                while seq.next_element_seed(ValidateOnly(self.budget))?.is_some() {}
                break;
            }
            let Some(value) = seq.next_element_seed(BoundedSeed {
                limit: self.limit,
                budget: self.budget,
            })?
            else {
                break;
            };
            if !first {
                output.push(b",");
            }
            first = false;
            output.push_value(value);
        }
        output.push(b"]");
        Ok(output.into_scan_value())
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        read_bounded_map(&mut map, self.limit, self.budget).map(BoundedJson::into_scan_value)
    }
}

struct BoundedSeed<'a> {
    budget: &'a KeyBudget,
    limit: usize,
}

impl<'de> DeserializeSeed<'de> for BoundedSeed<'_> {
    type Value = BoundedJson;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(BoundedVisitor {
            limit: self.limit,
            budget: self.budget,
        })
    }
}

struct BoundedVisitor<'a> {
    budget: &'a KeyBudget,
    limit: usize,
}

impl<'de> Visitor<'de> for BoundedVisitor<'_> {
    type Value = BoundedJson;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a valid JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(BoundedJson::from_bytes(
            self.limit,
            if value { b"true" } else { b"false" },
        ))
    }
    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
        let mut encoded = BoundedJson::new(self.limit);
        serde_json::to_writer(&mut encoded, &value).map_err(E::custom)?;
        Ok(encoded)
    }
    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
        let mut encoded = BoundedJson::new(self.limit);
        serde_json::to_writer(&mut encoded, &value).map_err(E::custom)?;
        Ok(encoded)
    }
    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        Ok(BoundedJson::from_bytes(self.limit, json_float_string(value).as_bytes()))
    }
    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        if value.len() > self.limit {
            return Ok(BoundedJson::oversized(self.limit));
        }
        let mut encoded = BoundedJson::new(self.limit);
        serde_json::to_writer(&mut encoded, &value).map_err(E::custom)?;
        Ok(encoded)
    }
    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(BoundedJson::from_bytes(self.limit, b"null"))
    }
    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(BoundedJson::from_bytes(self.limit, b"null"))
    }
    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut output = BoundedJson::new(self.limit);
        output.push(b"[");
        let mut first = true;
        loop {
            if output.oversized {
                while seq.next_element_seed(ValidateOnly(self.budget))?.is_some() {}
                break;
            }
            let Some(value) = seq.next_element_seed(BoundedSeed {
                limit: self.limit,
                budget: self.budget,
            })?
            else {
                break;
            };
            if !first {
                output.push(b",");
            }
            first = false;
            output.push_value(value);
        }
        output.push(b"]");
        Ok(output)
    }
    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        read_bounded_map(&mut map, self.limit, self.budget)
    }
}

fn read_bounded_map<'de, A>(map: &mut A, limit: usize, budget: &KeyBudget) -> Result<BoundedJson, A::Error>
where
    A: MapAccess<'de>,
{
    let mut output = BoundedMapAccumulator::new(limit);
    let mut keys = ObjectKeys::new(budget, None);
    while let Some(key) = map.next_key_seed(&mut keys)? {
        if !output.accepts_candidates() || !encoded_string_fits(&key, limit).map_err(A::Error::custom)? {
            output.mark_irreversible();
            map.next_value_seed(ValidateOnly(budget))?;
            continue;
        }
        let value = map.next_value_seed(BoundedSeed { limit, budget })?;
        output.insert(key, value).map_err(A::Error::custom)?;
    }
    output.finish().map_err(A::Error::custom)
}

struct BoundedMapAccumulator {
    entries: BTreeMap<Arc<str>, BoundedJson>,
    rendered_len: usize,
    limit: usize,
    irreversible_oversize: bool,
}

impl BoundedMapAccumulator {
    fn new(limit: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            rendered_len: 2,
            limit,
            irreversible_oversize: limit < 2,
        }
    }

    fn is_oversized(&self) -> bool {
        self.irreversible_oversize
    }

    fn accepts_candidates(&self) -> bool {
        !self.irreversible_oversize
    }

    fn insert(&mut self, key: impl Into<Arc<str>>, value: BoundedJson) -> Result<(), serde_json::Error> {
        let key = key.into();
        if self.irreversible_oversize {
            return Ok(());
        }

        let mut encoded_key_len = CountingWriter::default();
        serde_json::to_writer(&mut encoded_key_len, &key.as_ref())?;
        let encoded_key_len = encoded_key_len.len;
        if value.oversized {
            self.mark_irreversible();
            return Ok(());
        }

        let new_entry_len = encoded_key_len.saturating_add(1).saturating_add(value.bytes.len());
        let candidate_len = self
            .rendered_len
            .saturating_add(usize::from(!self.entries.is_empty()))
            .saturating_add(new_entry_len);
        if candidate_len > self.limit {
            self.mark_irreversible();
            return Ok(());
        }

        self.rendered_len = candidate_len;
        self.entries.insert(key, value);
        Ok(())
    }

    fn mark_irreversible(&mut self) {
        self.entries.clear();
        self.rendered_len = 0;
        self.irreversible_oversize = true;
    }

    fn finish(self) -> Result<BoundedJson, serde_json::Error> {
        if self.is_oversized() {
            return Ok(BoundedJson::oversized(self.limit));
        }
        let mut output = BoundedJson::new(self.limit);
        output.push(b"{");
        for (index, (key, value)) in self.entries.into_iter().enumerate() {
            if index != 0 {
                output.push(b",");
            }
            serde_json::to_writer(&mut output, &key.as_ref())?;
            output.push(b":");
            output.push_value(value);
        }
        output.push(b"}");
        debug_assert_eq!(output.bytes.len(), self.rendered_len);
        Ok(output)
    }
}

struct BoundedJson {
    bytes: Vec<u8>,
    limit: usize,
    oversized: bool,
}

#[derive(Default)]
struct CountingWriter {
    len: usize,
}

impl Write for CountingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.len = self.len.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn encoded_string_len(value: &str) -> Result<usize, serde_json::Error> {
    let mut count = CountingWriter::default();
    serde_json::to_writer(&mut count, &value)?;
    Ok(count.len)
}

fn encoded_string_fits(value: &str, limit: usize) -> Result<bool, serde_json::Error> {
    if value.len().checked_add(2).is_none_or(|minimum| minimum > limit) {
        return Ok(false);
    }
    Ok(encoded_string_len(value)? <= limit)
}

impl BoundedJson {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            oversized: false,
        }
    }

    fn oversized(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            oversized: true,
        }
    }

    fn from_bytes(limit: usize, bytes: &[u8]) -> Self {
        let mut value = Self::new(limit);
        value.push(bytes);
        value
    }

    fn push(&mut self, bytes: &[u8]) {
        if self.oversized {
            return;
        }
        if self
            .bytes
            .len()
            .checked_add(bytes.len())
            .is_none_or(|len| len > self.limit)
        {
            self.bytes.clear();
            self.oversized = true;
        } else {
            self.bytes.extend_from_slice(bytes);
        }
    }

    fn push_value(&mut self, mut value: Self) {
        if self.oversized {
            return;
        }
        if value.oversized {
            self.bytes.clear();
            self.oversized = true;
            return;
        }
        if self
            .bytes
            .len()
            .checked_add(value.bytes.len())
            .is_none_or(|len| len > self.limit)
        {
            self.bytes.clear();
            self.oversized = true;
        } else {
            self.bytes.append(&mut value.bytes);
        }
    }

    fn into_scan_value(self) -> JsonScanValue {
        if self.oversized {
            JsonScanValue::TooLong
        } else {
            match String::from_utf8(self.bytes) {
                Ok(value) => JsonScanValue::Value(Value::Str(value.into())),
                Err(_) => JsonScanValue::Missing,
            }
        }
    }

    fn to_scan_value(&self) -> JsonScanValue {
        if self.oversized {
            JsonScanValue::TooLong
        } else {
            match std::str::from_utf8(&self.bytes) {
                Ok(value) => JsonScanValue::Value(Value::Str(value.into())),
                Err(_) => JsonScanValue::Missing,
            }
        }
    }
}

impl Write for BoundedJson {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.push(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../../../../tests/unit/plugins/http/dsl/lang/body_scanners_test.rs"]
mod tests;
