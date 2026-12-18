//! EdgionConfigData Handler
//!
//! Handles EdgionConfigData resources.
//!
//! Responsibilities:
//! - Maintain EdgionConfigDataStore in ControllerRuntime (parse + on_delete)
//! - Register WafPolicy bundle references so child changes requeue the policy.
//! - On change: requeue referencing Gateways, plugins, and WafPolicy resources
//!   so they pick up updated data.
//! - On update_status: set `Accepted` (from preparse errors) and `ResolvedRefs`
//!   (from ref resolution) conditions per Gateway API conventions.

use super::super::credential::{
    ca_refs::{configmap_ca_material, resolve_tls_tokens},
    pipeline::{
        bound_configmap_status_result, bound_secret_result, bound_secret_status_result, fetch_bound_secret,
        AuthorizedSecret,
    },
};
use super::super::status_utils::{resolved_refs_condition, ResolvedRefsError};
use super::gateway_class::{notify_trusted_list_change, GatewayClassOwnership};
use crate::conf_mgr::sync_runtime::resource_processor::ref_grant::decide_edgion_config_data_ref;
use crate::conf_mgr::sync_runtime::resource_processor::status_utils::{
    condition_false, condition_reasons, condition_true, condition_types, partially_invalid_condition, update_condition,
};
use crate::conf_mgr::sync_runtime::resource_processor::{
    EdgionConfigDataStore, HandlerContext, ProcessResult, ProcessorHandler, ResourceRef,
};
use crate::observe::unknown_fields_registry::bounded_unknown_field_paths;
use edgion_resources::prelude_resources::EdgionConfigData;
use edgion_resources::refs::{artifact::ArtifactFields, ReferenceToken};
use edgion_resources::resources::edgion_config_data::{ConfigEntry, EdgionConfigDataStatus};
use edgion_resources::resources::refs::waf_fields::{WafPolicyReferences, WafReference};
use edgion_resources::ResourceKind;

/// Kind string used when an EdgionConfigData registers a cross-EdgionConfigData reference in the shared
/// `edgion_config_data_refs` manager. The existing `requeue_edgion_config_data_referrers` splits refs on `:`
/// and uses the prefix as the kind for `ctx.requeue`, which matches the EdgionConfigData
/// processor registered in the processor registry.
const SELF_KIND: &str = "EdgionConfigData";

pub struct EdgionConfigDataHandler {
    class_ownership: GatewayClassOwnership,
}

impl EdgionConfigDataHandler {
    pub fn new(class_ownership: GatewayClassOwnership) -> Self {
        Self { class_ownership }
    }

    fn self_ref_key(ed: &EdgionConfigData) -> String {
        format!("{}:{}", SELF_KIND, Self::resource_ref(ed).resource_key())
    }

    fn resource_ref(ed: &EdgionConfigData) -> ResourceRef {
        ResourceRef::new(
            ResourceKind::EdgionConfigData,
            ed.metadata.namespace.clone(),
            ed.metadata.name.clone().unwrap_or_default(),
        )
    }
}

#[derive(Default)]
struct ArtifactInputs {
    url: Option<String>,
    auth: Option<String>,
    pull: Option<String>,
    errors: Vec<ResolvedRefsError>,
}

