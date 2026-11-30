use crate::cli::client::{EdgionClient, REQUEST_TIMEOUT};
use crate::cli::print_report;
use anyhow::{ensure, Context, Result};
use clap::Args;
use edgion_common::conf_sync::inspection::{ApplyState, ControllerSnapshot, GatewaySnapshot, SampleQuery};
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::time::{timeout_at, Instant};
use url::Url;
use zeroize::Zeroizing;

#[derive(Args, Debug)]
pub struct FleetArgs {
    /// Direct Gateway admin origin; repeat for each replica. Uses EDGION_GATEWAY_ADMIN_TOKEN.
    #[arg(long = "gateway", required = true, value_name = "ORIGIN")]
    gateways: Vec<String>,
    /// Exact sync kind (e.g. HTTPRoute); repeat for each expected kind.
    #[arg(long = "kind", required = true, value_name = "KIND")]
    kinds: Vec<String>,
}

fn origin(input: &str) -> Result<String> {
    let url = Url::parse(input).map_err(|_| anyhow::anyhow!("invalid HTTP(S) origin"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected an HTTP(S) origin without credentials, path, query or fragment"
    );
    Ok(url.origin().ascii_serialization())
}

async fn baseline(client: &EdgionClient) -> Result<ControllerSnapshot> {
    let sample = SampleQuery::fresh().sample;
    let snapshot: ControllerSnapshot = client.sync_status(&sample).await?;
    ensure!(snapshot.sample == sample, "stale Controller sample");
    ensure!(!snapshot.server_id.is_empty(), "missing Controller generation");
    Ok(snapshot)
}

async fn observe(client: EdgionClient) -> Result<GatewaySnapshot> {
    let sample = SampleQuery::fresh().sample;
    let snapshot: GatewaySnapshot = client.sync_status(&sample).await?;
    ensure!(snapshot.sample == sample, "stale Gateway sample");
    ensure!(!snapshot.instance_id.is_empty(), "missing Gateway identity");
    Ok(snapshot)
}

async fn sample_gateways(
    controller: &EdgionClient,
    peers: &[String],
    token: &str,
    deadline: Instant,
) -> Vec<Result<GatewaySnapshot>> {
    let mut samples: Vec<_> = peers
        .iter()
        .map(|_| Err(anyhow::anyhow!("sampling deadline exceeded")))
        .collect();
    let mut pending = stream::iter(peers.iter().enumerate())
        .map(|(index, peer)| {
            let client = controller.gateway_peer(peer.clone(), token);
            async move { (index, observe(client).await) }
        })
        .buffer_unordered(8);
    while let Ok(Some((index, observation))) = timeout_at(deadline, pending.next()).await {
        samples[index] = observation;
    }
    samples
}

impl FleetArgs {
    pub(crate) fn peers(&self, controller: Option<&str>) -> Result<Vec<String>> {
        let controller = origin(controller.unwrap_or("http://localhost:12101"))?;
        let peers = self.gateways.iter().map(|s| origin(s)).collect::<Result<Vec<_>>>()?;
        let unique: BTreeSet<_> = peers.iter().collect();
        ensure!(unique.len() == peers.len(), "duplicate Gateway origin");
        ensure!(
            !peers.contains(&controller),
            "Controller and Gateway origins must be distinct"
        );
        ensure!(
            self.kinds.iter().all(|s| !s.is_empty())
                && self.kinds.iter().collect::<BTreeSet<_>>().len() == self.kinds.len(),
            "expected distinct, nonempty kind names"
        );
        Ok(peers)
    }

    pub(crate) async fn inspect(&self, controller: &EdgionClient, peers: Vec<String>) -> Result<()> {
        let token = std::env::var("EDGION_GATEWAY_ADMIN_TOKEN")
            .ok()
            .map(Zeroizing::new)
            .context("set EDGION_GATEWAY_ADMIN_TOKEN to the Gateway admin credential")?;
        let token = token.trim();
        ensure!(
            !token.is_empty(),
            "set EDGION_GATEWAY_ADMIN_TOKEN to the Gateway admin credential"
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        let first = baseline(controller).await.context("could not sample Controller")?;
        // Leave one full request timeout for the closing Controller sample.
        let samples = sample_gateways(controller, &peers, token, deadline - REQUEST_TIMEOUT).await;
        let mut counts = BTreeMap::new();
        for snapshot in samples.iter().flatten() {
            *counts.entry(snapshot.instance_id.clone()).or_insert(0usize) += 1;
        }
        let last = timeout_at(deadline, baseline(controller)).await;
        let baseline_status = match &last {
            Err(_) => "sampling deadline exceeded",
            Ok(Err(_)) => "closing Controller sample unavailable",
            Ok(Ok(last)) if last.server_id != first.server_id => "Controller generation changed",
            Ok(Ok(last)) if self.kinds.iter().any(|k| last.versions.get(k) != first.versions.get(k)) => {
                "Controller target changed"
            }
            _ => "stable",
        };
        let targets: BTreeMap<_, _> = self.kinds.iter().map(|k| (k, first.versions.get(k))).collect();
        let mut converged = baseline_status == "stable";
        let mut rows = Vec::new();
        for (peer, sample) in peers.into_iter().zip(samples) {
            let snapshot = sample.as_ref().ok();
            let duplicate = snapshot.is_some_and(|s| counts[&s.instance_id] > 1);
            let mut kinds = BTreeMap::new();
            for kind in &self.kinds {
                let observation = snapshot.and_then(|s| s.kinds.get(kind));
                let status = match (first.versions.get(kind), observation) {
                    _ if snapshot.is_none() => "unavailable",
                    _ if duplicate => "duplicate_instance",
                    (None, _) => "missing_controller_kind",
                    (_, None) => "missing_gateway_kind",
                    (_, Some(o)) if o.state == ApplyState::Failed => "failed",
                    (_, Some(o)) if o.state == ApplyState::Syncing => "syncing",
                    _ if baseline_status != "stable" => "unstable_baseline",
                    (_, Some(o)) if o.server_id.as_deref() != Some(first.server_id.as_str()) => "generation_mismatch",
                    (Some(v), Some(o)) => match o.applied_version {
                        None => "unknown_version",
                        Some(applied) if applied == *v => "converged",
                        Some(applied) if applied < *v => "behind",
                        Some(_) => "ahead",
                    },
                };
                converged &= status == "converged";
                kinds.insert(kind, json!({"status":status, "observed":observation}));
            }
            rows.push(json!({"gateway":peer, "instance_id":snapshot.map(|s| &s.instance_id),
                "error": sample.as_ref().err().map(ToString::to_string), "kinds":kinds}));
        }
        let report: Value = json!({"converged":converged, "server_id": first.server_id,
            "baseline":baseline_status, "target_versions":targets, "gateways":rows});
        print_report(&report)?;
        ensure!(converged, "fleet convergence was not confirmed");
        Ok(())
    }
}
