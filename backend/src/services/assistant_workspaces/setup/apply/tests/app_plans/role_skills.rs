use super::*;
use crate::services::{
    agent_skill_service::source_fixture, assistant_skill_authoring::tests::setup_ornn,
    assistant_workspaces::setup::tests::flag,
};
use sha2::{Digest, Sha256};
use wiremock::matchers::{path, query_param};

pub(super) const ONE: &str = "10000000-0000-4000-8000-000000000001";
const TWO: &str = "10000000-0000-4000-8000-000000000002";

pub(super) async fn publish(server: &MockServer, id: &str, version: &str, owner: &str) -> Value {
    publish_named(server, id, version, owner, "editing").await
}

async fn publish_named(
    server: &MockServer,
    id: &str,
    version: &str,
    owner: &str,
    name: &str,
) -> Value {
    let archive = source_fixture::archive();
    let hash = hex::encode(Sha256::digest(&archive));
    let root = format!("/api/v1/skills/{id}");
    let detail = json!({"guid":id,"name":name,"version":version,"skillHash":hash,
        "isPrivate":false,"createdBy":owner,"createdByDisplayName":"Private author"});
    for (suffix, data) in [("", detail), ("/closure", json!({"items":[]}))] {
        Mock::given(path(format!("{root}{suffix}")))
            .and(query_param("version", version))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":data})))
            .mount(server)
            .await;
    }
    Mock::given(path(format!("{root}/versions")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"items":[{"version":version}]}})),
        )
        .mount(server)
        .await;
    Mock::given(path(format!("{root}/versions/{version}/download")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive))
        .mount(server)
        .await;
    json!({"source":"ornn","skill_id":id,"name":name,"version":version,"sha256":hash,"dependencies":[]})
}

fn design() -> Value {
    json!({"plan":{"name":"Studio","key_prefix":"ST","coordinator":"chief",
        "agents":[{"ref":"chief","kind":"nyxbot","title":"Lead","job":"Coordinate"},
            {"ref":"writer","kind":"specialist","title":"Writer","job":"Write copy","skills":["editing","proofreading"]}],
        "departments":[]}})
}

pub(super) async fn start(f: &fixtures::Fixture, person: Person, content: Value) -> Value {
    flag(f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let preview = template(f, person, json!({"action":"preview","content":content}))
        .await
        .unwrap();
    assert_eq!(preview["findings"], json!([]));
    let saved = template(f, person, save_template(&preview)).await.unwrap();
    let draft = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"template_id":saved["template_id"],"version":1}),
    ))
    .await
    .unwrap();
    signed(f, person, proposal_id(&draft), Request::Read(None))
        .await
        .unwrap()
}

fn fill(card: &Value) -> Value {
    let mut plan = card["plan"].clone();
    plan["agents"][1]["kind"] = json!("new_specialist");
    plan["agents"][1]["name"] = json!("Writer");
    plan
}

#[tokio::test]
async fn role_skills_create_with_the_verified_pins_even_when_another_skill_is_missing() {
    let (mut f, person) = fixture().await;
    let (_server, _) = serve(&mut f).await;
    let catalog = setup_ornn(&f).await;
    let pin = publish(&catalog, ONE, "1.2", &f.owner).await;
    let mut content = design();
    content["plan"]["agents"][1]["skill_refs"] = json!([
        {"name":"editing","id":ONE,"version":"1.2"},
        {"name":"proofreading","id":TWO,"version":"2.0"}
    ]);
    let draft = start(&f, person, content).await;
    let id = proposal_id(&draft);
    let card = signed(&f, person, id, edit(&draft, fill(&draft)))
        .await
        .unwrap();
    let row = &card["agents"][1];
    assert_eq!(row["ref"], "writer");
    assert_eq!(row["role_skills"][0]["state"], "selected");
    assert_eq!(row["role_skills"][0]["version"], "1.2");
    assert_eq!(row["role_skills"][1]["name"], "proofreading");
    assert_eq!(row["role_skills"][1]["state"], "missing");
    assert_eq!(card["plan"]["agents"][1]["skill_ids"], json!([ONE]));
    let head = store::current(&f.state.db, &f.owner, id).await.unwrap();
    let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    let pins = &payload["resolved"]["revisions"][1]["pins"];
    assert_eq!(*pins, json!([pin]));
    for agent in ["chief", "writer"] {
        signed(&f, person, id, confirm(&card, agent)).await.unwrap();
    }
    signed(&f, person, id, creation(&card, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&f, id)).await;
    let writer = f
        .state
        .db
        .collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"user_id":&f.owner,"name":"writer"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(json!(writer.skills), *pins);
}

