use serde_json::Value;
use std::collections::BTreeMap;

const MAX_BYTES: usize = 512;
pub const RECORD: &str = "Record<string, unknown>";

pub fn signature(schema: &Value) -> String {
    if matches!(schema, Value::Null | Value::Bool(true))
        || schema.as_object().is_some_and(|m| m.is_empty())
    {
        return RECORD.into();
    }
    render(schema, 0, 0).unwrap_or_else(|| RECORD.into())
}

fn quote(s: &str) -> Option<String> {
    if s.len() > MAX_BYTES {
        return None;
    }
    Some(
        serde_json::to_string(s)
            .ok()?
            .replace("*/", "*\\u002f")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029"),
    )
}

fn property_name(name: &str) -> Option<String> {
    if name.len() > MAX_BYTES {
        return None;
    }
    if !name.is_empty()
        && name.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_alphabetic() || matches!(b, b'_' | b'$') || (i > 0 && b.is_ascii_digit())
        })
    {
        Some(name.to_owned())
    } else {
        quote(name)
    }
}

fn union(parts: impl Iterator<Item = Option<String>>) -> Option<String> {
    let mut output = String::new();
    for part in parts {
        let part = part?;
        if part == "unknown" {
            return Some(part);
        }
        if !output.is_empty() {
            output.push_str(" | ");
        }
        output.push_str(&part);
        if output.len() > MAX_BYTES {
            return None;
        }
    }
    if output.is_empty() {
        output.push_str("unknown");
    }
    Some(output)
}

fn literal(value: &Value, kind: Option<&str>) -> Option<String> {
    let valid = match kind {
        None => !value.is_array() && !value.is_object(),
        Some("integer") => value.is_i64() || value.is_u64(),
        Some("number") => value.is_number(),
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        Some("null") => value.is_null(),
        _ => false,
    };
    if !valid {
        return Some("unknown".into());
    }
    match value.as_str() {
        Some(s) => quote(s),
        None => Some(value.to_string()),
    }
}

fn object(schema: &Value, depth: usize) -> Option<String> {
    let mut fields = BTreeMap::new();
    if let Some(properties) = schema.get("properties") {
        let Some(properties) = properties.as_object() else {
            return Some("unknown".into());
        };
        for name in properties.keys() {
            fields.insert(name.as_str(), false);
        }
    }
    if let Some(required) = schema.get("required") {
        let Some(names) = required.as_array() else {
            return Some("unknown".into());
        };
        for name in names {
            let Some(name) = name.as_str() else {
                return Some("unknown".into());
            };
            fields.insert(name, true);
        }
    }
    if fields.is_empty() {
        return Some(RECORD.into());
    }
    let mut output = String::from("{ ");
    for (i, (name, required)) in fields.into_iter().enumerate() {
        if i != 0 {
            output.push_str("; ");
        }
        output.push_str(&property_name(name)?);
        if !required {
            output.push('?');
        }
        output.push_str(": ");
        output.push_str(&render(&schema["properties"][name], depth + 1, 0)?);
        if output.len() + 2 > MAX_BYTES {
            return None;
        }
    }
    output.push_str(" }");
    Some(output)
}

// None propagates a size or depth limit to the entire argument. Unknown is local.
fn render(schema: &Value, depth: usize, union_depth: usize) -> Option<String> {
    if depth >= 4 || union_depth >= 4 {
        return None;
    }
    let unknown = || Some("unknown".into());
    let Some(map) = schema.as_object() else {
        return unknown();
    };
    if map.keys().any(|key| {
        !matches!(
            key.as_str(),
            "type"
                | "properties"
                | "required"
                | "additionalProperties"
                | "items"
                | "enum"
                | "const"
                | "oneOf"
                | "anyOf"
                | "minimum"
                | "maximum"
                | "exclusiveMinimum"
                | "exclusiveMaximum"
                | "multipleOf"
                | "minLength"
                | "maxLength"
                | "pattern"
                | "format"
                | "minItems"
                | "maxItems"
                | "uniqueItems"
                | "minProperties"
                | "maxProperties"
                | "contentEncoding"
                | "contentMediaType"
                | "default"
                | "examples"
                | "example"
                | "title"
                | "description"
                | "deprecated"
                | "readOnly"
                | "writeOnly"
                | "$schema"
                | "$id"
        )
    }) {
        return unknown();
    }
    let kind = schema["type"].as_str();
    if (map.contains_key("type") && kind.is_none())
        || map
            .get("additionalProperties")
            .is_some_and(|v| !v.is_boolean())
    {
        return unknown();
    }
    let mut forms = ["enum", "const", "oneOf", "anyOf"]
        .into_iter()
        .filter(|key| map.contains_key(*key));
    let form = forms.next();
    if forms.next().is_some() {
        return unknown();
    }
    let result = match form {
        Some("enum") => {
            let Some(values) = schema["enum"].as_array() else {
                return unknown();
            };
            union(values.iter().map(|value| literal(value, kind)))?
        }
        Some("const") => literal(&schema["const"], kind)?,
        Some(key) => {
            let Some(members) = schema[key].as_array().filter(|members| !members.is_empty()) else {
                return unknown();
            };
            if kind.is_some() || map.contains_key("properties") {
                if kind.is_some_and(|kind| kind != "object")
                    || !members.iter().all(|member| {
                        member.as_object().is_some_and(|m| m.len() == 1)
                            && member["required"]
                                .as_array()
                                .is_some_and(|names| names.iter().all(Value::is_string))
                    })
                {
                    return unknown();
                }
                object(schema, depth)?
            } else if ["items", "required", "additionalProperties"]
                .iter()
                .any(|key| map.contains_key(*key))
            {
                return unknown();
            } else {
                union(
                    members
                        .iter()
                        .map(|member| render(member, depth, union_depth + 1)),
                )?
            }
        }
        None => match kind {
            Some("string") => "string".into(),
            Some("boolean") => "boolean".into(),
            Some("integer" | "number") => "number".into(),
            Some("null") => "null".into(),
            Some("array") => {
                let item = render(&schema["items"], depth + 1, 0)?;
                if item.starts_with('-')
                    || (item.contains(" | ") && schema["items"]["type"] != "array")
                {
                    format!("({item})[]")
                } else {
                    format!("{item}[]")
                }
            }
            Some("object") => object(schema, depth)?,
            None if map.contains_key("properties") || map.contains_key("required") => {
                object(schema, depth)?
            }
            _ => return unknown(),
        },
    };
    (result.len() <= MAX_BYTES).then_some(result)
}
