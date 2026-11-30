use anyhow::{anyhow, ensure, Result};
use clap::Args;
use edgion_resources::{route_status::PublishedRouteStatus, ResourceKind};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::cli::client::EdgionClient;

#[derive(Args, Debug)]
pub struct RouteStatusArgs {
    /// HTTPRoute, GRPCRoute, TCPRoute, TLSRoute or UDPRoute (case-insensitive)
    #[arg(value_parser = route_kind)]
    kind: ResourceKind,
    /// Name of the Route
    #[arg(value_parser = clap::builder::NonEmptyStringValueParser::new())]
    name: String,
    /// Namespace of the Route (defaults to default)
    #[arg(short, long, conflicts_with = "bare", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    namespace: Option<String>,
    /// Select a native cache entry with no metadata.namespace
    #[arg(long)]
    bare: bool,
}

fn route_kind(value: &str) -> Result<ResourceKind, &'static str> {
    ResourceKind::from_kind_name(value)
        .filter(|kind| kind.is_gateway_api_route())
        .ok_or("expected HTTPRoute, GRPCRoute, TCPRoute, TLSRoute or UDPRoute")
}

#[derive(Deserialize)]
struct CacheResponse {
    success: bool,
    data: PublishedRouteStatus,
}

impl RouteStatusArgs {
    pub(crate) async fn report(&self, client: &EdgionClient) -> Result<Value> {
        let kind = self.kind.as_str();
        let namespace = if self.bare {
            None
        } else {
            Some(self.namespace.as_deref().unwrap_or("default"))
        };
        let mut response = client
            .route_status(self.kind, namespace, &self.name)
            .await
            .map_err(|_| anyhow!("Controller cache connection failed"))?;
        let mut report = json!({
            "source": "controllerPublishedCache", "kind": kind,
            "namespace": namespace, "name": self.name,
        });
        if response.status() == StatusCode::NOT_FOUND
            && response
                .headers()
                .get(edgion_resources::constants::CACHE_NOT_FOUND_HEADER)
                .is_some_and(|value| value == "true")
        {
            ensure!(
                response
                    .chunk()
                    .await
                    .map_err(|_| anyhow!("Controller cache read interrupted"))?
                    .is_none(),
                "unexpected Controller cache 404 response"
            );
            report["state"] = json!("notInCache");
            return Ok(report);
        }
        ensure!(
            response.status() == StatusCode::OK,
            "Controller cache query failed (HTTP {})",
            response.status()
        );
        const MAX_BYTES: usize = 10 * 1024 * 1024;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow!("Controller cache read interrupted"))?
        {
            ensure!(
                chunk.len() <= MAX_BYTES - body.len(),
                "Controller cache response too large"
            );
            body.extend_from_slice(&chunk);
        }
        let envelope: CacheResponse =
            serde_json::from_slice(&body).map_err(|_| anyhow!("invalid Controller cache response"))?;
        let route = envelope.data;
        ensure!(
            envelope.success
                && route.kind == kind
                && route.metadata.name == self.name
                && route.metadata.namespace.as_deref() == namespace,
            "unexpected Controller cache response"
        );
        match route.status {
            None => report["state"] = json!("noStatus"),
            Some(status) => {
                report["state"] = json!(if status.parents.is_empty() {
                    "noParents"
                } else {
                    "reported"
                });
                report["parents"] = json!(status.parents);
            }
        }
        Ok(report)
    }
}
