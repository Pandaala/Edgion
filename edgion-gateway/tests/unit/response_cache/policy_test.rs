use super::*;

#[test]
fn decimal_preserves_byte_grammar_and_overflow_boundaries() {
    for (input, expected) in [
        ("", None),
        ("0", Some(0)),
        ("00000000000000000000000000000001", Some(1)),
        ("18446744073709551615", Some(u64::MAX)),
        ("018446744073709551615", Some(u64::MAX)),
        ("18446744073709551616", None),
        ("99999999999999999999999999999999", None),
        ("+1", None),
        ("-1", None),
        (" 1", None),
        ("1 ", None),
    ] {
        assert_eq!(decimal(input.as_bytes()), expected, "{input:?}");
    }
    for byte in 0..=u8::MAX {
        let digit = match byte {
            b'0'..=b'9' => Some(u64::from(byte - b'0')),
            _ => None,
        };
        assert_eq!(decimal(&[byte]), digit);
        assert_eq!(decimal(&[byte, b'1']), digit.map(|n| n * 10 + 1));
        assert_eq!(decimal(&[b'1', byte, b'2']), digit.map(|n| 102 + n * 10));
        let mut overflow = b"18446744073709551616".to_vec();
        overflow.push(byte);
        assert_eq!(decimal(&overflow), None);
    }
}

#[test]
fn contract_is_strict_and_not_a_lossy_general_directive_parser() {
    for value in ["public, max-age=1", " MAX-AGE=10 , PUBLIC ", "public,max-age=999999"] {
        assert!(public_max_age(value.as_bytes(), false).is_some(), "{value}");
    }
    for value in [
        "public",
        "public,max-age=0",
        "public,max-age=1,max-age=2",
        "public,max-age=1,s-maxage=0",
        "public,max-age=1,no-store",
        "private,max-age=10",
        "public,max-age=\"10\"",
        "public,max-age=1.5",
        "public,max-age=18446744073709551616",
        "public,public",
        "public,\nmax-age=1",
    ] {
        assert!(public_max_age(value.as_bytes(), false).is_none(), "{value}");
    }
}

#[test]
fn shared_public_get_selects_one_unambiguous_shared_lifetime() {
    for (value, expected) in [
        ("public, max-age=60", Some(60)),
        ("public, s-maxage=300", Some(300)),
        (" MAX-AGE=0, PUBLIC, S-MAXAGE = 3 ", Some(3)),
        ("s-maxage=5, public, max-age=300", Some(5)),
        ("public, max-age=60, s-maxage=0", None),
        ("public, s-maxage=0, max-age=60", None),
        ("public, s-maxage=1, s-maxage=1", None),
        ("public, public, s-maxage=60", None),
        ("s-maxage=60", None),
        ("public, s-maxage=-1, max-age=60", None),
        ("public, private, s-maxage=60", None),
        ("public, s-maxage=60, no-cache", None),
        ("public, no-store, max-age=60", None),
        ("public, s-maxage=60, stale-if-error=60", None),
        ("public, s-maxage=3\n0", None),
    ] {
        assert_eq!(
            public_max_age(value.as_bytes(), true),
            expected.map(Duration::from_secs),
            "{value}"
        );
    }
    assert_eq!(public_max_age(b"public, s-maxage=300", false), None);
    assert_eq!(public_max_age(b"public, max-age=60, s-maxage=300", false), None);
}

#[test]
fn freshness_distinguishes_absent_single_and_repeated_age_values() {
    let now = Instant::now();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    let cases: &[(&[&[u8]], Option<u64>)] = &[
        (&[], Some(0)),
        (&[b"0"], Some(0)),
        (&[b"0007"], Some(7)),
        (&[b"18446744073709551615"], Some(u64::MAX)),
        (&[b""], None),
        (&[b" 1"], None),
        (&[b"1 "], None),
        (&[b"+1"], None),
        (&[b"-1"], None),
        (&[b"18446744073709551616"], None),
        (&[b"\xff"], None),
        (&[b"1", b"2"], None),
        (&[b"", b"1"], None),
        (&[b"1", b""], None),
    ];
    for &(values, expected) in cases {
        let mut response = crate::response_cache::tests::response();
        response.insert_header("date", httpdate::fmt_http_date(wall)).unwrap();
        response.remove_header("age");
        for value in values {
            response
                .append_header("age", http::HeaderValue::from_bytes(value).unwrap())
                .unwrap();
        }
        let freshness = Freshness::from_headers(&response, now, now, wall, Duration::from_secs(60), false);
        assert_eq!(
            freshness.map(|freshness| freshness.initial_age),
            expected.map(Duration::from_secs),
            "{values:?}"
        );
    }
}

#[test]
fn upstream_age_delay_and_body_residency_do_not_restart_freshness() {
    let now = Instant::now();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    let mut response = crate::response_cache::tests::response();
    response
        .insert_header("date", httpdate::fmt_http_date(wall - Duration::from_secs(15)))
        .unwrap();
    response.insert_header("age", "20").unwrap();
    let freshness = Freshness::from_headers(
        &response,
        now - Duration::from_secs(3),
        now,
        wall,
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    assert_eq!(freshness.initial_age, Duration::from_secs(23));
    assert_eq!(
        freshness.remaining(now + Duration::from_secs(10)),
        Some(Duration::from_secs(27))
    );
    assert_eq!(freshness.remaining(now + Duration::from_secs(37)), None);
}

#[test]
fn malformed_repeated_and_private_headers_cannot_admit_a_writer() {
    for (name, value) in [
        ("date", "bad"),
        ("age", "bad"),
        ("set-cookie", "token=test"),
        ("vary", "*"),
        ("pragma", "no-cache"),
    ] {
        let mut response = crate::response_cache::tests::response();
        response.insert_header(name, value).unwrap();
        assert!(Freshness::from_headers(
            &response,
            Instant::now(),
            Instant::now(),
            SystemTime::now(),
            Duration::from_secs(60),
            false,
        )
        .is_none());
    }
    for name in ["date", "age", "cache-control"] {
        let mut response = crate::response_cache::tests::response();
        if name == "age" {
            response.append_header(name, "1").unwrap();
        }
        response.append_header(name, "1").unwrap();
        assert!(Freshness::from_headers(
            &response,
            Instant::now(),
            Instant::now(),
            SystemTime::now(),
            Duration::from_secs(60),
            false,
        )
        .is_none());
    }
}

#[test]
fn origin_lifetime_is_capped_without_reviving_zero_ttl() {
    let now = Instant::now();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    let mut response = crate::response_cache::tests::response();
    response.insert_header("date", httpdate::fmt_http_date(wall)).unwrap();
    for (cap, expected) in [(0, 0), (10, 10), (60, 60), (120, 60)] {
        let freshness = Freshness::from_headers(&response, now, now, wall, Duration::from_secs(cap), false).unwrap();
        assert_eq!(freshness.lifetime, Duration::from_secs(expected));
        assert_eq!(
            freshness.remaining(now),
            (expected != 0).then(|| Duration::from_secs(expected))
        );
    }
}
