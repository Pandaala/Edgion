//! Project only admin response copies. Storage and conf_sync need the original Secret.
use crate::conf_mgr::conf_center::traits::ResourceKey;
use crate::services::conf_sync_ca::{CA_SECRET, LEAF_SECRET};
use axum::http::StatusCode;
use edgion_resources::constants::labels::managed_by;
use edgion_resources::ResourceKind;
use serde_json::Value;

const MASK: &str = "[redacted]";
const VIEW: &str = "redacted";

pub(super) fn project(kind: ResourceKind, value: Value) -> Value {
    if kind != ResourceKind::Secret {
        return value;
    }
    project_secret(value, edgion_common::test_mode::is_test_mode())
}

fn project_secret(mut value: Value, test_mode: bool) -> Value {
    // Only the cleanup validator needs the two facts lost during projection.
    // It checks the exact namespace/name, type and key set independently.
    let managed_nonempty = test_mode
        && matches!(
            value.pointer("/metadata/name").and_then(Value::as_str),
            Some(CA_SECRET | LEAF_SECRET)
        )
        && value
            .pointer("/metadata/labels")
            .and_then(|labels| labels.get(managed_by::KEY))
            .and_then(Value::as_str)
            == Some("conf-sync-ca")
        && value.get("data").and_then(Value::as_object).is_some_and(|data| {
            !data.is_empty()
                && data
                    .values()
                    .all(|v| v.as_str().is_some_and(|s| !s.is_empty() && s != MASK))
        });
    let Some(object) = value.as_object_mut() else {
        return Value::Null;
    };
    object.retain(|field, item| match field.as_str() {
        "apiVersion" | "kind" | "type" => item.is_string(),
        "immutable" => item.is_boolean(),
        "metadata" => {
            let Some(meta) = item.as_object_mut() else { return false };
            // Annotations can contain a complete last-applied manifest.
            meta.retain(|key, v| match key.as_str() {
                "name" | "namespace" | "uid" | "resourceVersion" | "creationTimestamp" | "deletionTimestamp" => {
                    v.is_string()
                }
                "generation" => v.is_number(),
                _ => false,
            });
            true
        }
        "data" | "stringData" => {
            let Some(entries) = item.as_object_mut() else {
                return false;
            };
            for data in entries.values_mut() {
                *data = Value::from(MASK);
            }
            true
        }
        _ => false,
    });
    object.insert(VIEW.into(), Value::Bool(true));
    if managed_nonempty {
        object.insert("confSyncManagedNonempty".into(), Value::Bool(true));
    }
    value
}

pub(super) fn project_keys(kind: ResourceKind, mut keys: Vec<ResourceKey>) -> Vec<ResourceKey> {
    if kind == ResourceKind::Secret {
        for key in &mut keys {
            key.metadata.annotations.clear();
            key.metadata.labels.clear();
        }
    }
    keys
}

/// Inspect the original document before typed deserialization drops the diagnostic marker.
pub(super) fn validate_write(value: &Value) -> Result<(), StatusCode> {
    if value.get(VIEW) == Some(&Value::Bool(true))
        || ["data", "stringData"].iter().any(|field| {
            value
                .get(*field)
                .and_then(Value::as_object)
                .is_some_and(|entries| entries.values().any(|v| v == MASK))
        })
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/api/secret_view_test.rs"]
mod tests;
