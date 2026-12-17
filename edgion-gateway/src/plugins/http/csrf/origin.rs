use std::collections::HashSet;

use edgion_resources::resources::edgion_plugins::{CsrfOrigin, CsrfOriginPolicy};
use http::{HeaderMap, HeaderValue};

pub(super) struct OriginPolicy {
    allowed: HashSet<CsrfOrigin>,
    allow_missing: bool,
}

impl OriginPolicy {
    pub(super) fn compile(config: &CsrfOriginPolicy) -> Option<Self> {
        Some(Self {
            allowed: config
                .allowed_origins
                .iter()
                .map(|v| CsrfOrigin::parse(v))
                .collect::<Option<_>>()?,
            allow_missing: config.allow_missing_origin,
        })
    }

    pub(super) fn allows(&self, evidence: &OriginEvidence) -> bool {
        let Some(target) = evidence.target.as_ref() else {
            return false;
        };
        let Ok((source, site)) = &evidence.source else {
            return false;
        };
        match source {
            Some(origin) if origin == target => !matches!(site, Site::Sibling | Site::Cross),
            Some(origin) => !matches!(site, Site::Same) && self.allowed.contains(origin),
            None => match site {
                Site::Same => true,
                Site::Unknown => self.allow_missing,
                Site::Sibling | Site::Cross => false,
            },
        }
    }
}

enum Site {
    Same,
    Sibling,
    Cross,
    Unknown,
}

/// Preserve only the origin, never the Referer path or query. Capture even on
/// GET because an earlier request plugin can rewrite the method before CSRF.
pub(crate) struct OriginEvidence {
    source: Result<(Option<CsrfOrigin>, Site), ()>,
    target: Option<CsrfOrigin>,
}

impl OriginEvidence {
    pub(crate) fn capture(headers: &HeaderMap) -> Self {
        Self {
            source: source(headers),
            target: None,
        }
    }

    /// Called immediately after the matched GatewayClass has established the
    /// trusted public tuple. Never reconstruct it from mutable plugin headers.
    pub(crate) fn capture_target(&mut self, headers: &HeaderMap) {
        self.target = target(headers);
    }
}

fn single<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let value = values.next().map(HeaderValue::to_str).transpose().map_err(|_| ())?;
    if values.next().is_some() {
        return Err(());
    }
    Ok(value)
}

fn target(headers: &HeaderMap) -> Option<CsrfOrigin> {
    CsrfOrigin::target(
        single(headers, "x-forwarded-proto").ok()??,
        single(headers, "x-forwarded-host").ok()??,
        single(headers, "x-forwarded-port").ok()??.parse().ok()?,
    )
}

fn source(headers: &HeaderMap) -> Result<(Option<CsrfOrigin>, Site), ()> {
    let site = match single(headers, "sec-fetch-site")? {
        Some("same-origin") => Site::Same,
        Some("same-site") => Site::Sibling,
        Some("cross-site") => Site::Cross,
        None | Some("none") => Site::Unknown,
        _ => return Err(()),
    };
    let origin = if let Some(value) = single(headers, "origin")? {
        Some(CsrfOrigin::parse(value).ok_or(())?)
    } else if let Some(value) = single(headers, "referer")? {
        let (scheme, rest) = value.split_once("://").ok_or(())?;
        let authority = rest.split(['/', '?']).next().ok_or(())?;
        let end = scheme.len() + 3 + authority.len();
        validate_referer_suffix(&value[end..])?;
        Some(CsrfOrigin::parse(&value[..end]).ok_or(())?)
    } else {
        None
    };
    Ok((origin, site))
}

// RFC 3986 path and query allow pchar, slash and question mark. Validate
// escaped octets without decoding them as text or retaining any query data.
fn validate_referer_suffix(suffix: &str) -> Result<(), ()> {
    let mut bytes = suffix.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            if !bytes.next().is_some_and(|c| c.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|c| c.is_ascii_hexdigit())
            {
                return Err(());
            }
        } else if !b.is_ascii_alphanumeric() && !b"-._~!$&'()*+,;=:@/?".contains(&b) {
            return Err(());
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/csrf/origin_test.rs"]
mod tests;
