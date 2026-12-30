use super::*;
use crate::{models::guild_share, services::assistant_workspaces::operations};

async fn change(f: &fixtures::Fixture, person: Person, action: Value) -> Result<Value> {
    let req = json!({"workspace":WS,"key":Uuid::new_v4(),"action":action});
    Box::pin(operations::change(
        &f.state,
        person,
        serde_json::from_value(req).unwrap(),
    ))
    .await
}

async fn listing(f: &fixtures::Fixture, person: Person, id: &str) -> Value {
    let req = json!({"workspace":WS,"view":"agents"});
    let page = Box::pin(operations::read(
        &f.state,
        person,
        serde_json::from_value(req).unwrap(),
    ))
    .await
    .unwrap();
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == id)
        .unwrap();
    assert!(row.get("external_id").is_none());
    row["leadership"].clone()
}

#[tokio::test]
async fn workspace_creation_rechecks_the_directing_share_and_board_appointments_bind_its_grant() {
    Box::pin(appointment("department")).await;
}

#[tokio::test]
async fn workspace_member_can_enable_creation_for_their_own_existing_lead() {
    Box::pin(appointment("repair_lead")).await;
}

#[tokio::test]
async fn workspace_repair_checks_the_current_role_and_keeps_assignment_access() {
    Box::pin(appointment("repair")).await;
}

#[tokio::test]
async fn workspace_coordinator_appointment_requires_both_disclosures_and_the_live_revision() {
    Box::pin(appointment("coordinator")).await;
}

async fn appointment(kind: &str) {
    let repair = matches!(kind, "repair" | "repair_lead");
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    let p = plan(&f.chat.agent_id);
    let card = reviewed(&f, person, &p).await;
    let head = prepared(&f, person, &card, false).await;
    let (_, payload) = store::open(&f.state, &head, 1).await.unwrap();
    let plan: Plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    let shares = db.collection::<Document>(guild_share::COLLECTION_NAME);
    for (slot, step) in head.creation.as_ref().unwrap().steps.iter().enumerate() {
        let mine = claim(db, Some(&head.id)).await.unwrap().unwrap();
        let run = mine.creation.as_ref().unwrap();
        if step.kind == "share" {
            for _ in 0..2 {
                if !guild::publish_one(&f.state).await.unwrap() {
                    break;
                }
            }
        }
        if step.kind == "department" {
            let remote = remote(run, 1).unwrap();
            let filter = doc! {"workspace_id":WS,"remote_id":remote};
            let prior = shares.find_one(filter.clone()).await.unwrap().unwrap();
            assert_eq!(prior.get_str("tools"), Ok("read_and_create"));
            let tool = if repair { "off" } else { "read" };
            shares
                .update_one(filter.clone(), doc! {"$set":{"tools":tool}})
                .await
                .unwrap();
            let check = Box::pin(inventory::check_step(
                &f.state,
                person,
                &plan,
                &payload["resolved"],
                run,
                &[1],
            ))
            .await;
            assert_eq!(check, Err(Error::Changed));
            let hint = listing(&f, person, remote).await;
            assert_eq!(hint["status"], "grant");
            let grant = hint["review"].as_str().unwrap();
            let post = |a| change(&f, person, a);
            let role = |grant: Option<&str>| {
                json!({"kind":"create_department","grant":grant,"fields":{
                "name":"Design","leader":remote,"routing":"leader","members":[]}})
            };
            assert_eq!(post(role(None)).await, Err(Error::Changed));
            assert_eq!(post(role(Some("old"))).await, Err(Error::Changed));
            records.lock().unwrap().member_role = Some("member".into());
            assert_eq!(post(role(Some(grant))).await, Err(Error::Refused));
            assert!(records.lock().unwrap().departments.is_empty());
            if repair {
                let mut fix = json!({"kind":"grant_creation","agent":remote,"grant":grant});
                assert_eq!(post(fix.clone()).await, Err(Error::Changed));
                if kind == "repair_lead" {
                    let dept = "dep_00000000000000000000000001";
                    fix["department"] = json!(dept);
                    records.lock().unwrap().departments.push(json!({"id":dept,"revision":1,
                        "name":"Design","description":"","state":"active","routing":"leader","members":[],
                        "leader":{"type":"agent","id":remote}}));
                } else {
                    records.lock().unwrap().place["coordinator"] = json!(remote);
                }
                assert_eq!(listing(&f, person, remote).await["review"], grant);
                post(fix).await.unwrap();
            } else if kind == "coordinator" {
                records.lock().unwrap().member_role = None;
                let settings = |reads_all: bool, revision: i64| {
                    json!({"kind":"settings","name":"Studio","revision":revision,
                    "coordinator":{"action":"appoint","agent":remote,"grant":grant,"reads_all":reads_all}})
                };
                assert_eq!(post(settings(false, 1)).await, Err(Error::Invalid));
                assert_eq!(post(settings(true, 2)).await, Err(Error::Changed));
                assert_eq!(
                    shares
                        .find_one(filter.clone())
                        .await
                        .unwrap()
                        .unwrap()
                        .get_str("tools"),
                    Ok(tool)
                );
                post(settings(true, 1)).await.unwrap();
                assert_eq!(records.lock().unwrap().place["coordinator"], remote);
            } else {
                records.lock().unwrap().member_role = None;
                let other = Uuid::new_v4().to_string();
                shares
                    .update_one(filter.clone(), doc! {"$set":{"user_id":other}})
                    .await
                    .unwrap();
                assert_eq!(listing(&f, person, remote).await["status"], "owner");
                assert_eq!(post(role(Some(grant))).await, Err(Error::Refused));
                shares
                    .update_one(filter.clone(), doc! {"$set":{"user_id":&f.owner}})
                    .await
                    .unwrap();
                assert_eq!(
                    shares
                        .find_one(filter.clone())
                        .await
                        .unwrap()
                        .unwrap()
                        .get_str("tools"),
                    Ok(tool)
                );
                post(role(Some(grant))).await.unwrap();
                let data = records.lock().unwrap();
                assert_eq!(data.departments.len(), 1);
                assert_eq!(data.departments[0]["leader"]["id"], remote);
                assert!(data.departments[0].get("grant").is_none());
            }
            let after = shares.find_one(filter).await.unwrap().unwrap();
            assert_eq!(after.get_str("tools"), Ok("read_and_create"));
            for field in [
                "access",
                "member_id",
                "description",
                "show_model",
                "show_skills",
                "remote_id",
            ] {
                assert_eq!(after.get(field), prior.get(field));
            }
            assert_eq!(
                after.get_i64("generation").unwrap(),
                prior.get_i64("generation").unwrap() + 1
            );
            return;
        }
        let w = Work {
            state: &f.state,
            person,
            head: &mine,
            payload: &payload,
            plan: &plan,
            run,
        };
        Box::pin(execute(&w, slot)).await.unwrap();
        expire(db, &head.id).await;
    }
    panic!("no department step");
}

