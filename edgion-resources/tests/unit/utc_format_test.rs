use super::*;

#[test]
fn utc_fields_and_numeric_padding() {
    for (pattern, expected) in [
        ("%c %r %v", "Thu Jan  1 00:00:00 1970 12:00:00 AM  1-Jan-1970"),
        ("%D %x %X %F %R", "01/01/70 01/01/70 00:00:00 1970-01-01 00:00"),
        ("%C %Y %y %G %g %V %j %q", "19 1970 70 1970 70 01 001 1"),
        ("%Z %z %:z %::z %:::z", "UTC +0000 +00:00 +00:00:00 +00"),
        ("%s %0s %_d %-d %0e", "0 000000000  1 1 01"),
        ("%f %.f %-f %3f %6f %9f", "000000000  0 000 000000 000000000"),
        ("é%%Q %%#z %t%n", "é%Q %#z \t\n"),
    ] {
        let mut out = String::new();
        write_utc(&mut out, Timestamp::UNIX_EPOCH, pattern).unwrap();
        assert_eq!(out, expected, "{pattern}");
    }
}

#[test]
fn date_and_iso_week_years_have_independent_padding() {
    let mut out = String::new();
    let timestamp = "0000-01-01T01:00:00Z".parse().unwrap();
    write_utc(&mut out, timestamp, "%C %Y %y %G %g %r").unwrap();
    assert_eq!(out, "00 0000 00 -0001 99 01:00:00 AM");
}

#[test]
fn preserves_fraction_groups_and_floors_pre_epoch_seconds() {
    for (source, expected) in [
        ("1970-01-01T00:00:00Z", "0 1970-01-01T00:00:00+00:00"),
        ("1970-01-01T00:00:00.1Z", "0 1970-01-01T00:00:00.100+00:00"),
        ("1970-01-01T00:00:00.1234Z", "0 1970-01-01T00:00:00.123400+00:00"),
        (
            "1969-12-31T23:59:59.12345678Z",
            "-1 1969-12-31T23:59:59.123456780+00:00",
        ),
    ] {
        let mut out = String::new();
        write_utc(&mut out, source.parse().unwrap(), "%s %+").unwrap();
        assert_eq!(out, expected);
    }
}

#[test]
fn invalid_or_extended_directives_fail_without_panicking() {
    for pattern in ["%", "%Q", "%#z", "%:Q", "%N", "%2f", "%-F", "%99Y", "%é", "%%π%"] {
        assert!(
            write_utc(&mut String::new(), Timestamp::UNIX_EPOCH, pattern).is_err(),
            "{pattern}"
        );
    }
}
