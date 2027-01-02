mod connections;

use super::*;
use crate::{
    models::{assistant_agent, workspace_proposal::COLLECTION_NAME},
    services::{
        assistant_account_tools, assistant_authority_tests as fixtures, assistant_team_tools,
        guild, token_service,
    },
    test_utils::{init_test_audit_chain_hmac_key, test_auth_user},
};

pub(super) fn plan(id: &str) -> Value {
    json!({"name":"Studio","key_prefix":"ST","goal":"Private launch goal","coordinator":"chief",
        "agents":[{"ref":"chief","kind":"nyxbot","id":id,"job":"Coordinate launch"},
            {"ref":"writer","kind":"new_specialist","name":"Writer","job":"Write copy"}],
        "departments":[{"name":"Brand","lead":"writer","agents":[]}]})
}

pub(super) async fn flag(f: &fixtures::Fixture, key: &str, on: bool) {
    flags::set_platform_override(
        &f.state.db,
        key,
        &flags::FlagTarget::User(f.owner.clone()),
        on,
        &f.owner,
    )
    .await
    .unwrap();
}

pub(super) async fn fixture() -> (fixtures::Fixture, Person) {
    init_test_audit_chain_hmac_key();
    let mut f = fixtures::orchestrator_fixture("workspace_setup").await;
    f.state.workspaces = super::super::Config::new(
        "http://127.0.0.1:1",
        "nyxid-workspaces-web".into(),
        "receiver".into(),
    );
    f.state.guild = Some(std::sync::Arc::new(guild::configured()));
    f.state.shutdown = Default::default();
    ensure_indexes(&f.state.db).await.unwrap();
    for key in [
        flags::WORKSPACES_FLAG_KEY,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        flags::ASSISTANT_GUILD_FLAG_KEY,
        flags::WORKSPACE_SETUP_FLAG_KEY,
    ] {
        flag(&f, key, true).await;
    }
    let mut auth = test_auth_user(&f.owner);
    let session = token_service::create_session(&f.state.db, &f.owner, None, None)
        .await
        .unwrap();
    auth.session_id = Some(session.session_id.parse().unwrap());
    (f, Person::authenticated(&auth).unwrap())
}

// A second person in this deployment, with an independent chat and session.
pub(super) async fn template_recipient(state: &AppState) -> (fixtures::Fixture, Person) {
    let owner = Uuid::new_v4().to_string();
    state
        .db
        .collection(crate::models::user::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_user(
            &owner,
            crate::models::user::UserType::Person,
        ))
        .await
        .unwrap();
    let row = fixtures::new_orchestrator(state, &owner, "Review the team").await;
    let chat = crate::services::assistant_acknowledgement_service::for_key(
        &state.db,
        &owner,
        Some(&row.credential_api_key_id),
    )
    .await
    .unwrap()
    .unwrap();
    let mut auth = test_auth_user(&owner);
    let session = token_service::create_session(&state.db, &owner, None, None)
        .await
        .unwrap();
    auth.session_id = Some(session.session_id.parse().unwrap());
    let person = Person::authenticated(&auth).unwrap();
    let reader = fixtures::Fixture {
        state: state.clone(),
        owner,
        nyxbot_thread: row.id.clone(),
        row,
        chat,
        auth,
    };
    for key in [
        flags::WORKSPACES_FLAG_KEY,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        flags::ASSISTANT_GUILD_FLAG_KEY,
        flags::WORKSPACE_SETUP_FLAG_KEY,
        flags::WORKSPACE_TEMPLATES_FLAG_KEY,
    ] {
        flag(&reader, key, true).await;
    }
    (reader, person)
}

pub(super) fn proposal_id(reference: &Value) -> &str {
    reference["proposal_id"].as_str().unwrap()
}
pub(super) async fn draft(f: &fixtures::Fixture) -> Value {
    let (result, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__draft_workspace",
        &json!({"plan":plan(&f.chat.agent_id)}),
    ))
    .await;
    assert!(!error, "draft failed: {}", result["error"]);
    assert!(result.get("plan").is_none());
    result
}
pub(super) fn confirm(card: &Value, agent: &str) -> Request {
    Request::Confirm(Confirm {
        publication_version: None,
        version: card["version"].as_i64().unwrap(),
        digest: card["digest"].as_str().unwrap().into(),
        agent_ref: agent.into(),
        confirm_instructions: false,
        access: None,
    })
}
pub(super) fn approve(card: &Value, coordinator: bool) -> Request {
    Request::Approve(Approve {
        version: card["version"].as_i64().unwrap(),
        digest: card["digest"].as_str().unwrap().into(),
        confirm_coordinator: coordinator,
    })
}
pub(super) fn edit(card: &Value, plan: Value) -> Request {
    Request::Edit(Edit {
        refresh_only: false,
        daily_starts: None,
        version: card["version"].as_i64().unwrap(),
        digest: card["digest"].as_str().unwrap().into(),
        plan: serde_json::from_value(plan).unwrap(),
    })
}

#[test]
fn workspace_setup_creation_requires_an_explicit_start_choice() {
    let mut request = json!({"version":1,"digest":"reviewed","confirm_coordinator":true});
    assert!(serde_json::from_value::<Create>(request.clone()).is_err());
    for value in [false, true] {
        request["start_goal"] = json!(value);
        assert_eq!(
            serde_json::from_value::<Create>(request.clone())
                .unwrap()
                .start_goal,
            value
        );
    }
}

#[test]
fn workspace_setup_engineering_team_is_a_plan_that_a_chat_can_draft() {
    crate::services::assistant_team_tools::validate(
        "inspect_workspace_setup",
        &json!({"team":"engineering"}),
    )
    .unwrap();
    assert!(
        crate::services::assistant_team_tools::validate(
            "inspect_workspace_setup",
            &json!({"team":"sales"}),
        )
        .is_err()
    );
    let team = engineering_team().unwrap();
    // The assistant cuts a longer tool result.
    assert!(team.to_string().chars().count() < 9_500);
    let args = json!({"plan":team["plan"],"daily_starts":team["daily_starts"]});
    crate::services::assistant_team_tools::validate("draft_workspace", &args).unwrap();
    assert_eq!(
        schema::starts(&args["daily_starts"]),
        Some(schema::NO_LIMIT)
    );
    for wrong in [
        json!(0),
        json!(100_001),
        json!("none"),
        json!(1.5),
        json!(null),
    ] {
        assert_eq!(schema::starts(&wrong), None, "{wrong}");
    }
    let mut plan: Plan = serde_json::from_value(args["plan"].clone()).unwrap();
    plan.default_nyxbot(&uuid::Uuid::new_v4().to_string());
    plan.validate(false).unwrap();
    // Every role has a place, and nobody reviews in the department that builds.
    for agent in team["plan"]["agents"].as_array().unwrap().iter().skip(1) {
        let places = team["plan"]["departments"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| {
                d["lead"] == agent["ref"] || d["agents"].as_array().unwrap().contains(&agent["ref"])
            })
            .count();
        assert_eq!(places, 1, "{agent}");
    }
}

#[test]
fn workspace_setup_closed_shape_tree_modes_and_bounds() {
    let valid = plan("own");
    let check = |p: Value, human| {
        serde_json::from_value::<Plan>(p).is_ok_and(|p| p.validate(human).is_ok())
    };
    assert!(check(valid.clone(), false));
    let mut edit = json!({"version":1,"digest":"a","plan":valid});
    edit["plan"]["agents"][1]["services"] = json!([{"id":"reports"}]);
    let parse = |v: &Value| Edit::parse(&serde_json::value::to_raw_value(v).unwrap());
    let old = parse(&edit).unwrap();
    assert_eq!(
        json!(old.plan)["agents"][1]["services"],
        json!([{"id":"reports"}])
    );
    edit["plan"]["agents"][1]["services"][0]["endpoint_ids"] = Value::Null;
    assert!(parse(&edit).is_err());
    for (path, value) in [
        ("/agents/1/ref", json!("chief")),
        ("/agents/1/kind", json!("person")),
        ("/departments/0/agents", json!(["chief"])),
        ("/departments/0/agents", json!(["writer"])),
        ("/departments/0/lead", json!("missing")),
        ("/coordinator", json!("person")),
        ("/agents/0/job", json!("api_key=private")),
        ("/key_prefix", json!("bad")),
        ("/goal", json!("a".repeat(65537))),
        ("/agents", json!(vec![valid["agents"][0].clone(); 33])),
        (
            "/departments",
            json!(vec![valid["departments"][0].clone(); 17]),
        ),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(!check(bad, true), "{path}");
    }
    for key in ["ready", "payer", "approved", "limits", "access"] {
        let mut bad = valid.clone();
        bad["agents"][0][key] = json!(true);
        assert!(!check(bad, true));
    }
    let mut tools = valid.clone();
    tools["agents"][1]["tools"] = json!("read");
    assert!(!check(tools, true));
    let mut full = valid;
    full["agents"][1]["mode"] = json!("autopilot");
    assert!(check(full.clone(), true));
    assert!(!check(full.clone(), false));
    assert!(assistant_team_tools::validate("draft_workspace", &json!({"plan":full})).is_err());
    assert!(
        serde_json::from_value::<Approve>(
            json!({"version":1,"digest":"a","confirm_coordinator":true,"apply":true})
        )
        .is_err()
    );
}

