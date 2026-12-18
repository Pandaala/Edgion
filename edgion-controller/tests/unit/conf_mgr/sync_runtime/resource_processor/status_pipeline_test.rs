use super::super::status_ownership::KubernetesStatusIdentity;
use super::super::{HandlerContext, ProcessorHandler, ResourceProcessor, WorkItemResult};
use super::*;
use serde_json::json;
use std::sync::Arc;

#[test]
fn both_policies_stamp_only_local_gateways_even_when_persistence_is_suppressed() {
    use edgion_resources::resources::common::policy_ancestor_admission::{
        PreparedPolicyAncestorAdmission, MAX_POLICY_ANCESTORS,
    };
    macro_rules! check {
        ($ty:ty, $spec:expr) => {{
            let mut policy: $ty = serde_json::from_value(json!({
                "metadata":{"namespace":"apps","name":"example"}, "spec":$spec,
                "status":{"ancestors":[
                    {"ancestorRef":{"name":"local"},"controllerName":"example/local","conditions":[]},
                    {"ancestorRef":{"name":"svc","group":"","kind":"Service"},"controllerName":"example/local","conditions":[]}
                ]}
            })).unwrap();
            let mut history = json!({"ancestors":vec![json!({"ancestorRef":{"name":"foreign"}}); MAX_POLICY_ANCESTORS]});
            assert!(policy.prepare_admission("apps", true, Some(&history)));
            history["ancestors"].as_array_mut().unwrap().push(json!({"ancestorRef":{"name":"overflow"}}));
            assert!(!policy.prepare_admission("apps", true, Some(&history)));
            assert_eq!(policy.spec.prepared_ancestor_admission, Some(PreparedPolicyAncestorAdmission::Scoped(vec!["apps/local".into()])));
            assert!(policy.prepare_admission("apps", false, None));
            assert_eq!(policy.spec.prepared_ancestor_admission, Some(PreparedPolicyAncestorAdmission::Unrestricted));
        }};
    }
    check!(
        BackendTLSPolicy,
        json!({"targetRefs":[],"validation":{"hostname":"backend.example.com"}})
    );
    check!(EdgionBackendTrafficPolicy, json!({"targetRefs":[]}));
}

struct LocalObservation(bool);

#[async_trait::async_trait]
impl ProcessorHandler<EdgionPlugins> for LocalObservation {
    fn update_status(&self, obj: &mut EdgionPlugins, _ctx: &HandlerContext, _errors: &[String]) {
        assert!(obj.spec.current_status.is_none(), "incoming projection must be cleared");
        assert!(obj.status.as_ref().is_none_or(|status| status.as_local().is_some()));
        obj.status = Some(
            serde_json::from_value(json!({"conditions": [{
                "type": "ResolvedRefs", "status": if self.0 { "True" } else { "False" },
                "reason": "LocalView", "message": "Local reference visibility",
                "observedGeneration": 1, "lastTransitionTime": "2026-09-21T00:00:00Z"
            }]}))
            .unwrap(),
        );
    }
}

struct NativeRouteHandler;
macro_rules! native_route_handler {
        ($($ty:ty),+ $(,)?) => {$(
            #[async_trait::async_trait]
            impl ProcessorHandler<$ty> for NativeRouteHandler {
                fn filter(&self, obj: &$ty, _ctx: &HandlerContext) -> bool {
                    assert!(obj.spec.current_status.is_none());
                    true
                }

                fn finalize_transport(&self, obj: &mut $ty, _ctx: &HandlerContext) {
                    obj.spec.resolved_status_controller = Some("example/local".into());
                }
            }
        )+};
    }
native_route_handler!(HTTPRoute, GRPCRoute, TCPRoute, TLSRoute, UDPRoute);

#[test]
fn native_tls_and_policy_current_status_excludes_foreign_history() {
    use super::super::handlers::{BackendTlsPolicyHandler, EdgionBackendTrafficPolicyHandler, EdgionTlsHandler};
    use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
    let ctx = HandlerContext::new(
        None,
        None,
        TriggerChain::default(),
        3,
        20,
        Arc::new(ControllerRuntime::new()),
    );
    macro_rules! check {
            ($ty:ty, $handler:expr, $spec:expr, $list:literal, $reference:literal) => {{
                let mut source = json!({"metadata":{"name":"resource","namespace":"apps"}, "spec":$spec});
                source["status"] = json!({$list:[
                    {$reference:{"name":"local"},"controllerName":"example/local","conditions":[]},
                    {$reference:{"name":"foreign"},"controllerName":"example/foreign","conditions":[]}
                ]});
                let mut resource: $ty = serde_json::from_value(source.clone()).unwrap();
                resource.capture_current_status();
                $handler.finalize_transport(&mut resource, &ctx);
                let output = serde_json::to_value(resource).unwrap();
                assert_eq!(output["status"], source["status"]);
                assert_eq!(output["spec"]["currentStatus"][$list].as_array().unwrap().len(), 1);
                assert_eq!(output["spec"]["currentStatus"][$list][0]["controllerName"], "example/local");
            }};
        }
    check!(
        EdgionTls,
        EdgionTlsHandler::new("example/local".into()),
        json!({"hosts":[],"secretRef":{"name":"certificate"}}),
        "parents",
        "parentRef"
    );
    check!(
        BackendTLSPolicy,
        BackendTlsPolicyHandler::new("example/local".into()),
        json!({"targetRefs":[],"validation":{"hostname":"backend.example.com"}}),
        "ancestors",
        "ancestorRef"
    );
    check!(
        EdgionBackendTrafficPolicy,
        EdgionBackendTrafficPolicyHandler::new("example/local".into()),
        json!({"targetRefs":[]}),
        "ancestors",
        "ancestorRef"
    );
}

