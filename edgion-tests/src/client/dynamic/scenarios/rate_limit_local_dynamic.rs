// RateLimitLocalDynamic scenario.

use crate::dynamic::scenario::{PhaseSuite, Scenario};
use crate::dynamic::ScenarioCtx;
use crate::framework::TestSuite;
use crate::suites;
use anyhow::Result;
use std::pin::Pin;
use std::time::Duration;

fn initial() -> Box<dyn TestSuite> {
    Box::new(suites::RateLimitLocalDynamicInitialTestSuite)
}
fn invalid() -> Box<dyn TestSuite> {
    Box::new(suites::RateLimitLocalDynamicInvalidTestSuite)
}
fn update() -> Box<dyn TestSuite> {
    Box::new(suites::RateLimitLocalDynamicUpdateTestSuite)
}

static PHASES: &[PhaseSuite] = &[
    PhaseSuite {
        name: "initial",
        factory: initial,
    },
    PhaseSuite {
        name: "invalid",
        factory: invalid,
    },
    PhaseSuite {
        name: "update",
        factory: update,
    },
];

fn run(ctx: ScenarioCtx) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> {
    Box::pin(async move {
        let timeout = Duration::from_secs(15);
        let result: Result<()> = async {
            ctx.apply_dir("initial/").await?;
            ctx.wait_phase(SCENARIO, "initial", timeout).await?;
            ctx.apply_dir("updates/invalid/").await?;
            ctx.wait_phase(SCENARIO, "invalid", timeout).await?;
            ctx.apply_dir("updates/").await?;
            ctx.wait_phase(SCENARIO, "update", timeout).await
        }
        .await;
        let restored = async {
            ctx.apply_dir("initial/EdgionPlugins_rate-limit-dynamic.yaml").await?;
            ctx.wait_phase(SCENARIO, "initial", timeout).await
        }
        .await;
        match (result, restored) {
            (Ok(()), restored) => restored,
            (Err(error), Ok(())) => Err(error),
            (Err(error), Err(restored)) => Err(anyhow::anyhow!("{error:#}; fixture restoration failed: {restored:#}")),
        }
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "RateLimitLocalDynamic",
    conf_path: "EdgionPlugins/RateLimitLocal/DynamicTest",
    run,
    phases: PHASES,
};
