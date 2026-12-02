//! Canonical redis-rs connection construction; no other module creates sockets.
use super::resolver::RedisEgressResolver;
use crate::link_sys::credential::{require_basic_material, CredentialState};
use edgion_common::link_sys_core::outbound_tls::RedisTlsMaterial;
use edgion_resources::credentials::materials::BasicAuthMaterial;
use edgion_resources::resources::link_sys::redis::{RedisClientConfig, RedisTopologyMode, REDIS_DEFAULT_POOL_SIZE};
use redis::{ConnectionAddr, IntoConnectionInfo, RedisConnectionInfo, RedisResult};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) enum Peer {
    Data,
    Sentinel,
}

pub(super) struct Transport {
    pub endpoints: Vec<(String, u16)>,
    pub mode: RedisTopologyMode,
    pub master: Option<String>,
    pub pool_size: usize,
    pub max_redirects: u32,
    pub command_timeout: Duration,
    pub connect_timeout: Duration,
    data_settings: RedisConnectionInfo,
    sentinel_settings: RedisConnectionInfo,
    tls: Option<redis::TlsCertificates>,
    allow_name_mismatch: bool,
}

fn connection_settings(
    configured: bool,
    auth: &CredentialState<BasicAuthMaterial>,
    provider: &'static str,
) -> anyhow::Result<RedisConnectionInfo> {
    let mut settings = RedisConnectionInfo::default();
    if configured {
        let material = require_basic_material(auth, provider)?
            .ok_or_else(|| anyhow::anyhow!("{provider} credentials are unavailable"))?;
        settings = settings.set_password(&material.password);
        if let Some(username) = &material.username {
            settings = settings.set_username(username);
        }
    }
    Ok(settings)
}

impl Transport {
    pub fn new(
        config: &RedisClientConfig,
        data_auth: &CredentialState<BasicAuthMaterial>,
        sentinel_auth: &CredentialState<BasicAuthMaterial>,
        tls: Option<RedisTlsMaterial>,
    ) -> anyhow::Result<Self> {
        let errors = config.validation_errors();
        anyhow::ensure!(errors.is_empty(), "{}", errors.join("; "));
        let endpoints = config
            .parsed_active_endpoints()
            .map_err(|e| anyhow::anyhow!(e.join("; ")))?
            .into_iter()
            .map(|endpoint| (endpoint.host, endpoint.port))
            .collect();
        Ok(Self {
            endpoints,
            mode: config
                .topology
                .as_ref()
                .map(|t| t.mode.clone())
                .unwrap_or(RedisTopologyMode::Standalone),
            master: config
                .topology
                .as_ref()
                .and_then(|t| t.sentinel.as_ref())
                .map(|s| s.master_name.clone()),
            pool_size: config
                .pool
                .as_ref()
                .and_then(|p| p.size)
                .unwrap_or(REDIS_DEFAULT_POOL_SIZE) as usize,
            max_redirects: config
                .topology
                .as_ref()
                .and_then(|t| t.cluster.as_ref())
                .and_then(|c| c.max_redirects)
                .unwrap_or(5),
            command_timeout: config.command_timeout().map_err(anyhow::Error::msg)?,
            connect_timeout: config.connect_timeout().map_err(anyhow::Error::msg)?,
            data_settings: connection_settings(config.auth.is_some(), data_auth, "Redis")?
                .set_db(i64::from(config.db.unwrap_or(0))),
            sentinel_settings: connection_settings(
                config.active_sentinel_auth().is_some(),
                sentinel_auth,
                "Redis Sentinel",
            )?,
            allow_name_mismatch: tls.as_ref().is_some_and(|tls| !tls.verify_hostname),
            tls: tls.map(|tls| redis::TlsCertificates {
                root_cert: Some(tls.root_pem),
                client_tls: tls.client_identity.map(|(client_cert, key)| redis::ClientTlsConfig {
                    client_cert,
                    client_key: key.to_vec(),
                }),
            }),
        })
    }

    pub(super) fn uses_chain_only_tls(&self) -> bool {
        self.allow_name_mismatch
    }

    fn info(&self, host: &str, port: u16, peer: Peer) -> RedisResult<redis::ConnectionInfo> {
        let address = if self.tls.is_some() {
            ConnectionAddr::TcpTls {
                host: host.to_owned(),
                port,
                insecure: false,
                tls_params: None,
            }
        } else {
            ConnectionAddr::Tcp(host.to_owned(), port)
        };
        let settings = match peer {
            Peer::Sentinel => self.sentinel_settings.clone(),
            Peer::Data => self.data_settings.clone(),
        };
        Ok(address
            .into_connection_info()?
            .set_redis_settings(settings)
            .set_tcp_settings(redis::io::tcp::TcpSettings::default().set_nodelay(true)))
    }

    fn direct_client(&self, info: redis::ConnectionInfo) -> RedisResult<redis::Client> {
        let Some(tls) = &self.tls else {
            return redis::Client::open(info);
        };
        if !self.allow_name_mismatch {
            return redis::Client::build_with_tls(info, tls.clone());
        }

        // build_with_tls replaces the address's TLS parameters. Set the name
        // policy on its parsed roots and client identity before opening the socket.
        let parsed = redis::Client::build_with_tls(info.addr().clone(), tls.clone())?;
        let mut address = parsed.get_connection_info().addr().clone();
        address.set_danger_accept_invalid_hostnames(true);
        redis::Client::open(info.set_addr(address))
    }

    pub async fn connect(
        &self,
        host: &str,
        port: u16,
        peer: Peer,
        resolver: RedisEgressResolver,
    ) -> RedisResult<redis::aio::MultiplexedConnection> {
        let info = self.info(host, port, peer)?;
        let client = self.direct_client(info)?;
        let config = redis::AsyncConnectionConfig::new()
            .set_dns_resolver(resolver)
            .set_connection_timeout(Some(self.connect_timeout))
            .set_response_timeout(Some(self.command_timeout));
        client.get_multiplexed_async_connection_with_config(&config).await
    }

    pub async fn cluster(
        &self,
        initial_nodes: &[(String, u16)],
        resolver: RedisEgressResolver,
    ) -> RedisResult<redis::cluster_async::ClusterConnection> {
        let seeds = initial_nodes
            .iter()
            .map(|(host, port)| self.info(host, *port, Peer::Data))
            .collect::<RedisResult<Vec<_>>>()?;
        let mut builder = redis::cluster::ClusterClientBuilder::new(seeds)
            .retries(0)
            .async_dns_resolver(resolver)
            .connection_timeout(self.connect_timeout)
            .response_timeout(self.command_timeout)
            .overall_response_timeout(Some(self.command_timeout));
        if let Some(tls) = &self.tls {
            builder = builder
                .certs(tls.clone())
                .danger_accept_invalid_hostnames(self.allow_name_mismatch);
        }
        builder.build()?.get_async_connection().await
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/link_sys/providers/redis/transport_test.rs"]
mod tests;
