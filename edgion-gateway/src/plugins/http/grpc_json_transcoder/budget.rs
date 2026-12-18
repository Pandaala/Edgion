//! Retained exchange memory and actual outstanding-output byte credits.
use crate::plugins::resource_budget::{MemoryLease, GRPC_RETAINED};
use bytes::Bytes;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
const OUTPUT_CAP: usize = 1024 * 1024;
pub struct Reservation {
    _retained: MemoryLease,
    outstanding: AtomicUsize,
}
impl Reservation {
    /// Return reflection scratch before publishing the encoded request. The
    /// smaller charge follows the plan and any outstanding output references.
    pub(super) fn retain(mut peak: MemoryLease) -> Arc<Self> {
        peak.shrink_to(GRPC_RETAINED);
        Arc::new(Self {
            _retained: peak,
            outstanding: AtomicUsize::new(0),
        })
    }
    pub(super) fn output(self: &Arc<Self>, bytes: Vec<u8>) -> Result<Bytes, ()> {
        let len = bytes.capacity();
        self.outstanding
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_add(len).filter(|total| *total <= OUTPUT_CAP)
            })
            .map_err(|_| ())?;
        Ok(Bytes::from_owner(OutputOwner {
            bytes,
            reservation: self.clone(),
        }))
    }
}
struct OutputOwner {
    bytes: Vec<u8>,
    reservation: Arc<Reservation>,
}
impl AsRef<[u8]> for OutputOwner {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
impl Drop for OutputOwner {
    fn drop(&mut self) {
        self.reservation
            .outstanding
            .fetch_sub(self.bytes.capacity(), Ordering::AcqRel);
    }
}
#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/grpc_json_transcoder/budget_test.rs"]
mod tests;
