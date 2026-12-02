use std::path::Path;
use std::time::Duration;

use agk_core::{SessionContextUsage, SessionUsage};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf,
    split,
};

const FRAME_LIMIT: usize = 1024 * 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const USAGE_CAPABILITY: &str = "io.github.pigitdev.agk/usage";
const USAGE_NOTIFICATION: &str = "_io.github.pigitdev.agk/session/usage";
const CATALOG_REQUEST: &str = "_io.github.pigitdev.agk/session/catalog";

pub(crate) struct Client {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    frame: Vec<u8>,
    next_id: u64,
    pub session: String,
    pub model: String,
    pub usage: Option<SessionUsage>,
    config: Vec<Value>,
}

impl Client {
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
                model: String::new(),
                usage: None,
                config: Vec::new(),
            };
            let initialize = client
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientInfo": {"name": "agk-tui"},
                        "clientCapabilities": {"_meta": {(USAGE_CAPABILITY): true}}
                    }),
                )
                .await?;
            let init = client.result(initialize, |_| {}).await?;
            ensure!(init["protocolVersion"] == 1, "AGK ACP v1 is required");

            let workspace = workspace
                .to_str()
                .context("ACP requires a UTF-8 workspace path")?;
            let mut params = json!({"cwd": workspace, "mcpServers": []});
            let method = if let Some(thread) = thread {
                params["sessionId"] = json!(thread);
                "session/load"
            } else {
                "session/new"
            };
            let open = client.request(method, params).await?;
            let result = client.result(open, &mut replay).await?;
            client.session = thread
                .or_else(|| result["sessionId"].as_str())
                .context("AGK did not return a session ID")?
                .to_owned();
            client.update_config(&result);
            Ok(client)
        })
        .await
        .context("AGK session setup timed out")?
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
        text: &str,
        images: &[crate::app::attachments::Image],
    ) -> Result<u64> {
        let mut blocks = Vec::with_capacity(images.len() + 1);
        if !text.is_empty() {
            blocks.push(json!({"type":"text","text":text}));
        }
        blocks.extend(images.iter().map(crate::app::attachments::Image::block));
        self.request(
            "session/prompt",
            json!({"sessionId": self.session, "prompt":blocks}),
        )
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
        ensure!(bytes.len() < FRAME_LIMIT, "ACP request is too large");
        bytes.push(b'\n');
        self.writer.write_all(&bytes).await?;
        Ok(())
    }

    pub async fn receive(&mut self) -> Result<Value> {
        let count = (&mut self.reader)
            .take((FRAME_LIMIT + 1 - self.frame.len()) as u64)
            .read_until(b'\n', &mut self.frame)
            .await?;
        ensure!(count > 0, "AGK session disconnected");
        ensure!(
            self.frame.len() <= FRAME_LIMIT && self.frame.ends_with(b"\n"),
            "Invalid ACP frame"
        );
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
            self.update_usage(&frame);
        }
    }

    pub fn update_usage(&mut self, frame: &Value) {
        if let Some(usage) = read_usage(frame) {
            self.usage = Some(usage);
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
                size,
            });
            usage.cost = update
                .get("cost")
                .and_then(|cost| serde_json::from_value(cost.clone()).ok());
            Some(usage)
        }
        _ => None,
    }
}
