use super::{
    client, fixture_command, fixture_output, init_crypto, parse_masters, slot_owner, topology_compose, TOPOLOGY_LOCK,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use serde_json::{json, Value};
use std::time::Duration;

struct TlsFixture {
    remote: String,
    policy: Value,
}

fn stop_sentinel() -> bool {
    !fixture_output(16429, &["PING"]).status.success()
        || fixture_output(16429, &["SHUTDOWN", "NOSAVE"]).status.success()
}

impl Drop for TlsFixture {
    fn drop(&mut self) {
        // The topology runner also destroys the container, but individual tests
        // can be repeated against a running fixture after a failed assertion.
        let mut failed = !stop_sentinel();
        for port in std::iter::once(16420).chain(16400..=16405) {
            failed |= !fixture_output(
                port,
                &[
                    "CONFIG",
                    "SET",
                    "tls-port",
                    "0",
                    "tls-cert-file",
                    "",
                    "tls-key-file",
                    "",
                    "tls-ca-cert-file",
                    "",
                ],
            )
            .status
            .success();
        }
        failed |= !topology_compose()
            .args(["exec", "-T", "redis-topologies", "rm", "-r", &self.remote])
            .status()
            .is_ok_and(|status| status.success());
        if failed && !std::thread::panicking() {
            panic!("failed to reset Redis TLS fixture");
        }
    }
}

fn private_ca() -> CertifiedIssuer<'static, KeyPair> {
    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, "Redis test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap()
}

/// Deliver only the public CA and server key pair to the disposable fixture.
/// Keep the private CA key and Gateway client identity on the test side.
fn install_certificates() -> TlsFixture {
    let ca = private_ca();
    let node_key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".into()]).unwrap();
    let client_key = KeyPair::generate().unwrap();
    let client_cert = leaf.signed_by(&client_key, &ca).unwrap();
    let dir = tempfile::Builder::new().prefix("redis-hostname-").tempdir().unwrap();
    let node_cert = leaf.signed_by(&node_key, &ca).unwrap();
    let ip_cert = CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into()])
        .unwrap()
        .signed_by(&node_key, &ca)
        .unwrap();
    leaf.not_after = rcgen::date_time_ymd(2001, 1, 1);
    for (name, pem) in [
        ("ca.crt", ca.pem()),
        ("node.key", node_key.serialize_pem()),
        ("node.crt", node_cert.pem()),
        ("node-ip.crt", ip_cert.pem()),
        ("expired.crt", leaf.signed_by(&node_key, &ca).unwrap().pem()),
    ] {
        std::fs::write(dir.path().join(name), pem).unwrap();
    }
    let remote = format!("/tmp/{}", dir.path().file_name().unwrap().to_str().unwrap());
    std::fs::write(
        dir.path().join("sentinel.conf"),
        format!(
            "\
port 16429
tls-port 16521
bind 0.0.0.0
protected-mode no
tls-replication yes
tls-cert-file {remote}/node.crt
tls-key-file {remote}/node.key
tls-ca-cert-file {remote}/ca.crt
sentinel monitor tls-primary 127.0.0.1 16520 1
"
        ),
    )
    .unwrap();
    assert!(topology_compose()
        .arg("cp")
        .arg(dir.path())
        .arg("redis-topologies:/tmp/")
        .status()
        .unwrap()
        .success());
    let tls = json!({"enabled":true,
        "validation":{"caCertificateRefs":[{"kind":"Secret","name":"ca"}]},
        "resolvedCaCertificates":[{"metadata":{"name":"ca","namespace":"test"},
            "data":{"ca.crt":STANDARD.encode(ca.pem())}}],
        "clientCertificateRef":{"name":"client"},
        "resolvedClientCertificate":{"metadata":{"name":"client","namespace":"test"},
            "data":{"tls.crt":STANDARD.encode(client_cert.pem()),"tls.key":STANDARD.encode(client_key.serialize_pem())}}
    });

    TlsFixture { remote, policy: tls }
}

