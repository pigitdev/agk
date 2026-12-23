use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use snout_agent::plan::{
    PLAN_DELETE_REQUEST, PLAN_DRAFT_DISMISS_REQUEST, PLAN_DRAFT_REQUEST, PLAN_DRAFT_RETRY_REQUEST,
    PLAN_PLANNING_META, PLAN_PLANNING_REQUEST, PLAN_RUN_ADD_TASK_REQUEST, PLAN_RUN_ANSWER_REQUEST,
    PLAN_RUN_PAUSE_REQUEST, PLAN_RUN_REQUEST, PLAN_RUN_SEND_BACK_REQUEST, PLAN_RUN_STOP_REQUEST,
    PLAN_RUN_TRANSCRIPT_REQUEST, PLAN_START_REQUEST, PLAN_STARTED_EVENT, PLAN_TRUST_REQUEST,
    PlanRunStatus, RunState,
};
use snout_agent::recipes::RECIPES_TRUST_REQUEST;
use snout_core::ThinkingLevel;
use snout_core::stream::{
    SESSION_COMPACT_REQUEST, SESSION_GOAL_EVENT, SESSION_GOAL_META, SESSION_GOAL_OWNER_META,
    SESSION_TITLE_EVENT, SESSION_TITLE_META,
};

use crate::tools::session::redact_text;
use anyhow::Result;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite, BufReader};

use crate::args::{McpServerNotAllowed, SessionOptions, canonical_workspace};
use crate::attachments::{PromptContent, has_images, validate_inline_file_uri};
use crate::sessions::SessionListFilter;
use crate::settings::{ConfigChange, parse_choice};
use crate::supervisor::{AgentRunOptions, FrameworkRunner};

use super::approvals::{ClientApprover, RememberedApprovals};
use super::plan_drafts::{self, DraftStart};
use super::plan_runs;
use super::planning;
use super::replay;
use super::rpc::{self, Request, error, success, update, write_frame};
use super::ships;
use super::turn::{Turn, Update};
use super::usage;
use crate::shipping::ShipSession;

