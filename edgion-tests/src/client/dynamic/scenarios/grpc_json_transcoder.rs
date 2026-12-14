use crate::dynamic::{
    scenario::{PhaseSuite, Scenario, ScenarioRunFuture},
    ScenarioCtx,
};
use crate::framework::TestSuite;
use crate::suites::GrpcJsonTranscoderDynamicSuite;
use std::time::Duration;
fn valid() -> Box<dyn TestSuite> {
    Box::new(GrpcJsonTranscoderDynamicSuite {
        valid: true,
        timeout_short: false,
        convert_status: false,
    })
}
fn status_enabled() -> Box<dyn TestSuite> {
    Box::new(GrpcJsonTranscoderDynamicSuite {
        valid: true,
        timeout_short: false,
        convert_status: true,
    })
}
fn invalid() -> Box<dyn TestSuite> {
    Box::new(GrpcJsonTranscoderDynamicSuite {
        valid: false,
        timeout_short: false,
        convert_status: false,
    })
}
fn short() -> Box<dyn TestSuite> {
    Box::new(GrpcJsonTranscoderDynamicSuite {
        valid: true,
        timeout_short: true,
        convert_status: false,
    })
}
static PHASES: &[PhaseSuite] = &[
    PhaseSuite {
        name: "status-enabled",
        factory: status_enabled,
    },
    PhaseSuite {
        name: "short",
        factory: short,
    },
    PhaseSuite {
        name: "valid",
        factory: valid,
    },
    PhaseSuite {
        name: "invalid",
        factory: invalid,
    },
    PhaseSuite {
        name: "deleted",
        factory: invalid,
    },
];
fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        ctx.assert_phase(SCENARIO, "valid").await?;
        ctx.apply_dir("updates/invalid").await?;
        ctx.wait_phase(SCENARIO, "invalid", Duration::from_secs(15)).await?;
        ctx.apply_dir("updates/recovery").await?;
        ctx.wait_phase(SCENARIO, "valid", Duration::from_secs(15)).await?;
        ctx.apply_dir("updates/timeout-invalid").await?;
        ctx.wait_phase(SCENARIO, "invalid", Duration::from_secs(15)).await?;
        ctx.apply_dir("updates/timeout-short").await?;
        ctx.wait_phase(SCENARIO, "short", Duration::from_secs(15)).await?;
        let enabled = async {
            ctx.apply_dir("updates/status-enabled").await?;
            ctx.wait_phase(SCENARIO, "status-enabled", Duration::from_secs(15))
                .await
        }
        .await;
        // Restore the opaque generation even after a partial apply or failed probe.
        let restored = async {
            ctx.apply_dir("updates/timeout-default").await?;
            ctx.wait_phase(SCENARIO, "valid", Duration::from_secs(15)).await
        }
        .await;
        if let (Err(error), Err(reset)) = (&enabled, &restored) {
            anyhow::bail!("{error:#}; restoring opaque status also failed: {reset:#}");
        }
        enabled?;
        restored?;
        ctx.delete_resources("delete/resources_to_delete.txt").await?;
        ctx.wait_phase(SCENARIO, "deleted", Duration::from_secs(15)).await?;
        ctx.apply_dir("updates/recovery").await?;
        ctx.wait_phase(SCENARIO, "valid", Duration::from_secs(15)).await?;
        Ok(())
    })
}
pub static SCENARIO: &Scenario = &Scenario {
    id: "GrpcJsonTranscoderDynamic",
    conf_path: "EdgionPlugins/GrpcJsonTranscoder/DynamicTest",
    run,
    phases: PHASES,
};
