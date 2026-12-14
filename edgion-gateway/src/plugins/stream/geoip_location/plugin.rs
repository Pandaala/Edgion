//! `GeoIpLocation` stream plugin for L4 stream lifecycles.
//!
//! Listener attachment runs at Stage 1. TCP/UDP route
//! attachments run at their respective lifecycle points.
//!
//! Same config shape and matching core as the HTTP `GeoIpLocation`
//! (`edgion_resources::resources::edgion_plugins::plugin_configs::GeoIpLocationConfig`),
//! with `RemoteIp` available only at TCPRoute admission.
//!
//! Unlike the HTTP side, stream lifecycles do not populate an HTTP access-log
//! `geo` block, so L4 configuration must include at least one allow or deny rule
//! group; rule-less parse-only configuration is rejected because nothing would
//! consume the resolved facts. Resolve each distinct address at most once.
//! CIDR-only rule sets perform zero lookups. GeoIP denials are reported via
//! `edgion_geoip_denied_total{layer,reason}`. A listener Stage 1 denial is
//! otherwise metric-only, including on TLS listeners. TCP/UDP route denials retain their
//! canonical protocol logs, but those records contain neither GeoIP facts nor
//! the sensitive Geo denial reason.

use async_trait::async_trait;

use crate::geoip::{GeoIpProvider, GeoLookup};
use crate::observe::metrics::record_geoip_denied;
use crate::plugins::common::geo_ip_refs::CompiledGeoIpRefs;
use crate::plugins::runtime::edgion_config_data::capture_global_edgion_config_data_snapshot;
use crate::plugins::stream::stream_plugin_trait::{StreamContext, StreamPlugin, StreamPluginResult};
use edgion_resources::refs::ip_list_fields::BoundGeoIpEntry;
use edgion_resources::resources::edgion_plugins::plugin_configs::{
    GeoDecision, GeoDimFacts, GeoIpLocationConfig, GeoRuleContext, GeoRuleSource,
};

const PLUGIN_NAME: &str = "GeoIpLocation";

fn dim_facts(lookup: Option<&GeoLookup>) -> GeoDimFacts<'_> {
    let Some(GeoLookup::Found(info)) = lookup else {
        return GeoDimFacts::default();
    };
    GeoDimFacts {
        country: info.country_iso.as_deref(),
        continent: info.continent.as_deref(),
        subdivision: info.subdivision.as_deref(),
        city: info.city.as_deref(),
    }
}

pub struct GeoIpLocationStreamPlugin {
    config: GeoIpLocationConfig,
    needs_direct_facts: bool,
    needs_remote_facts: bool,
    uses_remote: bool,
    refs: CompiledGeoIpRefs,
}

impl GeoIpLocationStreamPlugin {
    /// Validate the private geographic rule copy and bind the original CIDR fields.
    pub fn from_bound(entry: BoundGeoIpEntry<'_>) -> Result<Self, String> {
        let mut config = entry.config().clone();
        config.validate_and_init(true)?;
        let refs = CompiledGeoIpRefs::from_stream(entry)
            .map_err(|_| "GeoIpLocation owning IP references are invalid".to_string())?;
        let needs_direct_facts = config.source_needs_geo_facts(GeoRuleSource::DirectPeerIp);
        let needs_remote_facts = config.source_needs_geo_facts(GeoRuleSource::RemoteIp);
        let uses_remote = config.source_is_used(GeoRuleSource::RemoteIp);
        CompiledGeoIpRefs::sanitize(&mut config);
        Ok(Self {
            config,
            needs_direct_facts,
            needs_remote_facts,
            uses_remote,
            refs,
        })
    }
}

