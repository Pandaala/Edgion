//! Fetch authority comes exclusively from the owning ConfigData field.
use super::owned::{FieldContract, FieldSlot, FieldWire, OwnerSnapshot, PreparedSlot, TopologyLoan};
use super::{ReferenceError, ReferenceToken};
use crate::resources::{
    common::{OutboundTlsLocal, TlsConfig},
    edgion_config_data::ConfigEntry,
};
use k8s_openapi::api::core::v1::Secret;
pub struct ArtifactFields<'a> {
    owner: OwnerSnapshot,
    url: Option<PreparedSlot>,
    pull: Option<PreparedSlot>,
    auth: Option<PreparedSlot>,
    ca: Vec<PreparedSlot>,
    client: Option<PreparedSlot>,
    tls: Option<&'a TlsConfig>,
}
impl<'a> ArtifactFields<'a> {
    pub fn new(resource: &'a crate::EdgionConfigData) -> Option<Self> {
        let ConfigEntry::WasmArtifact(a) = &resource.spec.data else {
            return None;
        };
        let owner = OwnerSnapshot::namespaced("edgion.io", "EdgionConfigData", &resource.metadata);
        let url = a.source.url_secret_ref.as_ref().map(|v| {
            PreparedSlot::new(
                &owner,
                FieldWire::Secret(v.secret.clone()),
                FieldContract::CustomSecret,
                FieldSlot::ArtifactUrl,
            )
        });
        let pull = a
            .source
            .oci
            .as_ref()
            .and_then(|oci| oci.pull_secret_ref.as_ref())
            .map(|v| {
                PreparedSlot::new(
                    &owner,
                    FieldWire::Secret(v.clone()),
                    FieldContract::CustomSecret,
                    FieldSlot::ArtifactPull,
                )
            });
        let fetch = a.source.fetch.as_ref();
        let tls = fetch.and_then(|f| f.tls.as_ref()).filter(|t| t.enabled);
        let auth = fetch.and_then(|f| f.auth_header_secret_ref.as_ref()).map(|v| {
            PreparedSlot::new(
                &owner,
                FieldWire::Secret(v.secret.clone()),
                FieldContract::CustomSecret,
                FieldSlot::ArtifactAuth,
            )
        });
        let ca = tls
            .and_then(|t| t.outbound.validation.as_ref()?.ca_certificate_refs.as_ref())
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(i, v)| {
                PreparedSlot::new(
                    &owner,
                    FieldWire::Ca(v.clone()),
                    FieldContract::CustomCa,
                    FieldSlot::ArtifactCa(i),
                )
            })
            .collect();
        let client = tls.and_then(|t| t.outbound.client_certificate_ref.as_ref()).map(|v| {
            PreparedSlot::new(
                &owner,
                FieldWire::Secret(v.clone()),
                FieldContract::CustomSecret,
                FieldSlot::ArtifactClient,
            )
        });
        Some(Self {
            owner,
            url,
            pull,
            auth,
            ca,
            client,
            tls,
        })
    }
    pub fn url(&self) -> Option<ReferenceToken<'_>> {
        self.url.as_ref().map(|v| v.token(TopologyLoan::Artifact(&self.owner)))
    }
    pub fn pull(&self) -> Option<ReferenceToken<'_>> {
        self.pull.as_ref().map(|v| v.token(TopologyLoan::Artifact(&self.owner)))
    }
    pub fn auth(&self) -> Option<ReferenceToken<'_>> {
        self.auth.as_ref().map(|v| v.token(TopologyLoan::Artifact(&self.owner)))
    }
    pub fn ca(&self) -> impl Iterator<Item = ReferenceToken<'_>> {
        self.ca.iter().map(|v| v.token(TopologyLoan::Artifact(&self.owner)))
    }
    pub fn client(&self) -> Option<ReferenceToken<'_>> {
        self.client
            .as_ref()
            .map(|v| v.token(TopologyLoan::Artifact(&self.owner)))
    }
    pub fn tokens(&self) -> impl Iterator<Item = ReferenceToken<'_>> {
        self.ca()
            .chain(self.client())
            .chain(self.auth())
            .chain(self.url())
            .chain(self.pull())
    }
    pub(super) fn validate_source(&self) -> Result<(), ReferenceError> {
        self.owner.source().map(|_| ())
    }
    pub(super) fn active(&self) -> Option<ArtifactTls<'_>> {
        Some(ArtifactTls(self, self.tls?))
    }
}
pub(super) struct ArtifactTls<'a>(&'a ArtifactFields<'a>, &'a TlsConfig);
impl ArtifactTls<'_> {
    pub(super) fn validate_source(&self) -> Result<(), ReferenceError> {
        self.0.validate_source()
    }
    pub(super) fn policy(&self) -> &OutboundTlsLocal {
        &self.1.outbound
    }
    pub(super) fn ca_material(&self) -> Option<&[Secret]> {
        self.1.resolved_ca_certificates.as_deref()
    }
    pub(super) fn client_material(&self) -> Option<&Secret> {
        self.1.resolved_client_certificate.as_ref()
    }
    pub(super) fn visit_ca<'a>(&'a self, visit: impl FnMut(ReferenceToken<'a>)) {
        self.0.ca().for_each(visit)
    }
    pub(super) fn client_reference(&self) -> Option<ReferenceToken<'_>> {
        self.0.client()
    }
}
