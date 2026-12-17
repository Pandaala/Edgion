use super::*;
use crate::link_sys::credential::{CredentialState, ResolvedCredential};
use edgion_resources::resources::link_sys::elasticsearch::ElasticsearchClientConfig;
use edgion_resources::resources::link_sys::LinkSysSpec;

fn from_config(
    label: &str,
    config: &ElasticsearchClientConfig,
    auth: &CredentialState<ResolvedCredential>,
) -> Result<EsLinkClient> {
    assert!(matches!(auth, CredentialState::NotRequired));
    let (namespace, name) = label.split_once('/').unwrap_or(("test", label));
    let mut owner = LinkSys::new(
        name,
        LinkSysSpec {
            config: SystemConfig::Elasticsearch(config.clone()),
            current_status: None,
            unknown_fields: Vec::new(),
        },
    );
    owner.metadata.namespace = Some(namespace.into());
    EsLinkClient::from_link_sys(Arc::new(owner))
}

fn config_with_endpoints(endpoints: Vec<String>) -> ElasticsearchClientConfig {
    ElasticsearchClientConfig {
        endpoints,
        auth: None,
        tls: None,
        timeout: None,
        pool: None,
        bulk: None,
        index: None,
    }
}

fn no_auth() -> CredentialState<ResolvedCredential> {
    CredentialState::NotRequired
}

#[test]
fn test_empty_endpoints_returns_error() {
    let config = config_with_endpoints(vec![]);
    let result = from_config("test", &config, &no_auth());
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("empty"));
}

#[tokio::test]
async fn endpoint_secrets_are_absent_from_operation_errors() {
    // reqwest rejects the scheme before DNS and attaches the URL to its error.
    let config = config_with_endpoints(vec!["ftp://example.invalid/private-path?token=sentinel".into()]);
    let client = from_config("test/client", &config, &no_auth()).unwrap();
    let error = client.cluster_health().await.unwrap_err();
    let expected = "ES cluster health request failed: invalid request";
    assert_eq!(format!("{error:?}"), expected);
    assert_eq!(client.health_status().await.error.as_deref(), Some(expected));
    let error = client.get_doc("private-index", "private-id").await.unwrap_err();
    assert_eq!(format!("{error:?}"), "ES get doc: invalid request");
}

#[test]
fn test_try_send_bulk_not_initialized_returns_err() {
    let config = config_with_endpoints(vec!["http://localhost:9200".to_string()]);
    let client =
        from_config("test/client", &config, &no_auth()).expect("from_config should succeed with a valid endpoint");

    // bulk_sender is None until init() is called
    let result = client.try_send_bulk("test doc".to_string());
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("not initialized"), "unexpected error: {}", msg);
}
