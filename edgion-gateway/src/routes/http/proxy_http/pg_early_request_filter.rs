use super::EdgionHttpProxy;
use crate::plugins::runtime::EarlyRequestIdOutcome;
use crate::EdgionHttpContext;
use pingora_core::modules::http::grpc_web::GrpcWebBridge;
use pingora_proxy::Session;
#[cfg(test)]
use std::sync::Arc;

fn invalid_request_id_attachment() -> Box<pingora_core::Error> {
    pingora_core::Error::explain(
        pingora_core::ErrorType::HTTPStatus(500),
        "invalid early RequestId attachment",
    )
}

/// Capture policy only when the publication has one serving logical Gateway.
pub(super) async fn initialize_request_ids(
    proxy: &EdgionHttpProxy,
    session: &mut Session,
    ctx: &mut EdgionHttpContext,
) -> pingora_core::Result<()> {
    initialize_request_ids_with_publisher(proxy, session, ctx, crate::plugins::publication::global_publisher()).await
}

fn pin_listener_publication(
    proxy: &EdgionHttpProxy,
    ctx: &mut EdgionHttpContext,
    publisher: &crate::plugins::publication::PluginPublisher,
) {
    if ctx.listener_publication().is_none() {
        ctx.capture_listener_publication(publisher.snapshot().http_listener(&proxy.listener_key));
    }
}

async fn initialize_request_ids_with_publisher(
    proxy: &EdgionHttpProxy,
    session: &mut Session,
    ctx: &mut EdgionHttpContext,
    publisher: &crate::plugins::publication::PluginPublisher,
) -> pingora_core::Result<()> {
    pin_listener_publication(proxy, ctx, publisher);
    if ctx.plugin_terminated() || ctx.global_request_ids_initialized {
        return Ok(());
    }
    ctx.region_hops
        .get_or_insert_with(|| super::region_hop::take_incoming(session.req_header_mut()));
    ctx.request_info.trace_id.initialize(&session.req_header().headers);
    ctx.request_info.trace_id.reconcile_request(session.req_header_mut());
    super::pg_request_filter::capture_tls_metadata(session, ctx);
    initialize_gateway_request_ids(session, ctx).await.map(|_| ())
}

pub(super) fn capture_matched_scope(ctx: &mut EdgionHttpContext) -> pingora_core::Result<()> {
    let gateway = ctx.gateway_info.as_ref().ok_or_else(invalid_request_id_attachment)?;
    let key = gateway.gateway_key();
    if let Some(scope) = ctx.plugin_scope() {
        if scope.gateway_key != key {
            return Err(invalid_request_id_attachment());
        }
        return Ok(());
    }
    ctx.capture_matched_plugin_scope()
        .then_some(())
        .ok_or_else(unavailable_policy)
}

fn unavailable_policy() -> Box<pingora_core::Error> {
    pingora_core::Error::explain(pingora_core::ErrorType::HTTPStatus(503), "plugin policy unavailable")
}

pub(super) async fn initialize_gateway_request_ids(
    session: &mut Session,
    ctx: &mut EdgionHttpContext,
) -> pingora_core::Result<bool> {
    let Some(owner) = ctx.plugin_scope().cloned() else {
        return Ok(false);
    };
    if !owner.scope.available {
        return Err(unavailable_policy());
    }
    if !ctx.global_request_ids_initialized {
        ctx.install_resolved_global_plugins(owner.scope.resolved_globals.clone());
    }
    if !ctx.gateway_request_ids_initialized {
        ctx.install_resolved_gateway_plugins(owner.resolved_http.clone());
    }
    let global = ctx.resolved_global_plugins();
    let gateway = ctx.resolved_gateway_plugins();
    for runtime in global.iter().chain(gateway.iter()).flat_map(|plugins| plugins.iter()) {
        runtime.run_preflight_gate(session, ctx).await;
        if ctx.plugin_terminated() {
            return Ok(true);
        }
    }
    for plugins in [
        global.filter(|_| !ctx.global_request_ids_initialized),
        gateway.filter(|_| !ctx.gateway_request_ids_initialized),
    ]
    .into_iter()
    .flatten()
    {
        for runtime in plugins.iter() {
            match runtime.run_early_request_ids(session, ctx).await {
                EarlyRequestIdOutcome::Continue => {}
                EarlyRequestIdOutcome::Terminated => return Ok(true),
                EarlyRequestIdOutcome::InvalidAttachment => return Err(invalid_request_id_attachment()),
            }
        }
    }
    ctx.global_request_ids_initialized = true;
    ctx.gateway_request_ids_initialized = true;
    Ok(false)
}

