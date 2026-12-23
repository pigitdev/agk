//! `/ship`, and what a ship's news means in the conversation (RFC-131,
//! board 16).

use agenkitty_core::ship::{
    SHIP_ANSWER_REQUEST, SHIP_BACK_REQUEST, SHIP_DIFF_REQUEST, SHIP_EDIT_REQUEST,
    SHIP_PAUSE_REQUEST, SHIP_REPLY_REQUEST, SHIP_STOP_REQUEST, ShipStatus,
};
use anyhow::Result;
use serde_json::{Value, json};

use super::App;
use super::notice::Notice;
use super::plans::{ShipAct, ShipNews};
use crate::bindings::Action;

const SHIP: &str = "Ship this conversation's work with the ship tool. First `commit` it: name \
     only the files your work here changed, and give a title and a body that say what changed, \
     why, and how it was checked. If a check fails, fix it and commit again. Then `push`, which \
     asks me first.";

impl App<'_> {
    /// `/ship` ships the work here. With nothing to ship it lists the ships.
    pub(super) async fn ship_command(&mut self, args: &str) {
        let words = args.trim();
        if words.eq_ignore_ascii_case("list") {
            self.plans.open_ships();
            return;
        }
        if self.client.is_none() {
            self.flash("Open a session first");
            return;
        }
        if words.is_empty() && !self.has_work().await {
            self.plans.open_ships();
            return;
        }
        let ask = if words.is_empty() {
            SHIP.to_owned()
        } else {
            format!("{SHIP}\n\n{words}")
        };
        self.ask_agent(ask).await;
    }

    /// Whether files here differ from the last commit, or commits here are
    /// on no remote. If git can't say, the agent finds out.
    async fn has_work(&self) -> bool {
        let workspace = &self.options.workspace;
        let git = |args: &'static [&'static str]| async move {
            tokio::process::Command::new("git")
                .arg("-C")
                .arg(workspace)
                .args(args)
                .stdin(std::process::Stdio::null())
                .output()
                .await
                .ok()
                .filter(|output| output.status.success())
                .map(|output| !output.stdout.trim_ascii().is_empty())
        };
        let (changed, unpushed) = tokio::join!(
            git(&["status", "--porcelain"]),
            git(&["log", "-1", "--format=%H", "HEAD", "--not", "--remotes"]),
        );
        changed.unwrap_or(true) || unpushed.unwrap_or(true)
    }

    /// Take in a ship's state from Snout.
    pub(super) fn ship_status(&mut self, params: &Value) {
        let Ok(status) = serde_json::from_value::<ShipStatus>(params.clone()) else {
            return;
        };
        let name = status.name();
        match self
            .plans
            .ship_status(&self.options.workspace, status.clone())
        {
            ShipNews::None => {}
            ShipNews::Started => {
                self.transcript
                    .ship_line("⇡", &format!("Shipping {name}"), &status.title)
            }
            ShipNews::NeedsYou(asks) => {
                let hint = if self.plans.focused {
                    "its tab in the pane answers it".to_owned()
                } else {
                    Action::TogglePane.hint("to answer")
                };
                self.transcript.ship_line(
                    "⇡",
                    &format!("{name} needs you"),
                    &format!("{asks} · {hint}"),
                );
                self.attention();
            }
            ShipNews::Ready => {
                self.transcript
                    .ship_line("✓", &format!("{name} is ready to merge"), &status.title);
                self.attention();
            }
            ShipNews::Over => {
                let (mark, how) = match &status.merged_by {
                    _ if status.state == agenkitty_core::ship::ShipState::Closed => {
                        ("⇡", "closed".to_owned())
                    }
                    Some(who) => ("✓", format!("merged by {who}")),
                    None => ("✓", "merged".to_owned()),
                };
                self.transcript
                    .ship_line(mark, &format!("{name} {how}"), &status.title);
                self.attention();
            }
            ShipNews::Failed(error) => {
                self.show_notice(Notice::error(&format!(
                    "Shipping {name} couldn't go on: {error}"
                )));
            }
        }
    }

    pub(super) async fn ship_act(&mut self, id: String, act: ShipAct) -> Result<()> {
        let Some(ship) = self.plans.ships.all.get(&id) else {
            return Ok(());
        };
        let (method, mut params) = match &act {
            ShipAct::Open => {
                if let Some(pull) = &ship.pull_request {
                    let url = pull.url.clone();
                    self.open_page(&url);
                }
                return Ok(());
            }
            ShipAct::Edit => {
                let text = format!("{}\n\n{}", ship.title, ship.body);
                self.pending_edit_ship = Some((id, text));
                return Ok(());
            }
            ShipAct::Answer { card, choice } => {
                (SHIP_ANSWER_REQUEST, json!({"card": card, "choice": choice}))
            }
            ShipAct::Pause => (SHIP_PAUSE_REQUEST, json!({})),
            ShipAct::Stop => (SHIP_STOP_REQUEST, json!({})),
            ShipAct::Reply { finding, words } => (
                SHIP_REPLY_REQUEST,
                json!({"finding": finding, "words": words}),
            ),
            ShipAct::Diff => (SHIP_DIFF_REQUEST, json!({})),
            ShipAct::Back => (SHIP_BACK_REQUEST, json!({})),
        };
        params["id"] = json!(id);
        self.ship_request(method, id, act, params).await
    }

    async fn ship_request(
        &mut self,
        method: &str,
        id: String,
        act: ShipAct,
        params: Value,
    ) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session from /accounts first");
            return Ok(());
        };
        let request = client.plan_run(method, params).await?;
        self.plans.ships.requests.push((request, id, act));
        Ok(())
    }

    /// The person closed their editor on a pull request's title and body.
    pub(super) async fn ship_edited(
        &mut self,
        id: String,
        before: &str,
        after: &str,
    ) -> Result<()> {
        if after.trim() == before.trim() {
            return Ok(());
        }
        let (title, body) = after.trim().split_once('\n').unwrap_or((after.trim(), ""));
        let params = json!({"id": id, "title": title.trim(), "body": body.trim()});
        self.ship_request(SHIP_EDIT_REQUEST, id, ShipAct::Edit, params)
            .await
    }

    /// Snout's answer to something asked of a ship. `false` when the frame
    /// answers something else.
    pub(super) fn ship_answered(&mut self, frame: &Value) -> bool {
        let Some(at) = frame["id"].as_u64().and_then(|id| {
            self.plans
                .ships
                .requests
                .iter()
                .position(|(asked, ..)| *asked == id)
        }) else {
            return false;
        };
        let (_, id, act) = self.plans.ships.requests.remove(at);
        let error = frame["error"]["message"].as_str();
        match (act, error) {
            (ShipAct::Diff, error) => {
                let diff = match error {
                    Some(error) => Err(error.to_owned()),
                    None => Ok(frame["result"]["diff"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()),
                };
                self.plans.ships.diff = Some((id, diff));
            }
            (_, Some(error)) => self.show_notice(Notice::error(error)),
            (ShipAct::Back, None) => {
                let branch = frame["result"]["branch"]
                    .as_str()
                    .unwrap_or("the base branch");
                self.flash(format!("On {branch}, up to date"));
            }
            (ShipAct::Edit, None) => self.flash("Pull request changed"),
            _ => {}
        }
        true
    }

    /// Open a web page in the person's browser.
    fn open_page(&mut self, url: &str) {
        if !url.starts_with("https://") {
            self.flash("That isn't a web page");
            return;
        }
        let program = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let opened = tokio::process::Command::new(program)
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match opened {
            Ok(_) => self.flash("Opened in your browser"),
            // Over SSH there may be no browser.
            Err(_) => self.flash(url.to_owned()),
        }
    }
}

#[cfg(test)]
#[path = "shipping_tests.rs"]
mod tests;
