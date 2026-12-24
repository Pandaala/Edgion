#[cfg(test)]
impl RadixRouteMatchEngine {
    /// Join a frozen candidate to its route-owned pattern for test assertions.
    pub(crate) fn path_for_test(&self, pool_idx: u32) -> RadixPath<'_> {
        let candidate = &self.candidates[pool_idx as usize];
        let route_idx = candidate.route_idx as usize;
        let (pattern, prefix) = self.routes[route_idx].extract_paths().next().unwrap();
        assert_eq!(prefix, candidate.is_prefix_match);
        let mut path = RadixPath::new(pattern, route_idx, prefix);
        path.precedence_rank = candidate.precedence_rank;
        path
    }

    pub(crate) fn paths_for_test(&self) -> Vec<RadixPath<'_>> {
        (0..self.candidates.len() as u32).map(|idx| self.path_for_test(idx)).collect()
    }

    pub(crate) fn buckets_for_test(&self) -> Vec<std::ops::Range<u32>> {
        self.offsets.windows(2).map(|pair| pair[0]..pair[1]).collect()
    }

    pub(crate) fn ordered_candidates_for_test(&self, path: &str) -> SmallVec<[(u32, u32); 8]> {
        self.ordered_candidates(path)
    }
}
