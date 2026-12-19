//! Optional, bounded JSON Schema support for native openaiForm requests.
use super::{Config, McpForm, requests::Callback};
use jsonschema::PatternOptions;
use serde_json::{Value, json};
use std::future::Future;

/// Explicit response to an openaiForm. Only a validated object may be submitted.
pub enum StructuredAnswer {
    /// The complete user-supplied object. Extra properties are rejected at every level.
    Submit(Value),
    /// User declined the request.
    Decline,
    /// Dismiss without answering.
    Cancel,
}

pub(super) type Handler = Callback<McpForm<Value>, StructuredAnswer>;

impl Config {
    /// Handle openaiForm objects and arrays from registered servers. Choose either
    /// this or with_openai_form. Standard forms and tool permissions remain separate.
    pub fn with_structured_form<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(McpForm<Value>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = StructuredAnswer> + Send + 'static,
    {
        self.structured_forms = Some(Box::new(move |req| Box::pin(handler(req))));
        self
    }
}

// Restrict the renderable vocabulary before compiling. No references, arbitrary
// extensions or untyped subdocuments. JSON Schema validates keyword values.
fn prepare(schema: &mut Value, depth: u8, remaining: &mut usize) -> Option<()> {
    *remaining = remaining.checked_sub(1)?;
    let depth = depth.checked_sub(1)?;
    let fields = schema.as_object_mut()?;
    let kind = fields.get("type")?.as_str()?;
    for keyword in fields.keys().map(String::as_str) {
        let valid = match keyword {
            "type" | "title" | "description" | "enum" | "const" | "default" => true,
            "properties"
            | "additionalProperties"
            | "required"
            | "minProperties"
            | "maxProperties" => kind == "object",
            "items" | "minItems" | "maxItems" | "uniqueItems" => kind == "array",
            "minLength" | "maxLength" | "pattern" | "format" => kind == "string",
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf" => {
                matches!(kind, "integer" | "number")
            }
            _ => false,
        };
        if !valid {
            return None;
        }
    }
    match kind {
        "object" => {
            if fields
                .get("additionalProperties")
                .is_some_and(|v| v != false)
            {
                return None;
            }
            fields.insert("additionalProperties".into(), Value::Bool(false));
            let properties = fields.get("properties")?.as_object()?;
            if let Some(required) = fields.get("required") {
                for key in required.as_array()? {
                    if !properties.contains_key(key.as_str()?) {
                        return None;
                    }
                }
            }
            for child in fields.get_mut("properties")?.as_object_mut()?.values_mut() {
                prepare(child, depth, remaining)?;
            }
        }
        "array" => prepare(fields.get_mut("items")?, depth, remaining)?,
        "string" | "number" | "integer" | "boolean" => {}
        _ => return None,
    }
    Some(())
}

pub(super) async fn answer(handler: &Handler, params: &Value) -> Option<Value> {
    let mut request: McpForm<Value> = serde_json::from_value(params.clone()).ok()?;
    let schema = &mut request.requested_schema;
    if request.message.trim().is_empty()
        || schema["type"] != "object"
        || serde_json::to_vec(schema).ok()?.len() > 64 * 1024
    {
        return None;
    }
    let mut remaining = 128;
    prepare(schema, 8, &mut remaining)?;
    let validator = jsonschema::draft202012::options()
        .with_pattern_options(
            PatternOptions::regex()
                .size_limit(1 << 20)
                .dfa_size_limit(1 << 20),
        )
        .should_validate_formats(true)
        .should_ignore_unknown_formats(false)
        .build(schema)
        .ok()?;
    match handler(request).await {
        StructuredAnswer::Submit(value)
            if serde_json::to_vec(&value).ok()?.len() <= 64 * 1024
                && validator.is_valid(&value) =>
        {
            Some(json!({"action":"accept","content":value}))
        }
        StructuredAnswer::Decline => Some(json!({"action":"decline"})),
        _ => None,
    }
}
