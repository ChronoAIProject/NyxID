use super::*;
use crate::{
    services::{assistant_workspaces::tests::WS, guild},
    test_utils::{connect_transaction_test_database_with_command_handler, test_app_state},
};
use mongodb::event::{EventHandler, command::CommandEvent};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn workspace_leadership_reads_personal_flags_once_for_a_full_agent_page() {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let db = connect_transaction_test_database_with_command_handler(
        "workspace_flags",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event
                && matches!(e.command.get_str("find"), Ok("feature_flag_overrides"))
            {
                count.fetch_add(1, Ordering::Relaxed);
            }
        }),
    )
    .await;
    let mut state = test_app_state(db.clone());
    let cfg = Arc::new(guild::configured());
    state.guild = Some(cfg.clone());
    let person = Person {
        user: Uuid::new_v4(),
        sid: Uuid::new_v4(),
    };
    let member = "mem_00000000000000000000000000";
    let mut items = vec![];
    let now = mongodb::bson::DateTime::now();
    let rows=(0..PAGE_SIZE).map(|i| {
        let agent=format!("local-{i}");
        let remote=format!("agt_{i:026}");
        items.push(json!({"id":remote,"runtime_id":cfg.runtime_id,"revision":1,"external_id":agent,
            "owner":{"type":"member","id":member},"state":"active","enabled":true,"access":"owner","name":"Editor"}));
        doc!{"_id":&agent,"agent_id":&agent,"remote_id":remote,"user_id":person.user.to_string(),"member_id":member,
            "workspace_id":WS,"runtime_id":&cfg.runtime_id,"generation":1_i64,"observed_generation":1_i64,
            "desired":true,"status":"active","may_be_live":true,"created_at":now,"updated_at":now}
    }).collect::<Vec<_>>();
    db.collection::<mongodb::bson::Document>(guild_share::COLLECTION_NAME)
        .insert_many(rows)
        .await
        .unwrap();
    let bytes = serde_json::to_vec(&json!({"items":items})).unwrap();
    let ws = WS.to_string().try_into().unwrap();
    reads.store(0, Ordering::Relaxed);
    for n in 1..=2 {
        let out = agents(&state, person, &ws, &bytes).await.unwrap();
        assert_eq!(out["items"].as_array().unwrap().len(), PAGE_SIZE);
        assert_eq!(reads.load(Ordering::Relaxed), n);
    }
    for (status, hint) in [
        ("pending", "saving"),
        ("retrying", "saving"),
        ("blocked", "unavailable"),
    ] {
        db.collection::<mongodb::bson::Document>(guild_share::COLLECTION_NAME)
            .update_one(
                doc! {"agent_id":"local-0"},
                doc! {"$set":{"generation":2_i64,"status":status,"tools":"read_and_create"}},
            )
            .await
            .unwrap();
        let out = agents(&state, person, &ws, &bytes).await.unwrap();
        assert_eq!(out["items"][0]["leadership"]["status"], hint);
    }
    db.drop().await.unwrap();
}

#[test]
fn external_runs_with_projects_fields_independently() {
    let project = |extension: Value| {
        let row: Listing = serde_json::from_value(json!({
            "id":"agt_00000000000000000000000000","name":"Agent",
            "owner":{"type":"member","id":"mem_00000000000000000000000000"},
            "runtime_id":"rtm_00000000000000000000000008","access":"owner",
            "state":"active","enabled":true,"external_id":"private",
            "extensions":{"nyxid.ai/runs_with":extension}
        }))
        .unwrap();
        json!(runs_with::external(&row))
    };
    let good = json!({"model":"GPT-6.3 Astra","effort":"xhigh","permission":"full_access"});
    let mut extra = good.clone();
    extra["future"] = json!({"private":true});
    extra["default_model"] = json!(true);
    assert_eq!(project(extra), good);
    for (key, bad) in [
        ("model", json!("界".repeat(61))),
        ("effort", json!("界".repeat(21))),
        ("model", json!(["A"])),
        ("effort", json!(123)),
        ("permission", json!(true)),
        ("model", json!("api_key=private")),
        ("effort", json!("ghp_private")),
        ("model", json!("private")),
        ("effort", json!(" \nlow")),
        ("model", json!("bad\u{202e}")),
        ("effort", json!("127.0.0.1")),
        ("permission", json!("admin")),
        ("permission", json!(" auto ")),
    ] {
        let mut input = good.clone();
        input[key] = bad;
        let mut expected = good.clone();
        expected.as_object_mut().unwrap().remove(key);
        assert_eq!(project(input), expected);
    }
    for effort in [
        "none",
        "minimal",
        "low",
        "medium",
        "high",
        "xhigh",
        "max",
        "ultra",
        "persistent",
        "future",
    ] {
        assert_eq!(project(json!({"effort":effort})), json!({"effort":effort}));
    }
    for permission in ["ask", "auto", "full_access", "read_only"] {
        assert_eq!(
            project(json!({"permission":permission})),
            json!({"permission":permission})
        );
    }
    let limits = json!({"model":"界".repeat(60),"effort":"界".repeat(20)});
    assert_eq!(project(limits.clone()), limits);
    for empty in [
        Value::Null,
        json!({}),
        json!("bad"),
        json!([good]),
        json!({"default_model":true,"effort":"  "}),
    ] {
        assert!(project(empty).is_null());
    }
}

