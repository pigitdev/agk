//! Selection of operator-configured MCP servers for native AGK sessions.

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

use super::{McpServerConfig, McpServersFile, McpTransportConfig};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientServer {
    name: String,
    #[serde(rename = "type")]
    transport: Option<String>,
    command: Option<String>,
    url: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<serde::de::IgnoredAny>,
    #[serde(default)]
    headers: Vec<serde::de::IgnoredAny>,
}

impl ClientServer {
    fn matches(&self, server: &McpServerConfig) -> bool {
        if self.name != server.name || !self.env.is_empty() || !self.headers.is_empty() {
            return false;
        }
        match &server.transport {
            McpTransportConfig::Stdio { command, args, .. } => {
                matches!(self.transport.as_deref(), None | Some("stdio"))
                    && self.url.is_none()
                    && self.command.as_ref() == Some(command)
                    && &self.args == args
            }
            McpTransportConfig::Http { url, .. } => {
                self.transport.as_deref() == Some("http")
                    && self.command.is_none()
                    && self.args.is_empty()
                    && self.url.as_ref() == Some(url)
            }
        }
    }
}

pub(crate) fn load(path: &Path) -> Result<Vec<McpServerConfig>> {
    const MAX_CONFIG_BYTES: u64 = 256 * 1024;
    const MAX_SERVERS: usize = 16;
    ensure!(
        path.metadata()?.is_file(),
        "host MCP configuration must be a regular file"
    );
    let mut raw = String::new();
    let file = std::fs::File::open(path).context("open host MCP configuration")?;
    ensure!(
        file.metadata()?.is_file(),
        "host MCP configuration must be a regular file"
    );
    file.take(MAX_CONFIG_BYTES + 1).read_to_string(&mut raw)?;
    ensure!(
        raw.len() as u64 <= MAX_CONFIG_BYTES,
        "host MCP configuration exceeds its byte limit"
    );
    // Server values could contain credentials in a misconfigured file. Report
    // invalid configuration without copying serde's source text into diagnostics.
    let servers = McpServersFile::from_json_str(&raw)
        .and_then(McpServersFile::into_configs)
        .map_err(|_| anyhow::anyhow!("invalid host MCP configuration"))?;
    ensure!(servers.len() <= MAX_SERVERS, "too many host MCP servers");
    Ok(servers)
}

pub(crate) fn select(
    servers: &[McpServerConfig],
    requested: &[Value],
) -> Option<Vec<McpServerConfig>> {
    if requested.is_empty() {
        return Some(servers.to_vec());
    }
    if requested.len() > servers.len() {
        return None;
    }
    let mut selected = Vec::with_capacity(requested.len());
    for raw in requested {
        let request = ClientServer::deserialize(raw).ok()?;
        let server = servers.iter().find(|server| request.matches(server))?;
        if selected.contains(server) {
            return None;
        }
        selected.push(server.clone());
    }
    Some(selected)
}
