//! One Condition-tree resolver for an `EdgionPlugins` resource.
//!
//! Two ordered passes (do not swap):
//! 1. **ConfigData expansion** writes RAP `resolved_profiles` / `resolved_candidates`
//!    and stamps read scopes for `ipRefs` everywhere (entry-level
//!    skip/run, body, dye, RAP sidecar, and RequestRestriction ConditionSets).
//! 2. **Credential pass** runs after and reads those snapshots, filling
//!    `resolved_values` / `resolved_credentials`. HMAC `secretGroups` that exist
//!    only on expanded URL candidates are invisible if this pass runs first.
//!
//! Entry-level / body / dye / RequestRestriction write `resolved*` in place on
//! the `Condition` objects. RAP keeps operator `profiles` pristine via the
//! `resolved_profiles` sidecar; in-place `resolved*` lands on conditions inside
//! that sidecar.

use crate::conf_mgr::sync_runtime::resource_processor::credential::{fetch_bound_secret, BoundFetchOutcome};
use crate::conf_mgr::sync_runtime::resource_processor::handlers::plugins::request_access_policy_data;
use crate::conf_mgr::sync_runtime::resource_processor::handlers::plugins::resolve_credential as cred;
use crate::conf_mgr::sync_runtime::resource_processor::{HandlerContext, ResourceRef};
use edgion_resources::prelude_resources::EdgionPlugins;
use edgion_resources::resources::edgion_plugins::plugin_configs::Condition;
use edgion_resources::resources::refs::condition_fields::{BoundConditionMut, PreparedConditionReferences};

/// Resolve every Condition tree on `ep`. Expansion always runs before credentials.
pub(in crate::conf_mgr::sync_runtime::resource_processor::handlers) fn resolve(
    ep: &mut EdgionPlugins,
    resource_ref: &ResourceRef,
    ctx: &HandlerContext,
) {
    expand_config_data(ep, resource_ref, ctx);
    resolve_credentials(ep, resource_ref, ctx);
}

/// Pass 1: RAP sidecars and actual-owner IP read authorization on every tree.
pub(in crate::conf_mgr::sync_runtime::resource_processor::handlers) fn expand_config_data(
    ep: &mut EdgionPlugins,
    resource_ref: &ResourceRef,
    ctx: &HandlerContext,
) {
    request_access_policy_data::expand(ep, ctx);
    let prepared = PreparedConditionReferences::from_plugins(ep);
    // The owner was just prepared; callbacks mutate only Controller-owned payloads.
    if let Err(error) = prepared.visit_ip_mut(ep, |leaf| {
        super::super::ip_list_refs::bind_condition(leaf, resource_ref, ctx)
    }) {
        ctx.record_ip_binding_error(error);
    }
}

/// Pass 2: `secretRef` / HMAC credentials. Must run after [`expand_config_data`].
pub(in crate::conf_mgr::sync_runtime::resource_processor::handlers) fn resolve_credentials(
    ep: &mut EdgionPlugins,
    resource_ref: &ResourceRef,
    ctx: &HandlerContext,
) {
    let prepared = PreparedConditionReferences::from_plugins(ep);
    if let Err(error) = prepared.visit_mut(ep, |leaf| match leaf.config() {
        Condition::HmacAuth(_) => cred::resolve_condition_hmac(leaf, resource_ref, ctx),
        Condition::SecretMatch(_) => resolve_secret_match(leaf, resource_ref, ctx),
        _ => {}
    }) {
        tracing::warn!(component="condition_tree",error=?error,"Condition reference binding failed");
    }
}

fn resolve_secret_match(mut leaf: BoundConditionMut<'_>, owner: &ResourceRef, ctx: &HandlerContext) {
    let Condition::SecretMatch(config) = leaf.config_mut() else {
        return;
    };
    config.resolved_values = None;
    let value = {
        let Condition::SecretMatch(config) = leaf.config() else {
            return;
        };
        let Ok(references) = leaf.references() else { return };
        let Some(token) = references.secret_match_secret() else {
            return;
        };
        let BoundFetchOutcome::Ok(authorized) = fetch_bound_secret(ctx, owner, token) else {
            return;
        };
        authorized
            .secret
            .data
            .as_ref()
            .and_then(|data| data.get(&config.secret_key))
            .and_then(|bytes| std::str::from_utf8(&bytes.0).ok())
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
    };
    if let Condition::SecretMatch(config) = leaf.config_mut() {
        config.resolved_values = value.map(|value| vec![value]);
    }
}

/// Readonly condition status uses the same effective owning roots as parse.
pub(in crate::conf_mgr::sync_runtime::resource_processor::handlers) fn credential_status_errors(
    ep: &EdgionPlugins,
    owner: &ResourceRef,
    ctx: &HandlerContext,
) -> Vec<crate::conf_mgr::sync_runtime::resource_processor::ResolvedRefsError> {
    use crate::conf_mgr::sync_runtime::resource_processor::credential::pipeline::{
        bound_secret_status_error, bound_secret_status_result,
    };
    use crate::conf_mgr::sync_runtime::resource_processor::ResolvedRefsError;
    let prepared = PreparedConditionReferences::from_plugins(ep);
    let mut errors = Vec::new();
    let result = prepared.visit(ep, |leaf| {
        let references = match leaf.references() {
            Ok(references) => references,
            Err(error) => {
                errors.push(ResolvedRefsError::InvalidReference { error });
                return;
            }
        };
        for group in references.hmac_secret_groups() {
            for token in group.references() {
                errors.extend(bound_secret_status_error(ctx, owner, token));
            }
        }
        let Some(token) = references.secret_match_secret() else {
            return;
        };
        let Condition::SecretMatch(config) = leaf.config() else {
            return;
        };
        let authorized = match bound_secret_status_result(ctx, owner, token) {
            Ok(authorized) => authorized,
            Err(error) => {
                errors.push(error);
                return;
            }
        };
        let reference = match token.validated() {
            Ok(reference) => reference,
            Err(error) => {
                errors.push(ResolvedRefsError::InvalidReference { error });
                return;
            }
        };
        let target = reference.target();
        let namespace = target.scope().namespace().unwrap_or_default().to_string();
        let name = target.name().to_string();
        let Some(value) = authorized
            .secret
            .data
            .as_ref()
            .and_then(|data| data.get(&config.secret_key))
        else {
            errors.push(ResolvedRefsError::SecretMatchKeyMissing {
                namespace,
                name,
                key: config.secret_key.clone(),
            });
            return;
        };
        let detail = match std::str::from_utf8(&value.0) {
            Err(_) => Some("value is not valid UTF-8"),
            Ok(value) if value.trim().is_empty() => Some("value is empty or whitespace-only"),
            Ok(_) => None,
        };
        if let Some(detail) = detail {
            errors.push(ResolvedRefsError::SecretMatchValueInvalid {
                namespace,
                name,
                key: config.secret_key.clone(),
                detail,
            });
        }
    });
    if let Err(error) = result {
        errors.push(ResolvedRefsError::InvalidReference { error });
    }
    errors
}