#[tokio::test]
async fn native_routes_keep_complete_history_but_only_current_owner_decisions() {
    let source = json!({
        "metadata":{"name":"route","namespace":"apps"},
        "spec":{"resolvedStatusController":"example/forged", "currentStatus":{"parents":[]}},
        "status":{"parents":[
            {"parentRef":{"name":"local"},"controllerName":"example/local","conditions":[]},
            {"parentRef":{"name":"foreign"},"controllerName":"example/foreign","conditions":[]}
        ]}
    });
    macro_rules! check {
        ($ty:ty, $kind:literal) => {{
            let processor = ResourceProcessor::new(
                $kind,
                8,
                Arc::new(NativeRouteHandler),
                Arc::new(ControllerRuntime::new()),
            );
            let raw: $ty = serde_json::from_value(source.clone()).unwrap();
            let WorkItemResult::Processed {
                obj, persisted_status, ..
            } = processor.on_init_apply(raw, None).await
            else {
                panic!("expected native route publication");
            };
            assert_eq!(obj.spec.resolved_status_controller.as_deref(), Some("example/local"));
            let current = obj.spec.current_status.as_ref().unwrap();
            assert_eq!(current.parents.len(), 1);
            assert_eq!(current.parents[0].parent_ref.name, "local");
            assert_eq!(obj.status.as_ref().unwrap().parents.len(), 2);
            assert_eq!(serde_json::to_value(&obj.status).unwrap(), persisted_status.unwrap());

            // FileSystem and etcd pass the prior status separately from the manifest.
            let mut manifest = source.clone();
            let prior = manifest.as_object_mut().unwrap().remove("status").unwrap();
            manifest["metadata"]["name"] = json!("from-sidecar");
            let raw: $ty = serde_json::from_value(manifest).unwrap();
            processor.on_init_apply(raw, Some(prior.to_string())).await;
            let cached = processor.cache().get_by_key("apps/from-sidecar").unwrap();
            assert_eq!(serde_json::to_value(&cached.status).unwrap(), prior);
            assert_eq!(cached.spec.current_status.as_ref().unwrap().parents.len(), 1);
        }};
    }
    check!(HTTPRoute, "HTTPRoute");
    check!(GRPCRoute, "GRPCRoute");
    check!(TCPRoute, "TCPRoute");
    check!(TLSRoute, "TLSRoute");
    check!(UDPRoute, "UDPRoute");
}

fn deployment(class: &str, resolved: bool) -> Arc<ResourceProcessor<EdgionPlugins>> {
    let runtime = Arc::new(ControllerRuntime::new());
    runtime.set_status_identity(KubernetesStatusIdentity {
        controller_name: format!("example/{class}"),
    });
    Arc::new(ResourceProcessor::new(
        "EdgionPlugins",
        100,
        Arc::new(LocalObservation(resolved)),
        runtime,
    ))
}

#[tokio::test]
async fn alternating_deployments_keep_opposite_local_status_and_converge() {
    let deployments = [deployment("a", true), deployment("b", false)];
    let mut source = json!({"apiVersion": "edgion.io/v1", "kind": "EdgionPlugins",
            "metadata": {"namespace": "apps", "name": "shared", "generation": 1}, "spec": {}});
    for turn in 0..8 {
        let index = turn % 2;
        let mut raw: EdgionPlugins = serde_json::from_value(source.clone()).unwrap();
        raw.spec.unknown_fields = vec!["spec.example".into()];
        let WorkItemResult::Processed {
            obj,
            status_changed,
            persisted_status,
        } = deployments[index].on_init_apply(raw, None).await
        else {
            panic!("expected publication")
        };
        let local = serde_json::to_value(obj.spec.current_status.as_ref().unwrap()).unwrap();
        assert!(local.get("controllers").is_none());
        assert_eq!(
            local["conditions"][0]["status"],
            if index == 0 { "True" } else { "False" }
        );
        assert_eq!(obj.spec.unknown_fields, ["spec.example"]);
        assert_eq!(
            status_changed,
            turn < 2,
            "steady alternating views must not write forever"
        );
        source["status"] = persisted_status.unwrap();
        assert_eq!(serde_json::to_value(&obj.status).unwrap(), source["status"]);
        assert_eq!(
            source["status"]["controllers"].as_array().unwrap().len(),
            (turn + 1).min(2)
        );
    }
}

