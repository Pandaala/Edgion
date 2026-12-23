use super::body_declared_snapshot_tests::session_from_request;
use super::*;
use edgion_resources::resources::{CorsConfig, HTTPRouteFilter};
use pingora_http::RequestHeader;

#[tokio::test]
async fn csrf_uses_entry_source_and_matched_proxy_trust_before_header_edits() {
    use crate::plugins::http::csrf::{Csrf, OriginEvidence};
    use crate::plugins::runtime::{traits::session::MockPluginSession, PluginLog, RequestFilter};
    use edgion_resources::resources::edgion_plugins::CsrfConfig;
    let plugin = Csrf::try_new(&CsrfConfig {
        resolved_key: Some("fixture-key".into()),
        origin_policy: Some(Default::default()),
        ..Default::default()
    })
    .unwrap();
    for trusted in [true, false] {
        let mut request = RequestHeader::build("POST", b"/", None).unwrap();
        for (name, value) in [
            ("host", "private.example:8080"),
            ("origin", "https://public.example"),
            ("x-forwarded-host", "public.example"),
            ("x-forwarded-port", "443"),
            ("x-forwarded-proto", "https"),
        ] {
            request.insert_header(name, value).unwrap();
        }
        let mut evidence = OriginEvidence::capture(&request.headers);
        initialize_forwarded_headers(&mut request, false, 8080, trusted).unwrap();
        evidence.capture_target(&request.headers);
        request.insert_header("origin", "http://private.example:8080").unwrap();
        request.insert_header("x-forwarded-host", "changed.example").unwrap();
        let mut ctx = EdgionHttpContext::new();
        ctx.csrf_origin = Some(Box::new(evidence));
        let mut mock = MockPluginSession::new();
        mock.expect_get_method().return_const("POST".to_string());
        mock.expect_ctx().return_const(ctx);
        mock.expect_request_header_map().return_const(request.headers.clone());
        let result = plugin.run_request(&mut mock, &mut PluginLog::new("Csrf")).await;
        assert!(
            matches!(result, edgion_resources::filters::PluginRunningResult::ErrResponse {status, ..}
            if status == if trusted {401} else {403})
        );
    }
}

#[test]
fn forwarded_origin_accepts_only_a_complete_unambiguous_trusted_tuple() {
    let max_label = format!("{}.example", "a".repeat(63));
    let overlong_label = format!("a{max_label}");
    for h2 in [false, true] {
        for (field, value, append, valid) in [
            ("x-forwarded-host", max_label.as_str(), false, true),
            ("x-forwarded-host", overlong_label.as_str(), false, false),
            ("x-forwarded-host", "Public.example:443", false, true),
            ("x-forwarded-host", "[2001:db8::1]:443", false, true),
            ("x-forwarded-host", "192.0.2.1", false, true),
            ("x-forwarded-host", "[invalid]", false, false),
            ("x-forwarded-host", "user@public.example", false, false),
            ("x-forwarded-host", "public.example:80", false, false),
            ("x-forwarded-host", "one,two", false, false),
            ("x-forwarded-host", "public.example", true, false),
            ("x-forwarded-port", "443", true, false),
            ("x-forwarded-port", "0", false, false),
            ("x-forwarded-port", "65536", false, false),
            ("x-forwarded-port", "+443", false, false),
            ("x-forwarded-port", "443,80", false, false),
            ("x-forwarded-proto", "https", true, false),
            ("x-forwarded-proto", "https,http", false, false),
            ("x-forwarded-proto", "ftp", false, false),
            ("x-forwarded-proto", "", false, false),
        ] {
            let mut req = RequestHeader::build("GET", b"/", None).unwrap();
            if h2 {
                req.set_version(http::Version::HTTP_2);
                req.set_uri("http://internal.example/".parse().unwrap());
            } else {
                req.insert_header("host", "internal.example").unwrap();
            }
            req.insert_header("x-forwarded-host", "public.example").unwrap();
            req.insert_header("x-forwarded-port", "443").unwrap();
            req.insert_header("x-forwarded-proto", "https").unwrap();
            for name in ["forwarded", "x-forwarded-prefix"] {
                req.append_header(name, "one").unwrap();
                req.append_header(name, "two").unwrap();
            }
            if append {
                req.append_header(field, value).unwrap();
            } else if value.is_empty() {
                req.remove_header(field);
            } else {
                req.insert_header(field, value).unwrap();
            }
            for trusted in [true, false] {
                let mut current = req.clone();
                initialize_forwarded_headers(&mut current, false, 8080, trusted).unwrap();
                let expected = if valid && trusted {
                    ["https", value, "443"]
                } else {
                    ["http", "internal.example", "8080"]
                };
                for (key, want) in ["x-forwarded-proto", "x-forwarded-host", "x-forwarded-port"]
                    .into_iter()
                    .zip(expected)
                {
                    assert_eq!(current.headers.get_all(key).iter().count(), 1);
                    assert_eq!(current.headers[key], want, "{field}={value}");
                }
                assert!(!current.headers.contains_key("forwarded"));
                assert!(!current.headers.contains_key("x-forwarded-prefix"));
            }
        }
    }
}

