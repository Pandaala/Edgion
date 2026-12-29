use super::*;
use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::prelude_resources::EdgionStreamPlugins;
use std::sync::Arc;

// ── Task 6: ESP cross_ns_ref_mgr registration test ──────────────────────

#[tokio::test]
async fn esp_cross_ns_ref_registered_for_grant_revalidation() {
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: cross-ns-esp
  namespace: team-a
spec:
  plugins:
    - type: IpRestriction
      config:
        denyRefs:
          - name: blocklist
            namespace: team-b
"#;
    let esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    let ctx = make_ctx_with_runtime(Arc::new(ControllerRuntime::default()));

    let handler = EdgionStreamPluginsHandler::new();
    let _ = handler.parse(esp, &ctx).await;

    // After parse(), cross_ns_ref_mgr must contain this ESP's ResourceRef under "team-b".
    let refs = ctx.runtime().cross_ns_ref_mgr.get_refs("team-b");
    assert!(
        refs.iter().any(|rr| rr.kind == ResourceKind::EdgionStreamPlugins),
        "ESP must be registered under team-b in cross_ns_ref_mgr; got: {:?}",
        refs
    );
}

#[tokio::test]
async fn esp_on_delete_clears_cross_ns_refs() {
    // ESP in team-a with a cross-ns IpList deny_ref into team-b.
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: cross-ns-esp
  namespace: team-a
spec:
  plugins:
    - type: IpRestriction
      config:
        denyRefs:
          - name: blocklist
            namespace: team-b
"#;
    let esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    let ctx = make_ctx_with_runtime(Arc::new(ControllerRuntime::default()));

    let handler = EdgionStreamPluginsHandler::new();
    // parse() registers the ESP under team-b in cross_ns_ref_mgr.
    let _ = handler.parse(esp.clone(), &ctx).await;

    let refs_before = ctx.runtime().cross_ns_ref_mgr.get_refs("team-b");
    assert!(
        refs_before
            .iter()
            .any(|rr| rr.kind == ResourceKind::EdgionStreamPlugins),
        "ESP must be registered under team-b in cross_ns_ref_mgr after parse; got: {:?}",
        refs_before
    );

    // on_delete() must clear the registration.
    handler.on_delete(&esp, &ctx).await;

    let refs_after = ctx.runtime().cross_ns_ref_mgr.get_refs("team-b");
    assert!(
        !refs_after.iter().any(|rr| rr.kind == ResourceKind::EdgionStreamPlugins),
        "ESP must not be in cross_ns_ref_mgr under team-b after on_delete; got: {:?}",
        refs_after
    );
}

fn make_ctx() -> HandlerContext {
    make_ctx_with_runtime(Arc::new(ControllerRuntime::default()))
}

fn make_ctx_with_runtime(runtime: Arc<ControllerRuntime>) -> HandlerContext {
    HandlerContext::new(None, None, TriggerChain::default(), 3, 20, runtime)
}

fn advisory_yaml_esp() -> EdgionStreamPlugins {
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: legacy
  namespace: default
spec:
  plugins:
    - type: IpRestriction
      config:
        allowRefs:
          - name: default
        ipSource: DirectPeerIp
        message: blocked
        status: 403
"#;
    let raw: serde_json::Value = edgion_resources::yaml::from_str(yaml).unwrap();
    let mut esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    esp.spec.unknown_fields = edgion_resources::schema_check::unknown_key_paths(
        &raw["spec"],
        edgion_resources::resources::edgion_stream_plugins::edgion_stream_plugins_spec_schema(),
    );
    esp
}

fn clean_esp() -> EdgionStreamPlugins {
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: clean
  namespace: default
spec:
  plugins:
    - type: IpRestriction
      config:
        allowRefs:
          - name: default
        defaultAction: deny
"#;
    edgion_resources::yaml::from_str(yaml).unwrap()
}

#[test]
fn preparse_accepts_current_references_with_advisory_http_fields() {
    let mut esp = advisory_yaml_esp();
    assert_eq!(
        esp.spec.unknown_fields,
        vec!["plugins[0].config.message", "plugins[0].config.status"]
    );
    assert!(EdgionStreamPluginsHandler::new()
        .preparse(&mut esp, &make_ctx())
        .is_empty());
}

fn invalid_esp() -> EdgionStreamPlugins {
    // Structurally invalid: IpRestriction with neither allowRefs nor denyRefs.
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: invalid
  namespace: default
spec:
  plugins:
    - type: IpRestriction
      config:
        defaultAction: deny
"#;
    edgion_resources::yaml::from_str(yaml).unwrap()
}

#[test]
fn preparse_rejects_structurally_invalid_config() {
    let handler = EdgionStreamPluginsHandler::new();
    let mut esp = invalid_esp();
    let errors = handler.preparse(&mut esp, &make_ctx());
    assert_eq!(
        errors.len(),
        1,
        "expected one structural validation error; got: {errors:?}"
    );
    let e = &errors[0];
    assert!(e.contains("plugins[0] (IpRestriction)"));
    assert!(e.contains("allow") && e.contains("deny"));
}