#[tokio::test]
async fn workspace_setup_instructions_keep_the_owners_goal_separate_from_the_plan() {
    for rule in [
        "Keep the goal in the owner's words and language",
        "Put supplied timelines and first tasks in the coordinator's job",
        "Never invent dates, budgets or rules",
        "Leave proposal details to the card",
        "After drafting or revising, reply in one or two short sentences",
    ] {
        assert!(GUIDANCE.contains(rule), "{rule}");
    }
    assert!(SHARING_GUIDANCE.contains("reconnect=true"));
    assert!(SHARING_GUIDANCE.contains("continue the original request once"));
    assert!(SHARING_GUIDANCE.len() < 1024);
    let (f, _) = fixture().await;
    let service = assistant_account_tools::virtual_service_for(&f.state.db, &f.chat).await;
    let tools = crate::services::mcp_service::generate_tool_definitions(&[service], None);
    for (name, rule) in [
        ("nyxid__draft_workspace", "Briefly say what the draft does"),
        ("nyxid__revise_workspace", "Briefly say what changed"),
    ] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        assert!(tool.description.contains(rule), "{name}");
        let plan = &tool.input_schema["properties"]["plan"]["oneOf"][0]["properties"];
        assert_eq!(
            plan["goal"]["description"],
            "Only the owner's stated goal, lightly tidied at most."
        );
        assert_eq!(
            plan["agents"]["items"]["properties"]["job"]["description"],
            "Agent's role. Put any timeline or first tasks the owner supplied in the coordinator's job."
        );
    }
}

#[tokio::test]
async fn workspace_setup_draft_and_revision_prompt_a_short_reply_only_on_success() {
    let (f, _) = fixture().await;
    let first = draft(&f).await;
    let mut p = plan(&f.chat.agent_id);
    p["goal"] = json!("把每月运费降到 500 元以内");
    p["agents"][0]["job"] = json!("周五前先比较三家快递公司的报价");
    let args = json!({"proposal_id":proposal_id(&first),"version":first["version"],
        "digest":first["digest"],"plan":p});
    let (second, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__revise_workspace",
        &args,
    ))
    .await;
    assert!(!error);
    for result in [&first, &second] {
        assert!(result.get("plan").is_none());
        assert_eq!(
            result["reply_guidance"],
            "In one or two short sentences, say what the draft does or what changed and what you still need from the owner, if anything (no tables, agent lists or repeated goal)."
        );
    }
    let inspect = json!({"proposal_id":proposal_id(&second)});
    let current = propose(&f.state, &f.chat, "inspect_workspace_setup", &inspect)
        .await
        .unwrap();
    assert!(current.get("reply_guidance").is_none());
    assert_eq!(current["plan"]["goal"], p["goal"]);
    assert_eq!(current["plan"]["agents"][0]["job"], p["agents"][0]["job"]);
    let (stale, error) = tool(&f.state, &f.chat, "revise_workspace", &args)
        .await
        .unwrap();
    assert!(error);
    assert_eq!(stale, json!({"error":"changed"}));
}

#[tokio::test]
async fn workspace_setup_widening_requires_an_explicit_confirmation_of_the_new_draft() {
    let (f, person) = fixture().await;
    let proposal = draft(&f).await;
    let id = proposal_id(&proposal);
    let state = &f.state;
    let card = human(state, person, id, Request::Read(None)).await.unwrap();
    let mut plan = card["plan"].clone();
    plan["agents"][1]["access"] = json!("workspace");
    let next = human(state, person, id, edit(&card, plan)).await.unwrap();
    assert_eq!(next["agents"][1]["access"], "workspace");
    assert!(
        human(state, person, id, confirm(&next, "writer"))
            .await
            .is_err()
    );
    let Request::Confirm(mut choice) = confirm(&next, "writer") else {
        unreachable!()
    };
    choice.access = Some(crate::models::guild_share::Assignment::Workspace);
    let result = human(state, person, id, Request::Confirm(choice))
        .await
        .unwrap();
    assert_eq!(result["confirmed_agents"], json!(["writer"]));
}

