//! Read-only inventory of serving certificate candidates. Selection still depends
//! on listener authorization, SNI, precedence and client capabilities.
use super::ApiResponse;
use crate::runtime::matching::tls::{
    get_gateway_tls_matcher, CompiledServingCertificate, FrontendMtlsOutcome, GatewayTlsMatcherSnapshot,
};
use crate::tls::store::{cert_matcher::TlsCertMatcherSnapshot, get_global_tls_store};
use axum::extract::{
    rejection::{PathRejection, QueryRejection},
    Path, Query,
};
use axum::http::StatusCode;
use axum::Json;
use edgion_common::certificate_diagnostics::{
    certificate_info, CertificatePage, CertificateQuery, CertificateRole, CertificateRow, MAX_CERTIFICATE_ROWS,
};
use edgion_resources::resources::common::RouteListenerAttachment;
use tokio::sync::Semaphore;

pub(super) async fn list(
    path: Result<Option<Path<(String, String)>>, PathRejection>,
    query: Result<Query<CertificateQuery>, QueryRejection>,
) -> Result<Json<ApiResponse<CertificatePage>>, StatusCode> {
    let path = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let query = query.for_path(path.map(|p| p.0)).ok_or(StatusCode::BAD_REQUEST)?;
    // Bound concurrent snapshot pins and move sorting and X.509 parsing off async workers.
    static SLOTS: Semaphore = Semaphore::const_new(2);
    let permit = SLOTS.try_acquire().map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let page = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        inventory(
            &query,
            &get_global_tls_store().snapshot(),
            &get_gateway_tls_matcher().snapshot(),
        )
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    Ok(Json(ApiResponse::ok_body(page)))
}

#[derive(Clone, Copy)]
enum Listener<'a> {
    Logical(&'a RouteListenerAttachment),
    Physical(&'a str),
}

impl<'a> Listener<'a> {
    fn key(self) -> (&'a str, &'a str, &'a str) {
        match self {
            Self::Logical(a) => (&a.gateway_namespace, &a.gateway_name, &a.listener_name),
            Self::Physical(key) => ("", "", key),
        }
    }

    fn label(self) -> String {
        match self {
            Self::Logical(a) => format!("{}/{}/{}", a.gateway_namespace, a.gateway_name, a.listener_name),
            Self::Physical(key) => key.to_owned(),
        }
    }
}

#[derive(Clone, Copy)]
struct Candidate<'a> {
    namespace: &'a str,
    name: &'a str,
    uid: Option<&'a str>,
    version: Option<&'a str>,
    source: &'static str,
    owner: (&'a str, &'a str),
    listener: Option<Listener<'a>>,
    index: Option<usize>,
    retained_reason: Option<&'static str>,
    rejection: Option<&'static str>,
    certificate: Option<&'a CompiledServingCertificate>,
}

impl Candidate<'_> {
    fn summarize(self, now: i64) -> CertificateRow {
        let (ns, owner) = self.owner;
        let state = if self.rejection.is_some() {
            "Rejected"
        } else if self.listener.is_none() {
            "Unattached"
        } else if self.retained_reason.is_some() {
            "Retained"
        } else {
            "Loaded"
        };
        let mut reasons: Vec<String> = self
            .retained_reason
            .into_iter()
            .chain(self.rejection)
            .map(String::from)
            .collect();
        let certificate = self.certificate.and_then(|cert| {
            let der = cert.chain.first()?.to_der().ok()?;
            certificate_info(&der, cert.chain.len(), now)
        });
        if self.certificate.is_some() && certificate.is_none() {
            reasons.push("CertificateSummaryUnavailable".into());
        }
        CertificateRow {
            namespace: self.namespace.into(),
            name: self.name.into(),
            uid: self.uid.map(String::from),
            resource_version: self.version.map(String::from),
            source: self.source.into(),
            owner: Some(format!("{ns}/{owner}")),
            listener: self.listener.map(Listener::label),
            reference_index: self.index,
            state: state.into(),
            last_update_rejected: self.retained_reason.is_some() || self.rejection.is_some(),
            key_matches_certificate: self.certificate.map(|_| true),
            certificate,
            reasons,
        }
    }
}

