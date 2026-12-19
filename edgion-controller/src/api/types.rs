use super::secret_view;
use crate::api::common::map_writer_error;
use crate::conf_mgr::{CenterLifeCycle, ConfCenter, ConfMgr, ConfWriterError, ControllerRuntime, SchemaValidator};
use crate::conf_sync::conf_server::ConfigSyncServer;
use axum::http::StatusCode;
use edgion_resources::ResourceKind;
use std::sync::Arc;

/// Admin state containing ConfMgr and SchemaValidator
pub struct AdminState {
    pub conf_mgr: Arc<ConfMgr>,
    pub schema_validator: Arc<SchemaValidator>,
}

impl AdminState {
    /// Returns `Ok(Arc<ConfigSyncServer>)` if ready, `Err(503)` if not ready.
    pub fn config_sync_server(&self) -> Result<Arc<ConfigSyncServer>, StatusCode> {
        self.conf_mgr
            .config_sync_server()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)
    }

    /// A retired generation can clear and repopulate the same runtime during an inspection.
    pub(super) fn ensure_current_server(&self, observed: &Arc<ConfigSyncServer>) -> Result<(), StatusCode> {
        if !Arc::ptr_eq(observed, &self.config_sync_server()?) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(())
    }

    /// Get the ConfCenter from ConfMgr
    pub fn conf_center(&self) -> Arc<dyn ConfCenter> {
        self.conf_mgr.conf_center()
    }

    /// Return the FileSystem PathRegistry, if this controller runs in FileSystem mode.
    /// Returns `None` in Kubernetes mode.
    pub fn conf_dir_registry(&self) -> Option<Arc<crate::conf_mgr::conf_center::file_system::PathRegistry>> {
        self.conf_center().conf_dir_registry()
    }

    /// Get the ControllerRuntime for direct table access
    pub fn runtime(&self) -> Arc<ControllerRuntime> {
        self.conf_mgr.runtime()
    }

    /// Return a complete processed runtime snapshot for effective-state APIs.
    /// Raw storage is intentionally not used because it lacks Controller-derived
    /// fields and internal reference authorization results.
    ///
    /// The snapshot is **unredacted** and may contain controller-resolved
    /// credentials — project the specific non-secret fields you need out of it
    /// and never return it to a client as-is. See `ProcessorObj::list_cached_json`
    /// for the full secret-boundary rationale.
    pub fn runtime_list_resources(&self, kind: ResourceKind) -> Result<Vec<serde_json::Value>, StatusCode> {
        let runtime = self.runtime();
        let processor = runtime
            .processor_registry
            .get(kind.as_str())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if !processor.is_ready() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(processor.list_cached_json())
    }

    pub fn is_ready(&self) -> bool {
        self.conf_mgr.is_ready()
    }

    /// Check if running in Kubernetes mode
    pub fn is_k8s_mode(&self) -> bool {
        self.conf_mgr.is_k8s_mode()
    }

    // ==================== ConfCenter Methods (Storage Layer) ====================
    // Used by /api/v1/... endpoints - reads directly from storage

    /// List all resources of a kind from storage (via ConfCenter)
    pub async fn center_list_resources(
        &self,
        kind: ResourceKind,
        opts: Option<crate::conf_mgr::ListOptions>,
    ) -> Result<(Vec<serde_json::Value>, Option<String>), StatusCode> {
        let api = self.conf_center();
        let kind_str = kind.as_str();

        let result = source_read(api.get_list_by_kind(kind_str, opts)).await?;

        let continue_token = result.continue_token;

        // Parse YAML/JSON content to Vec<Value>
        let values: Vec<serde_json::Value> = result
            .items
            .into_iter()
            .map(|entry| {
                crate::conf_mgr::conf_center::source_query::document(&entry)
                    .map(|value| secret_view::project(kind, value))
                    .map_err(map_writer_error)
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok((values, continue_token))
    }

    /// List resources of a kind in a specific namespace from storage (via ConfCenter)
    pub async fn center_list_resources_namespaced(
        &self,
        kind: ResourceKind,
        namespace: &str,
        opts: Option<crate::conf_mgr::ListOptions>,
    ) -> Result<(Vec<serde_json::Value>, Option<String>), StatusCode> {
        let api = self.conf_center();
        let kind_str = kind.as_str();

        let result = source_read(api.get_list_by_kind_ns(kind_str, namespace, opts)).await?;

        let continue_token = result.continue_token;

        // Parse YAML/JSON content to Vec<Value>
        let values: Vec<serde_json::Value> = result
            .items
            .into_iter()
            .map(|entry| {
                crate::conf_mgr::conf_center::source_query::document(&entry)
                    .map(|value| secret_view::project(kind, value))
                    .map_err(map_writer_error)
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok((values, continue_token))
    }

    /// List metadata-only keys by kind from storage (via ConfCenter).
    ///
    /// Parallel to `center_list_resources`. Used by `/api/v1/keys/...` handlers.
    /// Consumers needing `spec` (Dashboard list pages, Topology, diagnostics)
    /// stay on `center_list_resources*`.
    pub async fn center_list_keys(
        &self,
        kind: ResourceKind,
        opts: Option<crate::conf_mgr::ListOptions>,
    ) -> Result<(Vec<crate::conf_mgr::conf_center::traits::ResourceKey>, Option<String>), StatusCode> {
        let api = self.conf_center();
        let kind_str = kind.as_str();

        let result = source_read(api.list_keys_by_kind(kind_str, opts)).await?;

        Ok((secret_view::project_keys(kind, result.items), result.continue_token))
    }

    /// List metadata-only keys by kind+namespace from storage (via ConfCenter).
    pub async fn center_list_keys_namespaced(
        &self,
        kind: ResourceKind,
        namespace: &str,
        opts: Option<crate::conf_mgr::ListOptions>,
    ) -> Result<(Vec<crate::conf_mgr::conf_center::traits::ResourceKey>, Option<String>), StatusCode> {
        let api = self.conf_center();
        let kind_str = kind.as_str();

        let result = source_read(api.list_keys_by_kind_ns(kind_str, namespace, opts)).await?;

        Ok((secret_view::project_keys(kind, result.items), result.continue_token))
    }

    /// Get a specific resource by namespace and name from storage (via ConfCenter)
    pub async fn center_get_resource(
        &self,
        kind: ResourceKind,
        namespace: &str,
        name: &str,
    ) -> Result<Option<serde_json::Value>, StatusCode> {
        self.center_get_source(kind, Some(namespace), name).await
    }

    /// Get a cluster-scoped original source object under the same bounded path.
    pub async fn center_get_cluster_resource(
        &self,
        kind: ResourceKind,
        name: &str,
    ) -> Result<Option<serde_json::Value>, StatusCode> {
        self.center_get_source(kind, None, name).await
    }

    async fn center_get_source(
        &self,
        kind: ResourceKind,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<Option<serde_json::Value>, StatusCode> {
        let api = self.conf_center();
        source_read(async {
            let content = match api.get_source_one(kind.as_str(), namespace, name).await {
                Ok(content) => content,
                Err(ConfWriterError::NotFound(_)) => return Ok(None),
                Err(error) => return Err(error),
            };
            crate::conf_mgr::conf_center::source_query::document(&crate::conf_mgr::conf_center::traits::ConfEntry {
                kind: kind.as_str().into(),
                namespace: namespace.map(str::to_owned),
                name: name.into(),
                content,
            })
            .map(|value| Some(secret_view::project(kind, value)))
        })
        .await
    }

    // ==================== ConfigSyncServer Methods (Cache Layer) ====================
    // Used by /configserver/... endpoints - reads from ServerCache

    /// List all resources of a kind from cache (via ConfigSyncServer)
    pub fn cache_list_resources(&self, kind: ResourceKind) -> Result<Vec<serde_json::Value>, StatusCode> {
        let server = self.config_sync_server()?;
        let kind_str = kind.as_str();

        // Redact resolved secret material in admin output. The struct->JSON
        // serialize (which runs the `redact_*` adapters) happens synchronously
        // inside `server.list()`; the guard is a thread-local RAII held across it.
        // conf_sync transport serialization runs on a different path (no guard),
        // so it still ships real values to the gateway.
        let result = {
            let _redact = edgion_resources::redact::AdminRedactGuard::new();
            server.list(kind_str)
        }
        .map_err(|e| {
            tracing::warn!(
                component = "admin_state",
                kind = kind_str,
                error = %e,
                "Failed to list resources from cache"
            );
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

        // Parse JSON data to Vec<Value>
        let values: Vec<serde_json::Value> = serde_json::from_slice(&result.data).map_err(|e| {
            tracing::warn!(
                component = "admin_state",
                kind = kind_str,
                error = %e,
                "Failed to parse list response from cache"
            );
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

        if kind == ResourceKind::Secret {
            return Ok(values
                .into_iter()
                .map(|value| secret_view::project(kind, value))
                .collect());
        }
        Ok(values)
    }

    /// Match the published identity exactly. None selects a bare native key.
    ///
    /// Cost: O(N) full serialize-then-parse via `cache_list_resources` plus a linear scan.
    /// Both the named resource GET and the route-status GET serve manual diagnostics.
    /// Bypassing the list by exposing `ServerCache::get_by_key` through `WatchObj` would
    /// expand a cross-cutting trait surface for no measurable benefit on this cold path.
    pub fn cache_get_resource(
        &self,
        kind: ResourceKind,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<Option<serde_json::Value>, StatusCode> {
        let all = self.cache_list_resources(kind)?;
        Ok(find_cache_identity(all, namespace, name))
    }

    /// Get a cluster-scoped resource by name from cache (via ConfigSyncServer)
    ///
    /// Cost: same O(N) full serialize-then-parse pattern as `cache_get_resource`, retained
    /// for the same reason — admin/diagnostic path only.
    pub fn cache_get_cluster_resource(
        &self,
        kind: ResourceKind,
        name: &str,
    ) -> Result<Option<serde_json::Value>, StatusCode> {
        let all = self.cache_list_resources(kind)?;

        let found = all
            .into_iter()
            .find(|v| v.get("metadata").and_then(|m| m.get("name")).and_then(|n| n.as_str()) == Some(name));

        Ok(found)
    }
}

fn find_cache_identity(
    resources: Vec<serde_json::Value>,
    namespace: Option<&str>,
    name: &str,
) -> Option<serde_json::Value> {
    resources.into_iter().find(|resource| {
        let meta = &resource["metadata"];
        meta["name"].as_str() == Some(name) && meta["namespace"].as_str() == namespace
    })
}

#[cfg(test)]
#[path = "../../tests/unit/api/types_test/cache_identity_tests.rs"]
mod cache_identity_tests;

/// Standard API response format used by the Controller Admin API.
#[derive(serde::Serialize)]
pub struct ApiResponse<T> {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Non-fatal advisories about the request (e.g. unrecognized config keys
    /// the schema does not know about). Empty on every
    /// existing call site, so it never appears in the serialized payload
    /// (`skip_serializing_if`) and existing consumers see an unchanged shape.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl<T> ApiResponse<T> {
    pub fn ok_body(data: T) -> Self {
        Self {
            success: true,
            data: Some(data),
            error: None,
            warnings: Vec::new(),
        }
    }

    /// Same as [`Self::ok_body`], but attaches non-fatal warnings for the
    /// caller to surface. The write itself already succeeded — this never
    /// changes `success` or the status code (warn-not-reject policy).
    pub fn ok_body_with_warnings(data: T, warnings: Vec<String>) -> Self {
        Self {
            success: true,
            data: Some(data),
            error: None,
            warnings,
        }
    }

    pub fn err_body(message: String) -> Self {
        Self {
            success: false,
            data: None,
            error: Some(message),
            warnings: Vec::new(),
        }
    }
}

/// List response format with pagination support.
#[derive(serde::Serialize)]
pub struct ListResponse<T> {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Vec<T>>,
    pub count: usize,
    /// Token for fetching the next page. Absent when this is the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continue_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl<T> ListResponse<T> {
    pub fn success(data: Vec<T>) -> Self {
        Self::success_with_token(data, None)
    }

    pub fn success_with_token(data: Vec<T>, continue_token: Option<String>) -> Self {
        let count = data.len();
        Self {
            success: true,
            data: Some(data),
            count,
            continue_token,
            error: None,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/api/types_test/api_response_warnings_tests.rs"]
mod api_response_warnings_tests;

#[cfg(test)]
#[path = "../../tests/unit/api/types_test/cache_redact_tests.rs"]
mod cache_redact_tests;

static SOURCE_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);

/// Bound API work. Blocking backends additionally retain their own task permit.
pub(super) async fn source_read<T>(
    work: impl std::future::Future<Output = Result<T, ConfWriterError>>,
) -> Result<T, axum::http::StatusCode> {
    let _permit = SOURCE_READS
        .try_acquire()
        .map_err(|_| axum::http::StatusCode::TOO_MANY_REQUESTS)?;
    tokio::time::timeout(crate::conf_mgr::conf_center::source_query::SOURCE_TIMEOUT, work)
        .await
        .map_err(|_| axum::http::StatusCode::GATEWAY_TIMEOUT)?
        .map_err(crate::api::common::map_writer_error)
}
