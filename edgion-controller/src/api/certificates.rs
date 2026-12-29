use super::{bounded_json::BoundedJson, types::AdminState, ApiResponse};
use axum::{
    extract::{
        rejection::{PathRejection, QueryRejection},
        Path, Query, State,
    },
    http::StatusCode,
};
use edgion_common::certificate_diagnostics::{CertificatePage, CertificateQuery};
use std::sync::Arc;
use tokio::sync::Semaphore;

// Keep the permit in the worker even if the caller disconnects.
static READS: Semaphore = Semaphore::const_new(2);

pub(super) async fn inspect(
    State(state): State<Arc<AdminState>>,
    path: Result<Option<Path<(String, String)>>, PathRejection>,
    query: Result<Query<CertificateQuery>, QueryRejection>,
) -> Result<BoundedJson<ApiResponse<CertificatePage>>, StatusCode> {
    let path = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let query = query.for_path(path.map(|p| p.0)).ok_or(StatusCode::BAD_REQUEST)?;
    let server = state.config_sync_server()?;
    if !state.is_ready() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let permit = READS.try_acquire().map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let runtime = state.runtime();
    let page = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        runtime
            .secret_store
            .certificate_page(&query, jiff::Timestamp::now().as_second())
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    state.ensure_current_server(&server)?;
    let page = page.ok_or(StatusCode::PAYLOAD_TOO_LARGE)?;
    Ok(BoundedJson(ApiResponse::ok_body(page)))
}