#[tokio::test]
async fn runs_with_batches_live_personal_choices_and_inherited_modes() {
    use crate::models::{assistant_agent, assistant_settings, platform_model, user};
    use mongodb::bson::{DateTime, Document};
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let db = connect_transaction_test_database_with_command_handler(
        "workspace_runs_with",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event
                && ["aggregate", "find"].iter().any(|key| {
                    matches!(
                        e.command.get_str(key),
                        Ok(assistant_agent::COLLECTION_NAME
                            | assistant_settings::COLLECTION_NAME
                            | platform_model::COLLECTION_NAME)
                    )
                })
            {
                count.fetch_add(1, Ordering::Relaxed);
            }
        }),
    )
    .await;
    let mut state = test_app_state(db.clone());
    let cfg = Arc::new(guild::configured());
    state.guild = Some(cfg.clone());
    let person = Person {
        user: Uuid::new_v4(),
        sid: Uuid::new_v4(),
    };
    let owner = person.user.to_string();
    let other = Uuid::new_v4().to_string();
    let member = "mem_00000000000000000000000000";
    let now = DateTime::now();
    let mut items = vec![];
    let mut shares = vec![];
    let mut locals = vec![];
    for i in 0..PAGE_SIZE {
        let agent = format!("local-{i}");
        let remote = format!("agt_{i:026}");
        items.push(json!({"id":remote,"runtime_id":cfg.runtime_id,"external_id":agent,
            "owner":{"type":"member","id":member},"state":"active","enabled":true,"access":"owner","name":"Editor",
            "runs_with":{"model":"spoof"},"extensions":{"nyxid.ai/runs_with":{"model":"spoof"}}}));
        shares.push(doc!{"_id":&agent,"agent_id":&agent,"remote_id":remote,"user_id":&owner,"member_id":member,
            "workspace_id":WS,"runtime_id":&cfg.runtime_id,"generation":1_i64,"observed_generation":1_i64,
            "desired":true,"status":"active","may_be_live":true,"created_at":now,"updated_at":now});
        locals
            .push(doc! {"_id":&agent,"user_id":&owner,"kind":"specialist","model":"nyxagent/chat"});
    }
    locals[0].extend(doc! {"kind":"nyxbot","model":"nyxagent/private","model_choice":"auto"});
    locals[1].extend(doc!{"model_choice":"nyxagent/research","reasoning_effort":"xhigh","access_mode_override":"autopilot"});
    locals[2].insert("access_mode_override", "nyxmode");
    locals[3].insert("user_id", &other);
    shares[3].insert("user_id", &other);
    locals[4].insert("user_id", &other);
    shares[5].insert(
        "organization",
        doc! {"mode":"nyxmode","requires_confirmation":false},
    );
    items[5]["owner"] = json!({"type":"workspace"});
    items[6]["external_id"] = json!("local-1");
    locals[7].insert("destroyed_at", now);
    locals[8].insert("model_choice", "nyxid/opaque");
    locals[9].insert("model_choice", "nyxid/own-private");
    db.collection::<Document>(guild_share::COLLECTION_NAME)
        .insert_many(shares)
        .await
        .unwrap();
    db.collection::<Document>(assistant_agent::COLLECTION_NAME)
        .insert_many(locals)
        .await
        .unwrap();
    let settings = db.collection::<Document>(assistant_settings::COLLECTION_NAME);
    settings
        .insert_one(doc! {"_id":&owner,"access_mode":"ask_every_time"})
        .await
        .unwrap();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_user(&owner, user::UserType::Person))
        .await
        .unwrap();
    db.collection::<Document>("feature_flag_overrides").insert_one(doc!{
        "_id":"enabled","flag_key":crate::services::platform_model_service::FLAG,
        "target_kind":"user","target_key":&owner,"enabled":true,"created_at":now,"updated_at":now,"updated_by":&owner
    }).await.unwrap();
    let models = db.collection::<Document>(platform_model::COLLECTION_NAME);
    models
        .insert_one(
            doc! {"public_id":"nyxid/opaque","display_name":"Studio 3","lifecycle":"active",
            "enabled":true,"entitlements":{"all_people":true}},
        )
        .await
        .unwrap();

    let bytes = serde_json::to_vec(&json!({"items":items})).unwrap();
    let ws = WS.to_string().try_into().unwrap();
    let out = agents(&state, person, &ws, &bytes).await.unwrap();
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    let rows = out["items"].as_array().unwrap();
    assert_eq!(
        rows[0]["runs_with"],
        json!({"default_model":true,"permission":"ask"})
    );
    assert_eq!(
        rows[1]["runs_with"],
        json!({"model":"Research","effort":"xhigh","permission":"full_access"})
    );
    assert_eq!(
        rows[2]["runs_with"],
        json!({"default_model":true,"permission":"auto"})
    );
    assert!(rows[3..8].iter().all(|row| row.get("runs_with").is_none()));
    assert_eq!(
        rows[8]["runs_with"],
        json!({"model":"Studio 3","permission":"ask"})
    );
    assert_eq!(rows[9]["runs_with"], json!({"permission":"ask"}));
    assert!(
        rows[10..]
            .iter()
            .all(|row| row["runs_with"]["default_model"] == true)
    );
    for private in ["spoof", "private", "opaque", "local-"] {
        assert!(!out.to_string().contains(private));
    }
    settings
        .update_one(
            doc! {},
            doc! {"$unset":{"access_mode":""},"$set":{"skip_destructive_confirmation":true}},
        )
        .await
        .unwrap();
    models.update_one(doc!{},doc!{"$set":{"entitlements.rules":[{"subject_kind":"person","subject_id":&owner,"effect":"deny"}]}}).await.unwrap();
    let out = agents(&state, person, &ws, &bytes).await.unwrap();
    assert_eq!(reads.load(Ordering::Relaxed), 2);
    assert_eq!(
        out["items"][8]["runs_with"],
        json!({"permission":"full_access"})
    );
    assert_eq!(out["items"][2]["runs_with"]["permission"], "auto");
    db.drop().await.unwrap();
}

