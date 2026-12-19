//! Claude's control plane. Claude owns the actual MCP transports.
use super::native::Chat;
use crate::{
    Error,
    adapters::mcp::{self, McpServer},
};
use agent_client_protocol::v1::schema::McpCapabilities;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Binding {
    pub required: HashSet<(String, String)>,
    pub ready: Option<bool>,
}

pub(super) fn validate(servers: &[McpServer]) -> Result<(), Error> {
    mcp::validate(servers, &McpCapabilities::new().http(true))?;
    for server in servers {
        let name = mcp::name(server)?;
        if name.contains("__")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::InvalidMcp);
        }
    }
    Ok(())
}

fn descriptor(server: &McpServer) -> Result<Value, Error> {
    Ok(match server {
        McpServer::Stdio(s) => {
            let env: Map<_, _> = s
                .env
                .iter()
                .map(|v| (v.name.clone(), json!(v.value)))
                .collect();
            json!({"type":"stdio","command":s.command,"args":s.args,"env":env})
        }
        McpServer::Http(s) => {
            let headers: Map<_, _> = s
                .headers
                .iter()
                .map(|v| (v.name.clone(), json!(v.value)))
                .collect();
            json!({"type":"http","url":s.url,"headers":headers})
        }
        _ => return Err(Error::UnsupportedMcp),
    })
}

impl Chat {
    pub(super) async fn attach_mcp(&mut self) -> Result<(), Error> {
        let mut servers = Map::new();
        for server in &self.tools.claude_servers {
            servers.insert(mcp::name(server)?.to_owned(), descriptor(server)?);
        }
        let result = self
            .control("mcp_set_servers", json!({"servers":servers}))
            .await?;
        if !result["errors"]
            .as_object()
            .ok_or(Error::InvalidResponse)?
            .is_empty()
        {
            return Err(Error::McpUnavailable);
        }
        let added = result["added"].as_array().ok_or(Error::InvalidResponse)?;
        if added.len() != servers.len()
            || !servers.keys().all(|name| added.iter().any(|v| v == name))
        {
            return Err(Error::McpUnavailable);
        }
        self.ensure_mcp().await
    }

    pub(super) fn require_mcp_tool(&mut self, server: &str, tool: &str) -> Result<(), Error> {
        if self.tools.claude_servers.is_empty() {
            return Err(Error::UnsupportedMcp);
        }
        if !mcp::valid_tool_name(tool)
            || !self
                .tools
                .claude_servers
                .iter()
                .any(|s| mcp::name(s) == Ok(server))
        {
            return Err(Error::InvalidMcp);
        }
        if self.mcp.required.insert((server.into(), tool.into())) {
            self.mcp.ready = None;
        }
        Ok(())
    }

    pub(super) async fn ensure_mcp(&mut self) -> Result<(), Error> {
        if self.tools.claude_servers.is_empty() {
            return Err(Error::UnsupportedMcp);
        }
        self.mcp.ready = None;
        let data = self.control("mcp_status", json!({})).await?;
        let entries = data["mcpServers"]
            .as_array()
            .ok_or(Error::InvalidResponse)?;
        self.mcp.ready = Some(false);
        for configured in &self.tools.claude_servers {
            let name = mcp::name(configured)?;
            let mut matches = entries.iter().filter(|s| s["name"] == name);
            let entry = matches.next().ok_or(Error::McpUnavailable)?;
            if matches.next().is_some() {
                return Err(Error::InvalidResponse);
            }
            match entry["status"].as_str() {
                Some("connected") => {}
                Some("needs-auth") => return Err(Error::AuthenticationRequired),
                _ => return Err(Error::McpUnavailable),
            }
            for (server, tool) in &self.mcp.required {
                if server == name
                    && !entry["tools"]
                        .as_array()
                        .is_some_and(|ts| ts.iter().any(|t| t["name"] == *tool))
                {
                    return Err(Error::McpUnavailable);
                }
            }
        }
        self.mcp.ready = Some(true);
        Ok(())
    }
}
