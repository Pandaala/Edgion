//! File-backed conf_sync credentials are selected at each physical TLS dial.

use std::error::Error;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, ensure, Context, Result};
use arc_swap::ArcSwap;
use edgion_common::cert_util::{parse_leaf_validity, LeafValidity};
use edgion_common::conf_sync::config::ConfSyncTlsConfig;
use edgion_common::grpc_tls::validate_identity;
use edgion_common::observe::system_metrics::{clear_system_error, components, mark_system_error, reasons};
use http::{uri::Scheme, Uri};
use hyper_util::{client::legacy::connect::HttpConnector, rt::TokioIo};
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tokio_rustls::TlsConnector;
use tonic::transport::{Channel, Endpoint};
use tower::ServiceExt;

use super::cert_watch::CertPaths;

impl From<&ConfSyncTlsConfig> for CertPaths {
    fn from(config: &ConfSyncTlsConfig) -> Self {
        Self {
            cert: config.cert_path(),
            key: config.key_path(),
            ca: config.ca_path(),
        }
    }
}

struct Identity {
    config: Arc<ClientConfig>,
    validity: LeafValidity,
    digest: [u8; 32],
}

struct Files {
    cert: Vec<u8>,
    key: Vec<u8>,
    ca: Vec<u8>,
}

impl Files {
    async fn read(paths: &CertPaths) -> Result<Self> {
        let (cert, key, ca) = tokio::try_join!(
            tokio::fs::read(&paths.cert),
            tokio::fs::read(&paths.key),
            tokio::fs::read(&paths.ca),
        )
        .context("failed to read conf_sync client TLS files")?;
        Ok(Self { cert, key, ca })
    }

    // An exact input match permits reusing the parsed key and TLS session cache.
    // Prefix each file with its length so that boundaries participate in equality.
    fn digest(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        for bytes in [&self.cert, &self.key, &self.ca] {
            digest.update(bytes.len().to_be_bytes());
            digest.update(bytes);
        }
        digest.finalize().into()
    }

    fn compile(self, digest: [u8; 32], startup: bool) -> Result<Identity> {
        // Initial provisioning permits different client and server issuers. The
        // peer validates the offered chain; rustls checks the configured key.
        // Replacements additionally require the established reload policy.
        if !startup {
            validate_identity(&self.cert, &self.key, &self.ca)?;
        }
        let certs = certificates(&self.cert)?;
        let validity = parse_leaf_validity(&self.cert).map_err(anyhow::Error::msg)?;
        let mut roots = RootCertStore::empty();
        let (added, _) = roots.add_parsable_certificates(certificates(&self.ca)?);
        ensure!(added > 0, "conf_sync CA PEM contains no usable certificates");
        let key = PrivateKeyDer::from_pem_slice(&self.key).map_err(|_| anyhow!("invalid client private key PEM"))?;
        let provider = rustls::crypto::CryptoProvider::get_default()
            .cloned()
            .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_client_auth_cert(certs, key)?;
        config.alpn_protocols = vec![b"h2".to_vec()];
        Ok(Identity {
            config: Arc::new(config),
            validity,
            digest,
        })
    }
}

fn certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_slice_iter(pem)
        .collect::<Result<_, _>>()
        .map_err(|_| anyhow!("invalid conf_sync certificate PEM"))
}

pub(super) struct ClientTls {
    paths: CertPaths,
    installed: ArcSwap<Identity>,
    // Serialize reads as well as publication: a slow older read must never
    // reinstall an older identity after a newer refresh has completed.
    refresh_lock: Mutex<()>,
    last_refresh_failed: AtomicBool,
}

pub(super) fn tls_server_name(uri: &Uri) -> Result<ServerName<'_>> {
    let host = uri.host().context("missing conf_sync endpoint hostname")?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    ServerName::try_from(host).context("invalid conf_sync TLS server name")
}

