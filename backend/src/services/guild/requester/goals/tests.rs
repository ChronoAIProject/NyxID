use super::*;
use crate::{
    handlers::assistant_team,
    services::{
        assistant_account_tools, assistant_acknowledgement_service as acks,
        assistant_team_tools as tools,
        guild::{
            self,
            sync::tests::fixture,
            worker::tests::{Driver, Remote, id, party, push, work},
        },
        mcp_service,
    },
};
use std::sync::{Arc, atomic::Ordering::SeqCst};

struct Case {
    state: AppState,
    thread: AssistantConversation,
    chat: ChatAuthority,
    remote: Arc<Remote>,
    server: tokio::task::JoinHandle<()>,
}

async fn scenario(f: impl AsyncFnOnce(&Case)) {
    registration::TEST_READY
        .scope((), async {
            crate::test_utils::init_test_audit_chain_hmac_key();
            let (state, owner, remote, server) = fixture().await;
            let mut input = crate::handlers::assistant_team::event_turn("");
            input.origin = TurnOrigin::User;
            input.conversation_id = None;
            input.text = "Private request".into();
            input.owner_instruction_source = Some(chat::OwnerInstructionSource::FirstPartyOwner);
            let thread = Box::pin(chat::begin_turn(
                &state.db,
                &owner,
                input,
                &state.encryption_keys,
            ))
            .await
            .unwrap();
            let chat = Box::pin(acks::chat_for_conversation(&state.db, &thread))
                .await
                .unwrap()
                .unwrap();
            let c = Case {
                state,
                thread,
                chat,
                remote,
                server,
            };
            Box::pin(f(&c)).await;
            c.server.abort();
            c.state.db.drop().await.unwrap();
        })
        .await;
}

fn other() -> String {
    format!("agt_{:026}", 2)
}

impl Case {
    async fn call(&self, name: &str, args: &Value) -> (Value, bool) {
        Box::pin(assistant_team::execute_tool(
            &self.state,
            &self.chat,
            &format!("nyxid__{name}"),
            args,
        ))
        .await
    }
    async fn ok(&self, name: &str, args: &Value) -> Value {
        let (data, error) = self.call(name, args).await;
        assert!(
            !error,
            "{name} failed with {} {}",
            data["error"], data["message"]
        );
        data
    }
    async fn goal(&self) -> Value {
        let listed = self.ok(LIST, &json!({})).await;
        assert_eq!(listed["partial"], false);
        assert_eq!(listed["workspaces"][0]["name"], "Test");
        json!({"workspace":listed["workspaces"][0]["workspace"],"title":"Compare","goal":"Compare both approaches","criteria":["Give evidence"]})
    }
    async fn settle(&self) {
        let result = chat::TurnResult {
            text: "Accepted".into(),
            session_id: None,
            response_id: None,
            error: None,
        };
        Box::pin(chat::finish_turn(
            &self.state.db,
            &self.thread,
            &self.chat.api_key_id,
            &Uuid::new_v4().to_string(),
            &result,
        ))
        .await
        .unwrap();
    }
    fn set(&self, path: &str, data: Value) {
        self.remote
            .ask_data
            .lock()
            .unwrap()
            .insert(format!("/v1/workspaces/{}/{path}", id("wsp")), data);
    }
    async fn share(&self, change: Document) {
        self.state
            .db
            .collection::<Document>(guild_share::COLLECTION_NAME)
            .update_one(doc! {"agent_id":&self.chat.agent_id}, change)
            .await
            .unwrap();
    }
    fn team(&self) {
        let agent = json!({"id":id("agt"),"name":"Ada","revision":1,"runtime_id":self.state.guild.as_ref().unwrap().runtime_id,
            "runtime_name":"local","external_id":"private","state":"active","enabled":true,"connected":true,
            "department_count":0,"department_ids":[],"capabilities":["Research"],"active_runs":1,"max_concurrent_runs":1});
        self.set("team",json!({"coordinator":self.remote.coordinator.lock().unwrap().clone(),"agents":[agent],"departments":[],
            "as_of":"0000000000000000001","partial":false}));
        self.set("asks",json!({"items":[{"id":id("ask"),"work_item_id":id("wrk"),"revision":1,"state":"open","from":party(),
            "to":{"type":"member","id":id("mem")},"body":{"kind":"question","text":"Which option?","choices":[]},"created_at":Utc::now().to_rfc3339()}]}));
    }
}

