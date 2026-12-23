//! Selection of operator-configured MCP servers for native Snout sessions.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use snout::server::Principal;
use url::Url;

use crate::tools::secrets::{
    EnvSecretResolver, SecretGrantKey, SecretMetadata, SecretRuntime, SecretScope,
    validate_secret_env_name,
};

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
    for server in &servers {
        let fields = match &server.transport {
            McpTransportConfig::Stdio { env, .. } => env,
            McpTransportConfig::Http { headers, .. } => headers,
        };
        for source in fields.values() {
            env_source(source)?;
        }
    }
    Ok(servers)
}

/// Replace host environment references with opaque credentials scoped to a
/// server and transport destination. Keep the resolver out of model tools.
pub(crate) fn bind_credentials(
    configs: &mut [McpServerConfig],
    principal: &Principal,
) -> Result<Option<Arc<SecretRuntime>>> {
    const PURPOSE: &str = "connect-mcp-server";
    let mut resolver = EnvSecretResolver::new();
    let mut bindings = Vec::new();
    for server in configs {
        let target = format!("mcp.{}", server.name);
        let (fields, host) = match &mut server.transport {
            McpTransportConfig::Stdio { env, .. } => (env, None),
            McpTransportConfig::Http { url, headers } => {
                if headers.is_empty() {
                    continue;
                }
                let host = Url::parse(url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                    .context("MCP credential headers require an endpoint host")?;
                (headers, Some(host))
            }
        };
        for (name, slot) in fields {
            if host.is_none() {
                validate_secret_env_name(name)?;
            }
            let destination = host.as_deref().unwrap_or(name);
            let reference = format!("mcp-transport-credential-{}", bindings.len());
            let metadata =
                SecretMetadata::new(&reference, "MCP transport credential", SecretScope::Session)
                    .with_purposes([PURPOSE])
                    .with_target_tools([&target])
                    .with_destinations([destination]);
            resolver = resolver.insert(metadata, env_source(slot)?);
            let grant = SecretGrantKey::new(reference, PURPOSE, &target, Some(destination));
            bindings.push((slot, grant));
        }
    }
    if bindings.is_empty() {
        return Ok(None);
    }
    let runtime = Arc::new(SecretRuntime::new(Arc::new(resolver)));
    for (slot, grant) in bindings {
        *slot = runtime.bind_session_secret(grant, principal).handle_id;
    }
    Ok(Some(runtime))
}

fn env_source(reference: &str) -> Result<&str> {
    reference
        .strip_prefix("env:")
        .filter(|name| {
            let mut bytes = name.bytes();
            bytes
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
        .context("host MCP credentials must use env:NAME references")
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

#[cfg(test)]
mod tests {
    use super::*;
    use snout::server::AuthUser;

    #[test]
    fn native_credential_bindings_are_scoped_and_cannot_be_inherited() {
        let mut stdio = McpServerConfig::stdio("docs", "/fixture");
        let McpTransportConfig::Stdio { env, .. } = &mut stdio.transport else {
            unreachable!();
        };
        env.insert("DOCS_TOKEN".to_owned(), "env:SNOUT_DOCS".to_owned());
        let http = McpServerConfig {
            transport: McpTransportConfig::Http {
                url: "https://api.example.com/mcp".to_owned(),
                headers: [(
                    "Authorization".to_owned(),
                    "env:SNOUT_REMOTE_AUTH".to_owned(),
                )]
                .into(),
            },
            ..McpServerConfig::stdio("remote", "/unused")
        };
        let owner = Principal::from_user(AuthUser::new("fixture-owner"));
        let mut configs = [stdio, http];
        let runtime = bind_credentials(&mut configs, &owner).unwrap().unwrap();
        let [
            McpServerConfig {
                transport: McpTransportConfig::Stdio { env, .. },
                ..
            },
            McpServerConfig {
                transport: McpTransportConfig::Http { headers, .. },
                ..
            },
        ] = &configs
        else {
            panic!("expected both configured transports");
        };
        for (handle, target, destination) in [
            (&env["DOCS_TOKEN"], "mcp.docs", "DOCS_TOKEN"),
            (&headers["Authorization"], "mcp.remote", "api.example.com"),
        ] {
            assert!(handle.starts_with("secret-"));
            let grant = runtime
                .validate_use(handle, &owner, target, Some(destination))
                .unwrap();
            assert_eq!(grant.expires_at_ms, None);
            assert!(!grant.inheritable);
            assert!(
                runtime
                    .validate_use(handle, &owner, target, Some("other.example.com"))
                    .is_err()
            );
            assert!(
                runtime
                    .validate_use(handle, &owner, "mcp.other", Some(destination))
                    .is_err()
            );
            assert!(
                runtime
                    .validate_use(handle, &Principal::anonymous(), target, Some(destination))
                    .is_err()
            );
        }
        assert!(runtime.export_inheritable_grants(&owner).is_empty());
    }
}
