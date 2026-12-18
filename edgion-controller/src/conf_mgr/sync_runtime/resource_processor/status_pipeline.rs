//! Backend status projection without re-deserializing processed resource specs.

use edgion_resources::{
    BackendTLSPolicy, EdgionAcme, EdgionBackend, EdgionBackendTrafficPolicy, EdgionConfigData, EdgionGatewayConfig,
    EdgionPlugins, EdgionStreamPlugins, EdgionTls, GRPCRoute, Gateway, GatewayClass, HTTPRoute, LinkSys,
    ReferenceGrant, ResourceMeta, TCPRoute, TLSRoute, UDPRoute,
};
use serde_json::Value;

use super::handlers::policy_ancestor_admission::PolicyRef;
use super::status_observation::ObserverIdentity;
use crate::conf_mgr::ControllerRuntime;

use k8s_openapi::api::{
    core::v1::{ConfigMap, Secret, Service},
    discovery::v1::EndpointSlice,
};

pub(super) fn observer_identity(runtime: &ControllerRuntime) -> Option<ObserverIdentity> {
    let identity = runtime.status_identity()?;
    Some(ObserverIdentity {
        controller_name: identity.controller_name,
    })
}

/// Every processor resource explicitly selects its status representation.
/// In particular, no blanket implementation can silently discard a new kind.
pub trait ResourceStatus: ResourceMeta {
    const PARTITIONED: bool = false;
    const REQUEUE_RAW_KEYS: bool = false;

    fn status_value(&self) -> serde_json::Result<Option<Value>>;
    fn replace_status(&mut self, status: Value) -> serde_json::Result<()>;
    fn clear_current_status(&mut self);
    fn capture_current_status(&mut self);

    fn policy(&self) -> Option<PolicyRef<'_>> {
        None
    }

    /// Stamp serving admission even if the complete history cannot be persisted.
    fn prepare_admission(&mut self, _namespace: &str, _kubernetes: bool, _persisted: Option<&Value>) -> bool {
        true
    }

    fn has_non_native_status(&self) -> bool {
        false
    }
    fn filter_current_route_status(&mut self) {}

    /// Only resources with a distinct working projection need restoration.
    fn restore_status(&mut self, status: Value) -> serde_json::Result<()>;
}

macro_rules! status_access {
    () => {
        fn status_value(&self) -> serde_json::Result<Option<Value>> {
            self.status.as_ref().map(serde_json::to_value).transpose()
        }

        fn replace_status(&mut self, status: Value) -> serde_json::Result<()> {
            self.status = serde_json::from_value(status)?;
            Ok(())
        }
    };
}

macro_rules! projected_status {
    () => {
        status_access!();
        fn clear_current_status(&mut self) {
            self.spec.current_status = None;
        }
        fn restore_status(&mut self, status: Value) -> serde_json::Result<()> {
            self.replace_status(status)
        }
    };
}

macro_rules! native_status {
    ($($ty:ty $({ $($extra:item)* })?),+ $(,)?) => {$(
        impl ResourceStatus for $ty {
            projected_status!();
            fn capture_current_status(&mut self) {
                self.spec.current_status = self.status.clone();
            }
            $($($extra)*)?
        }
    )+};
}

native_status!(
    Gateway, EdgionGatewayConfig, EdgionConfigData, EdgionAcme, EdgionTls,
    GatewayClass {
        // Status-only classes are absent from ServerCache on leader acquisition.
        const REQUEUE_RAW_KEYS: bool = true;
    },
);

macro_rules! policy_status {
    ($ty:ty, $variant:ident) => {
        native_status!($ty {
            fn policy(&self) -> Option<PolicyRef<'_>> {
                Some(PolicyRef::$variant(self))
            }

            fn prepare_admission(&mut self, namespace: &str, kubernetes: bool, persisted: Option<&Value>) -> bool {
                let local = self.status.as_ref().map_or(&[][..], |status| status.ancestors.as_slice());
                self.spec.prepared_ancestor_admission = Some(super::policy_ancestor_capacity::admission(namespace, local, kubernetes));
                super::policy_ancestor_capacity::within_capacity(persisted)
            }
        });
    };
}
policy_status!(BackendTLSPolicy, Tls);
policy_status!(EdgionBackendTrafficPolicy, Traffic);

macro_rules! route_status {
    ($($ty:ty),+ $(,)?) => {$(
        native_status!($ty {
            fn filter_current_route_status(&mut self) {
                if let Some(status) = self.spec.current_status.as_mut() {
                    let owner = self.spec.resolved_status_controller.as_deref().filter(|owner| !owner.is_empty());
                    status.parents.retain(|parent| Some(parent.controller_name.as_str()) == owner);
                }
            }
        });
    )+};
}
route_status!(HTTPRoute, GRPCRoute, TCPRoute, TLSRoute, UDPRoute);

macro_rules! partitioned_status {
    ($($ty:ty),+ $(,)?) => {
        // JSON-only comparison and patch paths must use the same membership.
        pub fn is_partitioned_kind(kind: &str) -> bool {
            false $(|| kind == <$ty>::kind_name())+
        }
        $(
            impl ResourceStatus for $ty {
                projected_status!();
                const PARTITIONED: bool = true;
                fn has_non_native_status(&self) -> bool {
                    self.status.as_ref().is_some_and(|status| status.as_local().is_none())
                }
                fn capture_current_status(&mut self) {
                    self.spec.current_status = self.status.as_ref().and_then(|status| status.as_local()).cloned();
                }
            }
        )+
    };
}
partitioned_status!(EdgionPlugins, EdgionStreamPlugins, EdgionBackend, LinkSys);

/// Service has a real status but no Controller transport projection.
macro_rules! unprojected_status {
    () => {
        fn clear_current_status(&mut self) {}
        fn capture_current_status(&mut self) {}
        fn restore_status(&mut self, _: Value) -> serde_json::Result<()> {
            Ok(())
        }
    };
}

impl ResourceStatus for Service {
    status_access!();
    unprojected_status!();
}

macro_rules! no_status {
    ($($ty:ty),+ $(,)?) => {$(
        impl ResourceStatus for $ty {
            unprojected_status!();
            fn status_value(&self) -> serde_json::Result<Option<Value>> { Ok(None) }
            fn replace_status(&mut self, _: Value) -> serde_json::Result<()> { Ok(()) }
        }
    )+};
}
no_status!(ConfigMap, Secret, EndpointSlice, ReferenceGrant);

#[cfg(test)]
pub(super) use {status_access, unprojected_status};

#[cfg(test)]
#[path = "../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/status_pipeline_test.rs"]
mod tests;
