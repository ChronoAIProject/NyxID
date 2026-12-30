use super::*;
use guild_client::contract::{
    org::{CreateDepartment, UpdateDepartment},
    runtime::{CreateRuntime, RotateSecret},
};
use std::collections::BTreeSet;

fn properties<T: schemars::JsonSchema>() -> Value {
    let mut generator = schemars::generate::SchemaSettings::default()
        .with(|settings| settings.inline_subschemas = true)
        .into_generator();
    let mut schema: Value = generator.subschema_for::<T>().into();
    schema["properties"].take()
}

fn department() -> Value {
    json!({"operation":"createDepartment","workspace_id":WS,"body":{
        "name":"private-name","routing":"open",
        "leader":{"type":"agent","id":"agt_00000000000000000000000000"}
    }})
}

impl Case {
    async fn refusal(&self, request: Value, field: &str, reason: &str) -> Value {
        let reply = self
            .reject(json!([request]), &format!("requests[0].body.{field}"))
            .await;
        let text = reply.to_string();
        assert!(!text.contains("private-") && !text.contains("00000000000000000000000000"));
        assert_eq!(reply["problems"][0]["reason"], reason);
        reply["problems"][0]["expected"].clone()
    }
}

fn tags(schema: &Value) -> Value {
    let variants = schema["oneOf"].as_array().unwrap();
    json!(
        variants
            .iter()
            .map(|v| v["properties"]["type"]["const"].as_str().unwrap())
            .collect::<Vec<_>>()
    )
}

fn variant<'a>(schema: &'a Value, tag: &str) -> &'a Value {
    schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["properties"]["type"]["const"] == tag)
        .unwrap()
}

fn check_fields(expected: &Value, variants: &[Value]) {
    let allowed: BTreeSet<_> = variants
        .iter()
        .flat_map(|v| v["properties"].as_object().unwrap().keys().cloned())
        .collect();
    let actual: BTreeSet<String> =
        serde_json::from_value(expected["allowed_fields"].clone()).unwrap();
    assert_eq!(actual, allowed);
}

fn check_missing(expected: &Value, schema: &Value) {
    check_fields(expected, schema["oneOf"].as_array().unwrap());
    assert_eq!(expected["properties"]["type"]["enum"], tags(schema));
}

#[tokio::test]
async fn wrong_leader_type() {
    let c = Case::new().await;
    for (mut request, spec) in [
        (department(), properties::<CreateDepartment>()),
        (update(), properties::<UpdateDepartment>()),
    ] {
        request["body"]["leader"] = json!({"type":"member","id":"mem_00000000000000000000000000"});
        let expected = c.refusal(request, "leader.type", "invalid_value").await;
        assert_eq!(expected["enum"], tags(&spec["leader"]));
    }
}

#[tokio::test]
async fn missing_leader() {
    let mut request = department();
    request["body"].as_object_mut().unwrap().remove("leader");
    let expected = Case::new()
        .await
        .refusal(request, "leader", "missing_field")
        .await;
    let leader = &properties::<CreateDepartment>()["leader"];
    assert_eq!(expected["required"], leader["oneOf"][0]["required"]);
    check_missing(&expected, leader);
}

#[tokio::test]
async fn missing_delivery() {
    let mut request = create();
    request["body"].as_object_mut().unwrap().remove("delivery");
    let expected = Case::new()
        .await
        .refusal(request, "delivery", "missing_field")
        .await;
    check_missing(&expected, &properties::<CreateRuntime>()["delivery"]);
}

#[tokio::test]
async fn unknown_state() {
    let mut request = update();
    request["body"]["state"] = json!("private-state");
    let expected = Case::new()
        .await
        .refusal(request, "state", "invalid_value")
        .await;
    let choices = &properties::<UpdateDepartment>()["state"]["oneOf"];
    assert_eq!(choices.as_array().unwrap().len(), 2);
    assert_eq!(expected["type"], "string");
    assert_eq!(
        expected["enum"],
        json!([choices[0]["enum"][0], choices[1]["const"]])
    );
}

#[tokio::test]
async fn wrong_member_type() {
    let mut request = update();
    request["body"]["members"] =
        json!([{"type":"private-type","id":"mem_00000000000000000000000000"}]);
    let expected = Case::new()
        .await
        .refusal(request, "members[0].type", "invalid_value")
        .await;
    assert_eq!(
        expected["enum"],
        tags(&properties::<UpdateDepartment>()["members"]["items"])
    );
}

