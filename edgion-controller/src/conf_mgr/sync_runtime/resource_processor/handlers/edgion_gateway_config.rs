//! EdgionGatewayConfig Handler
//!
//! Handles EdgionGatewayConfig resources with Gateway API standard status management.

use crate::conf_mgr::sync_runtime::resource_processor::credential::egc_tls;
use crate::conf_mgr::sync_runtime::resource_processor::{
    accepted_condition, condition_false, condition_types, update_condition, HandlerContext, ProcessResult,
    ProcessorHandler, ResourceRef,
};
use edgion_resources::prelude_resources::EdgionGatewayConfig;
use edgion_resources::refs::condition_fields::PreparedConditionReferences;
use edgion_resources::resources::edgion_gateway_config::EdgionGatewayConfigStatus;
use edgion_resources::resources::refs::egc_tls_fields::PreparedEgcTlsReferences;
use edgion_resources::resources::refs::plugin_attachment_fields::HttpPluginAttachments;
use edgion_resources::ResourceKind;

use super::{gateway_class::GatewayClassOwnership, san_guard};

pub struct EdgionGatewayConfigHandler {
    ownership: GatewayClassOwnership,
}

impl EdgionGatewayConfigHandler {
    pub fn new(ownership: GatewayClassOwnership) -> Self {
        Self { ownership }
    }

    /// Class diagnostics use the raw EGC. Shared listener admission consumes its
    /// published existence, so only first publication or deletion must also wake Gateways.
    async fn notify_config_classes(&self, egc: &EdgionGatewayConfig, existence_changed: bool, ctx: &HandlerContext) {
        let Some(name) = egc.metadata.name.as_deref() else {
            return;
        };
        let classes = self.ownership.classes_using_config(ctx, |config| config == name);
        if existence_changed && !classes.is_empty() {
            super::gateway_class::requeue_class_gateways(ctx, |name| classes.iter().any(|class| class == name)).await;
        }
        for class in classes {
            ctx.requeue("GatewayClass", class).await;
        }
    }
}

#[async_trait::async_trait]
impl ProcessorHandler<EdgionGatewayConfig> for EdgionGatewayConfigHandler {
    fn preparse(&self, egc: &mut EdgionGatewayConfig, _ctx: &HandlerContext) -> Vec<String> {
        // Phase 1 guard: reject outbound TLS subjectAltNames/hostname on
        // EdgionGatewayConfig where SAN pinning enforcement is not yet implemented.
        let mut errors = san_guard::check_egc_san(egc);
        // dnsResolver `linkSysRef` and `servers` are mutually exclusive (the
        // structural CRD cannot express `oneOf`, so it is enforced here).
        if let Some(policy) = &egc.spec.downstream_tls {
            if let Err(error) = policy.validate() {
                errors.push(format!("downstreamTls: {error}"));
            }
        }
        errors.extend(egc.spec.validate_dns_resolver());
        errors.extend(egc.spec.validate_link_sys());
        errors.extend(egc.spec.validate_request_body());
        errors.extend(egc.spec.validate_retry());
        errors.extend(egc.spec.validate_forwarded_headers());
        errors.extend(egc.spec.validate_real_ip());
        let trust = PreparedConditionReferences::from_gateway_config(egc);
        if let Err(error) = trust.visit_gateway_ip(egc, |leaf| match leaf.references() {
            Ok(tokens) => {
                for (index, token) in tokens.enumerate() {
                    if let Err(error) = token.validated() {
                        errors.push(format!("realIp.trustedIpRefs[{index}]: {error}"));
                    }
                }
            }
            Err(error) => errors.push(format!("realIp: {error}")),
        }) {
            errors.push(format!("realIp: {error}"));
        }
        errors.extend(egc.spec.validate_preflight_policy());
        errors.extend(egc.spec.validate_plugin_policy());
        errors.extend(egc_tls::identity_errors(egc));
        errors.extend(
            HttpPluginAttachments::EgcGlobals(egc)
                .entries()
                .into_iter()
                .enumerate()
                .filter_map(|(index, reference)| {
                    reference
                        .err()
                        .map(|error| format!("globalPluginsRef[{index}]: {error}"))
                }),
        );
        // Cluster-scoped status must not depend on a deployment's namespace
        // visibility. Validate referenced early plugins on the consuming class.
        errors
    }