const SESSION_PAGE_SIZE: usize = 50;
const STEER_CAPABILITY: &str = "io.github.pigitdev.snout/steering";
const STEER_REQUEST: &str = "_io.github.pigitdev.snout/session/steer";
const CATALOG_REQUEST: &str = "_io.github.pigitdev.snout/session/catalog";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Workspace {
    cwd: PathBuf,
    #[serde(default)]
    mcp_servers: Vec<Value>,
    #[serde(default, rename = "_meta")]
    meta: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadSession {
    session_id: String,
    #[serde(flatten)]
    workspace: Workspace,
}

#[derive(Clone, Copy)]
enum OpenMode {
    New,
    Load,
    Resume,
}

impl OpenMode {
    fn for_method(method: &str) -> Option<Self> {
        match method {
            "session/new" => Some(Self::New),
            "session/load" => Some(Self::Load),
            "session/resume" => Some(Self::Resume),
            _ => None,
        }
    }
}

struct OpenSession {
    id: Value,
    existing_id: Option<String>,
    mode: OpenMode,
    workspace: Workspace,
}

type OpenResult = std::result::Result<(FrameworkRunner, AgentRunOptions), (i32, &'static str)>;
type OpeningSessions = FuturesUnordered<BoxFuture<'static, (OpenSession, OpenResult)>>;

impl OpenSession {
    async fn prepare(self, options: SessionOptions) -> (Self, OpenResult) {
        let result = self.prepare_runner(&options).await;
        (self, result)
    }

    async fn prepare_runner(&self, options: &SessionOptions) -> OpenResult {
        let cwd = &self.workspace.cwd;
        if let Some(session_id) = &self.existing_id {
            let available = match options.session_host(cwd) {
                Ok(Some(host)) => host
                    .open_local_configured(session_id, Some(&cwd.to_string_lossy()))
                    .await
                    .is_ok_and(|identity| identity.is_some()),
                _ => false,
            };
            if !available {
                return Err((-32602, "Session unavailable in this workspace"));
            }
        }
        options
            .prepare(cwd, &self.workspace.mcp_servers)
            .await
            .map_err(|err| {
                if err.is::<McpServerNotAllowed>() {
                    (-32602, McpServerNotAllowed::MESSAGE)
                } else {
                    (
                        -32603,
                        "Snout workspace, provider, or MCP configuration failed",
                    )
                }
            })
    }
}

#[derive(Default, Deserialize)]
struct ListSessions {
    cwd: Option<PathBuf>,
    cursor: Option<String>,
    #[serde(default, rename = "_meta")]
    meta: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetConfigOption {
    session_id: String,
    config_id: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Prompt {
    session_id: String,
    prompt: Vec<PromptBlock>,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum PromptBlock {
    Text {
        text: String,
    },
    ResourceLink {
        uri: String,
        mime_type: Option<String>,
    },
    Resource {
        resource: EmbeddedResource,
    },
    Image {
        data: String,
        mime_type: String,
        uri: Option<String>,
        #[serde(rename = "_meta", default)]
        meta: Value,
    },
    #[serde(other)]
    Unsupported,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EmbeddedResource {
    uri: String,
    mime_type: Option<String>,
    text: Option<String>,
    blob: Option<String>,
}

impl PromptBlock {
    fn append(self, content: &mut PromptContent, runner: &FrameworkRunner) -> Result<()> {
        match self {
            Self::Text { text } => {
                content.text(text);
                Ok(())
            }
            Self::ResourceLink { uri, mime_type } => {
                content.file_uri(runner.attachment_root()?, &uri, mime_type.as_deref())
            }
            Self::Resource { resource } => {
                let uri = url::Url::parse(&resource.uri)?;
                let root = (uri.scheme() == "file")
                    .then(|| runner.attachment_root())
                    .transpose()?;
                match (resource.text, resource.blob) {
                    (Some(text), None) => {
                        content.embedded(&uri, resource.mime_type.as_deref(), text, root)
                    }
                    (None, Some(blob))
                        if resource
                            .mime_type
                            .as_ref()
                            .is_some_and(|mime| mime.starts_with("image/")) =>
                    {
                        if let Some(root) = root {
                            validate_inline_file_uri(root, &uri)?;
                        }
                        content.image(resource.mime_type.as_deref().unwrap_or_default(), &blob)
                    }
                    (None, Some(blob)) => {
                        content.embedded_blob(&uri, resource.mime_type.as_deref(), &blob, root)
                    }
                    _ => anyhow::bail!("embedded resource must contain text or a blob"),
                }
            }
            Self::Image {
                data,
                mime_type,
                uri,
                meta,
            } => {
                if let Some(uri) = uri {
                    let uri = url::Url::parse(&uri)?;
                    if uri.scheme() == "file" {
                        validate_inline_file_uri(runner.attachment_root()?, &uri)?;
                    }
                }
                content.image(&mime_type, &data)?;
                if let Some(name) = meta[super::replay::ATTACHMENT_NAME_META].as_str() {
                    content.name_last_image(name);
                }
                Ok(())
            }
            Self::Unsupported => anyhow::bail!("unsupported prompt content type"),
        }
    }
}

struct Session {
    runner: FrameworkRunner,
    options: AgentRunOptions,
    /// `[agent] shutdown_wait_seconds` in its workspace: how long its turns
    /// and tools get to close when the client goes away.
    shutdown_wait: Option<Duration>,
    configuration: Option<Value>,
    approvals: Arc<RememberedApprovals>,
    naming: Naming,
}

/// How many of a session's prompts automatic naming reads before it stops.
const NAMING_PROMPTS: usize = 3;

/// How far automatic naming has got for one session.
#[derive(Default)]
struct Naming {
    /// The session has a title, from the model or the user.
    done: bool,
    /// Prompts asked so far, at most [`NAMING_PROMPTS`]. A greeting doesn't
    /// name a session, and a turn that didn't finish doesn't end naming, so
    /// the next prompt tries again with all of them.
    prompts: Vec<String>,
}

impl Naming {
    fn opened(identity: Option<&snout_agent::SessionIdentity>) -> Self {
        Self {
            done: identity.is_some_and(|identity| identity.title.is_some()),
            prompts: identity
                .and_then(|identity| identity.preview.clone())
                .into_iter()
                .collect(),
        }
    }

    /// Record a prompt and say whether its turn should try to name the
    /// session, with which prompts.
    fn prompt(&mut self, text: String) -> Option<Vec<String>> {
        if self.done || self.prompts.len() >= NAMING_PROMPTS || text.trim().is_empty() {
            return None;
        }
        self.prompts.push(text);
        let asked = !self
            .prompts
            .iter()
            .all(|prompt| crate::supervisor::is_small_talk(prompt));
        asked.then(|| self.prompts.clone())
    }
}

struct Agent {
    options: SessionOptions,
    initialized: bool,
    sessions: HashMap<String, Session>,
    active: VecDeque<Turn>,
    opening: HashSet<String>,
    turn_sequence: u64,
    steering: bool,
    usage_extension: bool,
    turn_details: bool,
    automatic_titles: bool,
}

pub(crate) async fn run(options: SessionOptions) -> Result<()> {
    run_stream(
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
        options,
    )
    .await
}

pub(crate) async fn run_stream(
    input: impl AsyncBufRead + Unpin,
    output: impl AsyncWrite + Unpin,
    mut options: SessionOptions,
) -> Result<()> {
    options.initialize_model_registry().await;
    serve(
        input,
        output,
        Agent {
            options,
            initialized: false,
            sessions: HashMap::new(),
            active: VecDeque::new(),
            opening: HashSet::new(),
            turn_sequence: 0,
            steering: false,
            usage_extension: false,
            turn_details: false,
            automatic_titles: false,
        },
    )
    .await
}

async fn serve(
    mut input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    mut agent: Agent,
) -> Result<()> {
    let mut frame = Vec::new();
    let mut opens = OpeningSessions::new();
    let mut titles: FuturesUnordered<BoxFuture<'static, (String, Option<String>)>> =
        FuturesUnordered::new();
    let mut compactions: FuturesUnordered<BoxFuture<'static, (String, Value)>> =
        FuturesUnordered::new();
    // They reach the remote, so nothing else waits for them.
    let mut ship_requests: FuturesUnordered<BoxFuture<'static, Value>> = FuturesUnordered::new();
    let mut plan_drafts: FuturesUnordered<BoxFuture<'static, (Value, Option<DraftStart>)>> =
        FuturesUnordered::new();
    // Drafts run apart from any connection; each hears how all of them go.
    let mut draft_status = agent.options.plan_drafts().listen();
    // Runs too: each connection hears every run's state.
    let mut run_status = agent.options.plan_runs().listen();
    // And every ship's.
    let mut ship_status = agent.options.ships().listen();
    loop {
        tokio::select! {
            ready = rpc::read_frame(&mut input, &mut frame) => {
                if !ready? {
                    opens.clear();
                    compactions.clear();
                    plan_drafts.clear();
                    for turn in &mut agent.active {
                        turn.cancel();
                    }
                    shut_down(agent.active.drain(..).collect(), &agent.sessions).await;
                    return Ok(());
                }
                let request = serde_json::from_slice::<Value>(&frame);
                frame.clear();
                match request {
                    Ok(value) if value["jsonrpc"] == "2.0" && value.get("method").is_none()
                        && (value.get("result").is_some() || value.get("error").is_some()) => {
                        if let Some(id) = value["id"].as_str() {
                            agent.active.iter_mut().any(|turn| turn.permission_result(id, &value));
                        }
                    }
                    Ok(value) => match serde_json::from_value::<Request>(value) {
                        Ok(mut request) if request.valid() => {
                            if agent.initialized && request.method == SESSION_COMPACT_REQUEST
                                && let Some(id) = request.id.take()
                            {
                                match agent.prepare_compaction(id, &request.params) {
                                    Ok(job) => { compactions.push(job); }
                                    Err(response) => write_frame(&mut output, &response).await?,
                                }
                            } else if agent.initialized && request.method == PLAN_DRAFT_REQUEST
                                && let Some(id) = request.id.take()
                            {
                                match agent.prepare_plan_draft(id, &request.params) {
                                    Ok(job) => { plan_drafts.push(job); }
                                    Err(response) => write_frame(&mut output, &response).await?,
                                }
                            } else if agent.initialized
                                && ships::REQUESTS.contains(&request.method.as_str())
                                && let Some(id) = request.id.take()
                            {
                                match agent.prepare_ship_request(request.method, id, request.params) {
                                    Ok(job) => { ship_requests.push(job); }
                                    Err(response) => write_frame(&mut output, &response).await?,
                                }
                            } else if agent.initialized
                                && let Some(mode) = OpenMode::for_method(&request.method)
                                && let Some(id) = request.id.take()
                            {
                                match agent.decode_open(id, request.params, mode) {
                                    Ok(open) if opens.len() < 8 => {
                                        if let Some(session_id) = &open.existing_id {
                                            agent.opening.insert(session_id.clone());
                                        }
                                        opens.push(Box::pin(open.prepare(agent.options.clone())));
                                    }
                                    Ok(open) => write_frame(&mut output, &error(open.id, -32010, "Too many sessions are being opened")).await?,
                                    Err(response) => write_frame(&mut output, &response).await?,
                                }
                            } else {
                                agent.handle(request, &mut output).await?;
                            }
                        }
                        _ => write_frame(&mut output, &error(Value::Null, -32600, "Invalid request")).await?,
                    },
                    Err(_) => write_frame(&mut output, &error(Value::Null, -32700, "Parse error")).await?,
                }
            }
            Some((open, result)) = opens.next(), if !opens.is_empty() => {
                if let Some(session_id) = &open.existing_id {
                    agent.opening.remove(session_id);
                }
                let response = agent.finish_open(open, result, &mut output).await?;
                if !response.is_null() {
                    write_frame(&mut output, &response).await?;
                }
            }
            Some((session, title)) = titles.next(), if !titles.is_empty() => {
                if let Some(title) = title {
                    if let Some(entry) = agent.sessions.get_mut(&session) {
                        entry.naming.done = true;
                    }
                    write_frame(&mut output, &json!({
                        "jsonrpc":"2.0","method":SESSION_TITLE_EVENT,
                        "params":{"sessionId":session,"title":title}
                    })).await?;
                }
            }
            Some((session, response)) = compactions.next(), if !compactions.is_empty() => {
                agent.opening.remove(&session);
                write_frame(&mut output, &response).await?;
            }
            Some((response, start)) = plan_drafts.next(), if !plan_drafts.is_empty() => {
                write_frame(&mut output, &response).await?;
                if let Some(start) = start {
                    plan_drafts::launch(&agent.options, start);
                }
            }
            Some(response) = ship_requests.next(), if !ship_requests.is_empty() => {
                write_frame(&mut output, &response).await?;
            }
            Some(status) = draft_status.recv() => {
                if agent.initialized {
                    write_frame(&mut output, &plan_drafts::status_frame(status)).await?;
                }
            }
            Some(status) = ship_status.recv() => {
                if agent.initialized {
                    write_frame(&mut output, &ships::status_frame(&status)).await?;
                }
            }
            Some(status) = run_status.recv() => {
                if agent.initialized {
                    write_frame(&mut output, &plan_runs::status_frame(&status)).await?;
                }
                // A plan that ended takes its goal with it (RFC-123).
                for frame in agent.plan_ended(&status).await {
                    if agent.initialized {
                        write_frame(&mut output, &frame).await?;
                    }
                }
            }
            (index, event) = std::future::poll_fn(|cx| {
                for (index, turn) in agent.active.iter_mut().enumerate() {
                    if let Poll::Ready(update) = turn.poll_next(cx) {
                        return Poll::Ready((index, update));
                    }
                }
                Poll::Pending
            }) => {
                let Some(mut turn) = agent.active.remove(index) else { continue };
                match event {
                    Update::Configuration(configuration) => {
                        if let Some(session) = agent.sessions.get_mut(&turn.session_id)
                            && session.configuration.as_ref() != Some(&configuration)
                        {
                            let message = update(&turn.session_id, json!({
                                "sessionUpdate":"config_option_update", "configOptions":configuration,
                            }));
                            session.configuration = Some(configuration);
                            write_frame(&mut output, &message).await?;
                        }
                    }
                    Update::Event(event) => {
                        if let Some(update) = turn.on_event(event) {
                            write_frame(&mut output, &update).await?;
                            if let Some(branch) = ships::pushed(&update) {
                                turn.pushed.push(branch.to_owned());
                            }
                        }
                    }
                    Update::Permission(approval) => {
                        let (pending, request) = turn.permission(approval);
                        if let Some(update) = pending {
                            write_frame(&mut output, &update).await?;
                        }
                        write_frame(&mut output, &request).await?;
                    }
                    Update::Finished => {
                        let close_requests = std::mem::take(&mut turn.close_requests);
                        let session_id = turn.session_id.clone();
                        let pushed = std::mem::take(&mut turn.pushed);
                        let title_prompt = turn.title_prompt.take();
                        let response = turn.finish().await;
                        write_frame(&mut output, &response).await?;
                        // Its fixes reach the checkout, so they wait until
                        // the agent is done there.
                        for branch in pushed {
                            agent.watch_ship(&session_id, &branch).await;
                        }
                        if response["result"]["stopReason"] == "end_turn"
                            && let Some(started) = agent.start_on_its_own(&session_id).await
                        {
                            write_frame(&mut output, &started).await?;
                        }
                        if titles.len() < 4
                            && response["result"]["stopReason"] == "end_turn"
                            && let Some(prompts) = title_prompt
                            && let Some(session) = agent.sessions.get(&session_id)
                        {
                            let runner = session.runner.clone();
                            titles.push(Box::pin(async move {
                                let title = runner.generate_session_title(&session_id, &prompts).await;
                                (session_id, title)
                            }));
                        }
                        for id in close_requests {
                            write_frame(&mut output, &success(id, json!({}))).await?;
                        }
                        continue;
                    }
                }
                // Give the other active sessions a chance to emit before this one.
                agent.active.push_back(turn);
            }
        }
    }
}

impl Agent {
    fn prepare_plan_draft(
        &self,
        id: Value,
        params: &Value,
    ) -> std::result::Result<BoxFuture<'static, (Value, Option<DraftStart>)>, Value> {
        let Some(session_id) = params["sessionId"].as_str() else {
            return Err(error(id, -32602, "A session ID is required"));
        };
        let Some(prompt) = params["prompt"]
            .as_str()
            .map(str::trim)
            .filter(|prompt| !prompt.is_empty())
        else {
            return Err(error(id, -32602, "A plan prompt is required"));
        };
        let Some(session) = self.sessions.get(session_id) else {
            return Err(error(id, -32602, "Create or load the session first"));
        };
        let Some(workspace) = session.runner.session_workspace() else {
            return Err(error(
                id,
                -32602,
                "Plan drafting requires an open workspace",
            ));
        };
        let (model, effort, available_models) = session_draft_settings(session);
        let runner = session.runner.clone();
        let request = crate::plan::DraftRequest {
            workspace: workspace.to_path_buf(),
            session_id: Some(session_id.to_owned()),
            model,
            effort,
            available_models,
            prompt: prompt.to_owned(),
        };
        Ok(plan_drafts::start(&self.options, runner, request, id))
    }

    fn prepare_ship_request(
        &self,
        method: String,
        id: Value,
        params: Value,
    ) -> std::result::Result<BoxFuture<'static, Value>, Value> {
        let Some(session) = params["sessionId"]
            .as_str()
            .and_then(|session| self.sessions.get(session))
        else {
            return Err(error(id, -32602, "Create or load the session first"));
        };
        let (options, runner) = (self.options.clone(), session.runner.clone());
        Ok(Box::pin(async move {
            ships::request(&options, &runner, &method, id, &params).await
        }))
    }

    /// Review and watch what `ship` pushed, with the session's own model.
    async fn watch_ship(&self, session_id: &str, branch: &str) {
        let Some(session) = self.sessions.get(session_id) else {
            return;
        };
        let (model, effort, _) = session_draft_settings(session);
        let started = async {
            let profile = session
                .runner
                .session_tool_profile(&session.options)
                .await?;
            let ship = ShipSession {
                id: session_id.to_owned(),
                model,
                effort,
                profile,
            };
            ships::start(&self.options, &session.runner, branch, ship)
        }
        .await;
        if let Err(err) = started {
            tracing::warn!(error = %err, "could not watch what ship pushed");
            if let Some(workspace) = session.runner.session_workspace() {
                self.options.ships().refused(workspace, branch, &err);
            }
        }
    }

    /// A plan that ended as done or stopped clears the goal it carried in
    /// its session: the frames that tell the client.
    async fn plan_ended(&self, status: &PlanRunStatus) -> Vec<Value> {
        let verdict = match status.state {
            RunState::Done => "met",
            RunState::Stopped => "cleared",
            _ => return Vec::new(),
        };
        let mut frames = Vec::new();
        for (id, session) in &self.sessions {
            let runner = &session.runner;
            if runner
                .session_workspace()
                .is_none_or(|workspace| workspace != Path::new(&status.workspace))
            {
                continue;
            }
            match runner.release_plan_goal(id, &status.slug).await {
                Ok(true) => frames.push(json!({
                    "jsonrpc": "2.0", "method": SESSION_GOAL_EVENT,
                    "params": {
                        "sessionId": id,
                        "verdict": verdict,
                        "reason": "",
                        "plan": status.slug,
                        "title": redact_text(&status.title),
                    },
                })),
                Ok(false) => {}
                Err(err) => tracing::warn!(error = %err, "could not clear an ended plan's goal"),
            }
        }
        frames
    }

    /// A goal the session handed to a plan starts on its own once its draft
    /// asks the person nothing and the `[plan]` defaults set every limit
    /// (RFC-123 flow 2). Otherwise the draft waits for Start. The frame that
    /// tells the client.
    pub(super) async fn start_on_its_own(&mut self, session_id: &str) -> Option<Value> {
        let session = self.sessions.get_mut(session_id)?;
        let runner = &session.runner;
        if !runner.session_planning(session_id).await.unwrap_or(false) {
            return None;
        }
        let hand_off = runner.goal_hand_off(session_id).await.ok().flatten()?;
        let workspace = runner.session_workspace()?;
        let (slug, plan) = crate::plan::session_draft(workspace, session_id)?;
        if !plan.open_questions.is_empty() || plan.task_count() < 2 {
            return None;
        }
        match crate::plan::ready_draft(
            workspace,
            &slug,
            &hand_off.base,
            Some(runner.plan_defaults()),
        ) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(err) => {
                tracing::warn!(error = %err, "a handed-over goal's draft couldn't start on its own");
                return None;
            }
        }
        let answer = planning::start(
            &self.options,
            &session.runner,
            &session.options,
            session_id,
            Value::Null,
            &json!({"slug": slug}),
        )
        .await;
        if let Some(message) = answer["error"]["message"].as_str() {
            tracing::warn!(error = %message, "a handed-over goal's plan didn't start");
            return None;
        }
        let mut params = answer["result"].clone();
        if let Some(config) = params.get("configOptions") {
            session.configuration = Some(config.clone());
        }
        params["sessionId"] = json!(session_id);
        Some(json!({"jsonrpc": "2.0", "method": PLAN_STARTED_EVENT, "params": params}))
    }

    /// Put a session into planning or take it out, or start its draft.
    async fn planning_action(&mut self, method: &str, id: Value, params: &Value) -> Value {
        let Some(session_id) = params["sessionId"].as_str() else {
            return error(id, -32602, "A session ID is required");
        };
        if self.opening.contains(session_id) || self.active_turn(session_id).is_some() {
            return error(id, -32010, "Wait for the active turn first");
        }
        let Some(session) = self.sessions.get_mut(session_id) else {
            return error(id, -32602, "Create or load the session first");
        };
        let answer = if method == PLAN_PLANNING_REQUEST {
            planning::set_planning(
                &self.options,
                &session.runner,
                &session.options,
                session_id,
                id,
                params,
            )
            .await
        } else {
            planning::start(
                &self.options,
                &session.runner,
                &session.options,
                session_id,
                id,
                params,
            )
            .await
        };
        if let Some(config) = answer["result"].get("configOptions") {
            session.configuration = Some(config.clone());
        }
        answer
    }

    /// Start, pause, stop or carry on a plan run, answer one of its cards,
    /// or delete a plan.
    async fn plan_run_action(&self, method: &str, id: Value, params: &Value) -> Value {
        let Some(session_id) = params["sessionId"].as_str() else {
            return error(id, -32602, "A session ID is required");
        };
        let Some(session) = self.sessions.get(session_id) else {
            return error(id, -32602, "Create or load the session first");
        };
        let (options, runner) = (&self.options, &session.runner);
        match method {
            PLAN_RUN_REQUEST => {
                plan_runs::start(options, runner, &session.options, session_id, id, params).await
            }
            PLAN_RUN_PAUSE_REQUEST => {
                plan_runs::pause(options, runner, &session.options, session_id, id, params).await
            }
            PLAN_RUN_STOP_REQUEST => plan_runs::stop(options, runner, id, params),
            PLAN_RUN_ADD_TASK_REQUEST => {
                plan_runs::add_task(options, runner, &session.options, session_id, id, params).await
            }
            PLAN_RUN_SEND_BACK_REQUEST => plan_runs::send_back(options, runner, id, params).await,
            PLAN_DELETE_REQUEST => plan_runs::delete(options, runner, session_id, id, params).await,
            _ => plan_runs::answer(options, runner, id, params).await,
        }
    }

    /// The transcript of one of a plan's agents.
    async fn plan_run_transcript(&self, id: Value, params: &Value) -> Value {
        let Some(session) = params["sessionId"]
            .as_str()
            .and_then(|session| self.sessions.get(session))
        else {
            return error(id, -32602, "Create or load the session first");
        };
        plan_runs::transcript(&self.options, &session.runner, id, params).await
    }

    /// Run a failed plan draft again, or let it go.
    fn plan_draft_action(&self, id: Value, params: &Value, retry: bool) -> Value {
        let Some(session) = params["sessionId"]
            .as_str()
            .and_then(|session| self.sessions.get(session))
        else {
            return error(id, -32602, "Create or load the session first");
        };
        if retry {
            plan_drafts::retry(&self.options, &session.runner, id, params)
        } else {
            plan_drafts::dismiss(&self.options, &session.runner, id, params)
        }
    }

    fn prepare_compaction(
        &mut self,
        id: Value,
        params: &Value,
    ) -> std::result::Result<BoxFuture<'static, (String, Value)>, Value> {
        let Some(thread) = params["sessionId"].as_str() else {
            return Err(error(id, -32602, "A session ID is required"));
        };
        if self.opening.contains(thread) || self.active.iter().any(|turn| turn.session_id == thread)
        {
            return Err(error(id, -32010, "Wait for the active session operation"));
        }
        let Some(session) = self.sessions.get(thread) else {
            return Err(error(id, -32602, "Create or load the session first"));
        };
        let runner = session.runner.clone();
        let thread = thread.to_owned();
        self.opening.insert(thread.clone());
        Ok(Box::pin(async move {
            let response = match runner.compact_session(&thread).await {
                Ok((compacted, usage)) => success(id, json!({"compacted":compacted,"usage":usage})),
                Err(_) => error(id, -32010, "Could not compact the session"),
            };
            (thread, response)
        }))
    }
    async fn handle(
        &mut self,
        request: Request,
        output: &mut (impl AsyncWrite + Unpin),
    ) -> Result<()> {
        let Some(id) = request.id else {
            if self.initialized
                && request.method == "session/cancel"
                && let Some(session_id) = request.params["sessionId"].as_str()
                && let Some(turn) = self.active_turn(session_id)
            {
                turn.cancel();
            }
            return Ok(());
        };
        let params = request.params;
        let response = match request.method.as_str() {
            "initialize" if !self.initialized => self.initialize(id, &params),
            _ if !self.initialized => error(id, -32600, "Initialize ACP first"),
            "session/new" => self.open_session(id, params, OpenMode::New, output).await?,
            "session/load" => {
                self.open_session(id, params, OpenMode::Load, output)
                    .await?
            }
            "session/resume" => {
                self.open_session(id, params, OpenMode::Resume, output)
                    .await?
            }
            "session/list" => self.list_sessions(id, params).await,
            usage::USAGE_SUMMARY_REQUEST => self.usage_summary(id, params).await,
            "session/set_config_option" => self.set_config_option(id, params).await,
            CATALOG_REQUEST => self.session_catalog(id, &params).await,
            "_io.github.pigitdev.snout/session/rename" => {
                self.session_action(id, &params, false).await
            }
            "_io.github.pigitdev.snout/session/manageSaved" => {
                self.manage_saved_session(id, &params).await
            }
            "_io.github.pigitdev.snout/session/fork" => {
                self.session_action(id, &params, true).await
            }
            "_io.github.pigitdev.snout/session/export" => self.export_session(id, &params).await,
            PLAN_DRAFT_RETRY_REQUEST => self.plan_draft_action(id, &params, true),
            PLAN_RUN_REQUEST
            | PLAN_RUN_PAUSE_REQUEST
            | PLAN_RUN_STOP_REQUEST
            | PLAN_RUN_SEND_BACK_REQUEST
            | PLAN_RUN_ADD_TASK_REQUEST
            | PLAN_RUN_ANSWER_REQUEST
            | PLAN_DELETE_REQUEST => self.plan_run_action(&request.method, id, &params).await,
            PLAN_DRAFT_DISMISS_REQUEST => self.plan_draft_action(id, &params, false),
            PLAN_PLANNING_REQUEST | PLAN_START_REQUEST => {
                self.planning_action(&request.method, id, &params).await
            }
            PLAN_RUN_TRANSCRIPT_REQUEST => self.plan_run_transcript(id, &params).await,
            PLAN_TRUST_REQUEST => match params["sessionId"]
                .as_str()
                .and_then(|session| self.sessions.get(session))
            {
                Some(session) => plan_runs::trust(&self.options, &session.runner, id, &params),
                None => error(id, -32602, "Create or load the session first"),
            },
            RECIPES_TRUST_REQUEST => match params["sessionId"]
                .as_str()
                .and_then(|session| self.sessions.get(session))
            {
                Some(session) => super::recipes::trust(&self.options, &session.runner, id, &params),
                None => error(id, -32602, "Create or load the session first"),
            },
            STEER_REQUEST if self.steering => self.steer_session(id, &params),
            "session/close" => {
                let Some(response) = self.close_session(id, &params).await else {
                    return Ok(());
                };
                response
            }
            "session/prompt" => {
                if let Some(response) = self.prompt(id, params) {
                    write_frame(output, &response).await?;
                }
                return Ok(());
            }
            _ => error(id, -32601, "Method not supported"),
        };
        if response.is_null() {
            // The handler wrote its answer itself.
            return Ok(());
        }
        write_frame(output, &response).await
    }

    fn initialize(&mut self, id: Value, params: &Value) -> Value {
        if params["protocolVersion"].as_u64().is_none() {
            return error(id, -32602, "A protocolVersion is required");
        }
        self.initialized = true;
        self.steering = params["clientCapabilities"]["_meta"][STEER_CAPABILITY] == true;
        self.usage_extension = params["clientCapabilities"]["_meta"][rpc::USAGE_CAPABILITY] == true;
        self.turn_details =
            params["clientCapabilities"]["_meta"][snout_core::stream::TURN_REPLAY_META] == true;
        self.automatic_titles = params["clientCapabilities"]["_meta"][SESSION_TITLE_META] == true;
        success(
            id,
            json!({
                "protocolVersion": 1,
                "agentInfo": {"name": "snout", "title": "Snout", "version": env!("CARGO_PKG_VERSION")},
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": {"embeddedContext":true, "image":self.options.accepts_image_prompts()},
                    "mcpCapabilities": {"http": self.options.supports_mcp_http()},
                    "sessionCapabilities": {"list": {}, "resume": {}, "close": {}},
                    "_meta": {(STEER_CAPABILITY): true, (rpc::USAGE_CAPABILITY):true, (SESSION_TITLE_META):true, "io.github.pigitdev.snout/catalog":true}
                },
                "authMethods": []
            }),
        )
    }

    async fn open_session(
        &mut self,
        id: Value,
        params: Value,
        mode: OpenMode,
        output: &mut (impl AsyncWrite + Unpin),
    ) -> Result<Value> {
        let open = match self.decode_open(id, params, mode) {
            Ok(open) => open,
            Err(response) => return Ok(response),
        };
        let options = open.prepare_runner(&self.options).await;
        self.finish_open(open, options, output).await
    }

    fn decode_open(
        &self,
        id: Value,
        params: Value,
        mode: OpenMode,
    ) -> std::result::Result<OpenSession, Value> {
        let (existing_id, mut workspace) = if !matches!(mode, OpenMode::New) {
            let Ok(params) = serde_json::from_value::<LoadSession>(params) else {
                return Err(error(id, -32602, "Invalid existing session parameters"));
            };
            (Some(params.session_id), params.workspace)
        } else {
            let Ok(workspace) = serde_json::from_value::<Workspace>(params) else {
                return Err(error(id, -32602, "Invalid session parameters"));
            };
            (None, workspace)
        };
        if !workspace.cwd.is_absolute() {
            return Err(error(
                id,
                -32602,
                "Session cwd must be an absolute directory",
            ));
        }
        let Ok(cwd) = canonical_workspace(&workspace.cwd) else {
            return Err(error(
                id,
                -32602,
                "Session cwd must be an absolute directory",
            ));
        };
        if let Some(session_id) = &existing_id
            && (self
                .active
                .iter()
                .any(|turn| turn.session_id == *session_id)
                || self.opening.contains(session_id))
        {
            return Err(error(id, -32010, "Session already has an active operation"));
        }
        workspace.cwd = cwd;
        Ok(OpenSession {
            id,
            existing_id,
            mode,
            workspace,
        })
    }

    async fn finish_open(
        &mut self,
        open: OpenSession,
        options: OpenResult,
        output: &mut (impl AsyncWrite + Unpin),
    ) -> Result<Value> {
        let OpenSession {
            id,
            existing_id,
            mode,
            workspace,
        } = open;
        let (runner, mut options) = match options {
            Ok(runner) => runner,
            Err((code, message)) => return Ok(error(id, code, message)),
        };
        let session_id = if let Some(session_id) = existing_id {
            session_id
        } else {
            let Ok(session_id) = runner.create_session(&options).await else {
                return Ok(error(id, -32603, "Snout could not create the session"));
            };
            session_id
        };
        options.thread_id = Some(session_id.clone());
        let Ok(config_options) = runner.configuration_options(&options, None).await else {
            return Ok(error(
                id,
                -32602,
                "Session configuration unavailable for this workspace and provider",
            ));
        };
        if matches!(mode, OpenMode::Load) {
            let Ok((history, events)) = runner.session_replay(&session_id).await else {
                return Ok(error(id, -32602, "Session unavailable in this workspace"));
            };
            replay::write_replay(
                output,
                &session_id,
                &history,
                &events,
                self.usage_extension,
                workspace.meta[snout_core::stream::TURN_REPLAY_META] == true,
            )
            .await?;
        } else if matches!(mode, OpenMode::Resume)
            && runner.resume_session(&session_id).await.is_err()
        {
            return Ok(error(id, -32602, "Session unavailable in this workspace"));
        }
        let mut result = match mode {
            OpenMode::New => json!({"sessionId":session_id}),
            OpenMode::Load | OpenMode::Resume => json!({}),
        };
        // Measure the context now, with today's model and tools, so the gauge
        // is right before the first turn. A new session's client learns its
        // ID from this response, so the measurement rides in it.
        if let Ok(usage) = runner.session_usage(&session_id, &options).await {
            if matches!(mode, OpenMode::New) {
                if self.usage_extension {
                    result["_meta"][rpc::USAGE_CAPABILITY] = json!(usage);
                }
            } else if let Some(frame) = rpc::usage_frame(&session_id, &usage, self.usage_extension)
            {
                write_frame(output, &frame).await?;
            }
        }
        if let Some(config) = &config_options {
            result["configOptions"] = config.clone();
        }
        let identity = runner.owned_session_identity(&session_id).await.ok();
        let title = identity
            .as_ref()
            .and_then(snout_agent::SessionIdentity::display_title);
        if let Some(title) = title {
            result["_meta"][SESSION_TITLE_META] = json!(title);
        }
        if let Some(planning) = planning::planning_meta(&runner, &session_id).await {
            result["_meta"][PLAN_PLANNING_META] = planning;
        }
        if let Ok(Some(goal)) = runner.session_goal(&session_id).await {
            result["_meta"][SESSION_GOAL_META] = json!(redact_text(&goal));
            let owner = runner.session_goal_owner(&session_id).await.ok().flatten();
            result["_meta"][SESSION_GOAL_OWNER_META] = goal_owner(owner.as_deref());
        }
        // Drafts cut off when Snout last closed carry on now. The answer goes
        // first, so the client knows the session before it hears of them.
        let mut drafts = plan_drafts::resume(&self.options, &runner, &session_id);
        drafts.extend(plan_runs::resume(&self.options, &runner, &session_id));
        drafts.extend(ships::resume(&self.options, &runner));
        let previous = self.sessions.insert(
            session_id.clone(),
            Session {
                shutdown_wait: shutdown_wait(&runner),
                runner,
                options,
                configuration: config_options,
                approvals: Arc::default(),
                naming: Naming::opened(identity.as_ref()),
            },
        );
        if let Some(previous) = previous {
            previous.runner.close_tools().await;
        }
        let response = success(id, result);
        if drafts.is_empty() {
            return Ok(response);
        }
        write_frame(output, &response).await?;
        for frame in &drafts {
            write_frame(output, frame).await?;
        }
        // Written already: the caller has nothing left to send.
        Ok(Value::Null)
    }

    async fn session_action(&self, id: Value, params: &Value, fork: bool) -> Value {
        let Some(session_id) = params["sessionId"].as_str() else {
            return error(id, -32602, "A session ID is required");
        };
        let Some(session) = self.sessions.get(session_id) else {
            return error(id, -32602, "Create or load the session first");
        };
        if self.active.iter().any(|turn| turn.session_id == session_id) {
            return error(id, -32010, "Wait for the current turn to finish");
        }
        if fork {
            return match session
                .runner
                .fork_session(session_id, params["title"].as_str())
                .await
            {
                Ok(thread) => success(id, json!({"sessionId":thread})),
                Err(_) => error(id, -32010, "Could not fork the session"),
            };
        }
        let Some(title) = params["title"].as_str() else {
            return error(id, -32602, "A title is required");
        };
        match session
            .runner
            .rename_session(session_id, title, false)
            .await
        {
            Ok(Some(title)) => success(id, json!({"title":title})),
            _ => error(id, -32010, "Could not rename the session"),
        }
    }

    async fn manage_saved_session(&self, id: Value, params: &Value) -> Value {
        let Some(session) = params["sessionId"]
            .as_str()
            .and_then(|id| self.sessions.get(id))
        else {
            return error(id, -32602, "Open a session in the workspace first");
        };
        let Some(target) = params["targetSessionId"]
            .as_str()
            .filter(|target| !target.is_empty())
        else {
            return error(id, -32602, "A target session ID is required");
        };
        match params["action"].as_str() {
            Some("rename") => {
                let Some(title) = params["title"].as_str() else {
                    return error(id, -32602, "A title is required");
                };
                match session.runner.rename_session(target, title, false).await {
                    Ok(Some(title)) => success(id, json!({"sessionId":target,"title":title})),
                    _ => error(id, -32010, "Could not rename the saved session"),
                }
            }
            Some(action @ ("delete" | "restore")) => {
                if self.sessions.contains_key(target)
                    || self.opening.contains(target)
                    || self.active.iter().any(|turn| turn.session_id == target)
                {
                    return error(
                        id,
                        -32010,
                        "Switch away from that session before deleting it",
                    );
                }
                match session
                    .runner
                    .set_session_deleted(target, action == "delete")
                    .await
                {
                    Ok(()) => success(id, json!({"sessionId":target})),
                    Err(_) => error(id, -32010, "Could not update the saved session"),
                }
            }
            _ => error(id, -32602, "Unknown saved session action"),
        }
    }

    async fn export_session(&self, id: Value, params: &Value) -> Value {
        let Some(session) = params["sessionId"]
            .as_str()
            .and_then(|key| self.sessions.get(key))
        else {
            return error(id, -32602, "Create or load the session first");
        };
        let (Some(thread), Some(path)) = (
            session.options.thread_id.as_deref(),
            params["path"].as_str(),
        ) else {
            return error(
                id,
                -32602,
                "A workspace-relative export filename is required",
            );
        };
        match session.runner.export_session_markdown(thread, path).await {
            Ok(()) => success(id, json!({"path":path})),
            Err(err) => error(id, -32010, &redact_text(&err.to_string())),
        }
    }

    async fn session_catalog(&self, id: Value, params: &Value) -> Value {
        let Some(kind @ ("skills" | "mcp")) = params["kind"].as_str() else {
            return error(id, -32602, "Catalog kind must be skills or mcp");
        };
        let Some(session) = params["sessionId"]
            .as_str()
            .and_then(|session_id| self.sessions.get(session_id))
        else {
            return error(
                id,
                -32602,
                "Create or load the session before listing its catalog",
            );
        };
        match session.runner.session_catalog(&session.options, kind).await {
            Ok(entries) => success(id, json!({"entries": entries})),
            Err(_) => error(id, -32010, "The session catalog is currently unavailable"),
        }
    }

    async fn set_config_option(&mut self, id: Value, params: Value) -> Value {
        let Ok(params) = serde_json::from_value::<SetConfigOption>(params) else {
            return error(id, -32602, "Invalid session configuration parameters");
        };
        if self.opening.contains(&params.session_id)
            || self.active_turn(&params.session_id).is_some()
        {
            return error(
                id,
                -32010,
                "Wait for the active turn before changing settings",
            );
        }
        let Some(session) = self.sessions.get_mut(&params.session_id) else {
            return error(
                id,
                -32602,
                "Create or load the session before changing settings",
            );
        };
        let mut change = ConfigChange::default();
        match params.config_id.as_str() {
            "model" => change.model = Some(params.value),
            "effort" => {
                let Ok(effort) = parse_choice(&params.value) else {
                    return error(id, -32602, "Unknown effort value");
                };
                change.effort = Some(effort);
            }
            "tools" => {
                let Ok(profile) = parse_choice(&params.value) else {
                    return error(id, -32602, "Unknown tool profile");
                };
                change.profile = Some(profile);
            }
            // Free text: what the session works toward. Empty clears it.
            "goal" => {
                let goal = params.value.trim();
                let owner = session
                    .runner
                    .session_goal_owner(&params.session_id)
                    .await
                    .ok()
                    .flatten();
                if let Some(slug) = owner {
                    if !goal.is_empty() {
                        return error(
                            id,
                            -32010,
                            &format!("The goal is on the plan {slug}; clearing it stops the plan"),
                        );
                    }
                    // Clearing a goal a plan carries stops the plan.
                    if let Some(workspace) = session.runner.session_workspace()
                        && let Some(control) = self.options.plan_runs().control(workspace, &slug)
                    {
                        control.stop();
                    }
                }
                change.goal = Some((!goal.is_empty()).then(|| goal.to_owned()));
            }
            _ => return error(id, -32602, "Unknown session configuration option"),
        }
        match session
            .runner
            .configuration_options(&session.options, Some(&change))
            .await
        {
            Ok(Some(config_options)) => {
                session.configuration = Some(config_options.clone());
                if change.profile.is_some() {
                    session.approvals = Arc::default();
                }
                let mut result = json!({"configOptions":config_options});
                if change.goal.is_some()
                    && let Ok(goal) = session.runner.session_goal(&params.session_id).await
                {
                    result["_meta"][SESSION_GOAL_META] = json!(goal.as_deref().map(redact_text));
                    if goal.is_some() {
                        result["_meta"][SESSION_GOAL_OWNER_META] = goal_owner(None);
                    }
                }
                // A new model has its own window, so the client gets the
                // context measured against it.
                if change.model.is_some()
                    && let Ok(usage) = session
                        .runner
                        .session_usage(&params.session_id, &session.options)
                        .await
                {
                    result["_meta"][rpc::USAGE_CAPABILITY] = json!(usage);
                }
                success(id, result)
            }
            _ => error(
                id,
                -32602,
                "Setting is unavailable under the current model or workspace policy",
            ),
        }
    }

    fn active_turn(&mut self, session_id: &str) -> Option<&mut Turn> {
        self.active
            .iter_mut()
            .find(|turn| turn.session_id == session_id)
    }

    fn steer_session(&mut self, id: Value, params: &Value) -> Value {
        let (Some(session_id), Some(text)) =
            (params["sessionId"].as_str(), params["text"].as_str())
        else {
            return error(id, -32602, "A sessionId and steering text are required");
        };
        if text.trim().is_empty() {
            return error(id, -32602, "Steering text is empty");
        }
        match self
            .active_turn(session_id)
            .and_then(|turn| turn.steer(text.to_owned()))
        {
            Some(steer_id) => success(id, json!({"steerId": steer_id})),
            None => error(id, -32010, "Session has no turn accepting steering"),
        }
    }

    async fn usage_summary(&self, id: Value, params: Value) -> Value {
        let params = if params.is_null() {
            usage::SummaryParams::default()
        } else {
            let Ok(params) = serde_json::from_value::<usage::SummaryParams>(params) else {
                return error(id, -32602, "Invalid usage summary parameters");
            };
            params
        };
        if params.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return error(id, -32602, "Usage cwd must be an absolute directory");
        }
        let cwd = params.cwd.unwrap_or_else(|| PathBuf::from("."));
        let Ok(cwd) = canonical_workspace(&cwd) else {
            return error(id, -32602, "Usage cwd must be an absolute directory");
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            });
        match self.options.usage_hosts(&cwd) {
            Ok(hosts) => {
                let project = (!params.all_workspaces).then(|| cwd.to_string_lossy().into_owned());
                match usage::summary(&hosts, project, params.since_ms, now_ms).await {
                    Ok(summary) => success(id, summary),
                    Err(_) => error(id, -32603, "Snout could not read session usage"),
                }
            }
            Err(_) => error(id, -32603, "Snout could not open session metadata"),
        }
    }

    async fn list_sessions(&self, id: Value, params: Value) -> Value {
        const RECENT: &str = "io.github.pigitdev.snout/recentSessions";
        let params = if params.is_null() {
            ListSessions::default()
        } else {
            let Ok(params) = serde_json::from_value::<ListSessions>(params) else {
                return error(id, -32602, "Invalid session list parameters");
            };
            params
        };
        if params.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return error(id, -32602, "Session cwd must be an absolute directory");
        }
        let cwd = params.cwd.unwrap_or_else(|| PathBuf::from("."));
        let Ok(cwd) = canonical_workspace(&cwd) else {
            return error(id, -32602, "Session cwd must be an absolute directory");
        };
        let sessions = match self.options.session_host(&cwd) {
            Ok(Some(host)) => {
                let filter = SessionListFilter::local(Some(cwd.to_string_lossy().into_owned()))
                    .with_attached();
                match host.list_identities(filter).await {
                    Ok(sessions) => sessions,
                    Err(_) => return error(id, -32603, "Snout could not list sessions"),
                }
            }
            Ok(None) => Vec::new(),
            Err(_) => return error(id, -32603, "Snout could not open session metadata"),
        };
        // A plan draft's thread is part of the session that asked for it, so
        // it is not listed. That session counts as used even when the draft
        // is all it holds.
        let (attached, sessions): (Vec<_>, Vec<_>) =
            sessions.into_iter().partition(crate::sessions::is_attached);
        let parents: HashSet<String> = attached
            .into_iter()
            .filter_map(|thread| thread.parent_thread_id)
            .collect();
        let recent = params.meta[RECENT] == true;
        // The recent list leaves out a session where nothing was asked, so
        // opening Snout and closing it again leaves no row behind. A plain list
        // keeps it: a client may show a session it has just created.
        let mut prompts = HashMap::new();
        let mut sessions = if recent {
            let threads = self.options.thread_root(&cwd);
            let mut asked = Vec::with_capacity(sessions.len());
            for entry in sessions {
                let counted = super::session_list::prompts(&threads, &entry).await;
                if counted.count > 0 || parents.contains(&entry.thread_id) {
                    prompts.insert(entry.thread_id.clone(), counted);
                    asked.push(entry);
                }
            }
            asked
        } else {
            sessions
        };
        if recent {
            sessions.sort_by(|left, right| {
                right
                    .last_active_at_ms
                    .cmp(&left.last_active_at_ms)
                    .then_with(|| left.thread_id.cmp(&right.thread_id))
            });
        }
        let start = match params.cursor {
            Some(cursor) => match sessions.iter().position(|entry| entry.thread_id == cursor) {
                Some(index) => index + 1,
                None => return error(id, -32602, "Invalid session list cursor"),
            },
            None => 0,
        };
        let end = (start + SESSION_PAGE_SIZE).min(sessions.len());
        let page = &sessions[start..end];
        let entries: Vec<_> = page
            .iter()
            .map(|entry| {
                let asked = prompts.remove(&entry.thread_id).unwrap_or_default();
                let mut info = json!({"sessionId":entry.thread_id,"cwd":cwd});
                // An untitled session is known by its first prompt.
                if let Some(title) = entry
                    .title
                    .as_deref()
                    .or(asked.first.as_deref())
                    .or(entry.preview.as_deref())
                {
                    info["title"] = json!(title);
                }
                if recent {
                    let short = |text: Option<String>| {
                        text.map(|text| crate::tools::session::redact_text(&text))
                    };
                    info["_meta"][RECENT] = json!({
                        "model":entry.model,"lastActiveAtMs":entry.last_active_at_ms,
                        "titled":entry.title.is_some(),
                        "preview":short(asked.first),
                        "latestPrompt":short(asked.latest),
                        "promptCount":asked.count,
                    });
                }
                info
            })
            .collect();
        let mut result = json!({"sessions": entries});
        if end < sessions.len() {
            result["nextCursor"] = json!(sessions[end - 1].thread_id);
        }
        success(id, result)
    }

    async fn close_session(&mut self, id: Value, params: &Value) -> Option<Value> {
        let Some(session_id) = params["sessionId"].as_str().filter(|id| !id.is_empty()) else {
            return Some(error(id, -32602, "A sessionId is required"));
        };
        if self.opening.contains(session_id) {
            return Some(error(id, -32010, "Session is being opened"));
        }
        let session = self.sessions.remove(session_id);
        if let Some(turn) = self.active_turn(session_id) {
            turn.cancel();
            turn.close_requests.push(id);
            None
        } else {
            if let Some(session) = session {
                session.runner.close_tools().await;
            }
            Some(success(id, json!({})))
        }
    }

    fn prompt(&mut self, id: Value, params: Value) -> Option<Value> {
        let Ok(prompt) = serde_json::from_value::<Prompt>(params) else {
            return Some(error(id, -32602, "Invalid prompt parameters"));
        };
        if self.opening.contains(&prompt.session_id) {
            return Some(error(id, -32010, "Session is being opened"));
        }
        let Some(session) = self.sessions.get_mut(&prompt.session_id) else {
            return Some(error(
                id,
                -32602,
                "Create or load the session before prompting",
            ));
        };
        if self
            .active
            .iter()
            .any(|turn| turn.session_id == prompt.session_id)
        {
            return Some(error(id, -32010, "Session already has an active turn"));
        }
        let mut context = PromptContent::default();
        for block in prompt.prompt {
            if let Err(fault) = block.append(&mut context, &session.runner) {
                return Some(error(
                    id,
                    -32602,
                    &format!("Prompt attachment can't be used: {fault}"),
                ));
            }
        }
        let content = context.finish();
        let images = has_images(&content);
        if !images && content.as_text().trim().is_empty() {
            return Some(error(id, -32602, "Prompt content is empty"));
        }
        let options = session.options.clone();
        self.turn_sequence += 1;
        let (approver, approvals) = tokio::sync::mpsc::channel(32);
        let runner = session
            .runner
            .clone()
            .with_approver(Arc::new(ClientApprover(
                approver,
                session.approvals.clone(),
                session
                    .runner
                    .session_workspace()
                    .map(std::path::Path::to_path_buf),
            )));
        let title_prompt = content.as_text();
        let mut turn = Turn::new(
            prompt.session_id,
            id,
            self.turn_sequence,
            runner.start_prompt_content(options, content),
            approvals,
            self.usage_extension,
            self.turn_details,
        );
        if self.automatic_titles {
            turn.title_prompt = session.naming.prompt(title_prompt);
        }
        self.active.push_back(turn);
        None
    }
}

