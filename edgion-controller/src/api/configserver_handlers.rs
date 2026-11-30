//! ConfigServer handlers for edgion-cli `--target server` support
//!
//! These handlers provide read-only access to ConfigSyncServer cache data,
//! with response format compatible with Gateway's `/configclient/` API.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use edgion_resources::route_status::PublishedRouteStatus;
use serde::Deserialize;
use std::sync::Arc;

use super::bounded_json::BoundedJson;
use super::common::parse_kind;
use super::types::{AdminState, ApiResponse, ListResponse};

/// Query parameters for resource lookup
#[derive(Deserialize)]
pub struct ResourceQuery {
    pub namespace: Option<String>,
    pub name: Option<String>,
}

/// List all resources of a kind from ConfigSyncServer cache
/// GET /configserver/{kind}/list
pub async fn list_resources(
    State(state): State<Arc<AdminState>>,
    Path(kind_str): Path<String>,
) -> Result<Json<ListResponse<serde_json::Value>>, StatusCode> {
    let kind = parse_kind(&kind_str).map_err(|_| StatusCode::BAD_REQUEST)?;
    let data = state.cache_list_resources(kind)?;
    Ok(Json(ListResponse::success(data)))
}

/// Get a single resource from ConfigSyncServer cache by namespace and name
/// GET /configserver/{kind}?namespace=xxx&name=xxx
pub async fn get_resource(
    State(state): State<Arc<AdminState>>,
    Path(kind_str): Path<String>,
    Query(query): Query<ResourceQuery>,
) -> Result<Response, StatusCode> {
    let Some(name) = query.name else {
        return Err(StatusCode::BAD_REQUEST);
    };

    let kind = parse_kind(&kind_str).map_err(|_| StatusCode::BAD_REQUEST)?;

    // Use AdminState's cache methods (reads from ServerCache)
    let resource = match &query.namespace {
        Some(ns) => state.cache_get_resource(kind, Some(ns), &name)?,
        None => state.cache_get_cluster_resource(kind, &name)?,
    };

    Ok(match resource {
        Some(r) => Json(ApiResponse::ok_body(r)).into_response(),
        None => cache_miss(),
    })
}

fn cache_miss() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(edgion_resources::constants::CACHE_NOT_FOUND_HEADER, "true")],
    )
        .into_response()
}

/// Read only the named Route's identity and parent conditions from the published cache.
pub async fn get_route_status(
    State(state): State<Arc<AdminState>>,
    Path(kind_str): Path<String>,
    Query(query): Query<ResourceQuery>,
) -> Result<Response, StatusCode> {
    let kind = parse_kind(&kind_str).map_err(|_| StatusCode::BAD_REQUEST)?;
    let name = query.name.ok_or(StatusCode::BAD_REQUEST)?;
    if !kind.is_gateway_api_route() || name.is_empty() || query.namespace.as_deref() == Some("") {
        return Err(StatusCode::BAD_REQUEST);
    }
    route_status_response(state.cache_get_resource(kind, query.namespace.as_deref(), &name)?)
}

fn route_status_response(resource: Option<serde_json::Value>) -> Result<Response, StatusCode> {
    let Some(resource) = resource else {
        return Ok(cache_miss());
    };
    let projection: PublishedRouteStatus =
        serde_json::from_value(resource).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(BoundedJson(ApiResponse::ok_body(projection)).into_response())
}

#[cfg(test)]
#[path = "../../tests/unit/api/configserver_handlers_test.rs"]
mod tests;
