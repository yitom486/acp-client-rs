use super::Conversation;
use crate::{Error, prompt::ContentBlock};
use serde_json::{Value, json};

/// Advertised input types of the opened model. None means no catalog evidence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputModalities {
    /// Image input availability.
    pub image: Option<bool>,
    /// Audio input availability.
    pub audio: Option<bool>,
}

impl Conversation {
    pub(crate) async fn native_input(&mut self, blocks: Vec<ContentBlock>) -> Result<Value, Error> {
        let input = Input::encode(blocks)?;
        let caps = if input.image || input.audio {
            self.input_modalities().await?
        } else {
            InputModalities::default()
        };
        input.checked(caps)
    }
}

pub(super) struct Input {
    blocks: Vec<Value>,
    image: bool,
    audio: bool,
}
impl Input {
    pub(super) fn encode(blocks: Vec<ContentBlock>) -> Result<Self, Error> {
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
        Ok(Self {
            blocks: input,
            image,
            audio,
        })
    }

    pub(super) fn checked(self, caps: InputModalities) -> Result<Value, Error> {
        // Codex can replace an unsupported attachment with a text notice
        // and still report a successful turn. Require positive evidence.
        for (requested, supported, kind) in [
            (self.image, caps.image, "image"),
            (self.audio, caps.audio, "audio"),
        ] {
            match (requested, supported) {
                (true, None) => return Err(Error::UnconfirmedBlock(kind)),
                (true, Some(false)) => return Err(Error::UnsupportedBlock(kind)),
                _ => {}
            }
        }
        Ok(Value::Array(self.blocks))
    }
}

fn media(kind: &str, mime: &str, data: &str) -> Result<Value, Error> {
    // Only bare MIME types are safe to interpolate directly in a data URL.
    if mime.contains([';', ',', '?', '#', '%']) || mime.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(Error::InvalidBlock);
    }
    Ok(json!({"type":kind,"url":format!("data:{mime};base64,{data}")}))
}
