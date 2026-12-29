//! TLS listener access records have a different field set from the global TLS log.

use std::time::{SystemTime, UNIX_EPOCH};

use edgion_resources::resources::gateway::GatewayTlsMode;
use edgion_resources::sensitive::{masked, masked_opt};
use serde::{Serialize, Serializer};

use super::proxy::{TlsContext, TlsUpstreamInfo};
use crate::ctx::is_zero;
use crate::observe::logs::LogBuffer;
use crate::observe::{log_tls, AccessLogger};
use crate::LogLabels;

pub(super) async fn log_disconnect(ctx: &mut TlsContext, enabled: bool, logger: &AccessLogger, mode: GatewayTlsMode) {
    if !enabled {
        return;
    }
    ctx.end_time = Some(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64,
    );
    log_tls(ctx).await;

    if logger.sender_count() != 0 {
        let payload = serde_json::to_string(&ListenerEntry::new(ctx, mode)).unwrap_or_else(|_| "{}".to_string());
        logger.send(payload).await;
    }
}

// The original JSON maps sorted keys at every level. Keep these fields in
// lexical order without changing the global serializers' declaration order.
#[derive(Serialize)]
struct ListenerEntry<'a> {
    #[serde(serialize_with = "masked::serialize")]
    direct_peer_ip: &'a str,
    direct_peer_port: u16,
    end_time: Option<i64>,
    err_log: Option<&'a str>,
    listener_port: u16,
    log: Option<&'a LogBuffer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<&'static str>,
    #[serde(serialize_with = "masked::serialize")]
    remote_ip: &'a str,
    remote_port: u16,
    sni: Option<&'a str>,
    status: Option<&'static str>,
    // Termination always includes the key, even when the ID is absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    tls_id: Option<&'a Option<String>>,
    ts: i64,
    #[serde(serialize_with = "serialize_attempts")]
    upstream_info: &'a [TlsUpstreamInfo],
}

impl<'a> ListenerEntry<'a> {
    fn new(ctx: &'a TlsContext, mode: GatewayTlsMode) -> Self {
        let (mode, tls_id) = match mode {
            GatewayTlsMode::Passthrough => (Some("passthrough"), None),
            GatewayTlsMode::Terminate => (None, Some(&ctx.tls_id)),
        };
        Self {
            direct_peer_ip: &ctx.direct_peer_ip,
            direct_peer_port: ctx.direct_peer_port,
            end_time: ctx.end_time,
            err_log: ctx.err_log.as_deref(),
            listener_port: ctx.listener_port,
            log: ctx.log.as_ref(),
            mode,
            remote_ip: &ctx.remote_ip,
            remote_port: ctx.remote_port,
            sni: ctx.sni.as_deref(),
            status: ctx.status,
            tls_id,
            ts: ctx.ts,
            upstream_info: &ctx.upstream_info,
        }
    }
}

#[derive(Serialize)]
struct Attempt<'a> {
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "masked_opt::serialize")]
    addr: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    backend: Option<Backend<'a>>,
    #[serde(skip_serializing_if = "is_zero")]
    bytes_received: u64,
    #[serde(skip_serializing_if = "is_zero")]
    bytes_sent: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    connect_time: Option<i64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    connection_established: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    proxy_protocol_sent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    upstream_protocol: Option<&'a str>,
}

#[derive(Serialize)]
struct Backend<'a> {
    rsc: Resource<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    section: Option<&'a str>,
    #[serde(skip_serializing_if = "is_zero")]
    sv: u64,
}

#[derive(Serialize)]
struct Resource<'a> {
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    labels: Option<&'a LogLabels>,
    name: &'a str,
    ns: &'a str,
}

fn serialize_attempts<S: Serializer>(attempts: &[TlsUpstreamInfo], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(attempts.iter().map(|info| Attempt {
        addr: &info.addr,
        backend: info.backend.as_ref().map(|backend| Backend {
            rsc: Resource {
                kind: &backend.rsc.kind,
                labels: backend.rsc.labels.as_ref(),
                name: &backend.rsc.name,
                ns: &backend.rsc.ns,
            },
            section: backend.section.as_deref(),
            sv: backend.sv,
        }),
        bytes_received: info.bytes_received,
        bytes_sent: info.bytes_sent,
        connect_time: info.connect_time,
        connection_established: info.connection_established,
        port: info.port,
        proxy_protocol_sent: info.proxy_protocol_sent,
        upstream_protocol: info.upstream_protocol.as_deref(),
    }))
}
