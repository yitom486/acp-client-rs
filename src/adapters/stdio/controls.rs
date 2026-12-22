/// A requested change to a peer-advertised session setting.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Setting {
    /// Legacy session mode ID.
    Mode(String),
    /// Select option ID and advertised value ID.
    Select(String, String),
    /// Boolean option ID and requested value.
    Toggle(String, bool),
}
impl Setting {
    /// Legacy modes share a single slot, distinct from every configuration ID.
    pub fn key(&self) -> Option<&str> {
        match self {
            Self::Mode(_) => None,
            Self::Select(k, _) | Self::Toggle(k, _) => Some(k),
        }
    }

    fn is_applied(&self, c: &super::Conversation) -> bool {
        use super::SessionConfigKind as Kind;
        match self {
            Self::Mode(m) => c
                .session_modes()
                .is_some_and(|modes| modes.current_mode_id.0.as_ref() == m),
            Self::Select(k, v) => c
                .config_options()
                .iter()
                .find(|o| o.id.0.as_ref() == k)
                .is_some_and(
                    |o| matches!(&o.kind, Kind::Select(s) if s.current_value.0.as_ref() == v),
                ),
            Self::Toggle(k, v) => c
                .config_options()
                .iter()
                .find(|o| o.id.0.as_ref() == k)
                .is_some_and(|o| matches!(&o.kind, Kind::Boolean(b) if b.current_value == *v)),
        }
    }

    async fn apply(self, c: &mut super::Conversation) -> Result<(), crate::Error> {
        use super::SessionConfigOptionValue as Value;
        match self {
            Self::Mode(m) => c.set_mode(&m).await,
            Self::Select(k, v) => c.set_config_option(&k, Value::value_id(v)).await,
            Self::Toggle(k, v) => c.set_config_option(&k, Value::boolean(v)).await,
        }
    }
}

/// The peer's current snapshot, including grouped options. None indicates the
/// peer did not announce a command list. Treat fields as untrusted UI data.
#[derive(Debug)]
pub struct AcpControls {
    /// Configuration options with the peer’s current selections.
    pub options: Vec<super::SessionConfigOption>,
    /// Legacy modes when no mode option takes precedence.
    pub modes: Option<super::SessionModeState>,
    /// Latest command announcement, if received.
    pub commands: Option<Vec<super::AvailableCommand>>,
}
impl AcpControls {
    /// Read the session without issuing an RPC.
    pub fn read(c: &super::Conversation) -> Self {
        Self {
            options: c.config_options().to_vec(),
            modes: c.session_modes().cloned(),
            commands: c.available_commands().map(<[_]>::to_vec),
        }
    }
}

impl super::Conversation {
    /// Apply settings in caller order and validate each against the latest
    /// peer snapshot. A model change may replace the list of thinking levels.
    pub async fn apply_settings(&mut self, settings: Vec<Setting>) -> Result<(), crate::Error> {
        for setting in settings {
            setting.apply(self).await?;
        }
        Ok(())
    }

    /// Reconcile a live session, avoiding duplicate RPCs for unchanged settings.
    pub async fn sync_settings(&mut self, settings: Vec<Setting>) -> Result<(), crate::Error> {
        for setting in settings {
            if !setting.is_applied(self) {
                setting.apply(self).await?;
            }
        }
        Ok(())
    }
}
