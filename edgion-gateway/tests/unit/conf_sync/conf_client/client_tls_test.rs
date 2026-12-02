use super::*;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};

impl ClientTls {
    pub(in crate::conf_sync::conf_client) async fn hold_refresh(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.refresh_lock.lock().await
    }
}

fn ca() -> CertifiedIssuer<'static, KeyPair> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap()
}

fn paths(dir: &tempfile::TempDir) -> ConfSyncTlsConfig {
    ConfSyncTlsConfig {
        name: None,
        cert: dir.path().join("cert").to_str().unwrap().into(),
        key: dir.path().join("key").to_str().unwrap().into(),
        ca: dir.path().join("ca").to_str().unwrap().into(),
        skip_tls: false,
    }
}

#[tokio::test]
async fn split_issuer_startup_is_usable_but_replacements_require_the_strict_leaf_selector() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let client_issuer = ca();
    let server_issuer = ca();
    let key = KeyPair::generate().unwrap();
    let params = CertificateParams::new(vec!["localhost".into()]).unwrap();
    let client_cert = params.signed_by(&key, &client_issuer).unwrap();
    std::fs::write(paths.cert_path(), client_cert.pem()).unwrap();
    std::fs::write(paths.key_path(), key.serialize_pem()).unwrap();
    // The trust file authenticates the server; the client presents a leaf
    // issued by a different CA that the server trusts.
    std::fs::write(paths.ca_path(), server_issuer.pem()).unwrap();
    let tls = ClientTls::load(&paths).await.unwrap();
    let original = tls.for_dial().await.unwrap();
    std::fs::remove_file(paths.cert_path()).unwrap();
    assert!(Arc::ptr_eq(&original, &tls.for_dial().await.unwrap()));

    let renewed = params.signed_by(&key, &server_issuer).unwrap().pem();
    let relabeled = renewed.replace("CERTIFICATE", "PUBLIC KEY");
    std::fs::write(paths.cert_path(), format!("{relabeled}{renewed}")).unwrap();
    assert!(tls.refresh().await.is_err());
    assert!(Arc::ptr_eq(&original, &tls.for_dial().await.unwrap()));
    std::fs::write(paths.cert_path(), renewed).unwrap();
    assert!(!Arc::ptr_eq(&original, &tls.for_dial().await.unwrap()));
}

#[tokio::test]
async fn expired_startup_certificate_cannot_be_offered_or_reused_as_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let issuer = ca();
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec!["localhost".into()]).unwrap();
    params.not_after = time::OffsetDateTime::now_utc() - time::Duration::days(1);
    let expired = params.signed_by(&key, &issuer).unwrap();
    std::fs::write(paths.cert_path(), expired.pem()).unwrap();
    std::fs::write(paths.key_path(), key.serialize_pem()).unwrap();
    std::fs::write(paths.ca_path(), issuer.pem()).unwrap();

    let tls = ClientTls::load(&paths).await.unwrap();
    assert!(tls.for_dial().await.is_err());
    std::fs::remove_file(paths.cert_path()).unwrap();
    assert!(tls.for_dial().await.is_err());
}
