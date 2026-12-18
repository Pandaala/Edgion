// Edgion Unified Test Client
// Supports all protocol tests: HTTP/HTTPS, gRPC, WebSocket, TCP, UDP

#![allow(clippy::module_inception)]
#![allow(dead_code)]
#![allow(unused_imports)]

// Shared client framework lives in the `edgion_tests` library crate.
use edgion_tests::framework::{self, TestContext, TestRunner};
use edgion_tests::reporter::{ConsoleReporter, JsonReporter};
use edgion_tests::{dynamic, port_config, suites};

use anyhow::Result;
use clap::Parser;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Once, OnceLock};
use std::time::Instant;

static INIT: Once = Once::new();
static CAPABILITY_REGISTRY: OnceLock<String> = OnceLock::new();
const KNOWN_GATEWAY_CAPABILITIES: &[&str] = &["body-buffering"];
const EXPECTED_DYNAMIC_SCENARIO_IDS: &[&str] = &[
    "CorsValidation",
    "HttpRouteDuplicateHeaders",
    "HttpRouteNamedParameterPrecedence",
    "HttpRoutePathPrefixTrailingSlash",
    "ExtProcTlsPolicyRecovery",
    "PluginPolicyDynamic",
    "LinkSysDisabledTls",
    "LinkSysProviderReplacement",
    "DelegationParentRefGatewayCollisionHttp",
    "DelegationParentRefGatewayCollisionGrpc",
    "RequestMirrorReferenceGrant",
    "RouteExtensionRefOutcome",
    "ServiceDegradeThreshold",
    "ServiceSliceSourceIndex",
    "DirectEndpointPortResolution",
    "AllEndpointStatusTls",
    "EncryptedActiveHealthChecks",
    "AiBackendLifecycle",
    "AiBackendPolicyIntegration",
    "AiBackendSecretRotation",
    "AiResponsesContinuation",
    "AiMessagesBinding",
    "AiBackendWeighted",
    "AiGuardOrderingDynamic",
    "GatewayDynamic",
    "DslDynamic",
    "ProxyRewriteHostDynamic",
    "JwtClaimHeadersDynamic",
    "HeaderCertHeadersDynamic",
    "DslXmlDynamic",
    "DslQueryLookupDynamic",
    "DslTerminateDynamic",
    "BodyDynamic",
    "ConditionRefsDynamic",
    "CredentialInjectorDynamic",
    "CsrfSecretRotation",
    "OidcSessionExpiry",
    "JsonSchemaValidationDynamic",
    "GrpcJsonTranscoderDynamic",
    "GraphqlRateLimitDynamic",
    "GraphqlOperationRouterDynamic",
    "GraphqlGuardDynamic",
    "ResponseCacheDynamic",
    "GraphqlSafelistDynamic",
    "FormJsonTransformDynamic",
    "RestToGraphqlDynamic",
    "BasicAuthDynamic",
    "AuthClaimHeadersDynamic",
    "BasicAuthDynamicGrouped",
    "RateLimitLocalDynamic",
    "RateLimitLocalOverflowDynamic",
    "RequestIdDynamic",
    "RequestAccessPolicyHmacDynamic",
    "RouteDelegationDynamic",
    "GrpcRouteDelegationDynamic",
    "ObservedGenHighFreq",
    "BtlspRefFlap",
    "PmdRefFlap",
    "RegionRouteValidation",
    "SpBackendChange",
    "SpWeighted",
    "CanaryHotSwap",
    "DnsResolutionFlap",
    "TlsRouteAttachments",
    "TcpEspReload",
    "TlsRoutePluginsReload",
    "GcParamsFlap",
    "TlsLastKnownGood",
    "AllowedSanRegexIgnoreCase",
    "WafDynamic",
    "WafExpensiveChecks",
    "WasmRuntimeOwnership",
    "AcmeGatewayRefOwnership",
    "L4TimeoutHotReload",
    "RetainedListenerHandles",
    "EgcRuntimeHotReload",
    "DownstreamEcdhCurves",
    "DuplicateHostPolicyHotReload",
    "SharedHttpPolicyAdmission",
    "PreflightPolicyHotReload",
];

fn capability_entry_applies(kind: &str, entry_id: &str, id: &str) -> bool {
    entry_id == id || (kind == "suite" && id.strip_prefix(entry_id).is_some_and(|suffix| suffix.starts_with('/')))
}

fn validate_capability_registry(contents: &str) -> Result<()> {
    let mut entries = HashSet::new();
    let conf_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("integration/conf");
    // Runtime images intentionally contain the test binary, not the local
    // source tree used to compile it. Keep the directory cross-check when the
    // source tree is present (developer and CI runs); the registry syntax,
    // capability names, duplicates, and dynamic ids remain validated in every
    // environment.
    let validate_suite_directories = conf_root.is_dir();
    for (index, raw_line) in contents.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<_> = line.split('\t').collect();
        if fields.len() != 3 {
            anyhow::bail!(
                "capability registry line {} must contain exactly three tab-separated fields",
                index + 1
            );
        }
        let (kind, id, capability) = (fields[0], fields[1], fields[2]);
        if !matches!(kind, "suite" | "dynamic") {
            anyhow::bail!("capability registry line {} has unknown kind `{kind}`", index + 1);
        }
        if id.is_empty() || capability.is_empty() {
            anyhow::bail!("capability registry line {} contains an empty field", index + 1);
        }
        if !KNOWN_GATEWAY_CAPABILITIES.contains(&capability) {
            anyhow::bail!(
                "capability registry line {} has unknown capability `{capability}`",
                index + 1
            );
        }
        if !entries.insert((kind, id)) {
            anyhow::bail!("capability registry contains duplicate {kind} id `{id}`");
        }
        match kind {
            "suite" if validate_suite_directories && !conf_root.join(id).is_dir() => {
                anyhow::bail!(
                    "capability registry suite `{id}` does not exist under {}",
                    conf_root.display()
                );
            }
            "dynamic" if !dynamic::all().iter().any(|scenario| scenario.id == id) => {
                anyhow::bail!("capability registry dynamic scenario `{id}` is not registered");
            }
            _ => {}
        }
    }
    Ok(())
}

fn capability_registry() -> Result<&'static str> {
    if CAPABILITY_REGISTRY.get().is_none() {
        let contents = match std::env::var_os("EDGION_CAPABILITY_REGISTRY") {
            Some(path) => {
                let path = PathBuf::from(path);
                std::fs::read_to_string(&path).map_err(|err| anyhow::anyhow!("read {}: {err}", path.display()))?
            }
            None => include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/integration/capabilities.tsv")).to_string(),
        };
        validate_capability_registry(&contents)?;
        let _ = CAPABILITY_REGISTRY.set(contents);
    }
    Ok(CAPABILITY_REGISTRY.get().expect("capability registry initialized"))
}

fn validate_dynamic_scenario_ids(ids: &[&str]) -> Result<()> {
    validate_dynamic_scenario_ids_for_fixture(ids, std::env::var("EDGION_TEST_METRICS_LIFETIME").as_deref() == Ok("1"))
}

fn validate_dynamic_scenario_ids_for_fixture(ids: &[&str], metrics_lifetime: bool) -> Result<()> {
    if ids.is_empty() {
        anyhow::bail!("dynamic scenario registry is empty");
    }
    if ids.iter().any(|id| id.trim().is_empty()) {
        anyhow::bail!("dynamic scenario registry contains an empty id");
    }
    let actual: HashSet<&str> = ids.iter().copied().collect();
    if actual.len() != ids.len() {
        anyhow::bail!("dynamic scenario registry contains duplicate ids");
    }
    let mut expected: HashSet<&str> = EXPECTED_DYNAMIC_SCENARIO_IDS.iter().copied().collect();
    if metrics_lifetime {
        expected.insert("MetricsLifetime");
    }
    if actual != expected {
        let mut missing: Vec<_> = expected.difference(&actual).copied().collect();
        let mut unexpected: Vec<_> = actual.difference(&expected).copied().collect();
        missing.sort_unstable();
        unexpected.sort_unstable();
        anyhow::bail!(
            "dynamic scenario registry differs from the expected manifest: missing={missing:?}, unexpected={unexpected:?}"
        );
    }
    Ok(())
}

fn validated_dynamic_scenarios() -> Result<Vec<&'static dynamic::Scenario>> {
    capability_registry()?;
    let scenarios = dynamic::all();
    let ids: Vec<_> = scenarios.iter().map(|scenario| scenario.id).collect();
    validate_dynamic_scenario_ids(&ids)?;
    for scenario in &scenarios {
        dynamic_port_contract(scenario.id)?;
    }
    Ok(scenarios)
}

fn required_capability(kind: &str, id: &str) -> Result<Option<&'static str>> {
    Ok(capability_registry()?.lines().find_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let mut fields = line.split('\t');
        match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(entry_kind), Some(entry_id), Some(capability), None)
                if entry_kind == kind && capability_entry_applies(kind, entry_id, id) =>
            {
                Some(capability)
            }
            _ => None,
        }
    }))
}

fn gateway_has_capability(capability: &str) -> bool {
    std::env::var("EDGION_TEST_GATEWAY_CAPABILITIES")
        .ok()
        .is_some_and(|value| value.lines().any(|line| line == format!("{capability}=enabled")))
}

fn missing_capability(kind: &str, id: &str) -> Result<Option<&'static str>> {
    Ok(required_capability(kind, id)?.filter(|capability| !gateway_has_capability(capability)))
}

#[cfg(test)]
mod capability_tests {
    use super::{
        capability_entry_applies, dynamic_port_contract, required_port_kind, resolve_suite, suite_to_port_key,
        validate_capability_registry, validate_dynamic_scenario_ids, validate_dynamic_scenario_ids_for_fixture,
        EXPECTED_DYNAMIC_SCENARIO_IDS,
    };
    use edgion_tests::{dynamic, port_config::PortConfig};
    use std::collections::BTreeSet;

    fn runner_suite_sweeps(runner: &str) -> Result<(&str, &str), &'static str> {
        let branches = runner
            .split_once("run_all_tests() {")
            .ok_or("runner must define run_all_tests")?
            .1
            .split_once(r#"    if [ -n "$G_RESOURCE" ]; then"#)
            .ok_or("run_all_tests must contain the resource selection branch")?
            .1;
        let (targeted, default_and_tail) = branches
            .split_once("\n    else\n")
            .ok_or("resource selection branch must contain a default sweep")?;
        let default = default_and_tail
            .split_once("\n    fi\n")
            .ok_or("default sweep must end with the resource selection branch")?
            .0;
        Ok((targeted, default))
    }

