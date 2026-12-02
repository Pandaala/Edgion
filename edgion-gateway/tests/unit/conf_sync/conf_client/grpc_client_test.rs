//! Unit tests for the small pure helpers in this module, plus the
//! `ConfigSyncClient::new` security-branch decisions. `new` uses
//! `connect_lazy`, so it builds a Channel without any network I/O; the
//! auto_ca fail-close / plaintext branches are reachable without a live
//! server. The streaming paths (`start_watch_*`) still need integration
//! coverage.
use super::build_grpc_uri;
use super::ConfigSyncClient;
use edgion_common::conf_sync::config::{ConfSyncSecurityConfig, ConfSyncTlsConfig};
use std::time::Duration;

/// A loopback address that is never dialed (connect_lazy defers the connect).
const DUMMY_ADDR: &str = "127.0.0.1:65000";

/// An explicit `skip_tls` section — the only supported plaintext config, and the
/// cheapest way to build a client without touching cert files.
fn skip_tls_security() -> ConfSyncSecurityConfig {
    ConfSyncSecurityConfig {
        certs: vec![ConfSyncTlsConfig {
            name: None,
            cert: String::new(),
            key: String::new(),
            ca: String::new(),
            skip_tls: true,
        }],
        ..Default::default()
    }
}

#[test]
fn rotation_decision_matrix() {
    use super::{rotate_decision, RotateDecision};
    // never delivered ⇒ rotate immediately (bootstrap / kill -9 at startup).
    assert_eq!(rotate_decision(false, 1, false), RotateDecision::RotateNow);
    // delivered before, first failure ⇒ dwell first (reload flap protection, spec §7.4 H2).
    assert_eq!(rotate_decision(true, 1, false), RotateDecision::Dwell);
    // delivered before, dwell already spent ⇒ rotate.
    assert_eq!(rotate_decision(true, 2, false), RotateDecision::RotateNow);
    // demoted leader actively closed its stream ⇒ rotate regardless of history.
    assert_eq!(rotate_decision(true, 1, true), RotateDecision::RotateNow);
}

#[tokio::test]
async fn committed_candidate_changes_generation_and_rejects_duplicate() {
    let client = ConfigSyncClient::new(
        vec!["127.0.0.1:1".into(), "127.0.0.1:2".into()],
        "t".into(),
        Duration::from_secs(1),
        &skip_tls_security(),
    )
    .await
    .unwrap();
    let old = client.channels.installed.load_full();
    let (index, revision) = {
        let mut rotation = client.channels.swap_lock.lock().await;
        rotation.begin_search(old.index);
        rotation.candidate()
    };
    let handle = old.client.clone();
    assert!(client
        .channels
        .commit(old.clone(), index, revision, handle.clone())
        .await
        .unwrap()
        .is_some());
    let new = client.channels.installed.load_full();
    assert_eq!(new.index, index);
    assert!(old.generation.is_cancelled());
    assert!(!new.generation.is_cancelled());
    assert_eq!(client.installed_cert_validity(), None);
    assert!(client
        .channels
        .commit(old, index, revision, handle)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        client.installed_cert_validity(),
        None,
        "plaintext channel publication cannot install TLS credentials"
    );
}

#[tokio::test]
async fn same_address_after_full_lap_still_recycles_generation() {
    let client = ConfigSyncClient::new(
        vec!["127.0.0.1:1".into(), "127.0.0.1:2".into()],
        "t".into(),
        Duration::from_secs(1),
        &skip_tls_security(),
    )
    .await
    .unwrap();
    let old = client.channels.installed.load_full();
    let (index, revision) = {
        let mut rotation = client.channels.swap_lock.lock().await;
        rotation.begin_search(old.index);
        rotation.note_failure();
        rotation.candidate()
    };
    assert_eq!(index, old.index);
    assert!(client
        .channels
        .commit(old.clone(), index, revision, old.client.clone())
        .await
        .unwrap()
        .is_some());
    assert!(old.generation.is_cancelled());
}

