//! Read-only admin snapshots used to compare one declared Gateway fleet.
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub struct SampleQuery {
    #[serde(deserialize_with = "validated_sample")]
    pub sample: String,
}

fn validated_sample<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    uuid::Uuid::parse_str(&text).map_err(|_| serde::de::Error::custom("expected a UUID challenge"))?;
    Ok(text)
}

impl SampleQuery {
    pub fn fresh() -> Self {
        Self {
            sample: uuid::Uuid::new_v4().to_string(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ControllerSnapshot {
    pub sample: String,
    pub server_id: String,
    pub versions: BTreeMap<String, u64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct GatewaySnapshot {
    pub sample: String,
    pub instance_id: String,
    pub kinds: BTreeMap<String, KindObservation>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KindObservation {
    pub state: ApplyState,
    /// Generation of the last complete publication.
    pub server_id: Option<String>,
    pub applied_version: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyState {
    Watching,
    #[default]
    Syncing,
    Failed,
}
