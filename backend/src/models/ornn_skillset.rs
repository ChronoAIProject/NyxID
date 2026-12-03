//! Exact Ornn skillset identities; master/member prose is never persisted.
use super::catalog_skill_revision::SkillPin;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsetReference {
    pub source: String,
    pub skillset_id: String,
    pub name: String,
    pub version: String,
    pub digest: String,
    pub instructions_sha256: String,
    pub direct_member_ids: Vec<String>,
    pub closure: Vec<SkillPin>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SkillsetMetadata {
    pub description: String,
    pub member_count: usize,
    pub closure_count: usize,
}

impl std::fmt::Debug for SkillsetMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillsetMetadata")
            .field("description", &"[redacted]")
            .field("member_count", &self.member_count)
            .field("closure_count", &self.closure_count)
            .finish()
    }
}
