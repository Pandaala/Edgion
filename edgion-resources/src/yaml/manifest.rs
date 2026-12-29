//! Read scalar mapping keys as strings, matching the Controller's source reader.
//! JSON's default map visitor overwrites duplicate keys; reject them at every depth.
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use serde_saphyr::granit_parser::{Event, Parser, ScalarStyle, Tag};
use std::cell::Cell;
use std::collections::HashSet;
use std::fmt;

/// Decode one JSON-compatible YAML document with string-key duplicate checks.
pub fn document(input: &str) -> Result<Value, serde_saphyr::Error> {
    decode(input, super::resource_options(), false)
}

/// Require a sequence at the root while retaining manifest key checks and
/// the parser's source location for a malformed credential list.
pub fn document_list(input: &str) -> Result<Vec<Value>, serde_saphyr::Error> {
    match decode(input, super::options(), true)? {
        Value::Array(entries) => Ok(entries),
        _ => Err(serde_saphyr::Error::custom("expected a YAML sequence")),
    }
}

fn decode(
    input: &str,
    mut options: serde_saphyr::Options,
    require_sequence: bool,
) -> Result<Value, serde_saphyr::Error> {
    // Preserve distinct spellings such as 0x10 and 16 until ManifestVisitor
    // checks for duplicate string keys at every depth.
    options.duplicate_keys = serde_saphyr::DuplicateKeyPolicy::PassThrough;
    let check_numbers = Cell::new(false);
    let value = serde_saphyr::with_deserializer_from_str_with_options(input, options, |de| {
        let visitor = ManifestVisitor(&check_numbers);
        if require_sequence {
            de.deserialize_seq(visitor)
        } else {
            visitor.deserialize(de)
        }
    })?;
    if check_numbers.get() {
        check_integer_range(input)?;
    }
    Ok(value)
}

// Saphyr falls back to f64 for large decimal integers and strings for large
// radix integers. Only inspect original spellings on those rare candidates.
// Quoted numbers, leading-zero identifiers, floats and map keys stay valid.
fn check_integer_range(input: &str) -> Result<(), serde_saphyr::Error> {
    let options = serde_saphyr::granit_parser::options! { emit_comments: false };
    // Sequences have no keys. In each mapping, consecutive child nodes
    // alternate between the key (true) and its value (false).
    let mut containers = Vec::<Option<bool>>::new();
    let mut oversized_key_anchors = HashSet::new();
    for event in Parser::new_from_str_with_options(input, options) {
        let (event, _) = event.map_err(|_| serde_saphyr::Error::custom("invalid YAML document"))?;
        let key = match containers.last_mut() {
            Some(Some(next_key)) if event.is_node() => std::mem::replace(next_key, !*next_key),
            _ => false,
        };
        match event {
            Event::MappingStart(..) => containers.push(Some(true)),
            Event::SequenceStart(..) => containers.push(None),
            Event::MappingEnd | Event::SequenceEnd => {
                containers.pop();
            }
            Event::Scalar(raw, ScalarStyle::Plain, anchor, tag)
                if oversized_integer(&raw) && !tag.as_deref().is_some_and(excludes_integer_inference) =>
            {
                if !key {
                    return Err(serde_saphyr::Error::custom("manifest integer out of range"));
                }
                // An anchored key may also be referenced in a value position.
                if anchor != 0 {
                    oversized_key_anchors.insert(anchor);
                }
            }
            Event::Alias(id) if !key && oversized_key_anchors.contains(&id) => {
                return Err(serde_saphyr::Error::custom("manifest integer out of range"));
            }
            _ => {}
        }
    }
    Ok(())
}

// Application tags such as !Count still allow numeric inference. Only exempt
// explicit non-integer forms accepted by the first pass. Match resolved tag
// namespaces so directives and verbatim tags behave like their shorthand.
fn excludes_integer_inference(tag: &Tag) -> bool {
    let suffix = if let Some(name) = tag.suffix_in_namespace("tag:yaml.org,2002:") {
        name
    } else if let Some(name) = tag.suffix_in_namespace("!") {
        if matches!(name.as_ref(), "" | "!") {
            return true;
        }
        name
    } else {
        return false;
    };
    matches!(
        suffix.strip_prefix('!').unwrap_or(&suffix),
        "str" | "binary" | "float" | "null"
    )
}

fn oversized_integer(raw: &str) -> bool {
    let digits = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let (digits, radix) = match digits.as_bytes() {
        [b'0', b'x', ..] => (&digits[2..], 16),
        [b'0', b'o', ..] => (&digits[2..], 8),
        [b'0', b'b', ..] => (&digits[2..], 2),
        [b'0', ..] => return false,
        _ => (digits, 10),
    };
    // Even the shortest overflowing integer needs 16 hexadecimal digits.
    if digits.len() < 16 || !digits.chars().all(|ch| ch.is_digit(radix)) {
        return false;
    }
    match u64::from_str_radix(digits, radix) {
        Ok(magnitude) => raw.starts_with('-') && magnitude > i64::MIN.unsigned_abs(),
        Err(_) => true,
    }
}

#[derive(Clone, Copy)]
struct ManifestVisitor<'a>(&'a Cell<bool>);

impl<'de> DeserializeSeed<'de> for ManifestVisitor<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ManifestVisitor<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON-compatible manifest")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some(key) = entries.next_key::<String>()? {
            if map.contains_key(&key) {
                return Err(A::Error::custom("duplicate manifest key"));
            }
            map.insert(key, entries.next_value_seed(self)?);
        }
        Ok(Value::Object(map))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut elements: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = elements.next_element_seed(self)? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E: Error>(self, value: f64) -> Result<Value, E> {
        if value <= i64::MIN as f64 || value >= u64::MAX as f64 {
            self.0.set(true);
        }
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite number"))
    }
    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        if oversized_integer(value) {
            self.0.set(true);
        }
        Ok(value.into())
    }
    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        if oversized_integer(&value) {
            self.0.set(true);
        }
        Ok(value.into())
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
}
