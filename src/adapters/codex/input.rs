use super::{Conversation, string};
use crate::{Error, prompt::ContentBlock};
use serde_json::{Value, json};
use std::collections::HashSet;
use tokio::time::timeout;

/// Advertised input types of the opened model. None means no catalog evidence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputModalities {
    /// Image input availability.
    pub image: Option<bool>,
    /// Audio input availability.
    pub audio: Option<bool>,
}

impl Conversation {
    /// Look up the active model on demand. Cache only on this connection.
    /// A custom model absent from the catalog has unknown capabilities.
    pub async fn input_modalities(&mut self) -> Result<InputModalities, Error> {
        if let Some(caps) = self.modalities {
            return Ok(caps);
        }
        let caps = timeout(self.config.limits.setup, self.lookup_model())
            .await
            .map_err(|_| Error::TimedOut)??;
        self.modalities = Some(caps);
        Ok(caps)
    }

    async fn lookup_model(&mut self) -> Result<InputModalities, Error> {
        let mut params = json!({"includeHidden":true,"limit":100});
        if let Some(provider) = &self.provider {
            params["modelProvider"] = json!(provider);
        }
        let mut seen = HashSet::new();
        loop {
            let page = match self.read_rpc("model/list", params.clone()).await {
                Err(Error::MethodNotFound) => return Ok(InputModalities::default()),
                other => other?,
            };
            for model in page["data"].as_array().ok_or(Error::InvalidResponse)? {
                if model["model"] != self.model && model["id"] != self.model {
                    continue;
                }
                if model["inputModalities"].is_null() {
                    return Ok(InputModalities::default());
                }
                let list = model["inputModalities"]
                    .as_array()
                    .ok_or(Error::InvalidResponse)?;
                if list.iter().any(|v| !v.is_string()) {
                    return Err(Error::InvalidResponse);
                }
                return Ok(InputModalities {
                    image: Some(list.iter().any(|v| v == "image")),
                    audio: Some(list.iter().any(|v| v == "audio")),
                });
            }
            if page["nextCursor"].is_null() {
                return Ok(InputModalities::default());
            }
            let cursor = string(&page["nextCursor"])?;
            if !seen.insert(cursor.to_owned()) {
                return Err(Error::InvalidResponse);
            }
            params["cursor"] = json!(cursor);
        }
    }

    pub(super) async fn native_input(&mut self, blocks: Vec<ContentBlock>) -> Result<Value, Error> {
        let mut image = false;
        let mut audio = false;
        let mut input = Vec::with_capacity(blocks.len());
        for b in blocks {
            input.push(match b {
                ContentBlock::Text(t) if t.annotations.is_none() && t.meta.is_none() => {
                    json!({"type":"text","text":t.text})
                }
                ContentBlock::Image(i)
                    if i.annotations.is_none() && i.meta.is_none() && i.uri.is_none() =>
                {
                    image = true;
                    media("image", &i.mime_type, &i.data)?
                }
                ContentBlock::Audio(a) if a.annotations.is_none() && a.meta.is_none() => {
                    audio = true;
                    media("audio", &a.mime_type, &a.data)?
                }
                ContentBlock::ResourceLink(_) => {
                    return Err(Error::UnsupportedBlock("resource_link"));
                }
                ContentBlock::Resource(_) => return Err(Error::UnsupportedBlock("resource")),
                _ => return Err(Error::UnsupportedBlock("extended")),
            });
        }
        if image || audio {
            let caps = self.input_modalities().await?;
            // Codex can replace an unsupported attachment with a text notice
            // and still report a successful turn. Require positive evidence.
            for (requested, supported, kind) in
                [(image, caps.image, "image"), (audio, caps.audio, "audio")]
            {
                match (requested, supported) {
                    (true, None) => return Err(Error::UnconfirmedBlock(kind)),
                    (true, Some(false)) => return Err(Error::UnsupportedBlock(kind)),
                    _ => {}
                }
            }
        }
        Ok(Value::Array(input))
    }
}

fn media(kind: &str, mime: &str, data: &str) -> Result<Value, Error> {
    // Only bare MIME types are safe to interpolate directly in a data URL.
    if mime.contains([';', ',', '?', '#', '%']) || mime.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(Error::InvalidBlock);
    }
    Ok(json!({"type":kind,"url":format!("data:{mime};base64,{data}")}))
}