#[tokio::test]
async fn role_skills_name_matches_require_the_person_and_the_shown_version() {
    let (f, person) = fixture().await;
    let catalog = setup_ornn(&f).await;
    publish(&catalog, ONE, "1.2", &f.owner).await;
    publish(&catalog, TWO, "2.0", &f.owner).await;
    Mock::given(path("/api/v1/skill-search"))
        .and(query_param("q", "editing"))
        .and(query_param("scope","public"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"items":[
            {"guid":ONE,"name":"editing"},{"guid":TWO,"name":"editing"},{"guid":f.owner,"name":"editing-extra"}
        ]}}))).mount(&catalog).await;
    let mut content = design();
    content["plan"]["departments"] = json!([{"name":"Drafts","lead":"writer","agents":[]}]);
    let draft = start(&f, person, content).await;
    let id = proposal_id(&draft);
    let card = signed(&f, person, id, edit(&draft, fill(&draft)))
        .await
        .unwrap();
    assert_eq!(card["plan"]["agents"][1]["skill_ids"], json!([]));
    let shown = card["agents"][1]["role_skills"].as_array().unwrap();
    assert_eq!(shown.len(), 3);
    for (row, id) in shown.iter().zip([ONE, TWO]) {
        assert_eq!(row["state"], "suggested");
        assert_eq!(row["id"], id);
        assert_eq!(row["publisher"]["kind"], "person");
        assert!(row["publisher"]["label"].is_null());
    }
    assert!(!card.to_string().contains("Private author"));
    let mut plan = card["plan"].clone();
    plan.as_object_mut().unwrap().remove("goal");
    plan["agents"][1]["skill_ids"] = json!([TWO]);
    let mut other = plan.clone();
    other["agents"][0]["skill_ids"] = json!([TWO]);
    assert!(signed(&f, person, id, edit(&card, other)).await.is_err());
    Mock::given(path(format!("/api/v1/skills/{TWO}/versions")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data":{"items":[{"version":"2.1"}]}})),
        )
        .with_priority(1)
        .mount(&catalog)
        .await;
    let selected = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    let added = &selected["agents"][1]["added"]["skills"][0];
    assert_eq!(added["id"], TWO);
    assert_eq!(added["version"], "2.0");
    assert!(!selected.to_string().contains("Private author"));
    let mut renamed = selected["plan"].clone();
    renamed.as_object_mut().unwrap().remove("goal");
    renamed["departments"] = json!([{"name":"Copy","lead":"writer","agents":[]}]);
    let selected = revise(&f, person, &selected, renamed).await;
    assert_eq!(
        selected["agents"][1]["added"]["skills"][0]["version"],
        "2.0"
    );
    let mut removed = selected["plan"].clone();
    removed["agents"][1]["skill_ids"] = json!([]);
    let removed = signed(&f, person, id, edit(&selected, removed))
        .await
        .unwrap();
    assert_eq!(removed["plan"]["agents"][1]["skill_ids"], json!([]));
}

