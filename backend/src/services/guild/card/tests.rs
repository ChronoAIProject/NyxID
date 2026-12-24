use super::*;
use crate::models::{
    assistant_settings::SystemSkillsForSpecialists,
    assistant_system_skills::{AssistantSystemSkills, SystemSkill},
    catalog_skill_revision::SkillReference,
};
use crate::services::assistant_team_service as team;
use crate::test_utils::connect_transaction_test_database;
use mongodb::bson::{self, DateTime};

fn pin(name: &str, disabled: bool) -> SkillReference {
    SkillReference {
        source: "ornn".into(),
        skill_id: name.into(),
        name: name.into(),
        version: "1".into(),
        sha256: "private".into(),
        dependencies: vec![],
        disabled,
    }
}

#[tokio::test]
async fn only_enabled_names_and_public_model_labels_are_projected() {
    let db = connect_transaction_test_database("workspace_card").await;
    let owner = uuid::Uuid::new_v4().to_string();
    let mut agent = team::ensure_nyxbot(&db, &owner).await.unwrap();
    let now = DateTime::now();
    let mut row: Share =
        bson::from_document(doc! {"_id":"row","agent_id":&agent.id,"user_id":&owner,
        "workspace_id":"workspace","runtime_id":"runtime","member_id":"member","desired":true,
        "generation":1_i64,"may_be_live":true,"status":"active","created_at":now,"updated_at":now})
        .unwrap();
    agent.skills = vec![pin("Visible", false), pin("Hidden", true)];
    agent
        .system_skill_overrides
        .insert("Disabled".into(), false);
    let context = system::Context {
        system: AssistantSystemSkills {
            id: "system".into(),
            revision: 1,
            updated_by: owner.clone(),
            updated_at: chrono::Utc::now(),
            skills: ["Builtin", "Hidden", "Disabled"]
                .into_iter()
                .map(|name| SystemSkill {
                    reference: pin(name, false),
                    description: "private".into(),
                    size_bytes: 42,
                })
                .collect(),
        },
        mode: SystemSkillsForSpecialists::Default,
        nyxbot_overrides: Default::default(),
    };
    let chosen = model(&db, &owner, "nyxagent/chat", Some("nyxagent/fast-model")).await;
    assert_eq!(chosen.as_deref(), Some("Fast model"));
    for choice in ["auto", "auto-thinking"] {
        assert_eq!(
            model(&db, &owner, "nyxagent/private", Some(choice))
                .await
                .as_deref(),
            Some("Default model")
        );
    }
    assert_eq!(
        model(&db, &owner, "nyxagent/chat", None).await.as_deref(),
        Some("Default model")
    );
    assert_eq!(
        model(&db, &owner, "nyxagent/research", Some("nyxagent/research"))
            .await
            .as_deref(),
        Some("Research")
    );
    assert!(
        model(&db, &owner, "nyxid/own-private", None)
            .await
            .is_none()
    );
    assert!(label(&"界".repeat(101)).is_none());
    assert!(label("api_key=private").is_none());
    let projection = |row: &Share| {
        project(
            row,
            agent.name.clone(),
            chosen.clone(),
            Some(&agent),
            Some(&context),
        )
    };
    let private = projection(&row);
    assert!(private.skills.is_empty() && private.model.is_none());
    row.show_model = true;
    assert!(projection(&row).skills.is_empty());
    row.show_skills = true;
    let shown = projection(&row);
    assert_eq!(shown.skills, ["Visible", "Builtin"]);
    assert_eq!(shown.model, chosen);
    assert!(!serde_json::to_string(&shown).unwrap().contains("private"));
    row.show_model = false;
    assert!(projection(&row).model.is_none());
    row.show_skills = false;
    assert!(projection(&row) == private);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn chosen_platform_model_uses_only_the_authorized_display_name() {
    use crate::models::{platform_model, user};
    let db = connect_transaction_test_database("workspace_model").await;
    let owner = uuid::Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_user(&owner, user::UserType::Person))
        .await
        .unwrap();
    let now = DateTime::now();
    db.collection::<bson::Document>("feature_flag_overrides").insert_one(doc!{
        "_id":"enabled","flag_key":platform_model_service::FLAG,"target_kind":"user","target_key":&owner,
        "enabled":true,"created_at":now,"updated_at":now,"updated_by":&owner
    }).await.unwrap();
    let models = db.collection::<bson::Document>(platform_model::COLLECTION_NAME);
    let id = "nyxid/opaque";
    models
        .insert_one(doc! {
            "_id":"internal","public_id":id,"display_name":"Studio 3","description":"private",
            "family":"open_model","lifecycle":"active","enabled":true,
            "entitlements":{"all_people":true},"revision":1_i64,"authorization_revision":1_i64,
            "routing_revision_id":"private","created_at":now,"updated_at":now
        })
        .await
        .unwrap();
    assert_eq!(
        model(&db, &owner, id, Some(id)).await.as_deref(),
        Some("Studio 3")
    );
    assert_eq!(
        model(&db, &owner, id, Some(policy::AUTO)).await.as_deref(),
        Some("Default model")
    );
    models
        .update_one(doc! {}, doc! {"$set":{"enabled":false}})
        .await
        .unwrap();
    assert!(model(&db, &owner, id, Some(id)).await.is_none());
    db.drop().await.unwrap();
}
