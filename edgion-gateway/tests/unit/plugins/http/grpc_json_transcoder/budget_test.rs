use super::*;
use crate::plugins::resource_budget::{Kind, PluginBudget, ResourceBudgetConfig, GRPC_PEAK};

fn single_peak() -> PluginBudget {
    let mut config = ResourceBudgetConfig::default();
    config.limits.grpc_json_transcoder = Some("58MiB".into());
    config.resolve().unwrap()
}

#[test]
fn output_credits_follow_the_last_bytes_reference_and_charge_capacity() {
    let budget = single_peak();
    let peak = budget.try_reserve(Kind::Grpc, GRPC_PEAK).unwrap();
    assert_eq!(budget.used(Kind::Grpc), GRPC_PEAK);
    assert!(budget.try_reserve(Kind::Grpc, 1).is_none());
    let reservation = Reservation::retain(peak);
    assert_eq!(budget.used(Kind::Grpc), GRPC_RETAINED);
    let mut payload = Vec::with_capacity(OUTPUT_CAP);
    payload.push(1);
    let output = reservation.output(payload).unwrap();
    assert!(reservation.output(vec![2]).is_err());
    let clone = output.clone();
    drop(output);
    drop(reservation);
    assert_eq!(budget.used(Kind::Grpc), GRPC_RETAINED);
    drop(clone);
    assert_eq!(budget.used(Kind::Grpc), 0);
}
#[test]
fn rejected_output_and_cancelled_exchange_release_admission() {
    let budget = single_peak();
    let reservation = Reservation::retain(budget.try_reserve(Kind::Grpc, GRPC_PEAK).unwrap());
    assert!(reservation.output(Vec::with_capacity(OUTPUT_CAP + 1)).is_err());
    drop(reservation);
    assert!(budget.try_reserve(Kind::Grpc, GRPC_PEAK).is_some());
}
