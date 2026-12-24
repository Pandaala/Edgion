use super::*;
use crate::conf_mgr::sync_runtime::resource_processor::ResourceProcessor;
use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::prelude_resources::EdgionPlugins;
use edgion_resources::prelude_resources::Gateway;
use edgion_resources::resources::edgion_config_data::EdgionConfigDataSpec;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

struct PluginsNoop;

#[async_trait::async_trait]
impl ProcessorHandler<EdgionPlugins> for PluginsNoop {}

struct GatewayNoop;

struct ConfigDataNoop;

#[async_trait::async_trait]
impl ProcessorHandler<EdgionConfigData> for ConfigDataNoop {}

#[async_trait::async_trait]
impl ProcessorHandler<Gateway> for GatewayNoop {}

fn resource() -> EdgionConfigData {
    let spec: EdgionConfigDataSpec = serde_json::from_value(serde_json::json!({
        "data": {"type": "Misc", "config": {}}
    }))
    .expect("minimal ConfigData spec");
    let mut resource = EdgionConfigData::new("url-list", spec);
    resource.metadata.namespace = Some("default".to_string());
    resource
}

async fn assert_plugins_requeued(processor: &ResourceProcessor<EdgionPlugins>) {
    let item = tokio::time::timeout(Duration::from_secs(1), processor.workqueue().dequeue())
        .await
        .expect("dependent plugin should be requeued")
        .expect("work item should exist");
    assert_eq!(item.key, "default/policy");
    processor.workqueue().done(&item.key);
}

async fn assert_gateway_requeued(processor: &ResourceProcessor<Gateway>) {
    let item = tokio::time::timeout(Duration::from_secs(1), processor.workqueue().dequeue())
        .await
        .expect("dependent Gateway should be requeued")
        .expect("work item should exist");
    assert_eq!(item.key, "default/gateway");
    processor.workqueue().done(&item.key);
}

#[tokio::test]
async fn config_data_apply_and_delete_requeue_request_access_policy_dependents() {
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<EdgionPlugins>::new(
        "EdgionPlugins",
        100,
        Arc::new(PluginsNoop),
        runtime.clone(),
    ));
    runtime.processor_registry.register(processor.clone());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    let resource = resource();
    let source_key = "default/url-list".to_string();
    let dependent_key = ResourceRef::new(ResourceKind::EdgionPlugins, Some("default".into()), "policy".into());

    runtime
        .edgion_config_data_refs
        .add_ref(source_key.clone(), dependent_key.clone());
    EdgionConfigDataHandler::default().on_change(&resource, &ctx).await;
    assert_plugins_requeued(&processor).await;

    runtime.edgion_config_data_refs.add_ref(source_key, dependent_key);
    EdgionConfigDataHandler::default().on_delete(&resource, &ctx).await;
    assert_plugins_requeued(&processor).await;
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("default/url-list"),
        [ResourceRef::new(
            ResourceKind::EdgionPlugins,
            Some("default".into()),
            "policy".into()
        )]
    );
    // Clearing another owner must preserve the deleted target's live incoming
    // edge: recreation wakes the unchanged consumer without re-registration.
    runtime.edgion_config_data_refs.clear_refs_from(&ResourceRef::new(
        ResourceKind::EdgionPlugins,
        Some("default".into()),
        "other".into(),
    ));
    EdgionConfigDataHandler::default().on_change(&resource, &ctx).await;
    assert_plugins_requeued(&processor).await;
}

#[tokio::test]
async fn proxy_protocol_config_data_apply_and_delete_requeue_gateway() {
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        100,
        Arc::new(GatewayNoop),
        runtime.clone(),
    ));
    runtime.processor_registry.register(processor.clone());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    let resource = resource();
    let source_key = "default/url-list".to_string();
    let dependent_key = ResourceRef::new(ResourceKind::Gateway, Some("default".into()), "gateway".into());

    runtime
        .edgion_config_data_refs
        .add_ref(source_key.clone(), dependent_key.clone());
    EdgionConfigDataHandler::default().on_change(&resource, &ctx).await;
    assert_gateway_requeued(&processor).await;

    runtime.edgion_config_data_refs.add_ref(source_key, dependent_key);
    EdgionConfigDataHandler::default().on_delete(&resource, &ctx).await;
    assert_gateway_requeued(&processor).await;
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("default/url-list"),
        [ResourceRef::new(
            ResourceKind::Gateway,
            Some("default".into()),
            "gateway".into()
        )]
    );
}