#[test]
fn forwarded_origin_uses_direct_peer_and_live_independent_lists() {
    use crate::plugins::runtime::edgion_config_data::EdgionConfigDataStore;
    use edgion_common::conf_sync::traits::ConfHandler;
    use serde_json::json;
    let resolve = |origin: &str, real: &str| {
        let config = serde_json::from_value(json!({
            "metadata": {"name": "origin"},
            "spec": {
                "realIp": {"trustedIpRefs": [{"name": real, "namespace": "default"}]},
                "forwardedHeaders": {"trustedIpRefs": [
                    {"name": origin, "namespace": "default"}, {"name": "second", "namespace": "default"}
                ]}
            }
        }))
        .unwrap();
        (
            Arc::new(crate::config::ResolvedGatewayConfig::resolve(&config)),
            crate::plugins::publication::PluginScope::compile_origin_trust(&config),
        )
    };
    let store = EdgionConfigDataStore::new();
    let publish = |visibility: &str| {
        let entries = [
            ("origin", "192.0.2.1/32", "Cluster"),
            ("second", "192.0.2.2/32", visibility),
        ]
        .into_iter()
        .filter(|(_, _, scope)| !scope.is_empty())
        .map(|(name, cidr, scope)| {
            let data = serde_json::from_value(json!({
                "metadata": {"name": name, "namespace": "default"},
                "spec": {"visibility": scope, "data": {"type": "IpList", "config": {
                    "items": [{"name": "main", "cidrs": [cidr]}]
                }}}
            }))
            .unwrap();
            (format!("default/{name}"), Arc::new(data))
        })
        .collect();
        store.full_set(&entries);
    };
    let mut ctx = EdgionHttpContext::default();
    let (listener, invalid) = resolve("", "real");
    ctx.egc = listener;
    assert!(ctx.egc.real_ip_policy.is_some());
    assert!(invalid.is_none());
    let (other, policy) = resolve("origin", "");
    assert!(other.real_ip_policy.is_none());
    ctx.request_info.direct_peer_ip = "192.0.2.1".into();
    ctx.request_info.downstream_peer_ip = "198.51.100.1".into();
    for (scope, trusted) in [("Cluster", true), ("Namespace", false), ("", false), ("Cluster", true)] {
        publish(scope);
        assert_eq!(
            trusted_origin_peer(&mut ctx, policy.as_deref(), || store.capture_snapshot()),
            trusted
        );
        assert!(!trusted_origin_peer(&mut ctx, None, || unreachable!()));
    }
    ctx.request_info.direct_peer_ip = "198.51.100.1".into();
    ctx.request_info.downstream_peer_ip = "192.0.2.1".into();
    assert!(!trusted_origin_peer(&mut ctx, policy.as_deref(), || store.capture_snapshot()));
}