/// Parse and read-only status use the same owning fields and material checks.
/// Keep looking up independent fields after an error to register all recovery edges.
fn artifact_inputs<'a>(
    a: &edgion_resources::resources::edgion_config_data::WasmArtifact,
    fields: &'a ArtifactFields<'_>,
    lookup: impl Fn(ReferenceToken<'a>) -> Result<AuthorizedSecret, ResolvedRefsError>,
) -> ArtifactInputs {
    use super::plugins::resolve_credential::read_secret_utf8;
    let mut inputs = ArtifactInputs::default();
    let mut read = |token, key: &str, field: &'static str, pull: bool, bind: &dyn Fn(&str) -> Option<String>| {
        let result = lookup(token).and_then(|authorized| {
            let secret = &authorized.secret;
            if pull && secret.type_.as_deref() != Some("kubernetes.io/dockerconfigjson") {
                return Err(ResolvedRefsError::InvalidSecretType {
                    got: secret.type_.clone().unwrap_or_default(),
                    allowed: &["kubernetes.io/dockerconfigjson"],
                });
            }
            read_secret_utf8(secret, &[key])
                .and_then(bind)
                .ok_or_else(|| ResolvedRefsError::DecodeError {
                    key: field,
                    detail: "Artifact Secret value is missing or invalid".into(),
                })
        });
        result.map_err(|error| inputs.errors.push(error)).ok()
    };
    if let (Some(token), Some(reference)) = (fields.url(), &a.source.url_secret_ref) {
        inputs.url = read(token, &reference.key, "urlSecretRef", false, &|v| {
            a.parse_url(v).ok().map(|_| v.to_owned())
        });
    }
    if let (Some(token), Some(reference)) = (
        fields.auth(),
        a.source.fetch.as_ref().and_then(|f| f.auth_header_secret_ref.as_ref()),
    ) {
        inputs.auth = read(token, &reference.key, "authHeaderSecretRef", false, &|v| {
            (!v.trim().is_empty() && v.bytes().all(|b| (32..=126).contains(&b))).then(|| v.to_owned())
        });
    }
    if let (Some(token), Some(spec)) = (fields.pull(), &a.source.oci) {
        let image = edgion_resources::plugin_configs::OciImageRef::parse(&spec.image).ok();
        inputs.pull = read(token, ".dockerconfigjson", ".dockerconfigjson", true, &|value| {
            // Never distribute credentials for other registries in a shared Secret.
            let image = image.as_ref()?;
            let auth = image.registry_auth(value)?;
            Some(
                serde_json::json!({"auths":{(image.api_host()):{"username":auth.username,"password":auth.password}}})
                    .to_string(),
            )
        });
    }
    inputs
}

fn artifact_status_errors(ed: &EdgionConfigData, ctx: &HandlerContext) -> Vec<ResolvedRefsError> {
    use super::plugins::resolve_credential::read_secret_utf8;
    use edgion_resources::constants::secret_keys::tls::{CA_CERT, CERT, KEY};

    let ConfigEntry::WasmArtifact(a) = &ed.spec.data else {
        return Vec::new();
    };
    let Some(fields) = ArtifactFields::new(ed).filter(|_| ed.spec.enable) else {
        return Vec::new();
    };
    let owner = EdgionConfigDataHandler::resource_ref(ed);
    let mut errors = artifact_inputs(a, &fields, |token| bound_secret_status_result(ctx, &owner, token)).errors;
    // Inspect the current authorized objects, never a previous generation's
    // resolved material. Certificate parsing remains a Gateway responsibility.
    let check_secret = |token, keys: &[&'static str]| {
        let authorized = bound_secret_status_result(ctx, &owner, token)?;
        let missing: Vec<_> = keys
            .iter()
            .copied()
            .filter(|key| read_secret_utf8(&authorized.secret, &[*key]).is_none())
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(ResolvedRefsError::MissingKeys { keys: missing })
        }
    };
    for token in fields.ca() {
        let result = match token.validated() {
            Err(error) => Err(ResolvedRefsError::InvalidReference { error }),
            Ok(reference) if reference.target().group_kind().kind() == "ConfigMap" => {
                bound_configmap_status_result(ctx, &owner, token).and_then(|map| {
                    configmap_ca_material(&map)
                        .map(|_| ())
                        .ok_or_else(|| ResolvedRefsError::DecodeError {
                            key: CA_CERT,
                            detail: "Artifact CA ConfigMap value is missing or empty".into(),
                        })
                })
            }
            Ok(_) => check_secret(token, &[CA_CERT]),
        };
        errors.extend(result.err());
    }
    if let Some(token) = fields.client() {
        errors.extend(check_secret(token, &[CERT, KEY]).err());
    }
    errors
}

