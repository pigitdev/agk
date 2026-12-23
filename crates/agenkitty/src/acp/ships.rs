//! Ships as a client sees them: starting the watch once `ship` pushed,
//! carrying on what an earlier Snout watched, and the person's own steps.

use agenkitty_core::ship::{
    SHIP_ANSWER_REQUEST, SHIP_BACK_REQUEST, SHIP_DIFF_REQUEST, SHIP_EDIT_REQUEST,
    SHIP_PAUSE_REQUEST, SHIP_REPLY_REQUEST, SHIP_REPORT_META, SHIP_STATUS_EVENT, SHIP_STOP_REQUEST,
    ShipStatus,
};
use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

use super::rpc::{error, success};
use crate::args::SessionOptions;
use crate::shipping::{Gh, ShipSession};
use crate::supervisor::FrameworkRunner;
use crate::tools::session::{redact_json, redact_text};

pub(super) const REQUESTS: [&str; 7] = [
    SHIP_ANSWER_REQUEST,
    SHIP_PAUSE_REQUEST,
    SHIP_STOP_REQUEST,
    SHIP_REPLY_REQUEST,
    SHIP_EDIT_REQUEST,
    SHIP_DIFF_REQUEST,
    SHIP_BACK_REQUEST,
];

pub(super) fn status_frame(status: &ShipStatus) -> Value {
    let params = serde_json::to_value(status)
        .map(|status| redact_json(&status))
        .unwrap_or_default();
    json!({"jsonrpc":"2.0","method":SHIP_STATUS_EVENT,"params":params})
}

/// The branch a finished call of `ship` pushed, from the call's update.
pub(super) fn pushed(update: &Value) -> Option<&str> {
    let report = update["params"]["update"]["_meta"].get(SHIP_REPORT_META)?;
    (report["action"] == "push").then(|| report["branch"].as_str())?
}

/// Review and watch the branch a call of `ship` pushed.
pub(super) fn start(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    branch: &str,
    session: ShipSession,
) -> Result<()> {
    let workspace = runner
        .session_workspace()
        .context("Shipping needs an open workspace")?;
    let host = options.ship_host(workspace)?;
    options.ships().start(workspace, branch, session, host)
}

/// Carry on this workspace's ships, and the frames that show the others.
pub(super) fn resume(options: &SessionOptions, runner: &FrameworkRunner) -> Vec<Value> {
    let Some(workspace) = runner.session_workspace() else {
        return Vec::new();
    };
    options
        .ships()
        .resume(workspace, || options.ship_host(workspace))
        .iter()
        .map(status_frame)
        .collect()
}

pub(super) async fn request(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    method: &str,
    id: Value,
    params: &Value,
) -> Value {
    match act(options, runner, method, params).await {
        Ok(result) => success(id, result),
        Err(err) => error(id, -32010, &redact_text(&format!("{err:#}"))),
    }
}

async fn act(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    method: &str,
    params: &Value,
) -> Result<Value> {
    let workspace = runner
        .session_workspace()
        .context("Shipping needs an open workspace")?;
    let ship = params["id"].as_str().context("Name the ship")?;
    let text = |name: &str| params[name].as_str().unwrap_or_default().trim().to_owned();
    let number = |name: &str| {
        params[name]
            .as_u64()
            .with_context(|| format!("`{name}` is missing"))
    };
    let ships = options.ships();
    match method {
        SHIP_ANSWER_REQUEST => ships.answer(
            workspace,
            ship,
            number("card")?,
            usize::try_from(number("choice")?)?,
        )?,
        SHIP_PAUSE_REQUEST => ships.pause(workspace, ship, || options.ship_host(workspace))?,
        SHIP_STOP_REQUEST => ships.stop(workspace, ship)?,
        SHIP_REPLY_REQUEST => {
            let words = text("words");
            if words.is_empty() {
                bail!("Say what to do about it");
            }
            ships.reply(
                workspace,
                ship,
                usize::try_from(number("finding")?)?,
                &words,
            )?;
        }
        SHIP_EDIT_REQUEST => {
            ships
                .edit(
                    &Gh::from_environment(),
                    workspace,
                    ship,
                    &text("title"),
                    &text("body"),
                )
                .await?;
        }
        SHIP_DIFF_REQUEST => return Ok(json!({"diff": ships.diff(workspace, ship).await?})),
        SHIP_BACK_REQUEST => return Ok(json!({"branch": ships.back(workspace, ship).await?})),
        _ => bail!("Method not supported"),
    }
    Ok(json!({}))
}