#[inline]
fn apply_client_keepalive_timeout(session: &mut Session, keepalive_timeout: u64, process_shutting_down: bool) {
    // Preserve transport-level refusals such as ambiguous H1 framing. Setting
    // a timeout here must only narrow an already reusable session, never turn
    // a core-disabled connection back on.
    let keepalive = (!process_shutting_down && session.get_keepalive().is_some()).then_some(keepalive_timeout);
    session.set_keepalive(keepalive);
}

pub(crate) fn apply_client_policy(
    session: &mut Session,
    config: &crate::config::ResolvedGatewayConfig,
    keepalive_initialized: &mut bool,
) {
    let timeout = &config.parsed_timeouts.client;
    session.set_read_timeout(Some(timeout.read_timeout));
    session.set_write_timeout(Some(timeout.write_timeout));
    apply_client_keepalive_timeout(session, timeout.keepalive_timeout, session.is_process_shutting_down());
    if !*keepalive_initialized && session.downstream_session.as_http1().is_some() {
        // The operator value counts the first request, while Pingora stores only
        // the number of later reuses. Zero remains the unlimited sentinel.
        let request_limit = config.downstream_keepalive_request_limit;
        session.set_keepalive_reuses_remaining(request_limit.checked_sub(1));
        *keepalive_initialized = true;
    }
}

#[inline]
fn classify_and_initialize_grpc_web(session: &mut Session, ctx: &mut EdgionHttpContext) {
    super::pg_request_filter::detect_request_protocol(session.req_header(), ctx);
    if ctx.request_info.discover_protocol == Some("grpc-web") {
        if let Some(bridge) = session.downstream_modules_ctx.get_mut::<GrpcWebBridge>() {
            bridge.init();
        }
    }
}

#[inline]
pub async fn early_request_filter(
    edgion_http: &EdgionHttpProxy,
    session: &mut Session,
    ctx: &mut EdgionHttpContext,
) -> pingora_core::Result<()> {
    apply_client_policy(session, &ctx.egc, &mut ctx.downstream_keepalive_initialized);

    // This hook precedes Pingora's module request filter. Select the captured
    // policy before it decides whether to parse Accept-Encoding.
    if let Some(compression) = session
        .downstream_modules_ctx
        .get_mut::<pingora_core::modules::http::compression::ResponseCompression>()
    {
        compression.adjust_level(if ctx.egc.enable_compression {
            super::pg_init_downstream_modules::DEFAULT_COMPRESSION_LEVEL
        } else {
            0
        });
    }

    // Freeze protocol classification from the raw downstream headers before
    // Pingora's built-in request_header_filter rewrites gRPC-Web to gRPC. Only
    // the canonical gRPC-Web classification activates the bridge, preserving
    // WebSocket precedence and leaving native gRPC and ordinary HTTP inert.
    classify_and_initialize_grpc_web(session, ctx);

    // The later request_filter hook can also initialize IDs, but only this raw
    // callback can establish anonymous admission before Pingora module edits.
    pin_listener_publication(edgion_http, ctx, crate::plugins::publication::global_publisher());
    if ctx.csrf_origin.is_none() && ctx.listener_publication().is_some_and(|view| view.capture_csrf_origin) {
        ctx.csrf_origin = Some(Box::new(crate::plugins::http::csrf::OriginEvidence::capture(
            &session.req_header().headers,
        )));
    }
    if ctx.public_cache_ingress.is_none() && ctx.listener_publication().is_some_and(|view| view.has_public_get_route) {
        ctx.public_cache_ingress = Some(raw_public_get(session, edgion_http.is_https_listener));
    }
    initialize_request_ids(edgion_http, session, ctx).await?;

    Ok(())
}

fn raw_public_get(session: &mut Session, https: bool) -> bool {
    if session.req_header().method != http::Method::GET
        || session.as_downstream_mut().request_headers_end_stream() != Some(true)
        || !crate::response_cache::public_get_headers_eligible(&session.req_header().headers)
    {
        return false;
    }
    match session
        .as_downstream()
        .digest()
        .and_then(|digest| digest.ssl_digest.as_ref())
    {
        Some(ssl) => ssl.cert_digest.is_empty() && ssl.extension.get::<crate::TlsConnMeta>().is_some_and(anonymous_tls),
        None => !https,
    }
}

fn anonymous_tls(meta: &crate::TlsConnMeta) -> bool {
    // The no-SslCtx handshake fallback has no completion timestamp and cannot
    // attest to peer authentication, even though its is_mtls defaults to false.
    meta.handshake_complete_time.is_some() && !meta.is_mtls && meta.client_cert_info.is_none()
}

#[cfg(test)]
#[path = "../../../../tests/unit/routes/http/proxy_http/pg_early_request_filter_test.rs"]
mod tests;