#[tokio::test]
async fn role_skills_use_the_saved_pin_only_after_confirmation_for_an_existing_agent() {
    use crate::services::assistant_team_service as team;
    let (mut f, person) = fixture().await;
    let (_server, _) = serve(&mut f).await;
    let catalog = setup_ornn(&f).await;
    let other = publish(&catalog, ONE, "3.1", &f.owner).await;
    let pin = publish(&catalog, ONE, "1.0", &f.owner).await;
    let db = &f.state.db;
    db.collection::<Document>(assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"skills":[bson::to_bson(&other).unwrap()]}},
        )
        .await
        .unwrap();
    let agent = copy_specialist(&f).await;
    let mut content = design();
    content["plan"]["agents"][1]["skill_refs"] =
        json!([{"id":ONE,"version":"1.0","name":"editing"}]);
    let draft = start(&f, person, content).await;
    let id = proposal_id(&draft);
    let mut plan = draft["plan"].clone();
    plan["agents"][1] =
        json!({"ref":"writer","job":"Write copy","kind":"specialist","id":agent.id});
    let card = signed(&f, person, id, edit(&draft, plan)).await.unwrap();
    assert_eq!(card["agents"][1]["added"]["skills"], json!([]));
    assert_eq!(card["agents"][1]["role_skills"][0]["state"], "not_selected");
    assert_eq!(card["agents"][1]["role_skills"][0]["version"], "1.0");
    let mut plan = card["plan"].clone();
    plan.as_object_mut().unwrap().remove("goal");
    plan["agents"][1]["skill_ids"] = json!([ONE]);
    let args =
        json!({"proposal_id":id, "version":card["version"], "digest":card["digest"], "plan":plan});
    assert_eq!(
        Box::pin(propose(&f.state, &f.chat, "revise_workspace", &args)).await,
        Err(schema::issue(
            "agents[1].skill_ids[0]",
            "skill_selection_requires_owner"
        ))
    );
    let selected = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    assert_eq!(
        selected["agents"][1]["added"]["skills"][0]["version"],
        "1.0"
    );
    signed(&f, person, id, confirm(&selected, "chief"))
        .await
        .unwrap();
    assert_eq!(
        signed(&f, person, id, creation(&selected, false)).await,
        Err(Error::Conflict)
    );
    assert!(
        team::agent(db, &f.owner, &agent.id)
            .await
            .unwrap()
            .skills
            .is_empty()
    );
    signed(&f, person, id, confirm(&selected, "writer"))
        .await
        .unwrap();
    signed(&f, person, id, creation(&selected, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&f, id)).await;
    assert_eq!(
        json!(team::agent(db, &f.owner, &agent.id).await.unwrap().skills),
        json!([pin])
    );
}

#[tokio::test]
async fn role_skills_import_only_the_pins_published_by_the_owners_agent() {
    use crate::models::guild_share;
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let builtin = json!({"source":"ornn","skill_id":TWO,"name":"formatting","version":"1.0","sha256":"c".repeat(64)});
    inherit(&f, &builtin).await;
    let runtime = &f.state.guild.as_ref().unwrap().runtime_id;
    let remote = "agt_00000000000000000000000001";
    studio(&f, &records);
    {
        let mut r = records.lock().unwrap();
        r.member_role = Some("admin".into());
        r.place["coordinator"] = json!(remote);
        r.departments.clear();
        r.agents = vec![
            json!({"id":remote,"state":"active","name":"Guide","description":"Guide",
            "owner":{"type":"member","id":MEMBER},"runtime_id":runtime,"external_id":f.chat.agent_id,
            "skills":[{"name":"editing","id":TWO},{"name":"other"},{"name":"formatting"}]}),
        ];
    }
    let db = &f.state.db;
    let now = bson::DateTime::now();
    db.collection::<Document>(guild_share::COLLECTION_NAME).insert_one(doc!{
        "_id":"share","user_id":&f.owner,"agent_id":&f.chat.agent_id,"workspace_id":WS,"runtime_id":runtime,
        "member_id":MEMBER,"remote_id":remote,"desired":true,"show_skills":true,"generation":1i64,
        "observed_generation":1i64,"status":"active","may_be_live":true,"created_at":now,"updated_at":now
    }).await.unwrap();
    db.collection::<Document>(assistant_agent::COLLECTION_NAME)
        .update_one(doc!{"_id":&f.chat.agent_id},doc!{"$set":{"skills":[
            {"source":"ornn","name":"editing","skill_id":ONE,"version":"1.0","sha256":"a".repeat(64)},
            {"source":"ornn","name":"unlisted","skill_id":Uuid::new_v4().to_string(),"version":"1.0","sha256":"b".repeat(64)}
        ]}}).await.unwrap();
    let preview = template(&f, person, json!({"action":"preview","workspace_id":WS}))
        .await
        .unwrap();
    assert_eq!(
        preview["content"]["plan"]["agents"][0]["skills"],
        json!(["editing", "other"])
    );
    assert_eq!(
        preview["content"]["plan"]["agents"][0]["skill_refs"],
        json!([{"name":"editing","id":ONE,"version":"1.0","sha256":"a".repeat(64)}])
    );
    assert!(!preview.to_string().contains(TWO));
    let saved = template(&f, person, save_template(&preview)).await.unwrap();
    assert_eq!(saved["format"], 2);
}

pub(super) async fn revise(
    f: &fixtures::Fixture,
    person: Person,
    card: &Value,
    plan: Value,
) -> Value {
    let id = proposal_id(card);
    let args =
        json!({"proposal_id":id,"version":card["version"],"digest":card["digest"],"plan":plan});
    Box::pin(propose(&f.state, &f.chat, "revise_workspace", &args))
        .await
        .unwrap();
    signed(f, person, id, Request::Read(None)).await.unwrap()
}