#[tokio::test]
async fn workspace_setup_exact_decisions_are_private_and_never_apply() {
    let (f, person) = fixture().await;
    let proposal = draft(&f).await;
    let id = proposal_id(&proposal);
    let state = &f.state;
    let list = human(
        state,
        person,
        "",
        Request::List(f.chat.conversation_id.clone()),
    )
    .await
    .unwrap();
    assert_eq!(list["proposals"][0]["proposal_id"], id);
    let card = human(state, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(
        card["agents"][0]["sharing"]["description"],
        "Coordinate launch"
    );
    assert_eq!(card["agents"][0]["sharing"].get("tools"), None);
    assert_eq!(
        card["agents"][1]["sharing"],
        json!({"description":"Write copy","show_skills":false,"show_model":false,"tools":"read_and_create"})
    );
    assert_eq!(card["agents"][1]["mode"], "nyxmode");
    assert_eq!(card["agents"][1]["assigners"], json!(["chief"]));
    assert_eq!(card["agents"][0]["name"], "NyxBot");
    assert_eq!(card["can_approve"], false);
    assert_eq!(
        human(state, person, id, approve(&card, true))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        human(state, person, id, confirm(&card, "unknown"))
            .await
            .unwrap_err(),
        Error::Invalid
    );
    for agent in ["chief", "writer"] {
        let confirmed = human(state, person, id, confirm(&card, agent))
            .await
            .unwrap();
        assert_eq!(confirmed["can_approve"], agent == "writer");
    }
    assert_eq!(
        human(state, person, id, approve(&card, false))
            .await
            .unwrap_err(),
        Error::Invalid
    );
    let mut wrong = card.clone();
    wrong["digest"] = json!("wrong");
    assert_eq!(
        human(state, person, id, approve(&wrong, true))
            .await
            .unwrap_err(),
        Error::Changed
    );
    assert_eq!(
        human(state, person, id, approve(&card, true))
            .await
            .unwrap()["status"],
        "approved"
    );
    assert_eq!(
        human(state, person, id, edit(&card, plan(&f.chat.agent_id)))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        state
            .db
            .collection::<Document>(assistant_agent::COLLECTION_NAME)
            .count_documents(doc! {"user_id":&f.owner})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        state
            .db
            .collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    let records = state.db.collection::<Document>(COLLECTION_NAME);
    let rows: Vec<_> = records
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter()
            .filter(|r| r.get_binary_generic("sealed").is_ok())
            .count(),
        1
    );
    assert!(!format!("{rows:?}").contains("Private launch"));
    assert_eq!(
        store::current(&state.db, "another", id)
            .await
            .err()
            .unwrap(),
        Error::Missing
    );
    let audit = state
        .db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
    let logs: Vec<_> = audit
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(format!("{logs:?}").contains("workspace_proposal_approved"));
    assert!(!format!("{logs:?}").contains("Private launch"));
    records
        .update_one(
            doc! {"_id":id},
            doc! {"$set":{"expires_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert_eq!(
        human(state, person, id, Request::Read(None))
            .await
            .unwrap_err(),
        Error::Reason(reqwest::StatusCode::GONE, "expired")
    );
}

#[tokio::test]
async fn workspace_setup_editors_race_and_old_versions_are_read_only() {
    let (f, person) = fixture().await;
    let card = draft(&f).await;
    let id = proposal_id(&card);
    let state = &f.state;
    human(state, person, id, confirm(&card, "chief"))
        .await
        .unwrap();
    let mut next = plan(&f.chat.agent_id);
    next["agents"][1]["mode"] = json!("ask_every_time");
    let args = json!({"proposal_id":id,"version":1,"digest":card["digest"],"plan":next});
    let second = propose(state, &f.chat, "revise_workspace", &args)
        .await
        .unwrap();
    assert_ne!(second["digest"], card["digest"]);
    assert_eq!(
        propose(state, &f.chat, "revise_workspace", &args)
            .await
            .unwrap_err(),
        Error::Changed
    );
    assert_eq!(
        human(state, person, id, confirm(&card, "writer"))
            .await
            .unwrap_err(),
        Error::Changed
    );
    assert_eq!(
        human(state, person, id, Request::Read(None)).await.unwrap()["confirmed_agents"],
        json!([])
    );
    let old = human(state, person, id, Request::Read(Some(1)))
        .await
        .unwrap();
    assert_eq!(old["current_version"], 2);
    assert_eq!(old["can_approve"], false);
    assert_eq!(old["agents"][1]["mode"], "nyxmode");
    next["agents"][1]["mode"] = json!("autopilot");
    let (left, right) = tokio::join!(
        Box::pin(human(state, person, id, edit(&second, next.clone()))),
        Box::pin(human(state, person, id, edit(&second, next)))
    );
    assert!(matches!(
        (&left, &right),
        (Ok(_), Err(Error::Changed)) | (Err(Error::Changed), Ok(_))
    ));
    let latest = left.or(right).unwrap();
    assert_eq!(latest["agents"][1]["mode"], "autopilot");
    let inspect = json!({"proposal_id":id});
    let refreshed = propose(state, &f.chat, "inspect_workspace_setup", &inspect)
        .await
        .unwrap();
    assert_eq!(refreshed["version"], 3);
    assert_eq!(refreshed["digest"], latest["digest"]);
    assert_eq!(refreshed["plan"], latest["plan"]);
    let other = fixtures::new_orchestrator(state, &f.owner, "Different conversation").await;
    let chat = fixtures::chat_for_row(state, &f.owner, &other).await;
    assert_eq!(
        propose(state, &chat, "inspect_workspace_setup", &inspect)
            .await
            .unwrap_err(),
        Error::Refused
    );
}

#[tokio::test]
async fn workspace_setup_is_private_live_owner_only_and_gated_at_dispatch() {
    let (mut f, person) = fixture().await;
    let db = &f.state.db;
    let tools = assistant_account_tools::virtual_service_for(db, &f.chat).await;
    for &name in TOOLS {
        assert!(assistant_team_tools::is_team_tool(&format!(
            "nyxid__{name}"
        )));
        assert!(!assistant_team_tools::is_agent_tool(name));
        assert_eq!(
            tools.endpoints.iter().any(|e| e.name == name),
            !cma::owns(name)
                && !matches!(
                    name,
                    "workspace_computer" | "workspace_add_computer" | "workspace_answer"
                )
        );
    }
    assert!(guidance_features(&f.state, &f.row).await.is_some());
    assert!(Person::authenticated(&f.auth).is_err());
    assert!(
        propose(&f.state, &f.chat, "approve_workspace", &json!({}))
            .await
            .is_err()
    );
    for key in [flags::WORKSPACE_SETUP_FLAG_KEY, flags::WORKSPACES_FLAG_KEY] {
        flag(&f, key, false).await;
        assert!(!visible(db, &f.chat).await.unwrap());
        assert!(
            propose(&f.state, &f.chat, "inspect_workspace_setup", &json!({}))
                .await
                .is_err()
        );
        assert!(
            human(&f.state, person, "", Request::Inventory)
                .await
                .is_err()
        );
        flag(&f, key, true).await;
    }
    f.chat.guest = true;
    assert!(!visible(db, &f.chat).await.unwrap());
    f.chat.guest = false;
    f.chat.collaboration_thread = true;
    assert!(!visible(db, &f.chat).await.unwrap());
    f.chat.collaboration_thread = false;
    let rows = db.collection::<Document>(assistant_conversation::COLLECTION_NAME);
    for change in [
        doc! {"shared_agent_thread":true},
        doc! {"active_turn.origin":"event"},
        doc! {"agent_owner_id":"someone-else"},
        doc! {"deliver_also":[{}]},
        doc! {"active_turn.collaboration":{}},
        doc! {"active_turn.origin":"channel"},
        doc! {"active_turn.origin":"trigger"},
        doc! {"active_turn.stop_requested":true},
        doc! {"active_turn.events":[{"kind":"report"}]},
    ] {
        rows.update_one(doc! {"_id":&f.row.id}, doc! {"$set":change})
            .await
            .unwrap();
        assert!(!visible(db, &f.chat).await.unwrap());
        rows.replace_one(doc! {"_id":&f.row.id}, bson::to_document(&f.row).unwrap())
            .await
            .unwrap();
    }
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(db, &replica, READINESS).await;
    assert!(
        security_readiness_service::require_flag_enable(db, flags::WORKSPACE_SETUP_FLAG_KEY)
            .await
            .is_err()
    );
    assert!(
        propose(&f.state, &f.chat, "inspect_workspace_setup", &json!({}))
            .await
            .is_err()
    );
}

/// Execution permissions give every message its own task, so the chat must be started as a real one.
#[tokio::test]
async fn workspace_setup_works_with_execution_permissions_on() {
    let (mut f, _) = fixture().await;
    f.finish_turn(&f.row).await;
    flag(&f, flags::EXECUTION_PERMISSIONS_FLAG_KEY, true).await;
    let request: assistant_nyxagent::TurnRequest = serde_json::from_value(json!({
        "conversation_id": &f.row.id, "text": "Please set up a workspace"
    }))
    .unwrap();
    let mut start = assistant_nyxagent::TurnStart::from(&request);
    start.execution_enrollment = true;
    f.row = assistant_nyxagent::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    f.chat = fixtures::chat_for_row(&f.state, &f.owner, &f.row).await;
    assert!(f.chat.execution_task.is_some());
    let db = &f.state.db;
    let tools = assistant_account_tools::virtual_service_for(db, &f.chat).await;
    assert!(
        TOOLS
            .iter()
            .all(|name| tools.endpoints.iter().any(|e| e.name == *name)
                == (!cma::owns(name)
                    && !matches!(
                        *name,
                        "workspace_computer" | "workspace_add_computer" | "workspace_answer"
                    )))
    );
    let (inventory, error) = tool(&f.state, &f.chat, "inspect_workspace_setup", &json!({}))
        .await
        .unwrap();
    assert!(!error, "inspect failed: {}", inventory["error"]);
    draft(&f).await;

    let own = f.chat.execution_task.clone().unwrap();
    let mut invocation = own.clone();
    invocation.task.root_kind = TaskRootKind::Invocation;
    let mut other_person = own.clone();
    other_person.actor_user_id = "someone-else".into();
    let mut group = own.clone();
    group.audience = Audience::Group {
        group_id: "group".into(),
        revision: 1,
    };
    let mut cancelled = own.clone();
    cancelled.cancelled = true;
    let rows = db.collection::<Document>(assistant_conversation::COLLECTION_NAME);
    for task in [invocation, other_person, group, cancelled] {
        // The call's own copy and the stored turn are each enough to refuse.
        f.chat.execution_task = Some(task.clone());
        assert!(!visible(db, &f.chat).await.unwrap(), "{task:?}");
        f.chat.execution_task = Some(own.clone());
        rows.update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"active_turn.execution_task":bson::to_bson(&task).unwrap()}},
        )
        .await
        .unwrap();
        assert!(!visible(db, &f.chat).await.unwrap(), "stored {task:?}");
        rows.replace_one(doc! {"_id":&f.row.id}, bson::to_document(&f.row).unwrap())
            .await
            .unwrap();
    }
    assert!(visible(db, &f.chat).await.unwrap());
}

