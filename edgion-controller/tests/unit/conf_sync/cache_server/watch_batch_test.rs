use super::*;
use crate::conf_sync::cache_server::{store::EventStore, types::EventType};
use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::ObjectMeta;
use serde::Serializer;

fn event<T>(data: T) -> WatcherEvent<T> {
    WatcherEvent {
        event_type: EventType::Add,
        sync_version: 1,
        data,
    }
}

fn snapshot<T>(data: T) -> Vec<WatcherEvent<T>> {
    vec![event(data)]
}

fn config_map(name: &str) -> ConfigMap {
    ConfigMap {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[tokio::test]
async fn identical_cursors_share_one_snapshot_and_allocation() {
    let cache = WatchBatchCache::default();
    let first = cache.prepare(0, || snapshot("shared"));
    let second = cache.prepare::<&str>(0, || panic!("joined watcher cloned the snapshot"));
    let (second, first) = tokio::join!(second.resolve(), first.resolve());
    let first = first.unwrap().unwrap();
    assert_eq!(first.as_ptr(), second.unwrap().unwrap().as_ptr());
    let hit = cache.prepare::<&str>(0, || panic!("completed cache hit cloned the snapshot"));
    assert_eq!(first.as_ptr(), hit.resolve().await.unwrap().unwrap().as_ptr());
}

#[tokio::test]
async fn snapshot_copy_does_not_block_other_cursors_or_same_window_registration() {
    use std::sync::mpsc;
    use std::time::Duration;

    let cache = WatchBatchCache::default();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (probed_tx, probed_rx) = mpsc::channel();
    let (producer, waiter, different) = std::thread::scope(|scope| {
        let shared = &cache;
        let producer = scope.spawn(move || {
            shared.prepare(7, || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                snapshot("shared")
            })
        });
        entered_rx.recv().unwrap();
        let probe = scope.spawn(move || {
            let waiter = shared.prepare::<&str>(7, || panic!("same window recopied"));
            let different = shared.prepare(3, || snapshot("different"));
            probed_tx.send(()).unwrap();
            (waiter, different)
        });
        // Always release the copy, including on a regression, so both threads can exit.
        let progressed = probed_rx.recv_timeout(Duration::from_secs(2));
        release_tx.send(()).unwrap();
        progressed.expect("both watchers must prepare while the first snapshot copy is paused");
        let (waiter, different) = probe.join().unwrap();
        (producer.join().unwrap(), waiter, different)
    });
    let shared = producer.resolve().await.unwrap().unwrap();
    assert_eq!(shared.as_ptr(), waiter.resolve().await.unwrap().unwrap().as_ptr());
    let different = different.resolve().await.unwrap().unwrap();
    assert_ne!(shared, different);
}

#[tokio::test]
async fn abandoned_producer_wakes_waiters_and_allows_uncached_retry() {
    let cache = WatchBatchCache::default();
    let producer = cache.prepare(7, || snapshot("first"));
    let waiter = cache.prepare::<&str>(7, || unreachable!());
    drop(producer);
    assert!(waiter.resolve().await.is_none());
    let retry = cache.prepare(7, || snapshot("retry"));
    let retry = retry.resolve().await.unwrap().unwrap();
    assert!(std::str::from_utf8(&retry).unwrap().contains("retry"));
}

#[tokio::test]
async fn oversized_payload_and_serialization_error_are_shared_only_with_waiters() {
    struct Failing;
    impl Serialize for Failing {
        fn serialize<S: Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("unsupported payload"))
        }
    }

    let mut cache = WatchBatchCache::default();
    let fill = cache.prepare(0, || snapshot("x".repeat(MAX_CACHED_BYTES)));
    let waiter = cache.prepare::<String>(0, || unreachable!());
    let large = fill.resolve().await.unwrap().unwrap();
    assert!(large.len() > MAX_CACHED_BYTES);
    assert_eq!(large.as_ptr(), waiter.resolve().await.unwrap().unwrap().as_ptr());

    // A non-cacheable window falls back until the next ring mutation.
    let retry = cache.prepare(0, || snapshot("small"));
    assert!(retry.resolve().await.unwrap().unwrap().len() < MAX_CACHED_BYTES);
    cache.clear();
    let fail = cache.prepare(0, || snapshot(Failing));
    let waiter = cache.prepare::<Failing>(0, || unreachable!());
    let err = fail.resolve().await.unwrap().unwrap_err();
    assert_eq!(err, "Serialization error: unsupported payload");
    assert_eq!(waiter.resolve().await.unwrap().unwrap_err(), err);

    let retry = cache.prepare(0, || snapshot("small"));
    assert!(retry.resolve().await.unwrap().is_ok());
}