#[test]
fn preparse_rejects_invalid_tls_route_plugin() {
    // Stage 2 has the same silent-blackhole risk as Stage 1: an invalid
    // tlsRoutePlugins config fails closed at L4 but must surface as Accepted=False.
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: invalid-tls
  namespace: default
spec:
  tlsRoutePlugins:
    - type: IpRestriction
      config:
        defaultAction: deny
"#;
    let mut esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    let handler = EdgionStreamPluginsHandler::new();
    let errors = handler.preparse(&mut esp, &make_ctx());
    assert_eq!(
        errors.len(),
        1,
        "expected one Stage 2 validation error; got: {errors:?}"
    );
    let e = &errors[0];
    assert!(e.contains("tlsRoutePlugins[0] (IpRestriction)"), "got: {e}");
}

#[test]
fn preparse_skips_disabled_plugins() {
    // A parked (disabled) broken config must not flip Accepted to False, matching the
    // runtime builders which never construct a disabled plugin.
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: disabled
  namespace: default
spec:
  plugins:
    - enable: false
      type: IpRestriction
      config:
        defaultAction: deny
  tlsRoutePlugins:
    - enable: false
      type: IpRestriction
      config:
        defaultAction: deny
"#;
    let mut esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    let handler = EdgionStreamPluginsHandler::new();
    let errors = handler.preparse(&mut esp, &make_ctx());
    assert!(errors.is_empty(), "disabled plugins must be skipped; got: {errors:?}");
}

#[test]
fn update_status_maps_structural_error_to_invalid_reason() {
    let handler = EdgionStreamPluginsHandler::new();
    let mut esp = invalid_esp();
    let errors = handler.preparse(&mut esp, &make_ctx());
    handler.update_status(&mut esp, &make_ctx(), &errors);

    let status = esp.status.as_ref().expect("status populated");
    let accepted = status
        .as_local()
        .expect("native test status")
        .conditions
        .iter()
        .find(|c| c.type_ == "Accepted")
        .expect("Accepted condition present");
    assert_eq!(accepted.status, "False");
    assert_eq!(accepted.reason, "Invalid");
}

#[test]
fn preparse_rejects_connection_rate_limit_without_dimension() {
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: t
  namespace: default
spec:
  plugins:
    - type: ConnectionRateLimit
      config:
        redisRef: "default/redis"
"#;
    let mut esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    let handler = EdgionStreamPluginsHandler::new();
    let errors = handler.preparse(&mut esp, &make_ctx());
    assert_eq!(errors.len(), 1, "expected one validation error; got: {errors:?}");
    let e = &errors[0];
    assert!(e.contains("plugins[0] (ConnectionRateLimit)"), "got: {e}");
    assert!(e.contains("perListener") || e.contains("perSourceIp"), "got: {e}");
}

#[test]
fn preparse_requires_redis_only_for_active_distributed_source_limits() {
    let mut esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(
        r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata: {name: limits, namespace: default}
spec:
  plugins:
    - type: ConnectionRateLimit
      config:
        perSourceIp: {mode: Local, rate: 10, interval: 1s}
    - type: ConnectionRateLimit
      config:
        perSourceIp: {rate: 10, interval: 1s}
    - type: ConnectionRateLimit
      config:
        perSourceIp: {mode: LocalAndRedis, rate: 10, interval: 1s}
    - type: ConnectionRateLimit
      config:
        redisRef: default/redis
        perSourceIp: {mode: LocalAndRedis, rate: 10, interval: 1s}
    - type: ConnectionRateLimit
      enable: false
      config:
        perSourceIp: {mode: Redis, rate: 10, interval: 1s}
"#,
    )
    .unwrap();
    let errors = EdgionStreamPluginsHandler::new().preparse(&mut esp, &make_ctx());
    assert_eq!(errors.len(), 2, "{errors:?}");
    for (index, error) in (1..=2).zip(errors) {
        assert!(error.starts_with(&format!("plugins[{index}] (ConnectionRateLimit): redisRef is required")));
    }
}

#[test]
fn preparse_validates_enabled_connection_limit_only() {
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: t
  namespace: default
spec:
  plugins:
    - type: ConnectionLimit
      config:
        maxConnections: 0
    - type: ConnectionLimit
      config:
        maxConnections: 100
    - type: ConnectionLimit
      enable: false
      config:
        maxConnections: 0
"#;
    let mut esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    let handler = EdgionStreamPluginsHandler::new();
    let errors = handler.preparse(&mut esp, &make_ctx());
    assert_eq!(
        errors.len(),
        1,
        "only the enabled invalid entry is reported; got: {errors:?}"
    );
    assert!(errors[0].contains("plugins[0] (ConnectionLimit)"), "got: {}", errors[0]);
    assert!(errors[0].contains("maxConnections"), "got: {}", errors[0]);
}

