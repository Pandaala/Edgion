//! Process-isolated matcher publications let us pin both certificate grants
//! across Gateway changes. No external service or listening socket is needed.
#![cfg(all(unix, feature = "boringssl"))]

use boring::ssl::{SslAcceptor, SslConnector, SslMethod, SslVerifyMode, SslVersion};
use edgion_gateway::config::bind_gateway_config;
use edgion_gateway::runtime::matching::tls::get_gateway_tls_matcher;
use edgion_gateway::tls::{get_global_tls_store, runtime::gateway::tls_pingora::TlsCallback};
use edgion_resources::resources::common::RouteListenerAttachment;
use edgion_resources::resources::gateway::{FrontendMatcherEligibility, RouteListenerGrant};
use edgion_resources::{EdgionTls, Gateway, ListenerKey};
use k8s_openapi::ByteString;
use pingora_core::protocols::{l4::stream::Stream, tls};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const API: &str = "api.example.com";
const SHOP: &str = "shop.example.com";
const WILDCARD: &str = "*.example.com";

fn gateway(name: &str, host: &str, ca: Option<&ByteString>) -> Gateway {
    let mut tls = json!({
        "mode": "Terminate", "options": {"edgion.io/cert-provider": "EdgionTls"},
        "frontendMatcherEligibility": "Omit"
    });
    if let Some(ca) = ca {
        tls["frontendMatcherEligibility"] = json!("RequireExactEdgionTlsCertificate");
        tls["frontendValidation"] = json!({"caCertificateRefs": [{"group": "", "kind": "ConfigMap", "name": "ca"}]});
        tls["resolvedFrontendCaRefs"] = json!([{
            "index": 0, "source": {"kind": "ConfigMap", "namespace": "infra", "name": "ca"}, "caCertificate": ca
        }]);
    }
    serde_json::from_value(json!({
        "metadata": {"name": name, "namespace": "infra", "generation": 1},
        "spec": {
            "gatewayClassName": "test",
            "listeners": [{
                "name": "https", "protocol": "HTTPS", "port": 443, "hostname": host,
                "allowedRoutes": {"namespaces": {"from": "All"}}, "tls": tls
            }],
            "currentStatus": {"listeners": [{
                "name": "https", "attachedRoutes": 0, "supportedKinds": [],
                "conditions": [{
                    "type": "Programmed", "status": "True", "observedGeneration": 1,
                    "reason": "Programmed", "message": "Programmed", "lastTransitionTime": "2026-10-13T00:00:00Z"
                }]
            }]}
        }
    }))
    .unwrap()
}

fn identity(key: &ListenerKey, name: &str, host: &str, serial: u64) -> (String, Arc<EdgionTls>) {
    let signing_key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec![host.into()]).unwrap();
    params.serial_number = Some(serial.into());
    let cert = params.self_signed(&signing_key).unwrap();
    let mut tls: EdgionTls = serde_json::from_value(json!({
        "metadata": {"namespace": "apps", "name": name},
        "spec": {
            "hosts": [host], "secretRef": {"name": name},
            "parentRefs": [{"name": name, "namespace": "infra", "sectionName": "https"}],
            "secret": {"metadata": {"namespace": "apps", "name": name}, "data": {
                "tls.crt": ByteString(cert.pem().into_bytes()),
                "tls.key": ByteString(signing_key.serialize_pem().into_bytes())
            }}
        }
    }))
    .unwrap();
    tls.spec.resolved_listeners = Some(vec![key.clone()]);
    tls.spec.resolved_listener_attachments = Some(vec![RouteListenerGrant {
        attachment: RouteListenerAttachment {
            gateway_namespace: "infra".into(),
            gateway_name: name.into(),
            listener_name: "https".into(),
            listener_key: key.clone(),
        },
        policy_digest: None,
    }]);
    (format!("apps/{name}"), Arc::new(tls))
}

async fn handshake(server: &SslAcceptor, client: &SslConnector, host: &str) -> Option<Vec<u8>> {
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let callback = TlsCallback::new(443);
    let accept = tls::server::handshake_with_callback(server, Stream::from(a), &callback);
    let connect = tls::client::handshake(client.configure().unwrap(), host, Stream::from(b), None);
    let (accepted, connected) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(accept, connect) })
        .await
        .expect("TLS handshake stalled");
    assert_eq!(accepted.is_ok(), connected.is_ok(), "{host}");
    connected.ok().map(|stream| {
        stream
            .ssl()
            .peer_certificate()
            .unwrap()
            .serial_number()
            .to_bn()
            .unwrap()
            .to_vec()
    })
}

