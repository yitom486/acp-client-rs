use super::{Conversation, connect, string};
use crate::{Error, OpenMode, adapters::mcp};
use serde_json::json;
use std::collections::HashSet;
use tokio::time::timeout;
impl Conversation {
    /// Opt into checking an exact tool before each turn. This grants no approvals.
    pub fn require_mcp_tool(&mut self, server: &str, tool: &str) -> Result<(), Error> {
        if !mcp::valid_tool_name(tool)
            || !self
                .config
                .mcp_servers
                .iter()
                .any(|s| mcp::name(s).ok() == Some(server))
        {
            return Err(Error::InvalidMcp);
        }
        if self
            .required
            .entry(server.into())
            .or_default()
            .insert(tool.into())
        {
            self.discovered = false;
        }
        Ok(())
    }
    async fn check_tools(&mut self) -> Result<(), Error> {
        for (server, required) in self.required.clone() {
            let mut params =
                json!({"threadId":self.opened.id,"serverName":server,"detail":"toolsAndAuthOnly"});
            let mut seen = HashSet::new();
            let mut matched = false;
            loop {
                let page = self
                    .read_rpc("mcpServerStatus/list", params.clone())
                    .await?;
                if page.get("threadId").is_some_and(|id| *id != self.opened.id) {
                    return Err(Error::SessionMismatch);
                }
                for item in page["data"].as_array().ok_or(Error::InvalidResponse)? {
                    if item["name"] != server || matched {
                        return Err(Error::InvalidResponse);
                    }
                    if item["runtimeStatus"] == "authenticationRequired" {
                        return Err(Error::AuthenticationRequired);
                    }
                    let tools = item["tools"].as_object().ok_or(Error::InvalidResponse)?;
                    if item["runtimeStatus"] != "connected"
                        || !item["toolsError"].is_null()
                        || !required
                            .iter()
                            .all(|name| tools.get(name).is_some_and(|t| t["name"] == *name))
                    {
                        return Err(Error::McpUnavailable);
                    }
                    matched = true;
                }
                if page["nextCursor"].is_null() {
                    break;
                }
                let cursor = string(&page["nextCursor"])?;
                if !seen.insert(cursor.to_owned()) || seen.len() > 100 {
                    return Err(Error::InvalidResponse);
                }
                params["cursor"] = json!(cursor);
            }
            if !matched {
                return Err(Error::McpUnavailable);
            }
        }
        Ok(())
    }

    /// Check the current thread. After previously successful discovery, recover
    /// a lost binding at most once by reconnecting and restoring this exact ID.
    pub async fn ensure_mcp(&mut self) -> Result<(), Error> {
        if self.required.is_empty() {
            return Ok(());
        }
        timeout(self.config.limits.setup, async {
            match self.check_tools().await {
                Err(Error::McpUnavailable | Error::Disconnected)
                    if self.discovered && !self.shared =>
                {
                    self.discovered = false;
                    if let Some(mut old) = self.wire.take() {
                        old.close().await?;
                    }
                    let (mut wire, _, model, provider) = connect(
                        &self.config,
                        &self.cwd,
                        OpenMode::RestoreOnly(&self.opened.id),
                    )
                    .await?;
                    if model != self.model || provider != self.provider {
                        return Err(Error::Configuration);
                    }
                    wire.events = self.events.clone();
                    self.wire = Some(wire);
                    self.replace_catalog(super::models::Catalog::Unknown);
                    self.usage = super::usage::Meter::default();
                    self.check_tools().await?;
                }
                result => result?,
            }
            self.discovered = true;
            Ok(())
        })
        .await
        .map_err(|_| Error::TimedOut)?
    }
}
