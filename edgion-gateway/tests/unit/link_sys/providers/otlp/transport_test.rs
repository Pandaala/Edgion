use super::*;
use edgion_resources::resources::common::TlsConfig;
use edgion_resources::resources::link_sys::otlp::OtlpClientConfig;

fn prepare(config: &OtlpClientConfig, resolver: ResolverSpec) -> Result<Arc<PreparedTransport>, &'static str> {
    let owner = serde_json::from_value(serde_json::json!({"metadata":{"name":"otlp","namespace":"test"},
        "spec":{"type":"otlp","config":config}}))
    .unwrap();
    let input = PreparedOtlpTls::with_snapshot(
        Arc::new(owner),
        Arc::new(edgion_common::link_sys_core::outbound_tls::GlobalOutboundTlsSnapshot::from_configs([])),
    )
    .map_err(|_| "invalid_config")?;
    PreparedTransport::prepare(Arc::new(input), resolver)
}

use edgion_resources::resources::common::outbound_tls::OutboundTlsValidation;
use edgion_resources::resources::common::{OutboundTlsLocal, SecretObjectReference, SecretSlot};
use edgion_resources::resources::link_sys::otlp::OtlpAuth;
use k8s_openapi::{api::core::v1::Secret, ByteString};

fn config() -> OtlpClientConfig {
    OtlpClientConfig {
        endpoint: "https://collector.example.test:4317".into(),
        timeout_ms: 1000,
        max_queue_records: 2048,
        max_export_batch_size: 512,
        scheduled_delay: "1s".into(),
        auth: None,
        tls: None,
    }
}

#[test]
fn preparation_carries_validated_batch_settings() {
    let mut config = config();
    config.max_queue_records = 16;
    config.max_export_batch_size = 4;
    config.scheduled_delay = "250ms".into();
    let transport = prepare(&config, ResolverSpec::System).unwrap();
    assert_eq!(transport.max_queue_records, 16);
    assert_eq!(transport.max_export_batch_size, 4);
    assert_eq!(transport.scheduled_delay, Duration::from_millis(250));
    config.max_queue_records = 3;
    assert!(matches!(prepare(&config, ResolverSpec::System), Err("invalid_config")));
}

#[test]
fn auth_unresolved_invalid_and_resolved_are_distinct_safe_states() {
    let mut config = config();
    config.auth = Some(OtlpAuth {
        slot: SecretSlot {
            secret_ref: SecretObjectReference {
                name: "auth".into(),
                namespace: None,
                group: None,
                kind: None,
            },
            secret: None,
        },
    });
    assert!(matches!(prepare(&config, ResolverSpec::System), Err("unresolved_auth")));
    config.auth.as_mut().unwrap().slot.secret = Some(Secret {
        metadata: kube::api::ObjectMeta {
            name: Some("auth".into()),
            namespace: Some("test".into()),
            ..Default::default()
        },
        data: Some([(String::from("bearerToken"), ByteString(b"wrong value".to_vec()))].into()),
        ..Default::default()
    });
    assert!(matches!(prepare(&config, ResolverSpec::System), Err("invalid_auth")));
    config
        .auth
        .as_mut()
        .unwrap()
        .slot
        .secret
        .as_mut()
        .unwrap()
        .data
        .as_mut()
        .unwrap()
        .insert("bearerToken".into(), ByteString(b"valid-token".to_vec()));
    let prepared = prepare(&config, ResolverSpec::System).unwrap();
    assert_eq!(prepared.metadata.get("authorization").unwrap(), "Bearer valid-token");
    assert!(prepared.metadata.get("authorization").unwrap().is_sensitive());
}

#[test]
fn inactive_tls_is_inert_and_unsupported_effective_identity_fails() {
    let mut config = config();
    config.tls = Some(TlsConfig {
        enabled: false,
        outbound: OutboundTlsLocal {
            verify: Some(false),
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(prepare(&config, ResolverSpec::System).is_ok());
    config.tls.as_mut().unwrap().enabled = true;
    assert!(matches!(prepare(&config, ResolverSpec::System), Err("invalid_config")));
    config.tls.as_mut().unwrap().outbound = OutboundTlsLocal {
        validation: Some(OutboundTlsValidation {
            hostname: Some("override.example.test".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(prepare(&config, ResolverSpec::System).is_err());
}

impl PreparedTransport {
    pub(in crate::link_sys::providers::otlp) fn assert_retained_input(
        &self,
        input: &Arc<PreparedOtlpTls>,
        actual: &edgion_resources::LinkSys,
    ) {
        assert!(Arc::ptr_eq(&self._input, input));
        assert!(std::ptr::eq(self._input.owner(), actual));
        assert_eq!(self.host.as_ref(), input.endpoint().host);
        assert_eq!(self.port, input.endpoint().port);
        let reconnect = self.endpoint.clone();
        drop(reconnect);
        assert!(Arc::ptr_eq(&self._input, input));
    }
}

#[test]
fn transport_checks_auth_metadata_and_keeps_captured_authorization_generation() {
    let mut config = config();
    config.auth = Some(serde_json::from_value(serde_json::json!({
        "secretRef":{"name":"auth"},"secret":{"metadata":{"name":"auth","namespace":"test"},"data":{"bearerToken":"c3RhYmxlLXRva2Vu"}}
    })).unwrap());
    let captured = prepare(&config, ResolverSpec::System).unwrap();
    assert_eq!(captured.metadata.get("authorization").unwrap(), "Bearer stable-token");
    assert!(captured.metadata.get("authorization").unwrap().is_sensitive());
    for dimension in 0..4 {
        let mut wrong = config.clone();
        let secret = wrong.auth.as_mut().unwrap().slot.secret.as_mut().unwrap();
        match dimension {
            0 => secret.metadata.name = Some("other".into()),
            1 => secret.metadata.namespace = None,
            2 => secret.metadata.namespace = Some("other".into()),
            _ => secret.metadata.name = None,
        }
        assert!(matches!(prepare(&wrong, ResolverSpec::System), Err("invalid_auth")));
        assert_eq!(captured.metadata.get("authorization").unwrap(), "Bearer stable-token");
    }
    config.auth.as_mut().unwrap().slot.secret_ref.name = "retargeted".into();
    assert!(matches!(prepare(&config, ResolverSpec::System), Err("invalid_auth")));
    config
        .auth
        .as_mut()
        .unwrap()
        .slot
        .secret
        .as_mut()
        .unwrap()
        .metadata
        .name = Some("retargeted".into());
    assert!(prepare(&config, ResolverSpec::System).is_ok());
    config.auth.as_mut().unwrap().slot.secret.as_mut().unwrap().data = None;
    assert!(matches!(prepare(&config, ResolverSpec::System), Err("invalid_auth")));
}
