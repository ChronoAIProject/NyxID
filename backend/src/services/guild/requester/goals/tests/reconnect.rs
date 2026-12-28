use super::*;
use crate::{
    mw::auth::AuthUser,
    services::{
        assistant_workspaces::{
            self, Person,
            setup::{self, reconnect},
        },
        feature_flag_service as flags, security_readiness_service, token_service,
    },
    test_utils::test_auth_user,
};
use std::sync::Mutex;

const REQUEST: &str = "Start a goal in Test: compare the two drafts.\n保留原文。";
const DRAFT: &str = "draft_workspace_share";

pub(super) async fn directory(c: &mut Case) {
    c.state.workspaces = Some(assistant_workspaces::Config::for_test(
        c.state.guild.as_ref().unwrap().url.as_str(),
    ));
    c.state.shutdown = Default::default();
    let db = &c.state.db;
    security_readiness_service::ready_test_replica(db).await;
    setup::ensure_indexes(db).await.unwrap();
    let owner = &c.chat.user_id;
    for key in [flags::WORKSPACES_FLAG_KEY, flags::WORKSPACE_SETUP_FLAG_KEY] {
        flags::set_platform_override(
            db,
            key,
            &flags::FlagTarget::User(owner.clone()),
            true,
            owner,
        )
        .await
        .unwrap();
    }
}

async fn enable(c: &mut Case) -> AuthUser {
    directory(c).await;
    let db = &c.state.db;
    let owner = &c.chat.user_id;
    let mut auth = test_auth_user(owner);
    let session = token_service::create_session(db, owner, None, None)
        .await
        .unwrap();
    auth.session_id = Some(session.session_id.parse().unwrap());
    auth
}

async fn sync(c: &Case) {
    c.share(doc! {"$currentDate":{"due_at":true}}).await;
    assert!(guild::publish_one(&c.state).await.unwrap());
}

/// The one event about a removal that a product without `workspace_read` gets.
async fn removed(c: &Case, n: usize) {
    use guild_client::contract::signing::{ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER};
    c.remote.archived_agent.store(true, SeqCst);
    let config = c.state.guild.as_ref().unwrap();
    let (workspace, agent) = (id("wsp"), id("agt"));
    let kind = "agent.updated";
    let bytes = json!([{
        "specversion":"1.0","id":format!("evt_{n:026}"),"source":format!("/v1/workspaces/{workspace}"),
        "type":kind,"subject":agent,"time":"2026-12-22T10:00:00.123Z","datacontenttype":"application/json",
        "dataschema":format!("{}/{kind}.json", guild_client::contract::event::SCHEMA_BASE),
        "workspaceid":workspace,"sequence":format!("{n:019}"),"actortype":"member","actorid":format!("mem_{:026}", 2),
        "data":{"id":agent,"revision":n,"fields":["state"],"runtime_id":config.runtime_id,
            "external_id":c.chat.agent_id,"state":"archived"}
    }])
    .to_string()
    .into_bytes();
    let delivery = format!("dlv_{n:026}");
    let now = chrono::Utc::now().timestamp();
    let mut headers = axum::http::HeaderMap::new();
    let tag = config.signing_secrets[0].sign(&delivery, now, &bytes);
    headers.insert(ID_HEADER, delivery.parse().unwrap());
    headers.insert(TIMESTAMP_HEADER, now.into());
    headers.insert(SIGNATURE_HEADER, tag.parse().unwrap());
    assert!(
        guild::ingress::receive(&c.state.db, config, &headers, &bytes)
            .await
            .is_ok()
    );
}

async fn share(c: &Case) -> Share {
    registration::current(&c.state.db, &c.chat.user_id, &c.chat.agent_id, &id("wsp"))
        .await
        .unwrap()
        .unwrap()
}

fn draft(c: &Case) -> Value {
    json!({"agent_id":c.chat.agent_id,"workspace_id":id("wsp"),"reconnect":true})
}

async fn problem(c: &Case, reason: &str) {
    let reply = c.ok(LIST, &json!({})).await;
    let issue = &reply["sharing_issues"][0];
    assert_eq!(issue["reason"], reason, "{reply}");
    assert_eq!(issue["reconnect"], reason == "reconnect");
    assert!(issue["message"].as_str().unwrap().len() > 24);
    if reason == "membership" {
        assert!(reply["workspaces"].as_array().unwrap().is_empty());
    } else {
        // The person can still read while a share needs repair.
        assert_eq!(reply["workspaces"][0]["can_start_goal"], false);
    }
}

