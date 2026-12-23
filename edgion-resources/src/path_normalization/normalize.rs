//! One normalization order for route literals, ACLs and request paths.

use super::config::{Backslash, EncodedBackslash, EncodedSlash, MatchPath, PathNormalizationConfig, PathParameters};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathAction {
    Continue,
    Reject,
    RejectEncodedCharacter,
    Redirect,
}

/// Evaluate entry-only actions on the original path before discarding parameters or segments.
/// The caller validates a redirect target after normalization and handles protocol-specific errors.
pub fn path_action(raw: &str, cfg: &PathNormalizationConfig) -> PathAction {
    if cfg.backslash == Backslash::Reject && raw.as_bytes().contains(&b'\\') {
        return PathAction::Reject;
    }
    let mut action = PathAction::Continue;
    if !cfg.reject_encoded_characters.is_empty()
        || matches!(cfg.encoded_slash, EncodedSlash::Reject | EncodedSlash::Redirect)
        || matches!(
            cfg.encoded_backslash,
            EncodedBackslash::Reject | EncodedBackslash::Redirect
        )
    {
        for value in escaped_bytes(raw) {
            match value {
                b'/' if cfg.encoded_slash == EncodedSlash::Reject => return PathAction::Reject,
                b'\\' if cfg.encoded_backslash == EncodedBackslash::Reject => return PathAction::Reject,
                b'/' if cfg.encoded_slash == EncodedSlash::Redirect => action = PathAction::Redirect,
                b'\\' if cfg.encoded_backslash == EncodedBackslash::Redirect => action = PathAction::Redirect,
                _ if cfg.reject_encoded_characters.rejects(value) => return PathAction::RejectEncodedCharacter,
                _ => {}
            }
        }
    }
    let reject_controls =
        matches!(cfg.match_path, MatchPath::Decoded | MatchPath::FullyDecoded) || action == PathAction::Redirect;
    if (cfg.reject_invalid_percent_encoding || reject_controls) && invalid_encoding(raw, reject_controls) {
        return PathAction::Reject;
    }
    action
}

fn escaped_bytes(raw: &str) -> impl Iterator<Item = u8> + '_ {
    raw.match_indices('%')
        .filter_map(|(index, _)| escape_value(&raw.as_bytes()[index..]))
}

pub fn contains_escaped_slash(path: &str) -> bool {
    escaped_bytes(path).any(|byte| matches!(byte, b'/' | b'\\'))
}

pub fn has_invalid_percent_encoding(path: &str) -> bool {
    invalid_encoding(path, false)
}

/// Validate each escaped scalar in a bounded scratch space. Raw input is already UTF-8.
fn invalid_encoding(raw: &str, reject_controls: bool) -> bool {
    // Allow vectorization on plain ASCII. A percent sign, a control byte
    // or a non-ASCII byte always falls through to the scalar validator.
    if reject_controls {
        let mut complex = false;
        for byte in raw.bytes() {
            complex |= !(0x20..=0x7e).contains(&byte) | (byte == b'%');
        }
        if !complex {
            return false;
        }
    }
    if reject_controls && raw.chars().any(char::is_control) {
        return true;
    }
    let mut bytes = raw.as_bytes();
    while let Some(pos) = bytes.iter().position(|&b| b == b'%') {
        bytes = &bytes[pos..];
        let Some(byte) = escape_value(bytes) else {
            return true;
        };
        if byte.is_ascii() {
            if reject_controls && byte.is_ascii_control() {
                return true;
            }
            bytes = &bytes[3..];
        } else {
            let Some(ch) = escaped_scalar(bytes, byte) else {
                return true;
            };
            if reject_controls && ch.is_control() {
                return true;
            }
            bytes = &bytes[3 * ch.len_utf8()..];
        }
    }
    false
}

