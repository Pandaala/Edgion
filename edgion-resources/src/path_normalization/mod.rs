//! GatewayClass path handling shared by request processing and literal matching.

pub mod config;
pub mod normalize;

pub use config::{
    Backslash, EncodedBackslash, EncodedCharacter, EncodedSlash, ForwardPath, MatchPath, PathNormalizationConfig,
    PathParameters, RejectedEncodedCharacters,
};
pub use normalize::{
    contains_escaped_slash, has_invalid_percent_encoding, needs_normalization, normalize_config_path,
    normalize_entry_views, normalize_path, normalize_radix_pattern, normalize_views, path_action, wire_path,
    InvalidPathParameters, PathAction,
};
