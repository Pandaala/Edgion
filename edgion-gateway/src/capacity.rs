//! Nonblocking capacity accounting shared by independent Gateway budgets.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub(crate) struct Counter {
    used: AtomicU64,
    limit: u64,
}

impl Counter {
    pub(crate) fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            used: AtomicU64::new(0),
            limit,
        })
    }

    pub(crate) fn try_reserve(self: &Arc<Self>, amount: u64) -> Option<Reservation> {
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(amount).filter(|next| *next <= self.limit)
            })
            .ok()?;
        Some(Reservation {
            counter: Arc::clone(self),
            amount,
        })
    }
}

pub(crate) struct Reservation {
    counter: Arc<Counter>,
    amount: u64,
}

impl Reservation {
    pub(crate) fn shrink_to(&mut self, amount: u64) {
        debug_assert!(amount <= self.amount);
        let released = self.amount.saturating_sub(amount);
        if released == 0 {
            return;
        }
        self.amount = amount;
        self.counter.used.fetch_sub(released, Ordering::AcqRel);
    }

    pub(crate) fn shared(mut self) -> SharedReservation {
        let shared = SharedReservation {
            counter: Arc::clone(&self.counter),
            amount: AtomicU64::new(self.amount),
        };
        self.amount = 0;
        shared
    }
}

pub(crate) struct SharedReservation {
    counter: Arc<Counter>,
    amount: AtomicU64,
}

impl SharedReservation {
    pub(crate) fn try_grow(&self, amount: u64) -> Option<()> {
        let mut extra = self.counter.try_reserve(amount)?;
        self.amount.fetch_add(extra.amount, Ordering::AcqRel);
        extra.amount = 0;
        Some(())
    }
}

impl Drop for SharedReservation {
    fn drop(&mut self) {
        self.counter
            .used
            .fetch_sub(self.amount.load(Ordering::Acquire), Ordering::AcqRel);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.counter.used.fetch_sub(self.amount, Ordering::AcqRel);
    }
}

#[cfg(test)]
#[path = "../tests/unit/capacity_test.rs"]
mod tests;