#[tokio::test]
async fn workspace_other_owners_and_organization_agents_can_route_and_review_without_creation() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let shares = f
        .state
        .db
        .collection::<Document>(guild_share::COLLECTION_NAME);
    let runtime = &f.state.guild.as_ref().unwrap().runtime_id;
    let other = Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    for (i, expected) in ["owner", "administrator"].into_iter().enumerate() {
        let org = i == 1;
        let id = format!("agt_{i:026}");
        let external = Uuid::new_v4().to_string();
        let member = "mem_00000000000000000000000009";
        let owner = if org {
            json!({"type":"workspace"})
        } else {
            json!({"type":"member","id":member})
        };
        {
            let mut data = records.lock().unwrap();
            data.place = json!({"id":WS,"revision":1,"state":"active","name":"Studio","owner":{"type":"organization","id":other}});
            data.member_role = Some("admin".into());
            data.agents.push(json!({"id":id,"runtime_id":runtime,"external_id":external,
                "owner":owner,"state":"active","enabled":true,"access":"owner","name":"Editor","revision":1}));
        }
        let mut share = doc! {"_id":&external,"user_id":&other,"workspace_id":WS,"runtime_id":runtime,"agent_id":&external,
        "member_id":if org {""}else{member},"desired":true,"may_be_live":true,"remote_id":&id,
        "generation":1_i64,"observed_generation":1_i64,"status":"active","created_at":now,"updated_at":now};
        if org {
            share.insert(
                "organization",
                doc! {"mode":"nyxmode","requires_confirmation":false,"publication_id":"approved"},
            );
        }
        shares.insert_one(&share).await.unwrap();
        assert_eq!(listing(&f, person, &id).await["status"], expected);
        for mut action in [
            json!({"kind":"create_department","fields":{"leader":id,"name":"Design","routing":"leader"}}),
            json!({"kind":"settings","revision":1,"name":"Studio","coordinator":{"action":"appoint","reads_all":true,"agent":id}}),
        ] {
            let grant = if action["kind"] == "settings" {
                "/coordinator"
            } else {
                ""
            };
            action.pointer_mut(grant).unwrap()["grant"] = json!("unreviewed");
            assert_eq!(
                change(&f, person, action.clone()).await,
                Err(Error::Refused)
            );
            action
                .pointer_mut(grant)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("grant");
            change(&f, person, action).await.unwrap();
        }
        assert_eq!(records.lock().unwrap().departments[i]["leader"]["id"], id);
        assert_eq!(records.lock().unwrap().place["coordinator"], id);
        // Only personal shares are due again after an appointment.
        let mut now = shares
            .find_one(doc! {"_id":external})
            .await
            .unwrap()
            .unwrap();
        if !org {
            assert!(matches!(
                now.remove("due_at"),
                Some(bson::Bson::DateTime(_))
            ));
            assert_eq!(now.remove("sync_revision"), Some(bson::Bson::Int64(1)));
        }
        assert_eq!(now, share);
    }
}
