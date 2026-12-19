use super::{Conversation, Stream};
use crate::{Error, OpenMode, open_session};
use std::collections::HashMap;
use tokio::{sync::watch, time::timeout};

#[derive(Clone, Copy, Default)]
struct Counts {
    discovered: bool,
    live: usize,
}

// The route owns the only receiver. Neither a host callback nor a lingering
// transport guard can keep discovery alive after the SDK session is gone.
pub(super) struct Route {
    pub stream: Stream,
    monitors: HashMap<String, (McpMonitor, watch::Receiver<Counts>)>,
}
impl Route {
    pub fn new(stream: Stream) -> Self {
        Self {
            stream,
            monitors: HashMap::new(),
        }
    }
    pub fn monitored(&self) -> bool {
        !self.monitors.is_empty()
    }
    pub fn ready(&self) -> bool {
        self.monitors.values().all(|(_, rx)| rx.borrow().live > 0)
    }
    async fn wait(&mut self) -> Result<(), Error> {
        for (_, rx) in self.monitors.values_mut() {
            rx.wait_for(|s| s.live > 0)
                .await
                .map_err(|_| Error::McpUnavailable)?;
        }
        if !self.ready() {
            return Err(Error::McpUnavailable);
        }
        Ok(())
    }
}

/// A host-owned MCP bridge calls discovered only after a successful tools/list.
#[derive(Clone)]
pub struct McpMonitor(watch::Sender<Counts>);

/// Keep one guard per discovered transport. Drop it when that transport closes.
#[must_use]
pub struct McpConnection(watch::Sender<Counts>);
impl Drop for McpConnection {
    fn drop(&mut self) {
        self.0.send_modify(|state| state.live -= 1);
    }
}
impl McpMonitor {
    /// Register a newly discovered transport for this scoped session and server.
    pub fn discovered(&self) -> McpConnection {
        self.0.send_modify(|state| {
            state.discovered = true;
            state.live += 1;
        });
        McpConnection(self.0.clone())
    }
    /// True only while the session and a discovered transport are both live.
    pub fn is_ready(&self) -> bool {
        !self.0.is_closed() && self.0.borrow().live != 0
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
            let (tx, rx) = watch::channel(Counts::default());
            (McpMonitor(tx), rx)
        });
        Ok(monitor.clone())
    }
    /// Wait for initial discovery or strictly restore a disconnected session once.
    /// Dropping an in-flight restoration invalidates the connection. No prompt is sent.
    pub async fn ensure_mcp(&mut self) -> Result<(), Error> {
        timeout(self.limits.setup, async {
            let route = self.route.as_mut().ok_or(Error::SessionClosed)?;
            let lost = route.monitors.values().any(|(_, rx)| {
                let s = rx.borrow();
                s.live == 0 && s.discovered
            });
            if !lost {
                return route.wait().await;
            }
            // Deregister the previous SDK route before restoring the same ID.
            let Route { stream, monitors } = self.route.take().ok_or(Error::SessionClosed)?;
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
            };
            restored.wait().await?;
            self.route = Some(restored);
            Ok(())
        })
        .await
        .map_err(|_| Error::TimedOut)?
    }
}
