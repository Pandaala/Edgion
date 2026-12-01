/// List data response structure
#[derive(Debug, Clone)]
pub struct ListData<T> {
    pub data: Vec<T>,
    pub sync_version: u64,
}

impl<T> ListData<T> {
    pub fn new(data: Vec<T>, sync_version: u64) -> Self {
        Self { data, sync_version }
    }
}

/// Event type enumeration
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EventType {
    Update,
    Delete,
    Add,
}

/// Watcher event structure
#[derive(Debug, Clone, serde::Serialize)]
pub struct WatcherEvent<T> {
    #[serde(rename = "type")]
    pub event_type: EventType,
    pub sync_version: u64,
    pub data: T,
}
