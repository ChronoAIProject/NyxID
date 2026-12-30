use super::*;
use crate::handlers::assistant_team::execute_tool;
use crate::models::guild_link::{self, Link};

pub(super) fn part(n: usize) -> requester::create::Request {
    requester::create::Request {
        part: None,
        workspace: None,
        reviewer: None,
        max_revisions: None,
        expected_values: vec![],
        operation: Uuid::new_v4(),
        target: format!("agt_{:026}", 2).try_into().unwrap(),
        title: format!("Part {n}"),
        goal: format!("Complete step {n}"),
        criteria: vec![],
        coordination: false,
    }
}

pub(in crate::services::guild) async fn coordinator_chat(
    state: &AppState,
) -> (Run, acks::ChatAuthority, Value) {
    let db = &state.db;
    let (held, session) = ready(state).await;
    modes::mode(db, &held.agent_id, "autopilot").await;
    let (running, thread) = start(state, &Driver::default(), &held, &session).await;
    response(db, &thread).await;
    let chat = acks::chat_for_conversation(db, &thread)
        .await
        .unwrap()
        .unwrap();
    let (list, error) = Box::pin(execute_tool(
        state,
        &chat,
        "nyxid__guild_list_workspaces",
        &json!({}),
    ))
    .await;
    assert!(!error);
    (running, chat, list["workspaces"][0]["workspace"].clone())
}

fn roster_agent(held: &Run, agent: &str, description: &str) -> Value {
    let now = Utc::now().to_rfc3339();
    json!({"id":agent,"revision":1,"runtime_id":held.runtime_id,"external_id":"private",
         "owner":{"type":"member","id":id("mem")},"access":"owner","name":"Writer","description":description,
         "state":"active","enabled":true,"max_concurrent_runs":1,"active_runs":0,"may_start":{"allowed":true,"obstacles":[]},
         "capabilities":[],"skills":[],"created_at":now,"updated_at":now,
         "resources":[{"kind":"git_repository","name":"Private/Notes","uri":"https://example.org/hidden"}]})
}

fn roster_response(stub: &Remote, path: &str, body: Value) {
    stub.ask_data
        .lock()
        .unwrap()
        .insert(format!("/v1/workspaces/{}/{path}", id("wsp")), body);
}

#[tokio::test]
async fn workspace_engineering_departments_keep_their_products_across_availability_changes() {
    registration::TEST_READY
        .scope((), Box::pin(product_roster()))
        .await;
}

