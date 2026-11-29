//! JSON-schema validation for model tool calls, ported from `llm_tools`.
//!
//! A model can invent fields the handler never expects, so a call is rejected
//! before execution instead of being coerced into a platform action.

use serde_json::Value;

const MAX_DEPTH: usize = 32;
const MAX_CHECKS: usize = 4096;

pub fn validate(value: &Value, schema: &Value) -> Result<(), String> {
    let mut checks = 0usize;
    walk(value, schema, "$", 0, &mut checks)
}

fn walk(
    value: &Value,
    schema: &Value,
    path: &str,
    depth: usize,
    checks: &mut usize,
) -> Result<(), String> {
    *checks += 1;
    if *checks > MAX_CHECKS || depth > MAX_DEPTH {
        return Err("Tool arguments exceed validation limits.".into());
    }
    let Some(schema) = schema.as_object() else {
        return Err("Tool input schema is malformed.".into());
    };
    let expected = schema.get("type").and_then(Value::as_str).unwrap_or("");
    let matches = match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.as_f64().is_some_and(|number| number.is_finite()),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => return Err("Tool input schema is malformed.".into()),
    };
    if !matches {
        return Err(format!("Invalid value for tool argument at {path}."));
    }
    if let Some(choices) = schema.get("enum").and_then(Value::as_array) {
        if !choices.contains(value) {
            return Err(format!("Value is not allowed for tool argument at {path}."));
        }
    }
    match expected {
        "object" => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let required = schema.get("required").and_then(Value::as_array);
            let required_empty = Vec::new();
            let closed = schema
                .get("additionalProperties")
                .map(|value| value == &Value::Bool(false))
                .unwrap_or(true);
            let (Some(properties), required) = (properties, required.unwrap_or(&required_empty))
            else {
                return Err("Tool object schema must be closed and valid.".into());
            };
            if !closed {
                return Err("Tool object schema must be closed and valid.".into());
            }
            let object = value.as_object().unwrap();
            for key in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(key) {
                    return Err(format!(
                        "Tool arguments contain missing or unknown fields at {path}."
                    ));
                }
            }
            for key in object.keys() {
                if !properties.contains_key(key) {
                    return Err(format!(
                        "Tool arguments contain missing or unknown fields at {path}."
                    ));
                }
            }
            for (key, item) in object {
                walk(
                    item,
                    &properties[key],
                    &format!("{path}.{key}"),
                    depth + 1,
                    checks,
                )?;
            }
        }
        "array" => {
            let array = value.as_array().unwrap();
            let minimum = schema.get("minItems").and_then(Value::as_u64).unwrap_or(0) as usize;
            let maximum = schema
                .get("maxItems")
                .and_then(Value::as_u64)
                .unwrap_or(100) as usize;
            if maximum < minimum || array.len() < minimum || array.len() > maximum {
                return Err(format!("Invalid array arguments at {path}."));
            }
            let Some(items) = schema.get("items") else {
                return Err(format!("Invalid array arguments at {path}."));
            };
            for (index, item) in array.iter().enumerate() {
                walk(item, items, &format!("{path}[{index}]"), depth + 1, checks)?;
            }
        }
        "integer" | "number" => {
            let number = value.as_f64().unwrap_or(0.0);
            if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64) {
                if number < minimum {
                    return Err(format!("Value is below the minimum at {path}."));
                }
            }
            if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64) {
                if number > maximum {
                    return Err(format!("Value is above the maximum at {path}."));
                }
            }
        }
        "string" => {
            let text = value.as_str().unwrap_or("");
            if let Some(minimum) = schema.get("minLength").and_then(Value::as_u64) {
                if (text.chars().count() as u64) < minimum {
                    return Err(format!("String is too short at {path}."));
                }
            }
            if let Some(maximum) = schema.get("maxLength").and_then(Value::as_u64) {
                if (text.chars().count() as u64) > maximum {
                    return Err(format!("String is too long at {path}."));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_unknown_and_missing_fields() {
        let schema = json!({
            "type": "object",
            "required": ["node_id"],
            "properties": {"node_id": {"type": "string"}},
            "additionalProperties": false,
        });
        assert!(validate(&json!({"node_id": "n"}), &schema).is_ok());
        assert!(validate(&json!({"node_id": "n", "extra": 1}), &schema).is_err());
        assert!(validate(&json!({}), &schema).is_err());
        assert!(validate(&json!({"node_id": 7}), &schema).is_err());
    }

    #[test]
    fn enforces_ranges_and_enums() {
        let schema = json!({"type": "integer", "minimum": 1, "maximum": 50});
        assert!(validate(&json!(20), &schema).is_ok());
        assert!(validate(&json!(99), &schema).is_err());
        let enum_schema = json!({"type": "string", "enum": ["dev", "staging"]});
        assert!(validate(&json!("dev"), &enum_schema).is_ok());
        assert!(validate(&json!("production"), &enum_schema).is_err());
    }
}