fn escaped_scalar(bytes: &[u8], first: u8) -> Option<char> {
    let len = match first {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    let mut buf = [first; 4];
    for (index, slot) in buf[1..len].iter_mut().enumerate() {
        *slot = escape_value(bytes.get(3 * (index + 1)..)?)?;
    }
    std::str::from_utf8(&buf[..len]).ok()?.chars().next()
}

#[inline]
pub(crate) fn escape_value(bytes: &[u8]) -> Option<u8> {
    let [b'%', hi, lo, ..] = bytes else {
        return None;
    };
    Some(((char::from(*hi).to_digit(16)? << 4) | char::from(*lo).to_digit(16)?) as u8)
}

/// Match literals and requests in exactly the same space, without applying entry actions.
pub fn normalize_config_path(s: &str, cfg: &PathNormalizationConfig) -> String {
    normalize_path(s, cfg).unwrap_or_else(|| s.to_string())
}

/// Ignore a trailing slash on a normalized Gateway API PathPrefix matcher only.
pub fn canonicalize_path_prefix(path: &mut String) {
    if path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
}

pub fn needs_normalization(path: &str, cfg: &PathNormalizationConfig) -> bool {
    cfg.match_path != MatchPath::Raw && scan::<false>(path, cfg).logical.is_some()
}

/// None means the logical match key is identical to the input.
pub fn normalize_path(raw: &str, cfg: &PathNormalizationConfig) -> Option<String> {
    normalize::<false, false>(raw, cfg).logical
}

/// Protect an escaped colon at the start of a segment from the radix
/// pattern grammar. Authored :name and ::literal syntax remains unchanged.
pub fn normalize_radix_pattern(raw: &str, cfg: &PathNormalizationConfig) -> Option<String> {
    normalize::<false, true>(raw, cfg).logical
}

/// Configuration and rewrites refresh the views without re-running entry actions.
pub fn normalize_views(raw: &str, cfg: &PathNormalizationConfig) -> (Option<String>, Option<String>) {
    let views = normalize::<true, false>(raw, cfg);
    (views.logical, views.wire)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPathParameters;

/// None borrows the preceding view (raw -> logical -> wire).
pub fn normalize_entry_views(
    raw: &str,
    cfg: &PathNormalizationConfig,
) -> Result<(Option<String>, Option<String>), InvalidPathParameters> {
    let views = normalize::<true, false>(raw, cfg);
    if views.invalid_parameters {
        return Err(InvalidPathParameters);
    }
    Ok((views.logical, views.wire))
}

#[derive(Default)]
struct Views {
    logical: Option<String>,
    wire: Option<String>,
    invalid_parameters: bool,
}

fn normalize<const WIRE: bool, const RADIX: bool>(raw: &str, cfg: &PathNormalizationConfig) -> Views {
    if cfg.match_path != MatchPath::Raw {
        return normalize_transformed::<WIRE, RADIX>(raw, cfg);
    }
    if !WIRE {
        return Views::default();
    }
    // Keep the current spelling as the match key. The normalized URI is
    // still needed for redirects, URI consumers and route-level overrides.
    // Move the computed key into the wire slot when no escaping was needed.
    let wire_cfg = PathNormalizationConfig {
        match_path: MatchPath::Normalized,
        ..*cfg
    };
    let views = normalize_transformed::<true, false>(raw, &wire_cfg);
    Views {
        logical: None,
        wire: views.wire.or(views.logical),
        invalid_parameters: views.invalid_parameters,
    }
}

fn normalize_transformed<const WIRE: bool, const RADIX: bool>(raw: &str, cfg: &PathNormalizationConfig) -> Views {
    let change = scan::<WIRE>(raw, cfg);
    let Some(start) = change.logical else {
        return Views {
            wire: change.wire.map(|first| encode_wire(raw, first)),
            ..Views::default()
        };
    };
    if cfg.remove_trailing_slash && start + 1 == raw.len() && raw.ends_with('/') {
        let path = trim_tail(raw, cfg);
        return Views {
            logical: Some(path.to_owned()),
            wire: change.wire.map(|first| encode_wire(path, first)),
            invalid_parameters: false,
        };
    }
    let mut path = transform(raw, start, cfg);
    if RADIX && cfg.match_path == MatchPath::FullyDecoded {
        // Separator conversion may have created a new segment boundary.
        for marker in ["/%3A", "/%3a"] {
            if path.contains(marker) {
                path = path.replace(marker, "/::");
            }
        }
    }
    let mut views = Views::default();
    // Keep the URI-safe spelling before projecting data that could be
    // mistaken for a query, fragment or a second escape on the wire.
    if (cfg.match_path == MatchPath::FullyDecoded && path.contains('%'))
        || (cfg.path_parameters == PathParameters::Servlet && path.contains([';', '%']))
    {
        if WIRE {
            let target = trim_tail(&path, cfg);
            views.wire = Some(wire_path(target).unwrap_or_else(|| target.to_owned()));
        }
        views.invalid_parameters = project_match(&mut path, cfg);
    }
    path.truncate(trim_tail(&path, cfg).len());
    if WIRE && views.wire.is_none() {
        views.wire = wire_path(&path);
    }
    views.logical = Some(path);
    views
}

fn trim_tail<'a>(path: &'a str, cfg: &PathNormalizationConfig) -> &'a str {
    if !cfg.remove_trailing_slash || !path.ends_with('/') {
        return path;
    }
    let end = path.trim_end_matches('/').len().max(1);
    &path[..end]
}

