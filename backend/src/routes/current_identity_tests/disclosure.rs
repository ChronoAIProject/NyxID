use std::sync::{Arc, Mutex};

use mongodb::event::{EventHandler, command::CommandEvent};

use super::*;
use crate::{
    models::user_service, test_utils::connect_transaction_test_database_with_command_handler,
};

#[tokio::test]
async fn me_identity_json_has_only_allowlisted_fields() {
    let f = Fixture::new().await;
    let agent = f.key("proxy", false).await;
    f.parent_update(&agent.id, doc! {"allowed_service_ids": ["granted"]})
        .await;
    let path = format!(
        "{IDENTITY}&include=email,profile_config,capabilities,services&user_id={}",
        Uuid::new_v4()
    );
    f.db.collection::<Document>(user_service::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": "ungranted-private-service", "user_id": &f.owner.id, "is_active": true,
        })
        .await
        .unwrap();
    f.send(Method::GET, &path, Credential::Bearer(&agent.full_key))
        .await
        .identity(minimal(
            &f.owner.id,
            &agent.id,
            &["proxy"],
            false,
            &["granted"],
        ));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_grants_do_not_enumerate_owner_inventory() {
    let f = Fixture::new().await;
    for (id, owner, source, active) in [
        (
            "auto-grant",
            f.owner.id.as_str(),
            user_service::AUTO_PROVISION_SOURCE,
            true,
        ),
        (
            "another-owner",
            "other",
            user_service::AUTO_PROVISION_SOURCE,
            true,
        ),
        (
            "disabled",
            f.owner.id.as_str(),
            user_service::AUTO_PROVISION_SOURCE,
            false,
        ),
        ("manual", f.owner.id.as_str(), "manual", true),
    ] {
        f.db.collection::<Document>(user_service::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": id, "user_id": owner, "source": source, "is_active": active,
            })
            .await
            .unwrap();
    }
    let agent = f.key("proxy", false).await;
    f.parent_update(
        &agent.id,
        doc! {
            "allow_auto_connected_services": true, "allowed_service_ids": ["saved-grant"],
            "allowed_platform_service_ids": ["auto-grant"],
        },
    )
    .await;
    f.get(&agent.full_key).await.identity(minimal(
        &f.owner.id,
        &agent.id,
        &["proxy"],
        false,
        &["auto-grant", "saved-grant"],
    ));
    f.parent_update(&agent.id, doc! {"allow_all_services": true})
        .await;
    f.get(&agent.full_key)
        .await
        .identity(minimal(&f.owner.id, &agent.id, &["proxy"], true, &[]));
    f.db.drop().await.unwrap();
}

#[derive(Default)]
struct Writes {
    active: bool,
    commands: Vec<(String, String)>,
}

#[tokio::test]
async fn me_identity_has_no_new_account_or_grant_writes() {
    let writes = Arc::new(Mutex::new(Writes::default()));
    let capture = writes.clone();
    let db = connect_transaction_test_database_with_command_handler(
        "current_identity_writes",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && matches!(
                    event.command_name.as_str(),
                    "insert" | "update" | "delete" | "findAndModify"
                )
            {
                let mut writes = capture.lock().unwrap();
                if writes.active {
                    let coll = event
                        .command
                        .get_str(&event.command_name)
                        .unwrap()
                        .to_owned();
                    writes.commands.push((event.command_name, coll));
                }
            }
        }),
    )
    .await;
    let f = Fixture::with_db(db).await;
    let agent = f.key("proxy", false).await;
    let (id, child) = f.child(&agent.id).await;
    writes.lock().unwrap().active = true;
    f.get(&child)
        .await
        .identity(minimal(&f.owner.id, &agent.id, &["proxy"], false, &[]));
    {
        let mut observed = writes.lock().unwrap();
        observed.active = false;
        assert_eq!(
            observed.commands,
            [
                ("update".into(), api_key::COLLECTION_NAME.into()),
                ("update".into(), api_key_credential::COLLECTION_NAME.into()),
            ]
        );
    }
    let parent = f
        .parent_rows()
        .find_one(doc! {"_id": &agent.id})
        .await
        .unwrap()
        .unwrap();
    let child = f
        .child_rows()
        .find_one(doc! {"_id": id})
        .await
        .unwrap()
        .unwrap();
    assert!(parent.get_datetime("last_used_at").is_ok());
    assert!(child.get_datetime("last_used_at").is_ok());
    f.db.drop().await.unwrap();
}

#[test]
fn me_identity_openapi_describes_both_response_shapes() {
    use utoipa::OpenApi;
    let document = serde_json::to_value(crate::api_docs::ApiDoc::openapi()).unwrap();
    let view = document["paths"][ME]["get"]["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|parameter| parameter["name"] == "view")
        .unwrap();
    assert_eq!(view["in"], "query");
    assert_eq!(view["required"], false);
    let response = &document["paths"][ME]["get"]["responses"]["200"];
    assert_eq!(
        response["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/CurrentIdentityResponse"
    );
    let schemas = &document["components"]["schemas"];
    assert_eq!(
        schemas["CurrentIdentityResponse"]["oneOf"],
        json!([
            {"$ref": "#/components/schemas/UserProfileResponse"},
            {"$ref": "#/components/schemas/AgentKeyIdentityResponse"}
        ])
    );
    assert!(
        schemas["CurrentIdentityResponse"]
            .get("discriminator")
            .is_none()
    );
    let key = &schemas["AgentKeyIdentityResponse"];
    assert_eq!(key["additionalProperties"], false);
    let required = key["required"].as_array().unwrap();
    assert_eq!(required.len(), 7);
    let fields = minimal("", "", &[], false, &[]);
    for field in fields.as_object().unwrap().keys() {
        assert!(required.contains(&json!(field)), "required field {field}");
        assert!(key["properties"][field].is_object());
    }
    assert_eq!(
        schemas["AgentKeyCredentialType"]["enum"],
        json!(["agent_key"])
    );
    assert_eq!(schemas["IdentityStatus"]["enum"], json!(["active"]));
    assert_eq!(
        schemas["UserProfileResponse"]["properties"]["profile_config"]["$ref"],
        "#/components/schemas/ProfileConfigResponse"
    );
    assert!(schemas["UserProfileResponse"]["properties"]["email"].is_object());
}