fn enable_tls(remote: &str, admin_port: u16, tls_port: u16, certificate: &str) {
    fixture_command(
        admin_port,
        &[
            "CONFIG",
            "SET",
            "tls-ca-cert-file",
            &format!("{remote}/ca.crt"),
            "tls-cert-file",
            &format!("{remote}/{certificate}"),
            "tls-key-file",
            &format!("{remote}/node.key"),
            "tls-auth-clients",
            "yes",
            "tls-port",
            &tls_port.to_string(),
        ],
    );
}

async fn check_direct_peer(remote: &str, tls: &Value) {
    enable_tls(remote, 16420, 16520, "node.crt");
    let mut direct = json!({"endpoints":["localhost:16520"], "pool":{"size":1}, "tls":tls});
    let accepted = client(direct.clone());
    accepted.init_for_test().await.unwrap();
    accepted.shutdown().await.unwrap();
    // Same endpoint, same CA and same client certificate. Only the dialed name changes.
    direct["endpoints"] = json!(["127.0.0.1:16520"]);
    for verify in [None, Some(true)] {
        if let Some(verify) = verify {
            direct["tlsVerifyHostname"] = json!(verify);
        }
        assert_eq!(
            client(direct.clone()).init_for_test().await.unwrap_err().to_string(),
            "Redis TLS verification failed"
        );
    }
    direct["tlsVerifyHostname"] = json!(false);
    let relaxed = client(direct.clone());
    relaxed.init_for_test().await.unwrap();
    relaxed.shutdown().await.unwrap();
    let mut wrong_ca = direct.clone();
    wrong_ca["tls"]["resolvedCaCertificates"][0]["data"]["ca.crt"] = json!(STANDARD.encode(private_ca().pem()));
    assert_eq!(
        client(wrong_ca).init_for_test().await.unwrap_err().to_string(),
        "Redis TLS verification failed"
    );
    let mut anonymous = direct.clone();
    let policy = anonymous["tls"].as_object_mut().unwrap();
    policy.remove("clientCertificateRef");
    policy.remove("resolvedClientCertificate");
    assert!(client(anonymous).init_for_test().await.is_err());

    fixture_command(
        16420,
        &["CONFIG", "SET", "tls-cert-file", &format!("{remote}/expired.crt")],
    );
    assert_eq!(
        client(direct).init_for_test().await.unwrap_err().to_string(),
        "Redis TLS verification failed"
    );
    fixture_command(
        16420,
        &["CONFIG", "SET", "tls-cert-file", &format!("{remote}/node.crt")],
    );
}

async fn check_sentinel_discovery(remote: &str, tls: &Value) {
    assert!(stop_sentinel(), "could not stop the previous fixture Sentinel");
    assert!(topology_compose()
        .args([
            "exec",
            "-T",
            "redis-topologies",
            "redis-server",
            &format!("{remote}/sentinel.conf"),
            "--sentinel",
            "--daemonize",
            "yes"
        ])
        .status()
        .unwrap()
        .success());
    let mut config = json!({"tls":tls, "pool":{"size":1},
        "topology":{"mode":"sentinel","sentinel":{"masterName":"tls-primary","sentinels":["localhost:16521"]}}});
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let reply = fixture_output(16429, &["SENTINEL", "GET-MASTER-ADDR-BY-NAME", "tls-primary"]);
        if reply.status.success() && String::from_utf8_lossy(&reply.stdout).trim() == "127.0.0.1\n16520" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "TLS Sentinel did not become ready"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        client(config.clone()).init_for_test().await.unwrap_err().to_string(),
        "Redis TLS verification failed"
    );
    config["tlsVerifyHostname"] = json!(false);
    let sentinel = client(config);
    sentinel.init_for_test().await.unwrap();
    sentinel.shutdown().await.unwrap();
}