fn waf_policy() -> EdgionConfigData {
    let spec: EdgionConfigDataSpec = serde_json::from_value(serde_json::json!({
        "data": {
            "type": "WafPolicy",
            "config": {
                "profiles": {
                    "base": {"bundleRefs": [{"name": "rules", "expectedDigest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}
                },
                "defaultProfile": "base"
            }
        }
    }))
    .expect("WAF policy spec");
    let mut resource = EdgionConfigData::new("policy", spec);
    resource.metadata.namespace = Some("default".to_string());
    resource
}

#[tokio::test]
async fn handler_requeue_stops_at_depth_or_target_limit() {
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<EdgionConfigData>::new(
        "EdgionConfigData",
        10,
        Arc::new(ConfigDataNoop),
        runtime.clone(),
    ));
    runtime.processor_registry.register(processor.clone());
    let queue = processor.workqueue();
    let config = queue.config();
    for (depth, occurrences, allowed) in [(19, 4, true), (20, 4, false), (19, 5, false)] {
        let mut chain = TriggerChain::new();
        for i in 0..depth {
            let kind = if i < occurrences { "EdgionConfigData" } else { "Gateway" };
            chain = chain.extend(kind, "default/target");
        }
        let ctx = HandlerContext::new(
            None,
            None,
            chain,
            config.max_trigger_cycles,
            config.max_trigger_depth,
            runtime.clone(),
        );
        ctx.requeue("EdgionConfigData", "default/target".into()).await;
        assert_eq!(queue.backlog(), usize::from(allowed));
        if allowed {
            let item = tokio::time::timeout(Duration::from_secs(2), queue.dequeue())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(item.trigger_chain.depth(), depth);
        }
    }
}

#[tokio::test]
async fn reciprocal_waf_dependencies_stop_and_recover_after_bundle_replacement() {
    use serde_json::json;
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::new(
        "EdgionConfigData",
        10,
        Arc::new(EdgionConfigDataHandler::default()),
        runtime.clone(),
    ));
    runtime.processor_registry.register(processor.clone());
    let policy = |name: &str, target: &str| {
        let mut owner = resource();
        owner.metadata.name = Some(name.into());
        owner.spec = serde_json::from_value(json!({"data":{"type":"WafPolicy","config":{
            "profiles":{"base":{"bundleRefs":[{"name":target}]}},"defaultProfile":"base"
        }}}))
        .unwrap();
        owner
    };
    let a = policy("a", "b");
    let b = policy("b", "a");
    processor.on_init_done();
    let queue = processor.workqueue();
    let next = || async {
        tokio::time::timeout(Duration::from_secs(3), queue.dequeue())
            .await
            .unwrap()
            .unwrap()
    };
    let resolved = || {
        processor
            .get("default/a")
            .unwrap()
            .spec
            .current_status
            .unwrap()
            .conditions
            .into_iter()
            .find(|c| c.type_ == condition_types::RESOLVED_REFS)
            .unwrap()
            .status
    };
    processor
        .process_work_item("default/a", Some(a.clone()), None, TriggerChain::new())
        .await;
    processor
        .process_work_item("default/b", Some(b.clone()), None, TriggerChain::new())
        .await;
    // The root B already counts toward the per-target limit.
    for depth in 1..2 * queue.config().max_trigger_cycles {
        let item = next().await;
        assert_eq!(item.trigger_chain.depth(), depth);
        let (key, source) = if depth % 2 == 1 {
            ("default/a", &a)
        } else {
            ("default/b", &b)
        };
        assert_eq!(item.key, key);
        processor
            .process_work_item(key, Some(source.clone()), None, item.trigger_chain)
            .await;
    }
    assert_eq!(queue.depths(), (0, 0, 0));
    assert_eq!(resolved(), "False");

    let mut bundle = b;
    bundle.spec = serde_json::from_value(json!({"data":{"type":"WafRuleBundle","config":{
        "version":"1","profile":"base","provenance":"fixture","roots":["main.conf"],
        "rules":[{"name":"main.conf","content":"# fixture"}]
    }}}))
    .unwrap();
    processor
        .process_work_item("default/b", Some(bundle), None, TriggerChain::new())
        .await;
    let item = next().await;
    assert_eq!(item.key, "default/a");
    assert_eq!(item.trigger_chain.depth(), 1);
    processor
        .process_work_item(&item.key, Some(a), None, item.trigger_chain)
        .await;
    assert_eq!(resolved(), "True");
    assert_eq!(queue.depths(), (0, 0, 0));
}

#[tokio::test]
async fn waf_policy_dependency_requeues_before_plugin_and_type_switch_clears_edges() {
    let runtime = Arc::new(ControllerRuntime::default());
    let data_processor = Arc::new(ResourceProcessor::<EdgionConfigData>::new(
        "EdgionConfigData",
        100,
        Arc::new(ConfigDataNoop),
        runtime.clone(),
    ));
    let plugin_processor = Arc::new(ResourceProcessor::<EdgionPlugins>::new(
        "EdgionPlugins",
        100,
        Arc::new(PluginsNoop),
        runtime.clone(),
    ));
    runtime.processor_registry.register(data_processor.clone());
    runtime.processor_registry.register(plugin_processor.clone());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    let handler = EdgionConfigDataHandler::default();
    let policy = waf_policy();
    let _ = handler.parse(policy.clone(), &ctx).await;
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("default/rules"),
        vec![ResourceRef::new(
            ResourceKind::EdgionConfigData,
            Some("default".into()),
            "policy".into()
        )]
    );

    runtime.edgion_config_data_refs.add_ref(
        "default/policy".into(),
        ResourceRef::new(ResourceKind::EdgionPlugins, Some("default".into()), "plugin".into()),
    );
    let mut child = resource();
    child.metadata.name = Some("rules".into());
    handler.on_change(&child, &ctx).await;
    let item = tokio::time::timeout(Duration::from_secs(1), data_processor.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "default/policy");
    data_processor.workqueue().done(&item.key);
    handler.on_change(&policy, &ctx).await;
    let item = tokio::time::timeout(Duration::from_secs(1), plugin_processor.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "default/plugin");
    plugin_processor.workqueue().done(&item.key);

    let mut replacement = resource();
    replacement.metadata.name = Some("policy".into());
    replacement.spec.data = edgion_resources::resources::edgion_config_data::ConfigEntry::Unsupported;
    replacement.metadata.generation = Some(2);
    let ProcessResult::Continue(mut unknown) = handler.parse(replacement, &ctx).await else {
        panic!("unknown type must continue to replace stale state");
    };
    let errors = unknown.validate_pre_parse();
    handler.update_status(&mut unknown, &ctx, &errors);
    let accepted = unknown
        .status
        .as_ref()
        .unwrap()
        .conditions
        .iter()
        .find(|c| c.type_ == "Accepted")
        .unwrap();
    assert_eq!(accepted.status, "False");
    assert_eq!(accepted.reason, "Invalid");
    assert_eq!(accepted.observed_generation, Some(2));
    assert!(runtime.edgion_config_data_refs.get_refs("default/rules").is_empty());
    assert!(matches!(
        runtime
            .edgion_config_data_store
            .get(Some("default"), "policy")
            .unwrap()
            .spec
            .data,
        edgion_resources::resources::edgion_config_data::ConfigEntry::Unsupported
    ));
    handler.on_change(&unknown, &ctx).await;
    let item = tokio::time::timeout(Duration::from_secs(1), plugin_processor.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "default/plugin");
    plugin_processor.workqueue().done(&item.key);
    let mut recovered = policy;
    recovered.metadata.generation = Some(3);
    let ProcessResult::Continue(mut recovered) = handler.parse(recovered, &ctx).await else {
        panic!("must recover")
    };
    let errors = recovered.validate_pre_parse();
    handler.update_status(&mut recovered, &ctx, &errors);
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("default/rules"),
        vec![ResourceRef::new(
            ResourceKind::EdgionConfigData,
            Some("default".into()),
            "policy".into()
        )]
    );
    let accepted = recovered
        .status
        .as_ref()
        .unwrap()
        .conditions
        .iter()
        .find(|c| c.type_ == "Accepted")
        .unwrap();
    assert_eq!(accepted.status, "True");
    assert_eq!(accepted.observed_generation, Some(3));
}