impl ClientTls {
    pub(super) async fn load(config: &ConfSyncTlsConfig) -> Result<Self> {
        config.validate()?;
        let paths = CertPaths::from(config);
        let files = Files::read(&paths).await?;
        let digest = files.digest();
        let identity = files.compile(digest, true)?;
        Ok(Self {
            paths,
            installed: ArcSwap::from_pointee(identity),
            refresh_lock: Mutex::new(()),
            last_refresh_failed: AtomicBool::new(false),
        })
    }

    pub(super) fn validity(&self) -> LeafValidity {
        self.installed.load().validity
    }

    pub(super) fn last_refresh_failed(&self) -> bool {
        self.last_refresh_failed.load(Ordering::Relaxed)
    }

    async fn read_current(&self) -> Result<Arc<Identity>> {
        let files = Files::read(&self.paths).await?;
        let digest = files.digest();
        let installed = self.installed.load_full();
        if digest == installed.digest {
            if let Some(reason) = installed.validity.validity_error(jiff::Timestamp::now().as_second()) {
                anyhow::bail!(reason);
            }
            return Ok(installed);
        }
        let replacement = Arc::new(files.compile(digest, false)?);
        self.installed.store(replacement.clone());
        Ok(replacement)
    }

    async fn refresh_identity(&self) -> Result<Arc<Identity>> {
        let _guard = self.refresh_lock.lock().await;
        let result = self.read_current().await;
        self.last_refresh_failed.store(result.is_err(), Ordering::Relaxed);
        if result.is_ok() {
            clear_system_error(components::CONF_SYNC_CLIENT, reasons::CERT_RELOAD_INVALID);
        } else {
            mark_system_error(components::CONF_SYNC_CLIENT, reasons::CERT_RELOAD_INVALID);
        }
        result
    }

    pub(super) async fn refresh(&self) -> Result<()> {
        self.refresh_identity().await.map(|_| ())
    }

    pub(super) async fn for_dial(&self) -> Result<Arc<ClientConfig>> {
        match self.refresh_identity().await {
            Ok(identity) => Ok(identity.config.clone()),
            Err(error) => {
                let previous = self.installed.load_full();
                if previous
                    .validity
                    .validity_error(jiff::Timestamp::now().as_second())
                    .is_some()
                {
                    return Err(error.context("previous client certificate is outside its validity window"));
                }
                Ok(previous.config.clone())
            }
        }
    }

    /// The endpoint uses the http scheme internally to disable tonic's static
    /// TLS wrapper. Both the wire origin and the TCP connector use the real
    /// HTTPS URI, including HTTPS's default port when no port was configured.
    pub(super) fn connect(
        self: &Arc<Self>,
        endpoint: Endpoint,
        mut peer_attempted: Option<Arc<AtomicBool>>,
    ) -> Result<Channel> {
        let mut parts = endpoint.uri().clone().into_parts();
        ensure!(
            parts.scheme == Some(Scheme::HTTP),
            "expected an HTTP transport endpoint"
        );
        parts.scheme = Some(Scheme::HTTPS);
        let origin = Uri::from_parts(parts)?;
        let server_name = tls_server_name(&origin)?.to_owned();
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_nodelay(endpoint.get_tcp_nodelay());
        http.set_connect_timeout(endpoint.get_connect_timeout());
        let endpoint = endpoint.origin(origin.clone());
        let identity = self.clone();
        Ok(endpoint.connect_with_connector_lazy(tower::service_fn(move |_: Uri| {
            let identity = identity.clone();
            let tcp = http.clone().oneshot(origin.clone());
            let server_name = server_name.clone();
            // A fresh recovery candidate has exactly one initial probe. Its
            // subsequent reconnects need no probe bookkeeping after promotion.
            let peer_attempted = peer_attempted.take();
            async move {
                let config = identity.for_dial().await?;
                if let Some(attempted) = peer_attempted {
                    attempted.store(true, Ordering::Release);
                }
                let tcp = tcp.await?.into_inner();
                let tls = TlsConnector::from(config).connect(server_name, tcp).await?;
                if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "HTTP/2 was not negotiated").into());
                }
                Ok::<_, Box<dyn Error + Send + Sync>>(TokioIo::new(tls))
            }
        })))
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/conf_sync/conf_client/client_tls_test.rs"]
mod tests;
