//! Shared HTTP Host authority syntax validation.

use http::uri::Authority;

/// Validate a non-empty Host authority with no userinfo and an optional port in 1..=65535.
/// Brackets are reserved for IPv6 literals without a zone identifier.
pub fn is_valid_host_authority(value: &str) -> bool {
    parse_host_authority(value).is_some()
}

fn parse_host_authority(value: &str) -> Option<Authority> {
    // HTTP Host is `uri-host [ ":" port ]`. URI Authority also allows userinfo.
    if value.is_empty() || value.contains('@') {
        return None;
    }
    let authority = Authority::try_from(value).ok()?;
    let host = authority.host();
    if host.is_empty() {
        return None;
    }
    // Authority balances brackets but also accepts "[]" and "a[b]".
    if host.contains(['[', ']']) {
        let ip = host.strip_prefix('[')?.strip_suffix(']')?;
        ip.parse::<std::net::Ipv6Addr>().ok()?;
    }
    if value == host {
        return Some(authority);
    }
    let port = value.get(host.len()..)?.strip_prefix(':')?;
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    crate::gwapi_types::is_valid_port(port.parse().ok()?).then_some(authority)
}

/// Header-derived hosts require DNS labels or a bracketed IPv6 literal.
/// Allow a trailing DNS dot and an optional port, with a bounded input size.
pub fn strict_header_authority(value: &str) -> Option<Authority> {
    if value.len() > 260 {
        return None;
    }
    let authority = parse_host_authority(value)?;
    let host = authority.host();
    if host.starts_with('[') {
        return Some(authority);
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    let valid = host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    valid.then_some(authority)
}

#[cfg(test)]
#[path = "../../tests/unit/common/host_authority_test.rs"]
mod tests;