/// Recover the escaped spelling of the match path for consumers whose
/// capture rules depend on the original escapes. The wire path is already
/// structurally normalized. Only Servlet can retain extra segments or data.
pub(crate) fn escaped_match_path<'a>(wire: &'a str, cfg: &PathNormalizationConfig) -> std::borrow::Cow<'a, str> {
    if cfg.path_parameters != PathParameters::Servlet || !wire.contains([';', '%']) {
        return std::borrow::Cow::Borrowed(wire);
    }
    let mut escaped = wire.to_owned();
    project_match(
        &mut escaped,
        &PathNormalizationConfig {
            match_path: MatchPath::Normalized,
            ..*cfg
        },
    );
    escaped.truncate(trim_tail(&escaped, cfg).len());
    std::borrow::Cow::Owned(escaped)
}

/// Structural normalization has already consumed unreserved bytes and
/// separators. Decode remaining data exactly once, never interpreting the
/// output of a replacement as a new input token. The servlet view drops
/// parameters only from the key. Report ambiguous segments to entry callers.
fn project_match(path: &mut String, cfg: &PathNormalizationConfig) -> bool {
    let servlet = cfg.path_parameters == PathParameters::Servlet;
    let full = cfg.match_path == MatchPath::FullyDecoded;
    let mut bytes = std::mem::take(path).into_bytes();
    let (mut read, mut write, mut start) = (0, 0, 0);
    let mut invalid = false;
    while read < bytes.len() {
        let byte = bytes[read];
        let escaped = if byte == b'%' {
            escape_value(&bytes[read..])
        } else {
            None
        };
        if servlet && (byte == b';' || escaped == Some(b';')) {
            let base = &bytes[start..write];
            let remaining = &bytes[read..];
            let length = remaining.iter().position(|&b| b == b'/').unwrap_or(remaining.len());
            invalid |= (base.is_empty() && length != remaining.len())
                || matches!(base, b"." | b"..")
                || base.eq_ignore_ascii_case(b"%2e")
                || base.eq_ignore_ascii_case(b"%2e%2e")
                || base.eq_ignore_ascii_case(b"%252e")
                || base.eq_ignore_ascii_case(b"%252e%252e");
            read += length;
            continue;
        }
        if byte == b'/' {
            start = write + 1;
        }
        // Preserved separators stay escaped. UTF-8 and spaces were handled
        // in the first pass. Never turn malformed configuration into controls.
        if let Some(value) = escaped.filter(|v| full && v.is_ascii_graphic() && !matches!(*v, b'/' | b'\\')) {
            bytes[write] = value;
            read += 3;
        } else {
            bytes[write] = byte;
            read += 1;
        }
        write += 1;
    }
    bytes.truncate(write);
    *path = String::from_utf8(bytes).expect("only ASCII replacements and whole parameters were removed");
    invalid
}

#[inline]
fn needs_escape(b: u8) -> bool {
    const ESCAPE: [bool; 256] = {
        let mut table = [false; 256];
        let mut i = 0;
        while i < table.len() {
            table[i] = !matches!(i as u8, b'!' | b'$'..=b';' | b'=' | b'@'..=b'Z' | b'_' | b'a'..=b'z' | b'~');
            i += 1;
        }
        table
    };
    ESCAPE[b as usize]
}