#[test]
fn native_contract_is_closed_and_only_creation_changes_work() {
    use acks::OwnerActionClass::{Change, Read};
    assert!(
        crate::services::security_readiness_service::CAPABILITIES.contains(&guild::GOALS_READINESS)
    );
    for name in TOOLS {
        let full = format!("nyxid__{name}");
        assert!(tools::is_team_tool(&full) && tools::is_agent_tool(name));
        let read = *name != CREATE;
        assert_eq!(
            acks::known_action_class(&full, &json!({})),
            Some(if read { Read } else { Change })
        );
        assert_eq!(
            mcp_service::tool_annotations(&full, &[]).unwrap()["readOnlyHint"],
            read
        );
        assert!(
            !mcp_service::tool_title(&full, &[])
                .unwrap()
                .to_lowercase()
                .contains("guild")
        );
        assert!(!tools::description(name).contains("Guild"));
    }
    let base = json!({"workspace":"a".repeat(64),"title":"One","goal":"A goal"});
    tools::validate(CREATE, &base).unwrap();
    for key in [
        "workspace_id",
        "creator_ref",
        "follows_id",
        "originator_subject",
        "parent_id",
        "run_id",
        "owner",
        "route",
        "token",
        "input",
    ] {
        let mut changed = base.clone();
        changed[key] = json!("outside");
        assert!(tools::validate(CREATE, &changed).is_err());
    }
    for invalid in [
        json!({"limit":26}),
        json!({"limit":0}),
        json!({"status":"completed"}),
    ] {
        let mut args = invalid;
        args["workspace"] = base["workspace"].clone();
        assert!(tools::validate("guild_list_open_work", &args).is_err());
    }
    assert!(
        tools::validate(
            "guild_get_work",
            &json!({"workspace":"a".repeat(64),"item":"../another"})
        )
        .is_err()
    );
}

#[tokio::test]
async fn c52_distinguishes_empty_incomplete_and_inaccessible() {
    scenario(async |c| {
        let args = c.goal().await;
        c.share(doc! {"$set":{"status":"pending"}}).await;
        let missing = c.ok(LIST, &json!({})).await;
        assert_eq!(missing["partial"], true);
        assert!(!missing["instructions"].as_str().unwrap().contains("Offer"));
        assert!(c.call(CREATE, &args).await.1);
        c.share(doc! {"$set":{"desired":false}}).await;
        let empty = c.ok(LIST, &json!({})).await;
        assert_eq!(empty["workspaces"], json!([]));
        assert_eq!(empty["partial"], false);
        assert!(empty["instructions"].as_str().unwrap().contains("Offer"));
        assert_eq!(visible(&c.state.db, &c.chat).await.unwrap(), [LIST]);
        let mut offline = c.state.clone();
        offline.guild = None;
        assert!(prepare(&offline, &c.chat, LIST, &json!({})).await.is_err());
        assert!(c.remote.created.lock().unwrap().is_empty());
    })
    .await
}

#[tokio::test]
async fn two_workspaces_route_only_to_the_selection_and_withdraw_independently() {
    scenario(async |c| {
        let user = &c.chat.user_id;
        let agent = &c.chat.agent_id;
        let auth = crate::test_utils::test_auth_user(user);
        let second = format!("wsp_{:026}", 2);
        let choice = serde_json::from_value(json!({"workspace_id":second})).unwrap();
        registration::update(&c.state, &auth, agent, Some(choice))
            .await
            .unwrap();
        assert!(guild::publish_one(&c.state).await.unwrap());

        let listed = c.ok(LIST, &json!({})).await;
        let rows = listed["workspaces"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(listed["partial"], false);
        assert!(
            listed["instructions"]
                .as_str()
                .unwrap()
                .contains("Ask which")
        );
        let first = &rows.iter().find(|v| v["name"] == "Test").unwrap()["workspace"];
        let selected = &rows.iter().find(|v| v["name"] == "Studio").unwrap()["workspace"];
        assert_ne!(selected, first);
        let mut goal = json!({"title":"Report","goal":"Compare both drafts"});
        assert!(c.call(CREATE, &goal).await.1);
        assert!(c.remote.created.lock().unwrap().is_empty());
        goal["workspace"] = selected.clone();
        let reply = c.ok(CREATE, &goal).await;
        assert!(
            reply["map_url"]
                .as_str()
                .unwrap()
                .contains(&format!("workspace={second}&"))
        );
        assert_eq!(
            c.remote.returned.lock().unwrap().as_ref().unwrap()["workspace_id"],
            second
        );
        goal["workspace"] = first.clone();
        assert!(c.call(CREATE, &goal).await.1);
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);

        let original = registration::current(&c.state.db, user, agent, &id("wsp"))
            .await
            .unwrap()
            .unwrap();
        registration::withdraw(
            &c.state,
            &auth,
            agent,
            id("wsp").try_into().unwrap(),
            original.generation,
        )
        .await
        .unwrap();
        let remaining = c.ok(LIST, &json!({})).await;
        assert_eq!(remaining["workspaces"].as_array().unwrap().len(), 1);
        assert_eq!(&remaining["workspaces"][0]["workspace"], selected);
        assert!(
            c.call("guild_list_open_work", &json!({"workspace":first}))
                .await
                .1
        );
        let visible = c
            .ok("guild_list_open_work", &json!({"workspace":selected}))
            .await;
        assert_eq!(visible["items"], json!([]));
    })
    .await
}