#[derive(Default)]
struct Chat(Mutex<Option<AssistantConversation>>);
#[async_trait::async_trait]
impl reconnect::Driver for Chat {
    async fn resume(&self, state: &AppState, ticket: reconnect::Resume) -> AppResult<()> {
        let owner = ticket.owner().to_owned();
        let start = ticket.clone().start();
        let thread = Box::pin(chat::begin_turn(
            &state.db,
            &owner,
            &start,
            &state.encryption_keys,
        ))
        .await?;
        assert_eq!(chat::turn_input(&thread, &start), REQUEST);
        assert!(start.note.as_ref().unwrap().contains("unfinished"));
        assert!(self.0.lock().unwrap().replace(thread).is_none());
        assert!(
            Box::pin(chat::begin_turn(
                &state.db,
                &owner,
                ticket.start(),
                &state.encryption_keys
            ))
            .await
            .is_err()
        );
        Ok(())
    }
}

#[tokio::test]
async fn leave_rejoin_review_and_continue_the_original_goal_once() {
    scenario_with(REQUEST, async |c| {
        let auth = enable(c).await;
        let person = Person::authenticated(&auth).unwrap();
        c.remote.departed.store(true, SeqCst);
        sync(c).await;
        assert!(share(c).await.status == guild_share::Status::Blocked);
        problem(c, "membership").await;
        c.remote.new_member.store(true, SeqCst);
        c.remote.departed.store(false, SeqCst);
        sync(c).await;
        let before = share(c).await;
        assert!(before.status == guild_share::Status::Retrying);
        problem(c, "reconnect").await;
        let board = guild::sharing::board(&c.state, &c.chat.user_id, &id("wsp"))
            .await
            .unwrap();
        assert_eq!(board[0]["reason"], "reconnect");
        let mut widened = draft(c);
        widened["access"] = json!("workspace");
        assert!(c.call(DRAFT, &widened).await.1);
        let proposal = c.ok(DRAFT, &draft(c)).await;
        assert_eq!(proposal["owner_review_required"], true);
        c.settle().await;
        let card = setup::human(
            &c.state,
            person,
            "",
            setup::Request::List(c.chat.conversation_id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(card["sharing"]["workspace_id"], id("wsp"));
        assert_eq!(card["sharing"]["id"], proposal["draft_id"]);
        assert_eq!(card["sharing"]["reconnect"], true);
        assert!(!card.to_string().contains("compare the two drafts"));
        assert_eq!(share(c).await.member_id, before.member_id);
        let save = || {
            serde_json::from_value(
                json!({"workspace_id":id("wsp"),"generation":before.generation,
            "reconnect_draft":proposal["draft_id"]}),
            )
            .unwrap()
        };
        registration::update(&c.state, &auth, &c.chat.agent_id, Some(save()))
            .await
            .unwrap();
        assert!(
            registration::update(&c.state, &auth, &c.chat.agent_id, Some(save()))
                .await
                .is_err()
        );
        assert!(guild::publish_one(&c.state).await.unwrap());
        let after = share(c).await;
        assert_ne!(before.member_id, after.member_id);
        assert_eq!(after.generation, before.generation + 1);
        assert!(after.status == guild_share::Status::Active);
        let model = Chat::default();
        // A temporary stop after publication must preserve the request.
        c.remote.stopped.store(true, SeqCst);
        Box::pin(reconnect::sweep(&c.state, &model)).await.unwrap();
        assert!(model.0.lock().unwrap().is_none());
        c.remote.stopped.store(false, SeqCst);
        let drafts = c.state.db.collection::<Document>(crate::models::workspace_proposal::COLLECTION_NAME);
        let saved = doc! {"_id":proposal["draft_id"].as_str().unwrap(),"reconnect.generation":after.generation};
        assert_eq!(drafts.update_one(saved.clone(), doc!{"$currentDate":{"reconnect.due_at":true}})
            .await.unwrap().matched_count, 1);
        Box::pin(reconnect::sweep(&c.state, &model)).await.unwrap();
        assert!(drafts.find_one(saved).await.unwrap().is_none());
        c.thread = model.0.lock().unwrap().take().expect("continued");
        c.chat = Box::pin(acks::chat_for_conversation(&c.state.db, &c.thread))
            .await
            .unwrap()
            .unwrap();
        let mut args = c.goal().await;
        args["goal"] = json!("Compare the two drafts");
        let result = c.ok(CREATE, &args).await;
        assert_eq!(result["created"], true);
        let link = links(&c.state.db)
            .find_one(doc! {"user_id":&c.chat.user_id,"phase":"linked","item":id("wrk")})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(link.member_id, after.member_id);
        assert_eq!(link.generation, after.generation);
        c.settle().await;
        Box::pin(reconnect::sweep(&c.state, &model)).await.unwrap();
        assert!(model.0.lock().unwrap().is_none());
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
    })
    .await
}

#[tokio::test]
async fn sharing_reasons_follow_reinvite_role_organization_archive_and_stop() {
    scenario_with(REQUEST, async |c| {
        let auth = enable(c).await;
        c.remote.departed.store(true, SeqCst);
        sync(c).await;
        c.remote.departed.store(false, SeqCst);
        // No delivery after a re-invitation. A retained membership can be used again.
        problem(c, "reconnect").await;
        c.remote.organization_lost.store(true, SeqCst);
        problem(c, "membership").await;
        assert_ne!(c.ok(DRAFT, &draft(c)).await["owner_review_required"], true);
        c.remote.organization_lost.store(false, SeqCst);
        problem(c, "reconnect").await;
        c.remote.viewer.store(true, SeqCst);
        problem(c, "viewer").await;
        assert_eq!(c.ok(DRAFT, &draft(c)).await["reason"], "viewer");
        let save =
            || serde_json::from_value(json!({"workspace_id":id("wsp"),"generation":1})).unwrap();
        assert!(
            registration::update(&c.state, &auth, &c.chat.agent_id, Some(save()))
                .await
                .is_err()
        );
        c.remote.viewer.store(false, SeqCst);
        c.remote.archived_workspace.store(true, SeqCst);
        let list = c.ok(LIST, &json!({})).await;
        assert_eq!(list["workspaces"], json!([]));
        assert!(list.get("sharing_issues").is_none());
        let archived = c.ok(LIST, &json!({"include_archived":true})).await;
        assert_eq!(archived["workspaces"][0]["state"], "archived");
        assert_eq!(c.ok(DRAFT, &draft(c)).await["reason"], "archived");
        c.remote.archived_workspace.store(false, SeqCst);
        c.remote.stopped.store(true, SeqCst);
        problem(c, "stopped").await;
        assert_eq!(c.ok(DRAFT, &draft(c)).await["reason"], "stopped");
        c.remote.stopped.store(false, SeqCst);
        sync(c).await;
        assert!(share(c).await.status == guild_share::Status::Active);
        c.goal().await;
        c.remote.stopped.store(true, SeqCst);
        let list = c.ok(LIST, &json!({})).await;
        let place = &list["workspaces"][0];
        assert_eq!(place["stopped"], true);
        assert!(place.get("goal_recipient").is_none());
        assert!(list.get("goal_tools").is_none());
        assert_eq!(place["can_start_goal"], false);
        assert!(place["workspace"].is_string());
        assert!(list.get("sharing_issues").is_none());
        c.remote.stopped.store(false, SeqCst);
        *c.remote.workspace_org.lock().unwrap() = Some("organization".into());
        c.remote.organization_lost.store(true, SeqCst);
        problem(c, "membership").await;
        c.remote.organization_lost.store(false, SeqCst);
        c.goal().await;
    })
    .await
}

#[tokio::test]
async fn withdrawn_share_invalidates_a_reconnect_card_and_never_returns() {
    scenario_with(REQUEST, async |c| {
        let auth = enable(c).await;
        c.remote.departed.store(true, SeqCst);
        sync(c).await;
        c.remote.departed.store(false, SeqCst);
        let draft_id = c.ok(DRAFT, &draft(c)).await["draft_id"].clone();
        let old = share(c).await;
        registration::withdraw(
            &c.state,
            &auth,
            &c.chat.agent_id,
            id("wsp").try_into().unwrap(),
            old.generation,
        )
        .await
        .unwrap();
        sync(c).await;
        sync(c).await;
        assert!(!share(c).await.desired);
        assert!(share(c).await.status == guild_share::Status::Archived);
        let save = serde_json::from_value(json!({"workspace_id":id("wsp"),
            "generation":old.generation,"reconnect_draft":draft_id}))
        .unwrap();
        assert!(
            registration::update(&c.state, &auth, &c.chat.agent_id, Some(save))
                .await
                .is_err()
        );
        assert!(c.call(DRAFT, &draft(c)).await.1);
        let found = c.ok(LIST, &json!({})).await;
        assert!(found.get("sharing_issues").is_none());
        assert_eq!(found["workspaces"][0]["name"], "Test");
        assert_eq!(found["workspaces"][0]["can_start_goal"], false);
    })
    .await
}

#[tokio::test]
async fn withdrawing_after_save_cancels_the_unfinished_goal() {
    scenario_with(REQUEST, async |c| {
        let auth = enable(c).await;
        c.remote.new_member.store(true, SeqCst);
        // The local row still says active because the leave delivery was lost.
        problem(c, "reconnect").await;
        let old = share(c).await;
        let draft_id = c.ok(DRAFT, &draft(c)).await["draft_id"].clone();
        c.settle().await;
        let save = serde_json::from_value(json!({"workspace_id":id("wsp"),
            "generation":old.generation,"reconnect_draft":draft_id}))
        .unwrap();
        registration::update(&c.state, &auth, &c.chat.agent_id, Some(save))
            .await
            .unwrap();
        sync(c).await;
        let next = share(c).await;
        assert!(next.status == guild_share::Status::Active);
        registration::withdraw(
            &c.state,
            &auth,
            &c.chat.agent_id,
            id("wsp").try_into().unwrap(),
            next.generation,
        )
        .await
        .unwrap();
        let model = Chat::default();
        Box::pin(reconnect::sweep(&c.state, &model)).await.unwrap();
        assert!(model.0.lock().unwrap().is_none());
        assert!(c.remote.created.lock().unwrap().is_empty());
        assert!(!share(c).await.desired);
    })
    .await
}

#[tokio::test]
async fn withdrawal_after_a_missed_leave_clears_the_old_publication() {
    scenario_with(REQUEST, async |c| {
        let auth = enable(c).await;
        c.remote.new_member.store(true, SeqCst);
        let old = share(c).await;
        assert!(old.may_be_live);
        registration::withdraw(
            &c.state,
            &auth,
            &c.chat.agent_id,
            id("wsp").try_into().unwrap(),
            old.generation,
        )
        .await
        .unwrap();
        sync(c).await;
        let gone = share(c).await;
        assert!(!gone.desired && !gone.may_be_live);
        assert!(gone.status == guild_share::Status::Archived);
        assert_eq!(gone.member_id, old.member_id);
    })
    .await
}

#[tokio::test]
async fn a_returning_member_with_the_same_id_reviews_the_archived_agent_once() {
    scenario_with(REQUEST, async |c| {
        let auth = enable(c).await;
        let old = share(c).await;
        c.remote.departed.store(true, SeqCst);
        removed(c, 1).await;
        assert!(share(c).await.status == guild_share::Status::Pending);
        assert!(guild::publish_one(&c.state).await.unwrap());
        let gone = share(c).await;
        assert!(gone.status == guild_share::Status::Blocked && !gone.may_be_live);
        assert_eq!(gone.ended_generation, Some(old.generation));
        problem(c, "membership").await;
        c.remote.departed.store(false, SeqCst);
        problem(c, "reconnect").await;
        // A restart or a later directory change never restores the agent.
        for _ in 0..2 {
            sync(c).await;
            assert!(share(c).await.status == guild_share::Status::Blocked);
            assert!(c.remote.archived_agent.load(SeqCst));
        }
        problem(c, "reconnect").await;
        let draft_id = c.ok(DRAFT, &draft(c)).await["draft_id"].clone();
        c.settle().await;
        let save = serde_json::from_value(json!({"workspace_id":id("wsp"),
            "generation":gone.generation,"reconnect_draft":draft_id}))
        .unwrap();
        registration::update(&c.state, &auth, &c.chat.agent_id, Some(save))
            .await
            .unwrap();
        assert!(guild::publish_one(&c.state).await.unwrap());
        let back = share(c).await;
        assert!(back.status == guild_share::Status::Active && back.may_be_live);
        assert_eq!(back.member_id, old.member_id);
        assert_eq!(back.remote_id, old.remote_id);
        assert!(!c.remote.archived_agent.load(SeqCst));
        let model = Chat::default();
        Box::pin(reconnect::sweep(&c.state, &model)).await.unwrap();
        assert!(model.0.lock().unwrap().is_some());
        // A delayed copy of the old news finds the agent active.
        removed(c, 2).await;
        c.remote.archived_agent.store(false, SeqCst);
        assert!(guild::publish_one(&c.state).await.unwrap());
        assert!(share(c).await.status == guild_share::Status::Active);
    })
    .await
}

#[tokio::test]
async fn a_removal_noticed_only_after_the_return_still_needs_a_review() {
    scenario_with(REQUEST, async |c| {
        enable(c).await;
        // The event was lost, or arrived when the person was already back.
        c.remote.archived_agent.store(true, SeqCst);
        sync(c).await;
        let row = share(c).await;
        assert!(row.status == guild_share::Status::Blocked);
        assert!(c.remote.archived_agent.load(SeqCst));
        problem(c, "reconnect").await;
    })
    .await
}

#[tokio::test]
async fn organization_reconnect_requires_admin_and_resumes_only_the_personal_request() {
    organization_reconnect(false).await;
}
#[tokio::test]
async fn organization_reconnect_cannot_restart_a_handoff_waiting_for_credit() {
    organization_reconnect(true).await;
}
async fn organization_reconnect(handed_off: bool) {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, remote, server) =
                    guild::worker::tests::organization::fixture().await;
                let db = state.db.clone();
                guild::organization::configure(&state.guild.as_ref().unwrap().runtime_id);
                let agent = remote.agent.lock().unwrap().clone();
                let owner = guild::sync::tests::reviewer(&db, &remote, &org, "admin").await;
                let editor = guild::sync::tests::reviewer(&db, &remote, &org, "member").await;
                let mut input = assistant_team::event_turn("");
                input.origin = TurnOrigin::User;
                input.conversation_id = None;
                input.text = REQUEST.into();
                input.owner_instruction_source =
                    Some(chat::OwnerInstructionSource::FirstPartyOwner);
                let thread = Box::pin(chat::begin_turn(&db, &owner, input, &state.encryption_keys))
                    .await
                    .unwrap();
                let chat = Box::pin(acks::chat_for_conversation(&db, &thread))
                    .await
                    .unwrap()
                    .unwrap();
                let mut c = Case {
                    state,
                    thread,
                    chat,
                    remote,
                    server,
                };
                let auth = enable(&mut c).await;
                let ws = id("wsp");
                let before = registration::current(&db, &org, &agent, &ws)
                    .await
                    .unwrap()
                    .unwrap();
                guild::organization::confirmation(&db, &before)
                    .await
                    .unwrap();
                db.collection::<Document>(guild_share::COLLECTION_NAME)
                    .update_one(
                        doc! {"_id":&before.id},
                        doc! {"$currentDate":{"due_at":true}},
                    )
                    .await
                    .unwrap();
                assert!(guild::publish_one(&c.state).await.unwrap());
                let after = registration::current(&db, &org, &agent, &ws)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    after.organization.as_ref().unwrap().requires_confirmation
                        && !after.may_be_live
                );
                let problems = guild::sharing::organization_issues(&c.state, &editor, &ws, &org)
                    .await
                    .unwrap();
                assert_eq!(problems[0]["reason"], "administrator");
                let problems = guild::sharing::organization_issues(&c.state, &owner, &ws, &org)
                    .await
                    .unwrap();
                assert_eq!(problems[0]["reason"], "confirmation");
                let proposal = c
                    .ok(
                        DRAFT,
                        &json!({"workspace_id":ws,"agent_id":agent,"reconnect":true}),
                    )
                    .await;
                assert_eq!(proposal["continue_after_save"], true);
                c.settle().await;
                let policy = registration::get(&db, &auth, &agent)
                    .await
                    .unwrap()
                    .organization
                    .unwrap();
                let choose = || {
                    Some(
                        serde_json::from_value(
                            json!({"workspace_id":ws,"generation":before.generation,
            "reconnect_draft":proposal["draft_id"],"organization":{"version":policy.version,
            "confirm_publication":true,"mode":"nyxmode"}}),
                        )
                        .unwrap(),
                    )
                };
                assert!(
                    registration::update(&c.state, &test_auth_user(&editor), &agent, choose())
                        .await
                        .is_err()
                );
                Box::pin(registration::update(&c.state, &auth, &agent, choose()))
                    .await
                    .unwrap();
                assert!(guild::publish_one(&c.state).await.unwrap());
                let current = registration::current(&db, &org, &agent, &ws)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    current.status == guild_share::Status::Active && current.member_id.is_empty()
                );
                assert!(
                    registration::current(&db, &owner, &agent, &ws)
                        .await
                        .unwrap()
                        .is_none()
                );
                if handed_off {
                    db.collection::<Document>(crate::models::guild_link::COLLECTION_NAME).insert_one(doc!{
                        "_id":"dispatched","conversation_id":&c.thread.id,"turn_id":&c.chat.turn_id,"user_id":&owner,
                        "phase":"linked","workspace_id":&ws,"item":"child"
                    }).await.unwrap();
                    db.collection::<Document>(crate::models::guild_run::COLLECTION_NAME).insert_one(doc!{
                        "_id":"waiting","item":"child","owner_kind":"organization","user_id":&org,
                        "workspace_id":&ws,"phase":"waiting","credit_wait":true
                    }).await.unwrap();
                    let model=Chat::default();
                    let _=Box::pin(reconnect::sweep(&c.state,&model)).await;
                    assert!(model.0.lock().unwrap().is_none());
                    assert!(db.collection::<Document>(crate::models::guild_run::COLLECTION_NAME)
                        .find_one(doc!{"_id":"waiting","credit_wait":true,"user_id":&org}).await.unwrap().is_some());
                    c.server.abort();db.drop().await.unwrap();
                    return;
                }
                let model = Chat::default();
                Box::pin(reconnect::sweep(&c.state, &model)).await.unwrap();
                let resumed = model
                    .0
                    .lock()
                    .unwrap()
                    .take()
                    .expect("one private continuation");
                assert_eq!(resumed.user_id, owner);
                assert_eq!(resumed.id, c.thread.id);
                assert!(resumed.guild_run_id.is_none());
                assert!(
                    guild::worker::execution_share(&db, &resumed, None)
                        .await
                        .is_err()
                );
                Box::pin(reconnect::sweep(&c.state, &model)).await.unwrap();
                assert!(model.0.lock().unwrap().is_none());
                c.server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn owner_can_hand_off_an_external_reference_from_the_live_workspace_list() {
    const REQUEST: &str = "In Test, give the coder Example/Project#42.";
    scenario_with(REQUEST, async |c| {
        directory(c).await;
        *c.remote.coordinator.lock().unwrap() = Some(id("agt"));
        let listed = c.ok(LIST, &json!({})).await;
        let place = &listed["workspaces"][0];
        assert_eq!(place["stopped"], false);
        assert_eq!(place["goal_recipient"], place["this_agent"]);
        assert_eq!(place["can_start_goal"], true);
        let tools = &listed["goal_tools"];
        for name in ["guild_list_agents", CREATE] {
            assert_eq!(
                tools[format!("nyxid__{name}")]["required"],
                schema(name)["required"]
            );
        }
        let create = &tools["nyxid__guild_create_work"];
        assert_eq!(
            create["goal"],
            schema(CREATE)["properties"]["goal"]["description"]
        );
        assert_eq!(create["named_agent_in"], "goal");
        assert_eq!(create["external_reference_in"], "goal");
        assert_eq!(create["external_read_required"], false);
        let args =
            json!({"workspace":place["workspace"],"title":"Example/Project#42","goal":REQUEST});
        assert_eq!(c.ok(CREATE, &args).await["created"], true);
        let sent = c.remote.created.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1["goal"], REQUEST);
        assert_eq!(sent[0].1["assignee"]["id"], id("agt"));
    })
    .await;
}
