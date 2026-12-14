use super::*;
use crate::{
    models::{
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
        assistant_agent_learning::{
            AssistantAgentLearningProposal as Proposal, PROPOSALS_COLLECTION_NAME,
        },
        assistant_conversation::{AssistantConversation, TurnOrigin},
        catalog_skill_revision::SkillReference,
    },
    services::{
        assistant_agent_learning_review as review, assistant_authority_tests as authority_fixtures,
        assistant_skill_authoring::tests as authored, feature_flag_service as flags,
        org_agent_tests,
    },
    test_utils::test_auth_user,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[path = "mcp_skill_runtime_chain/authority.rs"]
mod authority;
#[path = "mcp_skill_runtime_chain/connections.rs"]
mod connections;
#[path = "mcp_skill_runtime_chain/diagnostics.rs"]
mod diagnostics;
#[path = "mcp_skill_runtime_chain/fixture.rs"]
mod fixture;
#[path = "mcp_skill_runtime_chain/org.rs"]
mod org;
#[path = "mcp_skill_runtime_chain/personal.rs"]
mod personal;
#[path = "mcp_skill_runtime_chain/refusals.rs"]
mod refusals;
#[path = "mcp_skill_runtime_chain/registry.rs"]
mod registry;

use fixture::{Chain, Turn};
use registry::{Published, Registry};

async fn agent(f: &Fixture, id: &str) -> AssistantAgent {
    f.state
        .db
        .collection(AGENTS)
        .find_one(doc! {"_id": id})
        .await
        .unwrap()
        .unwrap()
}

fn assert_ungranted(agent: &AssistantAgent) {
    assert!(agent.grants.service_ids.is_empty());
    assert!(agent.grants.platform_service_ids.is_empty());
    assert!(!agent.grants.account_read);
}

fn assert_no_body(value: &Value) {
    assert!(value.get("content").is_none(), "refusal disclosed content");
}

fn assert_error(value: &Value, error: &str, error_code: i64) {
    assert_eq!(value["error"], error);
    assert_eq!(value["error_code"], error_code);
    assert_no_body(value);
}