#[async_trait]
impl StreamPlugin for GeoIpLocationStreamPlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn requires_remote_ip(&self) -> bool {
        self.uses_remote
    }

    async fn on_connection(&self, ctx: &StreamContext) -> StreamPluginResult {
        if self.uses_remote && ctx.remote_ip.is_none() {
            return StreamPluginResult::Deny("stream:remote_ip_unavailable".into());
        }
        let view = self.refs.has_refs().then(capture_global_edgion_config_data_snapshot);
        if let Some(reason) = view.as_ref().and_then(|view| self.refs.check_in(view).err()) {
            record_geoip_denied(ctx.layer, "ref_unavailable");
            return StreamPluginResult::DenyIpList(reason);
        }
        // No parse-only branch here: `check_fields(true)` rejects a rule-less
        // L4 config at admission, because there is no L4 access log for a
        // resolved location to reach. Every config that gets this far has at
        // least one rule group.

        // A CIDR-only config needs no GeoIP database at all — skip the lookup
        // (and the Unavailable fail-open/close branch below) entirely when no
        // configured rule actually needs resolved dimensions.
        let direct = self
            .needs_direct_facts
            .then(|| GeoIpProvider::global().lookup(ctx.direct_peer_ip));
        let share_lookup = self.needs_remote_facts && direct.is_some() && ctx.remote_ip == Some(ctx.direct_peer_ip);
        let remote = ctx
            .remote_ip
            .filter(|_| self.needs_remote_facts && !share_lookup)
            .map(|ip| GeoIpProvider::global().lookup(ip));
        let failed = matches!(direct, Some(GeoLookup::Failed)) || matches!(remote, Some(GeoLookup::Failed));
        let unavailable =
            matches!(direct, Some(GeoLookup::Unavailable)) || matches!(remote, Some(GeoLookup::Unavailable));

        if failed || unavailable {
            let fail_open = self.config.fail_open.unwrap_or(false);
            if fail_open {
                return StreamPluginResult::Allow;
            }
            let reason = if failed { "lookup_failed" } else { "db_unavailable" };
            record_geoip_denied(ctx.layer, reason);
            return StreamPluginResult::Deny(
                if failed {
                    "geo:deny:lookup-failed"
                } else {
                    "geo:deny:db-unavailable"
                }
                .into(),
            );
        }

        let rule_ctx = GeoRuleContext {
            direct_peer_ip: Some(ctx.direct_peer_ip),
            direct_peer: dim_facts(direct.as_ref()),
            remote_ip: ctx.remote_ip,
            remote: dim_facts(if share_lookup { direct.as_ref() } else { remote.as_ref() }),
        };

        match self.config.decide(&rule_ctx, |side, group, rule, ip| {
            view.as_ref()
                .is_some_and(|view| self.refs.contains_in(view, side, group, rule, ip))
        }) {
            GeoDecision::Allow => StreamPluginResult::Allow,
            GeoDecision::Deny => {
                // The documented `reason` label enum has no distinct bucket for
                // "defaultAction: Deny with nothing configured to explain why" —
                // fold that (rare, degenerate) case into `deny_country` too
                // rather than adding an undeclared fourth reason value.
                // Without an allow group, both a deny hit and the deny default
                // have the same reason; no second rule traversal is needed.
                let (reason, denial) = if self.config.allow_rule_groups.is_empty()
                    || self.config.denies(&rule_ctx, |side, group, rule, ip| {
                        view.as_ref()
                            .is_some_and(|view| self.refs.contains_in(view, side, group, rule, ip))
                    }) {
                    ("deny_country", "geo:deny:deny_country")
                } else {
                    ("allow_miss", "geo:deny:allow_miss")
                };
                record_geoip_denied(ctx.layer, reason);
                StreamPluginResult::Deny(denial.into())
            }
        }
    }
}

#[cfg(test)]
// See the identical note in the HTTP `GeoIpLocation` plugin's test module:
// the lock must stay held through the plugin call to actually serialize
// against `GeoIpProvider::global()`.
#[allow(clippy::await_holding_lock)]
#[path = "../../../../tests/unit/plugins/stream/geoip_location/plugin_test.rs"]
mod tests;