async fn product_roster() {
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    let (held, chat, workspace) = Box::pin(coordinator_chat(&state)).await;
    let a = format!("agt_{:026}", 2);
    let b = format!("agt_{:026}", 3);
    let mut first = roster_agent(&held, &a, "Charts maintainer");
    let second = roster_agent(&held, &b, "Atlas maintainer");
    let now = Utc::now().to_rfc3339();
    let department = |n: usize, agent: &str, description: &str, instructions: &str| {
        json!({"id":format!("dep_{n:026}"),"revision":1,"name":format!("Engineering {n}"),
            "description":description,"instructions":instructions,"leader":{"type":"agent","id":agent},
            "members":[],"state":"active","routing":"leader","limits":{},
            "max_concurrent_runs":1,"created_at":now,"updated_at":now})
    };
    let charts = department(1, &a, "Maintain Example/Charts", "Check chart labels.");
    let atlas = department(2, &b, "Maintain Example/Atlas", "Check map labels.");
    roster_response(&stub, "departments", json!({"items":[charts,atlas]}));
    roster_response(&stub, "agents", json!({"items":[first,second]}));
    const LIST: &str = "nyxid__guild_list_agents";
    let args = json!({"workspace":workspace,"limit":1,"view":"departments"});
    let (page, error) = Box::pin(execute_tool(&state, &chat, LIST, &args)).await;
    assert!(!error && page["next_cursor"].is_string());
    assert_eq!(page["agents"][0]["id"], a);
    assert_eq!(page["agents"][0]["connected"], true);
    let departments = page["departments"].as_array().unwrap();
    assert_eq!(departments.len(), 2);
    for (product, expected, agent, profile) in [
        ("Example/Charts", &charts, &a, &first),
        ("Example/Atlas", &atlas, &b, &second),
    ] {
        let description = format!("Maintain {product}");
        let d = departments
            .iter()
            .find(|d| d["description"] == description)
            .unwrap();
        assert_eq!(d["id"], expected["id"]);
        assert_eq!(d["instructions"], expected["instructions"]);
        assert_eq!(d["eligible_agents"], json!([agent]));
        let id = expected["id"].as_str().unwrap();
        roster_response(&stub, &format!("agents/{agent}"), profile.clone());
        roster_response(&stub, &format!("departments/{id}"), expected.clone());
        let assignment = json!({"workspace":workspace,"title":"Check labels","goal":format!("Check labels in {product}."),
            "agent_id":d["eligible_agents"][0],"department_id":d["id"]});
        let card = Box::pin(requester::goals::prepare(
            &state,
            &chat,
            "guild_create_work",
            &assignment,
        ))
        .await
        .unwrap();
        assert!(
            card.summary
                .unwrap()
                .contains(expected["name"].as_str().unwrap())
        );
    }

    // Sorting by availability would now repeat the first agent and miss the second.
    first["may_start"]["obstacles"] = json!(["disconnected"]);
    roster_response(&stub, "agents", json!({"items":[first,second]}));
    let next = json!({"workspace":workspace,"limit":1,"cursor":page["next_cursor"]});
    let (page, error) = Box::pin(execute_tool(&state, &chat, LIST, &next)).await;
    assert!(!error && page["next_cursor"].is_null());
    assert_eq!(page["agents"][0]["id"], b);
    assert_eq!(page["agents"][0]["description"], "Atlas maintainer");
    let (fresh, error) = Box::pin(execute_tool(&state, &chat, LIST, &args)).await;
    assert!(!error);
    assert_eq!(fresh["agents"][0]["id"], a);
    assert_eq!(fresh["agents"][0]["connected"], false);
    assert!(fresh["agents"][0]["waiting"].is_string());

    // A departure before the cursor must not shift the remaining row past it.
    roster_response(&stub, "agents", json!({"items":[second]}));
    let (page, error) = Box::pin(execute_tool(&state, &chat, LIST, &next)).await;
    assert!(!error && page["next_cursor"].is_null());
    assert_eq!(page["agents"][0]["id"], b);
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_coordinator_reads_many_departments_in_a_few_full_pages() {
    registration::TEST_READY
        .scope((), Box::pin(full_pages()))
        .await;
}

async fn full_pages() {
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    let (held, chat, workspace) = Box::pin(coordinator_chat(&state)).await;
    let now = Utc::now().to_rfc3339();
    let mut agents: Vec<_> = (0..12)
        .map(|n| roster_agent(&held, &format!("agt_{:026}", n + 2), &"Build. ".repeat(40)))
        .collect();
    let mut departments: Vec<_> = (0..16)
        .map(|n| {
            json!({"id":format!("dep_{n:026}"),"revision":1,"name":format!("Department {n}"),
            "description":"Work \"in order\".\n".repeat(12),"instructions":format!("{n} {}", "Rule.\n".repeat(370)),
            "leader":{"type":"agent","id":agents[n % 12]["id"]},"members":[],"state":"active","routing":"leader",
            "limits":{},"max_concurrent_runs":1,"created_at":now,"updated_at":now})
        })
        .collect();
    let read = async |departments: &[Value], agents: &[Value]| {
        // Guild returns ten departments at a time. This stand-in ignores the size.
        roster_response(&stub, "departments", json!({"items":departments}));
        roster_response(&stub, "agents", json!({"items":agents}));
        let mut args = json!({"workspace":workspace,"limit":25});
        let (mut texts, mut seen, mut pages) =
            (vec![String::new(); departments.len()], Vec::new(), 0);
        loop {
            let (page, error) = Box::pin(execute_tool(
                &state,
                &chat,
                "nyxid__guild_list_agents",
                &args,
            ))
            .await;
            assert!(!error, "{page}");
            pages += 1;
            // NyxAgent cuts a longer answer, together with its cursor.
            let size = json!(page.to_string()).to_string().len();
            assert!(size < 9_900, "{size}");
            for d in page["departments"].as_array().unwrap() {
                let n = departments.iter().position(|v| v["id"] == d["id"]).unwrap();
                texts[n].push_str(d["description"].as_str().unwrap());
                texts[n].push_str(d["instructions"].as_str().unwrap());
            }
            for a in page["agents"].as_array().unwrap() {
                let cut = a["description"].as_str().unwrap().chars().count();
                seen.push((a["id"].clone(), cut));
            }
            if page["next_cursor"].is_null() {
                break;
            }
            args["cursor"] = page["next_cursor"].clone();
        }
        for (d, text) in departments.iter().zip(&texts) {
            let whole = [&d["description"], &d["instructions"]].map(|v| v.as_str().unwrap());
            // The roster shows a line break as a space.
            assert_eq!(*text, whole.concat().replace('\n', " "));
        }
        assert!(
            agents
                .iter()
                .map(|a| &a["id"])
                .eq(seen.iter().map(|(id, _)| id))
        );
        (pages, seen)
    };
    let (pages, _) = read(&departments, &agents).await;
    assert!(pages <= 10, "{pages} pages");

    // Quotes and wide characters cost more than their number says.
    departments.truncate(2);
    departments[0]["instructions"] = json!("\"A\",".repeat(1400));
    departments[1]["instructions"] = json!("\"".repeat(3000));
    agents.truncate(3);
    agents[1]["description"] = json!("\u{1f980}".repeat(2000));
    let (_, seen) = read(&departments, &agents).await;
    // An agent that alone exceeds a page keeps the start of its text.
    assert!((500..2000).contains(&seen[1].1), "{}", seen[1].1);
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_coordinator_routes_a_part_from_the_public_roster() {
    registration::TEST_READY
        .scope((), Box::pin(route_part()))
        .await;
}

async fn route_part() {
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    let db = &state.db;
    let (held, chat, workspace) = Box::pin(coordinator_chat(&state)).await;
    let agent = format!("agt_{:026}", 2);
    let dep = id("dep");
    let now = Utc::now().to_rfc3339();
    let set = |path: &str, body: Value| roster_response(&stub, path, body);
    let description = format!("{} Example/Atlas", "Tools ".repeat(50));
    set(
        "agents",
        json!({"items":[roster_agent(&held,&agent,&description)]}),
    );
    let instructions = format!("{}Use the existing branch.", "例".repeat(2700));
    let mut engineering = json!({"id":dep,"revision":1,"name":"Engineering","description":"Change code",
             "instructions":instructions,"leader":{"type":"agent","id":agent},
             "members":[party(),{"type":"member","id":id("mem")}],"state":"active","routing":"leader","limits":{},
             "max_concurrent_runs":1,"created_at":now,"updated_at":now});
    let mut archived = engineering.clone();
    archived["id"] = json!(format!("dep_{:026}", 2));
    archived["state"] = json!("archived");
    archived["name"] = json!("Old department");
    set("departments", json!({"items":[archived,engineering]}));
    let mut args = json!({"workspace":workspace});
    let mut guidance = String::new();
    for page in 0..2 {
        let (data, error) = Box::pin(execute_tool(
            &state,
            &chat,
            "nyxid__guild_list_agents",
            &args,
        ))
        .await;
        assert!(!error, "{}", data["error"]);
        assert!(data.to_string().len() <= 16 * 1024);
        for private in ["Private/Notes", "hidden", "Old department", "mem_"] {
            assert!(!data.to_string().contains(private));
        }
        if page == 0 {
            assert_eq!(data["agents"][0]["description"], description);
            assert!(data["next_cursor"].is_string());
        } else {
            assert!(data["next_cursor"].is_null());
        }
        let d = &data["departments"][0];
        assert_eq!(d["id"], dep);
        assert_eq!(d["eligible_agents"], json!([agent]));
        assert_eq!(d["continued"], page == 0);
        guidance.push_str(d["instructions"].as_str().unwrap());
        args["cursor"] = data["next_cursor"].clone();
        if page == 0 {
            let mut changed = engineering.clone();
            changed["revision"] = json!(2);
            set("departments", json!({"items":[archived,changed]}));
            let (told, error) = Box::pin(execute_tool(
                &state,
                &chat,
                "nyxid__guild_list_agents",
                &args,
            ))
            .await;
            assert!(error && told.to_string().contains("without a cursor"));
            set("departments", json!({"items":[archived,engineering]}));
        }
    }
    assert_eq!(guidance, instructions);
    let goal = "Update Example/Atlas on branch docs/export from T-2. Do not push. No review.";
    let mut args = json!({"workspace":workspace,"title":"Update the changelog","goal":goal,
            "agent_id":agent,"department_id":dep,"reviewer":agent});
    const CREATE: &str = "nyxid__guild_create_work";
    let detail = format!("departments/{dep}");
    set(&detail, engineering.clone());
    assert!(Box::pin(execute_tool(&state, &chat, CREATE, &args)).await.1);
    args.as_object_mut().unwrap().remove("reviewer");
    engineering["leader"] = party();
    set(&detail, engineering.clone());
    assert!(Box::pin(execute_tool(&state, &chat, CREATE, &args)).await.1);
    assert!(stub.created.lock().unwrap().is_empty());
    engineering["members"] = json!([{"type":"agent","id":agent}]);
    set(&detail, engineering.clone());
    let prepared = Box::pin(requester::goals::prepare(
        &state,
        &chat,
        "guild_create_work",
        &args,
    ))
    .await
    .unwrap();
    assert!(prepared.summary.as_deref().unwrap().contains("Engineering"));
    // A change between the card and the first send stops the reservation.
    engineering["state"] = json!("archived");
    set(&detail, engineering.clone());
    let (_, error) = Box::pin(prepared.execute(&state, &chat, "guild_create_work", &args, false))
        .await
        .unwrap();
    assert!(error && stub.created.lock().unwrap().is_empty());

    engineering["state"] = json!("active");
    set(&detail, engineering.clone());
    args["title"] = json!("Record the release");
    let prior = format!("wrk_{:026}", 8);
    let mut item = work();
    item["id"] = json!(prior);
    item["key"] = json!("T-8");
    item["depth"] = json!(1);
    item["parent_id"] = json!(held.item);
    item["status"] = json!("completed");
    args["predecessor"] = json!("t-8");
    set("work-items/T-8", item.clone());
    assert!(Box::pin(execute_tool(&state, &chat, CREATE, &args)).await.1);
    item["result"] = json!({"summary":"Use docs/export"});
    item["parent_id"] = json!(format!("wrk_{:026}", 7));
    set("work-items/T-8", item.clone());
    assert!(Box::pin(execute_tool(&state, &chat, CREATE, &args)).await.1);
    item["parent_id"] = json!(held.item);
    set("work-items/T-8", item.clone());
    set(&format!("work-items/{prior}"), item);
    let review = Box::pin(requester::goals::prepare(
        &state,
        &chat,
        "guild_create_work",
        &args,
    ))
    .await
    .unwrap();
    assert!(review.summary.unwrap().contains("result of T-8"));
    let running = super::delegation::sibling(&stub, 9, "working");
    args.as_object_mut().unwrap().remove("predecessor");
    args["predecessors"] = json!([prior, "T-9"]);
    let mut parent = work();
    parent["department_id"] = json!(dep);
    *stub.returned.lock().unwrap() = Some(parent);
    engineering["limits"] = json!({"max_attempts":1});
    set(&detail, engineering.clone());
    args["max_attempts"] = json!(2);
    let (reply, error) = Box::pin(execute_tool(&state, &chat, CREATE, &args)).await;
    assert!(
        error && reply.to_string().contains("max_attempts"),
        "{reply}"
    );
    args["max_attempts"] = json!(1);

    stub.create_status.store(201, SeqCst);
    let (result, error) = Box::pin(execute_tool(&state, &chat, CREATE, &args)).await;
    assert!(!error && result["pending"] == true, "{result}");
    super::delegation::sibling(&stub, 9, "failed");
    engineering["state"] = json!("archived");
    set(&detail, engineering);
    let links = db.collection::<Link>(guild_link::COLLECTION_NAME);
    links
        .update_one(
            doc! {"phase":"creating","dispatched":true},
            doc! {"$currentDate":{"due_at":true}},
        )
        .await
        .unwrap();
    let job = requester::acquire(db, &held.runtime_id)
        .await
        .unwrap()
        .unwrap();
    Box::pin(requester::drive(&state, db, job, &Driver::default())).await;
    assert_eq!(
        links
            .count_documents(doc! {"phase":"linked"})
            .await
            .unwrap(),
        1
    );
    {
        let writes = stub.created.lock().unwrap();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0], writes[1]);
        let body = &writes[0].1;
        assert_eq!(body["department_id"], dep);
        assert_eq!(body["blocked_by"], json!([prior, running]));
        assert_eq!(body["limits"]["max_attempts"], 1);
        assert_eq!(body["assignee"]["id"], agent);
        assert_eq!(body["goal"], goal);
        assert_eq!(body["review"]["type"], "none");
    }
    server.abort();
    db.drop().await.unwrap();
}

