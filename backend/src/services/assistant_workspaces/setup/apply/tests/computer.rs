use super::*;
use crate::services::assistant_workspaces::operations;

pub(super) fn enable(f: &mut fixtures::Fixture) {
    Arc::get_mut(f.state.guild.as_mut().unwrap())
        .unwrap()
        .runner_client_id = Some("test-runner".into());
}

async fn read(f: &fixtures::Fixture, person: Person, args: Value) -> Result<Value> {
    Box::pin(operations::read(
        &f.state,
        person,
        serde_json::from_value(args).unwrap(),
    ))
    .await
}

pub(super) async fn settings(f: &fixtures::Fixture, person: Person, id: &Value) -> Result<Value> {
    read(
        f,
        person,
        json!({"view":"computer","workspace":WS,"agent":id}),
    )
    .await
}

async fn add(f: &fixtures::Fixture, person: Person, key: Uuid, mut action: Value) -> Result<Value> {
    action["kind"] = json!("add_computer");
    let body =
        json!({"workspace":action["proposal"].is_null().then_some(WS),"key":key,"action":action});
    Box::pin(operations::change(
        &f.state,
        person,
        serde_json::from_value(body).unwrap(),
    ))
    .await
}

async fn ready() -> (fixtures::Fixture, Person, MockServer, Arc<Mutex<Receiver>>) {
    let (mut f, person) = fixture().await;
    let (server, records) = serve(&mut f).await;
    enable(&mut f);
    records.lock().unwrap().place = json!({"id":WS,"name":"Studio","revision":3,"state":"active",
        "role":"owner","entered":true,"owner":{"type":"person","id":person.user},"spend_unit":"credit"});
    (f, person, server, records)
}

#[tokio::test]
async fn computer_registration_reuses_private_stream_and_preserves_external_id_and_access() {
    let (f, person, _server, records) = ready().await;
    let request = Uuid::new_v4();
    let first = add(&f, person, request, json!({"name":"Studio"}))
        .await
        .unwrap();
    assert_eq!(
        first,
        add(&f, person, request, json!({"name":"Studio"}))
            .await
            .unwrap()
    );
    let next = add(&f, person, Uuid::new_v4(), json!({"name":"Second"}))
        .await
        .unwrap();
    assert_ne!(next["id"], first["id"]);
    let overview = read(&f, person, json!({"view":"workspace","workspace":WS}))
        .await
        .unwrap();
    assert_eq!(overview["computer_runtimes"], json!([PRIVATE]));
    let links = read(&f, person, json!({"view":"connections","workspace":WS}))
        .await
        .unwrap();
    assert_eq!(links["items"][0]["computer"], true);
    assert!(!links.to_string().contains(&f.owner));
    let odd = "Renée \"🌒\"\n[[agents]]\naccess = \"full\"\\";
    let external = {
        let mut r = records.lock().unwrap();
        assert_eq!(r.writes.iter().filter(|p| *p == "/v1/runtimes").count(), 1);
        assert_eq!(r.connections.len(), 1);
        assert!(
            r.connections[0]["scopes"]
                .as_array()
                .unwrap()
                .contains(&json!("work_create"))
        );
        assert_eq!(r.agents.len(), 2);
        assert_ne!(r.agents[0]["external_id"], r.agents[1]["external_id"]);
        let a = &mut r.agents[0];
        assert_eq!(a["access"], "owner");
        assert_eq!(a["key_ids"], json!([]));
        a["name"] = json!(odd);
        a["access"] = json!("workspace");
        a["description"] = json!("Line one\n你好");
        a["last_seen_at"] = json!(NOW);
        a["external_id"].clone()
    };
    let files = settings(&f, person, &first["id"]).await.unwrap();
    assert_eq!(files["last_seen_at"], NOW);
    let config = f.state.guild.as_ref().unwrap();
    for program in ["codex", "claude"] {
        for access in ["read", "edit"] {
            let text = files[program][access].as_str().unwrap();
            let file: toml::Value = toml::from_str(text).unwrap();
            assert!(!text.contains(config.service_account_secret.expose()));
            assert!(!text.contains(&config.service_account_id));
            assert_eq!(file["url"].as_str(), Some(config.url.as_str()));
            assert_eq!(
                file["nyxid"]["issuer"].as_str(),
                Some(f.state.config.jwt_issuer.as_str())
            );
            assert_eq!(file["nyxid"]["client"].as_str(), Some("test-runner"));
            assert_eq!(file["runtime"].as_str(), Some(PRIVATE));
            assert_eq!(file["folder"].as_str(), Some("state"));
            assert_eq!(file["agents"].as_array().unwrap().len(), 1);
            let a = &file["agents"][0];
            assert_eq!(a["id"].as_str(), external.as_str());
            assert_eq!(a["name"].as_str(), Some(odd));
            assert_eq!(a["workspace"].as_str(), Some(WS));
            assert_eq!(a["access"].as_str(), Some(access));
            assert_eq!(a["program"].as_str(), Some(program));
            assert_eq!(a["offered_by"].as_str(), Some("workspace"));
        }
    }
    records.lock().unwrap().agents[0]["owner"]["id"] = json!("mem_00000000000000000000000009");
    assert_eq!(
        settings(&f, person, &first["id"]).await,
        Err(Error::Refused)
    );
    records.lock().unwrap().runtime["principal"] = json!("someone-else");
    assert_eq!(settings(&f, person, &next["id"]).await, Err(Error::Refused));
}

