use super::*;
use kube::api::ObjectMeta;

// Test resource type that implements Resource trait
use edgion_resources::{ResourceKind, ResourceMeta};
use serde::{Deserialize, Serialize};

type EventsResult<T> = Result<(u64, Option<Vec<WatcherEvent<T>>>), String>;

impl<T: Clone> EventStore<T> {
    pub(in crate::conf_sync::cache_server) fn get_events_from_sync_version(
        &self,
        from_version: u64,
    ) -> EventsResult<T> {
        let events = self
            .can_scan_from(from_version)?
            .then(|| self.clone_events_after(from_version));
        Ok((self.sync_version, events))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TestResource {
    name: String,
    namespace: Option<String>,
    metadata: ObjectMeta,
}

impl PartialEq for TestResource {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.namespace == other.namespace
    }
}

impl Eq for TestResource {}

impl ResourceMeta for TestResource {
    fn get_version(&self) -> u64 {
        0
    }
    fn get_sync_version(&self) -> u64 {
        0
    }
    fn resource_kind() -> ResourceKind {
        ResourceKind::Unspecified
    }
    fn kind_name() -> &'static str {
        "TestResource"
    }
    fn key_name(&self) -> String {
        "TestResource".to_string()
    }
}

impl kube::Resource for TestResource {
    type DynamicType = ();
    type Scope = kube::core::ClusterResourceScope;

    fn kind(_: &Self::DynamicType) -> std::borrow::Cow<'static, str> {
        "TestResource".into()
    }

    fn group(_: &Self::DynamicType) -> std::borrow::Cow<'static, str> {
        "test.example.com".into()
    }

    fn version(_: &Self::DynamicType) -> std::borrow::Cow<'static, str> {
        "v1".into()
    }

    fn plural(_: &Self::DynamicType) -> std::borrow::Cow<'static, str> {
        "testresources".into()
    }

    fn meta(&self) -> &ObjectMeta {
        &self.metadata
    }

    fn meta_mut(&mut self) -> &mut ObjectMeta {
        &mut self.metadata
    }
}

impl TestResource {
    fn new(name: &str, namespace: Option<&str>) -> Self {
        Self {
            name: name.to_string(),
            namespace: namespace.map(|s| s.to_string()),
            metadata: ObjectMeta {
                name: Some(name.to_string()),
                namespace: namespace.map(|s| s.to_string()),
                ..Default::default()
            },
        }
    }

    /// Create a resource whose storage key (`metadata.name`) stays stable,
    /// while `name` acts as test payload for overwrite assertions.
    fn with_key_and_value(key: &str, value: &str, namespace: Option<&str>) -> Self {
        let mut r = Self::new(key, namespace);
        r.name = value.to_string();
        r
    }
}

fn make_store() -> EventStore<TestResource> {
    EventStore::new(10)
}

#[test]
fn empty_store_returns_no_events() {
    let store = make_store();

    let (current_version, events) = store.get_events_from_sync_version(0).unwrap();

    assert_eq!(current_version, 0);
    assert!(events.is_none());
}

#[test]
fn apply_event_adds_data_and_updates_version() {
    let mut store = make_store();

    let resource = TestResource::new("alpha", Some("default"));
    let assigned = store.apply_event(EventType::Add, resource.clone());
    assert!(assigned > 0);

    let (snapshot, version) = store.snapshot_owned();
    assert_eq!(version, assigned);
    assert_eq!(snapshot.len(), 1);
    assert!(snapshot.contains(&resource));

    let (current_version, events_opt) = store.get_events_from_sync_version(0).unwrap();
    let events = events_opt.expect("expected events");
    assert_eq!(current_version, assigned);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].sync_version, assigned);
    assert_eq!(events[0].data, resource);
    assert!(matches!(events[0].event_type, EventType::Add));
}

#[test]
fn get_events_filters_by_requested_version() {
    let mut store = make_store();

    let alpha = TestResource::new("alpha", Some("default"));
    let beta = TestResource::new("beta", Some("default"));
    let first = store.apply_event(EventType::Add, alpha);
    // Another store draws from the same counter, leaving a gap in this ring.
    let other = make_store().init_add(TestResource::new("other", None));
    let second = store.apply_event(EventType::Update, beta.clone());
    assert!(first < other && other < second);

    let (_, events_opt) = store.get_events_from_sync_version(first).unwrap();
    let events = events_opt.expect("expected the update after the first cursor");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].sync_version, second);
    assert_eq!(events[0].data, beta);
    assert!(matches!(events[0].event_type, EventType::Update));

    let (_, events_opt) = store.get_events_from_sync_version(second).unwrap();
    assert!(
        events_opt.is_none(),
        "no events expected when requesting current version"
    );
}

