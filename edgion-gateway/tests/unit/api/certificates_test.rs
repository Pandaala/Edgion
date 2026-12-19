use super::*;
use crate::runtime::matching::tls::GatewayTlsMatcher;
use crate::tls::store::TlsStore;
use edgion_resources::constants::secret_keys::tls::{CERT, KEY};
use edgion_resources::EdgionTls;
use k8s_openapi::api::core::v1::Secret;
use k8s_openapi::ByteString;
use serde_json::json;
use std::sync::Arc;

#[test]
fn certificate_diagnostic_retains_only_accepted_version_and_paginates_candidates() {
    let mut tls: EdgionTls = serde_json::from_value(json!({
        "apiVersion":"edgion.io/v1", "kind":"EdgionTls",
        "metadata":{"name":"owner","namespace":"test"},
        "spec":{"hosts":["server.example.com"],"secretRef":{"name":"leaf"}}
    }))
    .unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["server.example.com".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let mut secret = Secret::default();
    secret.metadata.name = Some("leaf".into());
    secret.metadata.namespace = Some("test".into());
    secret.metadata.resource_version = Some("accepted".into());
    secret.metadata.uid = Some("secret-uid".into());
    secret.metadata.annotations = Some([("private".into(), "secret-annotation".into())].into());
    secret.data = Some(
        [
            (CERT.into(), ByteString(cert.pem().into_bytes())),
            (KEY.into(), ByteString(key.serialize_pem().into_bytes())),
        ]
        .into(),
    );
    tls.spec.secret = Some(secret);
    let store = TlsStore::new();
    let native = GatewayTlsMatcher::new().snapshot();
    let load = |tls: &EdgionTls| store.replace_all_tls([("test/owner".into(), Arc::new(tls.clone()))].into());
    load(&tls);
    let query = CertificateQuery {
        limit: Some(1),
        ..Default::default()
    };
    let page = inventory(&query, &store.snapshot(), &native).unwrap();
    assert_eq!(page.role, CertificateRole::Gateway);
    assert_eq!(page.items[0].state, "Unattached");
    tls.spec.resolved_listeners = Some(vec![
        edgion_resources::ListenerKey::new("0.0.0.0:8443".parse().unwrap(), "HTTPS"),
        edgion_resources::ListenerKey::new("0.0.0.0:443".parse().unwrap(), "HTTPS"),
    ]);
    load(&tls);
    let loaded = store.snapshot();
    let valid = tls.clone();
    let secret = tls.spec.secret.as_mut().unwrap();
    secret.metadata.resource_version = Some("rejected".into());
    secret.data = None;
    load(&tls);
    let retained = store.snapshot();
    let first = inventory(&query, &retained, &native).unwrap();
    let row = &first.items[0];
    assert_eq!(row.state, "Retained");
    assert!(row.last_update_rejected);
    assert_eq!(row.reasons, ["CertNotFound"]);
    assert_eq!(row.resource_version.as_deref(), Some("accepted"));
    assert_eq!(row.uid.as_deref(), Some("secret-uid"));
    assert_eq!(row.owner.as_deref(), Some("test/owner"));
    assert_eq!(row.certificate.as_ref().unwrap().dns_names, ["server.example.com"]);
    assert_eq!(first.next_offset, Some(1));
    let output = serde_json::to_string(&first).unwrap();
    for forbidden in [
        "secret-annotation",
        "PRIVATE KEY",
        "BEGIN CERTIFICATE",
        "tls.key",
        "tls.crt",
    ] {
        assert!(!output.contains(forbidden));
    }
    let next = inventory(
        &CertificateQuery {
            offset: first.next_offset,
            ..query.clone()
        },
        &retained,
        &native,
    )
    .unwrap();
    assert!(row.listener < next.items[0].listener);
    assert_eq!(next.next_offset, None);
    assert_eq!(inventory(&query, &loaded, &native).unwrap().items[0].state, "Loaded");
    // Change only the failure category on a delta. Keep the accepted generation intact.
    let mut missing = tls.clone();
    missing.spec.secret = None;
    store.apply_partial_update(
        Default::default(),
        [("test/owner".into(), Arc::new(missing))].into(),
        &Default::default(),
    );
    let updated = inventory(&query, &store.snapshot(), &native).unwrap();
    assert_eq!(updated.items[0].state, "Retained");
    assert_eq!(updated.items[0].reasons, ["SecretNotFound"]);
    assert_eq!(updated.items[0].resource_version, row.resource_version);
    assert_eq!(
        inventory(&query, &retained, &native).unwrap().items[0].reasons,
        ["CertNotFound"]
    );
    load(&valid);
    let recovered = inventory(&query, &store.snapshot(), &native).unwrap();
    assert_eq!(recovered.items[0].state, "Loaded");
    assert!(!recovered.items[0].last_update_rejected);
    assert!(recovered.items[0].reasons.is_empty());
    let empty = TlsStore::new();
    empty.replace_all_tls([("test/owner".into(), Arc::new(tls))].into());
    let rejected = inventory(&query, &empty.snapshot(), &native).unwrap();
    assert_eq!(rejected.items[0].state, "Rejected");
    assert!(rejected.items[0].last_update_rejected);
    assert_eq!(rejected.items[0].reasons, ["CertNotFound"]);
    assert!(rejected.items[0].certificate.is_none());
    assert!(rejected.items[0].resource_version.is_none());
}

#[test]
fn certificate_diagnostic_native_rejection_does_not_imply_retention() {
    let candidate = Candidate {
        namespace: "test",
        name: "site",
        uid: None,
        version: None,
        source: "Gateway",
        owner: ("test", "public"),
        listener: Some(Listener::Physical("https")),
        index: Some(0),
        retained_reason: None,
        rejection: Some("ServingCertificateSetRejected"),
        certificate: None,
    };
    let row = candidate.summarize(0);
    assert_eq!(row.state, "Rejected");
    assert!(row.last_update_rejected);
    assert_eq!(row.reasons, ["ServingCertificateSetRejected"]);
    assert!(row.resource_version.is_none());
}
