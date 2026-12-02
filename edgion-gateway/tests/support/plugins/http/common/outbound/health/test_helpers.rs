// Test-only helpers for `OutboundHealth`, included into the health module so
// they can reach private state without widening production visibility.

impl OutboundHealth {
    /// A Service-pool health with injected endpoints. Its service key has no
    /// published section, so the injected snapshot is kept.
    pub(crate) fn with_endpoints_for_test(addrs: &[SocketAddr], passive: Option<&PassiveHealthCheck>) -> Arc<Self> {
        let health = Self::new(
            HealthTarget::Service {
                service_key: "outbound-health-test/absent".to_string(),
                port: Some(8080),
                scheme: "http",
            },
            passive,
        );
        health.set_endpoints_for_test(addrs);
        health
    }

    pub(crate) fn set_endpoints_for_test(&self, addrs: &[SocketAddr]) {
        let config = self.passive.as_ref().map(|p| &p.resolved);
        let mut addrs = addrs.to_vec();
        addrs.sort_unstable();
        addrs.dedup();
        let dests = carry_over(&self.snapshot.load().dests, addrs, "http", config);
        self.snapshot.store(Arc::new(DestSnapshot {
            section: None,
            dests: Arc::from(dests),
        }));
    }

    /// Mark every current destination actively unhealthy.
    pub(crate) fn force_unhealthy_for_test(&self) {
        self.pool.active_down.store(true, Ordering::Release);
        for dest in self.current().dests.iter() {
            dest.active_down.store(true, Ordering::Release);
        }
    }

    /// Whether every current destination (and the pool) is fully usable.
    pub(crate) fn all_usable_for_test(&self) -> bool {
        self.pool.is_usable() && self.current().dests.iter().all(|dest| dest.is_usable())
    }
}
