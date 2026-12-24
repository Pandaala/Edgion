use super::*;
use crate::conf_mgr::sync_runtime::resource_processor::handlers::{
    EdgionBackendHandler, EdgionPluginsHandler, EdgionStreamPluginsHandler,
};
use crate::conf_mgr::sync_runtime::resource_processor::{ProcessResult, ProcessorHandler, ResourceStatus};
use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::{EdgionBackend, EdgionPlugins, EdgionStreamPlugins, ReferenceGrant};
use k8s_openapi::api::core::v1::Secret;
use serde_json::{json, Value};
use std::sync::Arc;

async fn check_lifecycle<K: LinkSysConsumer + ResourceStatus + kube::Resource + Clone>(
    handler: impl ProcessorHandler<K>,
    spec: Value,
) {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    let secret: Secret = serde_json::from_value(json!({
        "metadata":{"namespace":"apps","name":"provider-key"},
        "type":"Opaque","data":{"api-key":"dGVzdA=="}
    }))
    .unwrap();
    runtime
        .secret_store
        .replace_all([("apps/provider-key".to_owned(), secret)].into());
    let mut resource: K = serde_json::from_value(json!({
        "metadata":{"namespace":"apps","name":"consumer","generation":1}, "spec":spec
    }))
    .unwrap();
    let owner = ResourceRef::new(K::resource_kind(), Some("apps".into()), "consumer".into());
    let grant: ReferenceGrant = serde_json::from_value(json!({
        "metadata":{"namespace":"shared","name":"allow"},
        "spec":{
            "from":[{"group":"edgion.io","kind":K::kind_name(),"namespace":"apps"}],
            "to":[{"group":"edgion.io","kind":"LinkSys","name":"provider"}]
        }
    }))
    .unwrap();

    // Feed each processed resource back into parse so a previous allow cannot survive revocation.
    for allowed in [false, true, false, true] {
        if allowed {
            runtime
                .ref_grant_store
                .upsert("shared/allow".into(), Arc::new(grant.clone()));
        } else {
            runtime.ref_grant_store.remove("shared/allow");
        }
        assert_eq!(handler.preparse(&mut resource, &ctx), Vec::<String>::new());
        let ProcessResult::Continue(mut parsed) = handler.parse(resource, &ctx).await else {
            panic!("grant denial must still publish the resource");
        };
        assert_eq!(
            runtime.cross_ns_ref_mgr.get_refs("shared"),
            std::slice::from_ref(&owner)
        );
        assert_eq!(parsed.denied_link_sys(), (!allowed).then_some(("shared", "provider")));
        handler.update_status(&mut parsed, &ctx, &[]);
        let status = parsed.status_value().unwrap().unwrap();
        let conditions = status["conditions"].as_array().unwrap();
        let condition = |kind: &str| conditions.iter().find(|c| c["type"] == kind).unwrap();
        assert_eq!(condition("Accepted")["status"], "True");
        let resolved = condition("ResolvedRefs");
        assert_eq!(resolved["status"], if allowed { "True" } else { "False" });
        assert_eq!(
            resolved["reason"],
            if allowed { "ResolvedRefs" } else { "RefNotPermitted" }
        );
        resource = parsed;
    }
    handler.on_delete(&resource, &ctx).await;
    assert!(runtime.cross_ns_ref_mgr.get_refs("shared").is_empty());
}

#[tokio::test]
async fn fixed_link_sys_grants_rebind_all_consumer_kinds_at_unchanged_generation() {
    check_lifecycle::<EdgionPlugins>(
        EdgionPluginsHandler,
        json!({
            "requestPlugins":[{"type":"WebhookKeyGet","config":{"vars":[
                {"name":"result","webhookRef":"shared/provider","extract":{"source":"bodyText"}}
            ]}}]
        }),
    )
    .await;
    check_lifecycle::<EdgionStreamPlugins>(
        EdgionStreamPluginsHandler,
        json!({
            "plugins":[{"type":"ConnectionRateLimit","config":{
                "redisRef":"shared/provider","perListener":{"rate":10,"interval":"1s","redisDistributed":true}
            }}]
        }),
    )
    .await;
    check_lifecycle::<EdgionBackend>(
        EdgionBackendHandler,
        json!({
            "ai":{"provider":"OpenAI","models":[{"name":"model-a"}],"credentialPool":{
                "redisRef":"shared/provider","credentials":[
                    {"name":"primary","secretRef":{"name":"provider-key"},"limits":{"requestsPerMinute":100}}
                ]
            }}
        }),
    )
    .await;
}