#[test]
fn ip_list_label_overflow_reports_bounded_partial_status_and_recovers() {
    use edgion_algo::matcher::radix_ip::matcher::MAX_LABELS;
    use edgion_resources::resources::edgion_config_data::{IpGroup, IpListData};

    let ctx = HandlerContext::new(
        None,
        None,
        TriggerChain::default(),
        5,
        20,
        Arc::new(ControllerRuntime::default()),
    );
    let handler = EdgionConfigDataHandler::default();
    let mut list = resource();
    let items = (0..u32::from(MAX_LABELS) + 600)
        .map(|i| IpGroup {
            name: format!("g{i}"),
            description: None,
            cidrs: vec![std::net::Ipv4Addr::from(i).to_string()],
        })
        .collect();
    list.spec.data = ConfigEntry::IpList(IpListData { items });
    let validation = handler.preparse(&mut list, &ctx);
    handler.update_status(&mut list, &ctx, &validation);
    let conditions = &list.status.as_ref().unwrap().conditions;
    assert!(conditions.iter().any(|c| c.type_ == "Accepted" && c.status == "True"));
    let partial = conditions.iter().find(|c| c.type_ == "PartiallyInvalid").unwrap();
    assert_eq!(partial.status, "True");
    assert_eq!(partial.reason, "RuleInvalid");
    assert!(partial.message.contains(&format!("group 'g{MAX_LABELS}'")));
    assert!(partial.message.contains("too many distinct groups"));
    assert!(partial.message.contains("omitted diagnostics:"));
    assert!(partial.message.chars().count() <= 32_768);

    let ConfigEntry::IpList(data) = &mut list.spec.data else {
        unreachable!()
    };
    data.items.truncate(usize::from(MAX_LABELS));
    let validation = handler.preparse(&mut list, &ctx);
    handler.update_status(&mut list, &ctx, &validation);
    let conditions = &list.status.as_ref().unwrap().conditions;
    let partial = conditions.iter().find(|c| c.type_ == "PartiallyInvalid").unwrap();
    assert_eq!(partial.status, "False");
    assert_eq!(partial.reason, "AllRulesValid");
}

