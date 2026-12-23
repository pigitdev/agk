use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use snout_core::stream::{
    SESSION_GOAL_EVENT, SESSION_GOAL_META, SESSION_GOAL_OWNER_META, SESSION_TITLE_EVENT,
    SESSION_TITLE_META,
};
use snout_core::{SessionContextUsage, SessionUsage};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf, split,
};

const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const USAGE_CAPABILITY: &str = "io.github.pigitdev.snout/usage";
const USAGE_NOTIFICATION: &str = "_io.github.pigitdev.snout/session/usage";
const CATALOG_REQUEST: &str = "_io.github.pigitdev.snout/session/catalog";
const STEER_CAPABILITY: &str = "io.github.pigitdev.snout/steering";
const STEER_REQUEST: &str = "_io.github.pigitdev.snout/session/steer";
pub(crate) const STEER_NOTIFICATION: &str = "_io.github.pigitdev.snout/session/steered";

pub(crate) struct Client {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    frame: Vec<u8>,
    next_id: u64,
    pub session: String,
    pub title: Option<String>,
    /// What the session works toward until it holds, set with `/goal`.
    pub goal: Option<String>,
    /// The plan that carries the goal, by its name, while one does
    /// (RFC-123). The session is then free of it.
    pub goal_plan: Option<String>,
    /// Planning (RFC-123): the session's turns read and draft a plan.
    pub planning: bool,
    pub model: String,
    pub usage: Option<SessionUsage>,
    /// Each turn finished while this client was open, oldest first.
    pub turns: Vec<TurnRecord>,
    /// Total tokens at the last snapshot that ended a turn, or at the first
    /// snapshot. Snapshots sent during a turn do not move it.
    recorded_total: Option<u64>,
    pub opened: std::time::Instant,
    pub supports_steering: bool,
    config: Vec<Value>,
}

/// What one finished turn used, kept by the client for the usage panel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TurnRecord {
    pub usage: snout_core::Usage,
    pub cost: Option<f64>,
}

const TURN_HISTORY: usize = 240;

impl Client {
    /// A client for view tests: it shows `model` and is connected to nothing.
    #[cfg(test)]
    pub(crate) fn detached(model: &str) -> Self {
        let (transport, _) = tokio::io::duplex(1);
        let (reader, writer) = split(transport);
        Self {
            reader: BufReader::new(reader),
            writer,
            frame: Vec::new(),
            next_id: 1,
            session: String::new(),
            title: None,
            goal: None,
            goal_plan: None,
            planning: false,
            model: model.to_owned(),
            usage: None,
            turns: Vec::new(),
            recorded_total: None,
            opened: std::time::Instant::now(),
            supports_steering: false,
            config: Vec::new(),
        }
    }

    /// A detached client whose model reads images, or does not.
    #[cfg(test)]
    pub(crate) fn detached_with_vision(model: &str, vision: bool) -> Self {
        let mut client = Self::detached(model);
        client.config = vec![json!({
            "id": "model",
            "currentValue": model,
            "options": [{"value": model, "name": model, "_meta": {(crate::app::attachments::VISION_META): vision}}],
        })];
        client
    }

    pub async fn open(
        transport: DuplexStream,
        workspace: &Path,
        thread: Option<&str>,
        mut replay: impl FnMut(&Value),
    ) -> Result<Self> {
        tokio::time::timeout(OPEN_TIMEOUT, async {
            let (reader, writer) = split(transport);
            let mut client = Self {
                reader: BufReader::new(reader),
                writer,
                frame: Vec::new(),
                next_id: 1,
                session: String::new(),
                title: None,
                goal: None,
            goal_plan: None,
            planning: false,
                model: String::new(),
                usage: None,
                turns: Vec::new(),
                recorded_total: None,
                opened: std::time::Instant::now(),
                supports_steering: false,
                config: Vec::new(),
            };
            let initialize = client
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientInfo": {"name": "snout-tui"},
                        "clientCapabilities": {"_meta": {(USAGE_CAPABILITY): true, (STEER_CAPABILITY): true, (SESSION_TITLE_META): true, (snout_core::stream::TURN_REPLAY_META): true}}
                    }),
                )
                .await?;
            let init = client.result(initialize, |_| {}).await?;
            ensure!(init["protocolVersion"] == 1, "Snout ACP v1 is required");
            client.supports_steering = init["agentCapabilities"]["_meta"][STEER_CAPABILITY] == true;

