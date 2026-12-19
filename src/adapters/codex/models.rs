use super::{Conversation, InputModalities, string};
use crate::Error;
use serde_json::{Value, json};
use std::collections::HashSet;
use tokio::time::timeout;

#[derive(PartialEq, Eq)]
pub(super) enum Catalog {
    Unknown,
    Unsupported,
    Ready(Vec<Model>),
}

/// One entry from the opened provider's paginated catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// Model identifier to pass to select_model.
    pub model: String,
    /// Catalog ID (which can differ from the wire model).
    pub id: String,
    /// Picker label.
    pub display_name: String,
    /// Whether the entry is hidden in the normal picker.
    pub hidden: bool,
    /// Reasoning levels advertised for this model only.
    pub efforts: Vec<String>,
    /// Default effort when supplied.
    pub default_effort: Option<String>,
    /// Supported attachment types.
    pub modalities: InputModalities,
}
impl Model {
    fn parse(entry: &Value) -> Result<Self, Error> {
        let model = string(&entry["model"])?.to_owned();
        let text = |key: &str| {
            entry
                .get(key)
                .map(string)
                .transpose()
                .map(|s| s.map(str::to_owned))
        };
        let mut efforts = Vec::new();
        if let Some(options) = entry.get("supportedReasoningEfforts") {
            for opt in options.as_array().ok_or(Error::InvalidResponse)? {
                efforts.push(string(&opt["reasoningEffort"])?.into());
            }
        }
        let mut modalities = InputModalities::default();
        if !entry["inputModalities"].is_null() {
            let list = entry["inputModalities"]
                .as_array()
                .ok_or(Error::InvalidResponse)?;
            if list.iter().any(|v| !v.is_string()) {
                return Err(Error::InvalidResponse);
            }
            modalities.image = Some(list.iter().any(|v| v == "image"));
            modalities.audio = Some(list.iter().any(|v| v == "audio"));
        }
        Ok(Self {
            id: text("id")?.unwrap_or_else(|| model.clone()),
            display_name: text("displayName")?.unwrap_or_else(|| model.clone()),
            hidden: entry["hidden"].as_bool().unwrap_or(false),
            default_effort: text("defaultReasoningEffort")?,
            model,
            efforts,
            modalities,
        })
    }
}
impl Conversation {
    pub(super) fn replace_catalog(&mut self, next: Catalog) {
        if self.catalog != next {
            self.catalog = next;
            self.events
                .publish(crate::adapters::events::SessionEvent::ModelsChanged);
        }
    }

    /// Fetch all models, including hidden options. Reuse the last complete catalog.
    pub async fn models(&mut self) -> Result<&[Model], Error> {
        if matches!(self.catalog, Catalog::Unknown) {
            return self.refresh_models().await;
        }
        self.cached_models().ok_or(Error::MethodNotFound)
    }

    /// Re-read all pages without changing the selection. Failed refreshes invalidate
    /// old media and reasoning claims. A missing method is cached until a refresh.
    pub async fn refresh_models(&mut self) -> Result<&[Model], Error> {
        let result = timeout(
            self.config.limits.setup,
            fetch_models(self.provider.clone(), async |params| {
                self.read_rpc("model/list", params).await
            }),
        )
        .await
        .unwrap_or(Err(Error::TimedOut));
        match result {
            Ok(list) => self.replace_catalog(Catalog::Ready(list)),
            Err(error) => {
                self.replace_catalog(if error == Error::MethodNotFound {
                    Catalog::Unsupported
                } else {
                    Catalog::Unknown
                });
                return Err(error);
            }
        }
        self.cached_models().ok_or(Error::InvalidResponse)
    }
    /// Get the advertised media capabilities of the current selection.
    pub async fn input_modalities(&mut self) -> Result<InputModalities, Error> {
        match self.models().await {
            Err(Error::MethodNotFound) => return Ok(InputModalities::default()),
            result => {
                result?;
            }
        }
        self.cached_input_modalities()
    }

    pub(super) fn cached_input_modalities(&self) -> Result<InputModalities, Error> {
        let list = self.cached_models().unwrap_or_default();
        let mut matches = list
            .iter()
            .filter(|m| m.model == self.model || m.id == self.model);
        let caps = matches.next().map(|m| m.modalities).unwrap_or_default();
        if matches.next().is_some() {
            return Err(Error::InvalidResponse);
        }
        Ok(caps)
    }
    /// Set a validated pair for subsequent turns, without changing global CLI settings.
    /// Call verify_selection after the next successful prompt to check server state.
    pub async fn select_model(&mut self, model: &str, effort: &str) -> Result<(), Error> {
        let mut candidates = self.models().await?.iter().filter(|m| m.model == model);
        let selected = candidates.next().ok_or(Error::Configuration)?;
        if candidates.next().is_some() || !selected.efforts.iter().any(|e| e == effort) {
            return Err(Error::Configuration);
        }
        self.model = model.into();
        self.config.model = Some(model.into());
        self.config.effort = Some(effort.into());
        self.events
            .publish(crate::adapters::events::SessionEvent::ConfigChanged);
        Ok(())
    }
    /// Verify the loaded thread's model and explicitly requested effort. No retry.
    pub async fn verify_selection(&mut self) -> Result<(), Error> {
        let result = self
            .read_rpc(
                "thread/read",
                json!({"threadId":self.opened.id,"includeTurns":false}),
            )
            .await?;
        let thread = &result["thread"];
        if thread["id"] != self.opened.id {
            return Err(Error::SessionMismatch);
        }
        if thread["model"] != self.model
            || self
                .config
                .effort
                .as_ref()
                .is_some_and(|e| thread["reasoningEffort"] != *e)
        {
            return Err(Error::Configuration);
        }
        Ok(())
    }
}

/// Discover models from the configured provider without creating or restoring a thread.
/// The caller should hide catalog entries marked hidden in its normal picker.
pub async fn list_models(
    config: &super::Config,
    cwd: &std::path::Path,
) -> Result<Vec<Model>, Error> {
    super::account::inspect(config, cwd, async |wire, _| {
        fetch_models(None, async |params| wire.rpc("model/list", params).await).await
    })
    .await
}

async fn fetch_models(
    provider: Option<String>,
    mut rpc: impl AsyncFnMut(Value) -> Result<Value, Error>,
) -> Result<Vec<Model>, Error> {
    let mut params = json!({"includeHidden":true,"limit":100});
    if let Some(provider) = provider {
        params["modelProvider"] = json!(provider);
    }
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    loop {
        let page = rpc(params.clone()).await?;
        for model in page["data"].as_array().ok_or(Error::InvalidResponse)? {
            models.push(Model::parse(model)?);
        }
        if page["nextCursor"].is_null() {
            return Ok(models);
        }
        let cursor = string(&page["nextCursor"])?;
        if !seen.insert(cursor.to_owned()) || seen.len() > 100 {
            return Err(Error::InvalidResponse);
        }
        params["cursor"] = json!(cursor);
    }
}
