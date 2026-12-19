//! Compatibility with agents advertising the original ACP session modes.
use super::{Conversation, SessionConfigOptionCategory};
use crate::{
    Error,
    adapters::{acp_v1::classify, events::SessionEvent},
};
use agent_client_protocol::v1::schema::SetSessionModeRequest;
pub use agent_client_protocol::v1::schema::{SessionMode, SessionModeId, SessionModeState};
use tokio::time::timeout;

fn advertised(modes: &SessionModeState, id: &str) -> bool {
    !id.trim().is_empty()
        && modes
            .available_modes
            .iter()
            .filter(|m| m.id.0.as_ref() == id)
            .count()
            == 1
}

#[derive(Default)]
pub(super) struct Modes {
    snapshot: Option<SessionModeState>,
    selected: bool,
}

impl Modes {
    pub fn refresh(&mut self, incoming: Option<&SessionModeState>) -> Result<(), Error> {
        let snapshot = incoming.filter(|m| advertised(m, &m.current_mode_id.0));
        if self.selected {
            let before = self.snapshot.as_ref().ok_or(Error::Configuration)?;
            if !snapshot.is_some_and(|m| m.current_mode_id == before.current_mode_id) {
                return Err(Error::Configuration);
            }
        }
        self.snapshot = snapshot.cloned();
        Ok(())
    }
    pub fn changed(&mut self, id: SessionModeId) {
        if let Some(snapshot) = &mut self.snapshot {
            if advertised(snapshot, &id.0) {
                snapshot.current_mode_id = id;
            } else {
                self.snapshot = None;
            }
        }
    }
}

impl Conversation {
    /// Legacy mode snapshot, if advertised. A mode-category config option takes precedence.
    pub fn session_modes(&self) -> Option<&SessionModeState> {
        if self
            .config_options()
            .iter()
            .any(|o| o.category == Some(SessionConfigOptionCategory::Mode))
        {
            return None;
        }
        self.host.state.modes.snapshot.as_ref()
    }

    /// Change an advertised mode between turns. Prefer an unambiguous mode-category
    /// config option. Never fall back to a second RPC after rejection.
    pub async fn set_mode(&mut self, id: &str) -> Result<(), Error> {
        if self.route.is_none() {
            return Err(Error::SessionClosed);
        }
        if id.trim().is_empty() {
            return Err(Error::Configuration);
        }
        let mut options = self
            .config_options()
            .iter()
            .filter(|o| o.category == Some(SessionConfigOptionCategory::Mode));
        if let Some(option) = options.next() {
            if options.next().is_some() {
                return Err(Error::Configuration);
            }
            let key = option.id.to_string();
            return self.set_config_option(&key, id).await;
        }
        let modes = self.session_modes().ok_or(Error::MethodNotFound)?;
        if !advertised(modes, id) {
            return Err(Error::Configuration);
        }
        let route = self.route.take().ok_or(Error::SessionClosed)?;
        let request = SetSessionModeRequest::new(route.stream.session_id().clone(), id.to_owned());
        timeout(
            self.limits.setup,
            route.stream.connection().send_request(request).block_task(),
        )
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(classify)?;
        self.host.state.modes.changed(id.to_owned().into());
        self.host.state.modes.selected = true;
        self.host.state.events.publish(SessionEvent::ConfigChanged);
        self.route = Some(route);
        Ok(())
    }
}
