use super::*;

impl Counter {
    pub(crate) fn used(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }
}

#[test]
fn shrink_and_transfer_preserve_exact_usage_even_on_overflow() {
    let counter = Counter::new(u64::MAX);
    let mut lease = counter.try_reserve(u64::MAX).unwrap();
    assert!(counter.try_reserve(1).is_none());
    lease.shrink_to(1);
    let shared = lease.shared();
    assert_eq!(counter.used(), 1);
    assert!(shared.try_grow(u64::MAX).is_none());
    assert_eq!(counter.used(), 1);
    shared.try_grow(u64::MAX - 1).unwrap();
    assert_eq!(counter.used(), u64::MAX);
    drop(shared);
    assert_eq!(counter.used(), 0);
}
