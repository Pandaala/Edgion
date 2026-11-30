//! Diagnostic projection of a Route in the Controller's published cache.

use crate::resources::common::ParentReference;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
pub struct PublishedRouteStatus {
    pub kind: String,
    pub metadata: RouteIdentity,
    pub status: Option<RouteStatus>,
}

#[derive(Deserialize, Serialize)]
pub struct RouteIdentity {
    pub name: String,
    pub namespace: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct RouteStatus {
    pub parents: Vec<ParentStatus>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParentStatus {
    parent_ref: ParentReference,
    controller_name: String,
    conditions: Vec<ConditionSummary>,
}

#[derive(Deserialize, Serialize)]
struct ConditionSummary {
    #[serde(rename = "type")]
    condition_type: String,
    status: String,
    reason: String,
}