#[test]
fn forwarded_origin_replaces_all_client_values_and_preserves_authority() {
    for (host, expected_port) in [
        ("Example.com", "8080"),
        ("Example.com:9443", "9443"),
        ("[2001:db8::1]", "8080"),
        ("[2001:db8::1]:9443", "9443"),
    ] {
        let mut req = RequestHeader::build("GET", b"/", None).unwrap();
        req.insert_header("Host", host).unwrap();
        for name in ["x-forwarded-host", "x-forwarded-proto", "x-forwarded-port"] {
            req.append_header(name, "first").unwrap();
            req.append_header(name, "second").unwrap();
        }
        initialize_forwarded_headers(&mut req, false, 8080, false).unwrap();
        for (name, expected) in [
            ("x-forwarded-host", host),
            ("x-forwarded-proto", "http"),
            ("x-forwarded-port", expected_port),
        ] {
            assert_eq!(req.headers.get_all(name).iter().count(), 1);
            assert_eq!(req.headers[name], expected);
        }
    }
}

#[test]
fn forwarded_origin_uses_h2_authority_and_connection_tls() {
    for (authority, port) in [("[::1]:8443", "8443"), ("service.example", "443")] {
        let mut req = RequestHeader::build("GET", b"/", None).unwrap();
        req.set_version(http::Version::HTTP_2);
        req.set_uri(format!("http://{authority}/").parse().unwrap());
        initialize_forwarded_headers(&mut req, true, 443, false).unwrap();
        assert_eq!(req.headers["x-forwarded-proto"], "https");
        assert_eq!(req.headers["x-forwarded-host"], authority);
        assert_eq!(req.headers["x-forwarded-port"], port);
        assert!(!req.headers.contains_key("host"));
    }
}

#[test]
fn acme_challenge_token_and_host_extracts_token_and_strips_host_port() {
    let mut req = RequestHeader::build("GET", b"/.well-known/acme-challenge/token-1", None).unwrap();
    req.insert_header("host", "example.com:80").unwrap();

    let (token, host) = acme_challenge_token_and_host(&req).unwrap();

    assert_eq!(token, "token-1");
    assert_eq!(host, "example.com");
}

#[test]
fn acme_challenge_token_and_host_strips_port_from_ipv6_literal_host() {
    // A bracketed IPv6 literal with a port must keep its brackets, not be
    // mangled to "[" by a naive split(':') — otherwise the challenge lookup
    // never matches the stored entry.domain.
    let mut req = RequestHeader::build("GET", b"/.well-known/acme-challenge/token-2", None).unwrap();
    req.insert_header("host", "[::1]:80").unwrap();

    let (token, host) = acme_challenge_token_and_host(&req).unwrap();

    assert_eq!(token, "token-2");
    assert_eq!(host, "[::1]");
}

#[test]
fn acme_challenge_token_and_host_ignores_non_challenge_paths() {
    let req = RequestHeader::build("GET", b"/api/.well-known/acme-challenge/token-1", None).unwrap();

    assert!(acme_challenge_token_and_host(&req).is_none());
}

#[test]
fn path_reject_freezes_entry_raw_uri_for_access_log() {
    let mut ctx = EdgionHttpContext::new();
    let cfg = PathNormalizationConfig {
        encoded_slash: edgion_resources::path_normalization::EncodedSlash::Reject,
        reject_invalid_percent_encoding: true,
        ..Default::default()
    };

    let status =
        apply_path_normalization_entry(&mut ctx, "/admin%2Fsecret", Some("trace=1".to_string()), &cfg).unwrap();

    assert_eq!(status, Some(EdgionErrorCode::PathEscapedSlashRejected));
    assert_eq!(ctx.request_path(), "/admin%2Fsecret");
    assert_eq!(ctx.request_uri(), "/admin%2Fsecret?trace=1");
}