#[tokio::test]
async fn publication_finishes_after_caller_abort_and_notifies_last() {
    let client = ConfigSyncClient::new(
        vec!["127.0.0.1:1".into(), "127.0.0.1:2".into()],
        "t".into(),
        Duration::from_secs(1),
        &skip_tls_security(),
    )
    .await
    .unwrap();
    let old = client.channels.installed.load_full();
    let (index, revision) = {
        let mut rotator = client.channels.swap_lock.lock().await;
        rotator.begin_search(old.index);
        rotator.candidate()
    };
    let cache = client.config_client.publication_test_cache();
    let mut cache_guard = cache.grpc_client.write().await;
    *cache_guard = None;
    let manager = client.channels.clone();
    let expected = old.clone();
    let caller = tokio::spawn(async move {
        manager
            .commit(expected.clone(), index, revision, expected.client.clone())
            .await
    });
    // The publisher holds the swap lock while it waits for our cache lock.
    tokio::time::timeout(Duration::from_secs(2), async {
        while client.channels.swap_lock.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(client.channels.is_current(&old));
    assert_eq!(
        client.installed_cert_validity(),
        None,
        "pending cache publication must retain old expiry"
    );
    assert!(!old.generation.is_cancelled(), "notification must wait for every cache");
    caller.abort();
    assert!(matches!(caller.await, Err(error) if error.is_cancelled()));
    drop(cache_guard);
    tokio::time::timeout(Duration::from_secs(2), old.generation.cancelled())
        .await
        .unwrap();
    let installed = client.channels.installed.load_full();
    assert_eq!(installed.index, index);
    assert!(!installed.generation.is_cancelled());
    assert!(cache.grpc_client.read().await.is_some());
    assert_eq!(client.installed_cert_validity(), None);
}

#[tokio::test]
async fn local_tls_failure_does_not_skip_candidate_or_publish() {
    let dir = tempfile::tempdir().unwrap();
    let expires = time::OffsetDateTime::now_utc() - time::Duration::days(1);
    let security = file_tls(dir.path(), expires);
    let client = ConfigSyncClient::new(
        vec!["127.0.0.1:1".into(), "127.0.0.1:2".into()],
        "t".into(),
        Duration::from_secs(1),
        &security,
    )
    .await
    .unwrap();
    std::fs::remove_file(security.certs[0].key_path()).unwrap();
    let old = client.channels.installed.load_full();
    assert!(matches!(
        client
            .recover_step(old.clone(), super::ProbeMode::AddressListTraversal)
            .await
            .unwrap(),
        super::RecoveryOutcome::Retry { local: true, .. }
    ));
    let ticket = client.channels.swap_lock.lock().await.candidate();
    assert!(matches!(
        client
            .recover_step(old.clone(), super::ProbeMode::AddressListTraversal)
            .await
            .unwrap(),
        super::RecoveryOutcome::Retry { local: true, .. }
    ));
    assert_eq!(client.channels.swap_lock.lock().await.candidate(), ticket);
    assert!(client.channels.is_current(&old));
    assert!(!old.generation.is_cancelled());
}

#[tokio::test]
async fn timeout_waiting_for_local_credentials_keeps_remote_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let security = file_tls(dir.path(), time::OffsetDateTime::now_utc() + time::Duration::days(1));
    let client = ConfigSyncClient::new(
        vec!["127.0.0.1:1".into(), "127.0.0.1:2".into()],
        "t".into(),
        Duration::from_millis(50),
        &security,
    )
    .await
    .unwrap();
    let _pending = client.client_tls.as_ref().unwrap().hold_refresh().await;
    let old = client.channels.installed.load_full();
    let ticket = {
        let mut rotator = client.channels.swap_lock.lock().await;
        rotator.begin_search(old.index);
        rotator.candidate()
    };
    assert!(matches!(
        client
            .recover_step(old.clone(), super::ProbeMode::AddressListTraversal)
            .await
            .unwrap(),
        super::RecoveryOutcome::Retry { local: true, .. }
    ));
    assert_eq!(client.channels.swap_lock.lock().await.candidate(), ticket);
    assert!(!old.generation.is_cancelled());
}

#[tokio::test]
async fn malformed_uri_anywhere_fails_before_shuffle_selection() {
    for addresses in [
        vec![DUMMY_ADDR.into(), "[invalid".into()],
        vec!["[invalid".into(), DUMMY_ADDR.into()],
    ] {
        assert!(
            ConfigSyncClient::new(addresses, "t".into(), Duration::from_secs(1), &skip_tls_security())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn file_tls_rejects_invalid_name_in_address_list() {
    let dir = tempfile::tempdir().unwrap();
    let security = file_tls(dir.path(), time::OffsetDateTime::now_utc() + time::Duration::days(1));
    let addresses = vec![DUMMY_ADDR.into(), "bad..example:12151".into()];
    let Err(error) = ConfigSyncClient::new(addresses, "t".into(), Duration::from_secs(1), &security).await else {
        panic!("file-backed mTLS accepted an invalid Controller name");
    };
    assert_eq!(
        error.to_string(),
        "invalid conf_sync TLS server name in gateway.server_addrs[1]"
    );
}

#[tokio::test]
async fn startup_accepts_tls_dns_and_ip_endpoints() {
    let dir = tempfile::tempdir().unwrap();
    let security = file_tls(dir.path(), time::OffsetDateTime::now_utc() + time::Duration::days(1));
    for address in ["https://controller.example", "127.0.0.1:12151", "http://[::1]:12151"] {
        ConfigSyncClient::new(vec![address.into()], "t".into(), Duration::from_secs(1), &security)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn explicit_plaintext_accepts_uri_without_valid_tls_name() {
    ConfigSyncClient::new(
        vec!["bad..example:12151".into()],
        "t".into(),
        Duration::from_secs(1),
        &skip_tls_security(),
    )
    .await
    .unwrap();
}

fn file_tls(dir: &std::path::Path, expires: time::OffsetDateTime) -> ConfSyncSecurityConfig {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::from_ca_cert_pem(&ca.pem(), ca_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".into()]).unwrap();
    leaf.not_after = expires;
    let cert = leaf.signed_by(&key, &issuer).unwrap();
    let tls = ConfSyncTlsConfig {
        name: None,
        cert: dir.join("cert.pem").to_str().unwrap().into(),
        key: dir.join("key.pem").to_str().unwrap().into(),
        ca: dir.join("ca.pem").to_str().unwrap().into(),
        skip_tls: false,
    };
    std::fs::write(tls.cert_path(), cert.pem()).unwrap();
    std::fs::write(tls.key_path(), key.serialize_pem()).unwrap();
    std::fs::write(tls.ca_path(), ca.pem()).unwrap();
    ConfSyncSecurityConfig {
        certs: vec![tls],
        ..Default::default()
    }
}

#[tokio::test]
async fn cert_refresh_is_independent_of_pending_address_publication() {
    let dir = tempfile::tempdir().unwrap();
    let expires = time::OffsetDateTime::now_utc() + time::Duration::days(1);
    let security = file_tls(dir.path(), expires);
    let client = ConfigSyncClient::new(
        vec!["localhost:1".into(), "localhost:2".into()],
        "t".into(),
        Duration::from_secs(1),
        &security,
    )
    .await
    .unwrap();
    let old = client.channels.installed.load_full();
    let (index, revision) = {
        let mut rotator = client.channels.swap_lock.lock().await;
        rotator.begin_search(old.index);
        rotator.candidate()
    };
    let cache = client.config_client.publication_test_cache();
    let cache_guard = cache.grpc_client.write().await;
    let manager = client.channels.clone();
    let expected = old.clone();
    let commit = tokio::spawn(async move {
        manager
            .commit(expected.clone(), index, revision, expected.client.clone())
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while client.channels.swap_lock.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let renewed = expires + time::Duration::days(1);
    file_tls(dir.path(), renewed);
    tokio::time::timeout(Duration::from_secs(2), client.reload_client_tls())
        .await
        .unwrap()
        .unwrap();
    assert!(!old.generation.is_cancelled());
    assert_eq!(
        client.installed_cert_validity().unwrap().not_after,
        renewed.unix_timestamp()
    );
    drop(cache_guard);
    assert!(commit.await.unwrap().unwrap().is_some());
    let installed = client.channels.installed.load_full();
    assert_eq!(
        installed.index, index,
        "credential refresh must preserve the selected address"
    );
    assert_ne!(installed.address, old.address);
    assert!(old.generation.is_cancelled());
    assert!(!installed.generation.is_cancelled());
    assert_eq!(
        client.installed_cert_validity().unwrap().not_after,
        renewed.unix_timestamp()
    );
    assert!(client
        .channels
        .commit(old.clone(), index, revision, old.client.clone())
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn auto_ca_with_omitted_tls_fails_closed_not_plaintext() {
    // auto_ca=true means "always mTLS". An omitted TLS block is a misconfig,
    // so `new` must refuse rather than silently downgrade to plaintext.
    let security = ConfSyncSecurityConfig {
        auto_ca: true,
        ..Default::default()
    };
    // ConfigSyncClient is not Debug, so avoid expect_err (needs Debug on the Ok type).
    let Err(err) = ConfigSyncClient::new(
        vec![DUMMY_ADDR.to_string()],
        "test".to_string(),
        Duration::from_secs(1),
        &security,
    )
    .await
    else {
        panic!("auto_ca + omitted TLS must fail closed");
    };
    let msg = format!("{err:?}");
    assert!(
        msg.contains("auto_ca"),
        "error must explain the auto_ca contract, got: {msg}"
    );
}

#[tokio::test]
async fn omitted_security_fails_closed_instead_of_plaintext() {
    // Fail-close (2026-07-14): an omitted `conf_sync_security` no longer connects in
    // plaintext — it refuses to start. `skip_tls: true` is the only plaintext path.
    let security = ConfSyncSecurityConfig::default();
    let Err(err) = ConfigSyncClient::new(
        vec![DUMMY_ADDR.to_string()],
        "test".to_string(),
        Duration::from_secs(1),
        &security,
    )
    .await
    else {
        panic!("omitted conf_sync_security must fail closed, not connect in plaintext");
    };
    let msg = format!("{err:?}");
    for needle in ["skip_tls", "auto_ca", "Secrets"] {
        assert!(msg.contains(needle), "error must mention {needle:?}, got: {msg}");
    }
}

#[tokio::test]
async fn skip_tls_without_auto_ca_still_connects_plaintext() {
    // The explicit escape hatch is untouched: skip_tls still yields a usable client.
    let security = skip_tls_security();
    let client = ConfigSyncClient::new(
        vec![DUMMY_ADDR.to_string()],
        "test".to_string(),
        Duration::from_secs(1),
        &security,
    )
    .await;
    assert!(
        client.is_ok(),
        "skip_tls must remain the explicit plaintext escape hatch"
    );
}

#[tokio::test]
async fn auto_ca_with_skip_tls_is_allowed_escape_hatch() {
    // skip_tls is the explicit emergency bypass; it overrides auto_ca (with a
    // loud WARN at runtime) and must NOT bail. No cert files are read.
    let security = ConfSyncSecurityConfig {
        auto_ca: true,
        certs: vec![ConfSyncTlsConfig {
            name: None,
            cert: String::new(),
            key: String::new(),
            ca: String::new(),
            skip_tls: true,
        }],
        ..Default::default()
    };
    let client = ConfigSyncClient::new(
        vec![DUMMY_ADDR.to_string()],
        "test".to_string(),
        Duration::from_secs(1),
        &security,
    )
    .await;
    assert!(
        client.is_ok(),
        "skip_tls must remain a usable escape hatch under auto_ca"
    );
}

#[test]
fn plain_addr_without_tls_uses_http_scheme() {
    assert_eq!(build_grpc_uri("controller:9443", false), "http://controller:9443");
}

#[test]
fn plain_addr_with_tls_uses_https_scheme() {
    assert_eq!(build_grpc_uri("controller:9443", true), "https://controller:9443");
}

#[test]
fn http_prefix_stripped_then_https_applied_when_tls_enabled() {
    // Operator may configure `http://...`; when TLS is on we still emit `https://`.
    assert_eq!(
        build_grpc_uri("http://controller:9443", true),
        "https://controller:9443"
    );
}

#[test]
fn https_prefix_stripped_then_http_applied_when_tls_disabled() {
    // Symmetric: a stale `https://` prefix must not survive when TLS is off.
    assert_eq!(
        build_grpc_uri("https://controller:9443", false),
        "http://controller:9443"
    );
}

#[test]
fn ipv4_with_port_round_trips() {
    assert_eq!(build_grpc_uri("127.0.0.1:9443", false), "http://127.0.0.1:9443");
    assert_eq!(build_grpc_uri("127.0.0.1:9443", true), "https://127.0.0.1:9443");
}

#[test]
fn matching_existing_scheme_is_idempotent() {
    // Same scheme requested → unchanged URI.
    assert_eq!(
        build_grpc_uri("https://controller:9443", true),
        "https://controller:9443"
    );
    assert_eq!(
        build_grpc_uri("http://controller:9443", false),
        "http://controller:9443"
    );
}
