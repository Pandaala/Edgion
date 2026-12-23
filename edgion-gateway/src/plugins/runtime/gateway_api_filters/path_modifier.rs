use std::borrow::Cow;

use crate::plugins::runtime::traits::PluginSession;
use edgion_resources::path_normalization::{wire_path, MatchPath};

/// Replace exactly the elements matched by the route. With raw matching,
/// normalization might merge or remove entire elements before the suffix.
pub(super) fn prefix_source(session: &dyn PluginSession) -> Cow<'_, str> {
    if session.ctx().path_normalization().match_path == MatchPath::Raw {
        let raw = session.get_path();
        return wire_path(raw).map_or(Cow::Borrowed(raw), Cow::Owned);
    }
    Cow::Borrowed(session.get_wire_path())
}

/// Borrow the output parts that replace the matched number of complete path elements with a literal prefix.
///
/// Gateway API prefix replacement ignores a trailing slash in the configured
/// match. The route pattern may also contain parameters whose byte length does
/// not match the request value, so the suffix must be found by element count
/// rather than by slicing at the pattern's byte length.
pub(super) fn prefix_replacement_parts<'a>(
    request_path: &'a str,
    matched_prefix: &str,
    replacement: &'a str,
) -> [&'a str; 3] {
    // Only a trailing slash is insignificant. Interior empty segments have
    // already been retained or merged by this listener's policy.
    let prefix = matched_prefix
        .strip_prefix('/')
        .unwrap_or(matched_prefix)
        .trim_end_matches('/');
    let suffix = if prefix.is_empty() {
        if request_path == "/" {
            ""
        } else {
            request_path
        }
    } else {
        let matched_elements = prefix.split('/').count();
        request_path
            .match_indices('/')
            .nth(matched_elements)
            .map_or("", |(index, _)| &request_path[index..])
    };

    if suffix.is_empty() {
        return [if replacement.is_empty() { "/" } else { replacement }, "", ""];
    }

    // The suffix already starts with the boundary slash. Any further
    // slashes represent empty elements retained by the listener policy.
    [replacement.trim_end_matches('/'), suffix, ""]
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/runtime/gateway_api_filters/path_modifier_test.rs"]
mod tests;
