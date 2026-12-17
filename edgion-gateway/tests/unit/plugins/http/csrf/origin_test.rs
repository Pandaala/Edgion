use super::*;

fn headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-proto", "https".parse().unwrap());
    headers.insert("x-forwarded-host", "api.example.com".parse().unwrap());
    headers.insert("x-forwarded-port", "443".parse().unwrap());
    headers
}

fn policy(require_origin: bool) -> OriginPolicy {
    OriginPolicy::compile(&CsrfOriginPolicy {
        additional_origins: vec!["https://app.example.com".into()],
        require_origin,
    })
    .unwrap()
}

#[test]
fn missing_is_distinct_from_invalid_or_conflicting_evidence() {
    let same = "https://API.example.com:443";
    let app = "https://app.example.com";
    for (origin, referer, site, strict, compatible) in [
        (None, None, None, false, true),
        (None, None, Some("none"), false, true),
        (None, None, Some("same-origin"), false, true),
        (None, None, Some("same-site"), false, false),
        (None, None, Some("cross-site"), false, false),
        (Some(same), None, None, true, true),
        (Some(same), None, Some("cross-site"), false, false),
        (Some(same), None, Some("same-site"), false, false),
        (Some(app), None, Some("same-origin"), false, false),
        (Some(app), None, Some("same-site"), true, true),
        (Some(app), None, Some("cross-site"), true, true),
        (Some("https://other.example.com"), None, Some("same-site"), false, false),
        (Some("http://api.example.com:443"), None, None, false, false),
        (Some("https://api.example.com:444"), None, None, false, false),
        (Some("null"), Some(same), None, false, false),
        (Some(""), Some(same), None, false, false),
        (Some("https://api.example.com/"), Some(same), None, false, false),
        (Some(same), Some("https://other.example.com/"), None, true, true),
        (None, Some("https://api.example.com/path?q=a"), None, true, true),
        (None, Some("https://api.example.com/%20?q=%2F&x=?"), None, true, true),
        (None, Some("https://api.example.com/<bad>"), None, false, false),
        (None, Some("https://api.example.com/%zz"), None, false, false),
        (None, Some("https://api.example.com/?q=%2"), None, false, false),
        (None, Some("https://app.example.com/path"), None, true, true),
        (
            None,
            Some("https://api.example.com@other.example.com/path"),
            None,
            false,
            false,
        ),
        (None, Some("https://api.example.com/path#fragment"), None, false, false),
        (None, Some("/relative"), None, false, false),
        (Some(same), None, Some("future-site"), true, true),
        (Some(same), None, Some("future:v2/site"), true, true),
        (None, None, Some("future-site"), false, true),
        (
            Some("https://other.example.com"),
            None,
            Some("future-site"),
            false,
            false,
        ),
        (Some(same), None, Some(""), false, false),
        (Some(same), None, Some("same-origin, cross-site"), false, false),
        (None, None, Some("same-site,cross-site"), false, false),
        (None, None, Some("bad value"), false, false),
        (None, None, Some("1bad"), false, false),
    ] {
        let mut h = headers();
        for (key, value) in [("origin", origin), ("referer", referer), ("sec-fetch-site", site)] {
            if let Some(value) = value {
                h.insert(key, value.parse().unwrap());
            }
        }
        let mut evidence = OriginEvidence::capture(&h);
        assert!(!policy(false).allows(&evidence));
        evidence.capture_target(&h);
        assert_eq!(
            policy(true).allows(&evidence),
            strict,
            "{origin:?} {referer:?} {site:?}"
        );
        assert_eq!(
            policy(false).allows(&evidence),
            compatible,
            "{origin:?} {referer:?} {site:?}"
        );
    }
}

#[test]
fn ambiguous_and_non_text_fields_fail_closed() {
    for (name, value) in [
        ("origin", "https://api.example.com"),
        ("referer", "https://api.example.com/"),
        ("sec-fetch-site", "same-origin"),
    ] {
        for duplicate in [true, false] {
            let mut h = headers();
            if duplicate {
                h.append(name, value.parse().unwrap());
                h.append(name, value.parse().unwrap());
            } else {
                h.append(name, HeaderValue::from_bytes(&[0xff]).unwrap());
            }
            let mut evidence = OriginEvidence::capture(&h);
            evidence.capture_target(&h);
            assert!(!policy(false).allows(&evidence));
        }
    }
}
