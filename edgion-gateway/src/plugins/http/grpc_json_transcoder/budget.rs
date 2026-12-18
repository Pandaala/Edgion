//! Per-exchange credits for converted output retained by the transport.
use crate::capacity::{Counter, Reservation};
use bytes::Bytes;
use std::sync::Arc;

const OUTPUT_CAP: u64 = 1024 * 1024;

pub(super) struct OutputBudget(Arc<Counter>);

impl OutputBudget {
    pub(super) fn new() -> Self {
        Self(Counter::new(OUTPUT_CAP))
    }

    pub(super) fn output(&self, bytes: Vec<u8>) -> Result<Bytes, ()> {
        let credit = self.0.try_reserve(bytes.capacity() as u64).ok_or(())?;
        Ok(Bytes::from_owner(OutputOwner { bytes, _credit: credit }))
    }
}

struct OutputOwner {
    bytes: Vec<u8>,
    _credit: Reservation,
}

impl AsRef<[u8]> for OutputOwner {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/grpc_json_transcoder/budget_test.rs"]
mod tests;