#[test]
fn zero_cursor_expires_only_after_history_is_evicted() {
    let mut store = make_store();
    let (snapshot, cursor) = store.snapshot_owned();
    assert!(snapshot.is_empty());
    assert_eq!(cursor, 0);

    let mut assigned = Vec::new();
    for index in 1..=10 {
        let resource = TestResource::new(&format!("resource-{index}"), Some("default"));
        assigned.push(store.apply_event(EventType::Add, resource));
    }
    let (version, events) = store.get_events_from_sync_version(cursor).unwrap();
    assert_eq!(version, assigned[9]);
    assert_eq!(events.unwrap().len(), 10);

    assigned.push(store.apply_event(EventType::Add, TestResource::new("resource-11", Some("default"))));
    assert_eq!(
        store.get_events_from_sync_version(cursor).unwrap_err(),
        WATCH_ERR_TOO_OLD_VERSION
    );
    // A cursor equal to the evicted version has already consumed that event.
    let (version, events) = store.get_events_from_sync_version(assigned[0]).unwrap();
    assert_eq!(version, assigned[10]);
    assert_eq!(
        events
            .unwrap()
            .iter()
            .map(|event| event.sync_version)
            .collect::<Vec<_>>(),
        assigned[1..]
    );
    let (snapshot, version) = store.snapshot_owned();
    assert_eq!(version, assigned[10]);
    assert_eq!(snapshot.len(), 11);
}

#[test]
fn stale_version_error_when_events_expired() {
    let mut store: EventStore<TestResource> = EventStore::new(50);

    let mut assigned = Vec::new();
    for index in 1..=60 {
        let resource = TestResource::new(&format!("v{index}"), Some("default"));
        assigned.push(store.apply_event(EventType::Add, resource));
    }

    let err = store
        .get_events_from_sync_version(assigned[4])
        .expect_err("expected stale version error");
    assert_eq!(err, "TooOldVersion");

    let (current_version, events_opt) = store.get_events_from_sync_version(assigned[54]).unwrap();
    let events = events_opt.expect("expected events after catching up");
    assert_eq!(current_version, assigned[59]);
    let versions: Vec<u64> = events.iter().map(|ev| ev.sync_version).collect();
    assert_eq!(versions, assigned[55..]);
}

#[test]
fn multiple_wraps_over_capacity() {
    let mut store: EventStore<TestResource> = EventStore::new(50);

    let mut assigned = Vec::new();
    for index in 1..=120 {
        let resource = TestResource::new(&format!("value-{index}"), Some("default"));
        assigned.push(store.apply_event(EventType::Add, resource));
    }

    let (current_version, events_opt) = store.get_events_from_sync_version(assigned[109]).unwrap();
    let events = events_opt.expect("expected events after wrap");
    assert_eq!(current_version, assigned[119]);
    let versions: Vec<u64> = events.iter().map(|ev| ev.sync_version).collect();
    assert_eq!(versions, assigned[110..]);

    for (offset, event) in events.iter().enumerate() {
        assert_eq!(event.data.name, format!("value-{}", 111 + offset as u64));
    }

    let err = store
        .get_events_from_sync_version(assigned[9])
        .expect_err("versions older than expire_sync_version should error");
    assert_eq!(err, "TooOldVersion");
}

#[test]
fn version_unexpect_error_when_requesting_future_version() {
    let mut store = make_store();

    let resource = TestResource::new("alpha", Some("default"));
    let head = store.apply_event(EventType::Add, resource);

    let err = store
        .get_events_from_sync_version(head + 1)
        .expect_err("requesting future version should error");
    assert_eq!(err, "VersionUnexpect");
}

#[test]
fn duplicate_resource_replaces_existing() {
    let mut store = make_store();

    // Add same resource twice with different versions
    let resource1 = TestResource::with_key_and_value("test-route", "first", Some("default"));
    let resource2 = TestResource::with_key_and_value("test-route", "second", Some("default"));

    let first = store.apply_event(EventType::Add, resource1);
    let second = store.apply_event(EventType::Add, resource2);
    assert!(second > first);

    // Should only have one entry (the latest)
    let (snapshot, version) = store.snapshot_owned();
    assert_eq!(version, second);
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].name, "second");
}

