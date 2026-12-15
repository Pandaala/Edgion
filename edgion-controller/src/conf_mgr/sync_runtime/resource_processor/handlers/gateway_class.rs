//! GatewayClass Handler
//!
//! Handles GatewayClass resources.

#[cfg(test)]
use crate::conf_mgr::conf_center::common::DEFAULT_CONTROLLER_NAME;
use crate::conf_mgr::sync_runtime::resource_processor::credential::egc_tls;
use crate::conf_mgr::sync_runtime::resource_processor::status_ownership::gateway_has_class_owner;
use crate::conf_mgr::sync_runtime::resource_processor::status_utils::condition_unknown;
use crate::conf_mgr::sync_runtime::resource_processor::{
    condition_false, condition_reasons, condition_true, condition_types, update_condition, HandlerContext,
    ProcessResult, ProcessorHandler,
};
use crate::conf_mgr::ControllerRuntime;
use crate::config::is_reference_grant_validation_enabled;
use edgion_resources::prelude_resources::{EdgionGatewayConfig, Gateway, GatewayClass};
use edgion_resources::refs::condition_fields::PreparedConditionReferences;
use edgion_resources::resources::edgion_config_data::{ConfigDataVisibility, ConfigEntry};
use edgion_resources::resources::gateway_class::{GatewayClassStatus, SupportedFeature, SUPPORTED_FEATURES};
use edgion_resources::resources::refs::gateway_class_fields::GatewayClassParametersRef;
use edgion_resources::resources::refs::plugin_attachment_fields::HttpPluginAttachments;
use edgion_resources::resources::refs::plugin_target::PluginTarget;
use edgion_resources::resources::refs::ReferenceError;
use edgion_resources::EdgionConfigData;
#[cfg(test)]
use edgion_resources::EdgionPlugins;

/// Outcome of resolving `GatewayClass.spec.parametersRef`.
enum ParamsRefState {
    /// No parametersRef, or the EdgionGatewayConfig kind is not watched — nothing to assert.
    Skip,
    /// parametersRef present, group/kind valid, and the target EdgionGatewayConfig exists.
    /// `invalid` holds deployment-local early plugin attachment errors (Accepted);
    /// `unresolved` lists EGC references this deployment cannot resolve (ResolvedRefs).
    Resolved {
        invalid: Option<String>,
        unresolved: Vec<String>,
    },
    /// parametersRef present but unusable: bad group/kind, or target not found.
    Invalid(String),
}

/// Resolve `parametersRef` synchronously against the processor registry.
///
/// EdgionGatewayConfig is cluster-scoped, so its cache key is the bare `name`. The lookup
/// reads the RawStore, which the watch/file layer populates upstream of the processor
/// pipeline, so a GatewayClass requeued by an EGC change always observes the current state.
fn resolve_params_ref(gc: &GatewayClass, ctx: &HandlerContext) -> ParamsRefState {
    let reference = match GatewayClassParametersRef::from_class(gc) {
        Ok(None) => return ParamsRefState::Skip,
        Ok(Some(reference)) => reference,
        Err(ReferenceError::UnsupportedTarget) => {
            let Some(field) = gc.spec.parameters_ref.as_ref() else {
                return ParamsRefState::Invalid("parametersRef: unsupported reference target".into());
            };
            return ParamsRefState::Invalid(format!(
                "parametersRef must reference edgion.io/EdgionGatewayConfig, got \"{}/{}\"",
                field.group, field.kind
            ));
        }
        Err(error) => return ParamsRefState::Invalid(format!("parametersRef: {error}")),
    };
    let target = reference.target();
    match ctx.runtime().processor_registry.get("EdgionGatewayConfig") {
        // EGC kind not watched (no_watch_kinds opt-out): existence unknown, do not assert.
        None => ParamsRefState::Skip,
        Some(processor) => {
            let Some(egc) = processor
                .get_raw_any(target.name())
                .and_then(|raw| raw.downcast::<EdgionGatewayConfig>().ok())
            else {
                return ParamsRefState::Invalid(format!(
                    "referenced EdgionGatewayConfig \"{}\" not found",
                    target.name()
                ));
            };
            // Unlike the shared cluster-scoped EGC, this class is owned by one
            // deployment and may report that deployment's local plugin validation
            // and reference availability. What this deployment cannot see, it
            // cannot ship to its Gateways, so missing means locally unusable.
            let mut errors = Vec::new();
            let mut unresolved = egc_tls::unavailable_material(ctx, &egc);
            let plugins_watched = ctx.runtime().processor_registry.get("EdgionPlugins").is_some();
            for (index, reference) in HttpPluginAttachments::EgcGlobals(&egc)
                .entries()
                .into_iter()
                .enumerate()
            {
                let key = match reference {
                    Ok(reference) => reference.into_key(),
                    Err(error) => {
                        errors.push(format!("globalPluginsRef[{index}]: {error}"));
                        continue;
                    }
                };
                if !plugins_watched {
                    continue;
                }
                match super::route_utils::plugin_target(ctx.runtime(), &key) {
                    PluginTarget::Unique { source: plugins, .. } => errors.extend(
                        plugins
                            .validate_request_id_early_attachment()
                            .into_iter()
                            .map(|error| format!("globalPluginsRef {key}: {error}")),
                    ),
                    PluginTarget::Ambiguous => errors.push(format!("globalPluginsRef {key} is ambiguous")),
                    PluginTarget::Missing => unresolved.push(format!("globalPluginsRef {key} not found")),
                }
            }
            unresolved.extend(unavailable_trusted_ip_lists(&egc, ctx));
            ParamsRefState::Resolved {
                invalid: (!errors.is_empty()).then(|| errors.join("; ")),
                unresolved,
            }
        }
    }
}

