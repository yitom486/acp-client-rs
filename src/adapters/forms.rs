pub use agent_client_protocol::v1::schema::ElicitationContentValue as Field;
use agent_client_protocol::v1::schema::{ElicitationPropertySchema as Property, ElicitationSchema};

/// Explicit host response to a session form. Never inferred from permission mode.
pub enum FormAnswer {
    /// User-supplied fields. The host must enforce field constraints such as
    /// patterns, enum choices and numeric ranges before submitting.
    Submit(std::collections::BTreeMap<String, Field>),
    /// The user declined the request.
    Decline,
    /// Dismiss without an answer.
    Cancel,
}

pub(super) fn valid(
    schema: &ElicitationSchema,
    fields: &std::collections::BTreeMap<String, Field>,
) -> bool {
    if schema
        .required
        .iter()
        .flatten()
        .any(|key| !fields.contains_key(key))
    {
        return false;
    }
    for (key, value) in fields {
        let Some(property) = schema.properties.get(key) else {
            return false;
        };
        match (property, value) {
            (Property::String(_), Field::String(_))
            | (Property::Integer(_) | Property::Number(_), Field::Integer(_))
            | (Property::Boolean(_), Field::Boolean(_))
            | (Property::Array(_), Field::StringArray(_)) => {}
            (Property::Number(_), Field::Number(n)) if n.is_finite() => {}
            _ => return false,
        }
    }
    true
}