#[tokio::test]
async fn workspace_setup_resolves_resources_and_rejects_drift_or_revocation() {
    let (f, person) = fixture().await;
    let state = &f.state;
    let service = fixtures::connected(&state.db, &f.owner, "testing", "https://example.com").await;
    let mut p = plan(&f.chat.agent_id);
    for (field, value) in [
        ("services", json!([{"id":"missing"}])),
        ("skill_ids", json!(["missing"])),
        ("machine_ids", json!(["missing"])),
        ("model", json!("nyxagent/missing")),
    ] {
        let mut invalid = p.clone();
        invalid["agents"][1][field] = value;
        assert!(matches!(
            propose(state, &f.chat, "draft_workspace", &json!({"plan":invalid})).await,
            Err(Error::Plan { .. })
        ));
    }
    p["agents"][1]["services"] = json!([{"id":service}]);
    let record = propose(state, &f.chat, "draft_workspace", &json!({"plan":p}))
        .await
        .unwrap();
    let id = proposal_id(&record);
    let view = human(state, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(view["agents"][1]["added"]["services"][0]["id"], service);
    state
        .db
        .collection::<Document>(crate::models::user_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&service},
            doc! {"$set":{"updated_at":bson::DateTime::now()},"$inc":{"state_version":1_i64}},
        )
        .await
        .unwrap();
    assert_eq!(
        human(state, person, id, Request::Read(None)).await.unwrap()["needs_review"],
        false
    );
    state
        .db
        .collection::<Document>(crate::models::user_endpoint::COLLECTION_NAME)
        .update_one(
            doc! {"user_id":&f.owner},
            doc! {"$set":{"url":"https://other.example.com"}},
        )
        .await
        .unwrap();
    assert_eq!(
        human(state, person, id, confirm(&record, "writer"))
            .await
            .unwrap_err(),
        Error::Changed
    );
    let record = human(state, person, id, edit(&record, p)).await.unwrap();
    state
        .db
        .collection::<Document>(crate::models::user_service::COLLECTION_NAME)
        .delete_one(doc! {"_id":&service})
        .await
        .unwrap();
    assert_eq!(
        human(state, person, id, confirm(&record, "writer"))
            .await
            .unwrap_err(),
        Error::Changed
    );
    state
        .db
        .collection::<Document>(crate::models::session::COLLECTION_NAME)
        .update_one(
            doc! {"_id":person.sid.to_string()},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert_eq!(
        human(state, person, id, Request::Read(None))
            .await
            .unwrap_err(),
        Error::Refused
    );
}

#[tokio::test]
async fn workspace_setup_personal_key_ready_cma_and_missing_keys_block() {
    let (f, person) = fixture().await;
    let state = &f.state;
    let id = fixtures::ordinary_key(&f).await;
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1] = json!({"ref":"writer","kind":"connected","id":id,"job":"Write"});
    p["agents"]
        .as_array_mut()
        .unwrap()
        .push(json!({"ref":"external","kind":"cma","name":"helper","job":"Review"}));
    let record = propose(state, &f.chat, "draft_workspace", &json!({"plan":p}))
        .await
        .unwrap();
    let view = human(state, person, proposal_id(&record), Request::Read(None))
        .await
        .unwrap();
    assert_eq!(view["agents"][1]["ready"], true);
    assert_eq!(
        view["agents"][1]["note"],
        "Starts when its runner is connected"
    );
    assert_eq!(view["agents"][2]["ready"], false);
    human(
        state,
        person,
        proposal_id(&record),
        confirm(&record, "writer"),
    )
    .await
    .unwrap();
    p["agents"][1].as_object_mut().unwrap().remove("id");
    let (reply, error) = Box::pin(tool(state, &f.chat, "draft_workspace", &json!({"plan":p})))
        .await
        .unwrap();
    assert!(error);
    assert_eq!(reply["path"], "agents[1].name");
    assert!(reply["fix"].as_str().unwrap().contains("a connected app"));
    // Older unbound records must never acquire a new kind of consent.
    let legacy: Plan = serde_json::from_value(p).unwrap();
    legacy.validate(true).unwrap();
    let old = Box::pin(inventory::resolve(
        state,
        Actor::Human(person),
        &legacy,
        inventory::Resolution::Draft(None),
    ))
    .await
    .unwrap();
    assert_eq!(old["agents"][1]["ready"], false);
    assert_eq!(old["agents"][1]["key_request"], "nyxid__create_key_request");
    state
        .db
        .collection::<Document>(crate::models::api_key::COLLECTION_NAME)
        .update_one(doc! {"_id":id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        human(state, person, proposal_id(&record), Request::Read(None))
            .await
            .unwrap()["changed_agents"],
        json!(["writer"])
    );
    assert_eq!(
        human(state, person, proposal_id(&record), approve(&record, true))
            .await
            .unwrap_err(),
        Error::Changed
    );
}

#[tokio::test]
async fn workspace_setup_existing_specialist_keeps_mode_and_pins_and_own_scope() {
    use crate::services::assistant_team_service as team;
    let (f, person) = fixture().await;
    let state = &f.state;
    let (agent, _) = team::create_specialist(
        &state.db,
        &state.encryption_keys,
        &f.owner,
        team::CreateRequest {
            name: "copy".into(),
            description: "Write copy".into(),
            display_name: None,
            persona: None,
            machines: None,
            logins: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    let agents = state
        .db
        .collection::<Document>(assistant_agent::COLLECTION_NAME);
    agents
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{"access_mode_override":"ask_every_time"}},
        )
        .await
        .unwrap();
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1] = json!({"kind":"specialist","ref":"writer","id":agent.id,"job":"Write copy"});
    let proposed = propose(state, &f.chat, "draft_workspace", &json!({"plan":p}))
        .await
        .unwrap();
    let id = proposal_id(&proposed);
    let card = human(state, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["agents"][1]["sharing"]["tools"], "read_and_create");
    assert_eq!(card["agents"][1]["name"], "copy");
    assert_eq!(card["agents"][1]["mode"], "ask_every_time");
    assert_eq!(card["agents"][1]["added"]["services"], json!([]));
    agents
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{"access_mode_override":"nyxmode"}},
        )
        .await
        .unwrap();
    assert_eq!(
        human(state, person, id, confirm(&card, "chief"))
            .await
            .unwrap_err(),
        Error::Changed
    );
    agents
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{"user_id":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    assert_eq!(
        propose(state, &f.chat, "draft_workspace", &json!({"plan":p}))
            .await
            .unwrap_err(),
        schema::issue("agents[1].id", "unknown_agent")
    );
}

#[tokio::test]
async fn workspace_setup_approval_handler_refuses_key_and_unknown_fields_without_echo() {
    use crate::handlers::assistant_workspaces::approve_proposal;
    use axum::{
        Json,
        body::{Body, to_bytes},
        extract::{FromRequest, Path, State},
        http::{Request as HttpRequest, StatusCode},
    };
    let (f, person) = fixture().await;
    let id = Uuid::new_v4().to_string();
    let mut human = test_auth_user(&f.owner);
    human.session_id = Some(person.sid);
    for (auth, status) in [
        (f.auth, StatusCode::FORBIDDEN),
        (human, StatusCode::BAD_REQUEST),
    ] {
        let input=HttpRequest::post("/").header("content-type","application/json")
            .body(Body::from(json!({"version":1,"digest":"private goal","confirm_coordinator":true,"apply":true}).to_string())).unwrap();
        let payload = Json::<Approve>::from_request(input, &()).await;
        let result =
            approve_proposal(State(f.state.clone()), auth, Path(id.clone()), payload).await;
        assert_eq!(result.status(), status);
        assert_eq!(result.headers()["cache-control"], "no-store");
        let body = to_bytes(result.into_body(), 256).await.unwrap();
        assert!(!String::from_utf8_lossy(&body).contains("private"));
    }
}

#[test]
fn workspace_setup_department_membership_is_local_and_assigners_are_unique() {
    let mut p = plan("own");
    p["agents"].as_array_mut().unwrap().extend([
        json!({"kind":"new_specialist","ref":"art","name":"artist","job":"Paint"}),
        json!({"kind":"new_specialist","ref":"review","name":"reviewer","job":"Review"}),
    ]);
    p["departments"] = json!([
        {"name":"Brand","lead":"writer","agents":["review"]},
        {"name":"Design","lead":"art","agents":["writer","review"]},
        {"name":"Research","lead":"art","agents":["review"]},
    ]);
    let valid: Plan = serde_json::from_value(p.clone()).unwrap();
    valid.validate(false).unwrap();
    assert_eq!(
        inventory::assigners(&valid, &valid.agents[3]),
        ["chief", "writer", "art"]
    );
    assert_eq!(
        inventory::assigners(&valid, &valid.agents[1]),
        ["chief", "art"]
    );
    for invalid in [
        json!(["review", "review"]),
        json!(["art"]),
        json!(["chief"]),
        json!(["writer"]),
    ] {
        p["departments"][0]["agents"] = invalid;
        assert!(matches!(
            serde_json::from_value::<Plan>(p.clone())
                .unwrap()
                .validate(true),
            Err(Error::Plan { .. })
        ));
    }
}

#[tokio::test]
async fn workspace_setup_auto_is_explicit_even_for_full_access_nyxbot() {
    let (f, person) = fixture().await;
    f.state
        .db
        .collection::<Document>(assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"access_mode_override":"autopilot"}},
        )
        .await
        .unwrap();
    let proposal = draft(&f).await;
    let card = human(
        &f.state,
        person,
        proposal_id(&proposal),
        Request::Read(None),
    )
    .await
    .unwrap();
    assert_eq!(card["agents"][0]["mode"], "autopilot");
    assert_eq!(card["agents"][1]["mode"], "nyxmode");
    assert_eq!(card["confirmed_agents"], json!([]));
}