#[test]
fn unknown_source_limit_field_warns_and_invalidates_the_policy() {
    use crate::conf_mgr::conf_center::common::parse_resource_content;
    use std::io::Seek;

    let mut esp: EdgionStreamPlugins = parse_resource_content(
        r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata: {name: limits, namespace: default}
spec:
  plugins:
    - type: ConnectionLimit
      config: {maxConnections: 100, perSourceIp: {maxConnections: 2, ipSource: RemoteIp}}
"#,
    )
    .unwrap();
    let path = "plugins[0].config.perSourceIp.ipSource";
    assert_eq!(esp.spec.unknown_fields, [path]);
    let handler = EdgionStreamPluginsHandler::new();
    let ctx = make_ctx();
    let mut log = tempfile::tempfile().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.try_clone().unwrap())
        .with_ansi(false)
        .without_time()
        .finish();
    let errors = tracing::subscriber::with_default(subscriber, || handler.preparse(&mut esp, &ctx));
    log.rewind().unwrap();
    let warning = std::io::read_to_string(log).unwrap();
    assert!(warning.contains("unknown_config_fields_detected") && warning.contains(path));
    assert!(warning.contains("Accepted") && !warning.contains("ignored"));

    handler.update_status(&mut esp, &ctx, &errors);
    let conditions = &esp.status.as_ref().unwrap().as_local().unwrap().conditions;
    assert!(conditions.iter().any(|c| c.type_ == "Accepted" && c.status == "False"));
    assert!(conditions
        .iter()
        .any(|c| c.type_ == "UnknownConfigFields" && c.message == path));
}

#[test]
fn connection_limit_requires_a_valid_enabled_dimension_and_recovers() {
    let mut esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(
        r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata: {name: limits, namespace: default}
spec:
  plugins:
    - type: ConnectionLimit
      config: {}
    - type: ConnectionLimit
      config: {maxConnections: 100, perSourceIp: {maxConnections: 0}}
    - type: ConnectionLimit
      config: {maxConnections: 100, perSourceIp: {maxConnections: 2, ipSource: RemoteIp}}
    - type: ConnectionLimit
      config: {perSourceIp: {maxConnections: 2}}
    - type: ConnectionLimit
      config: {maxConnections: 100, perSourceIp: {maxConnections: 2}}
    - type: ConnectionLimit
      enable: false
      config: {perSourceIp: {maxConnections: 10000001}}
"#,
    )
    .unwrap();
    let handler = EdgionStreamPluginsHandler::new();
    let ctx = make_ctx();
    let errors = handler.preparse(&mut esp, &ctx);
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(errors[0].starts_with("plugins[0] (ConnectionLimit): At least one"));
    assert!(errors[1].starts_with("plugins[1] (ConnectionLimit): 'perSourceIp.maxConnections'"));
    assert!(errors[2].starts_with("plugins[2] (ConnectionLimit): 'perSourceIp.maxConnections'"));
    handler.update_status(&mut esp, &ctx, &errors);
    let accepted = |esp: &EdgionStreamPlugins| {
        esp.status
            .as_ref()
            .unwrap()
            .as_local()
            .unwrap()
            .conditions
            .iter()
            .find(|c| c.type_ == "Accepted")
            .unwrap()
            .clone()
    };
    assert_eq!(accepted(&esp).status, "False");
    assert_eq!(accepted(&esp).reason, "Invalid");

    esp.spec.plugins.as_mut().unwrap().drain(..3);
    let errors = handler.preparse(&mut esp, &ctx);
    assert!(errors.is_empty(), "{errors:?}");
    handler.update_status(&mut esp, &ctx, &errors);
    assert_eq!(accepted(&esp).status, "True");
}

#[test]
fn preparse_is_quiet_on_clean_config() {
    let handler = EdgionStreamPluginsHandler::new();
    let mut esp = clean_esp();
    let errors = handler.preparse(&mut esp, &make_ctx());
    assert!(
        errors.is_empty(),
        "clean config should not produce preparse errors; got: {:?}",
        errors
    );
}

#[test]
fn update_status_keeps_advisory_fields_separate_from_acceptance() {
    let handler = EdgionStreamPluginsHandler::new();
    let mut esp = advisory_yaml_esp();
    let errors = handler.preparse(&mut esp, &make_ctx());
    handler.update_status(&mut esp, &make_ctx(), &errors);
    let conditions = &esp.status.as_ref().unwrap().as_local().unwrap().conditions;
    let accepted = conditions.iter().find(|c| c.type_ == "Accepted").unwrap();
    assert_eq!(accepted.status, "True");
    assert_eq!(accepted.reason, "Accepted");
    let unknown = conditions.iter().find(|c| c.type_ == "UnknownConfigFields").unwrap();
    for path in &esp.spec.unknown_fields {
        assert!(unknown.message.contains(path));
    }
}