async fn refused(state: &AppState, thread: &AssistantConversation, retry_last: bool) {
    let chat = acks::chat_for_conversation(&state.db, thread)
        .await
        .unwrap()
        .unwrap();
    let (list, error) = Box::pin(execute_tool(
        state,
        &chat,
        "nyxid__guild_list_workspaces",
        &json!({}),
    ))
    .await;
    assert!(!error);
    let args = json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":format!("agt_{:026}",2),
        "title":"Another part","goal":"Repeat the review"});
    if retry_last {
        let mut retry = args.clone();
        let last = limits::CHILDREN_PER_PARENT;
        retry["title"] = json!(format!("Part {last}"));
        retry["goal"] = json!(format!("Complete step {last}"));
        let (receipt, error) = Box::pin(execute_tool(
            state,
            &chat,
            "nyxid__guild_create_work",
            &retry,
        ))
        .await;
        assert!(!error && receipt["pending"] == true, "{receipt}");
    }
    let (reply, error) = Box::pin(execute_tool(
        state,
        &chat,
        "nyxid__guild_create_work",
        &args,
    ))
    .await;
    assert!(
        error && reply.to_string().contains("cannot give out more parts"),
        "{reply}"
    );
    assert!(!reply.to_string().contains("Omit the agent"));
}

