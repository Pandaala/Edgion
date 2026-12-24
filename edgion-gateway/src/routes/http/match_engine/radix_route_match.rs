use super::radix_path::{PathSpecificity, RadixPath};
use crate::ctx::EdgionHttpContext;
use crate::routes::delegation::descent::{self, ChildHit, DelegatedMatch, DescentState};
use crate::routes::http::match_unit::{MatchSpecificity, RouteMatchResult};
use crate::routes::http::HttpRouteRuleUnit;
use crate::runtime::store::listener_gateway_info::GatewayInfoIndex;
use edgion_algo::matcher::radix_path::{PathMatchKind, PathRadixBuilder, PathRadixError, PathRadixKey, PathRadixTree};
use edgion_resources::err::EdError;
use edgion_resources::err::EdError::RouteNotFound;
use pingora_proxy::Session;
use smallvec::SmallVec;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

/// Total order over immutable route candidates. Path specificity sorts first,
/// followed by method, headers, query, creation time, name, and rule/match index.
/// The final path index makes the order strict, allowing request subsets to use
/// precomputed integer ranks without comparing these fields again.
fn cmp_candidate(
    path_a: PathSpecificity,
    spec_a: &MatchSpecificity,
    path_idx_a: u32,
    path_b: PathSpecificity,
    spec_b: &MatchSpecificity,
    path_idx_b: u32,
) -> Ordering {
    path_b
        .cmp(&path_a)
        .then_with(|| spec_a.cmp_precedence(spec_b))
        .then(path_idx_a.cmp(&path_idx_b))
}

/// Only the fields needed after ranking. The route owns the bound path.
struct FrozenCandidate {
    route_idx: u32,
    precedence_rank: u32,
    is_prefix_match: bool,
}

/// Radix tree based route matching engine.
///
/// Uses a single `for_each_match_ext` tree traversal that visits both the matched
/// values and a [`PathMatchKind`] per value. The engine then applies lightweight
/// filtering:
/// - **Exact routes**: accepted only when `PathMatchKind::FullyConsumed`
/// - **Prefix routes**: accepted when `FullyConsumed` or `SegmentBoundary`
///   (rejects partial-segment matches like `/v2` vs `/v2example`)
///
/// **Lock-free concurrent reads**: the tree is immutable after initialization.
pub struct RadixRouteMatchEngine {
    tree: PathRadixTree,
    routes: Vec<Arc<HttpRouteRuleUnit>>,
    /// Candidates for tree value v occupy offsets[v-1]..offsets[v].
    offsets: Box<[u32]>,
    candidates: Box<[FrozenCandidate]>,
}