#[tokio::test]
async fn workspace_setup_only_selected_live_operations_enter_a_grant() {
    use crate::{
        models::service_endpoint,
        test_utils::{set_agent_operation_scopes_enabled, test_service_endpoint},
    };
    let (f, person) = fixture().await;
    let db = &f.state.db;
    set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
    catalog.identity_include_principal = true;
    db.collection::<crate::models::downstream_service::DownstreamService>(
        crate::models::downstream_service::COLLECTION_NAME,
    )
    .insert_one(&catalog)
    .await
    .unwrap();
    let service = fixtures::connected(db, &f.owner, "publishing", "https://example.com").await;
    db.collection::<Document>(crate::models::user_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&service},
            doc! {"$set":{"catalog_service_id":&catalog.id}},
        )
        .await
        .unwrap();
    let read = test_service_endpoint(&catalog.id, "list_posts", "GET", "/posts");
    let write = test_service_endpoint(&catalog.id, "create_post", "POST", "/posts");
    let endpoints =
        db.collection::<service_endpoint::ServiceEndpoint>(service_endpoint::COLLECTION_NAME);
    endpoints.insert_many([&read, &write]).await.unwrap();
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1]["services"] = json!([{"id":service,"endpoint_ids":["list_posts"]}]);
    let record = propose(&f.state, &f.chat, "draft_workspace", &json!({"plan":p}))
        .await
        .unwrap();
    let id = proposal_id(&record);
    let view = human(&f.state, person, id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(
        view["plan"]["agents"][1]["services"][0]["endpoint_ids"],
        json!([read.id])
    );
    let grant = &view["agents"][1]["added"]["services"][0];
    assert_eq!(grant["all_operations"], false);
    assert_eq!(grant["operations"].as_array().unwrap().len(), 1);
    assert_eq!(grant["operations"][0]["id"], read.id);
    assert_eq!(grant["operations"][0]["method"], "GET");
    for enabled in [false, true, false] {
        db.collection::<Document>(crate::models::downstream_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &catalog.id},
                doc! {"$set":{"identity_include_client":enabled}},
            )
            .await
            .unwrap();
        let current = human(&f.state, person, id, Request::Read(None))
            .await
            .unwrap();
        assert_eq!(current["needs_review"], enabled);
    }
    endpoints
        .update_one(doc! {"_id":&read.id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        human(&f.state, person, id, confirm(&record, "writer"))
            .await
            .unwrap_err(),
        Error::Changed
    );
    p["agents"][1]["services"][0]["endpoint_ids"] = json!([read.id]);
    let (error, failed) = tool(&f.state, &f.chat, "draft_workspace", &json!({"plan":p}))
        .await
        .unwrap();
    assert!(failed);
    assert_eq!(error["path"], "agents[1].services[0].endpoint_ids[0]");
    assert_eq!(error["reason"], "unknown_operation");
    assert!(error["fix"].as_str().unwrap().contains("create_post"));
    assert!(!error.to_string().contains(&read.id));
}

pub(super) async fn directory_fixture(f: &mut fixtures::Fixture) -> wiremock::MockServer {
    use crate::{models::service_account, services::service_account_service};
    let server = wiremock::MockServer::start().await;
    f.state.workspaces = super::super::Config::new(
        &server.uri(),
        "nyxid-workspaces-web".into(),
        "receiver".into(),
    );
    let (account, _) = service_account_service::create_service_account(
        &f.state.db,
        "Directory",
        None,
        "openid",
        &[],
        None,
        &f.owner,
    )
    .await
    .unwrap();
    let mut config = guild::configured();
    config.url = server.uri().parse().unwrap();
    config.service_account_id = account.client_id;
    let hash = crate::crypto::token::hash_token(config.service_account_secret.expose());
    f.state
        .db
        .collection::<Document>(service_account::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&account.id},
            doc! {"$set":{"client_secret_hash":hash}},
        )
        .await
        .unwrap();
    f.state.guild = Some(std::sync::Arc::new(config));
    server
}

#[tokio::test]
async fn workspace_setup_requires_live_membership_and_directory_permission() {
    use crate::{models::org_membership, test_utils::test_user};
    use wiremock::{
        Mock, ResponseTemplate,
        matchers::{body_json, method, path},
    };
    let (mut f, person) = fixture().await;
    let server = directory_fixture(&mut f).await;
    let org = Uuid::new_v4().to_string();
    let db = &f.state.db;
    db.collection(user::COLLECTION_NAME)
        .insert_one(test_user(&org, user::UserType::Org))
        .await
        .unwrap();
    let memberships = db.collection::<Document>(org_membership::COLLECTION_NAME);
    memberships.insert_one(doc!{"_id":Uuid::new_v4().to_string(),"org_user_id":&org,"member_user_id":&f.owner,"role":"admin","created_at":bson::DateTime::now()}).await.unwrap();
    let mut p = plan(&f.chat.agent_id);
    p["organization_id"] = json!(org);
    let directory = |allowed: Value| {
        Mock::given(method("POST"))
            .and(path("/v1/people/workspaces"))
            .and(body_json(
                json!({"subject":f.owner,"organization_ids":[org]}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"workspaces":[],"can_create_for":allowed})),
            )
    };
    directory(json!([])).mount(&server).await;
    assert_eq!(
        propose(&f.state, &f.chat, "draft_workspace", &json!({"plan":p}))
            .await
            .unwrap_err(),
        schema::issue("organization_id", "unknown_organization")
    );
    server.reset().await;
    directory(json!([org])).mount(&server).await;
    let record = propose(&f.state, &f.chat, "draft_workspace", &json!({"plan":p}))
        .await
        .unwrap();
    let id = proposal_id(&record);
    let view = human(&f.state, person, id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(view["audience"], json!({"id":org,"name":"Test Org"}));
    memberships
        .update_one(
            doc! {"org_user_id":&org},
            doc! {"$set":{"revoked_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert_eq!(
        human(&f.state, person, id, confirm(&record, "writer"))
            .await
            .unwrap_err(),
        Error::Changed
    );
}

#[tokio::test]
async fn workspace_setup_stale_and_approved_are_readable_and_decisions_fail_closed() {
    let (f, person) = fixture().await;
    let proposal = draft(&f).await;
    let id = proposal_id(&proposal);
    for agent in ["chief", "writer"] {
        human(&f.state, person, id, confirm(&proposal, agent))
            .await
            .unwrap();
    }
    let agents = f
        .state
        .db
        .collection::<Document>(assistant_agent::COLLECTION_NAME);
    agents
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"updated_at":bson::DateTime::now()},"$inc":{"skills_revision":1_i64}},
        )
        .await
        .unwrap();
    let card = human(&f.state, person, id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(card["needs_review"], false);
    assert_eq!(card["can_approve"], true);
    let original = card["agents"][0]["mode"].as_str().unwrap();
    let next = if original == "ask_every_time" {
        "nyxmode"
    } else {
        "ask_every_time"
    };
    agents
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"access_mode_override":next}},
        )
        .await
        .unwrap();
    let stale = human(&f.state, person, id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(stale["needs_review"], true);
    assert_eq!(stale["changed_agents"], json!(["chief"]));
    assert_eq!(stale["agents"][0]["mode"], original);
    assert_eq!(stale["can_approve"], false);
    assert_eq!(
        human(&f.state, person, id, approve(&stale, true))
            .await
            .unwrap_err(),
        Error::Changed
    );
    let revised = human(&f.state, person, id, edit(&stale, stale["plan"].clone()))
        .await
        .unwrap();
    for agent in ["chief", "writer"] {
        human(&f.state, person, id, confirm(&revised, agent))
            .await
            .unwrap();
    }
    human(&f.state, person, id, approve(&revised, true))
        .await
        .unwrap();
    agents
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"access_mode_override":original}},
        )
        .await
        .unwrap();
    let approved = human(&f.state, person, id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(approved["status"], "approved");
    assert_eq!(approved["needs_review"], true);
    assert_eq!(approved["agents"][0]["mode"], next);
}

#[tokio::test]
async fn mixed_template_draft_explains_how_to_start_and_revise() {
    let (f, _) = fixture().await;
    let (reply, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__draft_workspace",
        &json!({"template_id":"private-template","version":1,"plan":plan(&f.chat.agent_id)}),
    ))
    .await;
    assert!(error);
    assert_eq!(reply["error"], "invalid");
    assert_eq!(
        reply["expected"]["allowed_fields"],
        json!(["template_id", "version"])
    );
    let fix = reply["fix"].as_str().unwrap();
    assert!(
        fix.contains("template_id") && fix.contains("version") && fix.contains("revise_workspace")
    );
    assert!(!reply.to_string().contains("private-template"));
    assert!(!reply.to_string().contains("Private launch goal"));
}