#[test]
fn waf_policy_required_failure_sets_resolved_refs_without_partial_warning() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime);
    let handler = EdgionConfigDataHandler::default();
    let mut policy = waf_policy();
    handler.update_status(&mut policy, &ctx, &[]);
    let conditions = &policy.status.as_ref().unwrap().conditions;
    let refs = conditions
        .iter()
        .find(|condition| condition.type_ == condition_types::RESOLVED_REFS)
        .unwrap();
    assert_eq!(refs.status, "False");
    assert!(refs.message.contains("WafRuleBundle default/rules is unavailable"));
    let partial = conditions
        .iter()
        .find(|condition| condition.type_ == condition_types::PARTIALLY_INVALID)
        .unwrap();
    assert_eq!(partial.status, "False");

    policy.spec.data = resource().spec.data;
    handler.update_status(&mut policy, &ctx, &[]);
    assert!(policy
        .status
        .as_ref()
        .unwrap()
        .conditions
        .iter()
        .all(|condition| condition.type_ != condition_types::PARTIALLY_INVALID));
}

#[test]
fn unsupported_bundle_cannot_satisfy_strict_waf_policy_reference() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    let mut target = resource();
    target.metadata.name = Some("rules".into());
    target.spec.data = edgion_resources::resources::edgion_config_data::ConfigEntry::Unsupported;
    runtime
        .edgion_config_data_store
        .update(HashMap::from([("default/rules".into(), target)]), &HashSet::new());
    let mut policy = waf_policy();
    EdgionConfigDataHandler::default().update_status(&mut policy, &ctx, &[]);
    let refs = policy
        .status
        .as_ref()
        .unwrap()
        .conditions
        .iter()
        .find(|c| c.type_ == "ResolvedRefs")
        .unwrap();
    assert_eq!(refs.status, "False");
    assert!(refs.message.contains("has the wrong type"));
}