pub(super) fn saved_role(name: &str) -> Value {
    let mut content = design();
    content["plan"]["agents"][1]["skills"] = json!([name]);
    content["plan"]["agents"][1]["skill_refs"] = json!([{"name":name,"id":ONE,"version":"2.0"}]);
    content
}

async fn inherit(f: &fixtures::Fixture, pin: &Value) {
    use crate::models::assistant_system_skills as system;
    flag(f, flags::SYSTEM_SKILLS_FLAG_KEY, true).await;
    f.state.db.collection::<Document>(system::COLLECTION_NAME).insert_one(doc! {
        "_id":system::DOCUMENT_ID, "revision":1i64,"updated_by":&f.owner,"updated_at":bson::DateTime::now(),
        "skills":[{"reference":bson::to_bson(pin).unwrap(),"description":"Edit","size_bytes":1}]
    }).await.unwrap();
}

async fn copy_specialist(f: &fixtures::Fixture) -> assistant_agent::AssistantAgent {
    use crate::services::assistant_team_service as team;
    let (agent, _) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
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
    agent
}

#[tokio::test]
async fn saved_version_wins_over_two_personal_versions() {
    let (f, person) = fixture().await;
    let catalog = setup_ornn(&f).await;
    let other = copy_specialist(&f).await;
    for (version, agent) in [("1.0", &f.chat.agent_id), ("2.0", &other.id)] {
        let pin = publish(&catalog, ONE, version, &f.owner).await;
        f.state
            .db
            .collection::<Document>(assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":agent},
                doc! {"$set":{"skills":[bson::to_bson(&pin).unwrap()]}},
            )
            .await
            .unwrap();
    }
    let draft = start(&f, person, saved_role("editing")).await;
    let card = signed(&f, person, proposal_id(&draft), edit(&draft, fill(&draft)))
        .await
        .unwrap();
    assert_eq!(card["agents"][1]["added"]["skills"][0]["version"], "2.0");
}

#[tokio::test]
async fn saved_version_wins_over_an_inherited_version() {
    let (f, person) = fixture().await;
    let catalog = setup_ornn(&f).await;
    inherit(&f, &publish(&catalog, ONE, "1.0", &f.owner).await).await;
    publish(&catalog, ONE, "2.0", &f.owner).await;
    let draft = start(&f, person, saved_role("editing")).await;
    let card = signed(&f, person, proposal_id(&draft), edit(&draft, fill(&draft)))
        .await
        .unwrap();
    assert_eq!(
        card["agents"][1]["added"]["skills"],
        json!([{"id":ONE,"name":"editing","version":"2.0","disabled":false}])
    );
}

#[tokio::test]
async fn renamed_skill_keeps_the_saved_version() {
    let (f, person) = fixture().await;
    let catalog = setup_ornn(&f).await;
    publish(&catalog, ONE, "2.0", &f.owner).await;
    let draft = start(&f, person, saved_role("former-name")).await;
    let card = signed(&f, person, proposal_id(&draft), edit(&draft, fill(&draft)))
        .await
        .unwrap();
    assert_eq!(card["agents"][1]["added"]["skills"][0]["name"], "editing");
    assert_eq!(card["agents"][1]["role_skills"][0]["state"], "selected");
}

#[tokio::test]
async fn a_new_selection_requires_the_owner() {
    let (f, person) = fixture().await;
    let catalog = setup_ornn(&f).await;
    publish(&catalog, ONE, "2.0", &f.owner).await;
    Mock::given(path("/api/v1/skill-search"))
        .and(query_param("q", "editing"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"items":[{"guid":ONE,"name":"editing"}]}})),
        )
        .mount(&catalog)
        .await;
    let draft = start(&f, person, design()).await;
    let mut plan = fill(&draft);
    plan.as_object_mut().unwrap().remove("goal");
    plan["agents"][1]["skill_ids"] = json!([ONE]);
    let args = json!({"proposal_id":proposal_id(&draft),"version":draft["version"],"digest":draft["digest"],"plan":plan});
    assert_eq!(
        Box::pin(propose(&f.state, &f.chat, "revise_workspace", &args)).await,
        Err(schema::issue(
            "agents[1].skill_ids[0]",
            "skill_selection_requires_owner"
        ))
    );
}

