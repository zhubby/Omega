//! Optional content carried alongside the v1 event log. Indices refer to
//! committed events on disk and to the selected request history on the wire.
use crate::{Error, Record, RunHandle};
use base64::{Engine, engine::general_purpose::STANDARD};
use omega_core::{Event, Reply};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

const IMAGE_LIMIT: usize = 4 * 1024 * 1024;
const MAX_IMAGES: usize = 8;

/// An inline image. Debug and the legacy text event never contain image bytes.
/// Database snapshots and exports do contain the full base64 payload.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImageInput {
    mime: String,
    data: String,
}

impl std::fmt::Debug for ImageInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageInput")
            .field("mime", &self.mime)
            .field("base64_len", &self.data.len())
            .finish()
    }
}

impl ImageInput {
    pub fn mime(&self) -> &str {
        &self.mime
    }
    pub fn base64(&self) -> &str {
        &self.data
    }

    fn validate(&self) -> Result<(), String> {
        if self.data.len() > IMAGE_LIMIT.div_ceil(3) * 4 {
            return Err("image exceeds 4 MiB".into());
        }
        let bytes = STANDARD
            .decode(&self.data)
            .map_err(|_| "invalid base64 image")?;
        if bytes.len() > IMAGE_LIMIT {
            return Err("image exceeds 4 MiB".into());
        }
        let valid = match self.mime.as_str() {
            "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
            "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
            _ => false,
        };
        if !valid {
            return Err("unsupported image or MIME mismatch".into());
        }
        Ok(())
    }
}

/// Ordered user content. Use the constructors to check image type and size.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputBlock {
    Text(String),
    Image(ImageInput),
}
impl InputBlock {
    pub fn image(mime: &str, base64: &str) -> Result<Self, String> {
        if base64.len() > IMAGE_LIMIT.div_ceil(3) * 4 || mime.len() > 32 {
            return Err("invalid image type or size".into());
        }
        let image = ImageInput {
            mime: mime.into(),
            data: base64.into(),
        };
        image.validate()?;
        Ok(Self::Image(image))
    }

    pub fn image_bytes(mime: &str, bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > IMAGE_LIMIT {
            return Err("image exceeds 4 MiB".into());
        }
        Self::image(mime, &STANDARD.encode(bytes))
    }

    pub fn is_image(&self) -> bool {
        matches!(self, Self::Image(_))
    }

    pub(crate) fn project(blocks: &[Self]) -> Result<String, Error> {
        if blocks.is_empty() || blocks.len() > 128 {
            return Err(Error::Configuration);
        }
        let mut text = String::new();
        let mut images = 0;
        let mut total = 0;
        for block in blocks {
            match block {
                Self::Text(s) => text.push_str(s),
                Self::Image(img) => {
                    images += 1;
                    total += img.data.len();
                    if images > MAX_IMAGES || total > 2 * IMAGE_LIMIT.div_ceil(3) * 4 {
                        return Err(Error::Configuration);
                    }
                    img.validate().map_err(|_| Error::Configuration)?;
                }
            }
        }
        Ok(text)
    }
}

/// A text end offset in reply.text, or an index in reply.calls. This avoids
/// copying large arguments and leaves v1 Replay/Reply/Call literals intact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyBlock {
    TextEnd(usize),
    Call(usize),
}

/// The ordered layout of one assistant turn. Optional signed provider data is
/// scoped to an adapter-defined binding (wire, endpoint and model).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ReplyContent {
    pub blocks: Vec<ReplyBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    signatures: BTreeMap<usize, String>,
}
impl ReplyContent {
    pub fn new(blocks: Vec<ReplyBlock>) -> Self {
        Self {
            blocks,
            ..Default::default()
        }
    }

    pub fn with_signatures(mut self, binding: String, signatures: BTreeMap<usize, String>) -> Self {
        self.binding = Some(binding);
        self.signatures = signatures;
        self
    }

    pub fn signature(&self, binding: &str, index: usize) -> Option<&str> {
        if self.binding.as_deref() != Some(binding) {
            return None;
        }
        self.signatures.get(&index).map(String::as_str)
    }

    pub(crate) fn valid_for(&self, reply: &Reply) -> bool {
        if self.blocks.len() > 8192
            || self
                .binding
                .as_ref()
                .is_some_and(|b| b.is_empty() || b.len() > 256)
            || (!self.signatures.is_empty() && self.binding.is_none())
            || self
                .signatures
                .iter()
                .any(|(i, v)| *i >= self.blocks.len() || v.is_empty())
            || self.signatures.values().map(String::len).sum::<usize>() > 1_048_576
        {
            return false;
        }
        let (mut text, mut call) = (0, 0);
        for part in &self.blocks {
            match part {
                ReplyBlock::TextEnd(end) if *end >= text && reply.text.is_char_boundary(*end) => {
                    text = *end
                }
                ReplyBlock::Call(index) if *index == call => call += 1,
                _ => return false,
            }
        }
        text == reply.text.len() && call == reply.calls.len()
    }

    pub(crate) fn push_text(&mut self, end: usize) {
        if let Some(ReplyBlock::TextEnd(last)) = self.blocks.last_mut() {
            *last = end;
        } else {
            self.blocks.push(ReplyBlock::TextEnd(end));
        }
    }

    pub(crate) fn canonical(&self) -> bool {
        self.binding.is_none()
            && self
                .blocks
                .iter()
                .skip(1)
                .all(|b| matches!(b, ReplyBlock::Call(_)))
    }
}