#[test]
fn inline_acl_remains_invalid_with_current_references_and_advisory_fields() {
    let mut esp: EdgionStreamPlugins = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"inline","namespace":"default"},
        "spec":{"plugins":[{"type":"IpRestriction","config":{"allowRefs":[{"name":"office"}],"allow":[],"message":"ignored","invalidInput":false}}]}
    })).unwrap();
    let handler = EdgionStreamPluginsHandler::new();
    let errors = handler.preparse(&mut esp, &make_ctx());
    assert_eq!(
        errors,
        vec!["plugins[0] (IpRestriction): Inline ACL allow/deny fields are not supported; use allowRefs/denyRefs"]
    );
    handler.update_status(&mut esp, &make_ctx(), &errors);
    let accepted = esp
        .status
        .as_ref()
        .unwrap()
        .as_local()
        .unwrap()
        .conditions
        .iter()
        .find(|c| c.type_ == "Accepted")
        .unwrap();
    assert_eq!(accepted.status, "False");
    assert_eq!(accepted.reason, "Invalid");
}

#[test]
fn update_status_uses_invalid_reason_for_non_legacy_errors() {
    let handler = EdgionStreamPluginsHandler::new();
    let mut esp = clean_esp();
    let errors = vec!["something else went wrong".to_string()];
    handler.update_status(&mut esp, &make_ctx(), &errors);

    let status = esp.status.as_ref().unwrap();
    let accepted = status
        .as_local()
        .expect("native test status")
        .conditions
        .iter()
        .find(|c| c.type_ == "Accepted")
        .unwrap();
    assert_eq!(accepted.reason, "Invalid");
}

// ── UnknownConfigFields condition ───────────────────────────────────────

#[test]
fn update_status_sets_unknown_config_fields_condition_with_exact_paths() {
    use crate::conf_mgr::sync_runtime::resource_processor::status_utils::condition_types;
    use edgion_resources::resources::edgion_stream_plugins::EdgionStreamPluginsSpec;

    let spec = EdgionStreamPluginsSpec {
        current_status: None,
        link_sys_grants: None,
        plugins: None,
        tls_route_plugins: None,
        unknown_fields: vec!["plugins[0].config.denys".to_string()],
    };
    let mut esp = EdgionStreamPlugins::new("typo-esp", spec);
    esp.metadata.namespace = Some("default".to_string());

    let handler = EdgionStreamPluginsHandler::new();
    handler.update_status(&mut esp, &make_ctx(), &[]);

    let status = esp.status.unwrap();
    let cond = status
        .as_local()
        .expect("native test status")
        .conditions
        .iter()
        .find(|c| c.type_ == condition_types::UNKNOWN_CONFIG_FIELDS)
        .expect("UnknownConfigFields condition must be present");
    assert_eq!(cond.status, "True");
    assert_eq!(cond.message, "plugins[0].config.denys");

    // Accepted must stay True and untouched by this advisory condition.
    let accepted = status
        .as_local()
        .expect("native test status")
        .conditions
        .iter()
        .find(|c| c.type_ == condition_types::ACCEPTED)
        .expect("Accepted condition must be present");
    assert_eq!(accepted.status, "True");
}

#[test]
fn update_status_removes_unknown_config_fields_condition_when_fixed() {
    // Simulates the operator fixing the typo on the next generation:
    // update_status must REMOVE the stale condition (the wedge trap the
    // stamp module's doc comment warns about).
    use crate::conf_mgr::sync_runtime::resource_processor::status_utils::{
        condition_reasons, condition_true, condition_types,
    };
    use edgion_resources::resources::common::ConditionsStatus;

    let mut esp = clean_esp();
    esp.spec.unknown_fields = Vec::new(); // fixed
    esp.status = Some(
        ConditionsStatus {
            conditions: vec![condition_true(
                condition_types::UNKNOWN_CONFIG_FIELDS,
                condition_reasons::UNKNOWN_FIELDS_DETECTED,
                "stale",
                Some(1),
            )],
        }
        .into(),
    );

    let handler = EdgionStreamPluginsHandler::new();
    handler.update_status(&mut esp, &make_ctx(), &[]);

    assert!(esp
        .status
        .unwrap()
        .as_local()
        .expect("native test status")
        .conditions
        .iter()
        .all(|c| c.type_ != condition_types::UNKNOWN_CONFIG_FIELDS));
}

// ── Inline entry-error collection tests ──────────────────────────────────

#[test]
fn collect_inline_ip_entry_errors_l4_bad_cidr() {
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: bad-inline
  namespace: default
spec:
  plugins:
    - type: IpRestriction
      config:
        deny:
          - name: bad
            cidrs: ["not-a-cidr"]
        defaultAction: allow
"#;
    let esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    let mut esp = esp;
    let errs = EdgionStreamPluginsHandler::new().preparse(&mut esp, &make_ctx());
    assert_eq!(
        errs.len(),
        1,
        "expected typed invalid legacy L4 configuration; got: {:?}",
        errs
    );
}