#[tokio::test]
async fn offline_coordinator_accepts_queued_work_but_stopped_coordinator_cannot() {
    scenario(async |c| {
        *c.remote.coordinator.lock().unwrap() = Some(other());
        c.remote.offline_target.store(true, SeqCst);
        let args = c.goal().await;
        c.remote.stopped_target.store(true, SeqCst);
        assert!(c.call(CREATE, &args).await.1);
        assert!(c.remote.created.lock().unwrap().is_empty());
        c.remote.stopped_target.store(false, SeqCst);
        let result = c.ok(CREATE, &args).await;
        assert_eq!(result["created"], true);
        assert_eq!(result["waiting_for_agent"], true);
        assert_eq!(result["status"], "queued");
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
    })
    .await
}

#[tokio::test]
async fn reserved_assignment_refused_once_and_explained_in_the_creating_chat() {
    for stopped in [false, true] {
        scenario(async |c| {
            *c.remote.coordinator.lock().unwrap() = Some(other());
            c.remote.foreign_target.store(true, SeqCst);
            c.remote.open_target.store(true, SeqCst);
            let args = c.goal().await;
            let prepared = prepare(&c.state, &c.chat, CREATE, &args).await.unwrap();
            let link = Box::pin(create::reserve(
                &c.state,
                &c.thread,
                prepared.request.unwrap(),
            ))
            .await
            .unwrap();
            c.settle().await;
            c.remote.open_target.store(false, SeqCst);
            c.remote.stopped_target.store(stopped, SeqCst);
            let db = &c.state.db;
            let runtime = &c.state.guild.as_ref().unwrap().runtime_id;
            let job = acquire(db, runtime).await.unwrap().unwrap();
            let reads = c.remote.team_reads.load(SeqCst);
            Box::pin(drive(&c.state, db, job.clone(), &Driver::default())).await;
            let row = links(db)
                .find_one(doc! {"_id":link})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.phase, "ended");
            assert_eq!(
                row.reason.as_deref(),
                Some(if stopped {
                    "target_stopped"
                } else {
                    "giver_refused"
                })
            );
            assert!(row.sealed.is_none());
            assert!(acquire(db, runtime).await.unwrap().is_none());
            assert!(c.remote.created.lock().unwrap().is_empty());
            assert_eq!(c.remote.team_reads.load(SeqCst), reads + 1);
            let message = create::refusal(row.reason.as_deref()).unwrap();
            store::refuse(db, &job, row.reason.as_deref().unwrap(), false)
                .await
                .unwrap();
            assert_eq!(
                db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
                    .count_documents(
                        doc! {"user_id":&c.chat.user_id,"conversation_id":&c.chat.conversation_id,
                        "turn_id":&row.turn_id,"role":"event","text":message}
                    )
                    .await
                    .unwrap(),
                1
            );
        })
        .await;
    }
}

#[tokio::test]
async fn external_coordinator_requires_access_and_never_receives_private_chat_or_credentials() {
    for org in [false, true] {
        scenario(async |c| {
            *c.remote.coordinator.lock().unwrap() = Some(other());
            c.remote.foreign_target.store(true, SeqCst);
            c.remote.organization_target.store(org, SeqCst);
            let args = c.goal().await;
            assert!(c.call(CREATE, &args).await.1);
            assert!(c.remote.created.lock().unwrap().is_empty());
            c.remote.open_target.store(true, SeqCst);
            let result = c.ok(CREATE, &args).await;
            assert_eq!(result["key"], "T-1");
            let calls = c.remote.created.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].1["assignee"]["id"], other());
            let body = calls[0].1.to_string();
            assert!(
                !body.contains(&c.chat.conversation_id)
                    && !body.contains("Private request")
                    && !body.contains(&c.chat.user_id)
            );
        })
        .await;
    }
}

