//! Class-scoped HTTP path handling, shared by request and configuration literals.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum EncodedSlash {
    #[default]
    Preserve,
    Separator,
    Reject,
    Redirect,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum EncodedBackslash {
    #[default]
    Literal,
    Preserve,
    Separator,
    Reject,
    Redirect,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum Backslash {
    #[default]
    Literal,
    Separator,
    Reject,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum PathParameters {
    #[default]
    StripDotAndEmpty,
    Preserve,
    StripAll,
    /// Ignore parameters for matching, retaining them in the upstream path.
    Servlet,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum MatchPath {
    #[default]
    Normalized,
    Decoded,
    /// Decode reserved data once for matching, subject to the separator policy.
    FullyDecoded,
    /// Match the current path verbatim. Entry actions and forwardPath still apply.
    Raw,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ForwardPath {
    #[default]
    Normalized,
    Raw,
}

/// Only these data bytes are selectable here. Separators have their own actions.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, JsonSchema)]
pub enum EncodedCharacter {
    Null,
    Semicolon,
    Percent,
    QuestionMark,
    Hash,
}

/// Keep the request policy Copy and compare sets independently of YAML order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Deserialize)]
#[serde(try_from = "Vec<EncodedCharacter>")]
pub struct RejectedEncodedCharacters(u8);

impl RejectedEncodedCharacters {
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn contains(self, character: EncodedCharacter) -> bool {
        self.0 & (1 << character as u8) != 0
    }

    pub(super) fn rejects(self, byte: u8) -> bool {
        self.contains(match byte {
            0 => EncodedCharacter::Null,
            b';' => EncodedCharacter::Semicolon,
            b'%' => EncodedCharacter::Percent,
            b'?' => EncodedCharacter::QuestionMark,
            b'#' => EncodedCharacter::Hash,
            _ => return false,
        })
    }
}

impl TryFrom<Vec<EncodedCharacter>> for RejectedEncodedCharacters {
    type Error = &'static str;

    fn try_from(values: Vec<EncodedCharacter>) -> Result<Self, Self::Error> {
        let mut set = Self::default();
        for value in values {
            if set.contains(value) {
                return Err("duplicate rejectEncodedCharacters entry");
            }
            set.0 |= 1 << value as u8;
        }
        Ok(set)
    }
}

impl Serialize for RejectedEncodedCharacters {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use EncodedCharacter::*;
        serializer.collect_seq(
            [Null, Semicolon, Percent, QuestionMark, Hash]
                .into_iter()
                .filter(|&c| self.contains(c)),
        )
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct PathNormalizationConfig {
    /// Collapse adjacent separators before resolving dot segments.
    pub merge_slashes: bool,
    /// Resolve dot segments without ascending above root.
    pub remove_dot_segments: bool,
    /// Remove trailing slashes except for the root path.
    pub remove_trailing_slash: bool,
    /// Action for percent-encoded forward slashes.
    pub encoded_slash: EncodedSlash,
    /// Action for percent-encoded backslashes, independent of literal input.
    pub encoded_backslash: EncodedBackslash,
    /// Action for raw backslashes.
    pub backslash: Backslash,
    /// Select which literal semicolon parameters to discard.
    pub path_parameters: PathParameters,
    /// Decoded also exposes escaped spaces and UTF-8 to matchers.
    pub match_path: MatchPath,
    /// The default upstream path before explicit route overrides.
    pub forward_path: ForwardPath,
    /// Additional escaped data bytes rejected before any path transformation.
    #[schemars(with = "std::collections::BTreeSet<EncodedCharacter>")]
    pub reject_encoded_characters: RejectedEncodedCharacters,
    /// Reject malformed escapes and invalid UTF-8 at request entry.
    pub reject_invalid_percent_encoding: bool,
}

impl Default for PathNormalizationConfig {
    fn default() -> Self {
        Self {
            merge_slashes: true,
            remove_dot_segments: true,
            remove_trailing_slash: false,
            encoded_slash: EncodedSlash::default(),
            encoded_backslash: EncodedBackslash::default(),
            backslash: Backslash::default(),
            path_parameters: PathParameters::default(),
            match_path: MatchPath::default(),
            forward_path: ForwardPath::default(),
            reject_encoded_characters: RejectedEncodedCharacters::default(),
            reject_invalid_percent_encoding: false,
        }
    }
}

impl PathNormalizationConfig {
    /// Canonical cache key for compiled literals. Entry validation, redirects and the
    /// choice of upstream representation do not affect matcher construction.
    pub fn literal_policy(self) -> Self {
        if self.match_path == MatchPath::Raw {
            return Self {
                match_path: MatchPath::Raw,
                ..Self::default()
            };
        }
        Self {
            encoded_slash: match self.encoded_slash {
                EncodedSlash::Reject => EncodedSlash::Preserve,
                EncodedSlash::Redirect => EncodedSlash::Separator,
                action => action,
            },
            encoded_backslash: match self.encoded_backslash {
                EncodedBackslash::Reject => EncodedBackslash::Preserve,
                EncodedBackslash::Redirect => EncodedBackslash::Separator,
                action => action,
            },
            backslash: match self.backslash {
                Backslash::Reject => Backslash::Literal,
                action => action,
            },
            forward_path: ForwardPath::Normalized,
            reject_encoded_characters: RejectedEncodedCharacters::default(),
            reject_invalid_percent_encoding: false,
            ..self
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/path_normalization/config_test.rs"]
mod tests;