#[test]
fn collect_inline_ip_entry_errors_gcir_bad_cidr() {
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: gcir-bad
  namespace: default
spec:
  plugins:
    - type: GlobalConnectionIpRestriction
      config:
        enable: true
        activeProfile: main
        profiles:
          main:
            defaultAction: deny
            allow:
              - name: bad
                cidrs: ["256.0.0.1/32"]
"#;
    let esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    let mut esp = esp;
    let errs = EdgionStreamPluginsHandler::new().preparse(&mut esp, &make_ctx());
    assert_eq!(
        errs.len(),
        1,
        "expected typed invalid legacy GCIR configuration; got: {:?}",
        errs
    );
}

#[test]
fn collect_inline_ip_entry_errors_tls_route_bad_cidr() {
    let yaml = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: tls-bad
  namespace: default
spec:
  tlsRoutePlugins:
    - type: IpRestriction
      config:
        deny:
          - name: bad
            cidrs: ["not-a-cidr"]
"#;
    let esp: EdgionStreamPlugins = edgion_resources::yaml::from_str(yaml).unwrap();
    let mut esp = esp;
    let errs = EdgionStreamPluginsHandler::new().preparse(&mut esp, &make_ctx());
    assert_eq!(
        errs.len(),
        1,
        "expected typed invalid legacy TLS configuration; got: {:?}",
        errs
    );
}

#[test]
fn collect_inline_ip_entry_errors_empty_for_clean_config() {
    let esp = clean_esp();
    let mut esp = esp;
    let errs = EdgionStreamPluginsHandler::new().preparse(&mut esp, &make_ctx());
    assert!(errs.is_empty(), "expected no errors for clean config; got: {:?}", errs);
}