#[tokio::test]
async fn same_owner_coordinator_or_nyxbot_one_root_and_exact_return() {
    for coordinator in [false, true] {
        scenario(async |c|{
            if coordinator {*c.remote.coordinator.lock().unwrap()=Some(other());}
            let args=c.goal().await;
            let (first,second)=tokio::join!(Box::pin(c.ok(CREATE,&args)),Box::pin(c.ok(CREATE,&args)));
            let reply=if first["created"]==true {first}else{second};
            assert_eq!(reply["key"],"T-1");
            assert_eq!(reply["status"],"queued");
            assert!(reply["map_url"].as_str().unwrap().ends_with(&format!("?workspace={}&map=work&item={}",id("wsp"),id("wrk"))));
            let db=&c.state.db;
            let link=links(db).find_one(doc!{"user_id":&c.chat.user_id}).await.unwrap().unwrap();
            assert_eq!(link.turn_id,c.chat.turn_id.as_deref().unwrap());
            assert_eq!(link.conversation_id,c.chat.conversation_id);
            assert!(link.sealed.is_none());
            {
                let calls=c.remote.created.lock().unwrap();
                assert_eq!(calls.len(),1);
                let body=&calls[0].1;
                assert_eq!(body["assignee"]["id"],if coordinator{other()}else{id("agt")});
                assert_eq!(body["creator_ref"],link.creator_ref);
                assert!(body["originator_subject"].is_null() && body["parent_id"].is_null());
                assert!(!body.to_string().contains(&c.chat.conversation_id));
            }
            let mut changed=args.clone();changed["goal"]=json!("Another goal");
            assert!(c.call(CREATE,&changed).await.1);
            assert_eq!(c.remote.created.lock().unwrap().len(),1);
            c.settle().await;
            let mut item=c.remote.returned.lock().unwrap().clone().unwrap();
            let engine=Driver::default();
            for (revision,status) in [(3,"working"),(4,"waiting"),(5,"completed")] {
                item["status"]=json!(status);
                item["revision"]=json!(revision);
                item["waiting_for"]=if status=="waiting" {json!({"type":"children"})}else{Value::Null};
                if status=="completed"{item["result"]=json!({"summary":"Both approaches verified"});}
                *c.remote.returned.lock().unwrap()=Some(item.clone());
                push(&c.state,revision,"work_item.moved",json!({"work_item":item,"from":"working","cause":match status{"working"=>"claim","waiting"=>"pause",_=>"submit"}})).await;
                let job=acquire(db,&link.runtime_id).await.unwrap().unwrap();
                Box::pin(drive(&c.state,db,job,&engine)).await;
                if status!="completed" {
                    assert_eq!(engine.reports.lock().unwrap().len(),0);
                    let row=links(db).find_one(doc!{"_id":&link.id}).await.unwrap().unwrap();
                    assert_eq!(row.waits,0);
                }
            }
            let after=chat::get(db,&c.chat.user_id,&c.chat.conversation_id).await.unwrap();
            assert!(report_only(&after));
            assert!(engine.reports.lock().unwrap()[0].contains("Both approaches verified"));
            assert!(visible(db,&c.chat).await.is_err());
        }).await;
    }
}

#[tokio::test]
async fn pending_receipt_survives_lost_reply_without_a_second_intent() {
    scenario(async |c| {
        let args = c.goal().await;
        c.remote.uncertain.store(true, SeqCst);
        let reply = c.ok(CREATE, &args).await;
        assert_eq!(reply["pending"], true);
        assert!(reply["key"].is_null());
        let retry = c.ok(CREATE, &args).await;
        assert_eq!(retry["receipt"], reply["receipt"]);
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
        let db = &c.state.db;
        let link = links(db).find_one(doc! {}).await.unwrap().unwrap();
        links(db)
            .update_one(doc! {"_id":&link.id}, doc! {"$currentDate":{"due_at":true}})
            .await
            .unwrap();
        let job = acquire(db, &link.runtime_id).await.unwrap().unwrap();
        Box::pin(drive(&c.state, db, job, &Driver::default())).await;
        assert_eq!(
            links(db).find_one(doc! {}).await.unwrap().unwrap().phase,
            "linked"
        );
        let calls = c.remote.created.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], calls[1]);
    })
    .await
}

