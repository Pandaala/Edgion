//! Independent shape protection and optional existing SDL cost ceiling.

use super::graphql_rate_limit::GraphqlCostRule;
use crate::graphql_cost::CompiledGraphqlCost;
use crate::graphql_request::{
    GraphqlError, GraphqlOperationType, GraphqlRootFieldPolicy, GraphqlShapeLimits, GraphqlShapeReport,
    ParsedGraphqlRequest,
};
use crate::resources::edgion_plugins::PluginValidation;
use apollo_parser::{Lexer, TokenKind};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GraphqlGuardConfig {
    #[serde(default)]
    pub mode: GraphqlGuardMode,
    #[serde(default)]
    pub show_query_cost: bool,
    #[serde(default = "default_depth")]
    pub max_depth: Option<usize>,
    #[serde(default = "default_aliases")]
    pub max_aliases: Option<u32>,
    #[serde(default = "default_roots")]
    pub max_root_fields: Option<u32>,
    #[serde(default = "default_fields")]
    pub max_fields: Option<u32>,
    #[serde(default)]
    pub allow_introspection: bool,
    #[serde(default)]
    pub max_cost: Option<u32>,
    #[serde(default)]
    pub schema: Option<String>,
    #[serde(default)]
    pub cost_rules: Vec<GraphqlCostRule>,
    /// Assumed items per unconfigured list layer when costing is enabled. Defaults to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 1_000_000))]
    pub default_list_size: Option<u32>,
    #[serde(default)]
    pub root_fields: Option<GraphqlRootFieldsConfig>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum GraphqlGuardMode {
    #[default]
    Enforce,
    Measure,
}

/// Complete scalar results; no document state escapes the evaluation owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphqlGuardReport {
    pub shape: GraphqlShapeReport,
    pub cost: Option<u32>,
    /// Bits: depth=1, aliases=2, roots=4, fields=8, cost=16.
    pub exceeded: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GraphqlRootFieldsConfig {
    #[serde(default)]
    pub query: Option<GraphqlRootFieldRuleConfig>,
    #[serde(default)]
    pub mutation: Option<GraphqlRootFieldRuleConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GraphqlRootFieldRuleConfig {
    #[serde(default)]
    pub allow: Option<Vec<String>>,
    #[serde(default)]
    pub deny: Vec<String>,
}

impl GraphqlRootFieldRuleConfig {
    fn compile(&self) -> Result<GraphqlRootFieldPolicy, String> {
        fn names(source: &[String]) -> Result<HashSet<String>, String> {
            if source.len() > 256 || source.iter().any(|name| name.is_empty() || name.len() > 256) {
                return Err("root field lists require at most 256 names of 1..256 bytes".into());
            }
            let mut names = HashSet::new();
            for name in source {
                let valid = Lexer::new(name).with_limit(2).next().is_some_and(|token| {
                    token.is_ok_and(|token| token.kind() == TokenKind::Name && token.data() == name)
                });
                if !valid || !names.insert(name.clone()) {
                    return Err("root field lists require unique GraphQL names".into());
                }
            }
            Ok(names)
        }
        Ok(GraphqlRootFieldPolicy {
            allow: self.allow.as_deref().map(names).transpose()?,
            deny: names(&self.deny)?,
        })
    }
}

fn default_depth() -> Option<usize> {
    Some(20)
}
fn default_aliases() -> Option<u32> {
    Some(64)
}
fn default_roots() -> Option<u32> {
    Some(32)
}
fn default_fields() -> Option<u32> {
    Some(1024)
}

#[derive(Debug)]
pub struct CompiledGraphqlGuard {
    mode: GraphqlGuardMode,
    max_cost: Option<u32>,
    shape: GraphqlShapeLimits,
    cost: Option<CompiledGraphqlCost>,
    query_roots: Option<GraphqlRootFieldPolicy>,
    mutation_roots: Option<GraphqlRootFieldPolicy>,
}

impl CompiledGraphqlGuard {
    pub fn check(&self, parsed: ParsedGraphqlRequest) -> Result<(), GraphqlError> {
        self.inspect(parsed).map(|_| ())
    }

    pub fn inspect(&self, mut parsed: ParsedGraphqlRequest) -> Result<GraphqlGuardReport, GraphqlError> {
        let roots = match parsed.operation_type() {
            GraphqlOperationType::Query => self.query_roots.as_ref(),
            GraphqlOperationType::Mutation => self.mutation_roots.as_ref(),
        };
        let shape =
            parsed.inspect_shape_with_root_policy(&self.shape, roots, self.mode == GraphqlGuardMode::Measure)?;
        let cost = self.cost.as_ref().map(|cost| cost.estimate(parsed)).transpose()?;
        let exceeded = u8::from(self.shape.max_depth.is_some_and(|n| shape.depth > n))
            | (u8::from(self.shape.max_aliases.is_some_and(|n| shape.aliases > n)) << 1)
            | (u8::from(self.shape.max_root_fields.is_some_and(|n| shape.root_fields > n)) << 2)
            | (u8::from(self.shape.max_fields.is_some_and(|n| shape.fields > n)) << 3)
            | (u8::from(self.max_cost.zip(cost).is_some_and(|(max, value)| value > max)) << 4);
        Ok(GraphqlGuardReport { shape, cost, exceeded })
    }
}

impl GraphqlGuardConfig {
    pub fn compile(&self) -> Result<CompiledGraphqlGuard, String> {
        if self.show_query_cost && self.max_cost.is_none() {
            return Err("showQueryCost requires maxCost and schema".into());
        }
        if self.max_depth.is_some_and(|n| !(1..=32).contains(&n)) {
            return Err("maxDepth must be null or 1..32".into());
        }
        if [self.max_aliases, self.max_root_fields, self.max_fields]
            .into_iter()
            .flatten()
            .any(|n| n > 4096)
        {
            return Err("shape count limits must be null or 0..4096".into());
        }
        let cost = if let Some(max_cost) = self.max_cost {
            if !(1..=1_000_000).contains(&max_cost) {
                return Err("maxCost must be 1..1,000,000".into());
            }
            if self.allow_introspection {
                return Err("allowIntrospection must be false when maxCost is configured".into());
            }
            let schema = self.schema.as_deref().ok_or("maxCost requires schema")?;
            Some(
                CompiledGraphqlCost::compile(
                    schema,
                    &self.cost_rules,
                    if self.mode == GraphqlGuardMode::Measure {
                        1_000_000
                    } else {
                        max_cost
                    },
                    if self.mode == GraphqlGuardMode::Measure {
                        32
                    } else {
                        self.max_depth.unwrap_or(32)
                    },
                )?
                .with_default_list_size(self.default_list_size)?,
            )
        } else {
            if self.schema.is_some() || !self.cost_rules.is_empty() || self.default_list_size.is_some() {
                return Err("schema, costRules and defaultListSize require maxCost".into());
            }
            None
        };
        Ok(CompiledGraphqlGuard {
            mode: self.mode,
            max_cost: self.max_cost,
            shape: GraphqlShapeLimits {
                max_depth: self.max_depth,
                max_aliases: self.max_aliases,
                max_root_fields: self.max_root_fields,
                max_fields: self.max_fields,
                allow_introspection: self.allow_introspection,
            },
            cost,
            query_roots: self
                .root_fields
                .as_ref()
                .and_then(|r| r.query.as_ref())
                .map(GraphqlRootFieldRuleConfig::compile)
                .transpose()?,
            mutation_roots: self
                .root_fields
                .as_ref()
                .and_then(|r| r.mutation.as_ref())
                .map(GraphqlRootFieldRuleConfig::compile)
                .transpose()?,
        })
    }
}

impl PluginValidation for GraphqlGuardConfig {
    fn validation_error(&self) -> Option<String> {
        self.compile().err()
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/resources/edgion_plugins/plugin_configs/graphql_guard_test.rs"]
mod tests;
