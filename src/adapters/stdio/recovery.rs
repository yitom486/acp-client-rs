use super::Conversation;
use crate::{Error, OpenMode, open_session};
use tokio::{sync::watch, time::timeout};

#[derive(Clone, Copy, Default)]
struct Counts {
    discoveries: u64,
    live: usize,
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
            state.discoveries += 1;
            state.live += 1;
        });
        McpConnection(self.0.clone())
    }
    /// Whether any discovered transport remains connected.
    pub fn is_ready(&self) -> bool {
        self.0.borrow().live != 0
    }
    async fn wait(&self) -> Result<(), Error> {
        self.0
            .subscribe()
            .wait_for(|s| s.live > 0)
            .await
            .map_err(|_| Error::McpUnavailable)?;
        Ok(())
    }
}
impl Conversation {
    /// Require a live host-side tools/list binding before each prompt.
    /// Register while setting up the bridge. Each session owns separate monitors.
    pub fn monitor_mcp(&mut self, server: &str) -> Result<McpMonitor, Error> {
        if !self.backend.has_server(server) {
            return Err(Error::InvalidMcp);
        }
        Ok(self
            .monitors
            .entry(server.into())
            .or_insert_with(|| McpMonitor(watch::channel(Counts::default()).0))
            .clone())
    }
    /// Wait for initial discovery or strictly restore a disconnected session once.
    /// Dropping an in-flight restoration invalidates the connection. No prompt is sent.
    pub async fn ensure_mcp(&mut self) -> Result<(), Error> {
        if self.stream.is_none() {
            return Err(Error::SessionClosed);
        }
        timeout(self.limits.setup, async {
            let lost = self.monitors.values().any(|m| {
                let s = m.0.borrow();
                s.live == 0 && s.discoveries > 0
            });
            if lost {
                // Deregister the previous SDK route before restoring the same ID.
                self.stream.take();
                self.host.approvals.reset();
                let original = &self.opened.id;
                open_session(
                    &mut self.backend,
                    &self.cwd,
                    OpenMode::RestoreOnly(original),
                )
                .await?;
                self.host.state.restored(self.backend.config_options())?;
            }
            for m in self.monitors.values() {
                m.wait().await?;
            }
            if self.monitors.values().any(|m| !m.is_ready()) {
                return Err(Error::McpUnavailable);
            }
            if lost {
                self.stream = Some(self.backend.take_session().ok_or(Error::SessionClosed)?);
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::TimedOut)?
    }
}
