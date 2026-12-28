---
name: controller-cache-server
description: ServerCache + EventStore — generic in-memory cache, ring event buffer, monotonically increasing sync_version, WatchObj trait, ConfigSyncServer architecture.
---

# CacheServer (In-memory Cache and Configuration Sync)

ServerCache and EventStore form the Controller's in-memory cache layer. The ResourceProcessor writes processed resources into ServerCache, which then pushes changes to gRPC watcher clients (Gateway instances) via an event-notification mechanism.

## ServerCache\<T\>

A generic in-memory cache, one instance per resource type, created and held by the corresponding `ResourceProcessor<K>`.

```rust
pub struct ServerCache<T: ResourceMeta + Resource + Send + Sync> {
    ready: RwLock<bool>,                          // initialization-complete flag
    store: Arc<RwLock<EventStore<T>>>,             // event store
    notify: Arc<Notify>,                            // broadcast notification (wakes all watcher tasks)
}
```

Watcher state is owned by each spawned watch task and its channel; ServerCache
does not retain a central watcher list.

### Lifecycle

1. **Create**: `ServerCache::new(capacity)` — initializes the ring buffer; state is not-ready
2. **Init writes**: `apply_change(InitAdd, resource)` — synchronously writes to EventStore (does not trigger watcher notifications)
3. **Mark ready**: `set_ready()` — marks the cache as ready, allowing gRPC clients to connect
4. **Runtime writes**: `apply_change(EventUpdate/EventDelete, resource)` — writes the event and notifies all watchers
5. **Relink**: `clear()` + `set_not_ready()` — clears data and waits for a fresh initialization

### Data Operations

| Method | Description |
|---|---|
| `list()` / `list_owned()` | Return a snapshot of all resources and the current sync_version |
| `get_by_key(key)` | Get a single resource by `"namespace/name"` key |
| `watch_json(client_id, client_name, from_version)` | Start a watcher task and deliver JSON event batches through a bounded receiver |
| `apply_change(change, resource)` | Perform the corresponding operation based on the ResourceChange type |

### sync_version

`EventStore::advance_version` allocates a fresh `sync_version` from the Controller's
process-wide `resource_version::next_resource_version()` counter on each write.
Persisted resource versions can raise the counter floor during initialization.
Other stores can draw intervening numbers, so a kind's versions can have gaps.

- Watcher incremental sync: the client reports `from_version`; the server returns all events newer than that version
- Stale detection: when the client version is too old (events have already been overwritten in the ring buffer), a `TooOldVersion` error is returned

### Watcher Tasks

`watch_json()` starts an independent Tokio task per subscription:

```
loop {
    1. Arm the notification and inspect the current ring at from_version
    2. If new events exist → obtain the JSON batch, send it, advance from_version
    3. If the version skipped but no events were available → events were lost; send WATCH_ERR_EVENTS_LOST
    4. If no new events → wait on notify.notified() or sender.closed()
}
```

Watcher exit conditions: receiver disconnects (gRPC connection closed), EventStore returns an error, or events were lost.

### Watch batch sharing

Each resource kind's event ring owns **at most one** shared Watch window.
A window covers all events after a subscriber's cursor through the observed head,
in ring order. The first eligible reader claims the window before copying events.
It takes a consistent batch under the store lock and serializes after releasing
the lock. Readers with the same cursor and ring state can receive the same JSON
allocation, including readers arriving during the fill. A different cursor uses
its own batch and leaves the occupied slot alone. A caught-up reader waits for
the next change. Expired cursors still trigger a full List.

An append, a clear, or initialization advancing the head detaches the slot.
Previously selected readers may finish their batch, even across a concurrent
write. An old fill can publish only to its own readers. The same subscriber
cursor can select different contents after an append or reset. If a producer
exits before publishing, subscribers resume from their original cursor. A fill
that fails or exceeds admission uses up this ring state's sharing opportunity.
Subsequent readers can take their own snapshots until the next invalidation.
Sending to a slow client never holds the store lock or delays publication to
other subscribers.

Only a successful small JSON batch is eligible for continued reuse. Each kind's
slot retains at most 1 MiB of payload allocation. Larger batches still take the
ordinary transport path. This budget covers the slot's retained allocation;
in-flight subscribers, the ring and codec buffers have separate lifetimes. The
bytes carry the existing trusted Watch projection, including resolved secrets.

The slot coordinates a producer and its waiting subscribers for one immutable
ring state. Implementing it with `ShardedLruCache` or `TinyUfoTtlCache` would
still require separate coordination for in-progress fills and ring invalidation.

Verify coalescing with multiple readers of the same window, checking clone and
serialization counts or shared allocation identity. Also exercise a different
cursor during the fill, a write or reset while the old fill is pending, a
dropped producer and an oversized successful batch.

## EventStore\<T\>

A ring buffer of recent resource-change events that also maintains a full resource snapshot.

```rust
pub struct EventStore<T> {
    capacity: usize,                    // ring-buffer capacity (min 10, default 200)
    cache: Vec<Option<WatcherEvent<T>>>, // ring buffer
    start_index: usize,                 // start of valid events
    end_index: usize,                   // next write position
    sync_version: u64,                  // current maximum version
    expire_sync_version: u64,           // last evicted event version
    watch_batch: WatchBatchCache,       // shared window for the current ring
    data: HashMap<String, T>,           // full resource snapshot (key → latest resource)
}
```