fn resolve_artifact(ed: &mut EdgionConfigData, ctx: &HandlerContext) {
    let owner = EdgionConfigDataHandler::resource_ref(ed);
    ctx.secret_ref_manager().clear_value_refs(&owner);
    let ConfigEntry::WasmArtifact(a) = &mut ed.spec.data else {
        return;
    };
    a.source.resolved_url = None;
    if let Some(oci) = &mut a.source.oci {
        oci.resolved_pull_secret = None;
    }
    if let Some(fetch) = &mut a.source.fetch {
        fetch.resolved_auth_header = None;
        if let Some(tls) = fetch.tls.as_mut() {
            tls.resolved_ca_certificates = None;
            tls.resolved_client_certificate = None;
        }
    }
    if !ed.spec.enable || !ed.validate_pre_parse().is_empty() {
        return;
    }
    let ConfigEntry::WasmArtifact(a) = &ed.spec.data else {
        return;
    };
    let Some(fields) = ArtifactFields::new(ed) else {
        return;
    };
    let inputs = artifact_inputs(a, &fields, |token| {
        bound_secret_result(&owner, fetch_bound_secret(ctx, &owner, token))
    });
    let material = resolve_tls_tokens(ctx, &owner, fields.ca(), fields.client());
    if let ConfigEntry::WasmArtifact(a) = &mut ed.spec.data {
        if let Some(oci) = &mut a.source.oci {
            oci.resolved_pull_secret = inputs.pull;
        }
        a.source.resolved_url = inputs.url;
        if let Some(fetch) = a.source.fetch.as_mut() {
            fetch.resolved_auth_header = inputs.auth;
            if let Some(tls) = fetch.tls.as_mut() {
                tls.resolved_ca_certificates = material.ca_certificates;
                tls.resolved_client_certificate = material.client_certificate;
            }
        }
    }
}

fn register_policy_refs(ed: &EdgionConfigData, ctx: &HandlerContext) {
    let owner = EdgionConfigDataHandler::resource_ref(ed);
    ctx.runtime()
        .edgion_config_data_refs
        .clear_refs_from(&EdgionConfigDataHandler::self_ref_key(ed));
    ctx.runtime().cross_ns_ref_mgr.clear_value_refs(&owner);
    let ConfigEntry::WafPolicy(policy) = &ed.spec.data else {
        return;
    };
    if policy.validate_shape().is_err() {
        return;
    }
    let Ok(fields) = WafPolicyReferences::from_policy(ed) else {
        return;
    };
    let namespace = fields.identity().scope().namespace().expect("namespaced owner");
    let own_key = EdgionConfigDataStore::make_key(Some(namespace), fields.identity().name());
    for (_, _, _, field) in fields.fields() {
        let Ok(field) = field else {
            continue;
        };
        let target_ns = field.target().scope().namespace().expect("namespaced target");
        let target_key = field.key();
        if target_key != own_key {
            ctx.runtime()
                .edgion_config_data_refs
                .add_ref(target_key, EdgionConfigDataHandler::self_ref_key(ed));
        }
        if target_ns != namespace {
            ctx.runtime()
                .cross_ns_ref_mgr
                .add_ref(target_ns.to_string(), owner.clone());
        }
    }
}

fn policy_ref_error(field: &WafReference<'_>, expected_digest: Option<&str>, ctx: &HandlerContext) -> Option<String> {
    let target_ns = field.target().scope().namespace().expect("namespaced target");
    let name = field.target().name();
    // Names are bounded here because they originate in operator-authored data.
    let label = format!(
        "{}/{}",
        target_ns.chars().take(64).collect::<String>(),
        name.chars().take(64).collect::<String>()
    );
    let Some(target) = ctx.runtime().edgion_config_data_store.get(Some(target_ns), name) else {
        return Some(format!("WafRuleBundle {label} is unavailable"));
    };
    if !target.spec.enable {
        return Some(format!("WafRuleBundle {label} is disabled"));
    }
    if !matches!(&target.spec.data, ConfigEntry::WafRuleBundle(_)) {
        return Some(format!("WafRuleBundle {label} has the wrong type"));
    }
    let query = field.query();
    if !decide_edgion_config_data_ref(
        crate::config::is_reference_grant_validation_enabled(),
        query.source().scope() == query.target().scope(),
        target.spec.visibility,
        ctx.runtime().ref_grant_store.check_query(query),
    ) {
        return Some(format!("WafRuleBundle {label} is not permitted"));
    }
    if !target.validate_pre_parse().is_empty() {
        return Some(format!("WafRuleBundle {label} is invalid"));
    }
    match &target.spec.data {
        ConfigEntry::WafRuleBundle(bundle) => {
            if bundle.validate().is_err() {
                return Some(format!("WafRuleBundle {label} is invalid"));
            }
            if expected_digest.is_some_and(|digest| digest != bundle.compute_digest()) {
                return Some(format!("WafRuleBundle {label} has a digest mismatch"));
            }
        }
        _ => unreachable!(),
    }
    None
}