#[tokio::test]
async fn specialist_rename_retains_omitted_skills() {
    let (f, person) = fixture().await;
    let catalog = setup_ornn(&f).await;
    publish(&catalog, ONE, "2.0", &f.owner).await;
    let draft = start(&f, person, saved_role("editing")).await;
    let card = signed(&f, person, proposal_id(&draft), edit(&draft, fill(&draft)))
        .await
        .unwrap();
    let mut plan = card["plan"].clone();
    plan.as_object_mut().unwrap().remove("goal");
    plan["agents"][1]["name"] = json!("Copywriter");
    plan["agents"][1]
        .as_object_mut()
        .unwrap()
        .remove("skill_ids");
    let revised = revise(&f, person, &card, plan).await;
    assert_eq!(revised["plan"]["agents"][1]["skill_ids"], json!([ONE]));
}

#[tokio::test]
async fn only_saved_roles_supply_template_identities() {
    let (f, person) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let mut content = saved_role("editing");
    let preview = template(&f, person, json!({"action":"preview","content":content}))
        .await
        .unwrap();
    let saved = template(&f, person, save_template(&preview)).await.unwrap();
    content["plan"]["agents"][0]["skills"] = json!(["editing"]);
    content["plan"]["agents"][0]["skill_refs"] = content["plan"]["agents"][1]["skill_refs"].clone();
    content["plan"]["agents"][1]["skills"] = json!(["editing", "proofreading"]);
    content["plan"]["agents"][1]["skill_refs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"proofreading","id":TWO,"version":"1.0"}));
    let button = inspect_template(&f,json!({"template":{"action":"save","template_id":saved["template_id"],"version":1,"content":content}})).await;
    let review = template(&f, person, json!({"action":"review","button_id":button["button_id"],"conversation_id":f.chat.conversation_id})).await.unwrap();
    let roles = &review["content"]["plan"]["agents"];
    assert_eq!(roles[0]["skills"], json!(["editing"]));
    assert!(roles[0].get("skill_refs").is_none());
    assert_eq!(
        roles[1]["skill_refs"],
        preview["content"]["plan"]["agents"][1]["skill_refs"]
    );
    assert_eq!(roles[1]["skills"], json!(["editing", "proofreading"]));
}

#[tokio::test]
async fn save_preview_shows_the_publisher_of_a_new_identity() {
    let (f, person) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let catalog = setup_ornn(&f).await;
    publish(&catalog, ONE, "2.0", &f.owner).await;
    let review = template(
        &f,
        person,
        json!({"action":"preview","content":saved_role("editing")}),
    )
    .await
    .unwrap();
    assert_eq!(review["skill_publishers"][ONE]["kind"], "person");
    assert!(!review.to_string().contains("Private author"));
}

#[tokio::test]
async fn creation_keeps_a_verified_choice_when_another_reference_is_unavailable() {
    let (mut f, person) = fixture().await;
    let (_server, _) = serve(&mut f).await;
    let catalog = setup_ornn(&f).await;
    let pin = publish(&catalog, ONE, "1.0", &f.owner).await;
    Mock::given(path("/api/v1/skill-search"))
        .and(query_param("q", "editing"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"items":[{"guid":ONE,"name":"editing"}]}})),
        )
        .mount(&catalog)
        .await;
    let mut content = saved_role("former-name");
    content["plan"]["agents"][1]["skills"] = json!(["editing", "former-name"]);
    let draft = start(&f, person, content).await;
    let id = proposal_id(&draft);
    let mut plan = fill(&draft);
    plan["agents"][1]["skill_ids"] = json!([ONE]);
    let card = signed(&f, person, id, edit(&draft, plan)).await.unwrap();
    for agent in ["chief", "writer"] {
        signed(&f, person, id, confirm(&card, agent)).await.unwrap();
    }
    signed(&f, person, id, creation(&card, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&f, id)).await;
    let writer = f
        .state
        .db
        .collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"user_id":&f.owner,"name":"writer"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(json!(writer.skills), json!([pin]));
    assert_eq!(card["plan"]["agents"][1]["skill_ids"], json!([ONE]));
    assert_eq!(card["agents"][1]["role_skills"][0]["state"], "selected");
    assert_eq!(card["agents"][1]["role_skills"][1]["state"], "missing");
}

