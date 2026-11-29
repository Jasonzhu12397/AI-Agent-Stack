//! Bounded capability argument validation, ported from
//! `capability_argument_validation.py`.
//!
//! Plugin schemas may use local `$ref`, `oneOf` and `anyOf`, so they cannot be
//! checked by the stricter platform-tool validator.

use serde_json::Value;

pub const ARGUMENTS_INVALID: &str = "CAPABILITY_INVOCATION_FAILED";
pub const SCHEMA_REF_UNSUPPORTED: &str = "CAPABILITY_SCHEMA_REF_UNSUPPORTED";

const MAX_DEPTH: usize = 16;
const MAX_ARRAY_ITEMS: usize = 100;
const MAX_STRING_LENGTH: usize = 65_536;

#[derive(Debug)]
pub struct Violation {
    pub code: &'static str,
    pub message: String,
}

pub fn validate(value: &Value, schema: &Value) -> Result<(), Violation> {
    walk(value, schema, "$", schema, 0)
}

fn fail(message: impl Into<String>) -> Violation {
    Violation {
        code: ARGUMENTS_INVALID,
        message: message.into(),
    }
}

fn resolve_reference(reference: &Value, root: &Value) -> Result<Value, Violation> {
    let Some(reference) = reference.as_str() else {
        return Err(Violation {
            code: SCHEMA_REF_UNSUPPORTED,
            message: "Schema $ref must be a string.".into(),
        });
    };
    let pointer = reference
        .strip_prefix("#/")
        .filter(|pointer| {
            let parts: Vec<&str> = pointer.split('/').collect();
            parts.len() == 2 && matches!(parts[0], "definitions" | "$defs")
        })
        .ok_or_else(|| Violation {
            code: SCHEMA_REF_UNSUPPORTED,
            message: "Only local #/definitions/<name> references are supported.".into(),
        })?;
    let parts: Vec<&str> = pointer.split('/').collect();
    root.get(parts[0])
        .and_then(|definitions| definitions.get(parts[1]))
        .filter(|target| target.is_object())
        .cloned()
        .ok_or_else(|| Violation {
            code: SCHEMA_REF_UNSUPPORTED,
            message: "$ref target could not be resolved in the definitions block.".into(),
        })
}

fn json_equal(left: &Value, right: &Value) -> bool {
    left == right
}