fn bounded_ref_errors(errors: &[String]) -> String {
    let mut message = errors.iter().take(8).cloned().collect::<Vec<_>>().join("; ");
    if errors.len() > 8 {
        message.push_str(&format!("; {} more reference errors", errors.len() - 8));
    }
    message
}

/// Requeue resources that reference this EdgionConfigData.
///
/// Every registered consumer is requeued so it picks up changed data.
async fn requeue_edgion_config_data_referrers(ed: &EdgionConfigData, ctx: &HandlerContext) {
    let ns = ed.metadata.namespace.as_deref().unwrap_or("");
    let name = ed.metadata.name.as_deref().unwrap_or("");
    let ed_key = EdgionConfigDataStore::make_key(Some(ns), name);

    let refs = ctx.runtime().edgion_config_data_refs.get_refs(&ed_key);
    for ep_key in refs {
        if let Some((kind_str, key)) = ep_key.split_once(':') {
            ctx.requeue(kind_str, key.to_string()).await;
        }
    }
}

#[async_trait::async_trait]
impl ProcessorHandler<EdgionConfigData> for EdgionConfigDataHandler {
    fn preparse(&self, ed: &mut EdgionConfigData, _ctx: &HandlerContext) -> Vec<String> {
        if !ed.spec.unknown_fields.is_empty() {
            let paths = bounded_unknown_field_paths(&ed.spec.unknown_fields);
            if ed.spec.unsupported_active_error().is_some()
                || matches!(
                    ed.spec.data,
                    ConfigEntry::ProxyProtocolTrust(_) | ConfigEntry::WafPolicy(_)
                ) && ed
                    .spec
                    .unknown_fields
                    .iter()
                    .any(|path| path == "data.config" || path.starts_with("data.config."))
            {
                tracing::warn!(
                    component = "conf_mgr",
                    event = "invalid_security_config_fields_detected",
                    kind = "EdgionConfigData",
                    namespace = %ed.metadata.namespace.as_deref().unwrap_or("default"),
                    name = %ed.metadata.name.as_deref().unwrap_or(""),
                    paths = ?paths,
                    "Security-sensitive ConfigData contains unknown fields and is rejected"
                );
            } else {
                tracing::warn!(
                    component = "conf_mgr",
                    event = "unknown_config_fields_detected",
                    kind = "EdgionConfigData",
                    namespace = %ed.metadata.namespace.as_deref().unwrap_or("default"),
                    name = %ed.metadata.name.as_deref().unwrap_or(""),
                    paths = ?paths,
                    "EdgionConfigData document has keys the typed schema does not recognize; they are ignored and config still syncs"
                );
            }
        }
        ed.validate_pre_parse()
    }

    async fn parse(&self, mut ed: EdgionConfigData, ctx: &HandlerContext) -> ProcessResult<EdgionConfigData> {
        register_policy_refs(&ed, ctx);
        resolve_artifact(&mut ed, ctx);
        let key = EdgionConfigDataStore::make_key(
            ed.metadata.namespace.as_deref(),
            ed.metadata.name.as_deref().unwrap_or(""),
        );
        let previous = ctx.runtime().edgion_config_data_store.insert(key, ed.clone());
        notify_trusted_list_change(previous.as_ref(), Some(&ed), &self.class_ownership, ctx).await;

        ProcessResult::Continue(ed)
    }

    async fn on_change(&self, ed: &EdgionConfigData, ctx: &HandlerContext) {
        requeue_edgion_config_data_referrers(ed, ctx).await;
    }

    async fn on_delete(&self, ed: &EdgionConfigData, ctx: &HandlerContext) {
        let key = EdgionConfigDataStore::make_key(
            ed.metadata.namespace.as_deref(),
            ed.metadata.name.as_deref().unwrap_or(""),
        );
        ctx.secret_ref_manager().clear_value_refs(&Self::resource_ref(ed));
        let previous = ctx.runtime().edgion_config_data_store.remove(&key);
        notify_trusted_list_change(previous.as_ref(), None, &self.class_ownership, ctx).await;

        // Clear outgoing policy refs, then requeue all resources that referenced this object.
        ctx.runtime()
            .edgion_config_data_refs
            .clear_refs_from(&EdgionConfigDataHandler::self_ref_key(ed));
        ctx.runtime()
            .cross_ns_ref_mgr
            .clear_value_refs(&EdgionConfigDataHandler::resource_ref(ed));
        requeue_edgion_config_data_referrers(ed, ctx).await;
        // Keep incoming refs: a deleted child may be recreated without its
        // parent changing, and that create must requeue the parent again.
    }