#[test]
fn unsupported_stream_types_report_invalid_status_and_survive_transport() {
    for stage in ["plugins", "tlsRoutePlugins"] {
        for enabled in [true, false] {
            let mut esp: EdgionStreamPlugins = serde_json::from_value(serde_json::json!({
                "apiVersion":"edgion.io/v1", "kind":"EdgionStreamPlugins",
                "metadata":{"name":"unknown", "namespace":"default"},
                "spec":{stage:[{"type":"FuturePlugin", "enable":enabled, "config":{"token":"discard-me"}}]}
            }))
            .unwrap();
            let errors = EdgionStreamPluginsHandler::new().preparse(&mut esp, &make_ctx());
            assert_eq!(errors, vec![format!("{stage}[0]: unsupported plugin type")]);
            EdgionStreamPluginsHandler::new().update_status(&mut esp, &make_ctx(), &errors);
            let status = serde_json::to_value(&esp.status).unwrap();
            let accepted = status["conditions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["type"] == "Accepted")
                .unwrap();
            assert_eq!(accepted["status"], "False");
            let encoded = serde_json::to_string(&esp).unwrap();
            assert!(!encoded.contains("discard-me"));
            let restored: EdgionStreamPlugins = serde_json::from_str(&encoded).unwrap();
            assert_eq!(restored.unsupported_plugin_errors(), errors);
        }
    }
}

#[tokio::test]
async fn standalone_stream_grant_source_isolation_add_and_revoke_preserve_edges() {
    let ctx = make_ctx();
    let target: edgion_resources::EdgionConfigData=serde_json::from_value(serde_json::json!({"metadata":{"name":"nets","namespace":"ops"},"spec":{"enable":true,"data":{"type":"IpList","config":{"items":[]}}}})).unwrap();
    ctx.runtime()
        .edgion_config_data_store
        .replace_all(std::collections::HashMap::from([("ops/nets".into(), target)]));
    let owner: EdgionStreamPlugins=serde_json::from_value(serde_json::json!({"metadata":{"name":"bare-grant-ip"},"spec":{
        "plugins":[{"type":"IpRestriction","config":{"allowRefs":[{"name":"nets","namespace":"ops"}]}},
          {"type":"GlobalConnectionIpRestriction","config":{"enable":true,"activeProfile":"main","profiles":{"main":{"denyRefs":[{"name":"nets","namespace":"ops"}]}}}}],
        "tlsRoutePlugins":[{"type":"IpRestriction","config":{"denyRefs":[{"name":"nets","namespace":"ops"}]}}]
    }})).unwrap();
    let raw = ResourceRef::new(ResourceKind::EdgionStreamPlugins, None, "bare-grant-ip".into());
    let handler = EdgionStreamPluginsHandler::new();
    for from in [None, Some("EdgionPlugins"), Some("EdgionStreamPlugins"), None] {
        ctx.runtime().ref_grant_store.remove("ops/r5c2-grant");
        if let Some(kind) = from {
            let grant=serde_json::from_value(serde_json::json!({"metadata":{"name":"r5c2-grant","namespace":"ops"},"spec":{"from":[{"group":"edgion.io","kind":kind,"namespace":"default"}],"to":[{"group":"edgion.io","kind":"EdgionConfigData","name":"nets"}]}})).unwrap();
            ctx.runtime()
                .ref_grant_store
                .upsert("ops/r5c2-grant".into(), Arc::new(grant));
        }
        let allowed = from == Some("EdgionStreamPlugins");
        let ProcessResult::Continue(mut parsed) = handler.parse(owner.clone(), &ctx).await else {
            panic!()
        };
        let slots = serde_json::to_value(&parsed.spec).unwrap();
        let scopes = [
            &slots["plugins"][0]["config"]["resolvedAllowRefs"],
            &slots["plugins"][1]["config"]["profiles"]["main"]["resolvedDenyRefs"],
            &slots["tlsRoutePlugins"][0]["config"]["resolvedDenyRefs"],
        ];
        for proof in scopes {
            let expected_scope = if allowed { "grantAuthorized" } else { "clusterOnly" };
            assert_eq!(proof["slots"][0]["scope"], expected_scope);
        }
        handler.update_status(&mut parsed, &ctx, &[]);
        assert!(ctx.runtime().edgion_config_data_refs.get_refs("ops/nets").is_empty());
        assert!(ctx.runtime().cross_ns_ref_mgr.get_refs("ops").contains(&raw));
        let resolved = parsed
            .status
            .as_ref()
            .expect("status must be published")
            .as_local()
            .expect("native status")
            .conditions
            .iter()
            .find(|condition| condition.type_ == "ResolvedRefs")
            .expect("ResolvedRefs condition");
        assert_eq!(resolved.status, "True");
        assert_eq!(resolved.reason, "ResolvedRefs");
    }
    handler.on_delete(&owner, &ctx).await;
    assert!(ctx.runtime().edgion_config_data_refs.get_refs("ops/nets").is_empty());
    assert!(!ctx.runtime().cross_ns_ref_mgr.get_refs("ops").contains(&raw));
}

#[tokio::test]
async fn gcir_selector_actual_source_grants_and_default_namespace_are_current() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::config_data_ref_mark::resolve_field;
    use edgion_resources::refs::config_data_fields::StreamConfigDataEntry;
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = make_ctx_with_runtime(runtime.clone());
    let mut owner: EdgionStreamPlugins = serde_json::from_value(serde_json::json!({"metadata":{"name":"bare-gcir"},"spec":{"plugins":[{
        "type":"GlobalConnectionIpRestriction","enable":false,"config":{"enable":true,"activeProfile":"base","activeProfileRef":{"name":"selector"},"profiles":{"base":{}}}
    }]}})).unwrap();
    assert_eq!(
        EdgionStreamPluginsHandler::iter_gcir_refs(&owner).collect::<Vec<_>>(),
        vec![("default".into(), "selector".into())]
    );
    let EdgionStreamPlugin::GlobalConnectionIpRestriction(config) = &mut owner.spec.plugins.as_mut().unwrap()[0].plugin
    else {
        unreachable!()
    };
    config.active_profile_ref.as_mut().unwrap().namespace = Some("shared".into());
    let target=serde_json::from_value(serde_json::json!({"metadata":{"name":"selector","namespace":"shared"},"spec":{"data":{"type":"Selector","config":{"active":"base"}}}})).unwrap();
    runtime
        .edgion_config_data_store
        .replace_all(std::collections::HashMap::from([("shared/selector".into(), target)]));
    for source in [Some("EdgionPlugins"), Some("EdgionStreamPlugins"), None] {
        runtime.ref_grant_store.remove("shared/selector");
        if let Some(source) = source {
            let grant=serde_json::from_value(serde_json::json!({"metadata":{"name":"selector","namespace":"shared"},"spec":{
                "from":[{"group":"edgion.io","kind":source,"namespace":"default"}],"to":[{"group":"edgion.io","kind":"EdgionConfigData","name":"selector"}]
            }})).unwrap();
            runtime
                .ref_grant_store
                .upsert("shared/selector".into(), Arc::new(grant));
        }
        let loan = StreamConfigDataEntry::from_stream_plugins(&owner, 0)
            .unwrap()
            .field()
            .unwrap();
        assert_eq!(
            resolve_field(&loan, &ctx).error.is_none(),
            source == Some("EdgionStreamPlugins")
        );
        assert_eq!(
            EdgionStreamPluginsHandler::iter_gcir_refs(&owner).collect::<Vec<_>>(),
            vec![("shared".into(), "selector".into())]
        );
        let allowed = source == Some("EdgionStreamPlugins");
        let handler = EdgionStreamPluginsHandler::new();
        let ProcessResult::Continue(mut parsed) = handler.parse(owner.clone(), &ctx).await else {
            panic!("parse")
        };
        let EdgionStreamPlugin::GlobalConnectionIpRestriction(config) =
            &parsed.spec.plugins.as_ref().unwrap()[0].plugin
        else {
            unreachable!()
        };
        assert_eq!(
            config.active_profile_ref.as_ref().unwrap().ref_denied.is_none(),
            allowed
        );
        assert_eq!(resolve_refs(&parsed, &ctx).is_empty(), allowed);
        handler.update_status(&mut parsed, &ctx, &[]);
        let resolved = parsed
            .status
            .as_ref()
            .unwrap()
            .as_local()
            .unwrap()
            .conditions
            .iter()
            .find(|c| c.type_ == "ResolvedRefs")
            .unwrap();
        assert_eq!(resolved.status, if allowed { "True" } else { "False" });
        assert_eq!(
            resolved.reason,
            if allowed { "ResolvedRefs" } else { "RefNotPermitted" }
        );
        assert_eq!(
            runtime.edgion_config_data_refs.get_refs("shared/selector"),
            [ResourceRef::new(
                ResourceKind::EdgionStreamPlugins,
                None,
                "bare-gcir".into()
            )]
        );
        let raw = ResourceRef::new(ResourceKind::EdgionStreamPlugins, None, "bare-gcir".into());
        assert!(runtime.cross_ns_ref_mgr.get_refs("shared").contains(&raw));
        let EdgionStreamPlugin::GlobalConnectionIpRestriction(config) =
            &mut parsed.spec.plugins.as_mut().unwrap()[0].plugin
        else {
            unreachable!()
        };
        config.active_profile_ref.as_mut().unwrap().ref_denied = None;
        assert_eq!(
            resolve_refs(&parsed, &ctx).is_empty(),
            allowed,
            "readonly permission ignores stale marker"
        );
        handler.on_delete(&parsed, &ctx).await;
        assert!(runtime.edgion_config_data_refs.get_refs("shared/selector").is_empty());
        assert!(!runtime.cross_ns_ref_mgr.get_refs("shared").contains(&raw));
    }
    owner.metadata.namespace = Some(String::new());
    assert!(EdgionStreamPluginsHandler::iter_gcir_refs(&owner)
        .collect::<Vec<_>>()
        .is_empty());
}