/// Encode data that cannot appear literally in a URI path. Existing escapes are retained.
pub fn wire_path(logical: &str) -> Option<String> {
    let first = logical.bytes().position(needs_escape)?;
    Some(encode_wire(logical, first))
}

fn encode_wire(logical: &str, first: usize) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(logical.len() + 2);
    out.push_str(&logical[..first]);
    for byte in logical[first..].bytes() {
        if needs_escape(byte) {
            out.push('%');
            out.push(char::from(HEX[(byte >> 4) as usize]));
            out.push(char::from(HEX[(byte & 15) as usize]));
        } else {
            out.push(char::from(byte));
        }
    }
    out
}

/// The length consumed by a replacement can differ from its output length.
enum Replacement {
    Byte(u8),
    Scalar(char),
    Uppercase,
}

fn replacement(bytes: &[u8], cfg: &PathNormalizationConfig) -> Option<Replacement> {
    let value = escape_value(bytes)?;
    let decoded = match value {
        b'/' if matches!(cfg.encoded_slash, EncodedSlash::Separator | EncodedSlash::Redirect) => {
            Some(Replacement::Byte(b'/'))
        }
        b'\\'
            if matches!(
                cfg.encoded_backslash,
                EncodedBackslash::Separator | EncodedBackslash::Redirect
            ) =>
        {
            Some(Replacement::Byte(b'/'))
        }
        b'\\' if cfg.encoded_backslash == EncodedBackslash::Literal => Some(Replacement::Byte(b'\\')),
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => Some(Replacement::Byte(value)),
        b' ' if cfg.match_path != MatchPath::Normalized => Some(Replacement::Byte(value)),
        128.. if cfg.match_path != MatchPath::Normalized => escaped_scalar(bytes, value)
            .filter(|ch| !ch.is_control())
            .map(Replacement::Scalar),
        _ => None,
    };
    decoded
        .or_else(|| (bytes[1].is_ascii_lowercase() || bytes[2].is_ascii_lowercase()).then_some(Replacement::Uppercase))
}

#[derive(Default)]
struct Changes {
    logical: Option<usize>,
    wire: Option<usize>,
}

/// A plain request takes one scan. Literal compilation skips the wire check entirely.
/// A transform resumes at the first changed byte.
fn scan<const WIRE: bool>(path: &str, cfg: &PathNormalizationConfig) -> Changes {
    let bytes = path.as_bytes();
    let trim = cfg.remove_trailing_slash && bytes.len() > 1 && bytes.last() == Some(&b'/');
    // A branch-free reduction lets the compiler vectorize long object keys.
    // Only admit plain segment bytes here. Mixed paths use the full scanner.
    if WIRE && bytes.len() >= 64 && bytes[0] == b'/' {
        let mut special = false;
        for &b in &bytes[1..] {
            special |= !((b.is_ascii_alphanumeric()) | (b == b'-') | (b == b'_') | (b == b'/'));
        }
        if !special && (!cfg.merge_slashes || !path.contains("//")) {
            return Changes {
                logical: trim.then_some(bytes.len() - 1),
                wire: None,
            };
        }
    }
    let mut segment_start = 0;
    let mut changes = Changes::default();
    for (i, &byte) in bytes.iter().enumerate() {
        if WIRE && needs_escape(byte) && changes.wire.is_none() {
            changes.wire = Some(i);
        }
        let changed = match byte {
            b'/' => {
                let duplicate = i > 0 && i == segment_start;
                segment_start = i + 1;
                duplicate && cfg.merge_slashes
            }
            b'.' => {
                cfg.remove_dot_segments
                    && i == segment_start
                    && matches!(&bytes[i..], b"." | b".." | [b'.', b'/', ..] | [b'.', b'.', b'/', ..])
            }
            b';' => {
                matches!(cfg.path_parameters, PathParameters::StripAll | PathParameters::Servlet)
                    || (cfg.path_parameters == PathParameters::StripDotAndEmpty
                        && matches!(&bytes[segment_start..i], b"" | b"." | b".."))
            }
            b'\\' => cfg.backslash == Backslash::Separator,
            b'%' => {
                replacement(&bytes[i..], cfg).is_some()
                    || (cfg.match_path == MatchPath::FullyDecoded
                        && matches!(escape_value(&bytes[i..]), Some(value) if value.is_ascii_graphic() && !matches!(value, b'/' | b'\\')))
                    || (cfg.path_parameters == PathParameters::Servlet && escape_value(&bytes[i..]) == Some(b';'))
            }
            _ => false,
        };
        if changed {
            changes.logical = Some(i);
            break;
        }
    }
    if trim && changes.logical.is_none() {
        changes.logical = Some(bytes.len() - 1);
    }
    changes
}