fn walk(
    value: &Value,
    schema: &Value,
    path: &str,
    root: &Value,
    depth: usize,
) -> Result<(), Violation> {
    if depth > MAX_DEPTH {
        return Err(fail("Arguments exceed the maximum nesting depth."));
    }
    let Some(schema_object) = schema.as_object() else {
        return Err(fail(format!("{path} schema is malformed.")));
    };
    if let Some(reference) = schema_object.get("$ref") {
        let resolved = resolve_reference(reference, root)?;
        return walk(value, &resolved, path, root, depth + 1);
    }
    let union = if schema_object.contains_key("oneOf") {
        Some(("oneOf", "oneOf"))
    } else if schema_object.contains_key("anyOf") {
        Some(("anyOf", "anyOf"))
    } else {
        None
    };
    if let Some((key, name)) = union {
        let Some(choices) = schema_object.get(key).and_then(Value::as_array) else {
            return Err(fail(format!("{path} schema is malformed.")));
        };
        if choices.is_empty() {
            return Err(fail(format!("{path} schema is malformed.")));
        }
        let mut matched = 0;
        for choice in choices {
            if walk(value, choice, path, root, depth + 1).is_ok() {
                matched += 1;
            }
        }
        if matched == 0 || (name == "oneOf" && matched != 1) {
            return Err(fail(format!(
                "{path} does not match the allowed schema variant."
            )));
        }
        return Ok(());
    }
    let Some(expected) = schema_object.get("type").and_then(Value::as_str) else {
        return Err(fail(format!("{path} schema is malformed.")));
    };
    let type_matches = match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.as_f64().is_some_and(f64::is_finite),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    };
    if !type_matches {
        return Err(fail(format!("{path} has an invalid value type.")));
    }
    if let Some(allowed) = schema_object.get("enum").and_then(Value::as_array) {
        if !allowed.iter().any(|entry| json_equal(value, entry)) {
            return Err(fail(format!("{path} is not an allowed value.")));
        }
    }
    match expected {
        "object" => {
            let Some(properties) = schema_object.get("properties").and_then(Value::as_object)
            else {
                return Err(fail(format!("{path} declares an invalid properties map.")));
            };
            let required = schema_object
                .get("required")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default();
            let object = value.as_object().unwrap();
            let missing: Vec<&str> = required
                .iter()
                .copied()
                .filter(|key| !object.contains_key(*key))
                .collect();
            if !missing.is_empty() {
                return Err(fail(format!(
                    "Missing required arguments: {}.",
                    missing.join(", ")
                )));
            }
            if schema_object
                .get("additionalProperties")
                .is_some_and(|value| value == &Value::Bool(false))
            {
                let unknown: Vec<&str> = object
                    .keys()
                    .filter(|key| !properties.contains_key(*key))
                    .map(String::as_str)
                    .collect();
                if !unknown.is_empty() {
                    return Err(fail(format!("Unknown arguments: {}.", unknown.join(", "))));
                }
            }
            for (key, item) in object {
                if let Some(child) = properties.get(key) {
                    walk(item, child, &format!("{path}.{key}"), root, depth + 1)?;
                }
            }
        }
        "array" => {
            let minimum = schema_object
                .get("minItems")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let maximum = schema_object
                .get("maxItems")
                .and_then(Value::as_u64)
                .unwrap_or(MAX_ARRAY_ITEMS as u64) as usize;
            let Some(items) = schema_object.get("items").filter(|items| items.is_object()) else {
                return Err(fail(format!("{path} has an invalid array shape.")));
            };
            let array = value.as_array().unwrap();
            if maximum < minimum || array.len() < minimum || array.len() > maximum {
                return Err(fail(format!("{path} has an invalid array shape.")));
            }
            for (index, item) in array.iter().enumerate() {
                walk(item, items, &format!("{path}[{index}]"), root, depth + 1)?;
            }
        }
        "string" => {
            let minimum = schema_object
                .get("minLength")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let maximum = schema_object
                .get("maxLength")
                .and_then(Value::as_u64)
                .unwrap_or(MAX_STRING_LENGTH as u64) as usize;
            let length = value.as_str().unwrap_or("").chars().count();
            if maximum < minimum || length < minimum || length > maximum {
                return Err(fail(format!("{path} has an invalid length.")));
            }
        }
        "integer" | "number" => {
            let number = value.as_f64().unwrap_or(0.0);
            if let Some(minimum) = schema_object.get("minimum").and_then(Value::as_f64) {
                if number < minimum {
                    return Err(fail(format!("{path} is below the minimum.")));
                }
            }
            if let Some(maximum) = schema_object.get("maximum").and_then(Value::as_f64) {
                if number > maximum {
                    return Err(fail(format!("{path} is above the maximum.")));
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
    fn accepts_declared_arguments_and_rejects_unknown_ones() {
        let schema = json!({
            "type": "object",
            "properties": {"city": {"type": "string", "maxLength": 40}},
            "required": ["city"],
            "additionalProperties": false,
        });
        assert!(validate(&json!({"city": "Xi'an"}), &schema).is_ok());
        assert_eq!(
            validate(&json!({"city": "Xi'an", "extra": 1}), &schema)
                .unwrap_err()
                .code,
            ARGUMENTS_INVALID
        );
        assert!(validate(&json!({}), &schema).is_err());
        assert!(validate(&json!({"city": 7}), &schema).is_err());
    }

    #[test]
    fn resolves_local_references_and_rejects_remote_ones() {
        let schema = json!({
            "type": "object",
            "properties": {"point": {"$ref": "#/definitions/point"}},
            "definitions": {
                "point": {
                    "type": "object",
                    "properties": {"lat": {"type": "number"}},
                    "required": ["lat"]
                }
            }
        });
        assert!(validate(&json!({"point": {"lat": 34.2}}), &schema).is_ok());
        assert!(validate(&json!({"point": {}}), &schema).is_err());
        let remote = json!({"$ref": "https://example.com/schema.json"});
        assert_eq!(
            validate(&json!({}), &remote).unwrap_err().code,
            SCHEMA_REF_UNSUPPORTED
        );
    }

    #[test]
    fn enforces_union_variants() {
        let schema = json!({
            "oneOf": [
                {"type": "string"},
                {"type": "integer"}
            ]
        });
        assert!(validate(&json!("ok"), &schema).is_ok());
        assert!(validate(&json!(7), &schema).is_ok());
        assert!(validate(&json!(true), &schema).is_err());
    }
}
