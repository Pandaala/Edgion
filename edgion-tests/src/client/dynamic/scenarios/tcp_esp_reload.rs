// TcpEspReload dynamic scenario.
//
// Verify ACL changes and local source-IP budget continuity on one TCPRoute.

use crate::dynamic::scenario::{PhaseSuite, Scenario};
use crate::dynamic::ScenarioCtx;
use crate::framework::TestSuite;
use crate::suites;
use anyhow::Result;
use std::pin::Pin;
use std::time::{Duration, Instant};

fn allow() -> Box<dyn TestSuite> {
    Box::new(suites::TcpEspReloadAllowTestSuite)
}

fn deny() -> Box<dyn TestSuite> {
    Box::new(suites::TcpEspReloadDenyTestSuite)
}

static PHASES: &[PhaseSuite] = &[
    PhaseSuite {
        name: "initial",
        factory: allow,
    },
    PhaseSuite {
        name: "deny",
        factory: deny,
    },
    PhaseSuite {
        name: "local",
        factory: allow,
    },
    PhaseSuite {
        name: "raised",
        factory: allow,
    },
    PhaseSuite {
        name: "exhausted",
        factory: deny,
    },
    PhaseSuite {
        name: "restored",
        factory: allow,
    },
];

fn run(ctx: ScenarioCtx) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> {
    Box::pin(async move {
        let timeout = Duration::from_secs(15);
        let result: Result<()> = async {
            ctx.apply_dir("updates/to_allow").await?;
            ctx.wait_phase(SCENARIO, "initial", timeout).await?;
            ctx.apply_dir("updates/to_deny").await?;
            ctx.wait_phase(SCENARIO, "deny", timeout).await?;

            // Starting from deny makes the first echo evidence of the new
            // policy. A repeated run can encounter a retained, depleted bucket.
            // Leave room for milli-token rounding on repeated refill probes.
            ctx.apply_dir("updates/local_1").await?;
            ctx.wait_phase(SCENARIO, "local", Duration::from_secs(90)).await?;
            let start = Instant::now();
            ctx.assert_phase(SCENARIO, "exhausted").await?;

            // Only a capacity increase can admit the next echo before refill.
            // Never poll the denial: a retry would hide an extra fresh token.
            ctx.apply_dir("updates/local_2").await?;
            ctx.wait_phase(SCENARIO, "raised", timeout).await?;
            ctx.assert_phase(SCENARIO, "exhausted").await?;
            anyhow::ensure!(
                start.elapsed() < Duration::from_secs(30),
                "Reload exceeded the refill guard"
            );
            Ok(())
        }
        .await;
        let restored = async {
            ctx.apply_dir("updates/to_allow").await?;
            ctx.wait_phase(SCENARIO, "restored", timeout).await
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
    id: "TcpEspReload",
    conf_path: "TCPRoute/StreamPlugins/DynamicTest",
    run,
    phases: PHASES,
};
