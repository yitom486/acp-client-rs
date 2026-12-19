pub use agent_client_protocol::v1::schema::ElicitationContentValue as Field;
use agent_client_protocol::v1::schema::{ElicitationPropertySchema as Property, ElicitationSchema};

/// Explicit host response to a session form. Never inferred from permission mode.
pub enum FormAnswer {
    /// User-supplied fields. The host enforces format hints and any business-specific constraints.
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
        if !matches_property(property, value) {
            return false;
        }
    }
    true
}

fn bounded<T: PartialOrd>(value: T, min: Option<T>, max: Option<T>) -> bool {
    min.is_none_or(|low| value >= low) && max.is_none_or(|high| value <= high)
}

fn matches_property(property: &Property, value: &Field) -> bool {
    use agent_client_protocol::v1::schema::MultiSelectItems;
    match (property, value) {
        (Property::String(s), Field::String(text)) => {
            let Ok(len) = u32::try_from(text.chars().count()) else {
                return false;
            };
            bounded(len, s.min_length, s.max_length)
                && s.enum_values
                    .as_ref()
                    .is_none_or(|values| values.contains(text))
                && s.one_of
                    .as_ref()
                    .is_none_or(|options| options.iter().filter(|o| o.value == *text).count() == 1)
                && s.pattern.as_ref().is_none_or(|pattern| {
                    regex::RegexBuilder::new(pattern)
                        .size_limit(1 << 20)
                        .build()
                        .is_ok_and(|re| re.is_match(text))
                })
        }
        (Property::Integer(s), Field::Integer(n)) => bounded(*n, s.minimum, s.maximum),
        (Property::Number(s), Field::Number(n)) => {
            n.is_finite() && bounded(*n, s.minimum, s.maximum)
        }
        (Property::Number(s), Field::Integer(n)) => {
            // Round the floating bounds inward, never the submitted integer.
            let n = i128::from(*n);
            bounded(
                n,
                s.minimum.map(|x| x.ceil() as i128),
                s.maximum.map(|x| x.floor() as i128),
            )
        }
        (Property::Boolean(_), Field::Boolean(_)) => true,
        (Property::Array(s), Field::StringArray(values)) => {
            if !bounded(values.len() as u64, s.min_items, s.max_items) {
                return false;
            }
            match &s.items {
                MultiSelectItems::String(items) => values.iter().all(|v| items.values.contains(v)),
                MultiSelectItems::Titled(items) => values
                    .iter()
                    .all(|v| items.options.iter().any(|o| o.value == *v)),
                _ => false,
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn accepts(property: Value, value: Field) -> bool {
        let schema = serde_json::from_value(
            json!({"type":"object","properties":{"field":property},"required":["field"]}),
        )
        .unwrap();
        valid(&schema, &[("field".to_owned(), value)].into())
    }
    #[test]
    fn constraints_cover_unicode_bounds_and_choices() {
        let p = json!({"type":"string","minLength":2,"maxLength":2,"enum":["日本","中文"]});
        assert!(accepts(p.clone(), "日本".into()));
        assert!(!accepts(p, "英语".into()));
        let p = json!({"type":"string","minLength":2,"maxLength":2});
        assert!(!accepts(p.clone(), "日".into()));
        assert!(!accepts(p, "日本語".into()));
        let p = json!({"type":"string","oneOf":[{"const":"ja","title":"日本語"}]});
        assert!(accepts(p.clone(), "ja".into()));
        assert!(!accepts(p, "日本語".into()));
        assert!(!accepts(
            json!({"type":"string","pattern":"^[a-z]{2}$"}),
            "XX".into()
        ));
        assert!(!accepts(
            json!({"type":"string","pattern":"["}),
            "xx".into()
        ));
    }
    #[test]
    fn numbers_and_multi_select_respect_limits() {
        let p = json!({"type":"integer","minimum":1,"maximum":3});
        assert!(accepts(p.clone(), Field::Integer(3)));
        assert!(!accepts(p, Field::Integer(4)));
        let p = json!({"type":"number","minimum":-1.5,"maximum":1.5});
        assert!(!accepts(p.clone(), Field::Integer(-2)));
        assert!(!accepts(p.clone(), Field::Number(1.51)));
        assert!(accepts(p, Field::Number(-1.5)));
        let p = json!({"type":"array","minItems":1,"maxItems":2,"items":{"type":"string","enum":["a","b","c"]}});
        let list =
            |values: &[&str]| Field::StringArray(values.iter().map(|s| s.to_string()).collect());
        assert!(accepts(p.clone(), list(&["a", "c"])));
        for invalid in [&[][..], &["a", "b", "c"], &["x"]] {
            assert!(!accepts(p.clone(), list(invalid)));
        }
        let p = json!({"type":"array","items":{"anyOf":[{"const":"en","title":"English"}]}});
        assert!(accepts(p.clone(), list(&["en"])));
        assert!(!accepts(p, list(&["English"])));
    }
}