#[tokio::test]
async fn geo_stream_pass_preserves_acl_selector_edges_and_intrinsic_status() {
    use edgion_resources::refs::ip_list_fields::PreparedIpListReferences;
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = make_ctx_with_runtime(runtime.clone());
    let owner:EdgionStreamPlugins=serde_json::from_value(serde_json::json!({"metadata":{"name":"mixed-geo","namespace":"apps"},"spec":{"plugins":[
        {"type":"IpRestriction","config":{"allowRefs":[{"name":"acl"}]}},
        {"type":"GlobalConnectionIpRestriction","config":{"enable":true,"activeProfile":"main","profiles":{"main":{"allowRefs":[{"name":"profile"}]}}}},
        {"type":"GeoIpLocation","config":{"failOpen":true,"allowRuleGroups":[{"rules":[{"source":"DirectPeerIp","key":"cidr","ipRefs":[{"name":"geo"}]}]}]}}
    ]}})).unwrap();
    let handler = EdgionStreamPluginsHandler::new();
    let ProcessResult::Continue(mut parsed) = handler.parse(owner, &ctx).await else {
        panic!()
    };
    for name in ["acl", "profile", "geo"] {
        assert!(runtime
            .edgion_config_data_refs
            .get_refs(&format!("apps/{name}"))
            .is_empty());
    }
    PreparedIpListReferences::from_stream_plugins(&parsed)
        .visit_geo_stream_plugins(&parsed, |leaf| assert!(leaf.config().resolved_refs.is_some()))
        .unwrap();
    parsed.spec.plugins.as_mut().unwrap()[2].enable = false;
    let ProcessResult::Continue(parsed) = handler.parse(parsed, &ctx).await else {
        panic!()
    };
    assert!(runtime.edgion_config_data_refs.get_refs("apps/geo").is_empty());
    assert!(runtime.edgion_config_data_refs.get_refs("apps/acl").is_empty());
    PreparedIpListReferences::from_stream_plugins(&parsed)
        .visit_geo_stream_plugins(&parsed, |leaf| assert!(leaf.config().resolved_refs.is_none()))
        .unwrap();
}

