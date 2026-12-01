use super::*;

#[test]
fn cleaner_default_constructs_without_handle() {
    let cleaner = BackendCleaner::default();
    // Default and new() must be equivalent — both must construct without
    // panicking and without spawning a task. We can only assert behavior
    // (no observable side effects, drop is clean).
    drop(cleaner);
}

#[test]
fn cleaner_new_constructs_without_handle() {
    let cleaner = BackendCleaner::new();
    drop(cleaner);
}

#[tokio::test]
async fn cleaner_start_then_stop_is_clean() {
    let mut cleaner = BackendCleaner::new();
    cleaner.start();
    // start must be idempotent: a second call must not panic and must
    // not replace the running handle (covered by the warn-once guard).
    cleaner.start();
    cleaner.stop().await;
}

#[tokio::test]
async fn cleaner_can_restart_after_stop() {
    // After stop() the cancel token is reset, so a follow-up start() must
    // succeed. This guards against accidentally leaving the cancellation
    // token in a permanently-cancelled state.
    let mut cleaner = BackendCleaner::new();
    cleaner.start();
    cleaner.stop().await;
    cleaner.start();
    cleaner.stop().await;
}