    fn validate_single_runner_registration(runner: &str, suite: &str) -> Result<(), String> {
        let (targeted, default) = runner_suite_sweeps(runner).map_err(str::to_string)?;
        let needle = format!(r#"run_test "{suite}""#);
        let targeted_count = targeted.matches(&needle).count();
        let default_count = default.matches(&needle).count();
        if (targeted_count, default_count) == (1, 1) {
            Ok(())
        } else {
            Err(format!(
                "{suite} must be registered exactly once in both runner sweeps; found targeted={targeted_count}, default={default_count}"
            ))
        }
    }

    fn runner_fixture(targeted: &[&str], default: &[&str]) -> String {
        let registrations = |suites: &[&str]| {
            suites
                .iter()
                .map(|suite| format!(r#"        run_test "{suite}" command"#))
                .collect::<Vec<_>>()
                .join("\n")
        };
        format!(
            "run_all_tests() {{\n    if [ -n \"$G_RESOURCE\" ]; then\n{}\n    else\n{}\n    fi\n}}",
            registrations(targeted),
            registrations(default)
        )
    }

    fn dynamic_runner_names_covered_by_default(runner: &str, targeted: &str, default_sweep: &str) -> BTreeSet<String> {
        if !default_sweep.contains("run_dynamic_scenarios || test_failed=true") {
            return BTreeSet::new();
        }
        let registered: BTreeSet<_> = dynamic::all().iter().map(|scenario| scenario.id).collect();
        let marker = "run_test \"";
        targeted
            .match_indices(marker)
            .filter_map(|(index, _)| {
                let after = &targeted[index + marker.len()..];
                let (name, command) = after.split_once('"')?;
                // Bound the search to this invocation, so a following dynamic
                // command cannot give an unrelated static suite coverage.
                let command = command.split_once(marker).map_or(command, |(own, _)| own);
                let command = command.split_once("|| test_failed=true")?.0;
                let id = command.split_once("--dynamic-scenario ")?.1;
                let id = id.split_whitespace().next()?.trim_end_matches('"');
                (registered.contains(id)
                    && default_dispatches_registered_dynamic_suite(runner, default_sweep, &format!("Dyn_{id}")))
                .then(|| name.to_owned())
            })
            .collect()
    }

    fn isolated_dynamic_runner_names_covered_by_default(
        runner: &str,
        targeted: &str,
        scripts: &[(&str, &str)],
    ) -> BTreeSet<String> {
        let normalized = runner.lines().map(str::trim).collect::<Vec<_>>().join("\n");
        // Credit the actual default branch only when failures terminate the run.
        if !normalized.contains(concat!(
            "if [ -z \"$G_RESOURCE\" ]; then\n",
            "REPORT_PHASE=\"isolated scenarios\"\n",
            "if ! run_isolated_scenarios; then\n",
            "log_error \"FAIL: isolated standalone scenarios\"\n",
            "exit 1\nfi\nfi"
        )) {
            return BTreeSet::new();
        }
        let Some((_, body)) = runner.split_once("run_isolated_scenarios() {") else {
            return BTreeSet::new();
        };
        fn array<'a>(body: &'a str, name: &str) -> Option<Vec<&'a str>> {
            let (_, body) = body.split_once(format!("local {name}=(").as_str())?;
            let (body, _) = body.split_once("\n    )")?;
            body.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(|line| line.strip_prefix('"')?.strip_suffix('"'))
                .collect()
        }
        let (Some(names), Some(commands)) = (array(body, "names"), array(body, "commands")) else {
            return BTreeSet::new();
        };
        if names.len() != commands.len() || names.iter().collect::<BTreeSet<_>>().len() != names.len() {
            return BTreeSet::new();
        }
        let registered: BTreeSet<_> = dynamic::all().iter().map(|scenario| scenario.id).collect();
        let mut ids = BTreeSet::new();
        for (script_name, source) in scripts {
            let command = format!("${{SCRIPT_DIR}}/test_{script_name}.sh");
            if !names
                .iter()
                .zip(&commands)
                .any(|(name, path)| name == script_name && **path == command)
                || !source.lines().any(|line| line == "set -euo pipefail")
                || source.lines().any(|line| line.trim_start().starts_with("set +e"))
            {
                continue;
            }
            // This runner's reviewed terminal structure is a direct command
            // followed only by its success message. A conditional or function
            // wrapper must close after the command and cannot match this suffix.
            let Some((before_success, success)) = source.trim_end().rsplit_once('\n') else {
                continue;
            };
            if success != "echo \"PASS: owned MetricsLifetime scenario\"" {
                continue;
            }
            let Some((_, command)) = before_success.rsplit_once('\n') else {
                continue;
            };
            let prefix = "EDGION_TEST_METRICS_LIFETIME=1 \"$TEST_CLIENT_BIN\" -g --admin-port \"$CTRL_ADMIN_PORT\" --dynamic-scenario ";
            if let Some(id) = command.strip_prefix(prefix) {
                // This exact inline flag enables the fixture-gated registry entry
                // in the child, without mutating the parallel unit-test environment.
                let fixture_id = dynamic::scenarios::metrics_lifetime::SCENARIO.id;
                if (registered.contains(id) || id == fixture_id)
                    && source.lines().filter(|line| *line == command).count() == 1
                {
                    ids.insert(id);
                }
            }
        }
        let marker = "run_test \"";
        targeted
            .match_indices(marker)
            .filter_map(|(index, _)| {
                let after = &targeted[index + marker.len()..];
                let (name, command) = after.split_once('"')?;
                let command = command.split_once(marker).map_or(command, |(own, _)| own);
                let command = command.split_once("|| test_failed=true")?.0;
                let id = command.split_once("--dynamic-scenario ")?.1;
                let id = id.split_whitespace().next()?.trim_end_matches('"');
                ids.contains(id).then(|| name.to_owned())
            })
            .collect()
    }

    #[test]
    fn isolated_metrics_lifetime_coverage_requires_default_execution_and_failure_propagation() {
        let runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));
        let script = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/test_metrics_lifetime.sh"
        ));
        let (targeted, _) = runner_suite_sweeps(runner).unwrap();
        let covered = |runner: &str, script: &str| {
            isolated_dynamic_runner_names_covered_by_default(runner, targeted, &[("metrics_lifetime", script)])
        };
        assert_eq!(covered(runner, script), BTreeSet::from(["Dyn_MetricsLifetime".into()]));
        for broken in [
            runner.replace("        \"metrics_lifetime\"\n", ""),
            runner.replace(
                "${SCRIPT_DIR}/test_metrics_lifetime.sh",
                "${SCRIPT_DIR}/test_missing.sh",
            ),
            runner.replace("if ! run_isolated_scenarios; then", "if false; then"),
            runner.replace(
                "if ! run_isolated_scenarios; then",
                "if ! run_isolated_scenarios || true; then",
            ),
            runner.replace(
                "log_error \"FAIL: isolated standalone scenarios\"\n            exit 1",
                "log_error \"FAIL: isolated standalone scenarios\"\n            true",
            ),
        ] {
            assert!(covered(&broken, script).is_empty());
        }
        let invocation = "EDGION_TEST_METRICS_LIFETIME=1 \"$TEST_CLIENT_BIN\" -g --admin-port \"$CTRL_ADMIN_PORT\" --dynamic-scenario MetricsLifetime";
        for broken in [
            script.replace("EDGION_TEST_METRICS_LIFETIME=1 ", ""),
            script.replace("EDGION_TEST_METRICS_LIFETIME=1 ", "EDGION_TEST_METRICS_LIFETIME=0 "),
            script.replace(invocation, &format!("if false; then\n{invocation}\nfi")),
            script.replace(invocation, &format!("unused_scenario() {{\n{invocation}\n}}")),
            script.replace(
                "--dynamic-scenario MetricsLifetime",
                "--dynamic-scenario MissingScenario",
            ),
            script.replace(
                "--dynamic-scenario MetricsLifetime",
                "--dynamic-scenario MetricsLifetime || true",
            ),
            script.replace("set -euo pipefail", "set -uo pipefail"),
        ] {
            assert!(covered(runner, &broken).is_empty());
        }
    }

    #[test]
    fn tls_geo_stage1_uses_supported_passthrough_without_weakening_terminate_gates() {
        let gateway: edgion_resources::Gateway = yaml_serde::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/TLSRoute/GeoRestriction/02_Gateway.yaml"
        )))
        .unwrap();
        let value: serde_json::Value = serde_json::to_value(gateway).unwrap();
        assert_eq!(value["spec"]["listeners"][0]["tls"]["mode"], "Passthrough");
        assert!(value["spec"]["listeners"][0]["tls"].get("certificateRefs").is_none());
        let route: edgion_resources::TLSRoute = yaml_serde::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/TLSRoute/GeoRestriction/04_TLSRoute.yaml"
        )))
        .unwrap();
        let value: serde_json::Value = serde_json::to_value(route).unwrap();
        assert_eq!(
            value["spec"]["rules"][0]["backendRefs"][0]["name"],
            "test-https-backend"
        );
        assert_eq!(value["spec"]["rules"][0]["backendRefs"][0]["port"], 30051);
        let source = include_str!("test_client.rs");
        let gate = source
            .rsplit("    if !suites::tls_route::tls_route_terminate_tests_enabled()")
            .next()
            .unwrap()
            .split("    {\n        let reason")
            .next()
            .unwrap();
        assert!(!gate.contains("\"TLSRoute/GeoRestriction\""));
        assert!(gate.contains("\"TLSRoute/Basic\""));
        assert!(gate.contains("\"TLSRoute/StreamPlugins\""));
    }

    #[test]
    fn post_run_geo_fixtures_decode_as_canonical_native_and_kubernetes_types() {
        use serde::Deserialize;
        use std::path::Path;

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let paths = [
            "integration/conf/TCPRoute/GeoRestriction/00_EdgionConfigData_geo-stream-chain-deny.yaml",
            "integration/conf/TCPRoute/GeoRestriction/00_EdgionConfigData_geo-stream-loopback-allow.yaml",
            "k8s/conf/TCPRoute/GeoRestriction/00_EdgionConfigData_geo-stream-chain-deny.yaml",
            "k8s/conf/TCPRoute/GeoRestriction/00_EdgionConfigData_geo-stream-chain-deny-other.yaml",
            "k8s/conf/TCPRoute/GeoRestriction/00_EdgionConfigData_geo-stream-loopback-allow.yaml",
            "integration/conf/TLSRoute/GeoRestriction/02_Gateway.yaml",
            "integration/conf/TLSRoute/GeoRestriction/04_TLSRoute.yaml",
            "integration/conf/TLSRoute/GeoRestriction/Service_test-https-backend.yaml",
            "integration/conf/TLSRoute/GeoRestriction/EndpointSlice_test-https-backend.yaml",
            "k8s/conf/TLSRoute/GeoRestriction/resources.yaml",
            "k8s/conf/TLSRoute/GeoRestriction/Service_test-https-backend.yaml",
            "integration/conf/EdgionPlugins/ResponseCache/DynamicTest/updates/target/02_EndpointSlice.yaml",
        ];
        let mut count = 0;
        for path in paths {
            let yaml = std::fs::read_to_string(root.join(path)).unwrap();
            for document in yaml_serde::Deserializer::from_str(&yaml) {
                let value = yaml_serde::Value::deserialize(document).unwrap();
                let expected_namespace = if path.starts_with("integration/conf/EdgionPlugins/ResponseCache/") {
                    "edgion-default"
                } else {
                    "edgion-test"
                };
                assert_eq!(
                    value["metadata"]["namespace"].as_str(),
                    Some(expected_namespace),
                    "{path}"
                );
                match value["kind"].as_str().unwrap() {
                    "EdgionConfigData" => {
                        let _: edgion_resources::EdgionConfigData = yaml_serde::from_value(value).unwrap();
                    }
                    "EdgionStreamPlugins" => {
                        let _: edgion_resources::EdgionStreamPlugins = yaml_serde::from_value(value).unwrap();
                    }
                    "Gateway" => {
                        let _: edgion_resources::Gateway = yaml_serde::from_value(value).unwrap();
                    }
                    "TLSRoute" => {
                        let _: edgion_resources::TLSRoute = yaml_serde::from_value(value).unwrap();
                    }
                    "Service" => {
                        let _: k8s_openapi::api::core::v1::Service = yaml_serde::from_value(value).unwrap();
                    }
                    "EndpointSlice" => {
                        let _: k8s_openapi::api::discovery::v1::EndpointSlice = yaml_serde::from_value(value).unwrap();
                    }
                    other => panic!("unexpected fixture kind {other}"),
                }
                count += 1;
            }
        }
        assert_eq!(count, 14);
        assert!(!root
            .join("integration/conf/TLSRoute/GeoRestriction/03_EdgionTls.yaml")
            .exists());
    }

    #[test]
    fn response_cache_target_update_only_replaces_origin_port() {
        let initial: k8s_openapi::api::discovery::v1::EndpointSlice = yaml_serde::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/EdgionPlugins/ResponseCache/DynamicTest/initial/02_EndpointSlice.yaml"
        )))
        .unwrap();
        let target: k8s_openapi::api::discovery::v1::EndpointSlice = yaml_serde::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/EdgionPlugins/ResponseCache/DynamicTest/updates/target/02_EndpointSlice.yaml"
        )))
        .unwrap();
        let mut expected = serde_json::to_value(initial).unwrap();
        expected["ports"][0]["port"] = serde_json::json!(30002);
        assert_eq!(serde_json::to_value(target).unwrap(), expected);

        let mut initial: k8s_openapi::api::core::v1::Service = yaml_serde::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/k8s/conf/EdgionPlugins/ResponseCache/DynamicTest/initial/01_Service.yaml"
        )))
        .unwrap();
        let target: k8s_openapi::api::core::v1::Service = yaml_serde::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/k8s/conf/EdgionPlugins/ResponseCache/DynamicTest/updates/target/01_Service.yaml"
        )))
        .unwrap();
        use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
        let port = &mut initial.spec.as_mut().unwrap().ports.as_mut().unwrap()[0];
        assert_eq!(port.port, 30001);
        assert_eq!(port.target_port, Some(IntOrString::Int(30001)));
        port.target_port = Some(IntOrString::Int(30002));
        assert_eq!(target, initial);
    }

    #[test]
    fn dynamic_default_coverage_requires_registered_id_and_actual_enumeration() {
        let dispatcher = dynamic_dispatcher_fixture();
        let targeted = r#"
run_test "Dyn_WafDynamic" "client -r EdgionPlugins" || test_failed=true
run_test "StaticBeforeDynamic" "client -r EdgionPlugins" || test_failed=true
run_test "NamedDynamic" "client --dynamic-scenario GraphqlRateLimitDynamic" || test_failed=true
run_test "Dyn_Unknown" "client --dynamic-scenario GraphqlRateLimitTypo" || test_failed=true
"#;
        let default = "run_dynamic_scenarios || test_failed=true";
        assert_eq!(
            dynamic_runner_names_covered_by_default(dispatcher, targeted, default),
            BTreeSet::from(["NamedDynamic".to_owned()])
        );
        assert!(dynamic_runner_names_covered_by_default(dispatcher, targeted, "").is_empty());
        assert!(
            dynamic_runner_names_covered_by_default(dispatcher, targeted, "run_dynamic_scenarios || true").is_empty()
        );
        for missing in [
            "--list-dynamic-scenarios",
            "for scenario in $ids; do",
            r#"run_test "Dyn_${scenario}""#,
        ] {
            assert!(dynamic_runner_names_covered_by_default(
                &dispatcher.replace(missing, "removed"),
                targeted,
                default
            )
            .is_empty());
        }
    }

    fn default_dispatches_registered_dynamic_suite(runner: &str, default: &str, suite: &str) -> bool {
        let Some(id) = suite.strip_prefix("Dyn_") else {
            return false;
        };
        if !dynamic::all().iter().any(|scenario| scenario.id == id)
            || !default.contains("run_dynamic_scenarios || test_failed=true")
        {
            return false;
        }
        let Some((function, _)) = runner
            .split_once("run_dynamic_scenarios() {")
            .and_then(|(_, body)| body.split_once("\n}\n"))
        else {
            return false;
        };
        let logical_lines = function.replace("\\\n", " ");
        let normalized = logical_lines.split_whitespace().collect::<Vec<_>>().join(" ");
        function.contains(r#"if ! ids=$("$test_client" --list-dynamic-scenarios); then"#)
            && function.contains("for scenario in $ids; do")
            && normalized.contains(r#"run_test "Dyn_${scenario}" "${test_client} -g --dynamic-scenario ${scenario}""#)
    }

    fn dynamic_dispatcher_fixture() -> &'static str {
        concat!(
            "run_dynamic_scenarios() {\n",
            "    if ! ids=$(\"$test_client\" --list-dynamic-scenarios); then\n        return 1\n    fi\n",
            "    for scenario in $ids; do\n",
            "        run_test \"Dyn_${scenario}\" \"${test_client} -g --dynamic-scenario ${scenario}\"\n",
            "    done\n}\n"
        )
    }

    #[test]
    fn dynamic_default_coverage_requires_registry_enumeration_and_dispatch() {
        let dispatcher = dynamic_dispatcher_fixture();
        let default = "run_dynamic_scenarios || test_failed=true";
        let suite = "Dyn_WafDynamic";
        assert!(default_dispatches_registered_dynamic_suite(dispatcher, default, suite));
        let continued = dispatcher.replace("\" \"${test_client}", "\" \\\n            \"${test_client}");
        assert!(default_dispatches_registered_dynamic_suite(&continued, default, suite));
        assert!(!default_dispatches_registered_dynamic_suite(
            dispatcher,
            default,
            "Dyn_UnknownScenario"
        ));
        assert!(!default_dispatches_registered_dynamic_suite(
            dispatcher,
            default,
            "DownstreamTlsOffloadTimeout"
        ));
        assert!(!default_dispatches_registered_dynamic_suite(dispatcher, "", suite));
        for missing in [
            "--list-dynamic-scenarios",
            "for scenario in $ids; do",
            "run_test \"Dyn_${scenario}\"",
        ] {
            assert!(!default_dispatches_registered_dynamic_suite(
                &dispatcher.replace(missing, "removed"),
                default,
                suite
            ));
        }
    }

    #[test]
    fn default_tls_offload_timeout_retains_both_opt_in_conditions() {
        let runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));
        let (_, default) = runner_suite_sweeps(runner).unwrap();
        let opt_in = "if $FULL_TEST && [ \"${EDGION_TEST_DOWNSTREAM_TLS_OFFLOAD:-0}\" = \"1\" ]; then";
        let body = default
            .split_once(opt_in)
            .and_then(|(_, tail)| tail.split_once("\n        fi"))
            .unwrap()
            .0;
        assert!(body.contains("run_test \"DownstreamTlsOffloadTimeout\""));
        assert_eq!(default.matches("run_test \"DownstreamTlsOffloadTimeout\"").count(), 1);
    }

    #[test]
    fn empty_registry_is_valid() {
        validate_capability_registry("# kind\tid\trequired-capability\n").unwrap();
    }

    #[test]
    fn dynamic_registry_manifest_is_complete_unique_and_nonempty() {
        let actual: Vec<_> = dynamic::all()
            .iter()
            .map(|scenario| scenario.id)
            .filter(|id| *id != "MetricsLifetime")
            .collect();
        validate_dynamic_scenario_ids_for_fixture(&actual, false).unwrap();
        assert_eq!(actual.len(), EXPECTED_DYNAMIC_SCENARIO_IDS.len());
        assert!(validate_dynamic_scenario_ids_for_fixture(&actual, true).is_err());

        let mut dedicated = actual.clone();
        dedicated.push("MetricsLifetime");
        validate_dynamic_scenario_ids_for_fixture(&dedicated, true).unwrap();
        assert!(validate_dynamic_scenario_ids_for_fixture(&dedicated, false).is_err());

        for fixture in [false, true] {
            assert!(validate_dynamic_scenario_ids_for_fixture(&[], fixture).is_err());
            assert!(validate_dynamic_scenario_ids_for_fixture(&[""], fixture).is_err());
            let mut duplicate = if fixture { dedicated.clone() } else { actual.clone() };
            duplicate.push(actual[0]);
            assert!(validate_dynamic_scenario_ids_for_fixture(&duplicate, fixture).is_err());
            let mut missing = if fixture { dedicated.clone() } else { actual.clone() };
            missing.remove(0);
            assert!(validate_dynamic_scenario_ids_for_fixture(&missing, fixture).is_err());
            let mut unexpected = if fixture { dedicated.clone() } else { actual.clone() };
            unexpected.push("UnknownScenario");
            assert!(validate_dynamic_scenario_ids_for_fixture(&unexpected, fixture).is_err());
        }
    }

    #[test]
    fn metrics_lifetime_listener_matches_its_canonical_port_contract() {
        let config: PortConfig = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/ports.json"
        )))
        .unwrap();
        let (key, kind) = dynamic_port_contract("MetricsLifetime").unwrap().unwrap();
        assert_eq!(key, "HTTPRoute/MetricsLifetime");
        assert_eq!(kind, edgion_tests::port_config::PortKind::Http);
        let port = config.require_port(key, kind).unwrap();
        assert_eq!(port, 31149);
        let gateway: yaml_serde::Value = yaml_serde::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/HTTPRoute/MetricsLifetime/Gateway_default_metrics-lifetime.yaml"
        )))
        .unwrap();
        let listener = &gateway["spec"]["listeners"][0];
        assert_eq!(listener["name"].as_str(), Some("http"));
        assert_eq!(listener["protocol"].as_str(), Some("HTTP"));
        assert_eq!(listener["port"].as_u64(), Some(u64::from(port)));
    }

    #[test]
    fn shell_dynamic_enumeration_failure_is_never_a_successful_noop() {
        let runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));
        let function = runner
            .split_once("run_dynamic_scenarios() {")
            .and_then(|(_, rest)| rest.split_once("\n}\n"))
            .map(|(body, _)| body)
            .expect("runner must define run_dynamic_scenarios");

        assert!(function.contains(r#"if ! ids=$("$test_client" --list-dynamic-scenarios); then"#));
        assert!(
            !function.contains("2>/dev/null"),
            "enumeration stderr must remain visible"
        );
        assert!(
            !function.contains("|| true"),
            "enumeration failure must not be suppressed"
        );
        assert!(function.contains("Dynamic scenario enumeration returned an empty registry"));
        assert_eq!(
            runner.matches("run_dynamic_scenarios || test_failed=true").count(),
            2,
            "both dynamic-enumeration call sites must fail the run"
        );
    }

    #[test]
    fn integration_readmes_publish_only_supported_runner_commands_and_artifacts() {
        let scripts_readme = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/integration/scripts/README.md"));
        let gateway_readme = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/Gateway/README.md"
        ));
        let dynamic_readme = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/Gateway/DynamicTest/README.md"
        ));
        let dynamic_summary = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/Gateway/DynamicTest/TEST_SUMMARY.md"
        ));
        let prepare = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/utils/prepare.sh"
        ));

        for document in [scripts_readme, gateway_readme, dynamic_readme, dynamic_summary] {
            for unsupported in ["--test ", "--skip ", "--dynamic-test"] {
                assert!(
                    !document.contains(unsupported),
                    "unsupported runner option {unsupported}"
                );
            }
        }
        for supported in ["-r HTTPRoute", "-i Match", "--no-prepare", "--full-test", "--suites"] {
            assert!(scripts_readme.contains(supported), "README must document {supported}");
        }
        let expected_artifacts: BTreeSet<_> = [
            "edgion-controller",
            "edgion-gateway",
            "edgion-cli",
            "test_server",
            "test_client",
            "test_client_direct",
            "resource_diff",
            "config_load_validator",
            "cache_residue",
            "credential_reservation_redis",
            "token_bucket_partial_refill_redis",
            "oidc_egress_resolver",
        ]
        .into_iter()
        .collect();
        let artifact_section = scripts_readme
            .split_once("Built artifacts under `target/debug/`:")
            .and_then(|(_, rest)| rest.split_once("\n\nOutput location:"))
            .map(|(section, _)| section)
            .expect("README must contain the prepared artifact section");
        let documented_artifacts: BTreeSet<_> = artifact_section
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- `"))
            .filter_map(|line| line.split_once('`').map(|(artifact, _)| artifact))
            .collect();
        assert_eq!(documented_artifacts, expected_artifacts);

        let mut prepared_artifacts: BTreeSet<_> = prepare
            .lines()
            .filter_map(|line| {
                line.split_once("--bin ")
                    .and_then(|(_, name)| name.split_whitespace().next())
                    .map(|name| name.trim_end_matches(';'))
            })
            .collect();
        if let Some((_, rest)) = prepare.split_once("for ignored_test in ") {
            let names = rest.split_once(';').map(|(names, _)| names).unwrap_or_default();
            prepared_artifacts.extend(names.split_whitespace());
        }
        assert!(
            prepare.contains("test_oidc_egress.sh") && prepare.contains("--build-resolver-only"),
            "prepare must build the OIDC egress resolver before runtime"
        );
        prepared_artifacts.insert("oidc_egress_resolver");
        assert_eq!(documented_artifacts, prepared_artifacts);
    }

    #[test]
    fn rejects_malformed_unknown_and_duplicate_entries() {
        assert!(validate_capability_registry("suite base body-buffering\n").is_err());
        assert!(validate_capability_registry("suite\tbase\tunknown\n").is_err());
        assert!(validate_capability_registry("other\tbase\tbody-buffering\n").is_err());
        assert!(validate_capability_registry("suite\tbase\tbody-buffering\nsuite\tbase\tbody-buffering\n").is_err());
    }

    #[test]
    fn suite_capability_applies_to_nested_config_only() {
        assert!(capability_entry_applies(
            "suite",
            "EdgionPlugins/Body",
            "EdgionPlugins/Body"
        ));
        assert!(capability_entry_applies(
            "suite",
            "EdgionPlugins/Body",
            "EdgionPlugins/Body/initial"
        ));
        assert!(!capability_entry_applies(
            "suite",
            "EdgionPlugins/Body",
            "EdgionPlugins/BodyOther"
        ));
        assert!(!capability_entry_applies(
            "dynamic",
            "body-reload",
            "body-reload/initial"
        ));
    }

    #[test]
    fn every_dynamic_scenario_has_a_valid_listener_contract() {
        let config: PortConfig = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/ports.json"
        )))
        .expect("ports.json must parse");

        for scenario in dynamic::all() {
            if let Some((key, kind)) = dynamic_port_contract(scenario.id).expect("scenario contract must be declared") {
                config
                    .require_port(key, kind)
                    .unwrap_or_else(|error| panic!("scenario `{}`: {error}", scenario.id));
            }
        }
    }

    #[test]
    fn every_registered_data_plane_suite_has_a_primary_port() {
        let config: PortConfig = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/ports.json"
        )))
        .expect("ports.json must parse");
        let source = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/client/test_client.rs"));
        let arms = source
            .split_once("\nfn add_suites_for_suite")
            .expect("suite registration function must exist")
            .1;
        let arms = arms
            .split_once("\n}\n")
            .expect("suite registration function must end")
            .0;
        let suites: BTreeSet<_> = arms
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                line.strip_prefix('"')
                    .and_then(|rest| rest.find('"').map(|end| &rest[..end]))
                    .filter(|suite| suite.contains('/'))
            })
            .collect();
        assert!(
            suites.len() > 100,
            "suite registration parser found only {} entries",
            suites.len()
        );

        let failures: Vec<_> = suites
            .into_iter()
            .filter(|suite| *suite != "Services/acme")
            .filter_map(|suite| {
                let key = suite_to_port_key(suite);
                required_port_kind(key).and_then(|kind| {
                    config
                        .require_port(key, kind)
                        .err()
                        .map(|error| format!("{suite} -> {key}: {error}"))
                })
            })
            .collect();
        assert!(
            failures.is_empty(),
            "invalid suite listener mappings:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn k8s_mounts_the_canonical_port_registry() {
        let deployment = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/k8s/kubernetes/test/test-client/deployment.yaml"
        ));
        let deploy_script = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/k8s/scripts/common/deploy_integration.sh"
        ));

        assert!(!deployment.contains("ports.json: |"));
        assert!(deployment.contains("name: test-ports"));
        assert!(deployment.contains("mountPath: /usr/local/edgion/conf"));
        assert!(!deployment.contains("subPath: ports.json"));
        assert!(deploy_script.contains("edgion-tests/integration/conf/ports.json"));
        assert!(deploy_script.contains("create configmap edgion-test-ports"));
        assert!(deploy_script.contains("rollout restart deployment/edgion-test-client"));
    }

    #[test]
    fn xml_fixture_plugins_validate_before_wire_execution() {
        for source in [
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/integration/conf/EdgionPlugins/DslBody/EdgionPlugins_dsl-xml.yaml")),
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/integration/conf/EdgionPlugins/DslBody/DynamicTest/initial/EdgionPlugins_dsl-xml-dynamic.yaml")),
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/integration/conf/EdgionPlugins/DslBody/DynamicTest/updates/to_updated/EdgionPlugins_dsl-xml-dynamic.yaml")),
        ] {
            let plugin: edgion_resources::EdgionPlugins = yaml_serde::from_str(source).unwrap();
            let errors = plugin.validate_plugins();
            assert!(errors.is_empty(), "XML fixture {}: {errors:?}", plugin.metadata.name.unwrap());
        }
    }

    #[test]
    fn body_suites_are_registered_in_resource_and_default_sweeps() {
        let runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));
        assert!(
            runner.contains(r#"log_warn "${name} test skipped""#),
            "capability skips must use the runner's defined warning helper"
        );
        let starter = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/utils/start_all_with_conf.sh"
        ));
        assert!(
            starter.contains("body-buffering=enabled"),
            "the shared starter must verify the Gateway capability snapshot"
        );
        for suite in ["DslBody", "BodyPlugins", "JsonSchemaValidation"] {
            let registration = format!("EdgionPlugins_{suite}");
            validate_single_runner_registration(runner, &registration).unwrap_or_else(|error| panic!("{error}"));
            let resource_preloads = runner
                .lines()
                .find(|line| {
                    line.trim_start()
                        .starts_with("suites=\"${base_suites},EdgionBackend/SingleProvider,")
                })
                .expect("EdgionPlugins resource-wide preload list must exist");
            assert_eq!(
                resource_preloads.matches(&format!("EdgionPlugins/{suite}")).count(),
                1,
                "{suite} config must be included in the EdgionPlugins resource-wide load list"
            );
        }
    }

    #[test]
    fn runner_registration_accepts_one_entry_in_each_sweep() {
        let runner = runner_fixture(&["Suite"], &["Suite"]);
        assert!(validate_single_runner_registration(&runner, "Suite").is_ok());
    }

    #[test]
    fn runner_registration_rejects_duplicate_targeted_entries() {
        let runner = runner_fixture(&["Suite", "Suite"], &["Suite"]);
        assert!(validate_single_runner_registration(&runner, "Suite").is_err());
    }

    #[test]
    fn runner_registration_rejects_missing_default_entry() {
        let runner = runner_fixture(&["Suite"], &[]);
        assert!(validate_single_runner_registration(&runner, "Suite").is_err());
    }

    #[test]
    fn runner_registration_rejects_missing_targeted_entry_even_with_duplicate_defaults() {
        let runner = runner_fixture(&[], &["Suite", "Suite"]);
        assert!(validate_single_runner_registration(&runner, "Suite").is_err());
    }

    #[test]
    fn integration_report_covers_isolated_and_final_gates_before_finalization() {
        let runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));
        assert!(runner.contains(r#"report_test "Isolated_${name}" "PASS""#));
        assert!(runner.contains(r#"report_test "Isolated_${name}" "FAIL""#));
        assert!(runner.contains("Status: ${status}"));
        for phase in [
            r#"REPORT_PHASE="main tests""#,
            r#"REPORT_PHASE="Controller restart and Gateway resynchronization""#,
            r#"REPORT_PHASE="final metrics validation""#,
            r#"REPORT_PHASE="final unknown-field validation""#,
            r#"REPORT_PHASE="final requeue-loop validation""#,
            r#"REPORT_PHASE="final cache-residue validation""#,
        ] {
            assert!(runner.contains(phase), "runner must track phase {phase}");
        }

        let final_gate = runner
            .rfind("Final Step: Cache Residue Detection")
            .expect("runner must contain the final cache-residue gate");
        let final_pass = runner
            .rfind(r#"finalize_report "PASS""#)
            .expect("runner must finalize a passing report");
        let final_fail = runner
            .rfind(r#"finalize_report "FAIL""#)
            .expect("runner must finalize a failing report");
        let success_log = runner
            .rfind(r#"log_success "All tests passed!""#)
            .expect("runner must emit its final success message");
        assert!(final_pass > final_gate);
        assert!(final_fail > final_gate);
        assert!(final_pass > success_log);

        let finalize_body = runner
            .split_once("finalize_report() {")
            .and_then(|(_, rest)| rest.split_once("\n}"))
            .map(|(body, _)| body)
            .expect("runner must define finalize_report");
        let final_console_output = finalize_body
            .rfind(r#"echo "Report saved to: ${REPORT_FILE}""#)
            .expect("finalize_report must print the report path");
        let finalized_flag = finalize_body
            .rfind("REPORT_FINALIZED=true")
            .expect("finalize_report must set its terminal flag");
        assert!(finalized_flag > final_console_output);
    }

    #[test]
    fn mandatory_final_validation_prerequisites_fail_closed() {
        let runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));

        assert!(runner.contains("/metrics could not be read"));
        assert!(runner.contains("Unknown-config-fields check failed -- controller admin token unavailable"));
        assert!(runner.contains("controller.log is missing or unreadable"));
        assert!(runner.contains(r#"report_test "Final_RequeueDeadLoop" "FAIL""#));
        assert!(runner.contains(r#"report_test "Final_CacheResidue" "FAIL""#));
        assert!(runner.contains("invalid RESIDUE_MODE=${residue_mode}; expected fail or warn"));
        assert!(runner.contains("--timeout-secs 75"));
        assert!(!runner.contains(r#"report_test "Final_RequeueDeadLoop" "SKIP""#));
        assert!(runner.contains(r#"report_test "Final_CacheResidue" "SKIP" "0" "explicitly disabled""#));
    }

    #[test]
    fn shell_orchestrators_apply_owned_process_group_deadlines() {
        let main_runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));
        let aggregate_runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_all_integration.sh"
        ));
        let deadline_runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/utils/run_with_deadline.py"
        ));

        assert!(main_runner.contains("ISOLATED_SCENARIO_TIMEOUT_SECONDS"));
        assert!(main_runner.contains("ISOLATED_PHASE_TIMEOUT_SECONDS"));
        assert!(main_runner.contains(r#"report_test "Isolated_${name}" "TIMEOUT""#));
        assert!(main_runner.contains("Timed out: ${TIMED_OUT_TESTS}"));
        assert!(aggregate_runner.contains("JOB_TIMEOUT_SECONDS"));
        assert!(aggregate_runner.contains("RUN_TIMEOUT_SECONDS"));
        assert!(aggregate_runner.contains(r#"RESULT_STATUS+=("TIMEOUT")"#));
        assert!(aggregate_runner.contains("trap 'forward_termination TERM' TERM"));
        assert!(aggregate_runner.contains("CURRENT_WATCHDOG_PID=$!"));
        assert!(aggregate_runner.contains("BUILD_BLOCKED_STATUS"));
        assert!(deadline_runner.contains("start_new_session=True"));
        assert!(deadline_runner.contains("os.killpg"));
        assert!(deadline_runner.contains("signal.SIGTERM"));
        assert!(deadline_runner.contains("signal.SIGKILL"));
    }

    #[test]
    fn execution_phase_uses_only_precompiled_test_artifacts() {
        let main_runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));
        let aggregate_runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_all_integration.sh"
        ));
        let acme_runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_acme_test.sh"
        ));
        let prepare = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/utils/prepare.sh"
        ));

        assert!(!main_runner.contains("cargo build"));
        assert!(!main_runner.contains("cargo test"));
        assert!(main_runner.contains("EDGION_CACHE_RESIDUE_BIN"));
        assert!(main_runner.contains("EDGION_CREDENTIAL_RESERVATION_TEST_BIN"));
        assert!(main_runner.contains("EDGION_TOKEN_BUCKET_PARTIAL_REFILL_TEST_BIN"));
        assert!(main_runner.contains("cache residue validator missing"));
        assert!(main_runner.contains("credential reservation test missing"));
        assert!(main_runner.contains("token bucket partial refill test missing"));
        assert!(main_runner.contains(r#"run_test "CredentialReservationRedis" "${test_bin} --ignored --nocapture""#));
        assert!(main_runner.contains(r#"run_test "TokenBucketPartialRefillRedis" "${test_bin} --ignored --nocapture""#));
        assert!(main_runner.contains("run_token_bucket_partial_refill_redis_test || test_failed=true"));
        assert!(!main_runner.contains(r#"\"${test_bin}\" --ignored --nocapture"#));
        let build_phase = main_runner
            .find(r#"REPORT_PHASE="build""#)
            .expect("main runner must have a build phase");
        let external_start = main_runner
            .find(r#"REPORT_PHASE="external dependency startup""#)
            .expect("main runner must have an external dependency phase");
        assert!(build_phase < external_start);
        assert!(aggregate_runner.contains(r#"run_acme_test.sh --no-build"#));
        assert!(aggregate_runner.contains(r#""$PREPARE_SCRIPT""#));
        assert!(!aggregate_runner.contains("exec cargo build"));

        let runtime = acme_runner
            .split_once("# Start Pebble")
            .map(|(_, runtime)| runtime)
            .expect("ACME runner must have an explicit runtime boundary");
        assert!(!runtime.contains("cargo build"));
        assert!(!runtime.contains("cargo run"));
        assert!(runtime.contains(r#""$TEST_CLIENT_BIN" -r Services -i acme"#));

        assert!(prepare.contains("--bin cache_residue"));
        assert!(prepare.contains(r#"--test "$ignored_test""#));
        assert!(prepare.contains("--no-run"));
        assert!(prepare.contains("stable_ignored_test_bin"));
        assert!(prepare.contains(r#"source "${SCRIPT_DIR}/artifact_paths.sh""#));
        assert!(prepare.contains("edgion_resolve_artifacts"));
        assert_eq!(
            prepare
                .matches(r#"export CARGO_TARGET_DIR="$EDGION_TEST_TARGET_DIR""#)
                .count(),
            2
        );
        let resolver = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/utils/artifact_paths.sh"
        ));
        assert!(resolver.contains(r#"EDGION_TEST_TARGET_DIR="${PROJECT_ROOT}/target""#));
        assert!(resolver.contains(r#"EDGION_TEST_TARGET_DIR="${PROJECT_ROOT}/target/llvm-cov-target""#));
        assert!(resolver.contains(r#"EDGION_TEST_BIN_DIR="${EDGION_TEST_TARGET_DIR}/${EDGION_TEST_PROFILE}""#));
    }

    #[test]
    fn every_edgion_plugins_sweep_item_with_own_fixtures_is_preloaded() {
        let runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));
        let dispatch_start = runner
            .find(r#"case "$G_RESOURCE" in"#)
            .expect("run_integration.sh must contain the resource dispatch block");
        let dispatch = &runner[dispatch_start..];
        let plugins_start = dispatch
            .find("\n            EdgionPlugins)")
            .expect("resource dispatch must contain EdgionPlugins");
        let plugins = &dispatch[plugins_start..];
        let plugins_end = plugins
            .find("\n            EdgionTls)")
            .expect("EdgionPlugins dispatch must be followed by EdgionTls");
        let plugins = &plugins[..plugins_end];

        let load_start = runner
            .find("# Auto-infer suites from resource/item")
            .expect("runner must contain automatic suite selection");
        let load = &runner[load_start..];
        let load_start = load
            .find(r#"if [ "$G_RESOURCE" = "EdgionPlugins" ]; then"#)
            .expect("automatic suite selection must contain EdgionPlugins");
        let resource_selection = &load[load_start..];
        let load_start = resource_selection
            .find(r#"if [ -z "$G_ITEM" ]; then"#)
            .expect("EdgionPlugins selection must contain a resource-wide branch");
        let shared_load = &resource_selection[..load_start];
        let load = &resource_selection[load_start..];
        let load_end = load
            .find("\n            else")
            .expect("resource-wide EdgionPlugins selection must have an item-specific branch");
        let load = &load[..load_end];

        let fixture_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("integration/conf/EdgionPlugins");
        let mut nonexistent_preloads: Vec<_> = edgion_plugin_preloads(shared_load)
            .chain(edgion_plugin_preloads(load))
            .filter(|entry| !fixture_root.join(entry).is_dir())
            .collect();
        nonexistent_preloads.sort_unstable();
        nonexistent_preloads.dedup();
        assert!(
            nonexistent_preloads.is_empty(),
            "EdgionPlugins resource-wide preload entries must name real fixture directories: \
             {nonexistent_preloads:?}"
        );

        let mut checked = 0usize;
        let mut missing = Vec::new();
        for line in plugins
            .lines()
            .filter(|line| line.contains("run_test \"EdgionPlugins_") && line.contains("-r EdgionPlugins -i "))
        {
            let item = line
                .split("-r EdgionPlugins -i ")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .expect("static EdgionPlugins invocation must name an item")
                .trim_end_matches('"');
            if fixture_root.join(item).is_dir() {
                checked += 1;
                let suite = format!("EdgionPlugins/{item}");
                if !suite_is_preloaded(load, &suite) {
                    missing.push(suite);
                }
            }
        }
        missing.sort();
        missing.dedup();

        assert!(checked > 30, "expected to check the full EdgionPlugins sweep");
        assert!(
            missing.is_empty(),
            "EdgionPlugins sweep item(s) have fixture directories that the resource-wide run does \
             not preload:\n  {missing:?}\nFix: add each directory to the full EdgionPlugins \
             `suites` list in run_integration.sh."
        );
    }

    fn edgion_plugin_preloads(load: &str) -> impl Iterator<Item = &str> {
        load.split([',', '"', '\n'])
            .map(str::trim)
            .filter_map(|entry| entry.strip_prefix("EdgionPlugins/"))
    }

    fn suite_is_preloaded(load: &str, suite: &str) -> bool {
        edgion_plugin_preloads(load)
            .map(|entry| format!("EdgionPlugins/{entry}"))
            .any(|entry| {
                suite == entry
                    || suite
                        .strip_prefix(entry.as_str())
                        .is_some_and(|suffix| suffix.starts_with('/'))
            })
    }

    #[test]
    fn suite_preload_requires_exact_directory_or_recursive_parent() {
        let load = r#"suites="${base_suites}, EdgionPlugins/DslBody,EdgionPlugins/PluginCondition""#;
        assert!(suite_is_preloaded(load, "EdgionPlugins/DslBody"));
        assert!(suite_is_preloaded(load, "EdgionPlugins/PluginCondition/AllConditions"));
        assert!(!suite_is_preloaded(load, "EdgionPlugins/Dsl"));
        assert!(!suite_is_preloaded(load, "EdgionPlugins/PluginConditionExtra"));
        assert!(!suite_is_preloaded(load, "EdgionPlugins/Csrf"));
    }

    /// Every registered suite is actually executed by some runner path.
    ///
    /// This is the outer guard. `every_targeted_sweep_suite_also_runs_in_the_default_sweep`
    /// below only compares the runner's two suite lists against each other, so a
    /// suite missing from **both** falls in its blind spot — which is exactly what
    /// happened: 25 registered suites (including `EdgionPlugins/Wasm` and
    /// `EdgionPlugins/RequestId`, whole plugins with real conf fixtures) were
    /// never executed by any runner, in either sweep, for an unknown length of time.
    ///
    /// Coverage is proven three ways, in order of preference:
    ///   1. the runner invokes it — resolved through the real `resolve_suite`, so
    ///      alias forms (`-g http-security`, `-g h2-mtls-sp`, ...) count;
    ///   2. a dynamic scenario drives it — matched on the suite id's last segment
    ///      against `dynamic::all()` ids, since `run_dynamic_scenarios` enumerates
    ///      those from the registry rather than from a hardcoded list;
    ///   3. an explicit `KNOWN_EXEMPT` entry with a stated reason.
    #[test]
    fn every_registered_suite_is_executed_by_some_runner_path() {
        // Suites that no runner invokes, by decision rather than oversight.
        // Adding an entry requires a reason; an empty list is the goal state.
        const KNOWN_EXEMPT: &[(&str, &str)] = &[
            ("all", "not a suite — the CLI keyword that expands to every suite"),
            (
                "tcp",
                "protocol shorthand handled by the direct-mode block, not a suite id",
            ),
            (
                "udp",
                "protocol shorthand handled by the direct-mode block, not a suite id",
            ),
            (
                "Services/acme",
                "ACME has its own runner (test_acme.sh); it boots a Pebble CA and is not part of \
                 the shared-Gateway sweep",
            ),
            (
                "HTTPRoute/Protocol",
                "parent grouping id; the concrete Protocol/* children are each invoked",
            ),
            (
                "Status/ObservedGeneration",
                "parent grouping id; the HighFrequency child runs as a dynamic scenario",
            ),
            (
                "HTTPRoute/Protocol/HTTPS",
                "alternate id for HttpsTestSuite, which the runner executes as EdgionTls/https",
            ),
            (
                "GRPCRoute/TLS",
                "alternate id for GrpcTlsTestSuite, which the runner executes as EdgionTls/grpctls",
            ),
            (
                "EdgionBackendTrafficPolicy/upstream_authority",
                "snake_case alias of EdgionBackendTrafficPolicy/UpstreamAuthority, which is invoked",
            ),
            ("EdgionTls", "resource-level id; every EdgionTls/* child is invoked"),
            ("Gateway", "resource-level id; every Gateway/* child is invoked"),
            ("GRPCRoute", "resource-level id; every GRPCRoute/* child is invoked"),
            ("TLSRoute", "resource-level id; every TLSRoute/* child is invoked"),
        ];

        let own_src = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/client/test_client.rs"));
        let runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));

        // Registered suite ids = the string patterns of `add_suites_for_suite`'s match arms.
        // Match the definition at column 0, not the first textual occurrence — this
        // test module sits above the function and mentions its name in a literal.
        let arms_start = own_src
            .find("\nfn add_suites_for_suite")
            .expect("add_suites_for_suite must be defined at column 0");
        let arms = &own_src[arms_start..];
        let arms_end = arms.find("\n}\n").expect("add_suites_for_suite must be terminated");
        let registered: BTreeSet<String> = arms[..arms_end]
            .lines()
            .filter_map(|l| {
                let t = l.trim();
                t.strip_prefix('"')
                    .and_then(|r| r.find('"').map(|e| r[..e].to_string()))
                    .filter(|s| !s.is_empty() && s.contains(|c: char| c.is_ascii_uppercase() || c == '/'))
            })
            .collect();
        assert!(
            registered.len() > 100,
            "expected >100 registered suites, parsed {} — the arm-extraction heuristic is stale",
            registered.len()
        );

        // What the runner actually invokes, canonicalized through resolve_suite.
        let mut invoked: BTreeSet<String> = BTreeSet::new();
        for (i, _) in runner.match_indices("${EDGION_TEST_CLIENT_BIN}") {
            let rest = &runner[i + "${EDGION_TEST_CLIENT_BIN}".len()..];
            let Some(end) = rest.find('"') else { continue };
            let args: Vec<&str> = rest[..end].split_whitespace().collect();
            if args.iter().any(|a| a.contains('$')) && !args.contains(&"-r") {
                continue; // dynamic `${item_safe}` invocation, nothing static to resolve
            }
            let val = |flag: &str| -> Option<String> {
                args.iter()
                    .position(|a| *a == flag)
                    .and_then(|p| args.get(p + 1))
                    .filter(|v| !v.starts_with('-') && !v.contains('$'))
                    .map(|v| v.to_string())
            };
            let (r, it) = (val("-r"), val("-i"));
            // `resolve_suite` short-circuits on `legacy`, so it may only be read
            // when there is no `-r` — otherwise the first bare token is `-r`'s own
            // value and every invocation resolves to the resource name.
            let legacy = if r.is_some() {
                None
            } else {
                args.iter()
                    .find(|a| !a.starts_with('-') && !a.contains('$'))
                    .map(|s| s.to_string())
            };
            if r.is_none() && legacy.is_none() {
                continue;
            }
            invoked.insert(resolve_suite(r.as_deref(), it.as_deref(), legacy.as_deref()));
        }

        // A suite counts as dynamic-covered when a registered scenario drives it.
        // Matched exactly, two ways, rather than by prefix — a prefix rule would
        // let a parent id inherit a child scenario's coverage:
        //   `conf_path == "<suite>/DynamicTest"`  (the usual layout), or
        //   `conf_path == "<suite>Test"`          (Gateway/Dynamic -> Gateway/DynamicTest).
        // The scenario id itself is also accepted when it equals the suite's last
        // segment (EdgionPlugins/BasicAuthDynamic -> "BasicAuthDynamic").
        let scenario_ids: BTreeSet<&str> = dynamic::all().iter().map(|s| s.id).collect();
        let conf_paths: BTreeSet<&str> = dynamic::all().iter().map(|s| s.conf_path).collect();
        let dynamic_covers = |suite: &str| -> bool {
            scenario_ids.contains(suite.rsplit('/').next().unwrap_or(suite))
                || conf_paths.contains(format!("{suite}/DynamicTest").as_str())
                || conf_paths.contains(format!("{suite}Test").as_str())
        };

        let mut missing: Vec<String> = registered
            .iter()
            .filter(|s| !invoked.contains(*s))
            .filter(|s| !dynamic_covers(s))
            .filter(|s| !KNOWN_EXEMPT.iter().any(|(k, _)| k == s))
            .cloned()
            .collect();
        missing.sort();

        assert!(
            missing.is_empty(),
            "registered test suite(s) that NO runner path executes — they compile, they have conf \
             fixtures, and they never run:\n  {missing:?}\n\
             Fix: add a `run_test` line to run_integration.sh (both the `-r <Resource>` dispatch \
             and the default sweep), or add a KNOWN_EXEMPT entry stating why it cannot run."
        );
    }

    /// Every suite reachable via `-r <Resource>` must also run in the default sweep.
    ///
    /// `run_integration.sh` carries the suite list twice: once inside the
    /// `case "$G_RESOURCE" in` block that serves `-r <Resource>`, and once in the
    /// default full run. `cicd/coverage.sh` invokes the script with no arguments,
    /// i.e. the default list — so a suite present only in the targeted block is
    /// **never executed by CI**, and the failure is silent because the report
    /// only counts tests that ran.
    ///
    /// This has already happened twice. Commit `82fcfda3` (2026-06-24) created
    /// the duplication and added suites to the targeted block only; six suites
    /// went unexecuted for up to five weeks (`EdgionPlugins_Cors`,
    /// `HTTPRoute_Protocol_{H2C,GrpcWeb,H2TrailerMalformed}`,
    /// `GRPCRoute_Delegation`, `TCPRoute_GlobalConnectionIpRestriction`). The
    /// hardcoded three-suite check above was the first patch for one instance of
    /// this; this test generalizes it to the whole list.
    ///
    /// A targeted entry may be satisfied by finer-grained default entries — the
    /// targeted block runs bundles like `HTTPRoute_Backend` where the default
    /// sweep runs `HTTPRoute_Backend_WeightedBackend` and friends — so an
    /// `EXACT` or `EXACT_` prefix match both count as covered.
    #[test]
    fn every_targeted_sweep_suite_also_runs_in_the_default_sweep() {
        let runner = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/scripts/integration/run_integration.sh"
        ));

        let (targeted, default_sweep) =
            runner_suite_sweeps(runner).expect("run_integration.sh must define both suite sweeps");

        // Collect `run_test "<name>"` names from a region.
        let names = |region: &str| -> Vec<String> {
            region
                .match_indices("run_test \"")
                .filter_map(|(i, _)| {
                    let after = &region[i + "run_test \"".len()..];
                    after.find('"').map(|end| after[..end].to_string())
                })
                .collect()
        };

        // Suites deliberately reachable only via `-r <Resource>`. Each entry is a
        // KNOWN COVERAGE GAP, recorded rather than silently tolerated; adding the
        // suite to the default sweep and deleting the entry is always the fix.
        // Empty is the goal state — keep it that way.
        const KNOWN_TARGETED_ONLY: &[(&str, &str)] = &[];

        let targeted_names = names(targeted);
        let mut dynamic_covered = dynamic_runner_names_covered_by_default(runner, targeted, default_sweep);
        dynamic_covered.extend(isolated_dynamic_runner_names_covered_by_default(
            runner,
            targeted,
            &[(
                "metrics_lifetime",
                include_str!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/integration/scripts/integration/test_metrics_lifetime.sh"
                )),
            )],
        ));
        assert!(
            targeted_names.len() > 50,
            "expected the targeted block to hold the bulk of the suite list, found {} — \
             the region markers in this test are probably out of date",
            targeted_names.len()
        );

        let mut missing: Vec<String> = targeted_names
            .iter()
            // `run_test "Foo_${item_safe}"` is the dynamic `-i <Item>` path, not a
            // static suite name; there is nothing for the default sweep to match.
            .filter(|n| !n.contains('$'))
            .filter(|n| !dynamic_covered.contains(n.as_str()))
            .filter(|n| !KNOWN_TARGETED_ONLY.iter().any(|(known, _)| *known == n.as_str()))
            .filter(|n| {
                !default_sweep.contains(&format!("run_test \"{n}\""))
                    && !default_sweep.contains(&format!("run_test \"{n}_"))
            })
            .cloned()
            .collect();
        missing.sort();
        missing.dedup();

        assert!(
            missing.is_empty(),
            "suite(s) runnable via `-r <Resource>` but absent from the default sweep, so \
             `cicd/coverage.sh` never executes them:\n  {missing:?}\n\
             Fix: add a matching `run_test` line to the default full-run block of \
             run_integration.sh (the section after the `case \"$G_RESOURCE\"` dispatch)."
        );
    }
}

#[derive(Parser, Debug)]
#[command(name = "test-client")]
#[command(about = "Edgion ")]
struct Cli {
    /// Resource type (HTTPRoute, GRPCRoute, TCPRoute, UDPRoute, TLS, Security, Plugins)
    #[arg(short = 'r', long = "resource")]
    resource: Option<String>,

    /// sub-item (Match, Backend, Filters, Protocol )
    #[arg(short = 'i', long = "item")]
    item: Option<String>,

    /// Enable gateway mode (tests target the running Edgion gateway).
    #[arg(short = 'g', long = "gateway")]
    gateway: bool,

    #[arg(long, default_value = "127.0.0.1")]
    target_host: String,

    #[arg(long, default_value = "30001")]
    http_port: u16,

    #[arg(long, default_value = "30021")]
    grpc_port: u16,

    #[arg(long, default_value = "30005")]
    websocket_port: u16,

    #[arg(long, default_value = "30010")]
    tcp_port: u16,

    #[arg(long, default_value = "30011")]
    udp_port: u16,

    #[arg(long, default_value = "10443")]
    https_port: u16,

    #[arg(long, default_value = "18443")]
    grpc_https_port: u16,

    #[arg(long, default_value = "12101")]
    admin_port: u16,

    #[arg(long)]
    json: bool,

    #[arg(long, default_value = "test_report.json")]
    json_output: String,

    #[arg(short, long)]
    verbose: bool,

    /// Include slow, wall-clock integration cases in suites that define them.
    #[arg(long)]
    full_test: bool,

    /// Test phase supported by the selected dynamic suite (e.g. initial, invalid, update)
    #[arg(long)]
    phase: Option<String>,

    /// List all registered dynamic scenario ids (one per line) and exit.
    #[arg(long = "list-dynamic-scenarios")]
    list_dynamic_scenarios: bool,

    /// Run a single dynamic scenario by id.
    #[arg(long = "dynamic-scenario")]
    dynamic_scenario: Option<String>,

    /// Legacy positional command (use -r/-i instead).
    #[arg(value_name = "COMMAND")]
    legacy_command: Option<String>,
}

/// Resolve the test suite name from resource/item flags or a legacy command.
fn resolve_suite(resource: Option<&str>, item: Option<&str>, legacy: Option<&str>) -> String {
    if let Some(cmd) = legacy {
        return match cmd.to_lowercase().as_str() {
            "http" => "HTTPRoute/Basic".to_string(),
            "http-match" | "httpmatch" => "HTTPRoute/Match".to_string(),
            "http-redirect" | "httpredirect" => "HTTPRoute/Filters/Redirect".to_string(),
            "http-security" | "httpsecurity" => "HTTPRoute/Filters/Security".to_string(),
            "https" => "EdgionTls/https".to_string(),
            "websocket" => "HTTPRoute/Protocol/WebSocket".to_string(),
            "h2c" => "HTTPRoute/Protocol/H2C".to_string(),
            "h2-trailer-malformed" | "h2trailermalformed" | "h2tm" => {
                "HTTPRoute/Protocol/H2TrailerMalformed".to_string()
            }
            "transport" | "http-transport" => "HTTPRoute/Transport".to_string(),
            "lb-rr" | "lbrr" | "lb-roundrobin" => "HTTPRoute/Backend/LBRoundRobin".to_string(),
            "lb-ch" | "lbch" | "lb-consistenthash" => "HTTPRoute/Backend/LBConsistentHash".to_string(),
            "lb-lc" | "lblc" | "lb-leastconn" => "HTTPRoute/Backend/LBLeastConn".to_string(),
            "lb-lc-rs" | "lblcrs" | "lb-leastconn-retry-on-status" => {
                "HTTPRoute/Backend/LBLeastConnRetryOnStatus".to_string()
            }
            "lb-ewma" | "lbewma" | "lb-ewma-test" => "HTTPRoute/Backend/LBEwma".to_string(),
            "lb-ewma-rs" | "lbewmars" | "lb-ewma-retry-on-status" => {
                "HTTPRoute/Backend/LBEwmaRetryOnStatus".to_string()
            }
            "weighted-backend" | "weightedbackend" => "HTTPRoute/Backend/WeightedBackend".to_string(),
            "timeout" => "HTTPRoute/Backend/Timeout".to_string(),
            "retry-on-status" | "retryonstatus" => "HTTPRoute/Backend/RetryOnStatus".to_string(),
            "per-try-timeout" | "pertrytimeout" => "HTTPRoute/Backend/PerTryTimeout".to_string(),
            "informational-retry" | "informationalretry" => "HTTPRoute/Backend/InformationalRetry".to_string(),
            "circuit-breaker" | "circuitbreaker" => "HTTPRoute/Backend/CircuitBreaker".to_string(),
            "health-check" | "healthcheck" => "HTTPRoute/Backend/HealthCheck".to_string(),
            "grpc-health-check" | "grpchealthcheck" => "HTTPRoute/Backend/GrpcHealthCheck".to_string(),
            "health-check-transition" | "healthcheck-transition" => {
                "HTTPRoute/Backend/HealthCheckTransition".to_string()
            }
            "session-persistence" | "sp" => "HTTPRoute/Backend/SessionPersistence".to_string(),
            "h2-mtls-sp" | "h2_mtls_sp" | "h2mtlssp" => "HTTPRoute/Backend/H2BackendMtlsPersistence".to_string(),
            "backend-tls-sni-host-override" | "backend-tls-sni" | "btls-sni" => {
                "HTTPRoute/Backend/BackendTLSSNIHostOverride".to_string()
            }
            "grpc" => "GRPCRoute/Basic".to_string(),
            "grpc-match" | "grpcmatch" => "GRPCRoute/Match".to_string(),
            "grpc-rate-limit" | "grpcratelimit" => "GRPCRoute/RateLimitLocal".to_string(),
            "grpc-terminal-headers-wire" => "GRPCRoute/TerminalHeadersWire".to_string(),
            "grpc-timeout-wire" | "grpctimeoutwire" => "GRPCRoute/TimeoutRewriteWire".to_string(),
            "grpc-sp" | "grpcsp" => "GRPCRoute/Backend/SessionPersistence".to_string(),
            "grpc-tls" | "grpctls" => "EdgionTls/grpctls".to_string(),
            "tcp" => "TCPRoute/Basic".to_string(),
            "tcp-keepalive-smoke" | "tcpkeepalivesmoke" => "TCPRoute/KeepaliveSmoke".to_string(),
            "tcp-denied-backend-ref" | "tcpdeniedbackendref" => "TCPRoute/DeniedBackendRef".to_string(),
            "udp" => "UDPRoute/Basic".to_string(),
            "udp-denied-backend-ref" | "udpdeniedbackendref" => "UDPRoute/DeniedBackendRef".to_string(),
            "mtls" => "EdgionTls/mTLS".to_string(),
            "security" => "Gateway/Security".to_string(),
            "stream-plugins" | "streamplugins" | "connection-filter" => "Gateway/StreamPlugins".to_string(),
            "tcp-stream-plugins" | "tcpstreamplugins" => "TCPRoute/StreamPlugins".to_string(),
            "udp-stream-plugins" | "udpstreamplugins" => "UDPRoute/StreamPlugins".to_string(),
            "tcp-gcir" | "tcpgcir" | "tcp-global-connection-ip-restriction" => {
                "TCPRoute/GlobalConnectionIpRestriction".to_string()
            }
            "tls" | "tls-route" | "tlsroute" => "TLSRoute/Basic".to_string(),
            "tls-pp2" | "tlspp2" | "tls-proxy-protocol" => "TLSRoute/ProxyProtocol".to_string(),
            "tls-stream-plugins" | "tlsstreamplugins" => "TLSRoute/StreamPlugins".to_string(),
            "tls-multi-sni" | "tlsmultisni" | "multi-sni" => "TLSRoute/MultiSNI".to_string(),
            "tls-passthrough" | "tlspassthrough" => "TLSRoute/Passthrough".to_string(),
            "tls-unknown-kind-backend" | "tlsunknownkindbackend" => "TLSRoute/UnknownKindBackend".to_string(),
            "tls-denied-backend-ref" | "tlsdeniedbackendref" => "TLSRoute/DeniedBackendRef".to_string(),
            "real-ip" | "realip" => "Gateway/RealIP".to_string(),
            "backend-tls" | "backendtls" => "Gateway/TLS/BackendTLS".to_string(),
            "backend-tls-san" | "backendtlssan" => "Gateway/TLS/BackendTLSSAN".to_string(),
            "backend-tls-gateway-cert" | "backendtlsgatewaycert" => "Gateway/TLS/BackendTLSGatewayCert".to_string(),
            "misdirected-request" | "misdirectedrequest" | "421" => "Gateway/TLS/MisdirectedRequest".to_string(),
            "frontend-validation" | "frontendvalidation" | "fv-mtls" => "Gateway/FrontendValidation".to_string(),
            "csrf" => "EdgionPlugins/Csrf".to_string(),
            "credential-injector" | "credentialinjector" => "EdgionPlugins/CredentialInjector".to_string(),
            "plugin-logs" | "pluginlogs" => "EdgionPlugins/DebugAccessLog".to_string(),
            "plugin-condition" | "plugincondition" => "EdgionPlugins/PluginCondition".to_string(),
            "all-conditions" | "allconditions" => "EdgionPlugins/PluginCondition/AllConditions".to_string(),
            "jwt-auth" | "jwtauth" => "EdgionPlugins/JwtAuth".to_string(),
            "jwe-decrypt" | "jwedecrypt" => "EdgionPlugins/JweDecrypt".to_string(),
            "key-auth" | "keyauth" => "EdgionPlugins/KeyAuth".to_string(),
            "hmac-auth" | "hmacauth" => "EdgionPlugins/HmacAuth".to_string(),
            "header-cert-auth" | "headercertauth" => "EdgionPlugins/HeaderCertAuth".to_string(),
            "ldap-auth" | "ldapauth" => "EdgionPlugins/LdapAuth".to_string(),
            "ldap-auth-tls" | "ldapauthtls" => "EdgionPlugins/LdapAuthTls".to_string(),
            "forward-auth" | "forwardauth" => "EdgionPlugins/ForwardAuth".to_string(),
            "ext-proc" | "extproc" => "EdgionPlugins/ExtProc".to_string(),
            "ai-guard" | "aiguard" => "EdgionPlugins/AiGuard".to_string(),
            "guardrail" => "EdgionPlugins/Guardrail".to_string(),
            "guardrail-encoding" | "guardrailencoding" => "EdgionPlugins/GuardrailEncoding".to_string(),
            "openid-connect" | "openidconnect" | "oidc" => "EdgionPlugins/OpenidConnect".to_string(),
            "webhook-keyget" | "webhookkeyget" => "EdgionPlugins/WebhookKeyGet".to_string(),
            "rate-limit-redis" | "ratelimitredis" | "rlr" => "EdgionPlugins/RateLimitRedis".to_string(),
            "dsl" => "EdgionPlugins/Dsl".to_string(),
            "dsl-terminate" | "dslterminate" => "EdgionPlugins/DslTerminate".to_string(),
            "dsl-body" | "dslbody" => "EdgionPlugins/DslBody".to_string(),
            "body-plugins" | "bodyplugins" => "EdgionPlugins/BodyPlugins".to_string(),
            "json-schema-validation" | "jsonschemavalidation" => "EdgionPlugins/JsonSchemaValidation".to_string(),
            "graphql-rate-limit" | "graphqlratelimit" => "EdgionPlugins/GraphqlRateLimit".to_string(),
            "EdgionConfigDataManaged" | "edgionconfigdatamanaged" | "data-managed" => {
                "EdgionPlugins/EdgionConfigDataManaged".to_string()
            }
            "global-access-control" | "globalaccesscontrol" | "gac" => "EdgionPlugins/RequestAccessPolicy".to_string(),
            "global-connection-ip-restriction" | "globalconnectioniprestriction" | "gcir" => {
                "EdgionPlugins/GlobalConnectionIpRestriction".to_string()
            }
            "global-plugins-snapshot" | "globalpluginssnapshot" | "gp-snapshot" => {
                "EdgionPlugins/GlobalPluginsSnapshot".to_string()
            }
            "resolved-refs" | "resolvedrefs" | "ep-resolved-refs" => "EdgionPlugins/ResolvedRefs".to_string(),
            "dangling-extension-ref" | "danglingextensionref" => "HTTPRoute/DanglingExtensionRef".to_string(),
            "linksys-status" | "linksysstatus" | "ls-status" => "LinkSys/Status".to_string(),
            "ref-grant-status" => "Status/RefGrant".to_string(),
            "hostname-intersection-status" => "Status/HostnameIntersection".to_string(),
            "backend-tls-status" | "btls-status" => "Status/BackendTLSPolicy".to_string(),
            "gateway-frontend-validation-status" | "gwfv-status" => "Status/GatewayFrontendValidation".to_string(),
            "grpc-route-status" | "grpcroutestatus" => "Status/GRPCRoute".to_string(),
            "tls-route-status" | "tlsroutestatus" => "Status/TLSRoute".to_string(),
            "observed-generation-status" | "observedgeneration" => "Status/ObservedGeneration".to_string(),
            _ => cmd.to_string(),
        };
    }

    //  -r/-i
    match (resource, item) {
        (Some(r), Some(i)) => format!("{}/{}", r, i),
        (Some(r), None) => r.to_string(),
        (None, Some(i)) => format!("HTTPRoute/{}", i), //  HTTPRoute
        (None, None) => "all".to_string(),
    }
}

/// Return the port-config key for the given suite name.
fn suite_to_port_key(suite: &str) -> &str {
    match suite {
        "all" => "HTTPRoute/Basic",
        "EdgionBackend/Responses" => "EdgionBackend/Responses",
        "EdgionBackend/Messages" => "EdgionBackend/Messages",
        "EdgionBackend/AnthropicProvider" => "EdgionBackend/AnthropicProvider",
        "EdgionBackend/CredentialExhaustion" => "EdgionBackend/CredentialExhaustion",
        "EdgionBackend/Resilience" => "EdgionBackend/Resilience",
        "EdgionBackend/SingleProvider" => "EdgionBackend/SingleProvider",
        // Control-plane suite: no data-plane listener of its own; borrow a valid
        // HTTP port key so the per-suite context still resolves a port.
        "EdgionBackendTrafficPolicy" => "HTTPRoute/Backend/CircuitBreaker",
        // Data-plane suite: dynamic upstream authority (Host/SNI dispatch). Has
        // its own Gateway/HTTPRoute fixture and its own ports.json entry, so
        // (unlike the control-plane suite above) it does not borrow another
        // suite's port. Accept both the brief's literal `-i upstream_authority`
        // and the repo's usual CamelCase item spelling.
        "EdgionBackendTrafficPolicy/upstream_authority" | "EdgionBackendTrafficPolicy/UpstreamAuthority" => {
            "EdgionBackendTrafficPolicy/UpstreamAuthority"
        }
        // Data-plane suite: per-backend retry budget (retryConstraint). Own
        // Gateway/HTTPRoute/EBTP fixture and ports.json entry.
        "EdgionBackendTrafficPolicy/RetryBudget" => "EdgionBackendTrafficPolicy/RetryBudget",
        // Data-plane suite: per-backend connect-timeout override. Own
        // Gateway/HTTPRoute/EBTP fixture and ports.json entry.
        "EdgionBackendTrafficPolicy/ConnectTimeout" => "EdgionBackendTrafficPolicy/ConnectTimeout",
        // HTTPRoute
        "HTTPRoute/Basic" | "HTTPRoute" => "HTTPRoute/Basic",
        "HTTPRoute/SseStreaming" => "HTTPRoute/SseStreaming",
        "HTTPRoute/Delegation" => "HTTPRoute/Delegation",
        "HTTPRoute/Match" => "HTTPRoute/Match",
        "HTTPRoute/Backend" | "HTTPRoute/Backend/LBRoundRobin" => "HTTPRoute/Backend/LBRoundRobin",
        "HTTPRoute/Backend/LBConsistentHash" => "HTTPRoute/Backend/LBConsistentHash",
        "HTTPRoute/Backend/LBLeastConn" => "HTTPRoute/Backend/LBLeastConn",
        "HTTPRoute/Backend/LBLeastConnRetryOnStatus" => "HTTPRoute/Backend/LBLeastConnRetryOnStatus",
        "HTTPRoute/Backend/LBEwma" => "HTTPRoute/Backend/LBEwma",
        "HTTPRoute/Backend/LBEwmaRetryOnStatus" => "HTTPRoute/Backend/LBEwmaRetryOnStatus",
        "HTTPRoute/Backend/WeightedBackend" => "HTTPRoute/Backend/WeightedBackend",
        "HTTPRoute/Backend/Timeout" => "HTTPRoute/Backend/Timeout",
        "HTTPRoute/Backend/RetryOnStatus" => "HTTPRoute/Backend/RetryOnStatus",
        "HTTPRoute/Backend/PerTryTimeout" => "HTTPRoute/Backend/PerTryTimeout",
        "HTTPRoute/Backend/InformationalRetry" => "HTTPRoute/Backend/InformationalRetry",
        "HTTPRoute/Backend/CircuitBreaker" => "HTTPRoute/Backend/CircuitBreaker",
        "HTTPRoute/Backend/HealthCheck" => "HTTPRoute/Backend/HealthCheck",
        "HTTPRoute/Backend/GrpcHealthCheck" => "HTTPRoute/Backend/GrpcHealthCheck",
        "HTTPRoute/Backend/HealthCheckTransition" => "HTTPRoute/Backend/HealthCheckTransition",
        "HTTPRoute/Backend/DnsResolutionFailure" => "HTTPRoute/Backend/DnsResolutionFailure",
        "HTTPRoute/Backend/DnsResolution" => "HTTPRoute/Backend/DnsResolution",
        "HTTPRoute/Backend/PartiallyInvalid" => "HTTPRoute/Backend/PartiallyInvalid",
        "HTTPRoute/Backend/SessionPersistence" => "HTTPRoute/Backend/SessionPersistence",
        "HTTPRoute/Backend/SessionPersistenceBackendChange" => "HTTPRoute/Backend/SessionPersistenceBackendChange",
        "HTTPRoute/Backend/SessionPersistenceWeighted" => "HTTPRoute/Backend/SessionPersistenceWeighted",
        "HTTPRoute/Backend/H2BackendMtlsPersistence" => "HTTPRoute/Backend/H2BackendMtlsPersistence",
        "HTTPRoute/Filters/FilterConflict" => "HTTPRoute/Filters/FilterConflict",
        "HTTPRoute/Filters/PercentMirror" => "HTTPRoute/Filters/PercentMirror",
        "HTTPRoute/Filters" | "HTTPRoute/Filters/Redirect" => "HTTPRoute/Filters/Redirect",
        "HTTPRoute/Filters/Security" => "HTTPRoute/Filters/Security",
        "HTTPRoute/Protocol" => "HTTPRoute/Protocol/WebSocket",
        "HTTPRoute/Protocol/WebSocket" => "HTTPRoute/Protocol/WebSocket",
        "HTTPRoute/Protocol/H2C" => "HTTPRoute/Protocol/H2C",
        "HTTPRoute/Protocol/GrpcWeb" => "HTTPRoute/Protocol/GrpcWeb",
        "HTTPRoute/Protocol/H2TrailerMalformed" => "HTTPRoute/Protocol/H2TrailerMalformed",
        "HTTPRoute/Transport" => "HTTPRoute/Transport",
        "HTTPRoute/MultiPort" => "HTTPRoute/MultiPort",
        // DanglingExtensionRef is parented to edgion-plugins-gateway (port 31180),
        // shared with EdgionPlugins ExtensionRef-based scenarios.
        "HTTPRoute/DanglingExtensionRef" => "EdgionPlugins",
        // GRPCRoute
        "GRPCRoute/Basic" | "GRPCRoute" => "GRPCRoute/Basic",
        "GRPCRoute/Delegation" => "GRPCRoute/Delegation",
        "GRPCRoute/Match" => "GRPCRoute/Match",
        "GRPCRoute/UnmatchedRoute" => "GRPCRoute/UnmatchedRoute",
        "GRPCRoute/RateLimitLocal" => "GRPCRoute/RateLimitLocal",
        "GRPCRoute/TerminalHeadersWire" => "GRPCRoute/TerminalHeadersWire",
        "GRPCRoute/TimeoutRewriteWire" => "GRPCRoute/TimeoutRewriteWire",
        "GRPCRoute/TLS" => "EdgionTls/grpctls",
        "GRPCRoute/Backend/SessionPersistence" => "GRPCRoute/Backend/SessionPersistence",
        "GRPCRoute/Backend/SessionPersistenceWeighted" => "GRPCRoute/Backend/SessionPersistenceWeighted",
        // TCPRoute
        "TCPRoute/Basic" | "TCPRoute" => "TCPRoute/Basic",
        "TCPRoute/IdleTimeout" => "TCPRoute/Basic",
        "TCPRoute/DuplexBackpressure" => "TCPRoute/DuplexBackpressure",
        "TCPRoute/KeepaliveSmoke" => "TCPRoute/Basic",
        "TCPRoute/StreamPlugins" => "TCPRoute/StreamPlugins",
        "TCPRoute/GlobalConnectionIpRestriction" => "TCPRoute/GlobalConnectionIpRestriction",
        "TCPRoute/DeniedBackendRef" => "TCPRoute/DeniedBackendRef",
        // TLSRoute
        "TLSRoute/Basic" | "TLSRoute" => "TLSRoute/Basic",
        "TLSRoute/ProxyProtocol" => "TLSRoute/ProxyProtocol",
        "TLSRoute/StreamPlugins" => "TLSRoute/StreamPlugins",
        "TLSRoute/MultiSNI" => "TLSRoute/MultiSNI",
        "TLSRoute/BothAbsentParentRef" => "TLSRoute/BothAbsentParentRef",
        "TLSRoute/Passthrough" => "TLSRoute/Passthrough",
        "TLSRoute/UnknownKindBackend" => "TLSRoute/UnknownKindBackend",
        "TLSRoute/DeniedBackendRef" => "TLSRoute/DeniedBackendRef",
        // UDPRoute
        "UDPRoute/Basic" | "UDPRoute" => "UDPRoute/Basic",
        "UDPRoute/StreamPlugins" => "UDPRoute/StreamPlugins",
        "UDPRoute/DeniedBackendRef" => "UDPRoute/DeniedBackendRef",
        // Gateway
        "Gateway/Security" | "Gateway" => "Gateway/Security",
        "Gateway/RealIP" => "Gateway/RealIP",
        "Gateway/TLS/BackendTLS" => "Gateway/TLS/BackendTLS",
        "Gateway/TLS/BackendTLSSAN" => "Gateway/TLS/BackendTLSSAN",
        "Gateway/TLS/BackendTLSGatewayCert" => "Gateway/TLS/BackendTLSGatewayCert",
        "Gateway/TLS/GatewayTLS" => "Gateway/TLS/GatewayTLS",
        "Gateway/TLS/MisdirectedRequest" => "Gateway/TLS/MisdirectedRequest",
        "Gateway/TLS/NoHostnameListener" => "Gateway/TLS/NoHostnameListener",
        "Gateway/FrontendValidation" => "Gateway/FrontendValidation",
        "EdgionPlugins/DebugAccessLog" => "EdgionPlugins",
        "EdgionPlugins/PluginCondition" => "EdgionPlugins",
        "EdgionPlugins/PluginCondition/AllConditions" => "EdgionPlugins",
        "EdgionPlugins/Cors" => "EdgionPlugins",
        "EdgionPlugins/Csrf" => "EdgionPlugins",
        "EdgionPlugins/CredentialInjector" => "EdgionPlugins",
        "EdgionPlugins/CtxSet" => "EdgionPlugins",
        "EdgionPlugins/BasicAuth" => "EdgionPlugins",
        "EdgionPlugins/BasicAuthDynamic" => "EdgionPlugins",
        "EdgionPlugins/BasicAuthDynamicGrouped" => "EdgionPlugins",
        "EdgionPlugins/JwtAuth" => "EdgionPlugins",
        "EdgionPlugins/JweDecrypt" => "EdgionPlugins",
        "EdgionPlugins/KeyAuth" => "EdgionPlugins",
        "EdgionPlugins/HmacAuth" => "EdgionPlugins",
        "EdgionPlugins/HeaderCertAuth" => "EdgionPlugins",
        "EdgionPlugins/LdapAuth" => "EdgionPlugins",
        "EdgionPlugins/LdapAuthTls" => "EdgionPlugins",
        "EdgionPlugins/ProxyRewrite" => "EdgionPlugins",
        "EdgionPlugins/RateLimitLocal" => "EdgionPlugins",
        "EdgionPlugins/RateLimitLocalDynamic" => "EdgionPlugins",
        "EdgionPlugins/RateLimitRedis" => "EdgionPlugins",
        "EdgionPlugins/BandwidthLimit" => "EdgionPlugins",
        "EdgionPlugins/RealIp" => "EdgionPlugins",
        "EdgionPlugins/RequestId" => "EdgionPlugins",
        "EdgionPlugins/Wasm" => "EdgionPlugins",
        "EdgionPlugins/RequestMirror" => "EdgionPlugins",
        "EdgionPlugins/RequestRestriction" => "EdgionPlugins",
        "EdgionPlugins/IpRestriction" => "EdgionPlugins",
        "EdgionPlugins/IpRestrictionRefs" => "EdgionPlugins",
        "EdgionPlugins/IpRestrictionPartialGood" => "EdgionPlugins",
        "EdgionPlugins/ResponseRewrite" => "EdgionPlugins",
        "EdgionPlugins/FaultInjection" => "EdgionPlugins",
        "EdgionPlugins/ForwardAuth" => "EdgionPlugins",
        "EdgionPlugins/ExtProc" => "EdgionPlugins",
        "EdgionPlugins/AiGuard" => "EdgionBackend/SingleProvider",
        "EdgionPlugins/Guardrail" => "EdgionBackend/SingleProvider",
        "EdgionPlugins/GuardrailEncoding" => "EdgionBackend/SingleProvider",
        "EdgionPlugins/DirectEndpoint" => "EdgionPlugins",
        "EdgionPlugins/DynamicInternalUpstream" => "EdgionPlugins",
        "EdgionPlugins/DynamicExternalUpstream" => "EdgionPlugins/DynamicExternalUpstream",
        "EdgionPlugins/RegionRoute" => "EdgionPlugins",
        "EdgionPlugins/EdgionConfigDataManaged" => "EdgionPlugins",
        "EdgionPlugins/RequestAccessPolicy" => "EdgionPlugins",
        "EdgionPlugins/Canary" => "EdgionPlugins",
        "EdgionPlugins/GlobalConnectionIpRestriction" => "EdgionPlugins",
        "EdgionPlugins/GlobalPluginsSnapshot" => "EdgionPlugins",
        "EdgionPlugins/EdgionConfigDataStatus" => "EdgionPlugins",
        "EdgionPlugins/EdgionConfigDataStatus/RefFlap" => "EdgionPlugins",
        "EdgionPlugins/PluginValidationStatus" => "EdgionPlugins",
        "EdgionPlugins/ResolvedRefs" => "EdgionPlugins",
        "EdgionPlugins/AllEndpointStatus" => "EdgionPlugins",
        "LinkSys/Status" => "EdgionPlugins",
        "EdgionPlugins/OpenidConnect" => "EdgionPlugins",
        "EdgionPlugins/PathNormalization" => "EdgionPlugins",
        "EdgionPlugins/PathNormalization/PreserveParam" => "EdgionPlugins",
        "EdgionPlugins/PathNormalization/ForwardView" => "EdgionPlugins",
        "EdgionPlugins/MatchedRouteMeta" => "EdgionPlugins",
        "EdgionPlugins/AccessLogExtern" => "EdgionPlugins/AccessLogExtern",
        "EdgionPlugins/WebhookKeyGet" => "EdgionPlugins",
        "EdgionPlugins/Dsl" => "EdgionPlugins",
        "EdgionPlugins/DslTerminate" => "EdgionPlugins",
        "EdgionPlugins/DslBody" => "EdgionPlugins",
        "EdgionPlugins/BodyPlugins" => "EdgionPlugins",
        "EdgionPlugins/JsonSchemaValidation"
        | "EdgionPlugins/GrpcJsonTranscoder"
        | "EdgionPlugins/GraphqlGuard"
        | "EdgionPlugins/ResponseCache"
        | "EdgionPlugins/RestToGraphql"
        | "EdgionPlugins/GraphqlSafelist"
        | "EdgionPlugins/GraphqlOperationRouter"
        | "EdgionPlugins/GraphqlRateLimit" => "EdgionPlugins",
        "EdgionPlugins/BodyDynamic" => "EdgionPlugins",
        "EdgionPlugins/DslDynamic" => "EdgionPlugins",
        "EdgionPlugins/DslTerminateDynamic" => "EdgionPlugins",
        "EdgionPlugins/Waf" => "EdgionPlugins",
        "EdgionPlugins/DslGrpcError" => "GRPCRoute/Basic",
        "Gateway/AllowedRoutes/Selector" => "Gateway/AllowedRoutes/Selector",
        "HTTPRoute/Protocol/HTTPS" => "EdgionTls/https",
        "Status/RefGrant/TCPRouteCrossNsSvc" => "Status/RefGrant/TCPRouteCrossNsSvc",
        "Status/RefGrant/TLSRouteCrossNsSvc" => "Status/RefGrant/TLSRouteCrossNsSvc",
        "Status/RefGrant/EdgionConfigData" => "Status/RefGrant/EdgionConfigData",
        "Status/ObservedGeneration/HighFrequency" => "Status/ObservedGeneration/HighFrequency",
        "Status/BackendTLSPolicy/RefFlap" => "Status/BackendTLSPolicy/RefFlap",
        "Gateway/StreamPlugins" => "Gateway/StreamPlugins",
        "Gateway/PortConflict" => "Gateway/PortConflict",
        // EdgionTls
        "EdgionTls" | "EdgionTls/https" => "EdgionTls/https",
        "EdgionTls/grpctls" => "EdgionTls/grpctls",
        "EdgionTls/mTLS" => "EdgionTls/mTLS",
        "EdgionTls/cipher" => "EdgionTls/cipher",
        "EdgionTls/mtls_failclose" => "EdgionTls/mtls_failclose",
        "EdgionTls/fallback_sni" => "EdgionTls/fallback_sni",
        "EdgionTls/port_only" => "EdgionTls/port_only",
        "EdgionTls/BothAbsentParentRef" => "EdgionTls/BothAbsentParentRef",
        "EdgionTls/wildcard_single_label" => "EdgionTls/wildcard_single_label",
        _ => suite,
    }
}

fn required_port_kind(port_key: &str) -> Option<port_config::PortKind> {
    use port_config::PortKind;

    if port_key.starts_with("Status/") || port_key == "Gateway/PortConflict" {
        None
    } else if port_key.starts_with("GRPCRoute/") {
        Some(PortKind::Grpc)
    } else if port_key.starts_with("TCPRoute/") {
        Some(PortKind::Tcp)
    } else if port_key.starts_with("TLSRoute/") {
        Some(PortKind::Tls)
    } else if port_key.starts_with("UDPRoute/") {
        Some(PortKind::Udp)
    } else if port_key == "EdgionTls/grpctls" {
        Some(PortKind::GrpcTls)
    } else if port_key.starts_with("EdgionTls/")
        || matches!(
            port_key,
            "Gateway/TLS/GatewayTLS"
                | "Gateway/TLS/MisdirectedRequest"
                | "Gateway/TLS/NoHostnameListener"
                | "Gateway/FrontendValidation"
        )
    {
        Some(PortKind::Https)
    } else {
        Some(PortKind::Http)
    }
}

fn dynamic_port_contract(id: &str) -> Result<Option<(&'static str, port_config::PortKind)>> {
    use port_config::PortKind;

    let contract = match id {
        "MetricsLifetime" => Some(("HTTPRoute/MetricsLifetime", PortKind::Http)),
        "HttpRouteDuplicateHeaders" => Some(("HTTPRoute/Match", PortKind::Http)),
        "HttpRouteNamedParameterPrecedence" => Some(("HTTPRoute/NamedParameterPrecedence", PortKind::Http)),
        "HttpRoutePathPrefixTrailingSlash" => Some(("HTTPRoute/Basic", PortKind::Http)),
        "PluginPolicyDynamic" => Some(("PluginPolicy", PortKind::Http)),
        "AiBackendLifecycle"
        | "AiBackendPolicyIntegration"
        | "AiBackendSecretRotation"
        | "AiBackendWeighted"
        | "AiGuardOrderingDynamic" => Some(("EdgionBackend/SingleProvider", PortKind::Http)),
        "AllEndpointStatusTls"
        | "LinkSysProviderReplacement"
        | "EncryptedActiveHealthChecks"
        | "ExtProcTlsPolicyRecovery"
        | "RequestMirrorReferenceGrant"
        | "RouteExtensionRefOutcome"
        | "DirectEndpointPortResolution"
        | "BasicAuthDynamic"
        | "AuthClaimHeadersDynamic"
        | "BasicAuthDynamicGrouped"
        | "BodyDynamic"
        | "CanaryHotSwap"
        | "ConditionRefsDynamic"
        | "CorsValidation"
        | "CredentialInjectorDynamic"
        | "CsrfSecretRotation"
        | "OidcSessionExpiry"
        | "DslDynamic"
        | "ProxyRewriteHostDynamic"
        | "JwtClaimHeadersDynamic"
        | "DslXmlDynamic"
        | "DslQueryLookupDynamic"
        | "DslTerminateDynamic"
        | "FormJsonTransformDynamic"
        | "RestToGraphqlDynamic"
        | "GrpcJsonTranscoderDynamic"
        | "GraphqlRateLimitDynamic"
        | "GraphqlGuardDynamic"
        | "ResponseCacheDynamic"
        | "GraphqlSafelistDynamic"
        | "GraphqlOperationRouterDynamic"
        | "JsonSchemaValidationDynamic"
        | "PmdRefFlap"
        | "RegionRouteValidation"
        | "RequestIdDynamic"
        | "RateLimitLocalDynamic"
        | "RateLimitLocalOverflowDynamic"
        | "RequestAccessPolicyHmacDynamic" => Some(("EdgionPlugins", PortKind::Http)),
        "WafDynamic" | "WafExpensiveChecks" => Some(("EdgionPlugins", PortKind::Http)),
        "WasmRuntimeOwnership" => Some(("EdgionPlugins", PortKind::Http)),
        "ServiceDegradeThreshold" => Some(("HTTPRoute/Backend/DegradeThreshold", PortKind::Http)),
        "ServiceSliceSourceIndex" => Some(("HTTPRoute/Basic", PortKind::Http)),
        "GatewayDynamic" => Some(("Gateway/Dynamic", PortKind::Http)),
        "RouteDelegationDynamic" => Some(("HTTPRoute/Delegation/DynamicTest", PortKind::Http)),
        "GrpcRouteDelegationDynamic" => Some(("GRPCRoute/Delegation/DynamicTest", PortKind::Grpc)),
        "DelegationParentRefGatewayCollisionHttp" => {
            Some(("HTTPRoute/Delegation/ParentRefGatewayCollision", PortKind::Http))
        }
        "DelegationParentRefGatewayCollisionGrpc" => {
            Some(("GRPCRoute/Delegation/ParentRefGatewayCollision", PortKind::Grpc))
        }
        "ObservedGenHighFreq" => Some(("Status/ObservedGeneration/HighFrequency", PortKind::Http)),
        "BtlspRefFlap" => Some(("Status/BackendTLSPolicy/RefFlap", PortKind::Http)),
        "SpBackendChange" => Some(("HTTPRoute/Backend/SessionPersistenceBackendChange", PortKind::Http)),
        "SpWeighted" => Some(("HTTPRoute/Backend/SessionPersistenceWeighted", PortKind::Http)),
        "DnsResolutionFlap" => Some(("HTTPRoute/Backend/DnsResolutionFlap", PortKind::Http)),
        "AiResponsesContinuation" => Some(("EdgionBackend/Responses", PortKind::Http)),
        "AiMessagesBinding" => Some(("EdgionBackend/Messages", PortKind::Http)),
        "TlsRouteAttachments" => Some(("TLSRoute/Attachments", PortKind::Tls)),
        "TcpEspReload" => Some(("TCPRoute/StreamPlugins/Dynamic", PortKind::Tcp)),
        "L4TimeoutHotReload" => Some(("TCPRoute/L4TimeoutHotReload", PortKind::Tcp)),
        "RetainedListenerHandles" => Some(("Gateway/RetainedListenerHandles", PortKind::Http)),
        "EgcRuntimeHotReload" => Some(("Gateway/EgcRuntimeHotReload", PortKind::Http)),
        "DownstreamEcdhCurves" => Some(("Gateway/DownstreamEcdhCurves", PortKind::Https)),
        "DuplicateHostPolicyHotReload" => Some(("Gateway/DuplicateHostPolicyHotReload", PortKind::Http)),
        "SharedHttpPolicyAdmission" => Some(("Gateway/SharedHttpPolicyAdmission", PortKind::Http)),
        "PreflightPolicyHotReload" => Some(("Gateway/PreflightPolicyHotReload", PortKind::Http)),
        "TlsRoutePluginsReload" => Some(("TLSRoute/StreamPlugins", PortKind::Tls)),
        "TlsLastKnownGood" => Some(("EdgionTls/LastKnownGood", PortKind::Https)),
        "HeaderCertHeadersDynamic" => Some(("EdgionTls/mTLS", PortKind::Https)),
        "AllowedSanRegexIgnoreCase" => Some(("EdgionTls/mTLS", PortKind::Https)),
        "AcmeGatewayRefOwnership" => Some(("Gateway/AcmeGatewayRefOwnership", PortKind::Http)),
        // This scenario only inspects control-plane status and intentionally has
        // no data-plane listener.
        "GcParamsFlap" => None,
        // Exercises LinkSys clients through the Gateway admin testing API.
        "LinkSysDisabledTls" => None,
        _ => anyhow::bail!("dynamic scenario `{id}` has no listener contract"),
    };
    Ok(contract)
}

fn rate_limit_local_manual_suites(phase: Option<&str>) -> Vec<Box<dyn framework::TestSuite>> {
    let scenario = dynamic::scenarios::rate_limit_local_dynamic::SCENARIO;
    if let Some(entry) = phase.and_then(|name| scenario.phase_suite(name)) {
        return vec![(entry.factory)()];
    }
    vec![
        Box::new(suites::RateLimitLocalDynamicInitialTestSuite),
        Box::new(suites::RateLimitLocalDynamicUpdateTestSuite),
    ]
}

/// Register test suites matching the given suite name into the runner.
fn add_suites_for_suite(runner: &mut TestRunner, suite: &str, gateway: bool, phase: Option<&str>, full_test: bool) {
    match suite {
        "EdgionBackend/Responses" => {
            runner.add_suite(Box::new(suites::ResponsesTestSuite));
        }
        "EdgionBackend/Messages" => {
            runner.add_suite(Box::new(suites::MessagesTestSuite));
        }
        "EdgionBackend/AnthropicProvider" => {
            if !gateway {
                eprintln!("Error: EdgionBackend/AnthropicProvider tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::AnthropicProviderTestSuite));
        }
        "EdgionBackend/SingleProvider" => {
            if !gateway {
                eprintln!("Error: EdgionBackend/SingleProvider tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::SingleProviderTestSuite));
        }
        "EdgionBackend/Resilience" => {
            if !gateway {
                eprintln!("Error: EdgionBackend/Resilience tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::ResilienceTestSuite));
        }
        "EdgionBackend/CredentialExhaustion" => {
            if !gateway {
                eprintln!("Error: EdgionBackend/CredentialExhaustion tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::CredentialExhaustionTestSuite));
        }
        // EdgionBackendTrafficPolicy (control-plane: policy sync, LB store
        // mapping, oldest-wins conflict, hot reload, resync survival).
        "EdgionBackendTrafficPolicy" => {
            runner.add_suite(Box::new(suites::EdgionBackendTrafficPolicyTestSuite));
        }
        // Dynamic upstream authority (Task 8 of the dynamic-upstream-authority
        // feature): HTTPS/cleartext per-tenant dispatch, fail-closed, injection,
        // outbound-path degradation, pinning, and health-probe authority.
        "EdgionBackendTrafficPolicy/upstream_authority" | "EdgionBackendTrafficPolicy/UpstreamAuthority" => {
            runner.add_suite(Box::new(suites::UpstreamAuthorityTestSuite));
        }
        // Per-backend retry budget (Task 8 of the retry-budget / retryConstraint
        // feature): floor-permitted trickle at low volume, percentage cap
        // refusing the majority of retries under load with a deterministic 503,
        // and the denial counter advancing.
        "EdgionBackendTrafficPolicy/RetryBudget" => {
            runner.add_suite(Box::new(suites::RetryBudgetTestSuite));
        }
        // Per-backend connect-timeout override: a blackholed backend with the
        // BTP `connection.connectTimeout` override fails fast, while a sibling
        // backend with no override keeps the global default and still works.
        "EdgionBackendTrafficPolicy/ConnectTimeout" => {
            runner.add_suite(Box::new(suites::ConnectTimeoutTestSuite));
        }
        // HTTPRoute
        "HTTPRoute/Basic" | "HTTPRoute" => {
            runner.add_suite(Box::new(suites::HttpTestSuite));
        }
        "HTTPRoute/SseStreaming" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/SseStreaming tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::SseStreamingTestSuite));
        }
        "HTTPRoute/Delegation" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/Delegation tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DelegationTestSuite));
        }
        "HTTPRoute/Match" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/Match tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HttpMatchTestSuite));
        }
        "HTTPRoute/Backend" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/Backend tests require --gateway flag");
                std::process::exit(1);
            }
            use port_config::PortKind::Http;
            runner.add_suite(framework::with_listener(
                Box::new(suites::LBRoundRobinTestSuite),
                "HTTPRoute/Backend/LBRoundRobin",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::LBConsistentHashTestSuite),
                "HTTPRoute/Backend/LBConsistentHash",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::LBLeastConnTestSuite),
                "HTTPRoute/Backend/LBLeastConn",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::LBLeastConnRetryOnStatusTestSuite),
                "HTTPRoute/Backend/LBLeastConnRetryOnStatus",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::LBEwmaTestSuite),
                "HTTPRoute/Backend/LBEwma",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::LBEwmaRetryOnStatusTestSuite),
                "HTTPRoute/Backend/LBEwmaRetryOnStatus",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::WeightedBackendTestSuite),
                "HTTPRoute/Backend/WeightedBackend",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::TimeoutTestSuite),
                "HTTPRoute/Backend/Timeout",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::HealthCheckTestSuite),
                "HTTPRoute/Backend/HealthCheck",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::GrpcHealthCheckTestSuite),
                "HTTPRoute/Backend/GrpcHealthCheck",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::RetryOnStatusTestSuite),
                "HTTPRoute/Backend/RetryOnStatus",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::PerTryTimeoutTestSuite),
                "HTTPRoute/Backend/PerTryTimeout",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::InformationalRetryTestSuite),
                "HTTPRoute/Backend/InformationalRetry",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::CircuitBreakerTestSuite),
                "HTTPRoute/Backend/CircuitBreaker",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::DegradeThresholdTestSuite),
                "HTTPRoute/Backend/DegradeThreshold",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::SessionPersistenceTestSuite),
                "HTTPRoute/Backend/SessionPersistence",
                Http,
            ));
        }
        "HTTPRoute/Backend/LBRoundRobin" => {
            if !gateway {
                eprintln!("Error: LB RoundRobin tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::LBRoundRobinTestSuite));
        }
        "HTTPRoute/Backend/LBConsistentHash" => {
            if !gateway {
                eprintln!("Error: LB ConsistentHash tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::LBConsistentHashTestSuite));
        }
        "HTTPRoute/Backend/LBLeastConn" => {
            if !gateway {
                eprintln!("Error: LB LeastConn tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::LBLeastConnTestSuite));
        }
        "HTTPRoute/Backend/LBLeastConnRetryOnStatus" => {
            if !gateway {
                eprintln!("Error: LB LeastConn RetryOnStatus tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::LBLeastConnRetryOnStatusTestSuite));
        }
        "HTTPRoute/Backend/LBEwma" => {
            if !gateway {
                eprintln!("Error: LB EWMA tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::LBEwmaTestSuite));
        }
        "HTTPRoute/Backend/LBEwmaRetryOnStatus" => {
            if !gateway {
                eprintln!("Error: LB EWMA RetryOnStatus tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::LBEwmaRetryOnStatusTestSuite));
        }
        "HTTPRoute/Backend/WeightedBackend" => {
            if !gateway {
                eprintln!("Error: Weighted backend tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::WeightedBackendTestSuite));
        }
        "HTTPRoute/Backend/Timeout" => {
            if !gateway {
                eprintln!("Error: Timeout tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TimeoutTestSuite));
        }
        "HTTPRoute/Backend/RetryOnStatus" => {
            if !gateway {
                eprintln!("Error: RetryOnStatus tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RetryOnStatusTestSuite));
        }
        "HTTPRoute/Backend/PerTryTimeout" => {
            if !gateway {
                eprintln!("Error: PerTryTimeout tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::PerTryTimeoutTestSuite));
        }
        "HTTPRoute/Backend/InformationalRetry" => {
            if !gateway {
                eprintln!("Error: InformationalRetry tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::InformationalRetryTestSuite));
        }
        "HTTPRoute/Backend/CircuitBreaker" => {
            if !gateway {
                eprintln!("Error: CircuitBreaker tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::CircuitBreakerTestSuite));
        }
        "HTTPRoute/Backend/HealthCheck" => {
            if !gateway {
                eprintln!("Error: HealthCheck tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HealthCheckTestSuite));
        }
        "HTTPRoute/Backend/DegradeThreshold" => {
            if !gateway {
                eprintln!("Error: DegradeThreshold tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DegradeThresholdTestSuite));
        }
        "HTTPRoute/Backend/GrpcHealthCheck" => {
            if !gateway {
                eprintln!("Error: GrpcHealthCheck tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcHealthCheckTestSuite));
        }
        "HTTPRoute/Backend/HealthCheckTransition" => {
            if !gateway {
                eprintln!("Error: HealthCheckTransition tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HealthCheckTransitionTestSuite));
        }
        "HTTPRoute/Backend/DnsResolutionFailure" => {
            if !gateway {
                eprintln!("Error: DnsResolutionFailure tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DnsResolutionFailureTestSuite));
        }
        "HTTPRoute/Backend/DnsResolution" => {
            if !gateway {
                eprintln!("Error: DnsResolution tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DnsResolutionTestSuite));
        }
        "HTTPRoute/Backend/PartiallyInvalid" => {
            if !gateway {
                eprintln!("Error: PartiallyInvalid tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::PartiallyInvalidTestSuite));
        }
        "HTTPRoute/Backend/SessionPersistence" => {
            if !gateway {
                eprintln!("Error: Session Persistence tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::SessionPersistenceTestSuite));
        }
        "HTTPRoute/Backend/SessionPersistenceBackendChange" => {
            if !gateway {
                eprintln!("Error: SessionPersistenceBackendChange tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::SpChangeInitialTestSuite));
                }
                Some("final") => {
                    runner.add_suite(Box::new(suites::SpChangeFinalTestSuite));
                }
                _ => {
                    runner.add_suite(Box::new(suites::SpChangeInitialTestSuite));
                    runner.add_suite(Box::new(suites::SpChangeFinalTestSuite));
                }
            }
        }
        "HTTPRoute/Backend/SessionPersistenceWeighted" => {
            if !gateway {
                eprintln!("Error: SessionPersistenceWeighted tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::SpWeightedInitialTestSuite));
                }
                Some("zero_weight") => {
                    runner.add_suite(Box::new(suites::SpWeightedZeroWeightTestSuite));
                }
                Some("final") => {
                    runner.add_suite(Box::new(suites::SpWeightedFinalTestSuite));
                }
                _ => {
                    runner.add_suite(Box::new(suites::SpWeightedInitialTestSuite));
                    runner.add_suite(Box::new(suites::SpWeightedZeroWeightTestSuite));
                    runner.add_suite(Box::new(suites::SpWeightedFinalTestSuite));
                }
            }
        }
        "HTTPRoute/Backend/H2BackendMtlsPersistence" => {
            if !gateway {
                eprintln!("Error: H2BackendMtlsPersistence tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::H2MtlsPersistenceTestSuite));
        }
        "HTTPRoute/Backend/BackendTLSSNIHostOverride" => {
            if !gateway {
                eprintln!("Error: BackendTLSSNIHostOverride tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::BackendTlsSniHostOverrideTestSuite));
        }
        "HTTPRoute/Filters" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/Filters tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HttpRedirectTestSuite));
            runner.add_suite(Box::new(suites::HttpSecurityTestSuite));
            runner.add_suite(Box::new(suites::HeaderModifierTestSuite));
            runner.add_suite(Box::new(suites::FilterConflictTestSuite));
            runner.add_suite(Box::new(suites::PercentMirrorTestSuite));
        }
        "HTTPRoute/Filters/PercentMirror" => {
            if !gateway {
                eprintln!("Error: PercentMirror tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::PercentMirrorTestSuite));
        }
        "HTTPRoute/Filters/FilterConflict" => {
            if !gateway {
                eprintln!("Error: FilterConflict tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::FilterConflictTestSuite));
        }
        "HTTPRoute/Filters/Redirect" => {
            if !gateway {
                eprintln!("Error: HTTP Redirect tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HttpRedirectTestSuite));
        }
        "HTTPRoute/Filters/Security" => {
            if !gateway {
                eprintln!("Error: HTTP Security tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HttpSecurityTestSuite));
        }
        "HTTPRoute/Filters/HeaderModifier" => {
            if !gateway {
                eprintln!("Error: HTTP Header Modifier tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HeaderModifierTestSuite));
        }
        "HTTPRoute/DanglingExtensionRef" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/DanglingExtensionRef tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DanglingExtensionRefTestSuite));
        }
        "HTTPRoute/Protocol" => {
            runner.add_suite(framework::with_listener(
                Box::new(suites::WebSocketTestSuite::new(gateway)),
                "HTTPRoute/Protocol/WebSocket",
                port_config::PortKind::Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::H2cTestSuite),
                "HTTPRoute/Protocol/H2C",
                port_config::PortKind::Http,
            ));
            if gateway {
                runner.add_suite(framework::with_listener(
                    Box::new(suites::HttpsTestSuite),
                    "EdgionTls/https",
                    port_config::PortKind::Https,
                ));
            }
        }
        "HTTPRoute/Protocol/WebSocket" => {
            runner.add_suite(Box::new(suites::WebSocketTestSuite::new(gateway)));
        }
        "HTTPRoute/Protocol/H2C" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/Protocol/H2C tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::H2cTestSuite));
        }
        "HTTPRoute/Protocol/GrpcWeb" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/Protocol/GrpcWeb tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcWebTestSuite::default()));
            runner.add_suite(Box::new(suites::GrpcWebTestSuite::http1_only()));
        }
        "HTTPRoute/Protocol/H2TrailerMalformed" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/Protocol/H2TrailerMalformed tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::H2TrailerMalformedTestSuite));
        }
        "HTTPRoute/Transport" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/Transport tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TransportTestSuite));
        }
        "HTTPRoute/Protocol/HTTPS" => {
            if !gateway {
                eprintln!("Error: HTTPS tests only support Gateway mode. Use -g flag.");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HttpsTestSuite));
        }
        "HTTPRoute/MultiPort" => {
            if !gateway {
                eprintln!("Error: HTTPRoute/MultiPort tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::MultiPortTestSuite));
        }
        // GRPCRoute
        "GRPCRoute" => {
            runner.add_suite(framework::with_listener(
                Box::new(suites::GrpcTestSuite),
                "GRPCRoute/Basic",
                port_config::PortKind::Grpc,
            ));
            if gateway {
                runner.add_suite(framework::with_listener(
                    Box::new(suites::GrpcMatchTestSuite),
                    "GRPCRoute/Match",
                    port_config::PortKind::Grpc,
                ));
            }
        }
        "GRPCRoute/Basic" => {
            runner.add_suite(Box::new(suites::GrpcTestSuite));
        }
        "GRPCRoute/Delegation" => {
            if !gateway {
                eprintln!("Error: GRPCRoute/Delegation tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcDelegationTestSuite));
        }
        "GRPCRoute/Match" => {
            if !gateway {
                eprintln!("Error: GRPCRoute/Match tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcMatchTestSuite));
        }
        "GRPCRoute/UnmatchedRoute" => {
            if !gateway {
                eprintln!("Error: GRPCRoute/UnmatchedRoute tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcUnmatchedRouteTestSuite));
        }
        "GRPCRoute/RateLimitLocal" => {
            if !gateway {
                eprintln!("Error: GRPCRoute/RateLimitLocal tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcRateLimitLocalTestSuite));
        }
        "GRPCRoute/TerminalHeadersWire" => {
            if !gateway {
                eprintln!("Error: GRPCRoute/TerminalHeadersWire tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcTerminalHeadersWireTestSuite));
        }
        "GRPCRoute/TimeoutRewriteWire" => {
            if !gateway {
                eprintln!("Error: GRPCRoute/TimeoutRewriteWire tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcTimeoutRewriteWireTestSuite));
        }
        "GRPCRoute/Backend/SessionPersistence" => {
            if !gateway {
                eprintln!("Error: GRPCRoute/Backend/SessionPersistence tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcSessionPersistenceTestSuite));
        }
        "GRPCRoute/Backend/SessionPersistenceWeighted" => {
            if !gateway {
                eprintln!("Error: GRPCRoute/Backend/SessionPersistenceWeighted tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcSpWeightedTestSuite));
        }
        "GRPCRoute/TLS" => {
            if !gateway {
                eprintln!("Error: GRPCRoute/TLS tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcTlsTestSuite));
        }
        // TCP/UDP
        "tcp" | "TCPRoute" | "TCPRoute/Basic" => {
            runner.add_suite(Box::new(suites::TcpTestSuite));
        }
        "TCPRoute/StreamPlugins" => {
            if !gateway {
                eprintln!("Error: TCPRoute/StreamPlugins tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TcpStreamPluginsTestSuite));
        }
        "TCPRoute/GlobalConnectionIpRestriction" => {
            if !gateway {
                eprintln!("Error: TCPRoute/GlobalConnectionIpRestriction tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GcirEnforcementTestSuite));
        }
        "TCPRoute/IdleTimeout" => {
            if !gateway {
                eprintln!("Error: TCPRoute/IdleTimeout tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TcpIdleTimeoutTestSuite));
        }
        "TCPRoute/DuplexBackpressure" => {
            if !gateway {
                eprintln!("Error: TCPRoute/DuplexBackpressure tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::L4DuplexTestSuite));
        }
        "TCPRoute/GeoRestriction" => {
            if !gateway {
                eprintln!("Error: TCPRoute/GeoRestriction tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TcpGeoRestrictionTestSuite));
        }
        "TCPRoute/DeniedBackendRef" => {
            if !gateway {
                eprintln!("Error: TCPRoute/DeniedBackendRef tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TcpDeniedBackendRefTestSuite));
        }
        "TCPRoute/KeepaliveSmoke" => {
            if !gateway {
                eprintln!("Error: TCPRoute/KeepaliveSmoke tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TcpKeepaliveSmokeTestSuite));
        }
        // TLSRoute
        "TLSRoute" | "TLSRoute/Basic" => {
            if !gateway {
                eprintln!("Error: TLSRoute tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsRouteTestSuite));
        }
        "TLSRoute/ProxyProtocol" => {
            if !gateway {
                eprintln!("Error: TLSRoute/ProxyProtocol tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsProxyProtocolTestSuite));
        }
        "TLSRoute/StreamPlugins" => {
            if !gateway {
                eprintln!("Error: TLSRoute/StreamPlugins tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsStreamPluginsTestSuite));
        }
        "TLSRoute/MultiSNI" => {
            if !gateway {
                eprintln!("Error: TLSRoute/MultiSNI tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsMultiSniTestSuite));
        }
        "TLSRoute/GeoRestriction" => {
            if !gateway {
                eprintln!("Error: TLSRoute/GeoRestriction tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsGeoRestrictionTestSuite));
        }
        "TLSRoute/BothAbsentParentRef" => {
            if !gateway {
                eprintln!("Error: TLSRoute/BothAbsentParentRef tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsBothAbsentParentRefTestSuite));
        }
        "TLSRoute/Passthrough" => {
            if !gateway {
                eprintln!("Error: TLSRoute/Passthrough tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsPassthroughTestSuite));
        }
        "TLSRoute/UnknownKindBackend" => {
            if !gateway {
                eprintln!("Error: TLSRoute/UnknownKindBackend tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsUnknownKindBackendTestSuite));
        }
        "TLSRoute/DeniedBackendRef" => {
            if !gateway {
                eprintln!("Error: TLSRoute/DeniedBackendRef tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsDeniedBackendRefTestSuite));
        }
        "udp" | "UDPRoute" | "UDPRoute/Basic" => {
            runner.add_suite(Box::new(suites::UdpTestSuite));
        }
        "UDPRoute/StreamPlugins" => {
            if !gateway {
                eprintln!("Error: UDPRoute/StreamPlugins tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::UdpStreamPluginsTestSuite));
        }
        "UDPRoute/DeniedBackendRef" => {
            if !gateway {
                eprintln!("Error: UDPRoute/DeniedBackendRef tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::UdpDeniedBackendRefTestSuite));
        }
        // Gateway
        "Gateway" => {
            if !gateway {
                eprintln!("Error: Gateway tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(framework::with_listener(
                Box::new(suites::SecurityTestSuite),
                "Gateway/Security",
                port_config::PortKind::Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::RealIpTestSuite),
                "Gateway/RealIP",
                port_config::PortKind::Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::PluginLogsTestSuite),
                "EdgionPlugins",
                port_config::PortKind::Http,
            ));
        }
        "Gateway/Security" => {
            if !gateway {
                eprintln!("Error: Gateway/Security tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::SecurityTestSuite));
        }
        "Gateway/RealIP" => {
            if !gateway {
                eprintln!("Error: Gateway/RealIP tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RealIpTestSuite));
        }
        "Gateway/TLS/BackendTLS" => {
            if !gateway {
                eprintln!("Error: Gateway/TLS/BackendTLS tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::BackendTlsTestSuite));
        }
        "Gateway/TLS/BackendTLSSAN" => {
            if !gateway {
                eprintln!("Error: Gateway/TLS/BackendTLSSAN tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::BackendTlsSanTestSuite));
        }
        "Gateway/TLS/BackendTLSGatewayCert" => {
            if !gateway {
                eprintln!("Error: Gateway/TLS/BackendTLSGatewayCert tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::BackendTlsGatewayCertTestSuite));
        }
        "Gateway/TLS/GatewayTLS" => {
            if !gateway {
                eprintln!("Error: Gateway/TLS/GatewayTLS tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GatewayTlsTestSuite));
        }
        "Gateway/TLS/NoHostnameListener" => {
            if !gateway {
                eprintln!("Error: Gateway/TLS/NoHostnameListener tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GatewayTlsNoHostnameListenerTestSuite));
        }
        "Gateway/TLS/MisdirectedRequest" => {
            if !gateway {
                eprintln!("Error: Gateway/TLS/MisdirectedRequest tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::MisdirectedRequestTestSuite));
        }
        "Gateway/FrontendValidation" => {
            if !gateway {
                eprintln!("Error: Gateway/FrontendValidation tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::FrontendValidationTestSuite));
        }
        "EdgionPlugins/DebugAccessLog" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/DebugAccessLog tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::PluginLogsTestSuite));
        }
        "EdgionTls/port_only" => {
            if !gateway {
                eprintln!("Error: EdgionTls/port_only tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::PortOnlyEdgionTlsTestSuite));
        }
        "EdgionTls/BothAbsentParentRef" => {
            if !gateway {
                eprintln!("Error: EdgionTls/BothAbsentParentRef tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::EdgionTlsBothAbsentParentRefTestSuite));
        }
        "EdgionPlugins/PluginCondition" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/PluginCondition tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::PluginConditionTestSuite));
            runner.add_suite(Box::new(suites::AllConditionsTestSuite));
        }
        "EdgionPlugins/PluginCondition/AllConditions" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/PluginCondition/AllConditions tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::AllConditionsTestSuite));
        }
        "EdgionPlugins/JwtAuth" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/JwtAuth tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::JwtAuthTestSuite));
        }
        "EdgionPlugins/BasicAuth" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/BasicAuth tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::BasicAuthTestSuite));
        }
        "EdgionPlugins/BasicAuthDynamic" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/BasicAuthDynamic tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::BasicAuthDynamicInitialTestSuite));
                }
                Some("update") => {
                    runner.add_suite(Box::new(suites::BasicAuthDynamicUpdateTestSuite));
                }
                _ => {
                    runner.add_suite(Box::new(suites::BasicAuthDynamicInitialTestSuite));
                    runner.add_suite(Box::new(suites::BasicAuthDynamicUpdateTestSuite));
                }
            }
        }
        "EdgionPlugins/BasicAuthDynamicGrouped" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/BasicAuthDynamicGrouped tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::BasicAuthDynamicGroupedInitialTestSuite));
                }
                Some("update") => {
                    runner.add_suite(Box::new(suites::BasicAuthDynamicGroupedUpdateTestSuite));
                }
                _ => {
                    runner.add_suite(Box::new(suites::BasicAuthDynamicGroupedInitialTestSuite));
                    runner.add_suite(Box::new(suites::BasicAuthDynamicGroupedUpdateTestSuite));
                }
            }
        }
        "EdgionPlugins/JweDecrypt" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/JweDecrypt tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::JweDecryptTestSuite));
        }
        "EdgionPlugins/KeyAuth" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/KeyAuth tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::KeyAuthTestSuite));
        }
        "EdgionPlugins/CredentialInjector" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/CredentialInjector tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::CredentialInjectorTestSuite));
        }
        "EdgionPlugins/HmacAuth" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/HmacAuth tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HmacAuthTestSuite));
        }
        "EdgionPlugins/HeaderCertAuth" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/HeaderCertAuth tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HeaderCertAuthTestSuite));
        }
        "EdgionPlugins/LdapAuth" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/LdapAuth tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::LdapAuthTestSuite));
        }
        "EdgionPlugins/LdapAuthTls" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/LdapAuthTls tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::LdapAuthTlsTestSuite));
        }
        "EdgionPlugins/ProxyRewrite" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/ProxyRewrite tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::ProxyRewriteTestSuite));
        }
        "EdgionPlugins/ResponseRewrite" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/ResponseRewrite tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::ResponseRewriteTestSuite));
        }
        "EdgionPlugins/RateLimitLocal" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/RateLimitLocal tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RateLimitLocalTestSuite));
        }
        "EdgionPlugins/RateLimitLocalDynamic" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/RateLimitLocalDynamic tests require --gateway flag");
                std::process::exit(1);
            }
            for suite in rate_limit_local_manual_suites(phase) {
                runner.add_suite(suite);
            }
        }
        "EdgionPlugins/RateLimitRedis" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/RateLimitRedis tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RateLimitRedisTestSuite));
        }
        "EdgionPlugins/RealIp" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/RealIp tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RealIpPluginTestSuite));
        }
        "EdgionPlugins/RequestId" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/RequestId tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RequestIdPluginTestSuite));
        }
        "EdgionPlugins/Wasm" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/Wasm tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::WasmPluginTestSuite));
        }
        "EdgionPlugins/RequestMirror" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/RequestMirror tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RequestMirrorTestSuite));
        }
        "EdgionPlugins/RequestRestriction" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/RequestRestriction tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RequestRestrictionTestSuite));
        }
        "EdgionPlugins/RequestAccessPolicy" => {
            if !gateway {
                eprintln!("Error: RequestAccessPolicy tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RequestAccessPolicyTestSuite));
        }
        "EdgionPlugins/Canary" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/Canary tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::CanaryTestSuite));
        }
        "EdgionPlugins/IpRestriction" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/IpRestriction tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::IpRestrictionPluginTestSuite));
        }
        "EdgionPlugins/IpRestrictionRefs" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/IpRestrictionRefs tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::IpRestrictionRefsPluginTestSuite));
        }
        "EdgionPlugins/IpRestrictionPartialGood" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/IpRestrictionPartialGood tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::IpRestrictionPartialGoodPluginTestSuite));
        }
        "EdgionPlugins/FaultInjection" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/FaultInjection tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::FaultInjectionTestSuite));
        }
        "EdgionPlugins/ForwardAuth" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/ForwardAuth tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::ForwardAuthTestSuite));
        }
        "EdgionPlugins/ExtProc" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/ExtProc tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::ExtProcTestSuite::new(full_test)));
        }
        "EdgionPlugins/AiGuard" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/AiGuard tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::AiGuardTestSuite));
        }
        "EdgionPlugins/Guardrail" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/Guardrail tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GuardrailTestSuite));
        }
        "EdgionPlugins/GuardrailEncoding" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/GuardrailEncoding tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GuardrailEncodingTestSuite));
        }
        "EdgionPlugins/DirectEndpoint" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/DirectEndpoint tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DirectEndpointTestSuite));
        }
        "EdgionPlugins/DynamicInternalUpstream" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/DynamicInternalUpstream tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DynamicInternalUpstreamTestSuite));
            // The extra suite applies local loopback fixtures. K8s shares this
            // dispatch but must keep using its existing namespace/Pod fixtures.
            if std::env::var("EDGION_TEST_K8S_MODE").as_deref() != Ok("true") {
                runner.add_suite(Box::new(suites::DeniedNamedJumpTestSuite));
            }
        }
        "EdgionPlugins/DynamicExternalUpstream" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/DynamicExternalUpstream tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DynamicExternalUpstreamTestSuite));
        }
        "EdgionPlugins/RegionRoute" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/RegionRoute tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RegionRouteTestSuite));
        }
        "EdgionPlugins/EdgionConfigDataManaged" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/EdgionConfigDataManaged tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::EdgionConfigDataManagedTestSuite));
        }
        "EdgionPlugins/GlobalConnectionIpRestriction" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/GlobalConnectionIpRestriction tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GlobalConnectionIpRestrictionTestSuite));
        }
        "EdgionPlugins/GeoRestriction" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/GeoRestriction tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GeoRestrictionTestSuite));
        }
        "EdgionPlugins/EdgionConfigDataStatus" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/EdgionConfigDataStatus tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::EdgionConfigDataStatusTestSuite));
        }
        "EdgionPlugins/PluginValidationStatus" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/PluginValidationStatus tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::PluginValidationStatusTestSuite));
        }
        "EdgionPlugins/EdgionConfigDataStatus/RefFlap" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/EdgionConfigDataStatus/RefFlap tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::EdgionConfigDataFlapInitialTestSuite));
                }
                Some("invalid") => {
                    runner.add_suite(Box::new(suites::EdgionConfigDataFlapInvalidTestSuite));
                }
                Some("valid") => {
                    runner.add_suite(Box::new(suites::EdgionConfigDataFlapValidTestSuite));
                }
                _ => {
                    runner.add_suite(Box::new(suites::EdgionConfigDataFlapInitialTestSuite));
                    runner.add_suite(Box::new(suites::EdgionConfigDataFlapInvalidTestSuite));
                    runner.add_suite(Box::new(suites::EdgionConfigDataFlapValidTestSuite));
                }
            }
        }
        "EdgionPlugins/ResolvedRefs" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/ResolvedRefs tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::ResolvedRefsTestSuite));
        }
        "LinkSys/Status" => {
            if !gateway {
                eprintln!("Error: LinkSys/Status tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::LinkSysStatusTestSuite));
        }
        "EdgionPlugins/AllEndpointStatus" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/AllEndpointStatus tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::AllEndpointStatusTestSuite));
        }
        "EdgionPlugins/OpenidConnect" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/OpenidConnect tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::OpenidConnectTestSuite));
        }
        "EdgionPlugins/PathNormalization" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/PathNormalization tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::PathNormalizationTestSuite));
        }
        "EdgionPlugins/PathNormalization/PreserveParam" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/PathNormalization/PreserveParam tests require --gateway flag");
                std::process::exit(1);
            }
            // NOTE: This suite requires the gateway to be started with
            // preserve_path_parameters: true in the `path_normalization` YAML config.
            // TC-C is excluded from automation (manual curl verifies preserve-mode bypass
            // behaviour, see fixture); TC-B is mode-agnostic and passes in both strip and
            // preserve modes.
            runner.add_suite(Box::new(suites::PathNormalizationPreserveParamTestSuite));
        }
        "EdgionPlugins/PathNormalization/ForwardView" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/PathNormalization/ForwardView tests require --gateway flag");
                std::process::exit(1);
            }
            // Verifies which path the gateway forwards to upstream based on:
            //   TC-A: default (no annotation) → normalized path forwarded
            //   TC-B: annotation forward-raw-path: "true" → raw path forwarded
            //   TC-C: annotation forward-raw-path: "false" → normalized path forwarded
            // Scenarios that require gateway YAML restart (global forward_normalized_path: false,
            // region_route with no annotation) are documented in the fixture YAMLs and suite
            // header comment for manual verification.
            runner.add_suite(Box::new(suites::PathNormalizationForwardViewTestSuite));
        }
        "EdgionPlugins/BandwidthLimit" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/BandwidthLimit tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::BandwidthLimitTestSuite));
        }
        "EdgionPlugins/Cors" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/Cors tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::CorsPluginTestSuite));
        }
        "EdgionPlugins/GlobalPluginsSnapshot" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/GlobalPluginsSnapshot tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GlobalPluginsSnapshotTestSuite));
        }
        "EdgionPlugins/Csrf" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/Csrf tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::CsrfTestSuite));
        }
        "EdgionPlugins/CtxSet" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/CtxSet tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::CtxSetTestSuite));
        }
        "EdgionPlugins/MatchedRouteMeta" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/MatchedRouteMeta tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::MatchedRouteMetaTestSuite));
        }
        "EdgionPlugins/AccessLogExtern" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/AccessLogExtern tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::AccessLogExternTestSuite));
        }
        "EdgionPlugins/WebhookKeyGet" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/WebhookKeyGet tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::WebhookKeyGetTestSuite));
        }
        "EdgionPlugins/Dsl" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/Dsl tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DslTestSuite));
        }
        "EdgionPlugins/DslTerminate" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/DslTerminate tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DslTerminateTestSuite));
        }
        "EdgionPlugins/DslBody" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/DslBody tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DslBodyTestSuite));
        }
        "EdgionPlugins/BodyPlugins" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/BodyPlugins tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::BodyPluginsTestSuite));
        }
        "EdgionPlugins/GrpcJsonTranscoder" => {
            if !gateway {
                eprintln!("GrpcJsonTranscoder requires --gateway");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcJsonTranscoderTestSuite));
        }
        "EdgionPlugins/JsonSchemaValidation" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/JsonSchemaValidation tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::JsonSchemaValidationTestSuite));
        }
        "EdgionPlugins/GraphqlGuard" => {
            if !gateway {
                eprintln!("GraphqlGuard requires --gateway");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GraphqlGuardTestSuite));
        }
        "EdgionPlugins/ResponseCache" => {
            if !gateway {
                eprintln!("ResponseCache requires --gateway");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::edgion_plugins::ResponseCacheTestSuite));
        }
        "EdgionPlugins/RestToGraphql" => {
            if !gateway {
                eprintln!("RestToGraphql requires --gateway");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RestToGraphqlTestSuite));
        }
        "EdgionPlugins/GraphqlSafelist" => {
            if !gateway {
                eprintln!("GraphqlSafelist requires --gateway");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GraphqlSafelistTestSuite));
        }
        "EdgionPlugins/GraphqlOperationRouter" => {
            if !gateway {
                eprintln!("GraphqlOperationRouter requires --gateway");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GraphqlOperationRouterTestSuite));
        }
        "EdgionPlugins/GraphqlRateLimit" => {
            if !gateway {
                eprintln!("GraphqlRateLimit requires --gateway");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GraphqlRateLimitTestSuite));
        }
        "EdgionPlugins/BodyDynamic" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/BodyDynamic tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::BodyDynamicInitialTestSuite));
                }
                Some("update") => {
                    runner.add_suite(Box::new(suites::BodyDynamicUpdateTestSuite));
                }
                None => {
                    runner.add_suite(Box::new(suites::BodyDynamicInitialTestSuite));
                    runner.add_suite(Box::new(suites::BodyDynamicUpdateTestSuite));
                }
                _ => {
                    eprintln!("Error: Invalid phase '{}'. Use 'initial' or 'update'", phase.unwrap());
                    std::process::exit(1);
                }
            }
        }
        "EdgionPlugins/DslDynamic" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/DslDynamic tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::DslDynamicInitialTestSuite));
                }
                Some("update") => {
                    runner.add_suite(Box::new(suites::DslDynamicUpdateTestSuite));
                }
                None => {
                    runner.add_suite(Box::new(suites::DslDynamicInitialTestSuite));
                    runner.add_suite(Box::new(suites::DslDynamicUpdateTestSuite));
                }
                _ => {
                    eprintln!("Error: Invalid phase '{}'. Use 'initial' or 'update'", phase.unwrap());
                    std::process::exit(1);
                }
            }
        }
        "EdgionPlugins/DslTerminateDynamic" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/DslTerminateDynamic tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => runner.add_suite(Box::new(suites::DslTerminateDynamicInitialTestSuite)),
                Some("updated") => runner.add_suite(Box::new(suites::DslTerminateDynamicUpdatedTestSuite)),
                Some("restored") => runner.add_suite(Box::new(suites::DslTerminateDynamicRestoredTestSuite)),
                None => {
                    runner.add_suite(Box::new(suites::DslTerminateDynamicInitialTestSuite));
                    runner.add_suite(Box::new(suites::DslTerminateDynamicUpdatedTestSuite));
                    runner.add_suite(Box::new(suites::DslTerminateDynamicRestoredTestSuite));
                }
                _ => {
                    eprintln!("Error: Invalid DslTerminateDynamic phase: {}", phase.unwrap());
                    std::process::exit(1);
                }
            }
        }
        "EdgionPlugins/Waf" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/Waf tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::WafDynamicInitialTestSuite));
        }
        "EdgionPlugins/DslGrpcError" => {
            if !gateway {
                eprintln!("Error: EdgionPlugins/DslGrpcError tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::DslGrpcErrorTestSuite));
        }
        "Gateway/ListenerHostname" => {
            if !gateway {
                eprintln!("Error: Gateway/ListenerHostname tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::ListenerHostnameTestSuite));
        }
        "Gateway/AllowedRoutes/Same" => {
            if !gateway {
                eprintln!("Error: Gateway/AllowedRoutes/Same tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::AllowedRoutesSameNamespaceTestSuite));
        }
        "Gateway/AllowedRoutes/All" => {
            if !gateway {
                eprintln!("Error: Gateway/AllowedRoutes/All tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::AllowedRoutesAllNamespacesTestSuite));
        }
        "Gateway/AllowedRoutes/Kinds" => {
            if !gateway {
                eprintln!("Error: Gateway/AllowedRoutes/Kinds tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::AllowedRoutesKindsTestSuite));
        }
        "Gateway/AllowedRoutes/Selector" => {
            if !gateway {
                eprintln!("Error: Gateway/AllowedRoutes/Selector tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::AllowedRoutesSelectorNamespaceTestSuite));
        }
        "Gateway/Combined" => {
            if !gateway {
                eprintln!("Error: Gateway/Combined tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::CombinedScenariosTestSuite));
        }
        "Gateway/StreamPlugins" => {
            if !gateway {
                eprintln!("Error: Gateway/StreamPlugins tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::StreamPluginsTestSuite));
        }
        "Gateway/PortConflict" => {
            if !gateway {
                eprintln!("Error: Gateway/PortConflict tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::PortConflictTestSuite));
        }
        "Gateway/Dynamic" => {
            if !gateway {
                eprintln!("Error: Gateway/Dynamic tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::InitialPhaseTestSuite));
                }
                Some("update") => {
                    runner.add_suite(Box::new(suites::UpdatePhaseTestSuite));
                }
                None => {
                    runner.add_suite(Box::new(suites::InitialPhaseTestSuite));
                    runner.add_suite(Box::new(suites::UpdatePhaseTestSuite));
                }
                _ => {
                    eprintln!("Error: Invalid phase '{}'. Use 'initial' or 'update'", phase.unwrap());
                    std::process::exit(1);
                }
            }
        }
        // EdgionTls
        "EdgionTls" => {
            if !gateway {
                eprintln!("Error: EdgionTls tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(framework::with_listener(
                Box::new(suites::HttpsTestSuite),
                "EdgionTls/https",
                port_config::PortKind::Https,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::GrpcTlsTestSuite),
                "EdgionTls/grpctls",
                port_config::PortKind::GrpcTls,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::MtlsTestSuite),
                "EdgionTls/mTLS",
                port_config::PortKind::Https,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::MtlsFailcloseTestSuite),
                "EdgionTls/mtls_failclose",
                port_config::PortKind::Https,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::PortOnlyEdgionTlsTestSuite),
                "EdgionTls/port_only",
                port_config::PortKind::Https,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::FallbackSniTestSuite),
                "EdgionTls/fallback_sni",
                port_config::PortKind::Https,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::WildcardSingleLabelTestSuite),
                "EdgionTls/wildcard_single_label",
                port_config::PortKind::Https,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::SniCollisionTestSuite),
                "EdgionTls/sni_collision",
                port_config::PortKind::Https,
            ));
        }
        "EdgionTls/https" => {
            if !gateway {
                eprintln!("Error: EdgionTls/https tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HttpsTestSuite));
        }
        "EdgionTls/grpctls" => {
            if !gateway {
                eprintln!("Error: EdgionTls/grpctls tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcTlsTestSuite));
        }
        "EdgionTls/mTLS" => {
            if !gateway {
                eprintln!("Error: EdgionTls/mTLS tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::MtlsTestSuite));
        }
        "EdgionTls/cipher" => {
            if !gateway {
                eprintln!("Error: EdgionTls/cipher tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::CipherTestSuite));
        }
        "EdgionTls/mtls_failclose" => {
            if !gateway {
                eprintln!("Error: EdgionTls/mtls_failclose tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::MtlsFailcloseTestSuite));
        }
        "EdgionTls/fallback_sni" => {
            if !gateway {
                eprintln!("Error: EdgionTls/fallback_sni tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::FallbackSniTestSuite));
        }
        "EdgionTls/wildcard_single_label" => {
            if !gateway {
                eprintln!("Error: EdgionTls/wildcard_single_label tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::WildcardSingleLabelTestSuite));
        }
        "EdgionTls/sni_collision" => {
            if !gateway {
                eprintln!("Error: EdgionTls/sni_collision tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::SniCollisionTestSuite));
        }
        // Status tests
        "Status/RefGrant" => {
            if !gateway {
                eprintln!("Error: Status/RefGrant tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::RefGrantStatusTestSuite));
        }
        "Status/HostnameIntersection" => {
            if !gateway {
                eprintln!("Error: Status/HostnameIntersection tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::HostnameIntersectionStatusTestSuite));
        }
        "Status/BackendTLSPolicy" => {
            if !gateway {
                eprintln!("Error: Status/BackendTLSPolicy tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::BackendTlsStatusTestSuite));
        }
        "Status/EdgionBackendTrafficPolicy" => {
            if !gateway {
                eprintln!("Error: Status/EdgionBackendTrafficPolicy tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::EbtpAncestorStatusTestSuite));
        }
        "Status/BackendTLSPolicy/RefFlap" => {
            if !gateway {
                eprintln!("Error: Status/BackendTLSPolicy/RefFlap tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::BtlspFlapInitialTestSuite));
                }
                Some("invalid") => {
                    runner.add_suite(Box::new(suites::BtlspFlapInvalidTestSuite));
                }
                Some("valid") => {
                    runner.add_suite(Box::new(suites::BtlspFlapValidTestSuite));
                }
                _ => {
                    runner.add_suite(Box::new(suites::BtlspFlapInitialTestSuite));
                    runner.add_suite(Box::new(suites::BtlspFlapInvalidTestSuite));
                    runner.add_suite(Box::new(suites::BtlspFlapValidTestSuite));
                }
            }
        }
        "Status/GatewayFrontendValidation" => {
            if !gateway {
                eprintln!("Error: Status/GatewayFrontendValidation tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GatewayFrontendValidationStatusTestSuite));
        }
        "Status/TLSListenerMode" => {
            if !gateway {
                eprintln!("Error: Status/TLSListenerMode tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsListenerModeStatusTestSuite));
        }
        "Status/GRPCRoute" => {
            if !gateway {
                eprintln!("Error: Status/GRPCRoute tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::GrpcRouteStatusTestSuite));
        }
        "Status/TLSRoute" => {
            if !gateway {
                eprintln!("Error: Status/TLSRoute tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsRouteStatusTestSuite));
        }
        "Status/ObservedGeneration" => {
            if !gateway {
                eprintln!("Error: Status/ObservedGeneration tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::ObservedGenerationStatusTestSuite));
        }
        "Status/ObservedGeneration/HighFrequency" => {
            if !gateway {
                eprintln!("Error: Status/ObservedGeneration/HighFrequency tests require --gateway flag");
                std::process::exit(1);
            }
            match phase {
                Some("initial") => {
                    runner.add_suite(Box::new(suites::HighFreqInitialTestSuite));
                }
                Some("final") => {
                    runner.add_suite(Box::new(suites::HighFreqFinalTestSuite));
                }
                _ => {
                    runner.add_suite(Box::new(suites::HighFreqInitialTestSuite));
                    runner.add_suite(Box::new(suites::HighFreqFinalTestSuite));
                }
            }
        }
        "Status/RefGrant/TCPRouteCrossNsSvc" => {
            if !gateway {
                eprintln!("Error: Status/RefGrant/TCPRouteCrossNsSvc tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TcpRouteCrossNsSvcTestSuite));
        }
        "Status/RefGrant/TLSRouteCrossNsSvc" => {
            if !gateway {
                eprintln!("Error: Status/RefGrant/TLSRouteCrossNsSvc tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::TlsRouteCrossNsSvcTestSuite));
        }
        "Status/RefGrant/EdgionConfigData" => {
            if !gateway {
                eprintln!("Error: Status/RefGrant/EdgionConfigData tests require --gateway flag");
                std::process::exit(1);
            }
            runner.add_suite(Box::new(suites::EdgionConfigDataRefGrantTestSuite));
        }
        // Services tests (ACME, etc.)
        "Services/acme" => {
            runner.add_suite(Box::new(suites::AcmeTestSuite));
        }
        "all" => {
            use port_config::PortKind::{Grpc, Http, Https, Tcp, Udp};
            runner.add_suite(framework::with_listener(
                Box::new(suites::HttpTestSuite),
                "HTTPRoute/Basic",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::GrpcTestSuite),
                "GRPCRoute/Basic",
                Grpc,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::WebSocketTestSuite::new(gateway)),
                "HTTPRoute/Protocol/WebSocket",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::H2cTestSuite),
                "HTTPRoute/Protocol/H2C",
                Http,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::TcpTestSuite),
                "TCPRoute/Basic",
                Tcp,
            ));
            runner.add_suite(framework::with_listener(
                Box::new(suites::UdpTestSuite),
                "UDPRoute/Basic",
                Udp,
            ));
            if gateway {
                runner.add_suite(framework::with_listener(
                    Box::new(suites::MessagesTestSuite),
                    "EdgionBackend/Messages",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::ResponsesTestSuite),
                    "EdgionBackend/Responses",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::SingleProviderTestSuite),
                    "EdgionBackend/SingleProvider",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::AnthropicProviderTestSuite),
                    "EdgionBackend/AnthropicProvider",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::ResilienceTestSuite),
                    "EdgionBackend/Resilience",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::CredentialExhaustionTestSuite),
                    "EdgionBackend/CredentialExhaustion",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::TcpIdleTimeoutTestSuite),
                    "TCPRoute/Basic",
                    Tcp,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::L4DuplexTestSuite),
                    "TCPRoute/DuplexBackpressure",
                    Tcp,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::TcpKeepaliveSmokeTestSuite),
                    "TCPRoute/Basic",
                    Tcp,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::HttpMatchTestSuite),
                    "HTTPRoute/Match",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::HttpsTestSuite),
                    "EdgionTls/https",
                    Https,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::GrpcMatchTestSuite),
                    "GRPCRoute/Match",
                    Grpc,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::RealIpTestSuite),
                    "Gateway/RealIP",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::SecurityTestSuite),
                    "Gateway/Security",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::HttpSecurityTestSuite),
                    "HTTPRoute/Filters/Security",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::HttpRedirectTestSuite),
                    "HTTPRoute/Filters/Redirect",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::PluginLogsTestSuite),
                    "EdgionPlugins",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::LBRoundRobinTestSuite),
                    "HTTPRoute/Backend/LBRoundRobin",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::LBConsistentHashTestSuite),
                    "HTTPRoute/Backend/LBConsistentHash",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::LBLeastConnTestSuite),
                    "HTTPRoute/Backend/LBLeastConn",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::LBLeastConnRetryOnStatusTestSuite),
                    "HTTPRoute/Backend/LBLeastConnRetryOnStatus",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::LBEwmaTestSuite),
                    "HTTPRoute/Backend/LBEwma",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::LBEwmaRetryOnStatusTestSuite),
                    "HTTPRoute/Backend/LBEwmaRetryOnStatus",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::WeightedBackendTestSuite),
                    "HTTPRoute/Backend/WeightedBackend",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::TimeoutTestSuite),
                    "HTTPRoute/Backend/Timeout",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::HealthCheckTestSuite),
                    "HTTPRoute/Backend/HealthCheck",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::GrpcHealthCheckTestSuite),
                    "HTTPRoute/Backend/GrpcHealthCheck",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::RetryOnStatusTestSuite),
                    "HTTPRoute/Backend/RetryOnStatus",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::PerTryTimeoutTestSuite),
                    "HTTPRoute/Backend/PerTryTimeout",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::InformationalRetryTestSuite),
                    "HTTPRoute/Backend/InformationalRetry",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::CircuitBreakerTestSuite),
                    "HTTPRoute/Backend/CircuitBreaker",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::DegradeThresholdTestSuite),
                    "HTTPRoute/Backend/DegradeThreshold",
                    Http,
                ));
                runner.add_suite(framework::with_listener(
                    Box::new(suites::MtlsTestSuite),
                    "EdgionTls/mTLS",
                    Https,
                ));
            }
        }
        _ => {
            eprintln!("Error: Unknown suite: {}", suite);
            std::process::exit(1);
        }
    }
}

async fn run_dynamic_scenario(cli: &Cli, sid: &str) -> Result<()> {
    use anyhow::Context;

    let scenario =
        dynamic::registry::find(sid).ok_or_else(|| anyhow::anyhow!("Unknown dynamic scenario id: {}", sid))?;

    let project_root = std::env::current_dir().context("Failed to get current directory")?;
    let conf_root = project_root.join("edgion-tests/integration/conf");

    // Dynamic scenarios declare one exact primary listener contract. Individual
    // phase suites may additionally resolve an HTTP port_key through TestRunner.
    let (http_port, grpc_port, tcp_port, udp_port, https_port, grpc_https_port, http_host, grpc_host) = if cli.gateway {
        let cfg = port_config::PortConfig::load().map_err(anyhow::Error::msg)?;
        let ports = match dynamic_port_contract(scenario.id)? {
            Some((key, kind)) => {
                cfg.require_port(key, kind).map_err(anyhow::Error::msg)?;
                cfg.get_ports(key).map_err(anyhow::Error::msg)?.clone()
            }
            None => port_config::SuitePorts::default(),
        };
        (
            ports.http.unwrap_or(cli.http_port),
            ports.grpc.unwrap_or(cli.grpc_port),
            ports.tcp.or(ports.tls).unwrap_or(cli.tcp_port),
            ports.udp.unwrap_or(cli.udp_port),
            ports.https.unwrap_or(cli.https_port),
            ports.grpc_tls.unwrap_or(cli.grpc_https_port),
            Some("test.example.com".to_string()),
            Some("grpc.example.com".to_string()),
        )
    } else {
        (
            cli.http_port,
            cli.grpc_port,
            cli.tcp_port,
            cli.udp_port,
            cli.https_port,
            cli.grpc_https_port,
            None,
            None,
        )
    };

    let access_log_path =
        std::env::var("EDGION_TEST_ACCESS_LOG_PATH").unwrap_or_else(|_| "logs/edgion_access.log".to_string());

    let test_ctx = framework::TestContext::new(
        cli.target_host.clone(),
        http_port,
        grpc_port,
        cli.websocket_port,
        tcp_port,
        cli.tcp_port + 1, // tcp_filtered_port is by convention tcp+1
        udp_port,
        https_port,
        grpc_https_port,
        cli.admin_port,
        http_host,
        grpc_host,
        cli.gateway,
        cli.verbose,
        PathBuf::from(access_log_path),
    );

    let ctx = dynamic::ScenarioCtx {
        test_ctx,
        conf_root,
        conf_path: scenario.conf_path.to_string(),
        controller_url: std::env::var("EDGION_TEST_ADMIN_API_URL")
            .ok()
            .filter(|url| !url.trim().is_empty())
            .map(|url| url.trim_end_matches('/').to_string())
            .unwrap_or_else(|| format!("http://127.0.0.1:{}", cli.admin_port)),
        gateway_url: std::env::var("EDGION_TEST_GATEWAY_ADMIN_URL")
            .ok()
            .filter(|url| !url.trim().is_empty())
            .map(|url| url.trim_end_matches('/').to_string())
            .unwrap_or_else(|| "http://127.0.0.1:12001".to_string()),
        project_root,
    };

    eprintln!("▶ Running dynamic scenario: {} ({})", scenario.id, scenario.conf_path);
    (scenario.run)(ctx).await?;
    eprintln!("✓ Dynamic scenario {} passed", scenario.id);
    Ok(())
}

fn cli_context(cli: &Cli, access_log_path: PathBuf) -> TestContext {
    TestContext::new(
        cli.target_host.clone(),
        cli.http_port,
        cli.grpc_port,
        cli.websocket_port,
        cli.tcp_port,
        cli.tcp_port + 1,
        cli.udp_port,
        cli.https_port,
        cli.grpc_https_port,
        cli.admin_port,
        None,
        None,
        cli.gateway,
        cli.verbose,
        access_log_path,
    )
}

/// Select from CLI defaults, never from an already selected aggregate context.
fn select_context(
    base: &TestContext,
    suite: &str,
    config: Option<&port_config::PortConfig>,
) -> Result<TestContext, String> {
    let Some(config) = config else {
        return Ok(base.clone());
    };
    let key = suite_to_port_key(suite);
    let ports = if let Some(kind) = required_port_kind(key) {
        config.require_port(key, kind)?;
        config.get_ports(key)?.clone()
    } else {
        port_config::SuitePorts::default()
    };
    let mut context = base.with_ports(&ports);
    context.websocket_port = context.http_port;
    let http_host = match suite {
        "Gateway/TLS/GatewayTLS" => "gateway-tls.test.com",
        "Gateway/TLS/NoHostnameListener" => "no-hostname-gateway-tls.test.com",
        "Gateway/TLS/MisdirectedRequest" => "sni421-exact.test.com",
        "EdgionTls/port_only" => "port-only.example.com",
        "EdgionTls/BothAbsentParentRef" => "both-absent-tls.example.com",
        _ => "test.example.com",
    };
    Ok(context.with_tls_hosts(http_host.to_string(), "grpc.example.com".to_string()))
}

fn suite_context_resolver(
    base: TestContext,
    selection: &str,
    config: port_config::PortConfig,
) -> impl Fn(&TestContext, &str, port_config::PortKind) -> Result<TestContext, String> + Send + Sync {
    let complete_children = selection == "EdgionTls";
    move |context, key, kind| {
        config.require_port(key, kind)?;
        if complete_children {
            select_context(&base, key, Some(&config))
        } else {
            // Other aggregates and dynamic phases keep their scalar projection contract.
            Ok(context.with_ports(config.get_ports(key)?))
        }
    }
}

/// Install the default rustls crypto provider (once per process).
fn install_crypto_provider() {
    INIT.call_once(|| {
        rustls::crypto::ring::default_provider()
            .install_default()
            .expect("Failed to install rustls crypto provider");
    });
}

#[tokio::main]
async fn main() -> Result<()> {
    install_crypto_provider();

    let cli = Cli::parse();

    if cli.verbose {
        tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).init();
    }

    // --list-dynamic-scenarios: print the id list and exit.
    if cli.list_dynamic_scenarios {
        for s in validated_dynamic_scenarios()? {
            println!("{}", s.id);
        }
        return Ok(());
    }

    // --dynamic-scenario <id>: run a single scenario and exit.
    if let Some(ref sid) = cli.dynamic_scenario {
        if let Some(capability) = missing_capability("dynamic", sid)? {
            if std::env::var("EDGION_INTEGRATION_EXPLICIT_TARGET").as_deref() != Ok("0") {
                anyhow::bail!("dynamic scenario `{sid}` requires Gateway capability `{capability}`");
            }
            println!("SKIPPED: dynamic scenario `{sid}` requires Gateway capability `{capability}`");
            return Ok(());
        }
        return run_dynamic_scenario(&cli, sid).await;
    }

    // Resolve suite name.
    let suite = resolve_suite(
        cli.resource.as_deref(),
        cli.item.as_deref(),
        cli.legacy_command.as_deref(),
    );

    if !suites::tls_route::tls_route_terminate_tests_enabled()
        && matches!(
            suite.as_str(),
            "TLSRoute"
                | "TLSRoute/Basic"
                | "TLSRoute/ProxyProtocol"
                | "TLSRoute/StreamPlugins"
                | "TLSRoute/MultiSNI"
                | "TLSRoute/BothAbsentParentRef"
        )
    {
        let reason = format!("suite `{suite}` requires TLSRouteModeTerminate, which is not currently supported");
        if std::env::var("EDGION_INTEGRATION_EXPLICIT_TARGET").as_deref() != Ok("0") {
            anyhow::bail!(reason);
        }
        println!("SKIPPED: {reason}");
        return Ok(());
    }

    if let Some(capability) = missing_capability("suite", &suite)? {
        if std::env::var("EDGION_INTEGRATION_EXPLICIT_TARGET").as_deref() != Ok("0") {
            anyhow::bail!("suite `{suite}` requires Gateway capability `{capability}`");
        }
        println!("SKIPPED: suite `{suite}` requires Gateway capability `{capability}`");
        return Ok(());
    }

    let access_log_path =
        std::env::var("EDGION_TEST_ACCESS_LOG_PATH").unwrap_or_else(|_| "logs/edgion_access.log".to_string());
    let base = cli_context(&cli, PathBuf::from(access_log_path));
    let config = cli
        .gateway
        .then(port_config::PortConfig::load)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let context = select_context(&base, &suite, config.as_ref()).map_err(anyhow::Error::msg)?;

    let mode_name = if cli.gateway { "Gateway" } else { "Direct" };
    println!("\n========================================");
    println!("Edgion ");
    println!("========================================");
    println!("Mode: {}", mode_name);
    println!("Suite: {}", suite);
    println!("Target: {}:{}", cli.target_host, context.http_port);
    println!("========================================\n");

    let mut runner = TestRunner::new(context);
    if let Some(config) = config {
        runner.set_context_resolver(Box::new(suite_context_resolver(base, &suite, config)));
    }

    add_suites_for_suite(&mut runner, &suite, cli.gateway, cli.phase.as_deref(), cli.full_test);

    let start_time = Instant::now();
    let results = runner.run().await;
    let total_duration = start_time.elapsed();

    let console_reporter = ConsoleReporter::new();
    console_reporter.report(&results, total_duration);

    if cli.json {
        let json_reporter = JsonReporter::new();
        json_reporter.save_to_file(&results, total_duration, &cli.json_output)?;
        println!("\n✓ JSON : {}", cli.json_output);
    }

    if results.has_failures() {
        std::process::exit(1);
    }

    Ok(())
}

#[cfg(test)]
mod context_selection_tests {
    use super::*;
    use port_config::{PortConfig, PortKind};
    use std::sync::{Arc, Mutex};

    const CHILDREN: [(&str, PortKind, u16, &str); 8] = [
        ("EdgionTls/https", PortKind::Https, 31190, "HTTPS"),
        ("EdgionTls/grpctls", PortKind::GrpcTls, 31200, "gRPC-TLS"),
        ("EdgionTls/mTLS", PortKind::Https, 31110, "mTLS Tests"),
        (
            "EdgionTls/mtls_failclose",
            PortKind::Https,
            31199,
            "TLS mTLS Fail-Close Tests (tls-F011)",
        ),
        ("EdgionTls/port_only", PortKind::Https, 31285, "EdgionTls PortOnly"),
        ("EdgionTls/fallback_sni", PortKind::Https, 31198, "fallback_sni Tests"),
        (
            "EdgionTls/wildcard_single_label",
            PortKind::Https,
            31387,
            "WildcardSingleLabel TLS Tests",
        ),
        (
            "EdgionTls/sni_collision",
            PortKind::Https,
            31390,
            "EdgionTlsSniCollision",
        ),
    ];

    fn registry() -> PortConfig {
        serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/integration/conf/ports.json"
        )))
        .unwrap()
    }

    fn base(nondefault: bool) -> TestContext {
        // Contexts build HTTP clients; `main` normally installs the provider.
        install_crypto_provider();
        let args = if nondefault {
            vec![
                "test_client",
                "-g",
                "--target-host",
                "192.0.2.20",
                "--http-port",
                "21001",
                "--grpc-port",
                "21002",
                "--websocket-port",
                "21003",
                "--tcp-port",
                "21004",
                "--udp-port",
                "21006",
                "--https-port",
                "21007",
                "--grpc-https-port",
                "21008",
                "--admin-port",
                "21009",
                "--verbose",
            ]
        } else {
            vec!["test_client", "-g"]
        };
        let mut ctx = cli_context(&Cli::parse_from(args), PathBuf::from("selection.log"));
        ctx.admin_token = Some("selection-test-token".to_string());
        ctx
    }

    #[test]
    fn rate_limit_local_manual_phase_selects_expected_cases() {
        let cases = |phase| {
            rate_limit_local_manual_suites(phase)
                .into_iter()
                .map(|suite| {
                    let cases = suite.test_cases();
                    assert_eq!(cases.len(), 1);
                    cases.into_iter().next().unwrap().name
                })
                .collect::<Vec<_>>()
        };
        let initial = "rate_limit_dyn_initial_missing_key_200";
        let update = "rate_limit_dyn_update_missing_key_429";
        assert_eq!(cases(Some("initial")), [initial]);
        assert_eq!(cases(Some("invalid")), ["rate_limit_dyn_zero_interval_500"]);
        assert_eq!(cases(Some("update")), [update]);
        assert_eq!(cases(None), [initial, update]);
        assert_eq!(cases(Some("unknown")), [initial, update]);
    }

    fn ports(ctx: &TestContext) -> [u16; 9] {
        [
            ctx.http_port,
            ctx.grpc_port,
            ctx.websocket_port,
            ctx.tcp_port,
            ctx.tcp_filtered_port,
            ctx.udp_port,
            ctx.https_port,
            ctx.grpc_https_port,
            ctx.admin_port,
        ]
    }

    fn assert_same(actual: &TestContext, expected: &TestContext) {
        assert_eq!(ports(actual), ports(expected));
        assert_eq!(actual.target_host, expected.target_host);
        assert_eq!(actual.http_host, expected.http_host);
        assert_eq!(actual.grpc_host, expected.grpc_host);
        assert_eq!(actual.gateway, expected.gateway);
        assert_eq!(actual.verbose, expected.verbose);
        assert_eq!(actual.access_log_path, expected.access_log_path);
        assert_eq!(actual.admin_token, expected.admin_token);
    }

    // Run real registrations through the production resolver. Returning the
    // sentinel after observation prevents all registered suite hooks/traffic.
    async fn observe(
        base: &TestContext,
        selection: &str,
        config: PortConfig,
    ) -> (
        Vec<(String, PortKind, Result<TestContext, String>)>,
        framework::TestResults,
    ) {
        let context = select_context(base, selection, Some(&config)).unwrap();
        let resolver = suite_context_resolver(base.clone(), selection, config);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let output = observed.clone();
        let mut runner = TestRunner::new(context);
        runner.set_context_resolver(Box::new(move |ctx, key, kind| {
            let result = resolver(ctx, key, kind);
            let error = result
                .as_ref()
                .err()
                .cloned()
                .unwrap_or_else(|| "observation complete".to_string());
            output.lock().unwrap().push((key.to_string(), kind, result));
            Err(error)
        }));
        add_suites_for_suite(&mut runner, selection, true, None, false);
        let results = runner.run().await;
        let recorded = std::mem::take(&mut *observed.lock().unwrap());
        (recorded, results)
    }

    #[tokio::test]
    async fn edgion_tls_aggregate_uses_each_targeted_context_and_cli_fallbacks() {
        for nondefault in [false, true] {
            let base = base(nondefault);
            let config = registry();
            let (observed, results) = observe(&base, "EdgionTls", config.clone()).await;
            assert_eq!(observed.len(), CHILDREN.len());
            assert!(results.suite_results.is_empty());
            assert_eq!(results.run_errors.len(), 9); // Eight sentinels and zero cases.
            for ((key, kind, result), (expected_key, expected_kind, port, name)) in observed.iter().zip(CHILDREN) {
                assert_eq!(key, expected_key);
                assert_eq!(*kind, expected_kind);
                assert!(results
                    .run_errors
                    .iter()
                    .any(|e| e == &format!("suite `{name}` port resolution failed: observation complete")));
                let ctx = result.as_ref().unwrap();
                assert_same(ctx, &select_context(&base, key, Some(&config)).unwrap());
                let mut expected_ports = ports(&base);
                expected_ports[2] = base.http_port;
                expected_ports[if kind == &PortKind::GrpcTls { 7 } else { 6 }] = port;
                assert_eq!(ports(ctx), expected_ports, "{key}");
                assert_eq!(
                    ctx.http_host.as_deref(),
                    Some(if key == "EdgionTls/port_only" {
                        "port-only.example.com"
                    } else {
                        "test.example.com"
                    })
                );
                assert_eq!(ctx.grpc_host.as_deref(), Some("grpc.example.com"));
            }
        }
    }

    #[tokio::test]
    async fn aggregate_missing_child_key_or_protocol_reports_infrastructure_failure() {
        for missing_key in [true, false] {
            let mut config = registry();
            if missing_key {
                config.suites.remove("EdgionTls/grpctls");
            } else {
                config.suites.get_mut("EdgionTls/grpctls").unwrap().grpc_tls = None;
            }
            let (observed, results) = observe(&base(true), "EdgionTls", config).await;
            assert_eq!(observed.len(), 8);
            assert!(observed[1].2.is_err());
            assert!(observed.iter().enumerate().all(|(i, (_, _, r))| i == 1 || r.is_ok()));
            assert!(results.has_failures());
            assert!(results.suite_results.is_empty());
            assert!(results.run_errors.iter().any(|e| e.contains("gRPC-TLS")
                && e.contains(if missing_key {
                    "no entry"
                } else {
                    "missing required `grpc_tls`"
                })));
        }
    }

    #[tokio::test]
    async fn overlapping_tls_keys_in_other_aggregates_keep_scalar_projection() {
        for selection in ["HTTPRoute/Protocol", "all"] {
            let base = base(true);
            let config = registry();
            let selected = select_context(&base, selection, Some(&config)).unwrap();
            assert_ne!(selected.http_port, base.http_port);
            let (observed, results) = observe(&base, selection, config.clone()).await;
            assert!(results.suite_results.is_empty());
            let tls: Vec<_> = observed
                .iter()
                .filter(|(key, _, _)| key.starts_with("EdgionTls/"))
                .collect();
            assert_eq!(tls.len(), if selection == "all" { 2 } else { 1 });
            for (key, _, actual) in tls {
                assert_same(
                    actual.as_ref().unwrap(),
                    &selected.with_ports(config.get_ports(key).unwrap()),
                );
                assert_eq!(actual.as_ref().unwrap().http_port, selected.http_port);
            }
        }
    }

    #[test]
    fn direct_and_unrelated_gateway_selection_preserve_existing_inputs() {
        let cli = Cli::parse_from(["test_client", "--http-port", "20001", "--websocket-port", "20002"]);
        let direct = cli_context(&cli, PathBuf::from("direct.log"));
        assert_same(&select_context(&direct, "HTTPRoute/Basic", None).unwrap(), &direct);
        assert_eq!(direct.websocket_port, 20002);
        assert!(direct.http_host.is_none());
        assert!(direct.grpc_host.is_none());
        for (suite, host) in [
            ("Gateway/TLS/GatewayTLS", "gateway-tls.test.com"),
            ("Gateway/TLS/NoHostnameListener", "no-hostname-gateway-tls.test.com"),
            ("Gateway/TLS/MisdirectedRequest", "sni421-exact.test.com"),
        ] {
            assert_eq!(
                select_context(&base(true), suite, Some(&registry()))
                    .unwrap()
                    .http_host
                    .as_deref(),
                Some(host)
            );
        }
    }
}