            let workspace = workspace
                .to_str()
                .context("ACP requires a UTF-8 workspace path")?;
            let mut params = json!({"cwd": workspace, "mcpServers": []});
            let method = if let Some(thread) = thread {
                params["sessionId"] = json!(thread);
                params["_meta"][snout_core::stream::TURN_REPLAY_META] = json!(true);
                "session/load"
            } else {
                "session/new"
            };
            let open = client.request(method, params).await?;
            let result = client.result(open, &mut replay).await?;
            client.session = thread
                .or_else(|| result["sessionId"].as_str())
                .context("Snout did not return a session ID")?
                .to_owned();
            client.update_config(&result);
            if thread.is_none() {
                // A new session starts its turn history from nothing and
                // carries its opening measurement in the response.
                client.recorded_total = Some(0);
                client.update_config_usage(&result);
            }
            client.title = result["_meta"][SESSION_TITLE_META].as_str().map(str::to_owned);
            client.goal = result["_meta"][SESSION_GOAL_META].as_str().map(str::to_owned);
            client.goal_plan = goal_plan(&result["_meta"]);
            client.planning = result["_meta"][snout_agent::plan::PLAN_PLANNING_META].is_object();
            Ok(client)
        })
        .await
        .context("Snout session setup timed out")?
    }

    pub async fn catalog(&mut self, kind: &str) -> Result<u64> {
        self.request(
            CATALOG_REQUEST,
            json!({"sessionId":self.session,"kind":kind}),
        )
        .await
    }

    pub async fn list_sessions(&mut self, workspace: &Path, cursor: Option<&str>) -> Result<u64> {
        let cwd = workspace
            .to_str()
            .context("ACP requires a UTF-8 workspace path")?;
        self.request(
            "session/list",
            json!({"cwd":cwd,"cursor":cursor,
            "_meta":{(crate::app::sessions::RECENT):true}}),
        )
        .await
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        Ok(id)
    }

    pub async fn prompt(
        &mut self,
        parts: &[crate::app::attachments::PromptPart<'_>],
        tray: &crate::app::attachments::Tray,
    ) -> Result<u64> {
        let blocks = parts
            .iter()
            .map(crate::app::attachments::PromptPart::block)
            .chain(
                tray.items
                    .iter()
                    .filter(|attachment| {
                        matches!(attachment, crate::app::attachments::Attachment::File(_))
                    })
                    .map(crate::app::attachments::Attachment::block),
            )
            .collect::<Result<Vec<_>>>()?;
        self.request(
            "session/prompt",
            json!({"sessionId": self.session, "prompt":blocks}),
        )
        .await
    }

    pub async fn steer(&mut self, text: &str) -> Result<u64> {
        self.request(
            STEER_REQUEST,
            json!({"sessionId": self.session, "text": text}),
        )
        .await
    }

    /// Start, pause or answer a plan run: `method` is one of the plan run
    /// requests, and `params` name the plan.
    pub async fn plan_run(&mut self, method: &str, mut params: Value) -> Result<u64> {
        params["sessionId"] = json!(self.session);
        self.request(method, params).await
    }

    /// Run a failed plan draft again, or let it go when `retry` is false.
    pub async fn plan_draft_action(&mut self, draft: &str, retry: bool) -> Result<u64> {
        let method = if retry {
            snout_agent::plan::PLAN_DRAFT_RETRY_REQUEST
        } else {
            snout_agent::plan::PLAN_DRAFT_DISMISS_REQUEST
        };
        self.request(method, json!({"sessionId": self.session, "draftId": draft}))
            .await
    }

    pub fn accepts_images(&self) -> bool {
        self.config_option("model")
            .and_then(|option| option["options"].as_array())
            .is_some_and(|options| {
                options.iter().any(|option| {
                    option["value"] == self.model
                        && option["_meta"][crate::app::attachments::VISION_META] == true
                })
            })
    }

    pub async fn cancel(&mut self) -> Result<()> {
        self.send(json!({
            "jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.session}
        }))
        .await
    }

    pub async fn configure(&mut self, key: &str, value: Value) -> Result<u64> {
        self.request(
            "session/set_config_option",
            json!({
                "sessionId": self.session, "configId": key, "value": value
            }),
        )
        .await
    }

    pub async fn respond(&mut self, id: Value, option: Option<String>) -> Result<()> {
        let outcome = match option {
            Some(option) => json!({"outcome": "selected", "optionId": option}),
            None => json!({"outcome": "cancelled"}),
        };
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}}))
            .await
    }

    async fn send(&mut self, frame: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&frame)?;
        bytes.push(b'\n');
        self.writer.write_all(&bytes).await?;
        Ok(())
    }

    pub async fn receive(&mut self) -> Result<Value> {
        // No size cap: a replayed session can hold large images.
        let count = self.reader.read_until(b'\n', &mut self.frame).await?;
        ensure!(count > 0, "Snout session disconnected");
        ensure!(self.frame.ends_with(b"\n"), "Invalid ACP frame");
        let frame = serde_json::from_slice(&self.frame).context("Invalid ACP response");
        self.frame.clear();
        frame
    }

    async fn result(&mut self, id: u64, mut update: impl FnMut(&Value)) -> Result<Value> {
        loop {
            let mut frame = self.receive().await?;
            if frame["id"].as_u64() == Some(id) {
                if let Some(error) = frame["error"]["message"].as_str() {
                    anyhow::bail!("{error}");
                }
                return Ok(frame["result"].take());
            }
            if frame["method"] == "session/update" {
                update(&frame["params"]["update"]);
            }
            if frame["method"] == SESSION_GOAL_EVENT && frame["params"]["sessionId"] == self.session
            {
                update(&goal_update(&frame["params"]));
            }
            self.update_usage(&frame);
            self.update_title(&frame);
        }
    }

    pub async fn session_action(
        &mut self,
        action: &str,
        argument: Option<(&str, &str)>,
    ) -> Result<Value> {
        let mut params = json!({"sessionId":self.session});
        if let Some((key, value)) = argument {
            params[key] = json!(value);
        }
        tokio::time::timeout(OPEN_TIMEOUT, async {
            let id = self
                .request(
                    &format!("_io.github.pigitdev.snout/session/{action}"),
                    params,
                )
                .await?;
            self.result(id, |_| {}).await
        })
        .await
        .context("Snout session command timed out")?
    }

    pub fn update_title(&mut self, frame: &Value) {
        if frame["method"] == SESSION_TITLE_EVENT
            && frame["params"]["sessionId"] == self.session
            && let Some(title) = frame["params"]["title"].as_str()
        {
            self.title = Some(title.to_owned());
        }
    }

    pub fn update_usage(&mut self, frame: &Value) {
        if let Some(mut usage) = read_usage(frame) {
            self.record_turn(&usage);
            // A snapshot sent on open or during a turn has no turn of its
            // own, so the last finished turn stays on show.
            if usage.last_turn.is_none() {
                usage.last_turn = self
                    .usage
                    .as_ref()
                    .and_then(|usage| usage.last_turn.clone());
            }
            self.usage = Some(usage);
        }
    }

    /// Keep a finished turn when its snapshot adds usage to the last turn
    /// kept. The first snapshot is the replayed or opening total, so it starts
    /// the history. A snapshot sent during a turn has no `last_turn` and waits
    /// for the one that ends it.
    fn record_turn(&mut self, usage: &SessionUsage) {
        let total = usage.turns.merge(usage.compaction).total();
        let Some(before) = self.recorded_total else {
            self.recorded_total = Some(total);
            return;
        };
        let Some(turn) = &usage.last_turn else {
            return;
        };
        self.recorded_total = Some(total);
        if total <= before {
            return;
        }
        if self.turns.len() == TURN_HISTORY {
            self.turns.remove(0);
        }
        self.turns.push(TurnRecord {
            usage: turn.generation.merge(turn.compaction),
            cost: turn.cost.as_ref().map(|cost| cost.amount),
        });
    }

    /// A settings change can carry the context measured for the new model.
    pub fn update_config_usage(&mut self, result: &Value) {
        let Ok(fresh) =
            serde_json::from_value::<SessionUsage>(result["_meta"][USAGE_CAPABILITY].clone())
        else {
            return;
        };
        match self.usage.as_mut() {
            Some(usage) => usage.context = fresh.context,
            None => self.usage = Some(fresh),
        }
    }

    pub fn update_config(&mut self, result: &Value) {
        if let Some(options) = result["configOptions"].as_array() {
            self.config.clone_from(options);
            let model = self
                .selected("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if !self.model.is_empty()
                && model != self.model
                && let Some(usage) = self.usage.as_mut()
            {
                usage.context = None;
            }
            self.model = model;
        }
    }

    fn config_option(&self, key: &str) -> Option<&Value> {
        self.config.iter().find(|option| option["id"] == key)
    }

    pub fn config_options(&self) -> &[Value] {
        &self.config
    }

    pub fn selected(&self, key: &str) -> Option<&Value> {
        self.config_option(key)?.get("currentValue")
    }

    pub fn choice_description(&self, key: &str, value: &Value) -> Option<&str> {
        self.config_option(key)?["options"]
            .as_array()?
            .iter()
            .find(|choice| choice.get("value") == Some(value))?["description"]
            .as_str()
    }

    pub fn model_details(&self, model: &str) -> Option<&Value> {
        self.config_option("model")?["options"]
            .as_array()?
            .iter()
            .find(|choice| choice["value"] == model)?
            .get("_meta")?
            .get(snout_core::stream::MODEL_DETAILS_META)
    }

    pub fn choices(&self, key: &str) -> Vec<(Value, String)> {
        self.config_option(key)
            .and_then(|option| option["options"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|choice| {
                Some((
                    choice.get("value")?.clone(),
                    choice["name"].as_str()?.to_owned(),
                ))
            })
            .collect()
    }
}

fn read_usage(frame: &Value) -> Option<SessionUsage> {
    let params = frame.get("params")?;
    match frame["method"].as_str()? {
        USAGE_NOTIFICATION => serde_json::from_value(params.get("usage")?.clone()).ok(),
        "session/update" if params["update"]["sessionUpdate"] == "usage_update" => {
            let update = &params["update"];
            let mut usage: SessionUsage =
                serde_json::from_value(update["_meta"][USAGE_CAPABILITY].clone()).ok()?;
            let size = u32::try_from(update["size"].as_u64()?).ok()?;
            usage.context = Some(SessionContextUsage {
                used: update["used"].as_u64()?,
                size: Some(size),
            });
            usage.cost = update
                .get("cost")
                .and_then(|cost| serde_json::from_value(cost.clone()).ok());
            Some(usage)
        }
        _ => None,
    }
}

/// A goal check from Snout, as the transcript update it shows as.
/// The plan that carries the goal, from a result's `_meta`.
pub(crate) fn goal_plan(meta: &Value) -> Option<String> {
    meta[SESSION_GOAL_OWNER_META]["plan"]
        .as_str()
        .filter(|slug| snout_agent::plan::is_valid_slug(slug))
        .map(str::to_owned)
}

pub(crate) fn goal_update(params: &Value) -> Value {
    json!({
        "sessionUpdate": crate::transcript::GOAL_UPDATE,
        "verdict": params["verdict"],
        "reason": params["reason"],
    })
}