#[tokio::test]
async fn computer_connection_adds_missing_rights_without_removing_existing_rights() {
    let (f, person, _server, records) = ready().await;
    let new = || add(&f, person, Uuid::new_v4(), json!({"name":"New"}));
    records.lock().unwrap().member_role = Some("member".into());
    assert!(matches!(
        new().await,
        Err(Error::Reason(_, "connection_admin"))
    ));
    assert!(records.lock().unwrap().writes.is_empty());
    records.lock().unwrap().member_role = None;
    new().await.unwrap();
    records.lock().unwrap().connections[0]["scopes"] =
        json!(["agents_manage", "work_perform", "workspace_read"]);
    new().await.unwrap();
    {
        let mut r = records.lock().unwrap();
        let scopes = r.connections[0]["scopes"].as_array().unwrap();
        for scope in [
            "agents_manage",
            "work_perform",
            "workspace_read",
            "work_create",
        ] {
            assert!(scopes.contains(&json!(scope)));
        }
        r.member_role = Some("member".into());
    }
    new().await.unwrap();
    records.lock().unwrap().connections[0]["scopes"] = json!(["agents_manage", "future"]);
    assert_eq!(new().await, Err(Error::Conflict));
    assert_eq!(records.lock().unwrap().agents.len(), 3);
}

#[tokio::test]
async fn computer_heca_binds_only_an_owned_live_app_key_and_never_sends_a_file_after_rename() {
    let (f, person, _server, records) = ready().await;
    let key = fixtures::ordinary_key(&f).await;
    let action = || add(&f, person, Uuid::new_v4(), json!({"heca_key":key}));
    assert_eq!(action().await, Err(Error::Refused));
    f.state
        .db
        .collection::<Document>(api_key::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&key},
            doc! {"$set":{"name":format!("heca Guild agent {}",Uuid::new_v4())}},
        )
        .await
        .unwrap();
    let choices = read(&f, person, json!({"view":"computer","workspace":WS}))
        .await
        .unwrap();
    assert_eq!(choices["keys"][0]["id"], key);
    assert!(!choices.to_string().contains("Guild"));
    let added = action().await.unwrap();
    records.lock().unwrap().agents[0]["name"] = json!("Renamed");
    assert_eq!(action().await.unwrap(), added);
    assert_eq!(records.lock().unwrap().agents.len(), 1);
    assert_eq!(
        settings(&f, person, &added["id"]).await.unwrap(),
        json!({"id":added["id"],"heca":true})
    );
    f.state
        .db
        .collection::<Document>(api_key::COLLECTION_NAME)
        .update_one(doc! {"_id":&key}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        settings(&f, person, &added["id"]).await,
        Err(Error::Changed)
    );
    assert_eq!(action().await, Err(Error::Changed));
}