fn inventory(
    query: &CertificateQuery,
    edgion: &TlsCertMatcherSnapshot,
    native: &GatewayTlsMatcherSnapshot,
) -> Result<CertificatePage, StatusCode> {
    // Borrow all metadata from the pinned snapshots. Only materialize the requested page.
    let mut rows = Vec::new();
    for entry in edgion.certificate_entries() {
        let tls = &entry.compiled.tls;
        let reference = &tls.spec.secret_ref;
        let owner_ns = tls.metadata.namespace.as_deref().unwrap_or("default");
        let namespace = reference.namespace.as_deref().unwrap_or(owner_ns);
        if !query.matches(namespace, &reference.name) {
            continue;
        }
        let certificate = entry.compiled.identity.as_deref().ok();
        let secret = certificate.and(tls.spec.secret.as_ref());
        let candidate = Candidate {
            namespace,
            name: &reference.name,
            uid: secret.and_then(|s| s.metadata.uid.as_deref()),
            version: secret.and_then(|s| s.metadata.resource_version.as_deref()),
            source: "EdgionTls",
            owner: entry.owner.split_once('/').unwrap_or((owner_ns, entry.owner)),
            listener: None,
            index: None,
            retained_reason: entry.retained_reason,
            rejection: entry
                .rejection
                .or_else(|| certificate.is_none().then_some("IdentityCompilationFailed"))
                .or_else(|| {
                    entry
                        .compiled
                        .client_ca_store
                        .is_err()
                        .then_some("ClientTrustCompilationFailed")
                }),
            certificate,
        };
        let start = rows.len();
        if entry.rejection.is_none() {
            if let Some(grants) = &tls.spec.resolved_listener_attachments {
                for grant in grants {
                    push(
                        &mut rows,
                        Candidate {
                            listener: Some(Listener::Logical(&grant.attachment)),
                            ..candidate
                        },
                    )?;
                }
            } else if let Some(listeners) = &tls.spec.resolved_listeners {
                for listener in listeners {
                    push(
                        &mut rows,
                        Candidate {
                            listener: Some(Listener::Physical(listener.as_ref())),
                            ..candidate
                        },
                    )?;
                }
            }
        }
        if rows.len() == start {
            push(&mut rows, candidate)?;
        }
    }
    for entry in native.certificate_entries() {
        let attachment = &entry.attachment;
        for (index, reference) in entry.certificate_refs.iter().enumerate() {
            let namespace = reference.namespace.as_deref().unwrap_or(&attachment.gateway_namespace);
            if !query.matches(namespace, &reference.name) {
                continue;
            }
            let version = entry.certificate_versions.get(index);
            let certificate = entry
                .compiled_serving_certificates
                .as_ref()
                .and_then(|list| list.get(index))
                .map(AsRef::as_ref);
            push(
                &mut rows,
                Candidate {
                    namespace,
                    name: &reference.name,
                    uid: version.and_then(|v| v.uid.as_deref()),
                    version: version.and_then(|v| v.resource_version.as_deref()),
                    source: "Gateway",
                    owner: (&attachment.gateway_namespace, &attachment.gateway_name),
                    listener: Some(Listener::Logical(attachment)),
                    index: Some(index),
                    retained_reason: None,
                    rejection: if certificate.is_none() {
                        Some("ServingCertificateSetRejected")
                    } else if matches!(entry.frontend_mtls, FrontendMtlsOutcome::StrictReject { .. }) {
                        Some("FrontendMtlsRejected")
                    } else {
                        None
                    },
                    certificate,
                },
            )?;
        }
    }
    rows.sort_unstable_by_key(|r| {
        (
            r.namespace,
            r.name,
            r.source,
            r.owner,
            r.listener.map(Listener::key),
            r.index,
        )
    });
    let end = query.offset() + query.limit();
    let next_offset = (end < rows.len()).then_some(end);
    let now = jiff::Timestamp::now().as_second();
    let items = rows
        .into_iter()
        .skip(query.offset())
        .take(query.limit())
        .map(|r| r.summarize(now))
        .collect();
    Ok(CertificatePage {
        role: CertificateRole::Gateway,
        items,
        next_offset,
    })
}

fn push<'a>(rows: &mut Vec<Candidate<'a>>, candidate: Candidate<'a>) -> Result<(), StatusCode> {
    let (ns, gateway, listener) = candidate.listener.map(Listener::key).unwrap_or_default();
    if rows.len() >= MAX_CERTIFICATE_ROWS
        || [
            candidate.namespace,
            candidate.name,
            candidate.owner.0,
            candidate.owner.1,
            candidate.uid.unwrap_or_default(),
            candidate.version.unwrap_or_default(),
            ns,
            gateway,
            listener,
        ]
        .iter()
        .any(|s| s.len() > 512)
    {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    rows.push(candidate);
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/api/certificates_test.rs"]
mod tests;
