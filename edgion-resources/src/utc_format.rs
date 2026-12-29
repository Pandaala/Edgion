//! UTC strftime output shared by DSL scripts and Elasticsearch index names.

use std::fmt;

use jiff::fmt::{strtime::BrokenDownTime, StdFmtWrite};
use jiff::Timestamp;

/// Write directly to the caller's buffer. Discard any partial output on error.
///
/// Keep the public directive set independent of Jiff extensions such as `%Q`
/// and arbitrary field widths. Only numeric fields accept padding flags.
pub fn write_utc(out: &mut impl fmt::Write, timestamp: Timestamp, mut pattern: &str) -> fmt::Result {
    let time = BrokenDownTime::from(timestamp);
    let format = |out: &mut _, fmt: &str| time.format(fmt, StdFmtWrite(out)).map_err(|_| fmt::Error);
    while let Some(index) = pattern.find('%') {
        out.write_str(&pattern[..index])?;
        let (spec, rest) = directive(&pattern[index..])?;
        pattern = rest;
        match spec {
            "%Z" => out.write_str("UTC")?,
            "%x" | "%D" => {
                format(out, "%m/%d/")?;
                write!(out, "{:02}", time.year().ok_or(fmt::Error)?.rem_euclid(100))?;
            }
            "%c" | "%v" => {
                format(out, if spec == "%c" { "%a %b %e %T " } else { "%e-%b-" })?;
                write_year(out, time.year().ok_or(fmt::Error)?, "%Y")?;
            }
            "%r" => format(out, "%I:%M:%S %p")?,
            "%+" | "%.f" => {
                if spec == "%+" {
                    format(out, "%FT%T")?;
                }
                // Optional fractions use whole groups of three digits.
                match crate::timestamp::fractional_digits(timestamp) {
                    0 => {}
                    3 => format(out, "%.3f")?,
                    6 => format(out, "%.6f")?,
                    _ => format(out, "%.9f")?,
                }
                if spec == "%+" {
                    out.write_str("+00:00")?;
                }
            }
            "%f" | "%0f" | "%-f" | "%_f" => {
                write_number(out, time.subsec_nanosecond().ok_or(fmt::Error)?.into(), 9, spec)?;
            }
            "%s" | "%0s" | "%-s" | "%_s" => {
                let seconds = timestamp.as_nanosecond().div_euclid(1_000_000_000);
                write_number(out, seconds, 9, spec)?;
            }
            _ if spec.ends_with(['C', 'Y', 'y', 'G', 'g']) => {
                let year = if spec.ends_with(['G', 'g']) {
                    time.to_date().map_err(|_| fmt::Error)?.iso_week_date().year()
                } else {
                    time.year().ok_or(fmt::Error)?
                };
                write_year(out, year, spec)?;
            }
            _ => format(out, spec)?,
        }
    }
    out.write_str(pattern)
}

// Each match consumes only complete ASCII bytes, even in a UTF-8 pattern.
fn directive(token: &str) -> Result<(&str, &str), fmt::Error> {
    let len = match &token.as_bytes()[1..] {
        [b':', b':', b':', b'z', ..] => 5,
        [b':', b':', b'z', ..] | [b'.', b'3' | b'6' | b'9', b'f', ..] => 4,
        [b':', b'z', ..] | [b'.' | b'3' | b'6' | b'9', b'f', ..] => 3,
        [b'-' | b'0' | b'_', field, ..] if b"CGHIMSUVWYdefgjklmqsuwy".contains(field) => 3,
        [field, ..] if b"%+ABCDFGHIMPRSTUVWXYZabcdefghjklmnpqrstuvwxyz".contains(field) => 2,
        _ => return Err(fmt::Error),
    };
    Ok(token.split_at(len))
}

// Keep four year digits in addition to a possible minus sign.
fn write_year(out: &mut impl fmt::Write, year: i16, spec: &str) -> fmt::Result {
    if spec.ends_with('C') {
        write_number(out, year.div_euclid(100).into(), 2, spec)
    } else if spec.ends_with(['y', 'g']) {
        write_number(out, year.rem_euclid(100).into(), 2, spec)
    } else {
        write_number(out, year.into(), 4 + usize::from(year < 0), spec)
    }
}

fn write_number(out: &mut impl fmt::Write, value: i128, width: usize, spec: &str) -> fmt::Result {
    match spec.as_bytes()[1] {
        b'-' | b's' => write!(out, "{value}"),
        b'_' => write!(out, "{value:width$}"),
        _ => write!(out, "{value:0width$}"),
    }
}

#[cfg(test)]
#[path = "../tests/unit/utc_format_test.rs"]
mod tests;