/// Optional per-request data for models implementing Model::stream_content.
/// An adapter can provide the original order once the full batch validates.
#[derive(Clone, Default)]
pub struct ContentHistory {
    inputs: BTreeMap<usize, Vec<InputBlock>>,
    replies: BTreeMap<usize, ReplyContent>,
    output: Arc<OnceLock<ReplyContent>>,
}
impl ContentHistory {
    pub fn input(&self, event: usize) -> Option<&[InputBlock]> {
        self.inputs.get(&event).map(Vec::as_slice)
    }
    pub fn reply(&self, event: usize) -> Option<&ReplyContent> {
        self.replies.get(&event)
    }
    pub fn has_images(&self) -> bool {
        self.inputs.values().flatten().any(InputBlock::is_image)
    }
    pub fn set_reply(&self, reply: ReplyContent) -> Result<(), String> {
        self.output
            .set(reply)
            .map_err(|_| "duplicate reply layout".into())
    }
    pub(crate) fn output(&self) -> Option<ReplyContent> {
        self.output.get().cloned()
    }

    /// Estimate a fixed visual token allowance per image and the serialized
    /// size of provider signatures separately from ordinary text.
    pub fn extra_tokens(&self, event: usize) -> usize {
        self.input(event)
            .unwrap_or_default()
            .iter()
            .filter(|b| b.is_image())
            .count()
            * 1024
            + self.reply(event).map_or(0, |r| {
                r.signatures.values().map(|s| s.len().div_ceil(3)).sum()
            })
    }

    pub(crate) fn extend(&mut self, record: &Record, base: usize) {
        if !record.content.input.is_empty() {
            self.inputs.insert(base, record.content.input.clone());
        }
        for (&index, reply) in &record.content.replies {
            let inserted = record
                .control
                .inputs
                .iter()
                .filter(|q| q.delivered_at.is_some_and(|n| n <= index))
                .count();
            self.replies.insert(base + index + inserted, reply.clone());
        }
    }

    /// Follow the context builder's source ranges. A custom projection that
    /// cannot identify the retained attachments must fail rather than attach
    /// an image to another prompt or replay the wrong signed tool call.
    pub(crate) fn select(
        &mut self,
        ranges: &[(usize, usize)],
        events: &[Event],
        original: usize,
    ) -> Result<(), String> {
        if self.inputs.is_empty() && self.replies.is_empty() {
            return Ok(());
        }
        let mut next = Self::default();
        let mut dest = 0;
        let mut last = 0;
        for &(start, end) in ranges {
            if start < last || start > end || end > original || end - start > events.len() - dest {
                return Err("invalid content history range".into());
            }
            last = end;
            for (&i, blocks) in self.inputs.range(start..end) {
                let index = dest + i - start;
                let Some(Event::Started(text)) = events.get(index) else {
                    return Err("missing image prompt".into());
                };
                let original: String = blocks
                    .iter()
                    .filter_map(|b| match b {
                        InputBlock::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect();
                let mut adjusted = blocks.clone();
                if text != &original {
                    let pos = if original.is_empty() {
                        text.len()
                    } else {
                        text.rfind(&original)
                            .ok_or("context builder replaced image prompt")?
                    };
                    if pos > 0 {
                        adjusted.insert(0, InputBlock::Text(text[..pos].to_owned()));
                    }
                    if pos + original.len() < text.len() {
                        adjusted.push(InputBlock::Text(text[pos + original.len()..].to_owned()));
                    }
                }
                next.inputs.insert(index, adjusted);
            }
            for (&i, reply) in self.replies.range(start..end) {
                let index = dest + i - start;
                let Some(Event::Assistant(event)) = events.get(index) else {
                    return Err("missing assistant content".into());
                };
                if !reply.valid_for(event) {
                    return Err("context builder changed assistant content".into());
                }
                next.replies.insert(index, reply.clone());
            }
            dest += end - start;
        }
        if dest != events.len() {
            return Err("incomplete content history ranges".into());
        }
        *self = next;
        Ok(())
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RecordedContent {
    pub input: Vec<InputBlock>,
    pub replies: BTreeMap<usize, ReplyContent>,
}
impl RecordedContent {
    pub fn is_empty(&self) -> bool {
        self.input.is_empty() && self.replies.is_empty()
    }
    pub fn validate(&self, events: &[Event]) -> bool {
        (self.input.is_empty() || matches!(events.first(), Some(Event::Started(s)) if InputBlock::project(&self.input).as_ref()==Ok(s)))
        && self.replies.iter().all(|(index,order)| matches!(events.get(*index), Some(Event::Assistant(r)) if order.valid_for(r)))
    }
}

impl Record {
    /// Original blocks for rich user input. For a classic text command use
    /// the Started event directly.
    pub fn input_blocks(&self) -> &[InputBlock] {
        &self.content.input
    }

    /// Noncanonical reply layouts and provider-specific continuation data.
    /// Absent means the classic text-then-calls order.
    pub fn reply_content(&self, index: usize) -> Option<&ReplyContent> {
        self.content.replies.get(&index)
    }
}
impl RunHandle {
    pub fn input_blocks(&self) -> Result<Vec<InputBlock>, Error> {
        self.read(|r| r.content.input.clone())
    }
    pub fn reply_content(&self, index: usize) -> Result<Option<ReplyContent>, Error> {
        self.read(|r| r.reply_content(index).cloned())
    }
}
