use super::*;

#[test]
fn floor_is_ceil() {
    assert_eq!(degrade_floor(50, 10), 5); // 50% of 10
    assert_eq!(degrade_floor(50, 3), 2); // ceil(1.5)
    assert_eq!(degrade_floor(100, 10), 10); // require all healthy
    assert_eq!(degrade_floor(1, 1), 1);
}

#[test]
fn service_override_preserves_explicit_zero() {
    let _guard = GLOBAL_STORE_TEST_LOCK.lock();
    let store = get_degrade_threshold_store();
    store.set_service_threshold("default/a", Some(70));
    assert_eq!(service_degrade_override("default/a"), Some(70));
    assert_eq!(service_degrade_override("default/no-override"), None);
    store.set_service_threshold("default/a", Some(0));
    assert_eq!(service_degrade_override("default/a"), Some(0));
    store.set_service_threshold("default/a", None);
    assert_eq!(service_degrade_override("default/a"), None);
}

#[test]
fn test_state_restores_all_overrides_on_unwind() {
    let _guard = GLOBAL_STORE_TEST_LOCK.lock();
    let store = get_degrade_threshold_store();
    store.set_service_threshold("guard/retained", Some(40));
    store.set_service_threshold("guard/removed", Some(60));
    let snapshot = DegradeTestState::capture();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _restore = snapshot;
        store.set_service_threshold("guard/retained", Some(80));
        store.set_service_threshold("guard/removed", None);
        store.set_service_threshold("guard/added", Some(100));
        panic!("exercise unwind restoration");
    }));
    assert!(result.is_err());
    assert_eq!(store.get_override("guard/retained"), Some(40));
    assert_eq!(store.get_override("guard/removed"), Some(60));
    assert_eq!(store.get_override("guard/added"), None);
}