#[test]
fn path_normalization_entry_refreshes_normalized_current_path() {
    let mut ctx = EdgionHttpContext::new();
    let cfg = PathNormalizationConfig::default();

    let status = apply_path_normalization_entry(&mut ctx, "/admin//../secret", None, &cfg).unwrap();

    assert_eq!(status, None);
    assert_eq!(ctx.request_path(), "/admin//../secret");
    assert_eq!(ctx.path(), "/secret");
}

#[test]
fn cors_dispatch_checks_http_leaf_and_ancestors_with_pinned_extension_slots() {
    fn unit(filters: serde_json::Value) -> Arc<crate::routes::http::HttpRouteRuleUnit> {
        let route = serde_json::from_value(serde_json::json!({
            "metadata":{"name":"route","namespace":"default"},
            "spec":{"parentRefs":[{"name":"gateway"}],"rules":[{"filters":filters}]}
        }))
        .unwrap();
        crate::routes::http::conf_handler_impl::compile_child_units(&Arc::new(route), &Default::default(), &[])
            .0
            .pop()
            .unwrap()
    }
    let plain = unit(serde_json::json!([]));
    let native = unit(serde_json::json!([{"type":"CORS","cors":{"allowOrigins":["*"]}}]));
    let mut runtime = PluginRuntime::new();
    runtime.add_from_request_filters(
        &[edgion_resources::resources::RequestFilterEntry::new(
            edgion_resources::resources::EdgionPlugin::Cors(CorsConfig::default()),
        )],
        "default",
        "default/cors",
    );
    let refs = [None, Some(Arc::new(runtime))];
    let mut ctx = EdgionHttpContext::default();
    assert!(!route_has_cors(&ctx, &refs));
    ctx.route_unit = Some(native.clone());
    assert!(route_has_cors(&ctx, &[]));
    ctx.route_unit = Some(plain.clone());
    assert!(!route_has_cors(&ctx, &[None, Some(Arc::new(PluginRuntime::new()))]));
    assert!(route_has_cors(&ctx, &refs));
    let mut chain = crate::routes::delegation::DelegatedMatch::new(smallvec::smallvec![plain]);
    chain.ext_refs.push(Some(Arc::from(refs)));
    ctx.delegated = Some(Box::new(chain));
    assert!(route_has_cors(&ctx, &[]));
    ctx.delegated = Some(Box::new(crate::routes::delegation::DelegatedMatch::new(
        smallvec::smallvec![native],
    )));
    assert!(route_has_cors(&ctx, &[]));
}

#[tokio::test]
async fn invalid_route_runtime_gate_terminates_options_before_preflight() {
    let filters: Vec<HTTPRouteFilter> = serde_json::from_value(serde_json::json!([
        {"type": "ExtensionRef"}
    ]))
    .expect("HTTP filter fixture must deserialize");
    let route: edgion_resources::HTTPRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "route", "namespace": "default"}, "spec": {"rules": [{"filters": filters}]}
    }))
    .unwrap();
    let runtime =
        crate::plugins::runtime::PluginRuntime::from_httproute_filters_for_rule(&route, 0, &Default::default());
    let mut session = session_from_request(
            b"OPTIONS / HTTP/1.1\r\nHost: test\r\nOrigin: https://app.example\r\nAccess-Control-Request-Method: GET\r\n\r\n",
        )
        .await;
    let mut ctx = EdgionHttpContext::default();

    runtime.run_preflight_gate(&mut session, &mut ctx).await;

    assert!(ctx.plugin_terminated());
}