async fn check_cluster_redirect(remote: &str, tls: &Value) {
    let key = format!("hostname-check:{}", std::process::id());
    let slot: u16 = fixture_command(16400, &["CLUSTER", "KEYSLOT", &key])
        .trim()
        .parse()
        .unwrap();
    let nodes = fixture_command(16400, &["CLUSTER", "NODES"]);
    let (source, source_id) = slot_owner(&nodes, slot).unwrap();
    let mut others = parse_masters(&nodes).into_iter().filter(|(port, _)| *port != source);
    let (destination, destination_id) = others.next().unwrap();
    let (seed, _) = others.next().unwrap();
    // Only the importer lacks the IP SAN used by discovery and redirects.
    for port in 16400..=16405 {
        let certificate = if port == destination { "node.crt" } else { "node-ip.crt" };
        enable_tls(remote, port, port + 100, certificate);
    }
    // A CONFIG SET changes the local port immediately; peers learn the TLS
    // ports through gossip. Wait for the seed to advertise all TLS owners.
    let tls_cli = [
        "--tls",
        "--cacert",
        &format!("{remote}/ca.crt"),
        "--cert",
        &format!("{remote}/node.crt"),
        "--key",
        &format!("{remote}/node.key"),
    ];
    let slots = [tls_cli.as_slice(), &["--json", "CLUSTER", "SLOTS"]].concat();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let reply = fixture_command(seed + 100, &slots);
        let rows: Vec<Value> = serde_json::from_str(&reply).unwrap();
        if !rows.is_empty()
            && rows
                .iter()
                .all(|row| row[2][1].as_u64().is_some_and(|p| (16500..=16505).contains(&p)))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "TLS slot map did not converge: {reply}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Discover the slot owner through a different seed, then force a real ASK
    // requiring a new direct TLS connection to the IP-announced importer.
    let mut config = json!({"endpoints":[format!("localhost:{}", seed + 100)],
        "tls":tls, "topology":{"mode":"cluster"}});
    let strict = client(config.clone());
    strict.init_for_test().await.unwrap();
    assert_eq!(strict.get(&key).await.unwrap(), None);
    assert!(strict.ping_all_members().await.is_err());
    config["tlsVerifyHostname"] = json!(false);
    let mut wrong_ca = config.clone();
    wrong_ca["tls"]["resolvedCaCertificates"][0]["data"]["ca.crt"] = json!(STANDARD.encode(private_ca().pem()));
    assert!(client(wrong_ca).init_for_test().await.is_err());
    let cluster = client(config);
    cluster.init_for_test().await.unwrap();
    cluster.ping_all_members().await.unwrap();
    let _restore = super::MigratingSlot {
        source,
        importing: destination,
        slot: slot.to_string(),
        keys: &[&key],
    };
    fixture_command(
        destination,
        &["CLUSTER", "SETSLOT", &slot.to_string(), "IMPORTING", &source_id],
    );
    fixture_command(
        source,
        &["CLUSTER", "SETSLOT", &slot.to_string(), "MIGRATING", &destination_id],
    );
    let expected = format!("ASK {slot} 127.0.0.1:{}", destination + 100);
    let get = [tls_cli.as_slice(), &["GET", &key]].concat();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let reply = super::fixture_text(&fixture_output(source + 100, &get));
        if reply.trim_end().ends_with(&expected) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected {expected}, got {reply}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(strict.get(&key).await.unwrap_err().to_string(), "Redis I/O failed");
    strict.shutdown().await.unwrap();
    cluster.set(&key, "redirected", None).await.unwrap();
    assert_eq!(cluster.get(&key).await.unwrap().as_deref(), Some("redirected"));
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires docker-compose.topologies.yaml"]
async fn hostname_opt_out_preserves_trust_and_client_auth_across_topologies() {
    let _serial = TOPOLOGY_LOCK.lock().await;
    init_crypto();
    let fixture = install_certificates();
    check_direct_peer(&fixture.remote, &fixture.policy).await;
    check_sentinel_discovery(&fixture.remote, &fixture.policy).await;
    check_cluster_redirect(&fixture.remote, &fixture.policy).await;
}
