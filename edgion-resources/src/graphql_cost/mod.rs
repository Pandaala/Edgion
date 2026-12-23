//! Bounded, runtime-independent GraphQL cost estimation.

mod request;
mod schema;

#[cfg(test)]
use crate::graphql_request::MAX_ENVELOPE_BYTES;
use crate::graphql_request::{name, parse_document, GraphqlError, Work, MAX_RECURSION};
use crate::resources::edgion_plugins::plugin_configs::GraphqlCostRule;

#[derive(Debug)]
pub struct CompiledGraphqlCost {
    schema: schema::Schema,
    rules: Vec<GraphqlCostRule>,
    max_cost: u32,
    max_depth: usize,
    root_fields: Vec<(String, String)>,
}

#[cfg(test)]
#[path = "../../tests/unit/graphql_cost/mod_test.rs"]
mod tests;

/// Maximum independent root slots; the mandatory total occupies the other slot.
pub const MAX_ROOT_QUOTAS: usize = 15;

/// Completed cost report with no request-owned AST, variables or heap storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphqlQuotaCosts {
    pub total: u32,
    pub roots: [u32; MAX_ROOT_QUOTAS],
}

impl CompiledGraphqlCost {
    /// Bind the fallback once per concrete field, before publishing the model.
    pub(crate) fn with_default_list_size(mut self, size: Option<u32>) -> Result<Self, String> {
        let Some(size) = size else {
            return Ok(self);
        };
        if !(1..=1_000_000).contains(&size) {
            return Err("defaultListSize must be 1..1,000,000".into());
        }
        for object in self
            .schema
            .types
            .values_mut()
            .filter(|t| t.kind == schema::Kind::Object)
        {
            for field in object.fields.values_mut() {
                // TypeRef has one entry per list wrapper plus the named type (at most 64 entries).
                // An oversized factor must reject any positive child charge, but never an
                // unused field, an explicit rule, or a selection with zero child cost.
                let layers = (field.ty.nulls.len() - 1) as u32;
                field.default_child_multiplier = size.saturating_pow(layers);
            }
        }
        Ok(self)
    }

    /// Bind actual SDL query/mutation root coordinates at cold construction.
    pub fn with_root_fields<'a>(mut self, fields: impl IntoIterator<Item = &'a str>) -> Result<Self, String> {
        for coordinate in fields {
            if self.root_fields.len() >= MAX_ROOT_QUOTAS {
                return Err("Too many GraphQL root quotas".into());
            }
            let (ty, field) = coordinate.split_once('.').ok_or("Invalid GraphQL root coordinate")?;
            if (ty != self.schema.query && self.schema.mutation.as_deref() != Some(ty))
                || field.starts_with("__")
                || !self.schema.types[ty].fields.contains_key(field)
            {
                return Err("Quota field must be an existing query/mutation root field".into());
            }
            self.root_fields.push((ty.into(), field.into()));
        }
        Ok(self)
    }
}
