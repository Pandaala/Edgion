// ObservedGenHighFreq dynamic scenario.
//
// Applies 10 rapid Gateway spec changes (generation 1→11) and asserts that
// the controller's observedGeneration catches up to the final generation.

use crate::dynamic::scenario::{PhaseSuite, Scenario};
use crate::dynamic::ScenarioCtx;
use crate::framework::TestSuite;
use crate::suites;
use anyhow::Result;
use std::pin::Pin;
use std::time::Duration;

fn initial() -> Box<dyn TestSuite> {
    Box::new(suites::HighFreqInitialTestSuite)
}

fn final_phase() -> Box<dyn TestSuite> {
    Box::new(suites::HighFreqFinalTestSuite)
}

static PHASES: &[PhaseSuite] = &[
    PhaseSuite {
        name: "initial",
        factory: initial,
    },
    PhaseSuite {
        name: "final",
        factory: final_phase,
    },
];

fn run(ctx: ScenarioCtx) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> {
    Box::pin(async move {
        let scenario = SCENARIO;
        ctx.assert_phase(scenario, "initial").await?;
        for i in 1..=10 {
            let dir = format!("updates/iter{}", i);
            ctx.apply_dir(&dir).await?;
        }
        ctx.wait_phase(scenario, "final", Duration::from_secs(30)).await?;
        // An annotation-only update does not advance the Gateway generation.
        // Observe the warning before restoring the original final manifest.
        for (dir, expect_warning) in [("updates/annotation-typo", true), ("updates/iter10", false)] {
            ctx.apply_dir(dir).await?;
            suites::status::helpers::wait_resource_status(
                &ctx.test_ctx,
                "Gateway",
                "edgion-test",
                "observed-gen-highfreq-gateway",
                Duration::from_secs(30),
                |gateway| {
                    let Some(conditions) = gateway["status"]["conditions"].as_array() else {
                        return false;
                    };
                    let warning = conditions.iter().find(|c| c["type"] == "InvalidAnnotation");
                    conditions
                        .iter()
                        .any(|c| c["type"] == "Accepted" && c["status"] == "True")
                        && match warning {
                            Some(c) => {
                                expect_warning
                                    && c["status"] == "True"
                                    && c["message"]
                                        .as_str()
                                        .is_some_and(|s| s.contains("edgion.io/enable-htp2"))
                            }
                            None => !expect_warning,
                        }
                },
            )
            .await
            .map_err(anyhow::Error::msg)?;
        }
        Ok(())
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "ObservedGenHighFreq",
    conf_path: "Status/ObservedGeneration/HighFrequency/DynamicTest",
    run,
    phases: PHASES,
};