#[tokio::test]
async fn inactive_acl_sites_keep_passive_diagnostics_and_clear_all_executable_metadata() {
    use edgion_resources::refs::ip_list_fields::{BoundIpListFieldMut, IpListSide, PreparedIpListReferences};
    use edgion_resources::resources::edgion_plugins::ip_reference_set::IpReadScope;
    use serde_json::json;
    for family in ["connection", "outer-gcir", "inner-gcir", "tls"] {
        let runtime = Arc::new(ControllerRuntime::default());
        let ctx = make_ctx_with_runtime(runtime.clone());
        let target:edgion_resources::EdgionConfigData=serde_json::from_value(json!({"metadata":{"name":"nets","namespace":"shared"},"spec":{"data":{"type":"IpList","config":{"items":[]}}}})).unwrap();
        runtime
            .edgion_config_data_store
            .replace_all(std::collections::HashMap::from([("shared/nets".into(), target)]));
        let reference =
            json!({"name":"nets","namespace":"shared","refDenied":{"targetNamespace":"shared","targetName":"nets"}});
        let refs = json!({"allowRefs":[reference,{"name":"bad/name"}]});
        let entry = if family.contains("gcir") {
            json!({"type":"GlobalConnectionIpRestriction","enable":family!="outer-gcir","config":{"enable":family!="inner-gcir","activeProfile":"base","activeProfileRef":{"name":"selector"},"profiles":{"base":refs}}})
        } else {
            json!({"type":"IpRestriction","enable":false,"config":refs})
        };
        let name = format!("inactive-{family}");
        let key = ResourceRef::new(ResourceKind::EdgionStreamPlugins, Some("apps".into()), name.clone());
        let mut spec = json!({"plugins":[{"type":"GeoIpLocation","config":{"failOpen":true,"allowRuleGroups":[{"rules":[{"source":"DirectPeerIp","key":"cidr","ipRefs":[{"name":"geo"}]}]}]}}]});
        if family == "tls" {
            spec["tlsRoutePlugins"] = json!([entry]);
        } else {
            spec["plugins"].as_array_mut().unwrap().push(entry);
        }
        let mut owner: EdgionStreamPlugins =
            serde_json::from_value(json!({"metadata":{"name":name,"namespace":"apps"},"spec":spec})).unwrap();
        let prepared = PreparedIpListReferences::from_stream_plugins(&owner);
        prepared
            .visit_stream_plugins_mut(&mut owner, |field| {
                let BoundIpListFieldMut::Acl(mut leaf) = field else {
                    return;
                };
                assert!(!leaf.is_supported());
                leaf.set_read_scopes(IpListSide::Allow, &[IpReadScope::GrantAuthorized, IpReadScope::Denied])
                    .unwrap();
            })
            .unwrap();
        for allowed in [false, true] {
            runtime.ref_grant_store.remove("shared/permit");
            if allowed {
                let grant=serde_json::from_value(json!({"metadata":{"name":"permit","namespace":"shared"},"spec":{"from":[{"group":"edgion.io","kind":"EdgionStreamPlugins","namespace":"apps"}],"to":[{"group":"edgion.io","kind":"EdgionConfigData","name":"nets"}]}})).unwrap();
                runtime.ref_grant_store.upsert("shared/permit".into(), Arc::new(grant));
            }
            let handler = EdgionStreamPluginsHandler::new();
            let ProcessResult::Continue(mut parsed) = handler.parse(owner.clone(), &ctx).await else {
                panic!()
            };
            assert!(runtime.edgion_config_data_refs.get_refs("shared/nets").is_empty());
            assert!(runtime.edgion_config_data_refs.get_refs("apps/geo").is_empty());
            if family.contains("gcir") {
                assert_eq!(
                    runtime.edgion_config_data_refs.get_refs("apps/selector"),
                    std::slice::from_ref(&key)
                );
            }
            assert!(runtime.edgion_config_data_refs.get_refs("apps/bad/name").is_empty());
            let wire = serde_json::to_value(&parsed.spec).unwrap();
            let config = if family == "tls" {
                &wire["tlsRoutePlugins"][0]["config"]
            } else if family.contains("gcir") {
                &wire["plugins"][1]["config"]["profiles"]["base"]
            } else {
                &wire["plugins"][1]["config"]
            };
            assert!(config.get("resolvedAllowRefs").is_none());
            assert!(config.get("resolvedDenyRefs").is_none());
            assert!(config["allowRefs"][0].get("refDenied").is_none());
            handler.update_status(&mut parsed, &ctx, &[]);
            let resolved = parsed
                .status
                .as_ref()
                .unwrap()
                .as_local()
                .unwrap()
                .conditions
                .iter()
                .find(|c| c.type_ == "ResolvedRefs")
                .unwrap();
            assert_eq!(resolved.status, "False");
            assert!(resolved.message.contains("invalid reference name"));
            assert!(runtime.cross_ns_ref_mgr.get_refs("shared").is_empty());
        }
        let mut wire = serde_json::to_value(&owner).unwrap();
        let path = if family == "tls" {
            &mut wire["spec"]["tlsRoutePlugins"][0]["config"]
        } else if family.contains("gcir") {
            &mut wire["spec"]["plugins"][1]["config"]["profiles"]["base"]
        } else {
            &mut wire["spec"]["plugins"][1]["config"]
        };
        path["allowRefs"] = json!([{"name":"next"}]);
        path.as_object_mut().unwrap().remove("resolvedAllowRefs");
        let changed: EdgionStreamPlugins = serde_json::from_value(wire).unwrap();
        let handler = EdgionStreamPluginsHandler::new();
        let ProcessResult::Continue(parsed) = handler.parse(changed, &ctx).await else {
            panic!()
        };
        assert!(runtime.edgion_config_data_refs.get_refs("shared/nets").is_empty());
        assert!(runtime.edgion_config_data_refs.get_refs("apps/next").is_empty());
        assert!(runtime.edgion_config_data_refs.get_refs("apps/geo").is_empty());
        handler.on_delete(&parsed, &ctx).await;
        for target in ["apps/next", "apps/geo", "apps/selector"] {
            assert!(runtime.edgion_config_data_refs.get_refs(target).is_empty());
        }
    }
}