#[tokio::test]
async fn frontend_overlay_respects_live_hostname_ownership() {
    let key = ListenerKey::new("0.0.0.0:443".parse().unwrap(), "HTTPS");
    let mut settings =
        TlsCallback::new_tls_settings_with_callback(443, key.clone(), bind_gateway_config(None), false).unwrap();
    // Extract the production ClientHello callback along with its SSL context.
    let server = std::mem::replace(
        &mut *settings,
        SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap(),
    )
    .build();
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(DnType::CommonName, "client-ca");
    let ca_key = KeyPair::generate().unwrap();
    let ca = ByteString(ca_params.self_signed(&ca_key).unwrap().pem().into_bytes());
    let client_key = KeyPair::generate().unwrap();
    let client_cert = CertificateParams::new(vec!["client.example.com".into()])
        .unwrap()
        .signed_by(&client_key, &Issuer::from_params(&ca_params, &ca_key))
        .unwrap();
    let connector = || {
        let mut builder = SslConnector::builder(SslMethod::tls()).unwrap();
        builder.set_verify(SslVerifyMode::NONE);
        builder.set_max_proto_version(Some(SslVersion::TLS1_2)).unwrap();
        builder
    };
    let anonymous = connector().build();
    let mut client = connector();
    client
        .set_certificate(&boring::x509::X509::from_der(client_cert.der()).unwrap())
        .unwrap();
    client
        .set_private_key(&boring::pkey::PKey::private_key_from_der(&client_key.serialize_der()).unwrap())
        .unwrap();
    let client = client.build();

    let matcher = get_gateway_tls_matcher();
    let exact = gateway("exact", API, None);
    let broad = gateway("broad", WILDCARD, Some(&ca));
    let store = get_global_tls_store();
    store.replace_all_tls([identity(&key, "exact", API, 11), identity(&key, "broad", WILDCARD, 22)].into());
    assert_eq!(store.get_cert_stats(), (2, 0));
    matcher.rebuild_from_gateways(std::slice::from_ref(&broad));
    assert_eq!(handshake(&server, &client, API).await, Some(vec![22]));

    matcher.rebuild_from_gateways(&[broad.clone(), exact.clone()]);
    assert_eq!(handshake(&server, &client, API).await, None);
    assert_eq!(handshake(&server, &anonymous, API).await, None);
    assert_eq!(handshake(&server, &client, SHOP).await, Some(vec![22]));
    assert_eq!(handshake(&server, &anonymous, SHOP).await, None);

    matcher.rebuild_from_gateways(std::slice::from_ref(&broad));
    assert_eq!(handshake(&server, &client, API).await, Some(vec![22]));
    matcher.rebuild_from_gateways(&[exact]);
    assert_eq!(handshake(&server, &anonymous, API).await, Some(vec![11]));

    let mut protected = gateway("exact", API, Some(&ca));
    matcher.rebuild_from_gateways(&[broad.clone(), protected.clone()]);
    assert_eq!(handshake(&server, &client, API).await, Some(vec![11]));
    assert_eq!(handshake(&server, &anonymous, API).await, None);
    protected.spec.listeners.as_mut().unwrap()[0]
        .tls
        .as_mut()
        .unwrap()
        .frontend_matcher_eligibility = Some(FrontendMatcherEligibility::StrictReject);
    matcher.rebuild_from_gateways(&[broad, protected]);
    assert_eq!(handshake(&server, &client, API).await, None);

    // Keep both grants and certificates while changing only the listener generation.
    let internal = "api.internal";
    let named = gateway("named", "*.internal", None);
    let mut fallback = gateway("fallback", "unused.example.com", None);
    fallback.spec.listeners.as_mut().unwrap()[0].hostname = None;
    store.replace_all_tls(
        [
            identity(&key, "named", internal, 33),
            identity(&key, "fallback", internal, 44),
        ]
        .into(),
    );
    matcher.rebuild_from_gateways(std::slice::from_ref(&named));
    assert_eq!(handshake(&server, &anonymous, internal).await, Some(vec![33]));
    matcher.rebuild_from_gateways(&[named, fallback.clone()]);
    assert_eq!(handshake(&server, &anonymous, "Api.Internal").await, Some(vec![33]));
    matcher.rebuild_from_gateways(&[gateway("named", "*.other", None), fallback]);
    assert_eq!(handshake(&server, &anonymous, internal).await, Some(vec![44]));

    let deep = "deep.shop.example.com";
    matcher.rebuild_from_gateways(&[gateway("broad", WILDCARD, None)]);
    store.replace_all_tls([identity(&key, "broad", WILDCARD, 55)].into());
    assert_eq!(handshake(&server, &anonymous, deep).await, None);
    store.replace_all_tls([identity(&key, "broad", deep, 66)].into());
    assert_eq!(handshake(&server, &anonymous, deep).await, Some(vec![66]));
    matcher.rebuild_from_gateways(&[gateway("broad", WILDCARD, Some(&ca))]);
    assert_eq!(handshake(&server, &anonymous, deep).await, None);
    assert_eq!(handshake(&server, &client, deep).await, Some(vec![66]));
    store.replace_all_tls([identity(&key, "broad", WILDCARD, 55)].into());
    assert_eq!(handshake(&server, &client, deep).await, None);
}