#[tokio::test]
async fn live_blockers_have_actors_scoped_pages_and_no_private_fields() {
    scenario(async |c|{
        c.team();
        let args=c.goal().await;
        let mut w=work();
        w["status"]=json!("waiting"); w["creator_ref"]=json!("hidden");
        w["waiting_for"]=json!({"type":"authorization","reason":"Confirm access","url":"https://private.invalid/"});
        w["blocked_by"]=json!([format!("wrk_{:026}",3)]);
        let until=DateTime::from_chrono(Utc::now()+chrono::TimeDelta::minutes(42));
        c.state.db.collection::<Document>(crate::models::guild_answer::COLLECTION_NAME).insert_one(doc!{
            "user_id":&c.chat.user_id,"runtime_id":&c.state.guild.as_ref().unwrap().runtime_id,
            "workspace_id":id("wsp"),"item":id("wrk"),"phase":"pending","ask":id("ask"),"revision":1,
            "local_wait":{"reason":"hour","until":until}
        }).await.unwrap();
        c.set("work-items/waiting",json!({"items":[w]}));
        c.set("work-items/T-1",w.clone());
        let mut q=work();q["status"]=json!("queued");q["id"]=json!(format!("wrk_{:026}",2));
        q["holds"]=json!(["blocked","unrouted","limit"]);q["key"]=json!("T-2");
        c.set("work-items/queued",json!({"items":[q]}));
        let mut read=json!({"workspace":args["workspace"],"limit":1});
        let first=c.ok("guild_list_open_work",&read).await;
        let item=&first["items"][0];
        assert_eq!(item["waiting_for"]["reason"],"Confirm access");
        assert_eq!(item["local_wait"],json!({"work":"question","reason":"hour","limit":240,"resumes_at":until.to_chrono()}));
        assert_eq!(item["assigned_to"]["name"],"Ada");
        assert_eq!(item["asks"][0]["waiting_for"],"you");
        assert_eq!(item["asks"][0]["question"],"Which option?");
        assert_eq!(first["partial"],true);
        assert_eq!(first["visibility"],"only this agent's visible work");
        for key in ["creator_ref","private.invalid","run_id","external_id","fence"]{assert!(!first.to_string().contains(key));}
        read["cursor"]=first["next_cursor"].clone();
        assert!(read["cursor"].is_string());
        let next=c.ok("guild_list_open_work",&read).await;
        assert_eq!(next["items"][0]["holds"],q["holds"]);
        assert!(c.remote.work_queries.lock().unwrap().iter().all(|v|v.contains("involves_id=agt_")));
        assert!(c.call("guild_list_agents",&read).await.1);
        let detail=c.ok("guild_get_work",&json!({"workspace":args["workspace"],"item":"T-1"})).await;
        assert_eq!(detail["items"][0]["goal"],w["goal"]);
        assert_eq!(detail["items"][0]["local_wait"],item["local_wait"]);
        *c.remote.coordinator.lock().unwrap()=Some(id("agt"));
        c.team();
        assert!(c.call("guild_list_open_work",&read).await.1);
        read["workspace"]=c.goal().await["workspace"].clone();
        assert!(c.call("guild_list_open_work",&read).await.1);
        let all=c.ok("guild_list_open_work",&json!({"workspace":read["workspace"]})).await;
        assert_eq!(all["visibility"],"workspace");
        assert_eq!(all["partial"],false);
        assert_eq!(all["items"].as_array().unwrap().len(),2);
        assert!(!c.remote.work_queries.lock().unwrap().last().unwrap().contains("involves_id"));
    }).await
}

