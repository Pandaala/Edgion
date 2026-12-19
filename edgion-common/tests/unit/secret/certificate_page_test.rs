use super::*;
use k8s_openapi::ByteString;
use rcgen::{CertificateParams, KeyPair};
use std::collections::BTreeMap;

fn fixture(name: &str) -> Secret {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new((0..35).map(|i| format!("{i}.example.com")).collect::<Vec<_>>()).unwrap();
    params.serial_number = Some(42u64.into());
    let cert = params.self_signed(&key).unwrap();
    let mut s = Secret::default();
    s.metadata.name = Some(name.into());
    s.metadata.namespace = Some("tenant".into());
    s.metadata.resource_version = Some("rv-1".into());
    s.metadata.uid = Some("uid-1".into());
    s.type_ = Some("Opaque".into());
    s.data = Some(BTreeMap::from([
        (CERT.into(), ByteString(cert.pem().into_bytes())),
        (KEY.into(), ByteString(key.serialize_pem().into_bytes())),
        ("password".into(), ByteString(b"never-return".to_vec())),
    ]));
    s
}

#[test]
fn summaries_are_bounded_and_never_include_material() {
    let s = fixture("one");
    let store = SecretStore::new();
    store.replace_all([("tenant/one".into(), s)].into());
    let query = CertificateQuery::default()
        .for_path(Some(("tenant".into(), "one".into())))
        .unwrap();
    let page = store.certificate_page(&query, 1_800_000_000).unwrap();
    let row = &page.items[0];
    assert_eq!(row.uid.as_deref(), Some("uid-1"));
    assert_eq!(row.resource_version.as_deref(), Some("rv-1"));
    assert_eq!(row.key_matches_certificate, Some(true));
    let info = row.certificate.as_ref().unwrap();
    assert_eq!(info.dns_names.len(), 32);
    assert!(info.dns_names_truncated);
    assert_eq!(info.serial_number, "2a");
    assert_eq!(info.time_status, "Valid");
    assert_eq!(info.key_algorithm, "ECDSA");
    let encoded = serde_json::to_string(&page).unwrap();
    for forbidden in [
        "PRIVATE KEY",
        "BEGIN CERTIFICATE",
        "password",
        "never-return",
        "tls.key",
    ] {
        assert!(!encoded.contains(forbidden));
    }
    for (now, status) in [(i32::MIN as i64, "NotYetValid"), (300_000_000_000, "Expired")] {
        let page = store.certificate_page(&query, now).unwrap();
        assert_eq!(page.items[0].certificate.as_ref().unwrap().time_status, status);
    }
}

#[test]
fn pages_filter_sort_and_handle_updates_without_reusing_old_metadata() {
    let store = SecretStore::new();
    let mut a = fixture("a");
    let b = fixture("b");
    a.data
        .as_mut()
        .unwrap()
        .insert(KEY.into(), b.data.as_ref().unwrap()[KEY].clone());
    let mut other = b.clone();
    other.metadata.name = Some("other".into());
    other.data = None;
    store.replace_all(
        [
            ("tenant/a".into(), a.clone()),
            ("tenant/b".into(), b),
            ("tenant/other".into(), other),
        ]
        .into(),
    );
    let mut q = CertificateQuery {
        limit: Some(1),
        ..Default::default()
    };
    let first = store.certificate_page(&q, 0).unwrap();
    assert_eq!(first.next_offset, Some(1));
    assert_eq!(first.items[0].name, "a");
    assert_eq!(first.items[0].key_matches_certificate, Some(false));
    assert_eq!(first.items[0].reasons, ["KeyMismatch"]);
    q.offset = first.next_offset;
    let second = store.certificate_page(&q, 0).unwrap();
    assert_eq!(second.items[0].name, "b");
    assert_eq!(second.next_offset, None);
    a.metadata.resource_version = Some("rv-2".into());
    a.type_ = Some("kubernetes.io/tls".into());
    a.data = None;
    store.update([("tenant/a".into(), a)].into(), &Default::default());
    let row = store
        .certificate_page(&CertificateQuery::default(), 0)
        .unwrap()
        .items
        .remove(0);
    assert_eq!(row.resource_version.as_deref(), Some("rv-2"));
    assert_eq!(row.reasons, ["MissingCertificate", "MissingPrivateKey"]);
    assert!(row.certificate.is_none());
    q.namespace = Some("elsewhere".into());
    q.offset = None;
    assert!(store.certificate_page(&q, 0).unwrap().items.is_empty());
}

#[test]
fn certificate_invalid_key_and_budget_have_fixed_outcomes() {
    let mut s = fixture("one");
    s.data
        .as_mut()
        .unwrap()
        .insert(KEY.into(), ByteString(b"invalid-private-marker".to_vec()));
    let row = Material::copy(&s, &mut 100_000).unwrap().summarize(0);
    assert_eq!(row.reasons, ["InvalidPrivateKey"]);
    assert!(row.certificate.is_some());
    assert!(row.key_matches_certificate.is_none());
    assert!(Material::copy(&s, &mut 1).is_none());
    s.data.as_mut().unwrap().insert(CERT.into(), ByteString(vec![1, 2, 3]));
    assert_eq!(
        Material::copy(&s, &mut 100_000).unwrap().summarize(0).reasons,
        ["InvalidCertificate"]
    );
}

#[test]
fn bare_default_alias_and_conflicts_are_visible_on_both_routes() {
    let store = SecretStore::new();
    let mut bare = fixture("site");
    bare.metadata.namespace = None;
    store.replace_all([("site".into(), bare.clone())].into());
    let list = CertificateQuery {
        namespace: Some("default".into()),
        ..Default::default()
    };
    let get = CertificateQuery {
        name: Some("site".into()),
        ..list.clone()
    };
    for q in [&list, &get] {
        let page = store.certificate_page(q, 0).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].namespace, "default");
        assert!(page.items[0].reasons.is_empty());
    }
    bare.metadata.namespace = Some("default".into());
    store.update([("default/site".into(), bare)].into(), &Default::default());
    for q in [&list, &get] {
        let page = store.certificate_page(q, 0).unwrap();
        assert_eq!(page.items.len(), 2);
        assert!(page.items.iter().all(|r| r.reasons == ["AmbiguousSecretIdentity"]));
    }
}

#[test]
fn filtered_inventory_is_pageable_to_the_last_offset_or_rejected_up_front() {
    let store = SecretStore::new();
    let mut secret = Secret {
        type_: Some("kubernetes.io/tls".into()),
        ..Default::default()
    };
    secret.metadata.namespace = Some("tenant".into());
    secret.metadata.name = Some("test".into());
    secret.metadata.uid = Some("x".repeat(513));
    assert!(Material::copy(&secret, &mut 100).is_none());
    secret.metadata.uid = None;
    store.replace_all(
        (0..MAX_CERTIFICATE_ROWS)
            .map(|i| {
                secret.metadata.name = Some(i.to_string());
                (format!("tenant/{i}"), secret.clone())
            })
            .collect(),
    );
    let q = CertificateQuery {
        offset: Some(MAX_CERTIFICATE_ROWS - 1),
        limit: Some(1),
        ..Default::default()
    };
    let page = store.certificate_page(&q, 0).unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(page.next_offset.is_none());
    secret.metadata.name = Some("extra".into());
    store.update([("tenant/extra".into(), secret)].into(), &Default::default());
    assert!(store.certificate_page(&CertificateQuery::default(), 0).is_none());
    assert!(store
        .certificate_page(
            &CertificateQuery {
                namespace: Some("tenant".into()),
                name: Some("extra".into()),
                ..Default::default()
            },
            0
        )
        .is_some());
}
