use super::super::tests::{assert_staging_matches, frozen_single_member, generation, seeded_staging_transaction};
use super::*;

#[test]
fn single_member_capture_keys_can_first_change_on_a_later_match() {
    // One operator normally has a fixed capture policy. Feed a mixed
    // sequence directly to staging to guard against checking only match 0.
    let generation = generation("SecAction \"id:1,phase:1,pass,setvar:'tx.trace=%{tx.trace}[%{tx.0}%{tx.1}]'\"\n");
    let mut tx = seeded_staging_transaction(&generation, &[], RuntimeLimits::default());
    let matches = || {
        vec![
            MemberMatch::default(),
            MemberMatch {
                captures: vec![CaptureEntry {
                    key: b"1".to_vec().into(),
                    value: b"new".to_vec().into(),
                }],
                ..MemberMatch::default()
            },
            MemberMatch::default(),
        ]
    };
    let mut oracle = seeded_staging_transaction(&generation, &[], RuntimeLimits::default());
    assert_eq!(
        frozen_single_member(&mut oracle, generation.units[0], &mut matches()),
        Ok(true)
    );
    let mut staged = std::mem::take(&mut tx.tx);
    tx.tx.retained_bytes = staged.retained_bytes;
    let _checkpoint = staged.begin_unit();
    tx.capture_keys = tx
        .stage_single_member_unit(
            generation.units[0],
            &mut staged,
            &mut TxJournal::default(),
            &mut matches(),
        )
        .unwrap();
    tx.tx = staged;
    assert_staging_matches(&tx, &oracle);
    assert_eq!(tx.capture_keys, [MatchValue::Owned(b"1".to_vec())]);
    assert_eq!(tx.tx_value(b"0"), None);
    assert_eq!(tx.tx_value(b"trace"), Some(b"[old-capture][new][new]".as_slice()));
}
