use super::*;

fn separator_policy() -> PathNormalizationConfig {
    PathNormalizationConfig {
        encoded_slash: EncodedSlash::Separator,
        encoded_backslash: EncodedBackslash::Separator,
        backslash: Backslash::Separator,
        path_parameters: PathParameters::StripAll,
        ..Default::default()
    }
}

// ------------------------------------------------------------------
// Happy paths
// ------------------------------------------------------------------

#[test]
fn no_change_for_normalized_path() {
    assert_eq!(normalize_path("/api/users", &PathNormalizationConfig::default()), None);
    assert_eq!(normalize_path("/", &PathNormalizationConfig::default()), None);
    assert_eq!(normalize_path("", &PathNormalizationConfig::default()), None);
    assert_eq!(
        normalize_path("/api/users/123", &PathNormalizationConfig::default()),
        None
    );
}

#[test]
fn percent_decode_unreserved() {
    // %61 = 'a'
    assert_eq!(
        normalize_path("/%61dmin", &PathNormalizationConfig::default()),
        Some("/admin".to_string())
    );
    // %2D = '-'
    assert_eq!(
        normalize_path("/foo%2Dbar", &PathNormalizationConfig::default()),
        Some("/foo-bar".to_string())
    );
    // %5F = '_'
    assert_eq!(
        normalize_path("/foo%5Fbar", &PathNormalizationConfig::default()),
        Some("/foo_bar".to_string())
    );
    // %7E = '~'
    assert_eq!(
        normalize_path("/foo%7Ebar", &PathNormalizationConfig::default()),
        Some("/foo~bar".to_string())
    );
    // %2E = '.'
    assert_eq!(
        normalize_path("/foo%2Ebar", &PathNormalizationConfig::default()),
        Some("/foo.bar".to_string())
    );
}

#[test]
fn percent_decode_slash_and_backslash() {
    assert_eq!(
        normalize_path("/admin%2Fextra", &separator_policy()),
        Some("/admin/extra".to_string())
    );
    assert_eq!(
        normalize_path("/admin%5Cextra", &separator_policy()),
        Some("/admin/extra".to_string())
    );
}