/// Project exactly the state visible in GatewayClass.ResolvedRefs. CIDR edits
/// cannot change it. Keep diagnostic precedence consistent with status rendering.
fn trusted_list_problem(data: Option<&EdgionConfigData>) -> Option<&'static str> {
    match data {
        None => Some("not found"),
        Some(data) if !matches!(data.spec.data, ConfigEntry::IpList(_)) => Some("is not an enabled IpList"),
        Some(data)
            if is_reference_grant_validation_enabled() && data.spec.visibility != ConfigDataVisibility::Cluster =>
        {
            Some("must have Cluster visibility for a cluster-scoped reference")
        }
        Some(data) if !data.spec.enable => Some("is not an enabled IpList"),
        Some(_) => None,
    }
}

fn visit_trusted_ip_targets(egc: &EdgionGatewayConfig, mut visit: impl FnMut(&str, usize, &str, &str)) {
    let trust = PreparedConditionReferences::from_gateway_config(egc);
    let _ = trust.visit_gateway_ip_fields(egc, |field, leaf| {
        if let Ok(tokens) = leaf.references() {
            for (index, token) in tokens.enumerate() {
                if let Ok(bound) = super::ip_list_refs::validated_ip_reference(&token) {
                    if let Some(namespace) = bound.target().scope().namespace() {
                        visit(field, index, namespace, bound.target().name());
                    }
                }
            }
        }
    });
}

fn unavailable_trusted_ip_lists(egc: &EdgionGatewayConfig, ctx: &HandlerContext) -> Vec<String> {
    let mut unavailable = Vec::new();
    visit_trusted_ip_targets(egc, |field, index, namespace, name| {
        let key = super::super::EdgionConfigDataStore::make_key(Some(namespace), name);
        if let Some(problem) = ctx
            .runtime()
            .edgion_config_data_store
            .inspect(&key, trusted_list_problem)
        {
            unavailable.push(format!(
                "{field}.trustedIpRefs[{index}]: EdgionConfigData '{key}' {problem}"
            ));
        }
    });
    unavailable
}

pub(super) async fn notify_trusted_list_change(
    previous: Option<&EdgionConfigData>,
    current: Option<&EdgionConfigData>,
    ownership: &GatewayClassOwnership,
    ctx: &HandlerContext,
) {
    if trusted_list_problem(previous) == trusted_list_problem(current) {
        return;
    }
    let Some(data) = current.or(previous) else { return };
    let (Some(namespace), Some(name)) = (data.metadata.namespace.as_deref(), data.metadata.name.as_deref()) else {
        return;
    };
    let Some(configs) = ctx.runtime().processor_registry.get("EdgionGatewayConfig") else {
        return;
    };
    let consumers = ownership.classes_using_config(ctx, |config_name| {
        let Some(config) = configs
            .get_raw_any(config_name)
            .and_then(|raw| raw.downcast::<EdgionGatewayConfig>().ok())
        else {
            return false;
        };
        let mut references_target = false;
        visit_trusted_ip_targets(&config, |_, _, ns, target| {
            references_target |= ns == namespace && target == name
        });
        references_target
    });
    for key in consumers {
        ctx.requeue("GatewayClass", key).await;
    }
}

