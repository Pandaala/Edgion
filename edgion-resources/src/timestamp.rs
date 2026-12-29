//! Shared timestamp grammar for resource validation and runtime consumers.

use jiff::{civil, fmt::temporal::Pieces, tz::Offset, SignedDuration, Timestamp};

const INVALID: &str = "expected an RFC3339 date and time with UTC offset";

fn parse_parts(value: &str) -> Result<(civil::DateTime, Offset), &'static str> {
    // Jiff also accepts compact times, missing seconds, comma fractions and
    // bracketed annotations. None belongs in a configured RFC3339 bound.
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(INVALID);
    }
    let mut offset = &bytes[19..];
    if let Some(fraction) = offset.strip_prefix(b".") {
        let digits = fraction.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return Err(INVALID);
        }
        offset = &fraction[digits..];
    }
    // The configured offset grammar accepts both hyphen-minus and a minus sign.
    let minus = offset.strip_prefix("−".as_bytes());
    if !matches!(offset, [b'Z' | b'z'] | [b'+' | b'-', _, _, b':', _, _]) && !matches!(minus, Some([_, _, b':', _, _]))
    {
        return Err(INVALID);
    }

    // RFC3339 permits any number of fraction digits. Truncate to nanoseconds
    // without allocating or rounding up across a deadline.
    let mut normalized = [0_u8; 35];
    let prefix = bytes.len() - offset.len();
    let input = if prefix > 29 || minus.is_some() {
        let end = prefix.min(29);
        normalized[..end].copy_from_slice(&bytes[..end]);
        if let Some(hhmm) = minus {
            normalized[end] = b'-';
            normalized[end + 1..end + 6].copy_from_slice(hhmm);
            &normalized[..end + 6]
        } else {
            normalized[end..end + offset.len()].copy_from_slice(offset);
            &normalized[..end + offset.len()]
        }
    } else {
        bytes
    };
    let pieces = Pieces::parse(input).map_err(|_| INVALID)?;
    let local = pieces.date().to_datetime(pieces.time().ok_or(INVALID)?);
    let offset = pieces.to_numeric_offset().ok_or(INVALID)?;
    if offset.seconds().unsigned_abs() >= 86_400 {
        return Err(INVALID);
    }
    Ok((local, offset))
}

/// Parse a deadline as elapsed time since the Unix epoch. A leap second counts
/// as an extra second, including its fractional part. Civil arithmetic preserves
/// certificate notAfter values through 9999-12-31T23:59:59Z, beyond the range
/// Jiff reserves for offset-safe timestamps.
pub fn parse_rfc3339_epoch(value: &str) -> Result<SignedDuration, &'static str> {
    let (local, offset) = parse_parts(value)?;
    let leap = i64::from(&value.as_bytes()[17..19] == b"60");
    let since_epoch = local.duration_since(civil::datetime(1970, 1, 1, 0, 0, 0, 0));
    Ok(since_epoch + SignedDuration::from_secs(leap - i64::from(offset.seconds())))
}

/// A wall clock skips leap seconds. Every instant within one sorts after
/// the last ordinary nanosecond and before the following minute.
pub fn parse_rfc3339_bound(value: &str) -> Result<SignedDuration, &'static str> {
    let elapsed = parse_rfc3339_epoch(value)?;
    if &value.as_bytes()[17..19] == b"60" {
        let fraction = elapsed.subsec_nanos().rem_euclid(1_000_000_000);
        return Ok(elapsed - SignedDuration::from_nanos(i64::from(fraction)));
    }
    Ok(elapsed)
}

/// Parse a UTC timestamp for metadata and signed dates. A leap second retains
/// the preceding Unix second (`:60` maps to `:59`), as in Jiff's timestamp parser.
pub fn parse_rfc3339(value: &str) -> Result<Timestamp, &'static str> {
    let (local, offset) = parse_parts(value)?;
    offset
        .to_timestamp(local)
        .map_err(|_| "timestamp outside the supported range")
}

/// Wire timestamps use whole seconds, milliseconds, microseconds or nanoseconds.
pub fn fractional_digits(timestamp: Timestamp) -> usize {
    match timestamp.subsec_nanosecond() {
        0 => 0,
        ns if ns % 1_000_000 == 0 => 3,
        ns if ns % 1_000 == 0 => 6,
        _ => 9,
    }
}

#[cfg(test)]
#[path = "../tests/unit/timestamp_test.rs"]
mod tests;