### Event Types

`WatcherEvent<T>` has three variants — `Add`, `Update`, `Delete` — each carrying the `sync_version` and resource data.

### Ring-buffer Mechanics

- On write, `end_index` advances; when the buffer is full, `start_index` advances (overwriting the oldest event)
- The `sync_version` of an overwritten event is recorded as `expire_sync_version`
- When a client requests `from_version < expire_sync_version`, a `TooOldVersion` error is returned, triggering a full client re-sync

### Write ordering

`ServerCache` holds the store write lock across version allocation and mutation.
`init_add` and `apply_event` return the assigned version to the caller for logging.
Callers cannot preassign a version before cleanup or lock acquisition. Ring order
therefore matches version order even when unrelated writes interleave. A delete
removes the live key and records the event in the bounded ring. The store keeps
no per-key version history. The per-kind worker still owns source reconciliation.

### Query Interface

| Method | Description |
|---|---|
| `prepare_json_watch(from)` | Validate the cursor and select the batch of events newer than `from` at the current head |
| `snapshot_owned()` | Return a full resource snapshot (cloned) |
| `get_by_key(key)` | Get a single resource by key |
| `init_add(resource)` | Init-phase write (does not enter the ring buffer) |

## WatchObj trait

An object-safe list/watch interface implemented by `ServerCache<T>`, allowing `ConfigSyncServer` to manage caches of different types uniformly.

```rust
pub trait WatchObj: Send + Sync {
    fn kind_name(&self) -> &'static str;
    fn list_json(&self) -> Result<(String, u64), String>;
    // O(1) version of the same store `list_json` serializes; the list
    // serialization cache uses `current_version() == cached.sync_version`
    // as its hit criterion.
    fn current_version(&self) -> u64;
    fn ready_version(&self) -> Option<u64>; // sampled under the readiness guard
    fn watch_json(&self, client_id: String, client_name: String, from_version: u64)
        -> mpsc::Receiver<WatchResponseSimple>;
    fn is_ready(&self) -> bool;
    fn set_ready(&self);
    fn set_not_ready(&self);
    fn clear(&self);
}
```

`ServerCache<T>` returns a JSON string and version from `list_json()`. The
`watch_json()` response carries shared JSON bytes and the upper version of the batch.

## ConfigSyncServer

The gRPC configuration sync server. It owns all WatchObjs and provides a unified list/watch API.

```rust
pub struct ConfigSyncServer {
    server_id: String,                                      // opaque serving generation (UUIDv4)
    watch_objects: RwLock<HashMap<String, Arc<dyn WatchObj>>>, // WatchObjs registered by kind
    client_registry: Arc<ClientRegistry>,                    // registry of connected Gateway instances
    list_cache: RwLock<HashMap<String, Arc<KindListCache>>>, // per-kind versioned cache of serialized list responses, used only by list_sync_cached
}
```

### server_id

A random UUID string generated when a ConfigSyncServer instance is
created and attached to list/watch responses. Rebuild/reload creates a new server
instance and therefore a new ID; there is no production `regenerate_server_id()` API.

### WatchObj Registration

After the expected processors finish initialization, the center obtains the
runtime registry's complete WatchObj set and calls `ConfigSyncServer::register_all`.
The single-object `register_watch_obj` helper is test-only. Readiness is checked
before batch publication so clients never observe a partially registered kind set.

### list/watch Operations

| Operation | Flow |
|---|---|
| `list(kind)` | Look up the WatchObj → call `list_json()` → return `ListDataSimple { data, sync_version, server_id }`. Uncached; used only by the Admin `/configserver` path. |
| `list_sync_cached(kind)` | Share serialized snapshot bytes per kind and version across gRPC List and federation. The gRPC wrapper `list_grpc_cached` also shares the encoded result and applies the transport payload limit. |
| `watch(kind, client_id, ...)` | Look up the WatchObj → call `watch_json()` → start a transformation task that attaches `server_id` → return `mpsc::Receiver<EventDataSimple>` |

The watch operation spawns a tokio task that converts `WatchResponseSimple` to `EventDataSimple` (attaching `server_id`) so clients can detect server restarts.

`list_sync_cached` forks on `edgion_resources::redact::redact_active()`: a redacting caller (the Admin path) is routed to the uncached `list()` instead, so real cached bytes can never leak through admin redaction and redacted bytes can never poison the cache. `clear_all()` drops all `list_cache` entries alongside the WatchObj data.

### State Management

| Method | Description |
|---|---|
| `not_ready_kinds()` | Return the list of kinds that are not yet ready |
| `clear_all()` | Clear data in all caches |

Lifecycle reset belongs to the ConfCenter and `ControllerRuntime`, not to a
`ConfigSyncServer::reset_for_relink` method.

## Full Data Flow

```
K8s API / FileSystem / Etcd
        │
        ▼
  ConfCenter (watcher)
        │
        ▼
  ResourceProcessor.process_resource()    ← 11-step processing pipeline
        │
        ▼
  ServerCache.apply_change()              ← assign sync_version, write to EventStore
        │
        ▼
  Notify.notify_waiters()                 ← wake all watcher tasks
        │
        ▼
  Watcher Task → mpsc::channel            ← send incremental events
        │
        ▼
  ConfigSyncServer.watch()                ← attach server_id
        │
        ▼
  gRPC Stream → Gateway                  ← Gateway instance receives configuration changes
```
