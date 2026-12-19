//! Ordered ACP v1 inputs for the stdio and native Codex clients.
//! Supply the entire question once, including its text, in display order.
pub use agent_client_protocol::v1::schema::{
    AudioContent, BlobResourceContents, ContentBlock, EmbeddedResource, EmbeddedResourceResource,
    ImageContent, PromptCapabilities, ResourceLink, TextContent, TextResourceContents,
};

use crate::Error;
use base64::prelude::{BASE64_STANDARD, Engine as _};
use std::io::{self, Write};

/// Maximum serialized content array size before transport-specific framing.
pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;

struct Budget(usize);
impl Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn media(mime: &str, kind: mime::Name<'_>, data: &str) -> bool {
    mime.parse::<mime::Mime>()
        .is_ok_and(|m| m.type_() == kind && m.subtype() != mime::STAR)
        && !data.is_empty()
        && BASE64_STANDARD.decode(data).is_ok()
}

/// Check block structure and the serialized size budget without starting a CLI.
/// Model and protocol capabilities are checked separately at submission time.
pub fn validate(blocks: &[ContentBlock]) -> Result<(), Error> {
    serde_json::to_writer(Budget(MAX_INPUT_BYTES), blocks).map_err(|_| Error::InputLimit)?;
    let mut meaningful = false;
    for b in blocks {
        let valid = match b {
            ContentBlock::Text(t) => {
                meaningful |= !t.text.trim().is_empty();
                continue;
            }
            ContentBlock::Image(i) => media(&i.mime_type, mime::IMAGE, &i.data),
            ContentBlock::Audio(a) => media(&a.mime_type, mime::AUDIO, &a.data),
            ContentBlock::ResourceLink(r) => !r.name.trim().is_empty() && !r.uri.trim().is_empty(),
            ContentBlock::Resource(r) => match &r.resource {
                EmbeddedResourceResource::TextResourceContents(t) => !t.uri.trim().is_empty(),
                EmbeddedResourceResource::BlobResourceContents(b) => {
                    !b.uri.trim().is_empty() && BASE64_STANDARD.decode(&b.blob).is_ok()
                }
                _ => false,
            },
            _ => return Err(Error::UnsupportedBlock("unknown")),
        };
        if !valid {
            return Err(Error::InvalidBlock);
        }
        meaningful = true;
    }
    if !meaningful {
        return Err(Error::EmptyPrompt);
    }
    Ok(())
}
