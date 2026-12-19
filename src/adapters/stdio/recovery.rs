use super::{Conversation, Stream};
use crate::adapters::mcp::valid_tool_name;
use crate::{Error, OpenMode, open_session};
use std::collections::{HashMap, HashSet};
use tokio::{sync::watch, time::timeout};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Discovery {
    serial: u64,
    required: HashSet<String>,
    live: HashMap<u64, HashSet<String>>,
}

impl Discovery {
    fn ready(&self) -> bool {
        self.live
            .values()
            .any(|tools| self.required.is_subset(tools))
    }
}

fn catalog(names: &[&str]) -> Result<HashSet<String>, Error> {
    let mut tools = HashSet::new();
    for &name in names {
        if !valid_tool_name(name) || !tools.insert(name.to_owned()) {
            return Err(Error::InvalidMcp);
        }
    }
    Ok(tools)
}

// The route owns the only receiver. Neither a host callback nor a lingering
// transport guard can keep discovery alive after the SDK session is gone.
pub(super) struct Route {
    pub stream: Stream,
    pub revoked: CancellationToken,
    monitors: HashMap<String, (McpMonitor, watch::Receiver<Discovery>)>,
}
impl Route {
    pub fn new(stream: Stream) -> Self {
        Self {
            stream,
            monitors: HashMap::new(),
            revoked: CancellationToken::new(),
        }
    }
    pub fn monitored(&self) -> bool {
        !self.monitors.is_empty()
    }
    pub fn ready(&self) -> bool {
        !self.revoked.is_cancelled() && self.monitors.values().all(|(_, rx)| rx.borrow().ready())
    }
    async fn wait(&mut self) -> Result<(), Error> {
        for (_, rx) in self.monitors.values_mut() {
            rx.wait_for(|s| !s.live.is_empty())
                .await
                .map_err(|_| Error::McpUnavailable)?;
        }
        if !self.ready() {
            return Err(Error::McpUnavailable);
        }
        Ok(())
    }
}

/// Report transport discovery only after a successful tools/list.
#[derive(Clone)]
pub struct McpMonitor {
    discovery: watch::Sender<Discovery>,
    revoked: CancellationToken,
}

/// Keep one guard per discovered transport. Drop it when that transport closes.
#[must_use]
pub struct McpConnection {
    state: watch::Sender<Discovery>,
    id: u64,
}
impl Drop for McpConnection {
    fn drop(&mut self) {
        self.state.send_modify(|state| {
            state.live.remove(&self.id);
        });
    }
}
impl McpConnection {
    /// Replace the complete tools/list snapshot on this transport only.
    /// Invalid snapshots clear previous tool evidence. No permission is granted.
    pub fn replace_tools(&mut self, names: &[&str]) -> Result<(), Error> {
        let tools = catalog(names);
        let result = tools.as_ref().map(|_| ()).map_err(Clone::clone);
        self.state.send_modify(|state| {
            state.live.insert(self.id, tools.unwrap_or_default());
        });
        result
    }
}
impl McpMonitor {
    /// Permanently invalidate this session's MCP binding. Interrupt a live prompt
    /// and suppress restoration even if a stale transport reports discovery.
    /// The host must also revoke the credential at the service.
    pub fn revoke(&self) {
        self.revoked.cancel();
    }

    /// Register a newly discovered transport for this scoped session and server.
    pub fn discovered(&self) -> McpConnection {
        self.register(HashSet::new())
    }
    /// Register a complete tools/list from one authenticated transport.
    pub fn discovered_tools(&self, names: &[&str]) -> Result<McpConnection, Error> {
        Ok(self.register(catalog(names)?))
    }
    fn register(&self, tools: HashSet<String>) -> McpConnection {
        let mut id = 0;
        self.discovery.send_modify(|state| {
            state.serial += 1;
            id = state.serial;
            state.live.insert(id, tools);
        });
        McpConnection {
            state: self.discovery.clone(),
            id,
        }
    }
    /// One live transport must satisfy every required tool in this session.
    pub fn is_ready(&self) -> bool {
        !self.revoked.is_cancelled()
            && !self.discovery.is_closed()
            && self.discovery.borrow().ready()
    }
}
impl Conversation {
    /// Require a live host-side tools/list binding before each prompt.
    /// Register while setting up the bridge. Each session owns separate monitors.
    pub fn monitor_mcp(&mut self, server: &str) -> Result<McpMonitor, Error> {
        let route = self.route.as_mut().ok_or(Error::SessionClosed)?;
        if !self.backend.has_server(server) {
            return Err(Error::InvalidMcp);
        }
        let (monitor, _) = route.monitors.entry(server.into()).or_insert_with(|| {
            let (tx, rx) = watch::channel(Discovery::default());
            (
                McpMonitor {
                    discovery: tx,
                    revoked: route.revoked.clone(),
                },
                rx,
            )
        });
        Ok(monitor.clone())
    }
    /// Require a specific tool before each prompt. Supply complete snapshots through
    /// McpMonitor::discovered_tools. All required tools must coexist on one transport.
    pub fn require_mcp_tool(&mut self, server: &str, tool: &str) -> Result<(), Error> {
        if !valid_tool_name(tool) {
            return Err(Error::InvalidMcp);
        }
        self.monitor_mcp(server)?.discovery.send_modify(|state| {
            state.required.insert(tool.to_owned());
        });
        Ok(())
    }

    /// Wait for initial discovery or strictly restore a disconnected session once.
    /// Dropping an in-flight restoration invalidates the connection. No prompt is sent.
    pub async fn ensure_mcp(&mut self) -> Result<(), Error> {
        let revoked = self
            .route
            .as_ref()
            .ok_or(Error::SessionClosed)?
            .revoked
            .clone();
        tokio::select! {
            biased;
            _ = revoked.cancelled() => Err(Error::McpUnavailable),
            result = timeout(self.limits.setup, self.discover_or_restore()) => result.map_err(|_|Error::TimedOut)?,
        }
    }

    async fn discover_or_restore(&mut self) -> Result<(), Error> {
        let route = self.route.as_mut().ok_or(Error::SessionClosed)?;
        let lost = route.monitors.values().any(|(_, rx)| {
            let s = rx.borrow();
            s.live.is_empty() && s.serial > 0
        });
        if !lost {
            return route.wait().await;
        }
        // Deregister the previous SDK route before restoring the same ID.
        let Route {
            stream,
            monitors,
            revoked,
        } = self.route.take().ok_or(Error::SessionClosed)?;
        drop(stream);
        self.host.approvals.reset();
        open_session(
            &mut self.backend,
            &self.cwd,
            OpenMode::RestoreOnly(&self.opened.id),
        )
        .await?;
        self.host.state.restored(self.backend.config_options())?;
        self.host
            .state
            .modes
            .refresh(self.backend.session_modes())?;
        let mut restored = Route {
            stream: self.backend.take_session().ok_or(Error::SessionClosed)?,
            monitors,
            revoked,
        };
        // A completed restore remains valid when a discovered tool is missing.
        // Cancellation while waiting still drops the unconfirmed route.
        let ready = restored.wait().await;
        self.route = Some(restored);
        ready
    }
}
