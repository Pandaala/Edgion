use crate::dynamic::scenario::{PhaseSuite, Scenario};
use crate::dynamic::ScenarioCtx;
use crate::framework::TestSuite;
use crate::suites::{AcmeGatewayRefOwnershipPhase, AcmeGatewayRefOwnershipTestSuite};
use anyhow::Result;
use std::pin::Pin;
use std::time::Duration;

fn selected_a() -> Box<dyn TestSuite> {
    Box::new(AcmeGatewayRefOwnershipTestSuite::new(
        AcmeGatewayRefOwnershipPhase::SelectedA,
    ))
}

fn selected_b() -> Box<dyn TestSuite> {
    Box::new(AcmeGatewayRefOwnershipTestSuite::new(
        AcmeGatewayRefOwnershipPhase::SelectedB,
    ))
}

fn invalid_account() -> Box<dyn TestSuite> {
    Box::new(AcmeGatewayRefOwnershipTestSuite::new(
        AcmeGatewayRefOwnershipPhase::InvalidAccount,
    ))
}

fn invalid_eab() -> Box<dyn TestSuite> {
    Box::new(AcmeGatewayRefOwnershipTestSuite::new(
        AcmeGatewayRefOwnershipPhase::InvalidEab,
    ))
}

fn restored_references() -> Box<dyn TestSuite> {
    Box::new(AcmeGatewayRefOwnershipTestSuite::new(
        AcmeGatewayRefOwnershipPhase::RestoredReferences,
    ))
}

fn removed() -> Box<dyn TestSuite> {
    Box::new(AcmeGatewayRefOwnershipTestSuite::new(
        AcmeGatewayRefOwnershipPhase::Removed,
    ))
}

fn expired() -> Box<dyn TestSuite> {
    Box::new(AcmeGatewayRefOwnershipTestSuite::new(
        AcmeGatewayRefOwnershipPhase::Expired,
    ))
}

static PHASES: &[PhaseSuite] = &[
    PhaseSuite {
        name: "invalid-account",
        factory: invalid_account,
    },
    PhaseSuite {
        name: "invalid-eab",
        factory: invalid_eab,
    },
    PhaseSuite {
        name: "restored-references",
        factory: restored_references,
    },
    PhaseSuite {
        name: "selected-a",
        factory: selected_a,
    },
    PhaseSuite {
        name: "selected-b",
        factory: selected_b,
    },
    PhaseSuite {
        name: "removed",
        factory: removed,
    },
    PhaseSuite {
        name: "expired",
        factory: expired,
    },
];

async fn reset_fixture(ctx: &ScenarioCtx) -> Result<()> {
    // Admin updates preserve status. Recreate the resource to seed the active
    // challenge again, including after a run stopped just after deletion.
    let acme = async {
        let fixture = "initial/02_EdgionAcme_ownership.yaml";
        ctx.apply_dir(fixture).await?;
        ctx.delete_resources("delete/edgionacme.txt").await?;
        ctx.apply_dir(fixture).await
    };
    let (a, b, challenge) = tokio::join!(
        ctx.apply_dir("initial/00_Gateway_gateway-a.yaml"),
        ctx.apply_dir("initial/01_Gateway_gateway-b.yaml"),
        acme,
    );
    if a.is_err() || b.is_err() || challenge.is_err() {
        anyhow::bail!("restore Gateway A: {a:?}, Gateway B: {b:?}, challenge: {challenge:?}");
    }
    ctx.wait_phase(SCENARIO, "restored-references", Duration::from_secs(15))
        .await
}

async fn transitions(ctx: &ScenarioCtx) -> Result<()> {
    let scenario = SCENARIO;
    reset_fixture(ctx).await?;
    // Keep EdgionAcme unchanged while its selected listener disappears and returns.
    ctx.apply_dir("updates/rename-listener").await?;
    ctx.wait_phase(scenario, "removed", Duration::from_secs(15)).await?;
    ctx.apply_dir("initial/00_Gateway_gateway-a.yaml").await?;
    ctx.wait_phase(scenario, "selected-a", Duration::from_secs(15)).await?;
    ctx.apply_dir("updates/invalid-account").await?;
    ctx.wait_phase(scenario, "invalid-account", Duration::from_secs(15))
        .await?;
    ctx.apply_dir("initial").await?;
    ctx.wait_phase(scenario, "restored-references", Duration::from_secs(15))
        .await?;
    ctx.apply_dir("updates/invalid-eab").await?;
    ctx.wait_phase(scenario, "invalid-eab", Duration::from_secs(15)).await?;
    ctx.apply_dir("initial").await?;
    ctx.wait_phase(scenario, "restored-references", Duration::from_secs(15))
        .await?;
    ctx.apply_dir("updates/retarget").await?;
    ctx.wait_phase(scenario, "selected-b", Duration::from_secs(15)).await?;
    ctx.apply_dir("updates/remove").await?;
    ctx.wait_phase(scenario, "removed", Duration::from_secs(15)).await?;
    // Admin PUT preserves status, so expiry cannot be injected in-place.
    // Delete then create so the expired challenge is the object's first status.
    ctx.delete_resources("delete/edgionacme.txt").await?;
    ctx.apply_dir("updates/expire").await?;
    ctx.wait_phase(scenario, "expired", Duration::from_secs(15)).await?;
    Ok(())
}

fn run(ctx: ScenarioCtx) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> {
    Box::pin(async move {
        let result = transitions(&ctx).await;
        match (result, reset_fixture(&ctx).await) {
            (Ok(()), restored) => restored,
            (Err(error), Ok(())) => Err(error),
            (Err(error), Err(restore)) => anyhow::bail!("{error:#}; fixture restoration failed: {restore:#}"),
        }
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "AcmeGatewayRefOwnership",
    conf_path: "Gateway/AcmeGatewayRefOwnership/DynamicTest",
    run,
    phases: PHASES,
};