#[tokio::test]
async fn discovery_and_calls_reject_revocation_foreign_assignment_and_other_threads() {
    scenario(async |c| {
        let args = c.goal().await;
        let db = &c.state.db;
        let inventory = Box::pin(assistant_account_tools::virtual_service_for(db, &c.chat)).await;
        for name in TOOLS {
            assert!(inventory.endpoints.iter().any(|e| e.name == *name));
        }
        for i in 0..9 {
            let mut other = c.chat.clone();
            match i {
                0 => other.guest = true,
                1 => other.invocation_controlled = true,
                2 => other.collaboration_thread = true,
                3 => other.execution_group_id = Some("group".into()),
                4 => other.execution_voice_task = true,
                5 => other.turn_live = false,
                6 => other.guild = Some(guild::Authority::Report),
                7 => other.agent_id = Uuid::new_v4().to_string(),
                _ => other.turn_id = Some(Uuid::new_v4().to_string()),
            }
            assert!(visible(db, &other).await.is_err());
            assert!(prepare(&c.state, &other, CREATE, &args).await.is_err());
        }
        let mut direct = args.clone();
        direct["agent_id"] = json!(other());
        assert!(c.call(CREATE, &direct).await.1);
        *c.remote.coordinator.lock().unwrap() = Some(other());
        assert!(c.call(CREATE, &args).await.1);
        c.remote.foreign_target.store(true, SeqCst);
        let args = c.goal().await;
        assert!(c.call(CREATE, &args).await.1);
        c.remote.foreign_target.store(false, SeqCst);
        c.share(doc! {"$inc":{"generation":1_i64,"observed_generation":1_i64}})
            .await;
        assert!(c.call(CREATE, &args).await.1);
        c.share(doc! {"$set":{"tools":"read"}}).await;
        assert!(!visible(db, &c.chat).await.unwrap().contains(&CREATE));
        assert!(c.call(CREATE, &c.goal().await).await.1);
        assert!(c.remote.created.lock().unwrap().is_empty());
    })
    .await
}

#[tokio::test]
async fn private_create_card_is_specific_to_the_destination_and_arguments() {
    scenario(async |c| {
        let db = &c.state.db;
        db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&c.chat.agent_id},
                doc! {"$set":{"access_mode_override":"ask_every_time"}},
            )
            .await
            .unwrap();
        let mut args = c.goal().await;
        let (reply, error) = c.call(CREATE, &args).await;
        assert!(error);
        assert_eq!(reply["error"], "acknowledgement_required");
        let card = db
            .collection::<crate::models::assistant_acknowledgement::AssistantAcknowledgement>(
                crate::models::assistant_acknowledgement::COLLECTION_NAME,
            )
            .find_one(doc! {"conversation_id":&c.chat.conversation_id,"status":"pending"})
            .await
            .unwrap()
            .unwrap();
        assert!(card.summary.contains("Test"));
        assert!(!card.summary.contains("Compare"));
        assert!(c.remote.created.lock().unwrap().is_empty());
        c.settle().await;
        Box::pin(acks::decide(
            db,
            &c.chat.user_id,
            &c.chat.conversation_id,
            &card.id,
            true,
        ))
        .await
        .unwrap();
        let request = chat::TurnRequest {
            conversation_id: Some(c.chat.conversation_id.clone()),
            acknowledgement_id: Some(card.id.clone()),
            retry_of: None,
            attachment_ids: vec![],
            agent_id: None,
            text: "Continue".into(),
            model: None,
            access_mode: None,
        };
        let next = Box::pin(chat::begin_turn(
            db,
            &c.chat.user_id,
            &request,
            &c.state.encryption_keys,
        ))
        .await
        .unwrap();
        let chat = Box::pin(acks::chat_for_conversation(db, &next))
            .await
            .unwrap()
            .unwrap();
        args["acknowledgement_id"] = json!(card.id);
        let call = async |args: &Value| {
            Box::pin(assistant_team::execute_tool(
                &c.state,
                &chat,
                "nyxid__guild_create_work",
                args,
            ))
            .await
        };
        let mut changed = args.clone();
        changed["goal"] = json!("Another goal");
        assert!(call(&changed).await.1);
        *c.remote.coordinator.lock().unwrap() = Some(other());
        assert!(call(&args).await.1);
        *c.remote.coordinator.lock().unwrap() = None;
        let (reply, error) = call(&args).await;
        assert!(!error, "{} {}", reply["error"], reply["message"]);
        assert_eq!(reply["key"], "T-1");
        assert!(call(&args).await.1);
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
    })
    .await
}