#[tokio::test]
async fn controller_without_class_watcher_persists_local_observation() {
    let processor = deployment("missing", true);
    let raw: EdgionPlugins = serde_json::from_value(json!({"apiVersion": "edgion.io/v1",
            "kind": "EdgionPlugins", "metadata": {"name": "shared", "namespace": "apps"}, "spec": {}}))
    .unwrap();
    let WorkItemResult::Processed {
        obj,
        status_changed,
        persisted_status,
    } = processor.on_init_apply(raw, None).await
    else {
        panic!("expected local publication")
    };
    assert!(obj.spec.current_status.is_some());
    assert!(status_changed);
    let persisted = persisted_status.unwrap();
    assert_eq!(persisted["controllers"].as_array().unwrap().len(), 1);
    assert_eq!(persisted["controllers"][0]["controllerName"], "example/missing");
}

#[tokio::test]
async fn invalid_observations_do_not_discard_local_configuration() {
    for status in [
        json!({"controllers": "invalid"}),
        json!({"controllers": [], "conditions": []}),
        json!({"controllers": [{"controllerName": "example/controller"}]}),
        json!({"controllers": [{"controllerName": "example/a", "gatewayClassName": "retired", "gatewayClassUid": "old", "status": {}}]}),
        json!({"controllers": [{"controllerName": "example/a", "extra": true, "status": {}}]}),
    ] {
        let processor = deployment("a", true);
        let raw: EdgionPlugins = serde_json::from_value(json!({"apiVersion": "edgion.io/v1",
                "kind": "EdgionPlugins", "metadata": {"name": "shared", "namespace": "apps"},
                "spec": {"currentStatus": {"conditions": []}}, "status": status}))
        .unwrap();
        let WorkItemResult::Processed {
            obj,
            status_changed,
            persisted_status,
        } = processor.on_init_apply(raw, None).await
        else {
            panic!("expected local publication")
        };
        assert_eq!(serde_json::to_value(&obj.status).unwrap(), status);
        let local = serde_json::to_value(obj.spec.current_status.unwrap()).unwrap();
        assert_eq!(local["conditions"][0]["status"], "True");
        assert!(!status_changed);
        assert!(persisted_status.is_none());
        assert!(processor.get("apps/shared").is_some());
    }
}

#[tokio::test]
async fn full_observation_capacity_suppresses_only_new_writer_persistence() {
    let foreign: Vec<Value> = (0..32)
        .map(|index| {
            json!({
            "controllerName": format!("foreign/{index}"), "status": {"conditions": [{
                "type": "Accepted", "status": "True", "reason": "ForeignView",
                "message": "Foreign controller observation", "observedGeneration": 1,
                "lastTransitionTime": "2026-09-21T00:00:00Z"
            }]}
            })
        })
        .collect();
    for existing_owner in [false, true] {
        let mut entries = foreign.clone();
        if existing_owner {
            entries[0]["controllerName"] = json!("example/a");
        }
        let status = json!({"controllers": entries});
        let processor = deployment("a", true);
        let raw = serde_json::from_value(
            json!({"metadata":{"name":"shared","namespace":"apps"}, "spec":{}, "status": status}),
        )
        .unwrap();
        let WorkItemResult::Processed {
            obj,
            status_changed,
            persisted_status,
        } = processor.on_init_apply(raw, None).await
        else {
            panic!("expected local publication")
        };
        assert!(obj.spec.current_status.is_some());
        assert!(processor.get("apps/shared").is_some());
        assert_eq!(status_changed, existing_owner);
        if existing_owner {
            let persisted = persisted_status.unwrap();
            assert_eq!(persisted["controllers"].as_array().unwrap().len(), 32);
            assert_eq!(&persisted["controllers"].as_array().unwrap()[1..], &entries[1..]);
        } else {
            assert!(persisted_status.is_none());
            assert_eq!(serde_json::to_value(obj.status).unwrap(), status);
        }
    }
}

#[tokio::test]
async fn native_backend_recomputes_imported_envelope_without_adopting_foreign_status() {
    let processor = ResourceProcessor::new(
        "EdgionPlugins",
        100,
        Arc::new(LocalObservation(true)),
        Arc::new(ControllerRuntime::new()),
    );
    let raw: EdgionPlugins = serde_json::from_value(json!({"apiVersion": "edgion.io/v1",
            "kind": "EdgionPlugins", "metadata": {"name": "shared", "namespace": "apps"},
            "spec": {}, "status": {"controllers": []}}))
    .unwrap();
    let WorkItemResult::Processed {
        obj, persisted_status, ..
    } = processor.on_init_apply(raw, None).await
    else {
        panic!("expected publication")
    };
    assert!(obj.status.as_ref().unwrap().as_local().is_some());
    assert!(persisted_status.unwrap().get("controllers").is_none());
}
