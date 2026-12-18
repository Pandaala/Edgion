use super::*;

#[test]
fn output_credits_follow_the_last_bytes_reference_and_charge_capacity() {
    let budget = OutputBudget::new();
    let mut payload = Vec::with_capacity(OUTPUT_CAP as usize);
    payload.push(1);
    let output = budget.output(payload).unwrap();
    assert!(budget.output(vec![2]).is_err());
    let clone = output.clone();
    drop(output);
    assert!(budget.output(vec![2]).is_err());
    drop(clone);
    assert!(budget.output(vec![2]).is_ok());
}

#[test]
fn rejected_output_never_charges_this_or_another_exchange() {
    let budget = OutputBudget::new();
    assert!(budget.output(Vec::with_capacity(OUTPUT_CAP as usize + 1)).is_err());
    let first = budget.output(vec![1; OUTPUT_CAP as usize]).unwrap();
    let second = OutputBudget::new().output(vec![2; OUTPUT_CAP as usize]).unwrap();
    assert_eq!(first[0], 1);
    assert_eq!(second[0], 2);
}