#[tokio::test]
async fn waf_bare_owner_keeps_raw_wake_key_and_cleans_retargeted_edges() {
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<EdgionConfigData>::new(
        "EdgionConfigData",
        100,
        Arc::new(ConfigDataNoop),
        runtime.clone(),
    ));
    runtime.processor_registry.register(processor.clone());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    let handler = EdgionConfigDataHandler::default();
    let mut policy = waf_policy();
    policy.metadata.namespace = None;
    let _ = handler.parse(policy.clone(), &ctx).await;
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("default/rules"),
        [ResourceRef::new(ResourceKind::EdgionConfigData, None, "policy".into())]
    );
    assert!(runtime.edgion_config_data_store.get(None, "policy").is_some());
    assert!(runtime
        .edgion_config_data_store
        .get(Some("default"), "policy")
        .is_none());
    let mut child = resource();
    child.metadata.name = Some("rules".into());
    handler.on_change(&child, &ctx).await;
    let item = tokio::time::timeout(Duration::from_secs(1), processor.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "policy");
    processor.workqueue().done(&item.key);
    let ConfigEntry::WafPolicy(data) = &mut policy.spec.data else {
        unreachable!()
    };
    data.profiles.get_mut("base").unwrap().bundle_refs[0].target.name = "replacement".into();
    let _ = handler.parse(policy.clone(), &ctx).await;
    assert!(runtime.edgion_config_data_refs.get_refs("default/rules").is_empty());
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("default/replacement"),
        [ResourceRef::new(ResourceKind::EdgionConfigData, None, "policy".into())]
    );
    handler.on_delete(&policy, &ctx).await;
    assert!(runtime
        .edgion_config_data_refs
        .get_refs("default/replacement")
        .is_empty());
    assert!(runtime.edgion_config_data_store.get(None, "policy").is_none());
}

#[test]
fn waf_policy_invalid_optional_identity_is_partial_and_keeps_valid_missing_edge() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    let mut policy = waf_policy();
    let ConfigEntry::WafPolicy(data) = &mut policy.spec.data else {
        unreachable!()
    };
    let mut invalid = data.profiles["base"].bundle_refs[0].clone();
    invalid.target.namespace = Some("".into());
    invalid.optional = true;
    data.profiles.get_mut("base").unwrap().bundle_refs.push(invalid);
    register_policy_refs(&policy, &ctx);
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("default/rules"),
        [ResourceRef::new(
            ResourceKind::EdgionConfigData,
            Some("default".into()),
            "policy".into()
        )]
    );
    assert!(runtime.edgion_config_data_refs.get_refs("/rules").is_empty());
    EdgionConfigDataHandler::default().update_status(&mut policy, &ctx, &[]);
    let conditions = &policy.status.as_ref().unwrap().conditions;
    let partial = conditions
        .iter()
        .find(|condition| condition.type_ == "PartiallyInvalid")
        .unwrap();
    assert_eq!(partial.status, "True");
    assert!(partial.message.contains("invalid reference namespace"));
    let resolved = conditions
        .iter()
        .find(|condition| condition.type_ == "ResolvedRefs")
        .unwrap();
    assert_eq!(resolved.status, "False");
    assert_eq!(resolved.reason, "InvalidEdgionConfigDataRef");
    assert!(resolved.message.contains("unavailable"));
    assert!(!resolved.message.contains("invalid reference namespace"));
}

