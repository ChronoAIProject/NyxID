//! An organization job has no signed person. Only exact public attachments
//! reviewed for this share can supply guidance.
use super::*;
use crate::{
    errors::skill_read::SkillReadReason,
    models::{agent_operation_scope::OperationScopes, catalog_skill_revision::SkillReference},
    services::{
        agent_operation_scope_service as scope,
        agent_skill_service::{self as skills, OrnnReader},
        proxy_authorization::CanonicalPath,
        skill_template_catalog_service::PublicCatalogOrnnReader,
    },
};
use futures::{StreamExt, stream};
use std::time::Duration;

fn unavailable() -> AppError {
    AppError::SkillRead(SkillReadReason::SkillNotBound)
}

fn fingerprint(pin: &SkillReference) -> String {
    crate::services::assistant_continuation::canonical_digest(&serde_json::json!(pin))
}

pub(crate) fn included(pin: &SkillReference, approved: &[String]) -> bool {
    !pin.disabled && approved.contains(&fingerprint(pin))
}

pub(crate) fn restrict(agent: &mut AssistantAgent, approved: &[String]) {
    agent.skills.retain(|pin| included(pin, approved));
}

pub(crate) struct Reader<'a> {
    public: PublicCatalogOrnnReader,
    scopes: &'a OperationScopes,
}

#[async_trait::async_trait]
impl OrnnReader for Reader<'_> {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        let id = self.public.catalog_id.as_deref().ok_or_else(unavailable)?;
        let (route, query) = path
            .split_once('?')
            .map_or((path, None), |(p, q)| (p, Some(q)));
        let canonical = CanonicalPath::from_mcp_literal(route)?;
        let forwarding =
            scope::authorize(self.scopes, id, None, None, "GET", &canonical, false, false)?;
        if forwarding
            .as_deref()
            .is_some_and(|p| p.trim_start_matches('/') != route.trim_start_matches('/'))
        {
            return Err(unavailable());
        }
        scope::check_inputs(
            self.scopes,
            id,
            None,
            None,
            "GET",
            &canonical,
            query,
            &[],
            None,
        )?;
        self.public.get(path).await
    }
}

impl<'a> Reader<'a> {
    async fn load(db: &Database, agent: &'a AssistantAgent) -> AppResult<Self> {
        Ok(Self {
            public: PublicCatalogOrnnReader::load(db).await?,
            scopes: &agent.operation_scopes,
        })
    }

    async fn verify(&self, pin: &SkillReference) -> AppResult<()> {
        skills::validate(&skills::Selection {
            expected_revision: 0,
            skills: vec![pin.clone()],
        })?;
        let root = (&pin.skill_id, &pin.name, &pin.version, &pin.sha256);
        for (id, name, version, hash) in std::iter::once(root).chain(
            pin.dependencies
                .iter()
                .map(|d| (&d.skill_id, &d.name, &d.version, &d.sha256)),
        ) {
            skills::literal(id, version)?;
            let meta =
                skills::data(self, &format!("/api/v1/skills/{id}?version={version}")).await?;
            if meta["isPrivate"] != false
                || meta["guid"] != *id
                || meta["name"] != *name
                || meta["version"] != *version
                || meta["skillHash"] != *hash
            {
                return Err(unavailable());
            }
        }
        Ok(())
    }
}

/// The dialog and publication use the same probe, outside transactions.
/// Callers keep only exact fingerprints. A timeout cannot add a pin.
pub(in crate::services::guild) async fn selection(
    db: &Database,
    agent: &AssistantAgent,
) -> Vec<String> {
    if !agent.skills.iter().any(|p| !p.disabled) {
        return vec![];
    }
    let Ok(reader) = Reader::load(db, agent).await else {
        return vec![];
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let pins = agent
        .skills
        .iter()
        .filter(|p| !p.disabled)
        .take(16)
        .cloned()
        .collect::<Vec<_>>();
    stream::iter(pins)
        .map(|pin| {
            let reader = &reader;
            async move {
                tokio::time::timeout_at(deadline, reader.verify(&pin))
                    .await
                    .ok()?
                    .ok()?;
                Some(fingerprint(&pin))
            }
        })
        .buffered(4)
        .filter_map(futures::future::ready)
        .collect()
        .await
}

pub(in crate::services::guild) fn excluded(
    agent: &AssistantAgent,
    approved: &[String],
) -> Vec<String> {
    agent
        .skills
        .iter()
        .filter(|p| !p.disabled && !approved.contains(&fingerprint(p)))
        .map(|p| p.name.clone())
        .chain(agent.skillsets.iter().map(|p| p.name.clone()))
        .collect()
}

/// Check the entire dependency set even for a read of the root alone.
/// The normal attached reader authenticates the selected archive bytes.
pub(crate) async fn reader<'a>(
    db: &Database,
    access: &'a Access,
    selector: &str,
) -> AppResult<Reader<'a>> {
    let agent = &access.agent;
    let current = Box::pin(access.payer.recheck(db, &agent.user_id, &agent.user_id))
        .await?
        .ok_or_else(unavailable)?;
    if current.agent.skills != agent.skills {
        return Err(unavailable());
    }
    let pin = crate::services::assistant_system_skills_service::resolve(agent, None, selector)
        .ok_or_else(unavailable)?;
    let reader = Reader::load(db, agent).await.map_err(|_| unavailable())?;
    reader.verify(pin).await.map_err(|_| unavailable())?;
    Ok(reader)
}