#[tokio::test]
async fn extra_member_field() {
    let mut request = update();
    request["body"]["members"] = json!([{"type":"member","id":"mem_00000000000000000000000000","private-key":"private-value"}]);
    let expected = Case::new()
        .await
        .refusal(request, "members[0]", "unknown_field")
        .await;
    let props = properties::<UpdateDepartment>();
    let member = variant(&props["members"]["items"], "member");
    check_fields(&expected, std::slice::from_ref(member));
}

#[tokio::test]
async fn wrong_id_in_a_mixed_roster() {
    let mut request = department();
    request["body"]["members"] = json!([
        {"type":"agent","id":"agt_00000000000000000000000001"},
        {"type":"member","id":"private-id"}
    ]);
    let expected = Case::new()
        .await
        .refusal(request, "members[1].id", "invalid_value")
        .await;
    let props = properties::<CreateDepartment>();
    let member = variant(&props["members"]["items"], "member");
    assert_eq!(expected["pattern"], member["properties"]["id"]["pattern"]);
}

#[tokio::test]
async fn null_principal() {
    let mut request = create();
    request["body"]["principal"] = Value::Null;
    let expected = Case::new()
        .await
        .refusal(request, "principal", "invalid_value")
        .await;
    assert_eq!(
        expected["type"],
        properties::<CreateRuntime>()["principal"]["type"][0]
    );
}

#[tokio::test]
async fn null_max_batch() {
    let mut request = create();
    request["body"]["delivery"]["max_batch"] = Value::Null;
    let expected = Case::new()
        .await
        .refusal(request, "delivery.max_batch", "invalid_value")
        .await;
    let delivery = &properties::<CreateRuntime>()["delivery"];
    assert_eq!(
        expected["type"],
        variant(delivery, "push")["properties"]["max_batch"]["type"][0]
    );
}

#[tokio::test]
async fn null_max_concurrent_runs() {
    let mut request = department();
    request["body"]["max_concurrent_runs"] = Value::Null;
    let expected = Case::new()
        .await
        .refusal(request, "max_concurrent_runs", "invalid_value")
        .await;
    assert_eq!(
        expected["type"],
        properties::<CreateDepartment>()["max_concurrent_runs"]["type"][0]
    );
}

#[tokio::test]
async fn null_department_limit() {
    let c = Case::new().await;
    let limits = &properties::<CreateDepartment>()["limits"]["properties"];
    for (key, limit) in limits.as_object().unwrap() {
        let mut request = department();
        request["body"]["limits"] = json!({(key): null});
        let expected = c
            .refusal(request, &format!("limits.{key}"), "invalid_value")
            .await;
        assert_eq!(expected["type"], limit["type"][0]);
    }
}

#[tokio::test]
async fn null_overlap_does_not_hide_an_unknown_field() {
    let c = Case::new().await;
    let mut request = json!({"operation":"rotateRuntimeSecret","runtime_id":RT,
        "body":{"overlap_seconds":null,"private-key":"private-value"}});
    let reply = c.reject(json!([request]), "requests[0].body").await;
    assert!(!reply.to_string().contains("private-"));
    let problem = &reply["problems"][0];
    assert_eq!(problem["reason"], "unknown_field");
    check_fields(
        &problem["expected"],
        &[schemars::schema_for!(RotateSecret).into()],
    );

    request["body"] = json!({"overlap_seconds":null});
    c.start(json!([request])).await;
}

#[tokio::test]
async fn null_department_extension() {
    let mut request = department();
    request["body"]["extensions"] = json!({"example.org/private-key":null});
    let expected = Case::new()
        .await
        .refusal(request, "extensions", "invalid_value")
        .await;
    assert_eq!(
        expected["type"],
        properties::<CreateDepartment>()["extensions"]["type"]
    );
}

#[tokio::test]
async fn clearing_a_limit_does_not_hide_an_unknown_field() {
    let c = Case::new().await;
    let mut request = update();
    request["body"]["limits"] = json!({"max_depth":null,"private-key":"private-value"});
    let expected = c.refusal(request, "limits", "unknown_field").await;
    let properties = properties::<UpdateDepartment>();
    check_fields(&expected, std::slice::from_ref(&properties["limits"]));
}