    fn update_status(&self, ed: &mut EdgionConfigData, ctx: &HandlerContext, validation_errors: &[String]) {
        let generation = ed.metadata.generation;

        // Compute both conditions first (both need immutable access to `ed` / `ctx`),
        // then apply them in a single mutable-borrow scope on `ed.status`.
        let accepted = if validation_errors.is_empty() {
            condition_true(
                condition_types::ACCEPTED,
                condition_reasons::ACCEPTED,
                "Resource accepted",
                generation,
            )
        } else {
            condition_false(
                condition_types::ACCEPTED,
                condition_reasons::INVALID,
                validation_errors.join("; "),
                generation,
            )
        };

        let mut required_errors = Vec::new();
        let mut optional_errors = Vec::new();
        if let ConfigEntry::WafPolicy(policy) = &ed.spec.data {
            if policy.validate_shape().is_ok() {
                match WafPolicyReferences::from_policy(ed) {
                    Err(error) => required_errors.push(format!("Invalid WafPolicy owner: {error}")),
                    Ok(fields) => {
                        for (_, _, reference, field) in fields.fields() {
                            let error = match field {
                                Ok(field) => policy_ref_error(&field, reference.expected_digest.as_deref(), ctx),
                                Err(error) => Some(format!("Invalid WafRuleBundle reference: {error}")),
                            };
                            if let Some(error) = error {
                                if reference.optional {
                                    optional_errors.push(error);
                                } else {
                                    required_errors.push(error);
                                }
                            }
                        }
                    }
                }
            }
        }
        let resolved_refs = if matches!(ed.spec.data, ConfigEntry::WasmArtifact(_)) {
            resolved_refs_condition(&artifact_status_errors(ed, ctx), generation)
        } else if required_errors.is_empty() {
            condition_true(
                condition_types::RESOLVED_REFS,
                condition_reasons::RESOLVED_REFS,
                "All required references resolved",
                generation,
            )
        } else {
            let reason = if required_errors.iter().any(|error| error.ends_with("is not permitted")) {
                condition_reasons::REF_NOT_PERMITTED
            } else {
                condition_reasons::INVALID_EDGION_CONFIG_DATA_REF
            };
            condition_false(
                condition_types::RESOLVED_REFS,
                reason,
                bounded_ref_errors(&required_errors),
                generation,
            )
        };

        // IpList reports invalid entries; WafPolicy reports skipped optional
        // references. Other variants have no partial-good
        // status.
        let partially_invalid = if let ConfigEntry::IpList(ip_list) = &ed.spec.data {
            let entry_errors = edgion_resources::matcher::ip_cidr_helpers::collect_entry_errors(&ip_list.items);
            if entry_errors.is_empty() {
                Some(partially_invalid_condition(None, generation))
            } else {
                let msg = edgion_resources::matcher::ip_cidr_helpers::format_entry_errors(&entry_errors);
                Some(partially_invalid_condition(Some(msg), generation))
            }
        } else if matches!(ed.spec.data, ConfigEntry::WafPolicy(_)) {
            Some(partially_invalid_condition(
                (!optional_errors.is_empty()).then(|| bounded_ref_errors(&optional_errors)),
                generation,
            ))
        } else {
            None
        };
        let status = ed.status.get_or_insert_with(EdgionConfigDataStatus::default);
        update_condition(&mut status.conditions, accepted);
        update_condition(&mut status.conditions, resolved_refs);
        if let Some(partially_invalid) = partially_invalid {
            update_condition(&mut status.conditions, partially_invalid);
        } else {
            status
                .conditions
                .retain(|condition| condition.type_ != condition_types::PARTIALLY_INVALID);
        }
        super::super::unknown_fields_stamp::apply_unknown_fields_condition(
            &mut status.conditions,
            &ed.spec.unknown_fields,
            generation,
        );
    }
}

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/edgion_config_data_test/unknown_fields_tests.rs"]
mod unknown_fields_tests;

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/edgion_config_data_test/dependency_requeue_tests.rs"]
mod dependency_requeue_tests;

#[cfg(test)]
#[path = "../../../../../tests/support/conf_mgr/sync_runtime/resource_processor/handlers/edgion_config_data.rs"]
mod test_support;
