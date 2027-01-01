use super::mcp_service::McpToolEndpoint;
use crate::models::service_endpoint::OperationResponseContract;
use nyxid_programs::signatures::ResultType;
pub(crate) use nyxid_programs::signatures::signature;
use serde_json::Value;

/// A stored row can share just its name or route with a catalog operation.
pub(super) fn catalog_result_type(spec: &Value, endpoint: &McpToolEndpoint) -> Option<ResultType> {
    let operation = &spec["paths"][&endpoint.path][endpoint.method.to_ascii_lowercase()];
    if super::openapi_parser::sanitize_name(operation["operationId"].as_str()?) != endpoint.name {
        return None;
    }
    result_type(spec, operation, &endpoint.response)
}

/// Use only an unambiguous success type from the document already in memory.
/// Do not follow references, infer fields from examples or expose binary bodies.
pub(super) fn result_type(
    spec: &Value,
    operation: &Value,
    contract: &OperationResponseContract,
) -> Option<ResultType> {
    use super::content_type::{is_binary_content_type, is_text_content_type, schema_is_binary};

    if contract.binary_artifact == Some(true) {
        return None;
    }
    // A stored contract may predate the current document. Check both.
    let text = |kind: &str| is_text_content_type(kind) && !is_binary_content_type(kind);

    let mut result = None;
    let mut accept = |schema: &Value| {
        if schema_is_binary(Some(schema)) {
            return None;
        }
        let next = ResultType::new(schema)?;
        if result.as_ref().is_some_and(|prior| prior != &next) {
            return None;
        }
        result = Some(next);
        Some(())
    };
    for response in super::openapi_parser::success_responses(operation) {
        if spec.get("openapi").is_some() {
            let content = response
                .get("content")?
                .as_object()
                .filter(|c| !c.is_empty())?;
            for (kind, media) in content {
                if !text(kind) {
                    return None;
                }
                accept(media.get("schema")?)?;
            }
        } else {
            if let Some(kinds) = operation.get("produces").or_else(|| spec.get("produces"))
                && !kinds
                    .as_array()?
                    .iter()
                    .all(|v| v.as_str().is_some_and(text))
            {
                return None;
            }
            accept(response.get("schema")?)?;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyxid_programs::signatures::RECORD;
    use serde_json::json;

    #[test]
    fn response_display_uses_success_schemas_only() {
        let api = json!({"openapi":"3.1.0"});
        let ok = json!({"content":{"application/problem+json":{"schema":{
            "type":"object","required":["data"],"properties":{"data":{"type":"object","properties":{"id":{"type":"integer"}}}}
        }}}});
        let other = json!({"content":{"application/json":{"schema":{"type":"string"}}}});
        let contract = OperationResponseContract::default();
        let success = json!({"responses":{"201":ok,"400":other}});
        let typed = result_type(&api, &success, &contract).unwrap();
        let binary = OperationResponseContract {
            binary_artifact: Some(true),
            ..Default::default()
        };
        assert_eq!(result_type(&api, &success, &binary), None);
        assert_eq!(typed.as_str(), "{ data: { id?: number } }");
        for responses in [
            json!({"400":ok}),
            json!({"200":ok,"201":other}),
            json!({"200":ok,"204":{}}),
            json!({"200":{"content":{"image/png":{"schema":{"type":"string","format":"binary"}}}}}),
            json!({"200":{"description":"A string"}}),
        ] {
            assert!(result_type(&api, &json!({"responses":responses}), &contract).is_none());
        }
        let swagger = json!({"swagger":"2.0","produces":["application/json"]});
        let op = json!({"responses":{"default":{"schema":{"type":"boolean"}}}});
        assert_eq!(
            result_type(&swagger, &op, &contract).unwrap().as_str(),
            "boolean"
        );
        for spec in [
            json!({"openapi":"3.1.0","paths":{"/file":{"get":{"responses":{"200":{"content":{
                "image/svg+xml":{"schema":{"type":"string"}}
            }}}}}}}),
            json!({"swagger":"2.0","produces":["image/svg+xml"],"paths":{"/file":{"get":{
                "responses":{"200":{"schema":{"type":"string"}}}
            }}}}),
        ] {
            let parsed = crate::services::openapi_parser::parse_openapi_spec_value(&spec).unwrap();
            assert_eq!(parsed[0].response.binary_artifact, Some(true));
            let operation = &spec["paths"]["/file"]["get"];
            assert_eq!(result_type(&spec, operation, &parsed[0].response), None);
            assert_eq!(result_type(&spec, operation, &contract), None);
        }
    }

    #[test]
    fn catalog_result_requires_the_same_operation() {
        let spec = json!({"openapi":"3.1.0","paths":{"/files":{"get":{
            "operationId":"list_files",
            "responses":{"200":{"content":{"application/json":{"schema":{"type":"string"}}}}}
        }}}});
        for (name, method, path, expected) in [
            ("list_files", "GET", "/files", Some("string")),
            ("other", "GET", "/files", None),
            ("list_files", "POST", "/files", None),
            ("list_files", "GET", "/other", None),
        ] {
            let endpoint = McpToolEndpoint {
                name: name.into(),
                method: method.into(),
                path: path.into(),
                ..Default::default()
            };
            assert_eq!(
                catalog_result_type(&spec, &endpoint)
                    .as_ref()
                    .map(ResultType::as_str),
                expected
            );
        }
    }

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
            schema = json!({"type":"object","properties":{"x":schema}});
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
    fn required_alternatives_keep_every_key_they_name() {
        for keyword in ["oneOf", "anyOf"] {
            for (choices, expected) in [
                (
                    json!([{"required":["a"]},{"required":["b"]}]),
                    "{ a?: string; b?: unknown }",
                ),
                (json!([{"required":["b"]}]), "{ a?: string; b: unknown }"),
                (
                    json!([{"required":["b","b"]},{"required":["a"]}]),
                    "{ a?: string; b?: unknown }",
                ),
                (
                    json!([{"required":["a","b"]},{"required":["a","c"]}]),
                    "{ a: string; b?: unknown; c?: unknown }",
                ),
                (
                    json!([{"required":["a"],"not":{"required":["b"]}},{"required":["b"],"not":{"required":["a"]}}]),
                    "{ a?: string; b?: unknown }",
                ),
                (
                    json!([{"required":["a"]},{"not":{"required":["a"]}}]),
                    "{ a?: string }",
                ),
                (json!([{"required":["a"],"not":{"const":1}}]), "unknown"),
                (json!([{"required":["a"],"not":{}}]), "unknown"),
                (json!([{"required":["a",1]}]), "unknown"),
                (json!([{"required":["a"]},{}]), "unknown"),
            ] {
                let schema =
                    json!({"type":"object","properties":{"a":{"type":"string"}},keyword:choices});
                assert_eq!(signature(&schema), expected, "{schema}");
            }
        }
    }

    #[test]
    fn only_the_argument_itself_is_an_object_without_saying_so() {
        for part in [
            json!({"required":["id"]}),
            json!({"properties":{"a":{"type":"string"}}}),
            json!({"properties":{"a":{"type":"string"}},"oneOf":[{"required":["a"]}]}),
        ] {
            assert_eq!(
                signature(&json!({"type":"object","properties":{"p":part}})),
                "{ p?: unknown }",
                "{part}"
            );
        }
        assert_eq!(signature(&json!({"required":["id"]})), "{ id: unknown }");
        assert_eq!(
            signature(&json!({"anyOf":[{"required":["id"]},{"type":"string"}]})),
            "unknown"
        );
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