#[tokio::test]
async fn workspace_one_part_too_many_gets_a_clear_refusal() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, _, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (_, thread) = start(&state, &Driver::default(), &held, &session).await;
                response(db, &thread).await;
                for n in 1..=limits::CHILDREN_PER_PARENT as _ {
                    Box::pin(requester::create::reserve(&state, &thread, part(n)))
                        .await
                        .unwrap();
                }
                assert!(
                    requester::create::part_notice(db, &held, 1)
                        .await
                        .unwrap()
                        .is_some()
                );
                refused(&state, &thread, true).await;
                assert_eq!(
                    db.collection::<Link>(guild_link::COLLECTION_NAME)
                        .count_documents(doc! {})
                        .await
                        .unwrap(),
                    u64::from(limits::CHILDREN_PER_PARENT)
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_old_worker_cannot_take_a_later_round_after_drain() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                jobs(db)
                    .update_one(
                        store::local(&row),
                        doc! {"$set":{"round":2,"has_children":true}},
                    )
                    .await
                    .unwrap();
                modes::finish_model(db, &thread, "Waiting for review").await;
                let waiting = store::owned(db, &row).await.unwrap();
                store::renew(db, &waiting).await.unwrap();
                defer(db, &waiting, Duration::ZERO).await.unwrap();
                // Exact acquisition predicate of a replica with a two-round limit.
                let old = || {
                    doc! {"runtime_id":&held.runtime_id,"due_at":{"$lte":DateTime::now()},
                    "$expr":{"$lte":[{"$ifNull":["$lease_until",null]},"$$NOW"]}}
                };
                assert!(jobs(db).find_one(old()).await.unwrap().is_none());
                let next = acquire(&state).await;
                assert_eq!(next.round, 2);
                assert_eq!(next.run_id, held.run_id);
                assert!(next.reason.is_none() && next.has_children);
                assert!(
                    remote::Session::resume(&state, db, &next)
                        .await
                        .unwrap()
                        .is_some()
                );
                // A process exit loses the local lease while the claim stays live.
                jobs(db)
                    .update_one(
                        store::local(&next),
                        doc! {"$currentDate":{"lease_until":true,"synthesis_due_at":true}},
                    )
                    .await
                    .unwrap();
                assert!(jobs(db).find_one(old()).await.unwrap().is_none());
                assert_eq!(acquire(&state).await.epoch, next.epoch + 1);
                assert!(stub.finishes.lock().unwrap().is_empty());
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

// Enough parts to reach the last round when the run starts that close to it.
const LAST: usize = 12;

async fn successive_parts(count: usize, switch_off: bool) {
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    let db = &state.db;
    let (held, session) = ready(&state).await;
    let driver = Driver::default();
    let (mut row, mut thread) = start(&state, &driver, &held, &session).await;
    let skipped = if count == LAST {
        limits::SYNTHESIS_ROUNDS - LAST as i32
    } else {
        0
    };
    if skipped > 0 {
        jobs(db)
            .update_one(store::local(&row), doc! {"$set":{"round":skipped}})
            .await
            .unwrap();
        db.collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&thread.id},
                doc! {"$set":{"active_turn.guild.round":skipped}},
            )
            .await
            .unwrap();
        row = store::owned(db, &row).await.unwrap();
        thread = engine::get(db, &row.user_id, &thread.id).await.unwrap();
    }
    for n in 1..=count {
        response(db, &thread).await;
        let link = Box::pin(requester::create::reserve(&state, &thread, part(n)))
            .await
            .unwrap_or_else(|e| panic!("part {n} refused: {e:?}"));
        let next = requester::acquire(db, &held.runtime_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.id, link);
        Box::pin(requester::drive(&state, db, next, &driver)).await;
        modes::finish_model(db, &thread, "Waiting for this part").await;
        let mut draft = store::owned(db, &row).await.unwrap();
        let child = db
            .collection::<Link>(guild_link::COLLECTION_NAME)
            .find_one(doc! {"_id":&link})
            .await
            .unwrap()
            .unwrap();
        let mut w = stub
            .stored
            .lock()
            .unwrap()
            .values()
            .find(|w| w["creator_ref"] == child.creator_ref)
            .unwrap()
            .clone();
        stub.discussion.items.lock().unwrap().push(discussion::note(
            &held.item,
            n as u32,
            &format!("While waiting for part {n}."),
        ));
        let summary = format!("Result of step {n} on branch docs/export");
        w["title"] = json!(format!("Step {n}"));
        w["revision"] = json!(3);
        w["status"] = json!("completed");
        w["result"] = json!({"summary":summary});
        stub.ask_data.lock().unwrap().insert(
            format!(
                "/v1/workspaces/{}/work-items/{}",
                id("wsp"),
                child.item.unwrap()
            ),
            w.clone(),
        );
        stub.switch_off_now.store(switch_off, SeqCst);
        push(
            &state,
            n as u64 + 1,
            "work_item.moved",
            json!({"work_item":w,"from":"working","cause":"submit"}),
        )
        .await;
        if switch_off {
            use super::super::parents::{Step, Wait};
            let mut wait = Wait::new(&draft, Some(session.clone()));
            let next = requester::acquire(db, &held.runtime_id)
                .await
                .unwrap()
                .unwrap();
            Box::pin(requester::drive(&state, db, next, &driver)).await;
            assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
            assert_eq!(driver.starts.load(SeqCst), n);
            assert!(stub.finishes.lock().unwrap().is_empty());
            // Advance the delivery sweep without waiting on a wall clock.
            let result=db.collection::<Document>(guild_link::COLLECTION_NAME)
                .update_one(doc!{"_id":&link,"phase":"linked","pending.0.kind":"terminal","due_at":{"$type":"date"}},
                    doc!{"$set":{"due_at":DateTime::from_millis(0)}}).await.unwrap();
            assert_eq!(result.matched_count, 1);
            stub.switch_off_now.store(false, SeqCst);
        }
        for _ in 0..2 {
            let Some(next) = requester::acquire(db, &held.runtime_id).await.unwrap() else {
                break;
            };
            Box::pin(requester::drive(&state, db, next, &driver)).await;
        }
        if switch_off {
            use super::super::parents::{Step, Wait};
            let mut wait = Wait::new(&draft, Some(session.clone()));
            // Also cover a stop after the part receipt and before admission.
            stub.switch_off_now.store(true, SeqCst);
            assert!(matches!(wait.check(&state, db).await.unwrap(), Step::Sleep));
            let still = store::owned(db, &draft).await.unwrap();
            assert!(still.synthesis_wait.is_none() && still.reason.is_none());
            assert_eq!(still.admitted_at, row.admitted_at);
            assert_eq!(still.repeats, 0);
            assert_eq!(still.run_id, held.run_id);
            assert_eq!(still.fence, held.fence);
            stub.switch_off_now.store(false, SeqCst);
            assert!(matches!(
                wait.check(&state, db).await.unwrap(),
                Step::Start(_)
            ));
        }
        if n == 3 {
            defer(db, &draft, Duration::ZERO).await.unwrap();
            draft = acquire(&state).await;
            assert!(
                remote::Session::resume(&state, db, &draft)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        if n == 2 && !switch_off {
            *stub.fail_read.lock().unwrap() = Some(("/comments".into(), 503));
        }
        assert!(
            Box::pin(requester::resume(&state, db, &draft, &driver, None))
                .await
                .unwrap()
        );
        assert!(
            driver
                .reports
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .contains(&summary)
        );
        {
            let reports = driver.reports.lock().unwrap();
            let note = reports.last().unwrap();
            if n == 2 && !switch_off {
                assert!(
                    note.contains("discussion could not be read") && note.contains("comments=true")
                );
            } else {
                assert!(note.contains(&format!("While waiting for part {n}.")));
                assert_eq!(
                    note.contains(&format!("While waiting for part {}.", n - 1)),
                    n == 3 && !switch_off
                );
            }
            assert!(note.contains("prior part key, task and actual output"));
            assert!(note.contains(&format!("Step {n}")) && note.contains("T-1"));
        }
        row = store::owned(db, &draft).await.unwrap();
        thread = engine::get(db, &row.user_id, &thread.id).await.unwrap();
        assert_eq!(row.round, skipped + n as i32);
        assert_eq!(row.admitted_at, draft.admitted_at);
        if n == 2 {
            store::renew(db, &row).await.unwrap();
            assert!(
                jobs(db)
                    .find_one(doc! {"_id":&row.id,"due_at":null,
                    "synthesis_due_at":{"$type":"date"}})
                    .await
                    .unwrap()
                    .is_some()
            );
        }
    }
    response(db, &thread).await;
    if count == LAST {
        assert!(
            thread
                .active_turn
                .as_ref()
                .unwrap()
                .note
                .as_deref()
                .is_some_and(|s| s.contains("Finish with the results you have"))
        );
        refused(&state, &thread, false).await;
        let chat = acks::chat_for_conversation(db, &thread)
            .await
            .unwrap()
            .unwrap();
        let (list, error) = Box::pin(execute_tool(
            &state,
            &chat,
            "nyxid__guild_list_workspaces",
            &json!({}),
        ))
        .await;
        assert!(!error);
        let args = json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":format!("agt_{:026}",2),"text":"Another review?","wait":true});
        let (reply, error) =
            Box::pin(execute_tool(&state, &chat, "nyxid__guild_ask_agent", &args)).await;
        assert!(
            error && reply.to_string().contains("wait for an answer"),
            "{reply}"
        );
    }
    modes::finish_model(db, &thread, "Reviewed and complete").await;
    let done = store::owned(db, &row).await.unwrap();
    remote::settle(&state, db, &done, None).await.unwrap();
    assert_eq!(stub.claims.lock().unwrap().len(), 1);
    assert_eq!(stub.created.lock().unwrap().len(), count);
    assert_eq!(
        stub.finishes.lock().unwrap()[0].1["result"]["summary"],
        "Reviewed and complete"
    );
    assert_eq!(driver.starts.load(SeqCst), count + 1);
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_coordinator_completes_five_successive_parts() {
    registration::TEST_READY
        .scope((), Box::pin(successive_parts(5, false)))
        .await
}

#[tokio::test]
async fn workspace_last_round_refuses_more_parts_and_blocking_questions() {
    registration::TEST_READY
        .scope((), Box::pin(successive_parts(LAST, false)))
        .await
}

#[tokio::test]
async fn switched_off_parent_keeps_the_claim_and_resumes_with_each_part_once() {
    registration::TEST_READY
        .scope((), Box::pin(successive_parts(2, true)))
        .await
}