#[tokio::test]
async fn live_list_events_only_requeue_owners_with_a_separate_import_dependency() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::ReferenceGrantHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::{
        EdgionPluginsHandler, EdgionStreamPluginsHandler,
    };
    use crate::conf_mgr::sync_runtime::resource_processor::ref_grant::CrossNsRevalidationListener;
    use edgion_resources::{EdgionStreamPlugins, ReferenceGrant};
    use serde_json::json;

    let runtime = Arc::new(ControllerRuntime::default());
    let plugins = Arc::new(ResourceProcessor::new(
        "EdgionPlugins",
        100,
        Arc::new(EdgionPluginsHandler),
        runtime.clone(),
    ));
    let streams = Arc::new(ResourceProcessor::new(
        "EdgionStreamPlugins",
        100,
        Arc::new(EdgionStreamPluginsHandler),
        runtime.clone(),
    ));
    runtime.processor_registry.register(plugins.clone());
    runtime.processor_registry.register(streams.clone());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    let target: EdgionConfigData = serde_json::from_value(json!({"metadata":{"name":"networks","namespace":"apps"},
        "spec":{"data":{"type":"IpList","config":{"items":[]}}}}))
    .unwrap();
    let acl = json!({"type":"IpRestriction","config":{"allowRefs":[{"name":"networks"}]}});
    let geo = json!({"type":"GeoIpLocation","config":{"failOpen":true,"allowRuleGroups":[{"rules":[{"source":"DirectPeerIp","key":"cidr","ipRefs":[{"name":"networks"}]}]}]}});
    let selector = json!({"type":"GlobalConnectionIpRestriction","config":{"enable":true,
        "activeProfile":"main","activeProfileRef":{"name":"networks"},"profiles":{"main":{"denyRefs":[{"name":"networks"}]}}}});
    for (name, entries) in [
        ("live", vec![acl.clone(), geo.clone()]),
        ("mixed", vec![acl.clone(), geo.clone(), selector]),
    ] {
        let owner: EdgionStreamPlugins =
            serde_json::from_value(json!({"metadata":{"name":name,"namespace":"apps"},"spec":{"plugins":entries}}))
                .unwrap();
        let _ = EdgionStreamPluginsHandler.parse(owner, &ctx).await;
    }
    let shared = json!({"type":"IpRestriction","config":{"denyRefs":[{"name":"private","namespace":"shared"}]}});
    let owner: EdgionPlugins = serde_json::from_value(
        json!({"metadata":{"name":"http","namespace":"apps"},"spec":{"requestPlugins":[acl,geo,shared]}}),
    )
    .unwrap();
    let _ = EdgionPluginsHandler.parse(owner, &ctx).await;
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("apps/networks"),
        [ResourceRef::new(
            ResourceKind::EdgionStreamPlugins,
            Some("apps".into()),
            "mixed".into()
        )]
    );
    let data_handler = EdgionConfigDataHandler::default();
    for delete in [false, true, false] {
        if delete {
            data_handler.on_delete(&target, &ctx).await;
        } else {
            data_handler.on_change(&target, &ctx).await;
        }
        let item = tokio::time::timeout(Duration::from_secs(1), streams.workqueue().dequeue())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.key, "apps/mixed");
        streams.workqueue().done(&item.key);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), streams.workqueue().dequeue())
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), plugins.workqueue().dequeue())
                .await
                .is_err()
        );
    }

    runtime
        .ref_grant_dispatcher
        .register_listener(Arc::new(CrossNsRevalidationListener::new(runtime.clone())));
    let grant: ReferenceGrant = serde_json::from_value(json!({"metadata":{"name":"allow","namespace":"shared"},
        "spec":{"from":[{"group":"edgion.io","kind":"EdgionPlugins","namespace":"apps"}],
        "to":[{"group":"edgion.io","kind":"EdgionConfigData","name":"private"}]}}))
    .unwrap();
    let handler = ReferenceGrantHandler::new();
    for delete in [false, true] {
        if delete {
            handler.on_delete(&grant, &ctx).await;
        } else {
            let _ = handler.parse(grant.clone(), &ctx).await;
            handler.on_change(&grant, &ctx).await;
        }
        let item = tokio::time::timeout(Duration::from_secs(1), plugins.workqueue().dequeue())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.key, "apps/http");
        plugins.workqueue().done(&item.key);
    }
}