/// Deployment ownership of every class with the configured controllerName.
pub struct GatewayClassOwnership {
    controller_name: String,
}

impl GatewayClassOwnership {
    pub(super) fn owns_gateway(&self, gateway: &Gateway, runtime: &ControllerRuntime) -> bool {
        gateway_has_class_owner(gateway, &self.controller_name, runtime)
    }

    pub fn new(controller_name: String) -> Self {
        Self { controller_name }
    }

    /// Raw classes include first publication and a selection being changed concurrently.
    pub(super) fn classes_using_config(&self, ctx: &HandlerContext, matches: impl Fn(&str) -> bool) -> Vec<String> {
        let Some(classes) = ctx.runtime().processor_registry.get("GatewayClass") else {
            return Vec::new();
        };
        classes
            .raw_keys()
            .into_iter()
            .filter(|key| {
                let Some(class) = classes
                    .get_raw_any(key)
                    .and_then(|raw| raw.downcast::<GatewayClass>().ok())
                else {
                    return false;
                };
                self.matches(&class) && selected_config(&class).is_ok_and(|config| config.is_some_and(&matches))
            })
            .collect()
    }

    /// Shared listener admission reads the published class even during a coalesced retarget.
    pub(super) async fn requeue_gateways_using_config(&self, ctx: &HandlerContext, config: &str) {
        let Some(classes) = ctx.runtime().processor_registry.get("GatewayClass") else {
            return;
        };
        let mut selected = std::collections::HashSet::new();
        classes.visit_cached(&mut |key, resource| {
            if resource
                .downcast_ref::<GatewayClass>()
                .is_some_and(|class| self.matches(class) && selected_config(class) == Ok(Some(config)))
            {
                selected.insert(key.to_owned());
            }
        });
        if !selected.is_empty() {
            requeue_class_gateways(ctx, |class| selected.contains(class)).await;
        }
    }

    pub(super) fn matches(&self, gc: &GatewayClass) -> bool {
        gc.spec.controller_name == self.controller_name
    }
}

fn selected_config(class: &GatewayClass) -> Result<Option<&str>, ()> {
    Ok(GatewayClassParametersRef::from_class(class)
        .map_err(|_| ())?
        .map(|reference| reference.target().name()))
}

/// GatewayClass handler
pub struct GatewayClassHandler {
    ownership: GatewayClassOwnership,
}

impl GatewayClassHandler {
    pub fn new(ownership: GatewayClassOwnership) -> Self {
        Self { ownership }
    }
}

/// Ownership can make a Gateway absent from ServerCache, so recovery must
/// inspect raw keys. Publish/unpublish first: the consumer checks that the raw
/// class incarnation has actually been published by this deployment.
pub(super) async fn requeue_class_gateways(ctx: &HandlerContext, matches: impl Fn(&str) -> bool) {
    let Some(processor) = ctx.runtime().processor_registry.get("Gateway") else {
        return;
    };
    for key in processor.raw_keys() {
        if processor
            .get_raw_any(&key)
            .and_then(|raw| raw.downcast::<Gateway>().ok())
            .is_some_and(|gateway| matches(&gateway.spec.gateway_class_name))
        {
            ctx.requeue("Gateway", key).await;
        }
    }
}

#[async_trait::async_trait]
impl ProcessorHandler<GatewayClass> for GatewayClassHandler {
    fn filter(&self, gc: &GatewayClass, _ctx: &HandlerContext) -> bool {
        gc.spec.controller_name == self.ownership.controller_name
    }

    fn should_publish(&self, gc: &GatewayClass, _ctx: &HandlerContext) -> bool {
        self.ownership.matches(gc)
    }

    async fn on_change(&self, gc: &GatewayClass, ctx: &HandlerContext) {
        let Some(name) = gc.metadata.name.as_deref() else {
            return;
        };
        let previous = ctx
            .runtime()
            .processor_registry
            .get("GatewayClass")
            .and_then(|classes| classes.get_cached_any(name))
            .and_then(|raw| raw.downcast::<GatewayClass>().ok());
        // Compare the published incarnation and parameter selection, even when the
        // queue coalesced a class edit with a status-only dependency notification.
        ctx.set_gateway_class_inputs_changed(previous.as_ref().is_none_or(|old| {
            old.metadata.uid != gc.metadata.uid
                || old.spec.controller_name != gc.spec.controller_name
                || selected_config(old) != selected_config(gc)
        }));
    }

