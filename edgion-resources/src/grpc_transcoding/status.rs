//! Bounded, private google.rpc.Status and Any envelopes. Neither envelope
//! requires the operator to admit Any into ordinary RPC message schemas.
use super::{has_custom_json, serialize::ProtoJson, wire, CappedWriter, CompiledGrpcTranscoder};
use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
    Engine,
};
use prost_reflect::{DescriptorPool, DynamicMessage, ReflectMessage, Value};
use serde::Serialize;
use std::io::Write;

const MAX_DETAILS: usize = 16;

struct Status<'a> {
    message: &'a str,
    details: Vec<&'a [u8]>,
}

// Borrow each envelope from the bounded decode buffer. Validate the transport
// code before touching any reflected detail, rejecting duplicate scalar fields.
fn parse_status(mut bytes: &[u8], code: u8) -> Option<Status<'_>> {
    let mut matched = false;
    let mut message = None;
    let mut details = Vec::new();
    let mut overflow = false;
    while !bytes.is_empty() {
        match wire::varint(&mut bytes).ok()? {
            8 if !matched && wire::varint(&mut bytes).ok()? == u64::from(code) => matched = true,
            18 if message.is_none() => {
                message = Some(std::str::from_utf8(wire::length_delimited(&mut bytes).ok()?).ok()?)
            }
            26 => {
                let detail = wire::length_delimited(&mut bytes).ok()?;
                if details.len() < MAX_DETAILS {
                    details.push(detail);
                } else {
                    overflow = true;
                }
            }
            _ => return None,
        }
    }
    if overflow {
        details.clear();
    }
    matched.then_some(Status {
        message: message.unwrap_or_default(),
        details,
    })
}

// Any names a local descriptor by the last path segment. Reject ambiguous
// suffixes before splitting so a slash in a query or fragment cannot select it.
fn detail_type_name(url: &str) -> Option<&str> {
    if url
        .bytes()
        .any(|b| !b.is_ascii_graphic() || matches!(b, b'?' | b'#' | b'\\'))
    {
        return None;
    }
    let path = if let Some(authority_path) = url
        .strip_prefix("//")
        .or_else(|| url.split_once("://").map(|(_, rest)| rest))
    {
        let (authority, path) = authority_path.split_once('/')?;
        if authority.is_empty() {
            return None;
        }
        path
    } else {
        url.split_once('/')?.1
    };
    path.rsplit('/').next().filter(|name| !name.is_empty())
}

fn parse_any(mut bytes: &[u8]) -> Option<(&str, &[u8])> {
    let mut url = None;
    let mut value = None;
    while !bytes.is_empty() {
        match wire::varint(&mut bytes).ok()? {
            10 if url.is_none() => url = Some(std::str::from_utf8(wire::length_delimited(&mut bytes).ok()?).ok()?),
            18 if value.is_none() => value = Some(wire::length_delimited(&mut bytes).ok()?),
            _ => return None,
        }
    }
    Some((url?, value.unwrap_or_default()))
}

#[derive(Serialize)]
struct Detail<'a> {
    #[serde(rename = "@type")]
    url: &'a str,
    #[serde(flatten)]
    fields: ProtoJson<'a, DynamicMessage>,
}

#[derive(Serialize)]
struct CustomDetail<'a> {
    #[serde(rename = "@type")]
    url: &'a str,
    value: ProtoJson<'a, DynamicMessage>,
}

#[derive(Debug)]
pub(super) struct StatusSchema {
    pool: DescriptorPool,
    required: std::collections::HashMap<String, Vec<u32>>,
}

impl StatusSchema {
    pub(super) fn new(pool: DescriptorPool) -> Self {
        let mut required = std::collections::HashMap::new();
        for message in pool.all_messages() {
            let numbers: Vec<_> = message
                .fields()
                .filter(|f| f.is_required())
                .map(|f| f.number())
                .collect();
            if !numbers.is_empty() {
                required.insert(message.full_name().to_owned(), numbers);
            }
        }
        Self { pool, required }
    }