#[tokio::test]
async fn old_fill_cannot_publish_into_rebuilt_ring_or_replace_a_different_window() {
    let mut store = EventStore::new(10);
    let obsolete = store.apply_event(EventType::Add, config_map("obsolete"));
    let old = store.prepare_json_watch(0).unwrap().1.unwrap();
    store.clear();
    let first = store.apply_event(EventType::Add, config_map("one"));
    assert!(first > obsolete);
    store.apply_event(EventType::Add, config_map("two"));
    // Reuse the same cursor across generations while the old fill is pending.
    let hot = store.prepare_json_watch(0).unwrap().1.unwrap();
    let later = store.prepare_json_watch(first).unwrap().1.unwrap();
    let hot = hot.resolve().await.unwrap().unwrap();
    let later = later.resolve().await.unwrap().unwrap();
    let old = old.resolve().await.unwrap().unwrap();
    let old_events: Vec<serde_json::Value> = serde_json::from_slice(&old).unwrap();
    let hot_events: Vec<serde_json::Value> = serde_json::from_slice(&hot).unwrap();
    let later_events: Vec<serde_json::Value> = serde_json::from_slice(&later).unwrap();
    assert_eq!(old_events.len(), 1);
    assert_eq!(old_events[0]["data"]["metadata"]["name"], "obsolete");
    assert_eq!(hot_events.len(), 2);
    assert_eq!(hot_events[0]["data"]["metadata"]["name"], "one");
    assert_eq!(hot_events[1]["data"]["metadata"]["name"], "two");
    assert_eq!(later_events, hot_events[1..]);
    let hit = store
        .prepare_json_watch(0)
        .unwrap()
        .1
        .unwrap()
        .resolve()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hot.as_ptr(), hit.as_ptr());

    // The same cursor must see a fresh window after an append.
    let third = store.apply_event(EventType::Add, config_map("three"));
    let updated = store
        .prepare_json_watch(0)
        .unwrap()
        .1
        .unwrap()
        .resolve()
        .await
        .unwrap()
        .unwrap();
    let updated: Vec<serde_json::Value> = serde_json::from_slice(&updated).unwrap();
    assert_eq!(updated.len(), 3);
    assert_eq!(updated[..2], hot_events);
    assert_eq!(updated[2]["data"]["metadata"]["name"], "three");
    assert_eq!(updated[2]["sync_version"], third);
}

#[tokio::test]
async fn init_add_advancing_only_the_head_invalidates_the_window_and_preserves_events_lost() {
    let mut store = EventStore::new(10);
    let first = store.apply_event(EventType::Add, config_map("one"));
    let hot = store
        .prepare_json_watch(0)
        .unwrap()
        .1
        .unwrap()
        .resolve()
        .await
        .unwrap()
        .unwrap();
    let initialized = store.init_add(config_map("initial"));
    assert!(initialized > first);

    // Starting at the old head, there is no ring event to explain the version jump.
    let (head, empty) = store.prepare_json_watch(first).unwrap();
    assert_eq!(head, initialized);
    assert!(empty.is_none());

    let (head, new) = store.prepare_json_watch(0).unwrap();
    assert_eq!(head, initialized);
    let new = new.unwrap().resolve().await.unwrap().unwrap();
    assert_eq!(hot, new);
    assert_ne!(hot.as_ptr(), new.as_ptr(), "the former generation must not be retained");
}