#[tokio::test]
async fn invalid_extension_after_native_cors_uses_original_preflight_error_entry() {
    let route: edgion_resources::HTTPRoute = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"route","namespace":"default"}, "spec":{"rules":[{"filters":[
            {"type":"CORS","cors":{"allowOrigins":["https://app.example"],"allowMethods":["GET"]}},
            {"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"bad/name"}}
        ]}]}
    }))
    .unwrap();
    let runtime =
        crate::plugins::runtime::PluginRuntime::from_httproute_filters_for_rule(&route, 0, &Default::default());
    assert_eq!(runtime.request_plugins_count(), 2);
    assert_eq!(runtime.ext_ref_keys(), &[None]);
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut client, server) = tokio::io::duplex(4096);
    let mut session = Session::new_h1(Box::new(server));
    client.write_all(b"OPTIONS / HTTP/1.1\r\nHost: test\r\nOrigin: https://app.example\r\nAccess-Control-Request-Method: GET\r\n\r\n").await.unwrap();
    assert!(session.read_request().await.unwrap());
    let mut ctx = EdgionHttpContext::default();
    runtime.run_preflight_gate(&mut session, &mut ctx).await;
    assert!(ctx.plugin_terminated());
    assert_eq!(session.response_written().unwrap().status.as_u16(), 500);
    let headers = &session.response_written().unwrap().headers;
    assert_eq!(headers["content-type"], "application/json");
    assert_eq!(
        headers["content-length"],
        r#"{"message":"Internal gateway error"}"#.len().to_string()
    );
    let mut response = [0; 4096];
    let received = client.read(&mut response).await.unwrap();
    assert!(std::str::from_utf8(&response[..received])
        .unwrap()
        .contains(r#"{"message":"Internal gateway error"}"#));
    let logs = serde_json::to_string(ctx.stage_logs()).unwrap();
    assert!(logs.contains("ExtensionRef"));
    assert!(logs.contains("extension ref target not supported"));
}

#[test]
fn invalid_same_name_cold_key_cannot_select_cors_or_waf_decoy() {
    use crate::plugins::http::PluginStore;
    use crate::plugins::runtime::PluginRuntime;
    use crate::routes::http::proxy_http::global_plugins_resolve::{resolve_route_ext_refs, select_waf_owner};
    use std::collections::HashMap;
    let mut plugin: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"decoy","namespace":"default"}, "spec":{"requestPlugins":[{"type":"Cors","config":{}}]}
    }))
    .unwrap();
    plugin.spec.waf = Some(crate::plugins::http::waf::fixture::config_in_namespace(
        "SecAction \"id:1,phase:1,pass\"\n",
        "default",
    ));
    let store = PluginStore::new();
    store.prepare_test_scope(std::collections::HashSet::from(["default/decoy".into()]));
    store
        .publisher()
        .replace_http_plugins(HashMap::from([("default/decoy".into(), Arc::new(plugin))]));
    assert!(store.scope().http("default/decoy").unwrap().plugin_runtime.has_waf());
    for (group, present) in [("", false), ("edgion.io", true)] {
        let route: edgion_resources::HTTPRoute = serde_json::from_value(serde_json::json!({
            "metadata":{"name":"route","namespace":"default"}, "spec":{"rules":[{"filters":[{"type":"ExtensionRef","extensionRef":{"group":group,"kind":"EdgionPlugins","name":"decoy"}}]}]}
        })).unwrap();
        let runtime = PluginRuntime::from_httproute_filters_for_rule(&route, 0, &Default::default());
        let resolved = resolve_route_ext_refs(&store.scope(), runtime.ext_ref_keys());
        assert_eq!(resolved.len(), 1);
        assert_eq!(refs_have_cors(&resolved), present);
        assert_eq!(select_waf_owner(&[], &[], &resolved).is_some(), present);
    }
}

