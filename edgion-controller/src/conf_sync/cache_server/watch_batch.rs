use super::types::WatcherEvent;
use bytes::Bytes;
use serde::Serialize;
use std::sync::{Arc, OnceLock, Weak};
use tokio::sync::watch;

const MAX_CACHED_BYTES: usize = 1024 * 1024;
type BatchResult = Result<Bytes, String>;
type BatchSender = watch::Sender<Option<BatchResult>>;

struct CachedWindow {
    from_version: u64,
    bytes: Arc<OnceLock<Bytes>>,
    // Only the producer owns the sender. Its disappearance wakes every waiter,
    // and oversized results or errors are owned only by their actual readers.
    producer: Weak<BatchSender>,
}

#[derive(Default)]
pub(super) struct WatchBatchCache {
    window: OnceLock<CachedWindow>,
}

impl WatchBatchCache {
    pub(super) fn clear(&mut self) {
        self.window.take();
    }

    pub(super) fn prepare<T>(
        &self,
        from_version: u64,
        snapshot: impl FnOnce() -> Vec<WatcherEvent<T>>,
    ) -> JsonWatchBatch<T> {
        let mut fill = None;
        let window = self.window.get_or_init(|| {
            let (sender, _) = watch::channel(None);
            let producer = Arc::new(sender);
            let bytes = Arc::new(OnceLock::new());
            let window = CachedWindow {
                from_version,
                bytes: bytes.clone(),
                producer: Arc::downgrade(&producer),
            };
            fill = Some((bytes, producer));
            window
        });
        if fill.is_none() && window.from_version == from_version {
            // Upgrade before checking the completed bytes so completion cannot
            // race both checks and make us start a second fill.
            let producer = window.producer.upgrade();
            if let Some(bytes) = window.bytes.get() {
                return JsonWatchBatch::Ready(bytes.clone());
            }
            if let Some(producer) = producer {
                return JsonWatchBatch::Waiting(producer.subscribe());
            }
        }
        // Snapshot only after registration. Other cursors can copy independently,
        // and the same cursor can subscribe before the producer finishes copying.
        JsonWatchBatch::Serialize(snapshot(), fill)
    }
}

type Fill = (Arc<OnceLock<Bytes>>, Arc<BatchSender>);

pub(super) enum JsonWatchBatch<T> {
    Ready(Bytes),
    Waiting(watch::Receiver<Option<BatchResult>>),
    Serialize(Vec<WatcherEvent<T>>, Option<Fill>),
}

impl<T: Serialize> JsonWatchBatch<T> {
    /// Called after releasing the event store lock. An abandoned fill requests a fresh scan.
    pub(super) async fn resolve(self) -> Option<BatchResult> {
        match self {
            Self::Ready(bytes) => Some(Ok(bytes)),
            Self::Waiting(mut receiver) => {
                let result = receiver.wait_for(Option::is_some).await.ok()?;
                result.clone()
            }
            Self::Serialize(events, fill) => {
                let result = serde_json::to_vec(&events)
                    .map(|json| {
                        let cacheable = json.capacity() <= MAX_CACHED_BYTES;
                        let bytes = Bytes::from(json);
                        if let Some((cached, _)) = &fill {
                            if cacheable {
                                let _ = cached.set(bytes.clone());
                            }
                        }
                        bytes
                    })
                    .map_err(|err| format!("Serialization error: {err}"));
                if let Some((_, sender)) = fill {
                    sender.send_replace(Some(result.clone()));
                }
                Some(result)
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/conf_sync/cache_server/watch_batch_test.rs"]
mod tests;
