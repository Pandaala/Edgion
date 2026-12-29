use super::*;

#[test]
fn rfc3339_preserves_offset_and_subseconds() {
    for input in [
        "1970-01-01T00:00:00.123456789Z",
        "1970-01-01t00:00:00.123456789999z",
        "1970-01-01 23:59:00.123456789+23:59",
        "1969-12-31T23:00:00.123456789012-01:00",
        "1969-12-31T23:00:00.123456789012−01:00",
    ] {
        assert_eq!(parse_rfc3339(input).unwrap().as_nanosecond(), 123_456_789, "{input}");
    }
    assert_eq!(
        parse_rfc3339_epoch("9999-12-31T23:59:59Z").unwrap().as_secs(),
        253_402_300_799
    );
}

#[test]
fn leap_second_deadlines_include_the_extra_second_but_signed_dates_keep_unix_seconds() {
    let input = "2016-12-31T23:59:60.125Z";
    assert_eq!(
        parse_rfc3339_bound(input).unwrap(),
        parse_rfc3339_epoch("2017-01-01T00:00:00Z").unwrap()
    );
    assert_eq!(
        parse_rfc3339_bound("1969-12-31T23:58:60.125Z").unwrap(),
        SignedDuration::from_secs(-60)
    );
    assert_eq!(parse_rfc3339(input).unwrap().to_string(), "2016-12-31T23:59:59.125Z");
    assert_eq!(
        parse_rfc3339_epoch(input).unwrap(),
        parse_rfc3339_epoch("2017-01-01T00:00:00.125Z").unwrap()
    );
}

#[test]
fn rfc3339_rejects_malformed_or_extended_timestamps() {
    for input in [
        "2026-02-29T01:23:45Z",
        "2026-12-01T01:23Z",
        "2026-12-01T012345Z",
        "2026-12-01T01:23:45Z[UTC]",
        "2026-12-01T01:23:45.Z",
        "2026-12-01T01:23:45,1Z",
        "2026-12-01T01:23:45+02",
        "2026-12-01T01:23:45+0200",
        "2026-12-01T01:23:45+02:00:00",
        "2026-12-01T01:23:45-24:00",
        "2026-12-01T01:23:45.1234567890xZ",
        "2026-12-01T01:23:45éZ",
        "+002026-12-01T01:23:45Z",
    ] {
        assert!(parse_rfc3339_epoch(input).is_err(), "{input}");
    }
}
