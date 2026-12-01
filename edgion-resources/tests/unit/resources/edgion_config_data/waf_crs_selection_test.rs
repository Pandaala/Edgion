use super::*;
use serde::Deserialize;

#[test]
fn enabled_admission_charges_before_reporting_a_missing_id() {
    use edgion_waf::seclang::{
        compile_rule_bundles_with_selection, FrontendLimits, Phase, PhaseDefaults, SemanticValidationContext,
    };

    let selection: WafRuleSelection = serde_json::from_str(r#"{"include":true}"#).unwrap();
    let prepared = selection.prepare().unwrap();
    let check = |limit, admission: CrsSelectionAdmission| {
        let mut limits = FrontendLimits::default();
        limits.compiler.max_group_key_record_comparisons = limit;
        let defaults = [PhaseDefaults::pass(Phase::RequestHeaders, true, true)];
        let context = SemanticValidationContext::try_new(Some(Phase::RequestHeaders), &defaults).unwrap();
        compile_rule_bundles_with_selection(
            &[],
            "SecAction \"id:1,phase:1,pass\"\n",
            context,
            limits,
            &prepared,
            0,
            |generation, budget| admission.validate::<MissingCrsInfrastructure>(generation, budget),
            None,
        )
    };
    // The one-rule compiler path fits under this cap; the enabled inventory scan does not.
    let limit = REQUIRED.len();
    assert!(check(limit, CrsSelectionAdmission(false)).is_ok());
    assert!(
        matches!(check(limit, CrsSelectionAdmission(true)), Err(WafSelectionCompileError::Frontend(
        FrontendError::Compiler(CompilerError::GroupKeyRecordComparisonLimit { limit: reported })
    )) if reported == limit)
    );
    assert!(matches!(
        check(4 * limit, CrsSelectionAdmission(true)),
        Err(WafSelectionCompileError::Admission(MissingCrsInfrastructure(900990)))
    ));
}

#[test]
fn infrastructure_inventory_matches_retained_crs_provenance() {
    #[derive(Deserialize)]
    struct Manifest {
        units: Vec<Unit>,
    }
    #[derive(Deserialize)]
    struct Unit {
        id: u64,
        source: String,
        excluded_capabilities: Vec<String>,
    }
    let manifest: Manifest = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../config/waf/crs-4.25.1-supported-v1/provenance.json"
    )))
    .unwrap();
    let mut expected = vec![900990, 9900301];
    for unit in manifest.units {
        let infrastructure_file = matches!(
            unit.source.as_str(),
            "REQUEST-901-INITIALIZATION.conf"
                | "REQUEST-949-BLOCKING-EVALUATION.conf"
                | "RESPONSE-959-BLOCKING-EVALUATION.conf"
                | "RESPONSE-980-CORRELATION.conf"
        );
        if unit.excluded_capabilities.is_empty() && (infrastructure_file || (11..=18).contains(&(unit.id % 1000))) {
            expected.push(unit.id);
        }
    }
    expected.sort_unstable();
    assert_eq!(REQUIRED, expected);
}