/// The output cannot grow during normalization. Keep a single buffer for every stage.
fn transform(raw: &str, start: usize, cfg: &PathNormalizationConfig) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..start]);
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b';' && cfg.path_parameters == PathParameters::StripAll {
            i += bytes[i..].iter().position(|&c| c == b'/').unwrap_or(bytes.len() - i);
            continue;
        }
        if b == b'%' {
            if let Some(change) = replacement(&bytes[i..], cfg) {
                match change {
                    Replacement::Byte(value) => out.push(value),
                    Replacement::Scalar(ch) => {
                        out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                        i += 3 * (ch.len_utf8() - 1);
                    }
                    Replacement::Uppercase => out.extend_from_slice(&[
                        b'%',
                        bytes[i + 1].to_ascii_uppercase(),
                        bytes[i + 2].to_ascii_uppercase(),
                    ]),
                }
                i += 3;
                continue;
            }
        }
        out.push(if b == b'\\' && cfg.backslash == Backslash::Separator {
            b'/'
        } else {
            b
        });
        i += 1;
    }
    compact_segments(&mut out, cfg);
    String::from_utf8(out).expect("only complete UTF-8 spans and scalar replacements are retained")
}

/// Strip parameters on special segments after separator conversion. Merge before resolving
/// dots, so disabling merging preserves empty segments and makes them count for parent removal.
fn compact_segments(out: &mut Vec<u8>, cfg: &PathNormalizationConfig) {
    let mut read = 0;
    let mut write = 0;
    let mut segment_start = 0;
    while read < out.len() {
        let b = out[read];
        if b == b';'
            && cfg.path_parameters == PathParameters::StripDotAndEmpty
            && matches!(&out[segment_start..write], b"" | b"." | b"..")
        {
            read += out[read..].iter().position(|&c| c == b'/').unwrap_or(out.len() - read);
            continue;
        }
        if b == b'/' {
            if cfg.merge_slashes && write > 0 && segment_start == write {
                read += 1;
                continue;
            }
            segment_start = write + 1;
        }
        out[write] = b;
        read += 1;
        write += 1;
    }
    out.truncate(write);
    if cfg.remove_dot_segments {
        remove_dot_segments(out);
    }
}

/// RFC 3986 §5.2.4 with Edgion's terminal dot convention. Each parent segment scans
/// backwards only through bytes that are then discarded, keeping total work linear.
fn remove_dot_segments(out: &mut Vec<u8>) {
    let mut read = 0;
    let mut write = 0;
    while read < out.len() {
        let rest = &out[read..];
        if rest.starts_with(b"../") {
            read += 3;
        } else if rest.starts_with(b"./") || rest.starts_with(b"/./") {
            read += 2;
        } else if rest.starts_with(b"/../") || rest == b"/.." {
            write = out[..write].iter().rposition(|&b| b == b'/').unwrap_or(0);
            read += 3;
            if read == out.len() && write == 0 {
                out[0] = b'/';
                write = 1;
            }
        } else if rest == b"/." {
            if write == 0 {
                out[0] = b'/';
                write = 1;
            }
            break;
        } else if matches!(rest, b"." | b"..") {
            break;
        } else {
            let start = read + usize::from(out[read] == b'/');
            let end = out[start..]
                .iter()
                .position(|&b| b == b'/')
                .map_or(out.len(), |n| start + n);
            out.copy_within(read..end, write);
            write += end - read;
            read = end;
        }
    }
    out.truncate(write);
}

#[cfg(test)]
#[path = "../../tests/unit/path_normalization/normalize_test.rs"]
mod tests;