#[test]
fn body_composition_covers_route_refs_and_unselected_backends() {
    fn native(filters: serde_json::Value) -> PluginRuntime {
        let route: edgion_resources::HTTPRoute = serde_json::from_value(serde_json::json!({
            "metadata":{"name":"route","namespace":"apps"},"spec":{"rules":[{"filters":filters}]}
        }))
        .unwrap();
        PluginRuntime::from_httproute_filters_for_rule(&route, 0, &Default::default())
    }
    let mut waf = PluginRuntime::new();
    waf.add_waf(&crate::plugins::http::waf::fixture::config(
        "SecAction \"id:1,phase:1,pass\"\n",
    ))
    .unwrap();
    let waf = Arc::new(waf);
    let route = native(
        serde_json::json!([{"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"waf"}}]),
    );
    let refs = [Some(Arc::clone(&waf))];
    let empty_backend = PluginRuntime::new();
    assert!(allows_partial_body_capture(
        &[],
        &[],
        &refs,
        &route,
        [&empty_backend].into_iter()
    ));
    assert!(!allows_partial_body_capture(
        &[],
        &[],
        &[None],
        &route,
        std::iter::empty()
    ));
    assert!(!allows_partial_body_capture(&[], &[], &[], &route, std::iter::empty()));
    let modifier = Arc::new(native(
        serde_json::json!([{"type":"RequestHeaderModifier","requestHeaderModifier":{"set":[{"name":"x-check","value":"1"}]}}]),
    ));
    assert!(!allows_partial_body_capture(
        &[Arc::clone(&modifier)],
        &[],
        &refs,
        &route,
        std::iter::empty()
    ));
    assert!(!allows_partial_body_capture(
        &[],
        &[Arc::clone(&modifier)],
        &refs,
        &route,
        std::iter::empty()
    ));
    assert!(!allows_partial_body_capture(
        &[],
        &[],
        &refs,
        &route,
        [&empty_backend, modifier.as_ref()].into_iter()
    ));
    assert!(!allows_partial_body_capture(
        &[],
        &[],
        &[],
        &modifier,
        std::iter::empty()
    ));
    assert!(!EdgionHttpContext::default().waf_partial_capture_allowed());
}

#[test]
fn duplicate_entry_capture_rejects_before_replacing_audit_snapshot() {
    let mut ctx = EdgionHttpContext::new();
    let config = PathNormalizationConfig::default();
    assert_eq!(
        apply_path_normalization_entry(&mut ctx, "/original", Some("a=1".into()), &config).unwrap(),
        None
    );
    assert_eq!(
        apply_path_normalization_entry(&mut ctx, "/replacement", Some("b=2".into()), &config),
        Err(crate::request_query::QueryError::AlreadyCaptured)
    );
    assert_eq!(ctx.request_path(), "/original");
    assert_eq!(ctx.entry_query(), Some("a=1"));
    let error = super::super::pg_upstream_request_filter::local_pre_dispatch_failure();
    assert!(matches!(error.etype(), pingora_core::ErrorType::HTTPStatus(500)));
}

#[test]
fn path_entry_shares_plain_path_until_first_rewrite() {
    let mut ctx = EdgionHttpContext::new();
    let cfg = PathNormalizationConfig::default();
    let (_, allocs) = crate::test_allocation_counter::count_allocations(|| {
        apply_path_normalization_entry(&mut ctx, "/api/items/123", None, &cfg).unwrap()
    });
    assert_eq!(allocs, 1);
    assert!(std::ptr::eq(ctx.path(), ctx.request_path()));
    let rewritten = RequestHeader::build("GET", b"/new/%5Citem", None).unwrap();
    ctx.refresh_normalized_path(&rewritten, &cfg);
    assert_eq!(ctx.request_path(), "/api/items/123");
    assert_eq!(ctx.path(), r"/new/\item");
    assert_eq!(ctx.uri(), "/new/%5Citem");
}

#[test]
fn path_entry_distinguishes_match_wire_and_frozen_views() {
    use edgion_resources::path_normalization::{EncodedSlash, MatchPath};
    let mut ctx = EdgionHttpContext::new();
    let cfg = PathNormalizationConfig {
        match_path: MatchPath::Decoded,
        encoded_slash: EncodedSlash::Redirect,
        ..Default::default()
    };
    let status = apply_path_normalization_entry(&mut ctx, "/files//a%20b%2fc", Some("q=%2f".into()), &cfg).unwrap();
    assert_eq!(status, None);
    assert!(ctx.request_info.path_redirect);
    assert_eq!(ctx.request_uri(), "/files//a%20b%2fc?q=%2f");
    assert_eq!(ctx.path(), "/files/a b/c");
    assert_eq!(ctx.uri(), "/files/a%20b/c?q=%2f");
    assert!(safe_path_redirect(ctx.wire_path(), &cfg));
    for target in ["//other.example", "/a%2fb", r"/\other.example", "relative"] {
        assert!(!safe_path_redirect(target, &cfg));
    }
}

#[test]
fn path_entry_with_servlet_full_decode_and_trimming_preserves_wire_and_query() {
    use edgion_resources::path_normalization::{MatchPath, PathParameters};
    let cfg = PathNormalizationConfig {
        match_path: MatchPath::FullyDecoded,
        path_parameters: PathParameters::Servlet,
        remove_trailing_slash: true,
        ..Default::default()
    };
    let mut ctx = EdgionHttpContext::new();
    let (_, allocs) = crate::test_allocation_counter::count_allocations(|| {
        apply_path_normalization_entry(&mut ctx, "/api/users/123", None, &cfg).unwrap()
    });
    assert_eq!(allocs, 1);
    let mut ctx = EdgionHttpContext::new();
    let raw = "/api/v%3F1;sid=x/";
    assert_eq!(
        apply_path_normalization_entry(&mut ctx, raw, Some("x=%3F".to_owned()), &cfg).unwrap(),
        None
    );
    assert_eq!(ctx.request_path(), raw);
    assert_eq!(ctx.path(), "/api/v?1");
    assert_eq!(ctx.uri(), "/api/v%3F1;sid=x?x=%3F");
    let mut ctx = EdgionHttpContext::new();
    assert_eq!(
        apply_path_normalization_entry(&mut ctx, "/api/;x/b", None, &cfg).unwrap(),
        Some(EdgionErrorCode::PathInvalidParameters)
    );
    assert_eq!(ctx.request_path(), "/api/;x/b");
}

#[test]
fn raw_matching_tracks_rewrites_but_keeps_original_path_and_query() {
    use edgion_resources::path_normalization::{EncodedCharacter, MatchPath};
    let cfg = PathNormalizationConfig {
        match_path: MatchPath::Raw,
        reject_encoded_characters: vec![EncodedCharacter::QuestionMark].try_into().unwrap(),
        ..Default::default()
    };
    let mut ctx = EdgionHttpContext::new();
    let (result, allocs) = crate::test_allocation_counter::count_allocations(|| {
        apply_path_normalization_entry(&mut ctx, "/api/items", None, &cfg).unwrap()
    });
    assert_eq!(result, None);
    assert_eq!(allocs, 1);
    let mut ctx = EdgionHttpContext::new();
    let raw = "/items//%41%3a";
    assert_eq!(
        apply_path_normalization_entry(&mut ctx, raw, Some("x=%3f".into()), &cfg).unwrap(),
        None
    );
    assert_eq!(ctx.path(), raw);
    assert_eq!(ctx.uri(), "/items/A%3A?x=%3f");
    let rewritten = RequestHeader::build("GET", b"/new/%42", None).unwrap();
    ctx.refresh_normalized_path(&rewritten, &cfg);
    assert_eq!(ctx.path(), "/new/%42");
    assert_eq!(ctx.wire_path(), "/new/B");
    assert_eq!(ctx.request_uri(), "/items//%41%3a?x=%3f");

    let mut denied = EdgionHttpContext::new();
    assert_eq!(
        apply_path_normalization_entry(&mut denied, "/a%3fb", None, &cfg).unwrap(),
        Some(EdgionErrorCode::PathEncodedCharacterRejected)
    );
    assert_eq!(denied.request_path(), "/a%3fb");
}
