//! Shared YAML decoding policy for process configuration and resource documents.
use serde::Deserialize;
use serde_saphyr::{Error, MergeKeyPolicy, Options};
mod manifest;
mod strict;
pub use manifest::{document, document_list};
pub use strict::Strict;

/// Keep scalar spellings and literal merge keys consistent across typed and
/// untyped consumers. Never attach a source excerpt to an operator diagnostic.
pub fn options() -> Options {
    serde_saphyr::options! {
        // Edgion does not consume comments. Long commented examples in the
        // shipped Gateway config must not exhaust parser lookahead.
        emit_comments: false,
        with_snippet: false,
        strict_booleans: true,
        merge_keys: MergeKeyPolicy::AsOrdinary,
        leading_zero_numbers_as_strings: true,
        underscored_numbers_as_strings: true,
        null_as_string: true,
        ignore_binary_tag_for_string: true,
    }
}

pub fn from_str<'de, T: Deserialize<'de>>(input: &'de str) -> Result<T, Error> {
    serde_saphyr::from_str_with_options::<Strict<T>>(input, options()).map(|v| v.0)
}

// Large IpLists can exhaust the default node budget even in a small file.
// Keep the event ceiling (which also counts collection ends) and all other
// parser limits. Process settings and embedded credentials use options().
fn resource_options() -> Options {
    let mut opts = options();
    opts.budget = serde_saphyr::budget! {
        max_nodes: 1_000_000,
        max_events: 1_000_000,
    };
    opts
}

/// Decode a resource whose mapping keys are strings. Saphyr's default
/// duplicate check can conflate distinct spellings such as 0x10 and 16.
/// Retry only after a full, recursive string-key check has succeeded.
pub fn resource<'de, T: Deserialize<'de>>(input: &'de str) -> Result<T, Error> {
    match serde_saphyr::from_str_with_options::<Strict<T>>(input, resource_options()) {
        Err(Error::DuplicateMappingKey { .. }) => {
            document(input)?;
            let mut opts = resource_options();
            opts.duplicate_keys = serde_saphyr::DuplicateKeyPolicy::PassThrough;
            serde_saphyr::from_str_with_options::<Strict<T>>(input, opts).map(|v| v.0)
        }
        result => result.map(|v| v.0),
    }
}

pub fn from_slice<'de, T: Deserialize<'de>>(input: &'de [u8]) -> Result<T, Error> {
    serde_saphyr::from_slice_with_options::<Strict<T>>(input, options()).map(|v| v.0)
}

/// Decode non-null documents in order. Callers distinguishing explicit null
/// from an empty document must inspect document boundaries separately.
pub fn from_multiple<'de, T: Deserialize<'de>>(input: &'de str) -> Result<Vec<T>, Error> {
    serde_saphyr::from_multiple_with_options::<Strict<T>>(input, options())
        .map(|values| values.into_iter().map(|v| v.0).collect())
}

/// A comment-only process settings block denotes an empty mapping. Decode
/// the mapping to apply field defaults and required-field checks as usual.
/// An explicit null or scalar is not an empty block.
pub fn settings<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<T, D::Error> {
    let block = serde_saphyr::Spanned::<Option<T>>::deserialize(de)?;
    match block.value {
        Some(settings) => Ok(settings),
        None if block.defined.span().is_empty() => {
            let empty = std::iter::empty::<(&'de str, &'de str)>();
            T::deserialize(serde::de::value::MapDeserializer::new(empty))
        }
        None => Err(serde::de::Error::custom("expected a settings mapping")),
    }
}

/// A parser message can quote an authored scalar even with snippets disabled.
pub fn diagnostic(error: &Error) -> String {
    match error.location() {
        Some(at) => format!("invalid YAML at line {}, column {}", at.line(), at.column()),
        None => "invalid YAML".into(),
    }
}

#[cfg(test)]
#[path = "../tests/unit/yaml_test.rs"]
mod tests;