#[tokio::test]
async fn saved_hash_must_match_the_readable_version() {
    let (f, person) = fixture().await;
    let catalog = setup_ornn(&f).await;
    publish(&catalog, ONE, "2.0", &f.owner).await;
    let mut content = saved_role("editing");
    content["plan"]["agents"][1]["skill_refs"][0]["sha256"] = json!("a".repeat(64));
    let draft = start(&f, person, content).await;
    let card = signed(&f, person, proposal_id(&draft), edit(&draft, fill(&draft)))
        .await
        .unwrap();
    assert_eq!(card["agents"][1]["role_skills"][0]["state"], "missing");
    assert_eq!(card["plan"]["agents"][1]["skill_ids"], json!([]));
}

async fn three_roles(
    f: &fixtures::Fixture,
    person: Person,
    count: usize,
) -> (Value, Value, MockServer) {
    let catalog = setup_ornn(f).await;
    let mut names = Vec::new();
    let mut refs = Vec::new();
    for i in 0..count {
        let id = Uuid::new_v4().to_string();
        let name = format!("editing-{i}");
        publish_named(&catalog, &id, "1.0", &f.owner, &name).await;
        refs.push(json!({"name":name,"id":id,"version":"1.0"}));
        names.push(name);
    }
    let mut content = design();
    content["plan"]["agents"].as_array_mut().unwrap().pop();
    for reference in ["writer", "reader", "editor"] {
        content["plan"]["agents"].as_array_mut().unwrap().push(json!({
            "ref":reference,"kind":"specialist","job":reference,"title":reference,"skills":names,"skill_refs":refs
        }));
    }
    let card = start(f, person, content).await;
    let mut plan = card["plan"].clone();
    for agent in &mut plan["agents"].as_array_mut().unwrap()[1..] {
        agent["kind"] = json!("new_specialist");
        agent["name"] = agent["ref"].clone();
    }
    (card, plan, catalog)
}

#[tokio::test]
async fn default_limit_applies_in_role_order_and_still_allows_personal_choices() {
    let (f, person) = fixture().await;
    let (draft, plan, _catalog) = three_roles(&f, person, 6).await;
    let id = proposal_id(&draft);
    let card = signed(&f, person, id, edit(&draft, plan)).await.unwrap();
    let sizes: Vec<_> = card["plan"]["agents"]
        .as_array()
        .unwrap()
        .iter()
        .skip(1)
        .map(|a| a["skill_ids"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [6, 6, 4]);
    let extra = &card["agents"][3]["role_skills"][4];
    assert_eq!(extra["state"], "not_selected");
    let mut more = card["plan"].clone();
    more["agents"][3]["skill_ids"]
        .as_array_mut()
        .unwrap()
        .push(extra["id"].clone());
    let revised = signed(&f, person, id, edit(&card, more)).await.unwrap();
    assert_eq!(revised["agents"][3]["role_skills"][4]["state"], "selected");
}

#[tokio::test]
async fn defaults_leave_a_full_plan_confirmable() {
    let (f, person) = fixture().await;
    let (draft, mut plan, _catalog) = three_roles(&f, person, 1).await;
    let id = proposal_id(&draft);
    for i in 1..=3 {
        plan["agents"][i]["instructions"] = json!("文".repeat(7100));
    }
    let size = serde_json::to_vec(&plan).unwrap().len();
    plan["goal"] = json!("x".repeat(65535 - size));
    let card = signed(&f, person, id, edit(&draft, plan)).await.unwrap();
    signed(
        &f,
        person,
        id,
        confirm_agent(&card, &card["plan"]["agents"][1]),
    )
    .await
    .unwrap();
    assert!(serde_json::to_vec(&card["plan"]).unwrap().len() <= 65536);
    assert_eq!(card["agents"][1]["role_skills"][0]["state"], "not_selected");
}

#[tokio::test]
async fn saved_identities_are_read_before_name_searches() {
    let (f, person) = fixture().await;
    let catalog = setup_ornn(&f).await;
    publish(&catalog, ONE, "2.0", &f.owner).await;
    let mut content = saved_role("editing");
    content["plan"]["agents"][1]["skills"] = json!(["other", "editing"]);
    let draft = start(&f, person, content).await;
    let before = catalog.received_requests().await.unwrap().len();
    signed(&f, person, proposal_id(&draft), edit(&draft, fill(&draft)))
        .await
        .unwrap();
    let calls = catalog.received_requests().await.unwrap();
    assert_eq!(calls[before].url.path(), format!("/api/v1/skills/{ONE}"));
}