    async fn parse(&self, mut egc: EdgionGatewayConfig, ctx: &HandlerContext) -> ProcessResult<EdgionGatewayConfig> {
        let resource_ref = ResourceRef::new(
            ResourceKind::EdgionGatewayConfig,
            None,
            egc.metadata.name.clone().unwrap_or_default(),
        );
        ctx.secret_ref_manager().clear_value_refs(&resource_ref);
        ctx.runtime().cross_ns_ref_mgr.clear_value_refs(&resource_ref);
        ctx.runtime().plugin_ref_mgr.clear_value_refs(&resource_ref);
        let trust = PreparedConditionReferences::from_gateway_config(&egc);
        let _ = trust.visit_gateway_ip_mut(&mut egc, |leaf| {
            super::ip_list_refs::bind_condition(leaf, &resource_ref, ctx)
        });
        if let Some(field) = egc.spec.outbound_tls.as_mut() {
            field.resolved_ca_certificates = None;
            field.resolved_client_certificate = None;
        }
        let prepared = PreparedEgcTlsReferences::from_config(&egc);
        if prepared.bind(&egc).is_err() {
            return ProcessResult::Continue(egc);
        }
        for reference in HttpPluginAttachments::EgcGlobals(&egc).entries().into_iter().flatten() {
            ctx.runtime()
                .plugin_ref_mgr
                .add_ref(reference.into_key(), resource_ref.clone());
        }

        if let Ok(mut binding) = prepared.bind_mut(&mut egc) {
            let material = binding
                .references()
                .map(|references| egc_tls::resolve(ctx, &resource_ref, references));
            if let Ok(material) = material {
                if let Some(field) = binding.outbound_tls_mut().as_mut() {
                    field.resolved_ca_certificates = material.ca_certificates;
                    field.resolved_client_certificate = material.client_certificate;
                }
            }
        }

        ProcessResult::Continue(egc)
    }

    async fn on_change(&self, egc: &EdgionGatewayConfig, ctx: &HandlerContext) {
        let first = egc.metadata.name.as_deref().is_some_and(|name| {
            ctx.runtime()
                .processor_registry
                .get("EdgionGatewayConfig")
                .is_none_or(|configs| !configs.contains_key(name))
        });
        ctx.set_gateway_class_inputs_changed(first);
    }

    async fn after_publish(&self, egc: &EdgionGatewayConfig, ctx: &HandlerContext) {
        self.notify_config_classes(egc, ctx.gateway_class_inputs_changed(), ctx)
            .await;
    }

    async fn on_delete(&self, egc: &EdgionGatewayConfig, ctx: &HandlerContext) {
        let resource_ref = ResourceRef::new(
            ResourceKind::EdgionGatewayConfig,
            None,
            egc.metadata.name.clone().unwrap_or_default(),
        );
        ctx.secret_ref_manager().clear_value_refs(&resource_ref);
        ctx.runtime().cross_ns_ref_mgr.clear_value_refs(&resource_ref);
        ctx.runtime().plugin_ref_mgr.clear_value_refs(&resource_ref);
    }

    async fn after_unpublish(&self, egc: &EdgionGatewayConfig, ctx: &HandlerContext) {
        self.notify_config_classes(egc, true, ctx).await;
    }

    fn update_status(&self, egc: &mut EdgionGatewayConfig, _ctx: &HandlerContext, validation_errors: &[String]) {
        let generation = egc.metadata.generation;

        let status = egc
            .status
            .get_or_insert_with(|| EdgionGatewayConfigStatus { conditions: vec![] });

        if validation_errors.is_empty() {
            update_condition(&mut status.conditions, accepted_condition(generation));
        } else {
            update_condition(
                &mut status.conditions,
                condition_false(
                    condition_types::ACCEPTED,
                    "Invalid",
                    validation_errors.join("; "),
                    generation,
                ),
            );
        }
    }
}

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/edgion_gateway_config_test.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../../../tests/support/conf_mgr/sync_runtime/resource_processor/handlers/edgion_gateway_config.rs"]
mod test_support;