/// Who owns a session's goal, as [`SESSION_GOAL_OWNER_META`] says it.
fn goal_owner(plan: Option<&str>) -> Value {
    match plan {
        Some(slug) => json!({"plan": slug}),
        None => json!("session"),
    }
}

/// How long a session's turns and tools get to close, from its workspace's
/// settings. A config Snout couldn't read already kept the session from opening.
fn shutdown_wait(runner: &FrameworkRunner) -> Option<Duration> {
    let workspace = runner.session_workspace()?;
    let config = crate::project::load_project_config(workspace).ok()?;
    config.agent.shutdown_wait_seconds.map(Duration::from_secs)
}

/// Let each session's cancelled turns stop and its tools close, as long as
/// its settings allow.
async fn shut_down(turns: Vec<Turn>, sessions: &HashMap<String, Session>) {
    let mut by_session: HashMap<String, Vec<Turn>> = HashMap::new();
    for turn in turns {
        by_session
            .entry(turn.session_id.clone())
            .or_default()
            .push(turn);
    }
    let mut closing = Vec::new();
    for (id, session) in sessions {
        let turns = by_session.remove(id).unwrap_or_default();
        let close = async move {
            futures::future::join_all(turns.into_iter().map(Turn::finish)).await;
            session.runner.close_tools().await;
        };
        closing.push(async move {
            match session.shutdown_wait {
                Some(wait) => {
                    let _ = tokio::time::timeout(wait, close).await;
                }
                None => close.await,
            }
        });
    }
    // A turn whose session has gone has nothing of its own to wait for.
    let orphans = by_session.into_values().flatten().map(Turn::finish);
    futures::future::join(
        futures::future::join_all(closing),
        futures::future::join_all(orphans),
    )
    .await;
}

fn session_draft_settings(session: &Session) -> (String, ThinkingLevel, Vec<String>) {
    let mut model = session.options.model.clone();
    let mut effort = ThinkingLevel::Off;
    let mut available_models = Vec::new();
    if let Some(options) = session.configuration.as_ref().and_then(Value::as_array) {
        for option in options {
            match option["id"].as_str() {
                Some("model") => {
                    if let Some(current) = option["currentValue"].as_str()
                        && !current.is_empty()
                    {
                        model = current.to_owned();
                    }
                    if let Some(choices) = option["options"].as_array() {
                        available_models = choices
                            .iter()
                            .filter_map(|choice| choice["value"].as_str().map(str::to_owned))
                            .collect();
                    }
                }
                Some("effort") => {
                    if let Some(current) = option["currentValue"].as_str()
                        && let Ok(parsed) = parse_choice::<ThinkingLevel>(current)
                    {
                        effort = parsed;
                    }
                }
                _ => {}
            }
        }
    }
    if available_models.is_empty() && !model.is_empty() {
        available_models.push(model.clone());
    }
    (model, effort, available_models)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