#[test]
fn backslashes_are_separators_before_merging_and_dot_removal() {
    let cfg = separator_policy();
    for (raw, expected) in [
        (r"/public/..\admin", "/admin"),
        ("/public/..%5Cadmin", "/admin"),
        (r"/public%5c%2e%2E\admin", "/admin"),
        (r"/a\./b%5C%2F\c\", "/a/b/c/"),
        (r"/a\..", "/"),
        (r"/café\ñ", "/café/ñ"),
        ("/a;ignored%5Cb/c", "/a/c"),
    ] {
        assert!(needs_normalization(raw, &cfg), "{raw}");
        assert_eq!(normalize_path(raw, &cfg).as_deref(), Some(expected), "{raw}");
        assert_eq!(normalize_config_path(raw, &cfg), expected, "{raw}");
        assert_eq!(normalize_path(expected, &cfg), None, "{expected}");
    }
    assert_eq!(normalize_path("/a%255Cb", &cfg), None);
    assert!(!has_invalid_percent_encoding("/a%255Cb"));
    assert!(!contains_escaped_slash(r"/a\b"));
}

#[test]
fn reserved_chars_kept_encoded() {
    // Reserved / sub-delim chars are not in the decode whitelist, so the path is
    // unchanged by normalization: normalize_path returns None (contract), while
    // normalize_config_path keeps the bytes encoded.
    let cfg = PathNormalizationConfig::default();
    // %3F = '?'
    assert_eq!(normalize_path("/path%3Fquery", &cfg), None);
    assert!(normalize_config_path("/path%3Fquery", &cfg).contains("%3F"));
    // %23 = '#'
    assert_eq!(normalize_path("/path%23frag", &cfg), None);
    assert!(normalize_config_path("/path%23frag", &cfg).contains("%23"));
    // sub-delim %21 = '!'
    assert_eq!(normalize_path("/path%21x", &cfg), None);
    assert!(normalize_config_path("/path%21x", &cfg).contains("%21"));
}

#[test]
fn merge_double_slash() {
    assert_eq!(
        normalize_path("/foo//bar", &PathNormalizationConfig::default()),
        Some("/foo/bar".to_string())
    );
    assert_eq!(
        normalize_path("/foo///bar", &PathNormalizationConfig::default()),
        Some("/foo/bar".to_string())
    );
    assert_eq!(
        normalize_path("//", &PathNormalizationConfig::default()),
        Some("/".to_string())
    );
}

#[test]
fn remove_dot_segments_basic() {
    assert_eq!(
        normalize_path("/foo/./bar", &PathNormalizationConfig::default()),
        Some("/foo/bar".to_string())
    );
    assert_eq!(
        normalize_path("/foo/../bar", &PathNormalizationConfig::default()),
        Some("/bar".to_string())
    );
    assert_eq!(
        normalize_path("/foo/bar/.", &PathNormalizationConfig::default()),
        Some("/foo/bar".to_string())
    );
    assert_eq!(
        normalize_path("/foo/bar/..", &PathNormalizationConfig::default()),
        Some("/foo".to_string())
    );
}

#[test]
fn does_not_misinterpret_dotdot_prefix() {
    // /foo/..bar must NOT be treated as parent-traversal
    assert_eq!(normalize_path("/foo/..bar", &PathNormalizationConfig::default()), None);
    assert_eq!(normalize_path("/foo/.bar", &PathNormalizationConfig::default()), None);
}

#[test]
fn strip_path_parameters_basic() {
    assert_eq!(
        normalize_path("/admin;jsessionid=x", &separator_policy()),
        Some("/admin".to_string())
    );
    assert_eq!(
        normalize_path("/api/users;v=1/data;type=json", &separator_policy()),
        Some("/api/users/data".to_string())
    );
}

#[test]
fn dotdot_with_path_parameter() {
    // /admin/..;/secret → strip param → /admin/../secret → dot-segment → /secret
    assert_eq!(
        normalize_path("/admin/..;jsessionid=x/secret", &PathNormalizationConfig::default()),
        Some("/secret".to_string())
    );
    assert_eq!(
        normalize_path("/admin/..;/secret", &PathNormalizationConfig::default()),
        Some("/secret".to_string())
    );
}

#[test]
fn encoded_dotdot_traversal() {
    // %2E%2E = '..' after decode, then dot-segment processing → /secret
    assert_eq!(
        normalize_path("/admin/%2E%2E/secret", &PathNormalizationConfig::default()),
        Some("/secret".to_string())
    );
}

#[test]
fn combined_attack_variants() {
    // /admin%2F%2F../etc → decode %2F → /admin///../etc → merge → /admin/../etc → /etc
    assert_eq!(
        normalize_path("/admin%2F%2F../etc", &separator_policy()),
        Some("/etc".to_string())
    );
}

// ------------------------------------------------------------------
// Edge cases
// ------------------------------------------------------------------

#[test]
fn invalid_hex_preserved() {
    // Invalid / truncated `%` sequences are kept as literals, so the path is
    // unchanged by normalization → normalize_path returns None (contract).
    let cfg = PathNormalizationConfig::default();
    // %XY where Y is not hex
    assert_eq!(normalize_path("/admin%XY/x", &cfg), None);
    // % at end of path
    assert_eq!(normalize_path("/admin%", &cfg), None);
    // % followed by single hex digit only
    assert_eq!(normalize_path("/admin%2", &cfg), None);
}

#[test]
fn overlong_utf8_preserved_encoded() {
    // %C0%80 = overlong encoding of NUL — not in eligible whitelist, so the
    // bytes stay encoded and the path is unchanged → normalize_path returns None
    // (contract). normalize_config_path keeps the encoded bytes (asserted below).
    let cfg = PathNormalizationConfig::default();
    assert_eq!(normalize_path("/admin/%C0%80/secret", &cfg), None);
    let r = normalize_config_path("/admin/%C0%80/secret", &cfg);
    assert!(
        r.contains("%C0") || r.contains("%c0"),
        "overlong bytes must remain encoded, got: {r}"
    );
    assert!(r.contains("%80"), "overlong bytes must remain encoded, got: {r}");
}

#[test]
fn double_encoding_decoded_once_only() {
    // %25 is retained, so a single pass cannot produce dot segments here.
    let cfg = PathNormalizationConfig::default();
    assert_eq!(normalize_path("/admin/%252E%252E/secret", &cfg), None);
    // normalize_config_path must NOT recursively decode; %25 stays encoded.
    let r = normalize_config_path("/admin/%252E%252E/secret", &cfg);
    assert!(
        !r.starts_with("/secret"),
        "double-encoded dots must NOT be recursively decoded, got: {r}"
    );
    assert!(r.contains("%25"), "percent literal (%25) must stay encoded, got: {r}");
}

#[test]
fn has_invalid_percent_encoding_valid_paths() {
    assert!(!has_invalid_percent_encoding("/admin"));
    assert!(!has_invalid_percent_encoding("/api/users/123"));
    assert!(!has_invalid_percent_encoding("/%61dmin")); // valid ASCII decode
}

#[test]
fn has_invalid_percent_encoding_invalid_hex() {
    assert!(has_invalid_percent_encoding("/%XY/x"));
    assert!(has_invalid_percent_encoding("/admin%"));
    assert!(has_invalid_percent_encoding("/admin%2"));
}

#[test]
fn has_invalid_percent_encoding_overlong_utf8() {
    // %C0%80 decodes to bytes that are invalid UTF-8
    assert!(has_invalid_percent_encoding("/%C0%80"));
}

#[test]
fn contains_escaped_slash_detection() {
    assert!(contains_escaped_slash("/admin%2F"));
    assert!(contains_escaped_slash("/admin%2f")); // lowercase
    assert!(contains_escaped_slash("/admin%5C"));
    assert!(contains_escaped_slash("/admin%5c")); // lowercase
    assert!(!contains_escaped_slash("/admin"));
    assert!(!contains_escaped_slash("/admin%21")); // '!' not a slash
}

#[test]
fn empty_and_root_paths_not_normalized() {
    assert_eq!(normalize_path("", &PathNormalizationConfig::default()), None);
    assert_eq!(normalize_path("/", &PathNormalizationConfig::default()), None);
}

#[test]
fn needs_normalization_negative_cases() {
    assert!(!needs_normalization("/api/users", &PathNormalizationConfig::default()));
    // /foo/..bar must NOT trigger (the `/../` check is used, not `/..`)
    assert!(!needs_normalization("/foo/..bar", &PathNormalizationConfig::default()));
    // /foo/.bar must NOT trigger
    assert!(!needs_normalization("/foo/.bar", &PathNormalizationConfig::default()));
    assert!(!needs_normalization("", &PathNormalizationConfig::default()));
    assert!(!needs_normalization("/", &PathNormalizationConfig::default()));
    // A `%` that does not decode must NOT trigger the allocating pipeline:
    // invalid hex, truncated tails, non-decodable reserved/overlong bytes,
    // and double-encoded percents are all inert under `normalize_config_path`.
    let cfg = PathNormalizationConfig::default();
    assert!(!needs_normalization("/admin%XY/x", &cfg)); // invalid hex
    assert!(!needs_normalization("/admin%", &cfg)); // bare `%`
    assert!(!needs_normalization("/admin%2", &cfg)); // truncated tail
    assert!(!needs_normalization("/path%3Fquery", &cfg)); // %3F = '?' (reserved)
    assert!(!needs_normalization("/admin/%C0%80/secret", &cfg)); // overlong UTF-8
    assert!(!needs_normalization("/admin/%252E%252E/secret", &cfg)); // %25 = '%'
}

#[test]
fn needs_normalization_positive_cases() {
    assert!(needs_normalization("/%61dmin", &separator_policy())); // %
    assert!(needs_normalization("/admin;session", &separator_policy())); // ;
    assert!(needs_normalization("/foo//bar", &separator_policy())); // //
    assert!(needs_normalization("/foo/./bar", &separator_policy())); // /./
    assert!(needs_normalization("/foo/../bar", &separator_policy())); // /../
    assert!(needs_normalization("/foo/.", &separator_policy())); // ends_with /.
    assert!(needs_normalization("/foo/..", &separator_policy()));
    // ends_with /..
}

#[test]
fn has_decodable_percent_matches_decoder() {
    let cfg = separator_policy();
    for input in ["/%61dmin", "/admin%2Fextra", "/foo%2Ebar", "%%41"] {
        assert!(needs_normalization(input, &cfg));
        assert_ne!(normalize_config_path(input, &cfg), input);
    }
    for input in [
        "/admin%XY/x",
        "/admin%",
        "/admin%2",
        "/path%3Fquery",
        "/%C0%80",
        "/admin/%252E%252E/secret",
        "/api/users",
    ] {
        assert!(!needs_normalization(input, &cfg));
        assert_eq!(normalize_config_path(input, &cfg), input);
    }
}

// ------------------------------------------------------------------
// normalize_config_path internal steps
// ------------------------------------------------------------------

#[test]
fn strip_then_decode_then_merge_then_dot() {
    // Verify that the order is: strip → decode → merge → dot-segment.
    // /admin%2F%2F../etc  → step1: no `;` → /admin%2F%2F../etc
    //                     → step2: %2F→/ → /admin///../etc
    //                     → step3: merge → /admin/../etc
    //                     → step4: dot  → /etc
    assert_eq!(normalize_config_path("/admin%2F%2F../etc", &separator_policy()), "/etc");
}

#[test]
fn overlong_utf8_fallback_in_normalize_config_path() {
    // Invalid UTF-8 remains escaped under Normalized matching.
    let result = normalize_config_path("/x/%C0%80/y", &PathNormalizationConfig::default());
    assert!(result.contains("%C0") || result.contains("%c0"));
}

#[test]
fn path_parameter_with_encoded_segment() {
    // StripAll discards the parameter before it can introduce a new separator.
    assert_eq!(
        normalize_config_path("/api/users;v=1%2F/data", &separator_policy()),
        "/api/users/data"
    );
}

#[test]
fn root_traversal_clamped() {
    // Going above root stays at root
    assert_eq!(
        normalize_config_path("/../../etc/passwd", &PathNormalizationConfig::default()),
        "/etc/passwd"
    );
}

// ----------------------------------------------------------------------
// Trailing-slash preservation
// ----------------------------------------------------------------------
// Operator may distinguish `/admin/` from `/admin` semantically. The
// normalization layer must NOT strip a trailing `/` that came from
// legitimate input (after merge_slashes). It MUST still strip when the
// trailing `/` is the byproduct of consuming a terminal `/.` or `/..`.

#[test]
fn merge_slashes_preserves_trailing_slash() {
    // `/admin//` → merge to `/admin/`; trailing `/` must survive
    assert_eq!(
        normalize_path("/admin//", &PathNormalizationConfig::default()),
        Some("/admin/".to_string())
    );
    // `/admin///` → merge to `/admin/`; same
    assert_eq!(
        normalize_path("/admin///", &PathNormalizationConfig::default()),
        Some("/admin/".to_string())
    );
    // `/foo//bar/` (mid-double + trailing) → `/foo/bar/`
    assert_eq!(
        normalize_path("/foo//bar/", &PathNormalizationConfig::default()),
        Some("/foo/bar/".to_string())
    );
}

#[test]
fn mid_string_dot_segments_preserve_trailing_slash() {
    // `/foo/./bar/` → `/foo/bar/` — mid `/./` resolves but does NOT strip trailing `/`
    assert_eq!(
        normalize_path("/foo/./bar/", &PathNormalizationConfig::default()),
        Some("/foo/bar/".to_string())
    );
    // `/foo/bar/../` → `/foo/` — mid `/../` resolves but trailing `/` is part of input
    assert_eq!(
        normalize_path("/foo/bar/../", &PathNormalizationConfig::default()),
        Some("/foo/".to_string())
    );
}

#[test]
fn terminal_dot_segments_strip_trailing_slash() {
    // `/foo/.` → `/foo` (terminal `/.` consumed; trailing `/` stripped) — existing behavior
    assert_eq!(
        normalize_path("/foo/.", &PathNormalizationConfig::default()),
        Some("/foo".to_string())
    );
    // `/foo/..` → `/` (pop_last + strip trailing) — output is `/`, len <=1 so untouched
    assert_eq!(
        normalize_path("/foo/..", &PathNormalizationConfig::default()),
        Some("/".to_string())
    );
    // `/foo/bar/.` → `/foo/bar` (existing behavior preserved)
    assert_eq!(
        normalize_path("/foo/bar/.", &PathNormalizationConfig::default()),
        Some("/foo/bar".to_string())
    );
    // `/foo/bar/..` → `/foo` (existing behavior preserved)
    assert_eq!(
        normalize_path("/foo/bar/..", &PathNormalizationConfig::default()),
        Some("/foo".to_string())
    );
}

#[test]
fn combined_terminal_dot_after_merge_slashes() {
    // `/admin//foo/.` → merge to `/admin/foo/.` → terminal `/.` consumed → `/admin/foo`
    assert_eq!(
        normalize_path("/admin//foo/.", &PathNormalizationConfig::default()),
        Some("/admin/foo".to_string())
    );
}

#[test]
fn percent_decoded_double_slash_preserves_trailing() {
    // `/admin%2F` → decode `%2F`=`/` → `/admin/` → no terminal dot → preserve
    assert_eq!(
        normalize_path("/admin%2F", &separator_policy()),
        Some("/admin/".to_string())
    );
}

#[test]
fn preserve_path_parameters_keeps_param_literal() {
    let cfg = PathNormalizationConfig {
        path_parameters: PathParameters::Preserve,
        ..Default::default()
    };
    // ;param segment is kept verbatim; dot-segment / merge_slashes / decode still work normally
    assert_eq!(normalize_path("/api/users;v=1/data", &cfg), None);
    // % still triggers normalization but ;param is not stripped
    assert_eq!(
        normalize_path("/%61pi/users;v=1/data", &cfg),
        Some("/api/users;v=1/data".to_string())
    );
}

#[test]
fn preserve_path_parameters_documents_bypass_scope_removal() {
    // Preserving parameters keeps the entire segment as data, including its leading dots.
    let cfg = PathNormalizationConfig {
        path_parameters: PathParameters::Preserve,
        ..Default::default()
    };
    assert_eq!(normalize_path("/admin/..;/secret", &cfg), None);
}

#[test]
fn strip_all_strips_ordinary_parameters() {
    let cfg = separator_policy();
    assert_eq!(
        normalize_path("/api/users;v=1/data", &cfg),
        Some("/api/users/data".to_string())
    );
}

#[test]
fn preserve_path_parameters_only_param_no_other_triggers() {
    // Path containing only `;param` (no %, no //, no /../) under preserve=true
    // should pass through unchanged — `needs_normalization` short-circuits to None
    // because `;` no longer triggers normalization in preserve mode.
    let cfg = PathNormalizationConfig {
        path_parameters: PathParameters::Preserve,
        ..Default::default()
    };
    assert_eq!(normalize_path("/api/users;v=1/data", &cfg), None);
    assert_eq!(normalize_path("/admin;jsessionid=x", &cfg), None);
}

#[test]
fn normalize_output_is_always_a_valid_uri_path() {
    // Defensive corpus test (spec §14, addresses parse failure path):
    // Every forwarded output of normalize_views() must be parseable as `http::Uri`
    // (path component) without error. If a future normalize change ever emits
    // a byte sequence that http::Uri rejects, this test catches it before
    // production users see a 500 from the upstream_peer single-point block.
    let cfg = PathNormalizationConfig::default();
    let inputs: &[&str] = &[
        "/%61dmin/data",
        "/admin//x",
        "/admin/../secret",
        "/admin/..;jsessionid=abc/secret",
        "/admin/%2E%2E/secret",
        "/admin%2F%2F../etc",
        "/api/users;v=1/data",
        "/admin/.",
        "/admin/..",
        "//",
        "/foo/./bar",
        "/foo/bar/.",
        "/admin%2Fextra",
        "/admin%5Cextra",
        "/.well-known/acme-challenge/abc",
    ];
    for input in inputs {
        let (key, wire) = normalize_views(input, &cfg);
        let composed = wire.as_deref().or(key.as_deref()).unwrap_or(input);
        composed.parse::<http::Uri>().unwrap_or_else(|e| {
            panic!("normalize output {composed:?} (from input {input:?}) failed http::Uri parse: {e}")
        });
    }
}

#[test]
fn direct_pipeline_preserves_relative_dot_segment_semantics() {
    let cfg = PathNormalizationConfig::default();
    for (input, expected) in [
        (".", ""),
        ("..", ""),
        ("./", ""),
        ("../", ""),
        ("./a", "a"),
        ("../a", "a"),
        ("a/..", "/"),
        ("..;/a", "a"),
        ("%2E%2E/a", "a"),
    ] {
        assert_eq!(normalize_config_path(input, &cfg), expected, "{input}");
    }
}

#[test]
fn stage_transitions_preserve_utf8_and_removed_escape_semantics() {
    let cfg = separator_policy();
    for (input, expected) in [
        ("/café;%2F/%2E%2E/é//", "/é/"),
        ("/café/.hidden/%61", "/café/.hidden/a"),
        ("./é/%2E%2E/café", "/café"),
        ("/é;drop%61/ñ", "/é/ñ"),
        ("/é;%2F%2E%2E", "/é"),
    ] {
        assert_eq!(normalize_config_path(input, &cfg), expected, "{input}");
    }
}

#[test]
fn default_views_share_ordinary_paths_and_keep_backslash_as_data() {
    let cfg = PathNormalizationConfig::default();
    for path in ["/api/users", "/a%2Fb", "/a;v=1", "/a/.hidden", "/a%252F", "/%20/%C3%A9"] {
        assert_eq!(normalize_views(path, &cfg), (None, None), "{path}");
    }
    assert_eq!(normalize_views("/a%2fb", &cfg), (Some("/a%2Fb".into()), None));
    assert_eq!(normalize_views(r"/a\b", &cfg), (None, Some("/a%5Cb".into())));
    assert!(!needs_normalization(r"/a\b", &cfg));
    assert_eq!(
        normalize_views("/a%5cb", &cfg),
        (Some(r"/a\b".into()), Some("/a%5Cb".into()))
    );
    assert_eq!(normalize_views("/café", &cfg), (None, Some("/caf%C3%A9".into())));
    assert_eq!(normalize_views("/a%5c/../b", &cfg), (Some("/b".into()), None));
}

#[test]
fn independently_control_encoded_and_raw_backslashes() {
    let cfg = PathNormalizationConfig {
        backslash: Backslash::Separator,
        ..Default::default()
    };
    assert_eq!(normalize_config_path(r"/a%5Cb\c", &cfg), r"/a\b/c");
    let cfg = PathNormalizationConfig {
        encoded_backslash: EncodedBackslash::Preserve,
        ..cfg
    };
    assert_eq!(normalize_config_path(r"/a%5cb\c", &cfg), "/a%5Cb/c");
}

#[test]
fn action_checks_original_path_and_reject_takes_precedence() {
    let cfg = PathNormalizationConfig {
        path_parameters: PathParameters::StripAll,
        encoded_slash: EncodedSlash::Redirect,
        encoded_backslash: EncodedBackslash::Reject,
        backslash: Backslash::Reject,
        ..Default::default()
    };
    for s in ["/a%5c", "/a%2F%5C", "/a;x=%5C", r"/a\b", "/a%2f%XY", "/a%2f%00"] {
        assert_eq!(path_action(s, &cfg), PathAction::Reject, "{s}");
    }
    assert_eq!(path_action("/a%252F", &cfg), PathAction::Continue);
    assert_eq!(path_action("/a%2fb", &cfg), PathAction::Redirect);
    assert_eq!(normalize_config_path("/a%2fb", &cfg), "/a/b");
    let cfg = PathNormalizationConfig {
        encoded_slash: EncodedSlash::Reject,
        encoded_backslash: EncodedBackslash::Redirect,
        ..cfg
    };
    assert_eq!(path_action("/a%2fb", &cfg), PathAction::Reject);
    assert_eq!(path_action("/a%5cb", &cfg), PathAction::Redirect);
    assert_eq!(normalize_config_path("/a%5cb", &cfg), "/a/b");
}

#[test]
fn decoded_match_retains_reserved_and_serializes_escaped_wire() {
    let cfg = PathNormalizationConfig {
        match_path: MatchPath::Decoded,
        ..Default::default()
    };
    let raw = "/a%20b/%c3%a9/%E2%82%AC/%3B%3F%23%25%2F%5C";
    assert_eq!(path_action(raw, &cfg), PathAction::Continue);
    assert_eq!(
        normalize_views(raw, &cfg),
        (
            Some(r"/a b/é/€/%3B%3F%23%25%2F\".into()),
            Some("/a%20b/%C3%A9/%E2%82%AC/%3B%3F%23%25%2F%5C".into())
        )
    );
    for bad in [
        "/%C0%80",
        "/%E2%82",
        "/%C3x",
        "/%XY",
        "/%00",
        "/%7F",
        "/%C2%80",
        "/%ED%A0%80",
    ] {
        assert_eq!(path_action(bad, &cfg), PathAction::Reject, "{bad}");
    }
    let cfg = PathNormalizationConfig {
        reject_invalid_percent_encoding: true,
        ..Default::default()
    };
    assert_eq!(path_action("/%XY", &cfg), PathAction::Reject);
    assert_eq!(path_action("/%C3%A9", &cfg), PathAction::Continue);
}

#[test]
fn merge_and_dot_segment_switches_are_independent() {
    for (merge_slashes, remove_dot_segments, expected) in [
        (true, true, "/b"),
        (false, true, "/a/b"),
        (true, false, "/a/../b"),
        (false, false, "/a//../b"),
    ] {
        let cfg = PathNormalizationConfig {
            merge_slashes,
            remove_dot_segments,
            ..Default::default()
        };
        assert_eq!(normalize_config_path("/a//../b", &cfg), expected);
    }
    let cfg = PathNormalizationConfig {
        merge_slashes: false,
        ..Default::default()
    };
    assert_eq!(normalize_config_path("/a///./b//", &cfg), "/a///b//");
    assert_eq!(normalize_config_path("/a//b/..", &cfg), "/a/");
}

#[test]
fn strip_special_parameters_after_separator_and_dot_decoding() {
    let cfg = PathNormalizationConfig {
        encoded_slash: EncodedSlash::Separator,
        ..Default::default()
    };
    assert_eq!(
        normalize_config_path("/a;p=1/;e/%2E;v/b%2F..;x/c;d", &cfg),
        "/a;p=1/c;d"
    );
    assert_eq!(normalize_config_path("/a%3Bparam/%2E%3Bx", &cfg), "/a%3Bparam/.%3Bx");
    assert_eq!(normalize_config_path("/a/;p%2Fb", &cfg), "/a/b");
    assert_eq!(normalize_config_path("/a/;p%2Fb", &separator_policy()), "/a/");
}

#[test]
fn literal_policy_preserves_config_matching_across_entry_actions() {
    for encoded_slash in [
        EncodedSlash::Separator,
        EncodedSlash::Preserve,
        EncodedSlash::Reject,
        EncodedSlash::Redirect,
    ] {
        for encoded_backslash in [
            EncodedBackslash::Literal,
            EncodedBackslash::Preserve,
            EncodedBackslash::Reject,
            EncodedBackslash::Redirect,
            EncodedBackslash::Separator,
        ] {
            let cfg = PathNormalizationConfig {
                encoded_slash,
                encoded_backslash,
                backslash: Backslash::Reject,
                reject_invalid_percent_encoding: true,
                forward_path: super::super::ForwardPath::Raw,
                ..Default::default()
            };
            let key = cfg.literal_policy();
            assert_eq!(key, key.literal_policy());
            for raw in [r"/a%2fb%5cc\d", "/%2F../%5C", "/%5c%2f%20", "/a;x/b"] {
                assert_eq!(normalize_config_path(raw, &cfg), normalize_config_path(raw, &key));
            }
        }
    }
}

#[test]
fn long_plain_paths_skip_only_identity_transformations() {
    let cfg = PathNormalizationConfig::default();
    for len in [62, 63, 64, 255] {
        let base = format!("/{}", "a".repeat(len));
        assert_eq!(normalize_views(&base, &cfg), (None, None));
        let repeated = format!("{base}//b");
        assert_eq!(normalize_views(&repeated, &cfg).0.unwrap(), format!("{base}/b"));
        assert_eq!(
            normalize_views(
                &repeated,
                &PathNormalizationConfig {
                    merge_slashes: false,
                    ..cfg
                }
            ),
            (None, None)
        );
        assert_eq!(normalize_views(&format!("{base}/../b"), &cfg).0.as_deref(), Some("/b"));
        assert_eq!(
            normalize_views(&format!("{base}%5C"), &cfg).1.unwrap(),
            format!("{base}%5C")
        );
    }
}

#[test]
fn remove_trailing_slash_only_changes_the_suffix_and_preserves_root() {
    let cfg = PathNormalizationConfig {
        remove_trailing_slash: true,
        merge_slashes: false,
        encoded_slash: EncodedSlash::Separator,
        ..Default::default()
    };
    for (raw, expected) in [
        ("/", "/"),
        ("///", "/"),
        ("*", "*"),
        ("", ""),
        ("/api/", "/api"),
        ("/api//users///", "/api//users"),
        ("/api/a/../", "/api"),
        ("/api%2f", "/api"),
        ("/api/;v", "/api"),
    ] {
        assert_eq!(normalize_config_path(raw, &cfg), expected);
        let (key, wire) = normalize_entry_views(raw, &cfg).unwrap();
        assert_eq!(key.as_deref().unwrap_or(raw), expected);
        assert!(wire.is_none());
    }
    let long = format!("/api/{}/", "a".repeat(96));
    assert_eq!(normalize_views(&long, &cfg).0.unwrap(), long.trim_end_matches('/'));
    assert_eq!(normalize_path("/api/", &Default::default()), None);
}

#[test]
fn fully_decoded_keeps_wire_delimiters_and_obeys_separator_policy() {
    let mut cfg = PathNormalizationConfig {
        match_path: MatchPath::FullyDecoded,
        ..Default::default()
    };
    for (raw, expected, forwarded) in [
        ("/a%3Fb%23c%25", "/a?b#c%", "/a%3Fb%23c%25"),
        ("/%252F/%252e/%253B", "/%2F/%2e/%3B", "/%252F/%252e/%253B"),
        ("/a%26b%3Dc%2B%40%3B", "/a&b=c+@;", "/a%26b%3Dc%2B%40%3B"),
        ("/a%2fb%5cc", r"/a%2Fb\c", "/a%2Fb%5Cc"),
        ("/%C3%A9%20%3F", "/é ?", "/%C3%A9%20%3F"),
    ] {
        assert_eq!(path_action(raw, &cfg), PathAction::Continue);
        let (key, wire) = normalize_entry_views(raw, &cfg).unwrap();
        assert_eq!(key.as_deref(), Some(expected));
        assert_eq!(wire.as_deref().unwrap_or(expected), forwarded);
        assert_eq!(normalize_config_path(raw, &cfg), expected);
    }
    cfg.encoded_slash = EncodedSlash::Separator;
    cfg.encoded_backslash = EncodedBackslash::Preserve;
    assert_eq!(normalize_config_path("/a%2fb%5cc%3F", &cfg), "/a/b%5Cc?");
    assert_eq!(normalize_radix_pattern("/a%2f%3aid/:id", &cfg).unwrap(), "/a/::id/:id");
    assert_eq!(normalize_config_path("/a%2f%3aid/:id", &cfg), "/a/:id/:id");
    for raw in ["/a%", "/%7F", "/%00", "/%ff", "/%C2%80", "/a\n", "/%C3"] {
        assert_eq!(path_action(raw, &cfg), PathAction::Reject);
    }
}

#[test]
fn servlet_removes_parameters_only_from_the_matching_view() {
    let mut cfg = PathNormalizationConfig {
        path_parameters: PathParameters::Servlet,
        remove_trailing_slash: true,
        ..Default::default()
    };
    for (raw, expected, forwarded) in [
        ("/a;x=1/b;y=2/", "/a/b", "/a;x=1/b;y=2"),
        ("/a%3bjsessionid=1/b", "/a/b", "/a%3Bjsessionid=1/b"),
        ("/a/;v", "/a", "/a/;v"),
        ("/;v", "/", "/;v"),
        ("/a//%62;v", "/a/b", "/a/b;v"),
    ] {
        let (key, wire) = normalize_entry_views(raw, &cfg).unwrap();
        assert_eq!(key.as_deref(), Some(expected));
        assert_eq!(wire.as_deref(), Some(forwarded));
        assert_eq!(normalize_config_path(raw, &cfg), expected);
    }
    for mode in [MatchPath::Normalized, MatchPath::Decoded, MatchPath::FullyDecoded] {
        cfg.match_path = mode;
        for raw in [
            "/.;x",
            "/a/..;x/b",
            "/a/;v/b",
            "/a/;v/",
            "/%2e%3Bx",
            "/%252e;x",
            "/%252E%252e;x",
        ] {
            assert_eq!(
                normalize_entry_views(raw, &cfg),
                Err(InvalidPathParameters),
                "{raw} {mode:?}"
            );
        }
    }
    let raw = "/api/v%3F1;sid=2/%252F%3Bv=3/";
    let (key, wire) = normalize_entry_views(raw, &cfg).unwrap();
    assert_eq!(key.as_deref(), Some("/api/v?1/%2F"));
    assert_eq!(wire.as_deref(), Some("/api/v%3F1;sid=2/%252F%3Bv=3"));
}

#[test]
fn retained_escapes_use_uppercase_without_decoding_reserved_bytes() {
    let cfg = PathNormalizationConfig::default();
    let canonical = "/files/a%3Ab/%C3%A9/%2B/%2F/%253a/%zz";
    assert_eq!(
        normalize_config_path("/files/a%3ab/%c3%a9/%2b/%2f/%253a/%zz", &cfg),
        canonical
    );
    assert_eq!(normalize_views(canonical, &cfg), (None, None));
    for mode in [MatchPath::Normalized, MatchPath::Decoded] {
        let cfg = PathNormalizationConfig {
            match_path: mode,
            ..cfg
        };
        assert_eq!(normalize_radix_pattern("/files/a%3ab", &cfg).unwrap(), "/files/a%3Ab");
        assert_eq!(
            normalize_views("/files/a%3ab", &cfg),
            (Some("/files/a%3Ab".into()), None)
        );
        assert_ne!(normalize_config_path("/files/a:b", &cfg), "/files/a%3Ab");
    }
    let cfg = PathNormalizationConfig {
        match_path: MatchPath::FullyDecoded,
        ..cfg
    };
    assert_eq!(
        normalize_views("/%3a%3f", &cfg),
        (Some("/:?".into()), Some("/%3A%3F".into()))
    );
}

#[test]
fn encoded_character_rejection_is_selective_single_pass_and_precedes_redirect() {
    use super::super::EncodedCharacter::*;
    for (kind, code) in [
        (Null, "00"),
        (Semicolon, "3b"),
        (Percent, "25"),
        (QuestionMark, "3f"),
        (Hash, "23"),
    ] {
        let cfg = PathNormalizationConfig {
            reject_encoded_characters: vec![kind].try_into().unwrap(),
            encoded_slash: EncodedSlash::Redirect,
            path_parameters: PathParameters::StripAll,
            ..Default::default()
        };
        for c in ["00", "3b", "25", "3f", "23"] {
            let raw = format!("/a;x=%{c}/b");
            assert_eq!(path_action(&raw, &Default::default()), PathAction::Continue);
            let expected = if c == code {
                PathAction::RejectEncodedCharacter
            } else {
                PathAction::Continue
            };
            assert_eq!(path_action(&raw, &cfg), expected);
            assert_eq!(path_action(&raw.to_ascii_uppercase(), &cfg), expected);
        }
        assert_eq!(
            path_action(&format!("/%2F%{code}"), &cfg),
            PathAction::RejectEncodedCharacter
        );
        assert_eq!(path_action("/a;b", &cfg), PathAction::Continue);
        assert_eq!(
            path_action("/%253B", &cfg),
            if code == "25" {
                PathAction::RejectEncodedCharacter
            } else {
                PathAction::Continue
            }
        );
    }
}

#[test]
fn raw_matches_exact_current_spelling_with_independent_wire_and_entry_actions() {
    let cfg = PathNormalizationConfig {
        match_path: MatchPath::Raw,
        encoded_slash: EncodedSlash::Redirect,
        encoded_backslash: EncodedBackslash::Reject,
        remove_trailing_slash: true,
        path_parameters: PathParameters::StripAll,
        reject_invalid_percent_encoding: true,
        ..Default::default()
    };
    let raw = "/items//./%41%3a;v=1/";
    assert!(!needs_normalization(raw, &cfg));
    assert_eq!(normalize_config_path(raw, &cfg), raw);
    assert_eq!(normalize_radix_pattern(raw, &cfg), None);
    assert_eq!(
        normalize_entry_views(raw, &cfg).unwrap(),
        (None, Some("/items/A%3A".into()))
    );
    assert_eq!(normalize_views("/items", &cfg), (None, None));
    assert_eq!(path_action("/a%5Cb", &cfg), PathAction::Reject);
    assert_eq!(path_action("/a%xy", &cfg), PathAction::Reject);
    assert_eq!(path_action("/a%2fb", &cfg), PathAction::Redirect);
    assert_eq!(normalize_views("/a%2fb", &cfg), (None, Some("/a/b".into())));
    assert_eq!(
        cfg.literal_policy(),
        PathNormalizationConfig {
            match_path: MatchPath::Raw,
            ..Default::default()
        }
    );
}