#[tokio::test]
async fn roster_redacts_capabilities_and_a_guessed_unrelated_key_fails_closed() {
    scenario(async |c|{
        let args=c.goal().await;
        let now=Utc::now().to_rfc3339();
        let agents:Vec<_>=(1..=25).map(|i|json!({
            "id":format!("agt_{i:026}"),"revision":1,"runtime_id":c.state.guild.as_ref().unwrap().runtime_id,
            "external_id":"private-reference","owner":{"type":"member","id":id("mem")},"access":"owner",
            "name":format!("Worker {i}"),"description":"Long text".repeat(160),"enabled":true,
            "state":"active","active_runs":0,"max_concurrent_runs":1,"capabilities":vec!["a".repeat(60);13],
            "skills":[],"created_at":now,"updated_at":now
        })).collect();
        c.set("agents",json!({"items":agents}));
        c.remote.offline_target.store(true,SeqCst);
        let roster=c.ok("guild_list_agents",&json!({"workspace":args["workspace"],"limit":25,"include_unavailable":true})).await;
        assert!(roster.to_string().len()<=MAX_BYTES);
        assert_eq!(roster["details_incomplete"],true);
        assert_eq!(roster["agents"].as_array().unwrap().len(),25);
        assert_eq!(roster["agents"][0]["eligible"],false);
        assert_eq!(roster["agents"][1]["eligible"],true);
        assert_eq!(roster["agents"][1]["connected"],true);
        assert_eq!(roster["agents"][24]["id"],other());
        assert_eq!(roster["agents"][24]["eligible"],true);
        assert_eq!(roster["agents"][24]["connected"],false);
        assert!(!roster.to_string().contains("private-reference"));
        let mut unseen=work();
        unseen["assignee"]["id"]=json!(other());
        c.set("work-items/T-1",unseen);
        assert!(c.call("guild_get_work",&json!({"workspace":args["workspace"],"item":"T-1"})).await.1);
        assert_eq!(facts::text("Bearer nyxid_ag_example",3),"[withheld]");
    }).await
}

#[tokio::test]
async fn specialist_grants_and_workspace_selections_do_not_transfer() {
    scenario(async |c| {
        let db = &c.state.db;
        let private = c.goal().await;
        let mut s = scope(db, &c.chat).await.unwrap();
        let share = &mut s.shares[0];
        let mut access = Access::for_share(&c.state, share).await.unwrap();
        access.info.owner = Owner::Organization("organization".into());
        let org = selection(&c.chat, share, &access);
        assert_ne!(private["workspace"], org);
        let choices = workspace_choices(
            vec![
                json!({"workspace":private["workspace"]}),
                json!({"workspace":org}),
            ],
            false,
        );
        assert!(
            choices["instructions"]
                .as_str()
                .unwrap()
                .contains("Ask which one")
        );
        let mut other_chat = c.chat.clone();
        other_chat.conversation_id = Uuid::new_v4().to_string();
        assert_ne!(selection(&other_chat, share, &access), org);
        share.workspace_id = format!("wsp_{:026}", 2);
        assert_ne!(selection(&c.chat, share, &access), org);
        db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&c.chat.agent_id},
                doc! {"$set":{"name":"researcher","kind":"specialist"}},
            )
            .await
            .unwrap();
        db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&c.chat.conversation_id},
                doc! {"$set":{"role":"subagent"}},
            )
            .await
            .unwrap();
        let mut specialist = c.chat.clone();
        specialist.role = assistant_conversation::AgentRole::Subagent;
        c.share(doc! {"$set":{"tools":"off"}}).await;
        assert!(visible(db, &specialist).await.is_err());
        assert!(
            prepare(&c.state, &specialist, LIST, &json!({}))
                .await
                .is_err()
        );
        c.share(doc! {"$set":{"tools":"read"}}).await;
        let names = visible(db, &specialist).await.unwrap();
        assert!(names.contains(&"guild_list_open_work") && !names.contains(&CREATE));
        assert!(
            prepare(&c.state, &specialist, CREATE, &private)
                .await
                .is_err()
        );
        c.share(doc! {"$set":{"tools":"read_and_create"}}).await;
        assert!(visible(db, &specialist).await.unwrap().contains(&CREATE));
        assert!(
            prepare(&c.state, &specialist, CREATE, &private)
                .await
                .is_err()
        );
        *c.remote.coordinator.lock().unwrap() = Some(id("agt"));
        let listed = prepare(&c.state, &specialist, LIST, &json!({}))
            .await
            .unwrap()
            .execute(&c.state, &specialist, LIST, &json!({}))
            .await
            .unwrap()
            .0;
        let mut root = private;
        root["workspace"] = listed["workspaces"][0]["workspace"].clone();
        assert!(prepare(&c.state, &specialist, CREATE, &root).await.is_ok());
    })
    .await
}
