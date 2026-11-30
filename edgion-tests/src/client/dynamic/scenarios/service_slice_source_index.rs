use crate::dynamic::{scenario::ScenarioRunFuture, Scenario, ScenarioCtx};
use anyhow::{ensure, Context};
use tokio::process::Command;

fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        let probe = ctx
            .project_root
            .join("edgion-tests/integration/scripts/integration/test_service_slice_source_index.py");
        let mut command = Command::new("python3");
        if let Some(token) = &ctx.test_ctx.admin_token {
            command.env("EDGION_ADMIN_TOKEN", token);
        }
        let status = command
            .arg(probe)
            .args([
                "--controller-url",
                &ctx.controller_url,
                "--gateway-url",
                &ctx.gateway_url,
            ])
            .args([
                "--target-host",
                &ctx.test_ctx.target_host,
                "--http-port",
                &ctx.test_ctx.http_port.to_string(),
            ])
            .kill_on_drop(true)
            .status()
            .await
            .context("start ServiceSliceSourceIndex probe")?;
        ensure!(status.success(), "ServiceSliceSourceIndex probe exited with {status}");
        Ok(())
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "ServiceSliceSourceIndex",
    conf_path: "HTTPRoute/Basic",
    run,
    phases: &[],
};