impl RadixRouteMatchEngine {
    fn try_route_deep_match(
        &self,
        route_idx: usize,
        session: &Session,
        ctx: &EdgionHttpContext,
        index: &GatewayInfoIndex,
        descent: &mut Option<DescentState>,
    ) -> Result<Option<RouteMatchResult>, EdError> {
        if let Some(route) = self.routes.get(route_idx) {
            match route.deep_match(session, ctx, index) {
                Ok(Some(matched_gi)) => {
                    // The only branch an ordinary candidate pays; descent state is
                    // created lazily, on the first delegating hit of the request.
                    if let Some(slot) = &route.delegate {
                        let state = descent.get_or_insert_with(DescentState::new);
                        return Ok(
                            descent::descend(route, slot, session, ctx, state)?.map(|hit| RouteMatchResult {
                                route_unit: hit.leaf,
                                matched_gateway: matched_gi,
                                delegated: Some(Box::new(DelegatedMatch::new(hit.ancestors))),
                            }),
                        );
                    }
                    return Ok(Some(RouteMatchResult {
                        route_unit: route.clone(),
                        matched_gateway: matched_gi,
                        delegated: None,
                    }));
                }
                Ok(None) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    /// Match a route for the given request (recommended entry point).
    ///
    /// Performs a single `for_each_match_ext` tree traversal, filters candidates by
    /// [`PathMatchKind`], orders them by their build-time precedence rank, and runs
    /// deep matching.
    ///
    /// Exact precedes Prefix; ties compare aggregate static segment count,
    /// static character count, then segment count. Parameter names never rank.
    /// Remaining ties use the existing non-path specificity chain.
    ///
    /// A delegating candidate whose subtree yields nothing is a miss, so the
    /// loop simply continues with the next candidate (backtracking).
    pub fn match_route(
        &self,
        session: &mut Session,
        ctx: &EdgionHttpContext,
        index: &GatewayInfoIndex,
        descent: &mut Option<DescentState>,
    ) -> Result<RouteMatchResult, EdError> {
        let candidates = self.ordered_candidates(ctx.path());
        if candidates.is_empty() {
            return Err(RouteNotFound());
        }

        for (_, pool_idx) in &candidates {
            let route_idx = self.candidates[*pool_idx as usize].route_idx as usize;
            if let Some(result) = self.try_route_deep_match(route_idx, session, ctx, index, descent)? {
                return Ok(result);
            }
        }

        Err(RouteNotFound())
    }

    /// Child-level match inside a delegation subtree. Same candidate set and
    /// precedence ranks as [`Self::match_route`]; each candidate is evaluated by
    /// [`descent::match_child_unit`] (own conditions, mask, nested descent).
    pub(crate) fn match_child(
        &self,
        session: &Session,
        ctx: &EdgionHttpContext,
        state: &mut DescentState,
    ) -> Result<Option<ChildHit>, EdError> {
        for (_, pool_idx) in &self.ordered_candidates(ctx.path()) {
            let route_idx = self.candidates[*pool_idx as usize].route_idx as usize;
            if let Some(hit) = descent::match_child_unit(&self.routes[route_idx], session, ctx, state)? {
                return Ok(Some(hit));
            }
        }
        Ok(None)
    }

    /// Collect the candidates a request path matches and order them by their
    /// build-time precedence rank.
    ///
    /// Split out of [`Self::match_route`] so the [`PathMatchKind`] filter and the
    /// ordering can be exercised without a live `Session`; `match_route` adds
    /// only deep matching on top of this.
    ///
    /// The returned pairs are `(precedence_rank, pool_idx)`. The rank is a
    /// strict total order computed once at build time, so ordering here is a
    /// plain integer sort: no comparator call, no `String` comparison, and no
    /// lookup into `self.routes`.
    fn ordered_candidates(&self, path: &str) -> SmallVec<[(u32, u32); 8]> {
        let mut candidates: SmallVec<[(u32, u32); 8]> = SmallVec::new();

        self.tree.for_each_match_ext(path, |tree_value, match_kind| {
            let Some(bucket_idx) = (tree_value as usize).checked_sub(1) else {
                return;
            };
            let Some(&[start, end]) = self.offsets.get(bucket_idx..=bucket_idx + 1) else {
                return;
            };
            for idx in start..end {
                let candidate = &self.candidates[idx as usize];
                if match_kind == PathMatchKind::FullyConsumed
                    || (candidate.is_prefix_match && match_kind == PathMatchKind::SegmentBoundary)
                {
                    candidates.push((candidate.precedence_rank, idx));
                }
            }
        });

        candidates.sort_unstable();
        candidates
    }

    /// Rank in registration order before grouping by path shape. This keeps
    /// the final tie-break independent of the frozen pool's physical order.
    pub fn build(route_runtimes: Vec<Arc<HttpRouteRuleUnit>>) -> Result<Self, EdError> {
        let overflow = || EdError::InternalError("Too many HTTP radix candidates".into());
        u32::try_from(route_runtimes.len()).map_err(|_| overflow())?;
        let mut builder = PathRadixBuilder::new();
        let mut paths = Vec::with_capacity(route_runtimes.len());
        let mut buckets: Vec<SmallVec<[u32; 1]>> = Vec::new();
        let mut path_to_value: HashMap<PathRadixKey, usize> = HashMap::new();

        for (route_idx, runtime) in route_runtimes.iter().enumerate() {
            for (path, is_prefix) in runtime.extract_paths() {
                if path.is_empty() {
                    continue;
                }

                if paths.len() == u32::MAX as usize {
                    return Err(overflow());
                }
                let radix_path = RadixPath::new(path, route_idx, is_prefix);
                let tree_key = radix_path.tree_key();
                // One tree value per matching shape; authored candidates retain
                // their parameter names, Exact/Prefix policy and precedence.
                let shape = PathRadixKey::new(tree_key).map_err(|e| {
                    EdError::InternalError(format!("Failed to insert path '{}' into radix tree: {}", tree_key, e))
                })?;

                let tree_value = if let Some(&existing_value) = path_to_value.get(&shape) {
                    existing_value
                } else {
                    let new_value = buckets.len() + 1;
                    builder.insert(tree_key, new_value).map_err(|e: PathRadixError| {
                        EdError::InternalError(format!("Failed to insert path '{}' into radix tree: {}", tree_key, e))
                    })?;
                    path_to_value.insert(shape, new_value);
                    buckets.push(SmallVec::new());
                    new_value
                };

                buckets[tree_value - 1].push(paths.len() as u32);
                paths.push(radix_path);
            }
        }

        drop(path_to_value);
        let tree = builder
            .freeze()
            .map_err(|e: PathRadixError| EdError::InternalError(format!("Failed to freeze radix tree: {}", e)))?;
        Self::assign_precedence_ranks(&mut paths, &route_runtimes);

        let mut offsets = Vec::with_capacity(buckets.len() + 1);
        let mut candidates = Vec::with_capacity(paths.len());
        offsets.push(0);
        for bucket in buckets {
            for idx in bucket {
                let path = &paths[idx as usize];
                candidates.push(FrozenCandidate {
                    route_idx: path.route_idx as u32,
                    precedence_rank: path.precedence_rank,
                    is_prefix_match: path.is_prefix_match,
                });
            }
            offsets.push(candidates.len() as u32);
        }

        tracing::info!(
            component = "radix_engine",
            routes = route_runtimes.len(),
            paths = candidates.len(),
            tree_entries = offsets.len() - 1,
            "initialized"
        );
        Ok(Self {
            tree,
            routes: route_runtimes,
            offsets: offsets.into_boxed_slice(),
            candidates: candidates.into_boxed_slice(),
        })
    }

    /// Order the whole candidate set once and store each path's rank.
    ///
    /// Route precedence is derived entirely from immutable snapshot data, so it
    /// is resolved here — on the config-publish path — instead of per request.
    /// Because [`cmp_candidate`] is a strict total order, sorting any subset of
    /// candidates by the resulting rank yields exactly the order a direct
    /// comparator sort would produce.
    fn assign_precedence_ranks(paths: &mut [RadixPath<'_>], routes: &[Arc<HttpRouteRuleUnit>]) {
        let mut ordered: Vec<u32> = (0..paths.len() as u32).collect();
        ordered.sort_unstable_by(|a, b| {
            let pa = &paths[*a as usize];
            let pb = &paths[*b as usize];
            cmp_candidate(
                pa.specificity,
                &routes[pa.route_idx].specificity,
                *a,
                pb.specificity,
                &routes[pb.route_idx].specificity,
                *b,
            )
        });
        for (rank, path_idx) in ordered.into_iter().enumerate() {
            paths[path_idx as usize].precedence_rank = rank as u32;
        }
    }
}

#[cfg(test)]
include!("../../../../tests/support/routes/http/match_engine/radix_route_match_test/245_impl_item.rs");

impl Default for RadixRouteMatchEngine {
    fn default() -> Self {
        let builder = PathRadixBuilder::new();
        let tree = builder.freeze().expect("Failed to create empty radix tree");

        Self {
            tree,
            routes: Vec::new(),
            offsets: Box::new([0]),
            candidates: Box::default(),
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/routes/http/match_engine/radix_route_match_test.rs"]
mod tests;