#[tokio::test]
async fn unreadable_agent_settings_leave_the_workspace_list_available() {
    use mongodb::bson::{DateTime, Document};
    let db = crate::test_utils::connect_transaction_test_database("workspace_missing_model").await;
    let mut state = test_app_state(db.clone());
    let cfg = Arc::new(guild::configured());
    state.guild = Some(cfg.clone());
    let person = Person {
        user: Uuid::new_v4(),
        sid: Uuid::new_v4(),
    };
    let owner = person.user.to_string();
    let member = "mem_00000000000000000000000000";
    let remote = "agt_00000000000000000000000000";
    let local = Uuid::new_v4().to_string();
    let now = DateTime::now();
    db.collection::<Document>(guild_share::COLLECTION_NAME)
        .insert_one(
            doc! {"_id":&local,"agent_id":&local,"remote_id":remote,"user_id":&owner,
            "member_id":member,"workspace_id":WS,"runtime_id":&cfg.runtime_id,"generation":1_i64,
            "desired":true,"status":"active","may_be_live":true,"created_at":now,"updated_at":now},
        )
        .await
        .unwrap();
    let agents_db = db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME);
    agents_db
        .insert_one(doc! {"_id":&local,"user_id":owner,"kind":"specialist","model":"nyxagent/chat"})
        .await
        .unwrap();
    let bytes = serde_json::to_vec(&json!({"items":[{
        "id":remote,"runtime_id":cfg.runtime_id,"external_id":local,"owner":{"type":"member","id":member},
        "state":"active","enabled":true,"access":"owner","name":"Editor",
        "extensions":{"nyxid.ai/runs_with":{"model":"spoof"}}
    }]})).unwrap();
    let ws = WS.to_string().try_into().unwrap();
    let before = agents(&state, person, &ws, &bytes).await.unwrap();
    assert_eq!(
        before["items"][0]["runs_with"],
        json!({"default_model":true,"permission":"auto"})
    );
    agents_db
        .update_one(doc! {"_id":local}, doc! {"$unset":{"model":""}})
        .await
        .unwrap();
    let after = agents(&state, person, &ws, &bytes).await.unwrap();
    assert_eq!(after["items"][0]["name"], "Editor");
    assert!(after["items"][0].get("runs_with").is_none());
    assert_eq!(
        after["items"][0]["leadership"],
        before["items"][0]["leadership"]
    );
    db.drop().await.unwrap();
}