#[tokio::test]
async fn computer_private_chat_is_configured_only_and_registration_needs_the_signed_click() {
    let (mut f, person, _server, records) = ready().await;
    let args = json!({"workspace_id":WS,"name":"Desk"});
    Arc::get_mut(f.state.guild.as_mut().unwrap())
        .unwrap()
        .runner_client_id = None;
    assert_eq!(
        add(&f, person, Uuid::new_v4(), json!({"name":"Desk"})).await,
        Err(Error::Refused)
    );
    assert_eq!(
        read(&f, person, json!({"view":"computer","workspace":WS})).await,
        Err(Error::Refused)
    );
    assert_eq!(
        Box::pin(propose(&f.state, &f.chat, "workspace_add_computer", &args)).await,
        Err(Error::Refused)
    );
    enable(&mut f);
    let tools = crate::services::assistant_account_tools::virtual_service_with_computer(
        &f.state.db,
        &f.chat,
        true,
    )
    .await;
    for name in ["workspace_computer", "workspace_add_computer"] {
        assert!(tools.endpoints.iter().any(|tool| tool.name == name));
    }
    let (request, failed) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__workspace_add_computer",
        &args,
    ))
    .await;
    assert!(
        !failed,
        "computer confirmation failed: {}",
        request["error"]
    );
    let id = &request["acknowledgement_id"];
    assert!(id.is_string());
    // Changing to Full access cannot retire this delegation or run it automatically.
    f.state
        .db
        .collection::<Document>(assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"access_mode_override":"autopilot"}},
        )
        .await
        .unwrap();
    crate::services::assistant_acknowledgement_service::retire_full_access_confirmations(
        &f.state.db,
        Some(&f.owner),
        None,
    )
    .await
    .unwrap();
    assert!(records.lock().unwrap().agents.is_empty());
    let review = read(&f, person, json!({"view":"computer","proposal":id}))
        .await
        .unwrap();
    assert_eq!(review["add"], "Desk");
    let action = || add(&f, person, Uuid::new_v4(), json!({"proposal":id}));
    let added = action().await.unwrap();
    assert!(action().await.is_err());
    let (picker, failed) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__workspace_computer",
        &json!({"workspace_id":WS}),
    ))
    .await;
    assert!(!failed, "computer picker failed: {}", picker["error"]);
    for result in [&request, &picker] {
        for word in ["Heca", "Claude Code", "Codex"] {
            assert!(result["instructions"].as_str().unwrap().contains(word));
        }
    }
    let choices = read(
        &f,
        person,
        json!({"view":"computer","proposal":picker["button_id"]}),
    )
    .await
    .unwrap();
    assert_eq!(choices["agents"][0]["id"], added["id"]);
    assert_eq!(records.lock().unwrap().agents.len(), 1);
}

#[tokio::test]
async fn computer_picker_distinguishes_first_contact_from_an_explicit_settings_request() {
    let (f, person, _server, records) = ready().await;
    for name in ["Seen", "New"] {
        add(&f, person, Uuid::new_v4(), json!({"name":name}))
            .await
            .unwrap();
    }
    records.lock().unwrap().agents[0]["last_seen_at"] = json!(NOW);
    for requested in [false, true] {
        let mut args = json!({"workspace_id":WS});
        if requested {
            args["owner_requested_settings"] = json!(true);
        }
        let button = Box::pin(propose(&f.state, &f.chat, "workspace_computer", &args))
            .await
            .unwrap();
        assert_eq!(
            button["agents"],
            if requested {
                "all_owned"
            } else {
                "never_connected_only"
            }
        );
        let card = read(
            &f,
            person,
            json!({"view":"computer","proposal":button["button_id"]}),
        )
        .await
        .unwrap();
        assert_eq!(card["turn_id"], json!(f.chat.turn_id));
        assert_eq!(card["owner_requested_settings"], requested);
        assert_eq!(card["agents"][0]["never_connected"], false);
        assert_eq!(card["agents"][1]["never_connected"], true);
        assert!(!card.to_string().contains(NOW));
    }
}
