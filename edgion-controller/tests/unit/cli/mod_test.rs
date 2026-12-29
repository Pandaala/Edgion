use super::*;

#[tokio::test(start_paused = true)]
async fn lifecycle_failure_requests_shutdown_and_waits_for_drain() {
    // The deadman is process-global and sticky. Exercise its real failure path in isolation.
    const CHILD: &str = "EDGION_TEST_CLI_LIFECYCLE_FAILURE";
    const VERIFIED: &str = "verified lifecycle-triggered service drain";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::tests::lifecycle_failure_requests_shutdown_and_waits_for_drain",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains(VERIFIED), "{output:?}");
        return;
    }

    let host = ShutdownHandle::new();
    let mut stop = host.signal();
    let mut drained = false;
    let services = async {
        stop.wait().await;
        assert!(stop.is_shutdown());
        tokio::task::yield_now().await;
        drained = true;
        Ok(())
    };
    let lifecycle = tokio::spawn(async { anyhow::bail!("recovery exhausted") });
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        supervise_controller(lifecycle, services, host.clone()),
    )
    .await
    .expect("lifecycle failure must wake the waiting service");
    assert!(host.is_shutdown());
    assert!(drained);
    assert_eq!(result.unwrap_err().to_string(), "recovery exhausted");
    println!("{VERIFIED}");
}

#[tokio::test]
async fn terminal_lifecycle_error_survives_concurrent_shutdown_and_drain() {
    let shutdown = ShutdownHandle::new();
    let lifecycle = tokio::spawn(async { anyhow::bail!("terminal lifecycle error") });
    while !lifecycle.is_finished() {
        tokio::task::yield_now().await;
    }
    shutdown.shutdown();
    let mut signal = shutdown.signal();
    let mut drained = false;
    let services = async {
        signal.wait().await;
        drained = true;
        Ok(())
    };
    let error = supervise_controller(lifecycle, services, shutdown).await.unwrap_err();
    assert!(drained);
    assert_eq!(error.to_string(), "terminal lifecycle error");
}

#[tokio::test]
async fn service_start_error_returns_while_lifecycle_is_pending() {
    let lifecycle = tokio::spawn(std::future::pending());
    let services = async { anyhow::bail!("bind failed") };
    let error = supervise_controller(lifecycle, services, ShutdownHandle::new())
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "bind failed");
}

fn security(yaml: &str) -> ConfSyncSecurityConfig {
    edgion_resources::yaml::from_str(yaml).unwrap()
}

fn prepare_without_rotation(config: &ConfSyncSecurityConfig) -> Result<ConfSyncTransport> {
    ConfSyncTransport::prepare(config, |_, _, _| panic!("unexpected rotation initialization"))
}

#[tokio::test]
async fn selected_plaintext_skips_ca_and_identity_even_with_invalid_rotation() {
    for auto_ca in [false, true] {
        let config = security(&format!(
            "auto_ca: {auto_ca}\nactive: emergency\ncerts:\n  - name: emergency\n    skip_tls: true\nrotation:\n  policy: scheduled\n  schedule: invalid-cron\n"
        ));
        let transport = prepare_without_rotation(&config).unwrap();
        assert!(matches!(transport, ConfSyncTransport::Plaintext));
        assert!(transport
            .build_identity(CancellationToken::new())
            .await
            .unwrap()
            .is_none());
    }
}

#[tokio::test]
async fn plaintext_never_reads_authored_certificate_paths() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing.pem").display().to_string();
    let mut config = security("auto_ca: true\ncerts:\n  - skip_tls: true\n");
    config.certs[0].cert = missing.clone();
    config.certs[0].key = missing.clone();
    config.certs[0].ca = missing;
    assert!(prepare_without_rotation(&config)
        .unwrap()
        .build_identity(CancellationToken::new())
        .await
        .unwrap()
        .is_none());
}

#[test]
fn bare_auto_ca_initializes_the_parameters_carried_to_provisioning() {
    let config = security("auto_ca: true\nrotation:\n  policy: manual\n");
    let mut initialized = Vec::new();
    let transport = ConfSyncTransport::prepare(&config, |ns, sans, rotation| {
        initialized.push((ns, sans, serde_json::to_value(rotation).unwrap()));
    })
    .unwrap();
    let ConfSyncTransport::AutoCa {
        namespace,
        sans,
        rotation,
    } = transport
    else {
        panic!("bare auto-CA must provision an identity");
    };
    assert_eq!(
        initialized,
        vec![(namespace.clone(), sans.clone(), serde_json::to_value(rotation).unwrap())]
    );
    assert_eq!(sans, crate::services::conf_sync_ca::server_sans_for(&namespace));
}

#[test]
fn inactive_bypass_never_disables_selected_tls_or_auto_ca() {
    for auto_ca in [false, true] {
        let config = security(&format!(
            "auto_ca: {auto_ca}\nactive: primary\ncerts:\n  - name: emergency\n    skip_tls: true\n  - name: primary\n    cert: primary.crt\n    key: primary.key\n    ca: root.crt\n"
        ));
        let mut initialized = 0;
        let transport = ConfSyncTransport::prepare(&config, |_, _, _| initialized += 1).unwrap();
        assert_eq!(initialized, usize::from(auto_ca));
        if auto_ca {
            assert!(matches!(transport, ConfSyncTransport::AutoCa { .. }));
        } else {
            let ConfSyncTransport::FileTls(tls) = transport else {
                panic!("selected file TLS must be retained")
            };
            assert_eq!(tls.name.as_deref(), Some("primary"));
            assert_eq!(tls.cert, "primary.crt");
        }
    }
}

#[test]
fn invalid_selection_and_rotation_fail_before_initialization() {
    for yaml in [
        "{}",
        "auto_ca: true\nactive: missing",
        "auto_ca: true\nactive: missing\ncerts:\n  - name: emergency\n    skip_tls: true",
        "auto_ca: true\ncerts:\n  - name: first\n    skip_tls: true\n  - name: second\n    skip_tls: true",
        "auto_ca: true\ncerts:\n  - name: duplicate\n    skip_tls: true\n  - name: duplicate\n    skip_tls: true",
        "auto_ca: true\ncerts:\n  - name: primary",
        "auto_ca: true\nrotation:\n  policy: scheduled\n  schedule: invalid-cron",
    ] {
        assert!(
            prepare_without_rotation(&security(yaml)).is_err(),
            "accepted invalid config: {yaml}"
        );
    }
}

#[tokio::test]
async fn file_tls_missing_material_fails_without_plaintext_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing.pem").display().to_string();
    let mut config = security("certs:\n  - cert: unused\n    key: unused\n    ca: unused\nrotation:\n  policy: scheduled\n  schedule: invalid-cron\n");
    config.certs[0].cert = missing.clone();
    config.certs[0].key = missing.clone();
    config.certs[0].ca = missing;
    let transport = prepare_without_rotation(&config).unwrap();
    assert!(matches!(transport, ConfSyncTransport::FileTls(_)));
    assert!(transport.build_identity(CancellationToken::new()).await.is_err());
}