#[test]
fn deleting_one_key_preserves_another_in_the_same_namespace() {
    let mut store = make_store();
    let alpha = TestResource::new("alpha", Some("default"));
    let beta = TestResource::new("beta", Some("default"));
    store.apply_event(EventType::Add, alpha.clone());
    let cursor = store.apply_event(EventType::Add, beta.clone());
    let deleted = store.apply_event(EventType::Delete, alpha.clone());

    assert_eq!(store.snapshot_owned(), (vec![beta], deleted));
    let (_, events) = store.get_events_from_sync_version(cursor).unwrap();
    let events = events.unwrap();
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0].event_type, EventType::Delete));
    assert_eq!(events[0].data, alpha);
    assert_eq!(events[0].sync_version, deleted);
}

/// Regression for the 2026-07-17 wipe-all incident. A slow Gateway delete used
/// to carry a version allocated before cleanup and could be dropped when an
/// unrelated Gateway finished first. Both deletes must reach Watch in apply order.
#[test]
fn delayed_delete_follows_an_unrelated_delete_in_watch_order() {
    let mut store = make_store();
    let slow = TestResource::new("invalid-ca-cert-gw", Some("edgion-test"));
    let fast = TestResource::new("security-gateway", Some("edgion-test"));
    store.apply_event(EventType::Add, slow.clone());
    let cursor = store.apply_event(EventType::Add, fast.clone());
    let first = store.apply_event(EventType::Delete, fast.clone());
    let second = store.apply_event(EventType::Delete, slow.clone());

    assert!(cursor < first && first < second);
    assert_eq!(store.snapshot_owned(), (vec![], second));
    let (_, events) = store.get_events_from_sync_version(cursor).unwrap();
    let events = events.unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|e| matches!(e.event_type, EventType::Delete)));
    assert_eq!(events[0].data, fast);
    assert_eq!(events[0].sync_version, first);
    assert_eq!(events[1].data, slow);
    assert_eq!(events[1].sync_version, second);
}

#[test]
fn same_key_updates_preserve_the_latest_snapshot_and_watch_payload() {
    let mut store = make_store();
    let old = TestResource::with_key_and_value("test-route", "old-value", Some("default"));
    let new = TestResource::with_key_and_value("test-route", "new-value", Some("default"));
    let first = store.apply_event(EventType::Update, old);
    let second = store.apply_event(EventType::Update, new.clone());

    assert!(first < second);
    assert_eq!(store.snapshot_owned(), (vec![new.clone()], second));
    let (head, events) = store.get_events_from_sync_version(first).unwrap();
    assert_eq!(head, second);
    let events = events.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].sync_version, second);
    assert_eq!(events[0].data, new);
    assert!(matches!(events[0].event_type, EventType::Update));
}

#[test]
fn deleted_keys_leave_the_snapshot_and_age_out_of_watch_history() {
    let mut store = make_store();
    let mut cursor = 0;
    // A ten-event ring retains only the final five add/delete pairs.
    for index in 0..100 {
        let resource = TestResource::new(&format!("slice-{index}"), Some("default"));
        store.apply_event(EventType::Add, resource.clone());
        let deleted = store.apply_event(EventType::Delete, resource);
        if index == 94 {
            cursor = deleted;
        }
    }

    assert!(store.keys().is_empty());
    assert_eq!(store.expire_sync_version, cursor);
    let (head, events) = store.get_events_from_sync_version(cursor).unwrap();
    let events = events.unwrap();
    assert_eq!(events.len(), 10);
    for (offset, [add, delete]) in events.as_chunks::<2>().0.iter().enumerate() {
        assert_eq!(add.data.name, format!("slice-{}", 95 + offset));
        assert_eq!(add.data, delete.data);
        assert!(matches!(add.event_type, EventType::Add));
        assert!(matches!(delete.event_type, EventType::Delete));
    }

    let recreated = TestResource::with_key_and_value("slice-0", "replacement", Some("default"));
    let version = store.apply_event(EventType::Add, recreated.clone());
    assert!(version > head);
    assert_eq!(store.snapshot_owned(), (vec![recreated.clone()], version));
    let (_, events) = store.get_events_from_sync_version(head).unwrap();
    let events = events.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, recreated);
    assert_eq!(events[0].sync_version, version);
}

#[test]
fn sync_version_getter_tracks_applied_events() {
    let mut store = make_store();
    assert_eq!(store.sync_version(), 0);

    let resource = TestResource::new("alpha", Some("default"));
    let head = store.apply_event(EventType::Add, resource);
    assert!(head > 0);
    assert_eq!(store.sync_version(), head);

    store.clear();
    assert_eq!(store.sync_version(), 0);
}
