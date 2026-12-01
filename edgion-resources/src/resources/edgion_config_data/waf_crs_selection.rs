//! Admission for the shipped CRS 4.25.1 supported-v1 package.
use edgion_waf::seclang::{
    CompiledGeneration, CompilerError, FrontendError, WafRuleMetadataBudget, WafRuleSelection, WafSelectionCompileError,
};
use serde::{Deserialize, Serialize};

const CORE: &str = "eaccaa84c1126f3cc0a12c4fcdad31b98a4a592b2716f11038774f73279242b7";
const STANDARD: &str = "2b0252a6187f7f50a8779ae49229cfd3a7f6ed9df6bd982ab0dd892079ab27ec";
const STRICT: &str = "8fb13c2168a4907362643656b8b60bda770642dc807f251a46553b00199cf411";

// Sorted root IDs from the pinned package: setup and tuning, retained 901 initialization,
// per-file paranoia gates, complete 949/959 score transfers and decisions, and 980 reporting.
const REQUIRED: &[u64] = &[
    900990, 901001, 901100, 901110, 901111, 901115, 901120, 901125, 901130, 901140, 901141, 901142, 901143, 901160,
    901162, 901163, 901164, 901165, 901167, 901168, 901169, 901170, 901171, 901180, 901181, 901200, 901340, 901350,
    901400, 901410, 901450, 901500, 901510, 911011, 911012, 911013, 911014, 911015, 911016, 911017, 911018, 913011,
    913012, 913013, 913014, 913015, 913016, 913017, 913018, 920011, 920012, 920013, 920014, 920015, 920016, 920017,
    920018, 921011, 921012, 921013, 921014, 921015, 921016, 921017, 921018, 930011, 930012, 930013, 930014, 930015,
    930016, 930017, 930018, 931011, 931012, 931013, 931014, 931015, 931016, 931017, 931018, 932011, 932012, 932013,
    932014, 932015, 932016, 932017, 932018, 933011, 933012, 933013, 933014, 933015, 933016, 933017, 933018, 934011,
    934012, 934013, 934014, 934015, 934016, 934017, 934018, 941011, 941012, 941013, 941014, 941015, 941016, 941017,
    941018, 942011, 942012, 942013, 942014, 942015, 942016, 942017, 942018, 943011, 943012, 943013, 943014, 943015,
    943016, 943017, 943018, 944011, 944012, 944013, 944014, 944015, 944016, 944017, 944018, 949011, 949012, 949013,
    949014, 949015, 949016, 949017, 949018, 949052, 949053, 949054, 949055, 949059, 949060, 949061, 949062, 949063,
    949110, 949111, 949152, 949153, 949154, 949155, 949159, 949160, 949161, 949162, 949163, 950011, 950012, 950013,
    950014, 950015, 950016, 950017, 950018, 951011, 951012, 951013, 951014, 951015, 951016, 951017, 951018, 952011,
    952012, 952013, 952014, 952015, 952016, 952017, 952018, 953011, 953012, 953013, 953014, 953015, 953016, 953017,
    953018, 954011, 954012, 954013, 954014, 954015, 954016, 954017, 954018, 955011, 955012, 955013, 955014, 955015,
    955016, 955017, 955018, 956011, 956012, 956013, 956014, 956015, 956016, 956017, 956018, 959011, 959012, 959013,
    959014, 959015, 959016, 959017, 959018, 959052, 959053, 959054, 959055, 959059, 959060, 959061, 959062, 959063,
    959100, 959101, 959152, 959153, 959154, 959155, 959159, 959160, 959161, 959162, 959163, 980011, 980012, 980013,
    980014, 980015, 980016, 980017, 980018, 980041, 980042, 980043, 980044, 980045, 980046, 980047, 980048, 980049,
    980050, 980051, 980099, 980170, 9900301,
];

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, thiserror::Error)]
#[error("ruleSelection.include must retain supported CRS infrastructure rule {0}")]
pub struct MissingCrsInfrastructure(pub u64);

impl MissingCrsInfrastructure {
    /// Locate the owning reference in an aggregate that failed package admission.
    pub fn belongs_to_bundle(self, digest: &str) -> bool {
        if self.0 == 9900301 {
            matches!(digest, STANDARD | STRICT)
        } else {
            digest == CORE
        }
    }
}

pub(crate) struct CrsSelectionAdmission(bool);

impl CrsSelectionAdmission {
    /// Callers supply canonical digests verified against the actual candidate contents.
    pub(crate) fn for_bundles<'a>(selection: &WafRuleSelection, digests: impl Iterator<Item = &'a str>) -> Self {
        let mut core = false;
        let mut tuning = false;
        if selection.has_include() {
            for digest in digests {
                core |= digest == CORE;
                tuning |= matches!(digest, STANDARD | STRICT);
            }
        }
        Self(core && tuning)
    }

    pub(crate) fn validate<E: From<MissingCrsInfrastructure>>(
        &self,
        generation: &CompiledGeneration,
        budget: &mut WafRuleMetadataBudget<'_>,
    ) -> Result<(), WafSelectionCompileError<E>> {
        if self.0 {
            // A binary search can halve the remaining range ceil(log2(n)) times and compare
            // once more. Reserve the final presence scan as well, before reading any unit.
            const SEARCH_COMPARISONS: usize = REQUIRED.len().next_power_of_two().ilog2() as usize + 1;
            let records = generation
                .rule_unit_count()
                .checked_mul(SEARCH_COMPARISONS)
                .and_then(|count| count.checked_add(REQUIRED.len()))
                .ok_or(FrontendError::from(CompilerError::PreflightArithmetic))?;
            budget.charge_records(records).map_err(FrontendError::from)?;
            let mut present = [false; REQUIRED.len()];
            for unit in generation.rule_units() {
                if let Ok(index) = REQUIRED.binary_search(&unit.id()) {
                    present[index] = true;
                }
            }
            if let Some(index) = present.iter().position(|found| !found) {
                return Err(WafSelectionCompileError::Admission(
                    MissingCrsInfrastructure(REQUIRED[index]).into(),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/resources/edgion_config_data/waf_crs_selection_test.rs"]
mod tests;