    // The wire walk already bounded recursion and nodes. Check the merged
    // message since singular submessages can span multiple wire occurrences.
    fn valid_message(&self, message: &DynamicMessage) -> bool {
        let descriptor = message.descriptor();
        let name = descriptor.full_name();
        if matches!(name, "google.protobuf.Timestamp" | "google.protobuf.Duration") {
            // Both formatters normalize invalid input. Check the original
            // merged fields before a carry or sign change can hide it.
            let Some(seconds) = message.get_field_by_number(1).and_then(|v| v.as_i64()) else {
                return false;
            };
            let Some(nanos) = message.get_field_by_number(2).and_then(|v| v.as_i32()) else {
                return false;
            };
            if name == "google.protobuf.Timestamp" {
                return (-62_135_596_800..=253_402_300_799).contains(&seconds) && (0..1_000_000_000).contains(&nanos);
            }
            return seconds.unsigned_abs() <= 315_576_000_000
                && nanos.unsigned_abs() < 1_000_000_000
                && (seconds == 0 || nanos == 0 || seconds.is_negative() == nanos.is_negative());
        }
        if let Some(numbers) = self.required.get(name) {
            if numbers.iter().any(|&n| !message.has_field_by_number(n)) {
                return false;
            }
        }
        message.fields().all(|(_, value)| self.valid_value(value))
    }

    fn valid_value(&self, value: &Value) -> bool {
        match value {
            Value::Message(m) => self.valid_message(m),
            Value::List(items) => items.iter().all(|v| self.valid_value(v)),
            Value::Map(items) => items.values().all(|v| self.valid_value(v)),
            _ => true,
        }
    }
}

impl CompiledGrpcTranscoder {
    pub fn converts_status(&self) -> bool {
        self.status_schema.is_some()
    }

    /// The caller validates the terminal transport status and decodes grpc-message.
    /// Optional metadata never overrides the HTTP mapping or the transport code.
    pub fn render_status(&self, code: u8, message: &str, details: Option<&[u8]>) -> Option<Vec<u8>> {
        let schema = self.status_schema.as_ref()?;
        let limits = self.limits;
        if !(1..=16).contains(&code) {
            return None;
        }
        let binary = details.filter(|s| s.len() <= 8192).and_then(|s| {
            let engine = if s.ends_with(b"=") { &STANDARD } else { &STANDARD_NO_PAD };
            // Status metadata has its own 8 KiB encoded (6 KiB decoded) limit.
            // The RPC message limit applies only to framed DATA.
            engine.decode(s).ok()
        });
        let status = binary
            .as_deref()
            .and_then(|raw| parse_status(raw, code))
            .unwrap_or(Status {
                message: if message.len() <= 4096 { message } else { "" },
                details: Vec::new(),
            });
        let render = |details: &[&[u8]]| {
            // Each byte can expand to at most six JSON escape bytes.
            let cap = if details.is_empty() {
                32 + status.message.len() * 6
            } else {
                64 * 1024
            };
            let mut output = CappedWriter::new(limits.json.min(cap));
            write!(output, "{{\"code\":{code},\"message\":").ok()?;
            serde_json::to_writer(&mut output, status.message).ok()?;
            if !details.is_empty() {
                output.write_all(b",\"details\":[").ok()?;
                let mut nodes = 0;
                for (index, envelope) in details.iter().enumerate() {
                    if index != 0 {
                        output.write_all(b",").ok()?;
                    }
                    let (url, payload) = parse_any(envelope)?;
                    let name = detail_type_name(url)?;
                    let descriptor = schema.pool.get_message_by_name(name)?;
                    if descriptor.full_name() != name
                        || descriptor.is_map_entry()
                        || descriptor.get_field_by_json_name("@type").is_some()
                    {
                        return None;
                    }
                    wire::preflight_detail(&descriptor, payload, limits, &mut nodes).ok()?;
                    let message = DynamicMessage::decode(descriptor, payload).ok()?;
                    if !schema.valid_message(&message) {
                        return None;
                    }
                    if has_custom_json(name) {
                        serde_json::to_writer(
                            &mut output,
                            &CustomDetail {
                                url,
                                value: ProtoJson(&message),
                            },
                        )
                        .ok()?;
                    } else {
                        serde_json::to_writer(
                            &mut output,
                            &Detail {
                                url,
                                fields: ProtoJson(&message),
                            },
                        )
                        .ok()?;
                    }
                }
                output.write_all(b"]").ok()?;
            }
            output.write_all(b"}").ok()?;
            Some(output.into_bytes())
        };
        if !status.details.is_empty() {
            // Match the ordinary response codec's reflection panic boundary.
            if let Ok(Some(bytes)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render(&status.details)))
            {
                return Some(bytes);
            }
        }
        render(&[])
    }
}