#[tokio::test]
async fn workspace_setup_diagnostics_use_only_schema_paths_and_closed_reasons() {
    let (f, _) = fixture().await;
    for (field, value, path, reason) in [
        (
            "services",
            json!([{"id":"private-value"}]),
            "agents[1].services[0]",
            "unknown_service",
        ),
        (
            "mode",
            json!("autopilot"),
            "agents[1].mode",
            "invalid_value",
        ),
        (
            "private-name",
            json!("private-value"),
            "agents[1]",
            "unknown_field",
        ),
        (
            "lead",
            json!("chief"),
            "departments[0].lead",
            "is_coordinator",
        ),
    ] {
        let mut p = plan(&f.chat.agent_id);
        if field == "lead" {
            p["departments"][0][field] = value;
        } else {
            p["agents"][1][field] = value;
        }
        let (reply, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            &f.state,
            &f.chat,
            "nyxid__draft_workspace",
            &json!({"plan":p}),
        ))
        .await;
        assert!(error);
        assert_eq!(reply["error"], "invalid");
        assert_eq!(reply["path"], path);
        assert_eq!(reply["reason"], reason);
        assert!(reply["fix"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(!reply.to_string().contains("private-"));
        match field {
            "services" => assert_eq!(reply["expected"]["required"], json!(["id"])),
            "mode" => assert_eq!(
                reply["expected"]["enum"],
                json!(["nyxmode", "ask_every_time"])
            ),
            "private-name" => assert!(
                reply["expected"]["allowed_fields"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("job"))
            ),
            "lead" => assert!(reply["fix"].as_str().unwrap().contains("coordinator")),
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn workspace_setup_bounds_open_versions_and_history() {
    let (f, person) = fixture().await;
    let record = draft(&f).await;
    let id = proposal_id(&record);
    let rows = f.state.db.collection::<Document>(COLLECTION_NAME);
    let mut head = rows.find_one(doc! {"_id":id}).await.unwrap().unwrap();
    let mut extra = vec![];
    for i in 1..=store::MAX_LIST + 1 {
        let uuid = Uuid::new_v4().to_string();
        head.insert("_id", &uuid);
        head.insert("proposal_id", &uuid);
        if i >= store::MAX_OPEN as i64 {
            head.insert("approved_at", bson::DateTime::now());
        }
        extra.push(head.clone());
    }
    rows.insert_many(extra).await.unwrap();
    let listed = human(
        &f.state,
        person,
        "",
        Request::List(f.chat.conversation_id.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        listed["proposals"].as_array().unwrap().len(),
        store::MAX_LIST as usize
    );
    assert_eq!(
        propose(
            &f.state,
            &f.chat,
            "draft_workspace",
            &json!({"plan":plan(&f.chat.agent_id)})
        )
        .await
        .unwrap_err(),
        schema::issue("plan", "draft_limit")
    );
    let mut current = store::current(&f.state.db, &f.owner, id).await.unwrap();
    current.generation = store::MAX_VERSIONS;
    assert!(matches!(
        store::save(
            &f.state,
            Actor::Human(person),
            &current,
            Write::Revision(&json!({}))
        )
        .await,
        Err(Error::Plan {
            reason: "version_limit",
            ..
        })
    ));
}

#[tokio::test]
async fn workspace_setup_human_edit_returns_the_tool_issue_at_the_selected_field() {
    use axum::{
        Json,
        body::to_bytes,
        extract::{Path, State},
        http::StatusCode,
    };
    let (f, person) = fixture().await;
    let card = draft(&f).await;
    let mut auth = test_auth_user(&f.owner);
    auth.session_id = Some(person.sid);
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1]["services"] = json!([{"id":"private-name"}]);
    let body = json!({"plan":p,"version":1,"digest":card["digest"]});
    let response = crate::handlers::assistant_workspaces::edit_proposal(
        State(f.state.clone()),
        auth,
        Path(proposal_id(&card).to_owned()),
        Ok(Json(serde_json::value::to_raw_value(&body).unwrap())),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = to_bytes(response.into_body(), 256).await.unwrap();
    let http: Value = serde_json::from_slice(&bytes).unwrap();
    let (chat, error) = tool(&f.state, &f.chat, "draft_workspace", &json!({"plan":p}))
        .await
        .unwrap();
    assert!(error);
    for reply in [&http, &chat] {
        assert_eq!(reply["error"], "invalid");
        assert_eq!(reply["path"], "agents[1].services[0]");
        assert_eq!(reply["reason"], "unknown_service");
        assert!(reply["fix"].as_str().unwrap().contains("not connected"));
        assert!(!reply.to_string().contains("private-name"));
    }
    assert_eq!(http["fix"], chat["fix"]);
}

#[tokio::test]
async fn workspace_sharing_draft_is_private_replaceable_and_never_consent() {
    let (f, person) = fixture().await;
    let state = &f.state;
    let request = |description: &str| {
        json!({
            "agent_id":f.chat.agent_id,"description":description,
            "show_skills":true,"show_model":false
        })
    };
    let list = || Request::List(f.chat.conversation_id.clone());
    for description in ["First draft", "Public role"] {
        let (response, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            state,
            &f.chat,
            "nyxid__draft_workspace_share",
            &request(description),
        ))
        .await;
        assert!(!error, "{}", response["error"]);
        assert_eq!(response["owner_review_required"], true);
        assert!(!response.to_string().contains(description));
        let cards = human(state, person, "", list()).await.unwrap();
        assert_eq!(cards["proposals"], json!([]));
        assert_eq!(cards["sharing"]["description"], description);
        assert_eq!(cards["sharing"]["show_skills"], true);
        assert_eq!(cards["sharing"]["show_model"], false);
        assert_eq!(cards["sharing"]["id"], response["draft_id"]);
        assert_eq!(cards["sharing"]["generation"], 0);
        assert!(
            store::current(&state.db, &f.owner, response["draft_id"].as_str().unwrap())
                .await
                .is_err()
        );
    }
    let rows = state.db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 1);
    let row = rows.find_one(doc! {}).await.unwrap().unwrap();
    assert!(row.contains_key("sealed") && !row.contains_key("description"));
    assert_eq!(
        state
            .db
            .collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert!(
        human(state, person, "", Request::List(Uuid::new_v4().to_string()))
            .await
            .unwrap()
            .get("sharing")
            .is_none()
    );
    for bad in [
        json!({"agent_id":"other","description":"text"}),
        json!({"agent_id":f.chat.agent_id,"show_model":"yes"}),
        json!({"agent_id":f.chat.agent_id,"description":"text","tools":"read_and_create"}),
        request(&"a".repeat(2001)),
        request("api_key=private"),
    ] {
        assert!(
            propose(state, &f.chat, "draft_workspace_share", &bad)
                .await
                .is_err()
        );
    }
    for field in ["tools", "mode"] {
        let value = if field == "tools" { "read" } else { "nyxmode" };
        let args = json!({"agent_id":f.chat.agent_id,"description":"text",(field):value});
        let Err(Error::Plan { path, reason, hint }) =
            propose(state, &f.chat, "draft_workspace_share", &args).await
        else {
            panic!("{field}")
        };
        assert_eq!((path.as_str(), reason), (field, "organization_agents_only"));
        assert_eq!(
            hint.as_deref(),
            Some(
                "Leave this out for a personal agent. Its owner chooses it in the sharing dialog."
            )
        );
    }
    flag(&f, flags::ASSISTANT_GUILD_FLAG_KEY, false).await;
    assert!(
        propose(state, &f.chat, "draft_workspace_share", &request("private"))
            .await
            .is_err()
    );
    assert!(
        human(state, person, "", list())
            .await
            .unwrap()
            .get("sharing")
            .is_none()
    );
}

pub(super) async fn earlier_share(f: &fixtures::Fixture, n: i64) -> Document {
    let now = bson::DateTime::now();
    let row = doc! {"_id":format!("share-{n}"),"user_id":&f.owner,"agent_id":&f.chat.agent_id,
    "workspace_id":format!("wsp_{n:026}"),"runtime_id":"runtime","member_id":"member","description":"First workspace","show_skills":true,
    "desired":true,"generation":n,"status":"active","may_be_live":true,"created_at":now,"updated_at":now};
    f.state
        .db
        .collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
        .insert_one(&row)
        .await
        .unwrap();
    row
}

#[tokio::test]
async fn setup_reuses_coordinator_lists_shares_and_requires_unambiguous_drafts() {
    let (mut f, person) = fixture().await;
    let server = directory_fixture(&mut f).await;
    let a = earlier_share(&f, 1).await;
    let b = earlier_share(&f, 2).await;
    wiremock::Mock::given(wiremock::matchers::path("/v1/people/workspaces"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({"can_create_for":[],
            "workspaces":[{"id":a.get_str("workspace_id").unwrap(),"name":"First","owner":{"type":"person","id":f.owner},
                "state":"active","role":"owner","entered":true}]}))).mount(&server).await;
    let inventory = propose(&f.state, &f.chat, "inspect_workspace_setup", &json!({}))
        .await
        .unwrap();
    let agent = inventory["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == f.chat.agent_id)
        .unwrap();
    assert_eq!(agent["workspaces"].as_array().unwrap().len(), 2);
    assert!(
        agent["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "First")
    );
    let mut edit = json!({"agent_id":f.chat.agent_id,"description":"New role"});
    assert!(matches!(
        propose(&f.state, &f.chat, "draft_workspace_share", &edit).await,
        Err(Error::Plan {
            reason: "choose_workspace",
            ..
        })
    ));
    edit["workspace_name"] = json!("First");
    propose(&f.state, &f.chat, "draft_workspace_share", &edit)
        .await
        .unwrap();
    let named = store::sharing(&f.state, &f.owner, &f.chat.conversation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(named["generation"], 1);
    edit.as_object_mut().unwrap().remove("workspace_name");
    edit["workspace_id"] = json!(b.get_str("workspace_id").unwrap());
    propose(&f.state, &f.chat, "draft_workspace_share", &edit)
        .await
        .unwrap();
    let draft_card = store::sharing(&f.state, &f.owner, &f.chat.conversation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(draft_card["generation"], 2);
    let reference = draft(&f).await;
    let card = human(
        &f.state,
        person,
        proposal_id(&reference),
        Request::Read(None),
    )
    .await
    .unwrap();
    assert_eq!(card["agents"][0]["ready"], true);
    assert!(card["agents"][0]["reason"].is_null());
}

#[tokio::test]
async fn workspace_stop_explained_only_for_a_visible_destination_without_a_draft() {
    use wiremock::{
        Mock, ResponseTemplate,
        matchers::{header, method, path},
    };
    let (mut f, _) = fixture().await;
    let server = directory_fixture(&mut f).await;
    let ws = format!("wsp_{:026}", 1);
    let place = json!({"id":ws,"name":"First","owner":{"type":"person","id":f.owner},
        "state":"active","revision":1,"role":"owner","entered":true});
    Mock::given(path("/v1/people/workspaces"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"workspaces":[place],"can_create_for":[]})),
        )
        .mount(&server)
        .await;
    let mut info = place;
    info["stopped"] = json!({"at":"2026-12-22T10:00:00Z","reason":"<check>","private":"discard"});
    Mock::given(method("GET"))
        .and(path(format!("/v1/workspaces/{ws}")))
        .and(header(
            "Acting-As",
            f.state.guild.as_ref().unwrap().runtime_id.as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(info))
        .expect(2)
        .mount(&server)
        .await;
    for (tool, args) in [
        ("inspect_workspace_setup", json!({"workspace_id":ws})),
        (
            "draft_workspace_share",
            json!({"workspace_id":ws,"agent_id":f.chat.agent_id,"description":"Review"}),
        ),
    ] {
        let result = propose(&f.state, &f.chat, tool, &args).await.unwrap();
        assert_eq!(
            result,
            json!({"workspace_id":ws,"stopped":true,"reason":"<check>"})
        );
    }
    assert!(
        store::sharing(&f.state, &f.owner, &f.chat.conversation_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        propose(
            &f.state,
            &f.chat,
            "inspect_workspace_setup",
            &json!({"workspace_id":format!("wsp_{:026}",2)})
        )
        .await,
        Err(Error::Refused)
    ));
    f.state.db.drop().await.unwrap();
}

async fn organization_setup() -> (
    fixtures::Fixture,
    Person,
    wiremock::MockServer,
    String,
    String,
) {
    use crate::{models::org_membership, test_utils::test_user};
    use wiremock::{
        Mock, ResponseTemplate,
        matchers::{method, path},
    };
    let (mut f, person) = fixture().await;
    let server = directory_fixture(&mut f).await;
    guild::configure_for_setup_tests(&f.state);
    guild::organization::model::default_service(&f.state).await;
    let db = &f.state.db;
    let org = Uuid::new_v4().to_string();
    let specialist = Uuid::new_v4().to_string();
    db.collection(user::COLLECTION_NAME)
        .insert_one(test_user(&org, user::UserType::Org))
        .await
        .unwrap();
    db.collection::<Document>(org_membership::COLLECTION_NAME).insert_one(doc!{"_id":Uuid::new_v4().to_string(),
        "org_user_id":&org,"member_user_id":&f.owner,"role":"admin","created_at":bson::DateTime::now()}).await.unwrap();
    for key in [
        flags::ASSISTANT_GUILD_FLAG_KEY,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        "assistant:org-agents",
    ] {
        let now = bson::DateTime::now();
        db.collection::<Document>("feature_flag_overrides")
            .insert_one(doc! {"_id":key,"flag_key":key,"target_kind":"global",
            "enabled":true,"created_at":now,"updated_at":now,"updated_by":"test"})
            .await
            .unwrap();
    }
    let agents = db.collection::<Document>(assistant_agent::COLLECTION_NAME);
    let mut agent = agents
        .find_one(doc! {"_id":&f.chat.agent_id})
        .await
        .unwrap()
        .unwrap();
    agent.extend(
        doc! {"_id":&specialist,"kind":"specialist","name":"atlas","user_id":&org,"org_user_ids":[],
        "machine_node_ids":["personal"],"saved_login_ids":["private"]},
    );
    agent.insert(
        "grants",
        bson::to_document(&assistant_agent::AgentGrants::default()).unwrap(),
    );
    agents.insert_one(agent).await.unwrap();
    Mock::given(method("POST"))
        .and(path("/v1/people/workspaces"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"workspaces":[],"can_create_for":[org]})),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    (f, person, server, org, specialist)
}

#[test]
fn workspace_role_instructions_are_private_multiline_plan_text() {
    let mut team = plan("agent");
    let baseline: Plan = serde_json::from_value(team.clone()).unwrap();
    let before = json!(baseline);
    assert!(before["agents"][1].get("instructions").is_none());
    assert_eq!(
        crate::services::assistant_continuation::canonical_digest(&before),
        "4d93690c4d4e96c72f2d3330abc83d8b53827bce5dd5d2b10a2e4467ccda10da"
    );
    for kind in ["nyxbot", "connected", "cma"] {
        let mut invalid = team.clone();
        invalid["agents"][1]["kind"] = json!(kind);
        invalid["agents"][1]["instructions"] = json!("Read the checklist.");
        let plan: Plan = serde_json::from_value(invalid).unwrap();
        assert_eq!(
            plan.validate(false),
            Err(schema::issue(
                "agents[1].instructions",
                "unsupported_settings"
            ))
        );
    }
    for count in [0, 8000, 8001] {
        team["agents"][1]["instructions"] = json!("文".repeat(count));
        let candidate: Plan = serde_json::from_value(team.clone()).unwrap();
        assert_eq!(candidate.validate(false).is_ok(), count == 8000);
    }
    let problem = plans::diagnostic("agents[1].instructions", "invalid_value");
    assert_eq!(problem["problems"][0]["expected"]["maxLength"], 8000);
    assert!(problem["problems"][0]["fix"].is_string());
    team["agents"][1]["instructions"] = json!("Check facts.\nList sources.");
    let with_text: Plan = serde_json::from_value(team).unwrap();
    with_text.validate(false).unwrap();
    assert_eq!(
        json!(with_text)["agents"][1]["instructions"],
        "Check facts.\nList sources."
    );
    assert_ne!(
        crate::services::assistant_continuation::canonical_digest(&before),
        crate::services::assistant_continuation::canonical_digest(&json!(with_text))
    );
}

#[test]
fn a_new_plan_shows_all_its_text_and_an_approved_one_keeps_its_rule() {
    let check = |field: &str, text: &str, human: bool| {
        let mut team = plan("agent");
        team["agents"][1]["instructions"] = json!("Check facts");
        team["departments"][0]["instructions"] = json!("");
        *team.pointer_mut(field).unwrap() = json!(text);
        serde_json::from_value::<Plan>(team)
            .unwrap()
            .validate(human)
    };
    let hidden = "Ship\u{200b}\u{200b}\u{200b}it";
    for (field, path) in [
        ("/name", "name"),
        ("/goal", "goal"),
        ("/agents/1/job", "agents[1].job"),
        ("/agents/1/instructions", "agents[1].instructions"),
        ("/departments/0/name", "departments[0].name"),
        ("/departments/0/instructions", "departments[0].instructions"),
    ] {
        check(field, "ภาษา\u{200b}ไทย", false).unwrap();
        assert!(
            matches!(check(field, hidden, false), Err(Error::Plan { path: p, .. }) if p == path),
            "{field}"
        );
        // Guild's own rule for a name holds in both cases.
        if !field.ends_with("name") {
            check(field, hidden, true).unwrap();
        }
    }
    assert!(check("/goal", "\u{3164}", false).is_err());
}

#[test]
fn cma_and_local_ids_are_distinct_but_a_second_copy_of_the_same_cma_agent_is_rejected() {
    let mut team = plan("agent");
    team["agents"][1] = json!({"ref":"writer","kind":"cma","id":"agent","job":"Write"});
    assert!(
        serde_json::from_value::<Plan>(team.clone())
            .unwrap()
            .validate(true)
            .is_ok()
    );
    team["agents"][0]["kind"] = json!("cma");
    assert!(
        serde_json::from_value::<Plan>(team)
            .unwrap()
            .validate(true)
            .is_err()
    );
}

#[tokio::test]
async fn mixed_workspace_rechecks_each_agent_and_keeps_cma_permission_separate_on_restart() {
    use crate::services::assistant_workspaces::operations::cma::tests::Test;

    let (f, person, server, org, specialist) = Box::pin(organization_setup()).await;
    let db = &f.state.db;
    let mut auth = test_auth_user(&f.owner);
    auth.session_id = Some(person.sid);
    flag(&f, flags::ASSISTANT_CMA_SANDBOXES_FLAG_KEY, true).await;
    let t = Test::with_session(f.state.clone(), auth, server, true, true).await;
    let specialists =
        db.collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME);
    specialists.update_one(doc!{"_id":&specialist}, doc!{"$set":{"skills":[{
        "source":"ornn","skill_id":"disabled","name":"Disabled","version":"1.0","sha256":"a".repeat(64),"disabled":true
    }]}}).await.unwrap();
    db.collection::<Document>(crate::models::api_key::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.chat.api_key_id},
            doc! {"$set":{"allow_all_services":true}},
        )
        .await
        .unwrap();
    let mut team = plan(&f.chat.agent_id);
    team["organization_id"] = json!(org);
    team["agents"][0]["access"] = json!("workspace");
    team["agents"][1] = json!({"ref":"writer","kind":"specialist","id":specialist,"job":"Write"});
    team["agents"]
        .as_array_mut()
        .unwrap()
        .push(json!({"ref":"art","kind":"cma","id":"agt_one","job":"Illustrate"}));
    team["departments"][0]["agents"] = json!(["art"]);
    let card = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":team}),
    ))
    .await
    .unwrap();
    let id = proposal_id(&card);
    let view = Box::pin(human(&f.state, person, id, Request::Read(None)))
        .await
        .unwrap();
    let agents = &view["agents"];
    assert_eq!(agents[1]["existing"]["skills"], json!([]));
    assert_eq!(agents[1]["payer"], org);
    assert_eq!(agents[1]["access"], "workspace");
    assert_eq!(agents[2]["payer"], f.owner);
    assert_eq!(agents[2]["assigners"], json!([]));
    assert!(agents[2]["organization"].is_null() && agents[2]["access"].is_null());
    for (i, name) in ["chief", "writer", "art"].iter().enumerate() {
        let Request::Confirm(mut c) = confirm(&card, name) else {
            unreachable!()
        };
        c.access = serde_json::from_value(agents[i]["access"].clone()).unwrap();
        c.publication_version = agents[i]["organization"]["version"]
            .as_str()
            .map(str::to_owned);
        let reviewed = Box::pin(human(&f.state, person, id, Request::Confirm(c)))
            .await
            .unwrap();
        assert_eq!(reviewed["can_approve"], i == 2);
    }
    let head = store::current(db, &f.owner, id).await.unwrap();
    let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    let plan: Plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    let mut run = apply::prepare(&head, &plan, person, true);
    let steps = |i| {
        run.steps
            .iter()
            .filter(move |s| s.index == Some(i) && s.kind != "department")
            .map(|s| s.kind.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(steps(1), ["agent", "consent", "share"]);
    assert_eq!(steps(2), ["cma_permission", "cma_registration"]);
    for step in &mut run.steps {
        step.result = match (step.kind.as_str(), step.index) {
            ("workspace", _) => Some(crate::services::assistant_workspaces::tests::WS.to_owned()),
            ("connection", _) => Some("connected".into()),
            ("agent", Some(1)) => Some(specialist.clone()),
            ("cma_permission", Some(2)) => Some("share".into()),
            _ => None,
        };
    }
    let mut restored = bson::from_bson(bson::to_bson(&run).unwrap()).unwrap();
    apply::wake(&mut restored, person);
    assert_eq!(
        apply::result(&restored, "cma_permission", Some(2)),
        Some("share")
    );
    assert_eq!(apply::remote(&restored, 2), None);
    let department = restored
        .steps
        .iter()
        .find(|s| s.kind == "department")
        .unwrap();
    assert_eq!(apply::dependencies(&plan, department), [1, 2]);
    let stored = specialists
        .find_one(doc! {"_id":&specialist})
        .await
        .unwrap()
        .unwrap();
    for required in [&[0][..], &[2], &[1], &[1, 2]] {
        let observed = Box::pin(inventory::check_step(
            &f.state,
            person,
            &plan,
            &payload["resolved"],
            &restored,
            required,
        ))
        .await
        .unwrap();
        if required == [1] {
            assert_eq!(observed, Some(inventory::authority(&stored)));
        } else if required == [2] {
            assert_eq!(observed, None);
        }
    }
    assert_eq!(t.grants(), 0);
}

#[tokio::test]
async fn workspace_organization_drafts_bind_the_reviewed_specialist_without_editing_its_grants() {
    let (f, person, _server, org, specialist) = Box::pin(organization_setup()).await;
    let db = &f.state.db;
    let agents = db.collection::<Document>(assistant_agent::COLLECTION_NAME);
    let services = db.collection::<Document>("downstream_services");
    let direct = doc! {"slug":crate::services::assistant_direct::DIRECT_LLM_SLUG};
    services
        .update_one(direct.clone(), doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let inventory = Box::pin(propose(
        &f.state,
        &f.chat,
        "inspect_workspace_setup",
        &json!({}),
    ))
    .await
    .unwrap();
    let listed = inventory["agents"].as_array().unwrap();
    assert!(listed.iter().any(|a| a["id"] == f.chat.agent_id));
    let unavailable = listed.iter().find(|a| a["id"] == specialist).unwrap();
    assert_eq!(unavailable["ready"], false);
    assert_eq!(
        unavailable["reason"],
        "This agent is not available right now."
    );
    assert!(unavailable["existing"].is_null());
    services
        .update_one(direct, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    let args = json!({"agent_id":specialist,"mode":"ask_every_time","tools":"read","description":"Public job"});
    let answer = Box::pin(propose(&f.state, &f.chat, "draft_workspace_share", &args))
        .await
        .unwrap();
    assert_eq!(answer["restricted_chat"], true);
    assert_eq!(answer["organization_pays"], true);
    let list = || Request::List(f.chat.conversation_id.clone());
    let draft = Box::pin(human(&f.state, person, "", list())).await.unwrap();
    assert_eq!(draft["sharing"]["organization_id"], org);
    assert_eq!(draft["sharing"]["tools"], "read");
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1] = json!({"ref":"writer","kind":"specialist","id":specialist,"job":"Write copy"});
    assert!(
        Box::pin(propose(
            &f.state,
            &f.chat,
            "draft_workspace",
            &json!({"plan":p})
        ))
        .await
        .is_err()
    );
    p["organization_id"] = json!(org);
    let mut invalid = p.clone();
    invalid["agents"][1]["instructions"] = json!("Private checklist");
    assert_eq!(
        Box::pin(propose(
            &f.state,
            &f.chat,
            "draft_workspace",
            &json!({"plan":invalid})
        ))
        .await,
        Err(schema::issue(
            "agents[1].instructions",
            "unsupported_settings"
        ))
    );
    let record = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":p}),
    ))
    .await
    .unwrap();
    let id = proposal_id(&record);
    let view = Box::pin(human(&f.state, person, id, Request::Read(None)))
        .await
        .unwrap();
    let agent = &view["agents"][1];
    assert_eq!(agent["access"], "workspace");
    assert_eq!(agent["mode"], "nyxmode");
    assert_eq!(agent["existing"]["machines"], json!([]));
    assert_eq!(agent["payer"], org);
    assert_eq!(agent["organization"]["restricted_chat"], true);
    assert!(
        Box::pin(human(&f.state, person, id, confirm(&record, "writer")))
            .await
            .is_err()
    );
    let Request::Confirm(mut c) = confirm(&record, "writer") else {
        unreachable!()
    };
    c.access = Some(crate::models::guild_share::Assignment::Workspace);
    c.publication_version = Some(
        agent["organization"]["version"]
            .as_str()
            .unwrap()
            .to_owned(),
    );
    Box::pin(human(&f.state, person, id, Request::Confirm(c)))
        .await
        .unwrap();
    p["agents"][1]["machine_ids"] = json!(["personal"]);
    assert!(
        Box::pin(propose(
            &f.state,
            &f.chat,
            "draft_workspace",
            &json!({"plan":p})
        ))
        .await
        .is_err()
    );
    agents
        .update_one(
            doc! {"_id":&specialist},
            doc! {"$inc":{"org_use_revision":1}},
        )
        .await
        .unwrap();
    let after = Box::pin(human(&f.state, person, "", list())).await.unwrap();
    assert!(after.get("sharing").is_none());
    assert_eq!(
        db.collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
            .count_documents(doc! {"agent_id":&specialist})
            .await
            .unwrap(),
        0
    );
}
