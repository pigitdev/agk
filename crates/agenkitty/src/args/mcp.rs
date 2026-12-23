use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
        ToolAnnotations,
    },
    service::RequestContext,
};
use serde_json::{Map, Value, json};

use super::{ProviderOptions, canonical_workspace, model_entries, session_host};
use crate::sessions::{SessionHost, SessionListFilter};

#[derive(Debug, Args)]
pub(super) struct McpArgs {
    /// Workspace served to the MCP client.
    #[arg(long, default_value = ".")]
    path: PathBuf,
    /// Durable session directory, relative to the workspace unless absolute.
    #[arg(long)]
    session_root: Option<PathBuf>,
    #[command(flatten)]
    provider: ProviderOptions,
}

pub(super) async fn run(mut args: McpArgs) -> Result<()> {
    super::model_catalogue::initialize(&mut args.provider).await;
    let root = canonical_workspace(&args.path)?;
    let server = Server {
        project_id: root.to_string_lossy().into_owned(),
        session_root: args.session_root,
        root,
        models: model_entries(&args.provider)?,
    };
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

#[derive(Clone)]
struct Server {
    project_id: String,
    root: PathBuf,
    session_root: Option<PathBuf>,
    models: Vec<Value>,
}

impl Server {
    async fn sessions(&self) -> Result<Value> {
        let filter = SessionListFilter::local(Some(self.project_id.clone()));
        let host: Option<SessionHost> = session_host(&self.root, self.session_root.as_deref())?;
        let sessions = match host {
            Some(host) => host.list_identities(filter).await?,
            None => Vec::new(),
        };
        let ids: Vec<_> = sessions.iter().map(|session| &session.thread_id).collect();
        Ok(json!({"session_ids": ids}))
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("snout", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tool = |name, description| {
            let schema: Map<String, Value> = Map::from_iter([
                ("type".to_owned(), json!("object")),
                ("additionalProperties".to_owned(), json!(false)),
            ]);
            Tool::new(name, description, schema)
                .with_annotations(ToolAnnotations::new().read_only(true).open_world(false))
        };
        Ok(ListToolsResult::with_all_items(vec![
            tool(
                "snout_models",
                "List models configured for this Snout server",
            ),
            tool(
                "snout_sessions",
                "List durable session IDs in the host workspace",
            ),
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request
            .arguments
            .as_ref()
            .is_some_and(|args| !args.is_empty())
        {
            return Err(ErrorData::invalid_params(
                "This tool takes no arguments",
                None,
            ));
        }
        // A client set up before the rename may still ask for the old names.
        let result = match request.name.as_ref() {
            "snout_models" | "agk_models" => {
                CallToolResult::structured(json!({"models": self.models}))
            }
            "snout_sessions" | "agk_sessions" => match self.sessions().await {
                Ok(value) => CallToolResult::structured(value),
                Err(_) => {
                    CallToolResult::error(vec![ContentBlock::text("Snout could not list sessions")])
                }
            },
            _ => return Err(ErrorData::invalid_params("Unknown Snout tool", None)),
        };
        Ok(result.into())
    }
}
