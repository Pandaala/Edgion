#[cfg(test)]
impl TlsStore {
    fn is_rejected_active(&self, key: &str) -> bool {
        self.matcher
            .data
            .load()
            .entries
            .get(key)
            .is_some_and(|e| e.retained_reason.is_some())
    }
}
