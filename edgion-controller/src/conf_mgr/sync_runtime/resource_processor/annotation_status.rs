//! Advisory diagnostics computed once per resource, after admission conditions.

use super::status_utils::{condition_true, condition_types::INVALID_ANNOTATION, update_condition};
use edgion_resources::constants::annotations::edgion::annotation_issues;
use edgion_resources::resources::common::Condition;
use edgion_resources::resources::http_route::RouteParentStatus;
use kube::core::ObjectMeta;

pub(super) fn apply_to_parents(
    kind: &str,
    metadata: &ObjectMeta,
    parents: &mut [RouteParentStatus],
    controller_name: &str,
) {
    let warning = warning(kind, metadata);
    for parent in parents.iter_mut().filter(|p| p.controller_name == controller_name) {
        apply(&mut parent.conditions, warning.as_ref());
    }
}

pub(super) fn apply_to_gateway(metadata: &ObjectMeta, conditions: &mut Vec<Condition>) {
    apply(conditions, warning("Gateway", metadata).as_ref());
}

fn warning(kind: &str, metadata: &ObjectMeta) -> Option<Condition> {
    let issues = annotation_issues(kind, metadata.annotations.as_ref()?);
    (!issues.is_empty()).then(|| {
        condition_true(
            INVALID_ANNOTATION,
            "InvalidAnnotation",
            issues.join(", "),
            metadata.generation,
        )
    })
}

fn apply(conditions: &mut Vec<Condition>, warning: Option<&Condition>) {
    // Gateway API caps each condition list at eight. Never crowd out
    // admission conditions, even when a new one displaced a previous warning.
    let other_count = conditions.iter().filter(|c| c.type_ != INVALID_ANNOTATION).count();
    if let Some(warning) = warning.filter(|_| other_count < 8) {
        update_condition(conditions, warning.clone());
    } else {
        conditions.retain(|c| c.type_ != INVALID_ANNOTATION);
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/annotation_status_test.rs"]
mod tests;
