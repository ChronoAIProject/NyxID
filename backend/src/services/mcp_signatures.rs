use serde_json::Value;
use std::collections::BTreeMap;

const MAX_BYTES: usize = 512;
const RECORD: &str = "Record<string, unknown>";

pub(crate) fn signature(schema: &Value) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_sort_by_utf8_bytes_regardless_of_required() {
        let schema = json!({"type":"object","properties":{
            "state":{"enum":["open","closed","all"]},"repo":{"type":"string"},
            "owner":{"type":"string"},"per_page":{"type":"integer"}
        },"required":["repo","owner"]});
        assert_eq!(
            signature(&schema),
            r#"{ owner: string; per_page?: number; repo: string; state?: "open" | "closed" | "all" }"#
        );
    }

    #[test]
    fn primitive_types() {
        for (kind, expected) in [
            ("string", "string"),
            ("number", "number"),
            ("integer", "number"),
            ("boolean", "boolean"),
            ("null", "null"),
        ] {
            assert_eq!(signature(&json!({"type":kind})), expected);
        }
    }

    #[test]
    fn literal_values_and_enums() {
        assert_eq!(
            signature(&json!({"enum":[true,null,-1,"x"]})),
            r#"true | null | -1 | "x""#
        );
        assert_eq!(signature(&json!({"const":"fixed"})), r#""fixed""#);
        assert_eq!(signature(&json!({"const":null})), "null");
    }

    #[test]
    fn enums_keep_every_literal() {
        let schema = json!({"enum":["a","b","c","d","e","f","g","h","i"]});
        assert_eq!(
            signature(&schema),
            r#""a" | "b" | "c" | "d" | "e" | "f" | "g" | "h" | "i""#
        );
    }

    #[test]
    fn arrays_preserve_union_precedence() {
        assert_eq!(
            signature(&json!({"type":"array","items":{"type":"integer"}})),
            "number[]"
        );
        assert_eq!(
            signature(&json!({"type":"array","items":{"enum":[true,false]}})),
            "(true | false)[]"
        );
    }

    #[test]
    fn depth_four_replaces_the_whole_argument() {
        let mut schema = json!({"type":"string"});
        for _ in 0..4 {
            schema = json!({"properties":{"x":schema}});
        }
        assert_eq!(signature(&schema), RECORD);
    }

    #[test]
    fn unions_render_every_member_or_become_unknown() {
        for keyword in ["anyOf", "oneOf"] {
            assert_eq!(
                signature(&json!({keyword:[{"type":"null"},{"type":"string"}]})),
                "null | string"
            );
            assert_eq!(
                signature(&json!({keyword:vec![json!({"type":"number"});6]})),
                "number | number | number | number | number | number"
            );
            assert_eq!(
                signature(&json!({keyword:[{"type":"null"},{"$ref":"#/unknown"}]})),
                "unknown"
            );
        }
    }

    #[test]
    fn empty_schemas_are_argument_records() {
        for value in [
            json!(null),
            json!({}),
            json!({"type":"object","properties":{}}),
        ] {
            assert_eq!(signature(&value), "Record<string, unknown>");
        }
    }

    #[test]
    fn property_names_are_identifiers_or_quoted_strings() {
        let schema = json!({"properties":{"x-y":{"type":"number"},"0":{"type":"boolean"},"$a_1":{"type":"string"}}});
        assert_eq!(
            signature(&schema),
            r#"{ $a_1?: string; "0"?: boolean; "x-y"?: number }"#
        );
    }

    #[test]
    fn long_arguments_never_drop_required_keys() {
        let properties = (0..100)
            .map(|n| (format!("field{n:02}"), json!({"type":"string"})))
            .collect::<serde_json::Map<_, _>>();
        let output = signature(&json!({"properties":properties,"required":["field99"]}));
        assert_eq!(output, RECORD);
    }

    #[test]
    fn unsupported_or_malformed_schemas_are_unknown() {
        for schema in [
            json!({"type":"string","$ref":"#/a"}),
            json!({"allOf":[],"type":"object"}),
            json!({"patternProperties":{},"properties":{}}),
            json!({"type":"object","additionalProperties":{"type":"number"}}),
            json!({"type":"string","not":{"const":"x"}}),
            json!({"type":["string","null"]}),
            json!({"const":{}}),
            json!({"oneOf":[]}),
            json!({"enum":[]}),
            json!({"type":"invalid"}),
            json!({"required":[1],"properties":{}}),
            json!(false),
        ] {
            assert_eq!(signature(&schema), "unknown", "{schema}");
        }
    }

    #[test]
    fn hostile_schema_cannot_close_a_literal_or_exhaust_recursion() {
        let text = "\"; }\n*/\u{2028}";
        let schema = json!({"properties":{text:{"enum":[text]}}});
        assert_eq!(
            signature(&schema),
            r#"{ "\"; }\n*\u002f\u2028"?: "\"; }\n*\u002f\u2028" }"#
        );
        let mut deep = json!({"type":"number"});
        for _ in 0..50 {
            deep = json!({"type":"array","items":deep});
        }
        let schema = json!({"properties":{"a":deep,"b":{"enum":["長".repeat(50000)]}}});
        let output = signature(&schema);
        assert_eq!(output, RECORD);
    }

    #[test]
    fn required_keys_without_properties_are_still_required() {
        assert_eq!(
            signature(
                &json!({"type":"object","properties":{"a":{"type":"boolean"}},"required":["z"]})
            ),
            "{ a?: boolean; z: unknown }"
        );
        assert_eq!(
            signature(&json!({"type":"object","required":["id"]})),
            "{ id: unknown }"
        );
    }

    #[test]
    fn unconstrained_values_accept_scalars_below_the_argument() {
        for empty in [json!({}), json!(true)] {
            assert_eq!(signature(&empty), RECORD);
            let schema = json!({"properties":{"values":{"type":"array","items":empty},"x":empty}});
            assert_eq!(signature(&schema), "{ values?: unknown[]; x?: unknown }");
        }
    }

    #[test]
    fn history_and_guest_append_keep_constrained_types() {
        let history = crate::services::assistant_nyxagent::conversation_history_definition();
        assert_eq!(
            signature(&history.input_schema),
            "{ before_seq?: number; limit?: number; offset?: number }"
        );
        let append = json!({
            "type":"object", "additionalProperties":false,
            "properties":{
                "majorDimension":{"type":"string","enum":["ROWS"]},
                "values":{"type":"array","minItems":1,"maxItems":1,"items":{
                    "type":"array","minItems":1,"maxItems":10,
                    "items":{"anyOf":[{"type":"string"},{"type":"number"},{"type":"boolean"}]}
                }}
            }, "required":["values"]
        });
        assert_eq!(
            signature(&append),
            r#"{ majorDimension?: "ROWS"; values: (string | number | boolean)[][] }"#
        );
        for keyword in [
            "minLength",
            "maxLength",
            "pattern",
            "format",
            "contentEncoding",
            "contentMediaType",
            "readOnly",
            "writeOnly",
            "title",
            "description",
            "deprecated",
            "examples",
            "default",
            "exclusiveMinimum",
            "exclusiveMaximum",
            "multipleOf",
            "uniqueItems",
            "minProperties",
            "maxProperties",
        ] {
            assert_eq!(
                signature(&json!({"type":"string",keyword:true})),
                "string",
                "{keyword}"
            );
        }
    }

    #[test]
    fn upload_and_message_required_alternatives_preserve_properties() {
        for keyword in ["oneOf", "anyOf"] {
            let mut schema = json!({"type":"object","properties":{
                "attachment_id":{"type":"string","format":"uuid"},
                "body":{"type":"string","contentEncoding":"base64"}
            },keyword:[{"required":["attachment_id"]},{"required":["body"]}]});
            assert_eq!(
                signature(&schema),
                "{ attachment_id?: string; body?: string }"
            );
            schema[keyword][0]["type"] = json!("string");
            assert_eq!(signature(&schema), "unknown");
        }
    }

    #[test]
    fn limits_apply_to_whole_arguments_in_bytes() {
        let schema = |n| json!({"properties":{"a":{"enum":["長".repeat(166) + &"x".repeat(n)]}},"required":["a"]});
        assert_eq!(signature(&schema(4)).len(), 511);
        assert_eq!(signature(&schema(5)).len(), 512);
        assert_eq!(signature(&schema(6)), RECORD);
        let huge = json!({"properties":{"a":{"enum":vec!["choice";100]},"b":{"type":"integer"}},"required":["b"]});
        assert_eq!(signature(&huge), RECORD);
    }
}