    async fn after_publish(&self, gc: &GatewayClass, ctx: &HandlerContext) {
        if ctx.gateway_class_inputs_changed() {
            if let Some(name) = gc.metadata.name.as_deref() {
                requeue_class_gateways(ctx, |class| class == name).await;
            }
        }
    }

    async fn after_unpublish(&self, gc: &GatewayClass, ctx: &HandlerContext) {
        if let Some(name) = gc.metadata.name.as_deref() {
            requeue_class_gateways(ctx, |class| class == name).await;
        }
    }

    fn validate(&self, _gc: &GatewayClass, _ctx: &HandlerContext) -> Vec<String> {
        // parametersRef resolution (group/kind validity + target existence) is handled in
        // update_status() so that all reference-resolution logic lives in one place and
        // drives both the Accepted and ResolvedRefs conditions consistently.
        Vec::new()
    }

    async fn parse(&self, gc: GatewayClass, _ctx: &HandlerContext) -> ProcessResult<GatewayClass> {
        ProcessResult::Continue(gc)
    }

    fn update_status(&self, gc: &mut GatewayClass, ctx: &HandlerContext, validation_errors: &[String]) {
        let generation = gc.metadata.generation;
        let ref_state = resolve_params_ref(gc, ctx);
        let status = gc.status.get_or_insert_with(GatewayClassStatus::default);

        // ResolvedRefs condition (Edgion extension on GatewayClass; upstream Gateway API
        // defines only Accepted + SupportedVersion here).
        match &ref_state {
            ParamsRefState::Resolved { unresolved, .. } if unresolved.is_empty() => update_condition(
                &mut status.conditions,
                condition_true(
                    condition_types::RESOLVED_REFS,
                    condition_reasons::RESOLVED_REFS,
                    "parametersRef resolved",
                    generation,
                ),
            ),
            ParamsRefState::Resolved { unresolved, .. } => update_condition(
                &mut status.conditions,
                condition_false(
                    condition_types::RESOLVED_REFS,
                    condition_reasons::INVALID_PARAMETERS,
                    format!(
                        "referenced EdgionGatewayConfig has unresolved references: {}",
                        unresolved.join("; ")
                    ),
                    generation,
                ),
            ),
            ParamsRefState::Invalid(msg) => update_condition(
                &mut status.conditions,
                condition_false(
                    condition_types::RESOLVED_REFS,
                    condition_reasons::INVALID_PARAMETERS,
                    msg.clone(),
                    generation,
                ),
            ),
            // Nothing to resolve (no parametersRef, or EGC kind not watched): actively remove
            // any previously written ResolvedRefs condition — update_condition never prunes.
            ParamsRefState::Skip => {
                status.conditions.retain(|c| c.type_ != condition_types::RESOLVED_REFS);
            }
        }

        // Accepted condition. Precedence: a parametersRef problem yields reason
        // InvalidParameters; any other validation error keeps reason Invalid; otherwise Accepted.
        let accepted =
            if let ParamsRefState::Invalid(msg) | ParamsRefState::Resolved { invalid: Some(msg), .. } = &ref_state {
                condition_false(
                    condition_types::ACCEPTED,
                    condition_reasons::INVALID_PARAMETERS,
                    msg.clone(),
                    generation,
                )
            } else if !validation_errors.is_empty() {
                condition_false(
                    condition_types::ACCEPTED,
                    "Invalid",
                    validation_errors.join("; "),
                    generation,
                )
            } else {
                condition_true("Accepted", "Accepted", "GatewayClass accepted", generation)
            };
        update_condition(&mut status.conditions, accepted);

        update_condition(
            &mut status.conditions,
            condition_unknown(
                "SupportedVersion",
                "CompatibilityUnknown",
                "Installed Gateway API CRD bundle and channel compatibility has not been verified",
                generation,
            ),
        );

        // Gateway API v1.5 requires supportedFeatures as objects with a `name`
        // field, sorted ascending. The canonical list lives in edgion-resources
        // (SUPPORTED_FEATURES) so the controller status and the Go conformance
        // suite derive from a single source and cannot silently drift; it is
        // already sorted and de-duplicated (guarded by unit tests there).
        status.supported_features = Some(
            SUPPORTED_FEATURES
                .iter()
                .map(|name| SupportedFeature {
                    name: (*name).to_string(),
                })
                .collect(),
        );
    }
}

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/gateway_class_test/status_tests.rs"]
mod status_tests;

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/gateway_class_test.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../../../tests/support/conf_mgr/sync_runtime/resource_processor/handlers/gateway_class.rs"]
mod test_support;
