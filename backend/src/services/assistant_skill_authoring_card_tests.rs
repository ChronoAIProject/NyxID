//! A person's own skill becomes a skill card (#2331), end to end through the
//! real writers: `draft_agent_skill` (NyxBot or a specialist), publication and
//! pinning through the owner review card in Auto and the automatic receipt in
//! Full access, the in-app Edit of an attached skill, then `propose_skill`,
//! the Start route and `skill_step` through to done.
//!
//! Ornn is a stateful fake behind the real `ornn-api` catalog row: it keeps
//! the exact bytes NyxID uploads and serves them back, so every later read
//! (pin verification, the card's outline, Start's check, the Edit prefill) is
//! of the package that was actually published.

use super::*;
use crate::{
    handlers::{assistant_agent_learning, assistant_skill_runs},
    models::{
        assistant_settings::AccessMode,
        assistant_skill_card::{CardOutcome, CardStatus},
        assistant_skill_run::{RunState, StepState},
    },
    services::{
        assistant_authority_tests::direct_fixture,
        skill_runs::{self, tests as runs},
    },
};
use axum::{
    Json,
    extract::{Path, State},
};
use std::{
    io::Read,
    sync::{Arc, Mutex},
};

// ── What the owner writes ───────────────────────────────────────────────

/// One skill in the NYX template, as the owner describes it.
struct Written {
    overview: [&'static str; 2],
    /// `(title, text, asks_you)`.
    steps: &'static [(&'static str, &'static str, bool)],
    needs: &'static str,
    produces: &'static str,
}

const WEEKLY: Written = Written {
    overview: [
        "You get a short weekly review of what moved, what is stuck and what comes next.",
        "I read your open work and write the review in plain words, ready to forward.",
    ],
    steps: &[
        (
            "Gather the week",
            "I collect what you finished and what is still open.",
            false,
        ),
        (
            "Agree the focus",
            "I show you the stuck items and ask which ones to cover.",
            true,
        ),
        (
            "Write the review",
            "I draft a concise review with one line per item.",
            false,
        ),
        ("Share it", "I send you the final review to forward.", false),
    ],
    needs: "Your open tasks for the week.",
    produces: "One weekly review.",
};

/// The owner's in-app edit of [`WEEKLY`]: one step fewer, the question moved
/// to the end, a different result.
const EDITED: Written = Written {
    overview: [
        "You get a short weekly review of what moved, what is stuck and what comes next.",
        "I flag anything overdue so nothing slips into next week unseen.",
    ],
    steps: &[
        (
            "Gather the week",
            "I collect what you finished and what is still open.",
            false,
        ),
        (
            "Write the review",
            "I draft the review and flag anything overdue.",
            false,
        ),
        (
            "Agree and send",
            "I show you the draft and send it once you agree.",
            true,
        ),
    ],
    needs: "Your open tasks for the week.",
    produces: "One weekly review with overdue items flagged.",
};

/// The SKILL.md body the owner writes: Overview, Approach, Needs and
/// produces, Details.
fn body(written: &Written) -> String {
    let steps: String = written
        .steps
        .iter()
        .enumerate()
        .map(|(index, (title, text, asks))| {
            format!(
                "{}. **{title}.** {text}\n{}",
                index + 1,
                if *asks { "   Asks you\n" } else { "" }
            )
        })
        .collect();
    format!(
        "## Overview\n{}\n\n{}\n\n## Approach\n{steps}\n## Needs and produces\nNeeds: {}\nProduces: {}\n\n## Details\nKeep each line under twenty words and check dates before sending.\n",
        written.overview[0], written.overview[1], written.needs, written.produces
    )
}

/// The outline a card must show for `written`: exactly the owner's words.
fn outline(written: &Written) -> Value {
    json!({
        "overview": written.overview.join("\n\n"),
        "steps": written.steps.iter().enumerate().map(|(index, (title, text, asks))| {
            let mut step = json!({"id": format!("step-{}", index + 1), "title": title, "text": text});
            if *asks {
                step["asks_you"] = json!(true);
            }
            step
        }).collect::<Vec<_>>(),
        "needs": written.needs,
        "produces": written.produces,
    })
}

// ── A stateful Ornn ─────────────────────────────────────────────────────

struct Published {
    skill_id: String,
    name: String,
    description: String,
    version: String,
    bytes: Vec<u8>,
}

#[derive(Clone, Default)]
struct Registry(Arc<Mutex<Vec<Published>>>);

fn packaged_skill_md(bytes: &[u8]) -> Option<String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    let name = archive
        .file_names()
        .filter_map(Result::ok)
        .find(|name| name.ends_with("SKILL.md"))?
        .into_owned();
    let mut text = String::new();
    archive
        .by_name(&name)
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// A top-level frontmatter value (NyxID writes JSON-quoted scalars).
fn front(skill_md: &str, key: &str) -> Option<String> {
    let rest = skill_md.strip_prefix("---\n")?;
    let front = &rest[..rest.find("\n---\n")?];
    let prefix = format!("{key}: ");
    let raw = front.lines().find_map(|line| line.strip_prefix(&prefix))?;
    serde_json::from_str(raw).ok()
}

fn data(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "data": value }))
}

fn missing(code: &str) -> ResponseTemplate {
    ResponseTemplate::new(404).set_body_json(json!({"code": code, "status": 404}))
}

impl Registry {
    /// The real `ornn-api` catalog row pointed at this registry.
    async fn serve(f: &Fixture) -> (MockServer, Self) {
        let server = setup_ornn(f).await;
        let registry = Self::default();
        let (handler, owner) = (registry.clone(), f.owner.clone());
        Mock::given(wiremock::matchers::any())
            .respond_with(move |request: &wiremock::Request| handler.respond(&owner, request))
            .mount(&server)
            .await;
        (server, registry)
    }

    fn version(&self, id: &str, version: &str) -> (String, String) {
        let published = self.0.lock().unwrap();
        let found = published
            .iter()
            .find(|p| p.skill_id == id && p.version == version)
            .expect("published version");
        (
            publication::hash(&found.bytes),
            packaged_skill_md(&found.bytes).unwrap(),
        )
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn respond(&self, owner: &str, request: &wiremock::Request) -> ResponseTemplate {
        let path = request.url.path();
        match (request.method.as_str(), path) {
            ("POST", "/api/v1/skill-format/validate") => {
                data(json!({"valid": true, "violations": []}))
            }
            ("POST", "/api/v1/skills") => self.store(None, &request.body),
            ("PUT", _) => match path
                .strip_prefix("/api/v1/skills/")
                .filter(|id| Uuid::parse_str(id).is_ok())
            {
                Some(id) => self.store(Some(id), &request.body),
                None => missing("not_found"),
            },
            ("GET", _) => self.read(owner, request),
            _ => missing("not_found"),
        }
    }

    fn store(&self, id: Option<&str>, bytes: &[u8]) -> ResponseTemplate {
        let Some(skill_md) = packaged_skill_md(bytes) else {
            return ResponseTemplate::new(400).set_body_json(json!({"code": "invalid_package"}));
        };
        let (Some(name), Some(description), Some(version)) = (
            front(&skill_md, "name"),
            front(&skill_md, "description"),
            front(&skill_md, "version"),
        ) else {
            return ResponseTemplate::new(400)
                .set_body_json(json!({"code": "invalid_frontmatter"}));
        };
        let mut published = self.0.lock().unwrap();
        let skill_id = match id {
            Some(id) if published.iter().any(|p| p.skill_id == id) => id.to_owned(),
            Some(_) => return missing("skill_not_found"),
            None => Uuid::new_v4().to_string(),
        };
        if published
            .iter()
            .any(|p| p.skill_id == skill_id && p.version == version)
        {
            return ResponseTemplate::new(409).set_body_json(json!({"code": "version_exists"}));
        }
        published.push(Published {
            skill_id: skill_id.clone(),
            name,
            description,
            version,
            bytes: bytes.to_vec(),
        });
        data(json!({ "guid": skill_id }))
    }

    fn read(&self, owner: &str, request: &wiremock::Request) -> ResponseTemplate {
        let Some(rest) = request.url.path().strip_prefix("/api/v1/skills/") else {
            return missing("not_found");
        };
        let segments: Vec<&str> = rest.split('/').collect();
        let published = self.0.lock().unwrap();
        // Oldest first, as published.
        let versions: Vec<&Published> = published
            .iter()
            .filter(|p| p.skill_id == segments[0])
            .collect();
        if versions.is_empty() {
            return missing("skill_not_found");
        }
        let exact = |version: &str| versions.iter().copied().find(|p| p.version == version);
        match segments.as_slice() {
            [_] => {
                let wanted = request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "version")
                    .map(|(_, value)| value.into_owned());
                let found = match wanted {
                    Some(version) => exact(&version),
                    None => versions.last().copied(),
                };
                match found {
                    Some(p) => data(json!({
                        "guid": p.skill_id, "name": p.name, "version": p.version,
                        "skillHash": publication::hash(&p.bytes), "description": p.description,
                        "isPrivate": true, "createdBy": owner, "sharedWithUsers": [],
                        "sharedWithOrgs": [], "grants": [], "metadata": {"category": "plain"},
                    })),
                    None => missing("skill_version_not_found"),
                }
            }
            [_, "closure"] => data(json!({"items": []})),
            [_, "versions"] => data(json!({"items": versions.iter().rev().map(|p| json!({
                "version": p.version, "skillHash": publication::hash(&p.bytes),
            })).collect::<Vec<_>>()})),
            [_, "versions", version, "download"] => match exact(version) {
                Some(p) => ResponseTemplate::new(200).set_body_bytes(p.bytes.clone()),
                None => missing("skill_version_not_found"),
            },
            _ => missing("not_found"),
        }
    }
}

// ── The person's steps ──────────────────────────────────────────────────

/// Learning and skill cards on for the owner, `mode` set, Ornn serving.
async fn ready(f: Fixture, mode: AccessMode) -> (Fixture, MockServer, Registry) {
    review::migrate_publication_targets(&f.state, false)
        .await
        .unwrap();
    feature_flag_service::set_platform_override(
        &f.state.db,
        learning::FLAG_KEY,
        &FlagTarget::User(f.owner.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
    skill_runs::ensure_indexes(&f.state.db).await.unwrap();
    runs::enable(&f).await;
    runs::set_mode(&f, mode).await;
    let (server, registry) = Registry::serve(&f).await;
    (f, server, registry)
}

/// The owner asks the fixture's agent for a skill; the agent calls the real
/// `nyxid__draft_agent_skill` handler in that owner turn.
async fn draft(f: &Fixture, skill_md: &str) -> (Value, bool) {
    runs::owner_turn(f, "Turn my weekly review into a skill").await;
    let chat = runs::chat(f).await;
    let args = json!({
        "scope": {"status": "complete", "omissions": []},
        "agent": &chat.agent_id,
        "name": "weekly-review",
        "description": "Prepare a weekly review",
        "skill_md": skill_md,
        "files": [{"path": "references/checklist.md", "content": "Verify dates before publishing."}],
    });
    Box::pin(crate::handlers::agent_skills::dispatch(
        &f.state,
        &chat,
        "draft_agent_skill",
        &args,
    ))
    .await
    .unwrap()
}

async fn acknowledgement(f: &Fixture, id: &Value) -> AssistantAcknowledgement {
    f.state
        .db
        .collection::<AssistantAcknowledgement>(
            crate::models::assistant_acknowledgement::COLLECTION_NAME,
        )
        .find_one(doc! {"_id": id.as_str().unwrap()})
        .await
        .unwrap()
        .unwrap()
}

/// Publish and pin the draft the way `mode` does in production: the owner
/// allows the review card (Auto), or Full access already did with a receipt.
async fn publish(f: &Fixture, mode: AccessMode, drafted: &(Value, bool)) {
    let (result, asks) = drafted;
    if mode == AccessMode::Autopilot {
        assert!(!asks, "{result}");
        assert_eq!(result["status"], "pinned", "{result}");
        let receipts = acks::history(&f.state.db, &f.owner, &f.row.id)
            .await
            .unwrap();
        assert!(
            receipts.iter().any(|receipt| receipt.status == "allowed"
                && receipt.decided_by.as_deref() == Some("access_mode")),
            "Full access leaves an automatic receipt"
        );
        return;
    }
    assert!(asks, "{result}");
    assert_eq!(result["error"], "acknowledgement_required", "{result}");
    let card = acknowledgement(f, &result["acknowledgement_id"]).await;
    assert_eq!(card.status, "pending");
    let decided = Box::pin(finish(f, card, true)).await.unwrap();
    assert_eq!(decided.status, "used");
}

/// The single pin, checked against the exact bytes Ornn holds: NyxID's
/// frontmatter, then exactly what the owner wrote.
async fn pinned(
    f: &Fixture,
    registry: &Registry,
    written: &Written,
    version: &str,
) -> crate::models::catalog_skill_revision::SkillReference {
    let agent = runs::agent(f).await;
    assert_eq!(agent.skills.len(), 1);
    let pin = agent.skills[0].clone();
    assert_eq!(pin.name, "weekly-review");
    assert_eq!(pin.version, version);
    assert!(pin.dependencies.is_empty());
    let (hash, skill_md) = registry.version(&pin.skill_id, version);
    assert_eq!(pin.sha256, hash);
    assert_eq!(front(&skill_md, "version").as_deref(), Some(version));
    let (_, owner_text) = skill_md.split_once("\n---\n").unwrap();
    assert_eq!(owner_text.trim(), body(written).trim());
    pin
}

/// `nyxid__*` skill-card tools through their real handler, as the live turn.
async fn tool(f: &Fixture, name: &str, args: Value) -> (Value, bool) {
    let chat = runs::chat(f).await;
    Box::pin(assistant_skill_runs::tool(&f.state, &chat, name, &args))
        .await
        .unwrap()
}

/// The owner says what they want; the agent proposes the attached skill.
async fn propose(f: &Fixture, skill_id: &str) -> (Value, bool) {
    runs::owner_turn(f, "Do my weekly review").await;
    tool(
        f,
        "propose_skill",
        json!({"skill": skill_id, "reason": "You asked for your weekly review"}),
    )
    .await
}

/// `POST …/skill-cards/{card_id}/start`, the owner's Start button, at the
/// card revision the app shows.
async fn press_start(f: &Fixture, card_id: &str) -> Value {
    let revision = runs::card(f, card_id).await.revision;
    let request = serde_json::from_value(
        json!({"idempotency_key": Uuid::new_v4().to_string(), "revision": revision}),
    )
    .unwrap();
    let Json(response) = Box::pin(assistant_skill_runs::start(
        State(f.state.clone()),
        crate::test_utils::test_auth_user(&f.owner),
        Path((f.row.id.clone(), card_id.to_owned())),
        Json(request),
    ))
    .await
    .unwrap();
    serde_json::to_value(response).unwrap()
}

/// What the owner's app shows for a card now.
async fn shown(f: &Fixture, card_id: &str) -> Value {
    let card = runs::card(f, card_id).await;
    let agent = runs::agent(f).await;
    serde_json::to_value(assistant_skill_runs::SkillCardResponse::new(
        card, &agent, true, None,
    ))
    .unwrap()
}

/// A card for the pinned skill whose outline is exactly `written`; Start;
/// the next turn carries it out step by step to done.
async fn card_runs_to_done(
    f: &Fixture,
    pin: &crate::models::catalog_skill_revision::SkillReference,
    written: &Written,
) {
    let (proposed, refused) = propose(f, &pin.skill_id).await;
    assert!(!refused, "{proposed}");
    let card_id = runs::id(&proposed, 0);
    let card = runs::card(f, &card_id).await;
    assert_eq!(card.status, CardStatus::Open);
    assert!(card.attached_at_proposal);
    assert_eq!(
        (
            &card.skill.skill_id,
            &card.skill.version,
            &card.skill.sha256
        ),
        (&pin.skill_id, &pin.version, &pin.sha256)
    );
    assert_eq!(
        serde_json::to_value(&card.outline).unwrap(),
        outline(written)
    );
    // The app shows the same outline (its response always carries `asks_you`).
    let mut in_app = outline(written);
    for step in in_app["steps"].as_array_mut().unwrap() {
        step["asks_you"] = json!(step["asks_you"] == true);
    }
    let card_shown = shown(f, &card_id).await;
    assert_eq!(card_shown["outline"], in_app);
    assert_eq!(card_shown["start_mode"], "start");
    // The owner presses Start while the agent's turn is still running: the
    // start waits for it, and the next turn carries it out.
    assert_eq!(press_start(f, &card_id).await["outcome"], "queued");
    runs::event_turn(f).await.unwrap();
    let run = runs::runs_of(f)
        .await
        .into_iter()
        .find(|run| run.card_id == card_id)
        .expect("Start opened a run");
    assert_eq!(runs::card(f, &card_id).await.status, CardStatus::Started);
    assert_eq!(
        run.steps
            .iter()
            .map(|step| (step.title.as_str(), step.asks_you))
            .collect::<Vec<_>>(),
        written
            .steps
            .iter()
            .map(|(title, _, asks)| (*title, *asks))
            .collect::<Vec<_>>()
    );
    assert_eq!(run.steps[0].state, StepState::Running);
    let step = |id: &str, status: &str| json!({"run_id": &run.id, "step_id": id, "status": status});
    for (index, run_step) in run.steps.iter().enumerate() {
        if index > 0 {
            let (value, refused) = tool(f, "skill_step", step(&run_step.id, "running")).await;
            assert!(!refused, "{value}");
        }
        if run_step.asks_you {
            // The agent asks the owner, then carries on with the answer.
            for status in ["waiting", "running"] {
                let (value, refused) = tool(f, "skill_step", step(&run_step.id, status)).await;
                assert!(!refused, "{value}");
            }
        }
        let (value, refused) = tool(f, "skill_step", step(&run_step.id, "done")).await;
        assert!(!refused, "{value}");
    }
    let ended = skill_runs::runs::get(&f.state.db, &f.owner, &f.row.id, &run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended.state, RunState::Done);
    assert!(!ended.open);
    assert!(ended.steps.iter().all(|s| s.state == StepState::Done));
    assert!(runs::row(f).await.open_skill_run_id.is_none());
}

// ── The answers ─────────────────────────────────────────────────────────

/// NyxBot drafts the owner's skill in the NYX template; it is published and
/// pinned through the review card in Auto and with the receipt in Full
/// access; its card shows exactly the owner's outline and runs to done.
#[tokio::test]
async fn nyxbot_drafts_the_owners_skill_and_it_becomes_a_card_that_runs_to_done() {
    for mode in [AccessMode::Nyxmode, AccessMode::Autopilot] {
        let (f, _server, registry) =
            ready(orchestrator_fixture("own_skill_card_nyxbot").await, mode).await;
        assert!(runs::agent(&f).await.is_nyxbot());
        let drafted = draft(&f, &body(&WEEKLY)).await;
        assert!(
            drafted.0.get("outline_warnings").is_none(),
            "a template draft has no warnings: {}",
            drafted.0
        );
        publish(&f, mode, &drafted).await;
        assert_eq!(registry.count(), 1);
        let pin = pinned(&f, &registry, &WEEKLY, "1.0").await;
        card_runs_to_done(&f, &pin, &WEEKLY).await;
        f.state.db.drop().await.unwrap();
    }
}

/// The same for a specialist drafting its own skill in the owner's direct
/// chat, and proposing it there.
#[tokio::test]
async fn a_specialist_drafts_its_own_skill_and_it_becomes_a_card_that_runs_to_done() {
    for mode in [AccessMode::Nyxmode, AccessMode::Autopilot] {
        let (f, _server, registry) =
            ready(direct_fixture("own_skill_card_specialist").await, mode).await;
        assert!(!runs::agent(&f).await.is_nyxbot());
        let drafted = draft(&f, &body(&WEEKLY)).await;
        assert!(drafted.0.get("outline_warnings").is_none(), "{}", drafted.0);
        publish(&f, mode, &drafted).await;
        let pin = pinned(&f, &registry, &WEEKLY, "1.0").await;
        // The specialist's own skill: NyxBot's agent is untouched.
        let nyxbot = team::ensure_nyxbot(&f.state.db, &f.owner).await.unwrap();
        assert!(nyxbot.skills.is_empty());
        card_runs_to_done(&f, &pin, &WEEKLY).await;
        f.state.db.drop().await.unwrap();
    }
}

/// The owner's Edit of the attached skill in the app: the prefill is what
/// they wrote, the edited version is published as 1.1 and re-pinned through
/// its review card, the card for 1.0 goes stale with `pin_changed`, and a
/// new card shows the edited outline.
#[tokio::test]
async fn the_owners_in_app_edit_republishes_and_the_old_card_goes_stale() {
    let (f, _server, registry) = ready(
        orchestrator_fixture("own_skill_card_edit").await,
        AccessMode::Nyxmode,
    )
    .await;
    let drafted = draft(&f, &body(&WEEKLY)).await;
    publish(&f, AccessMode::Nyxmode, &drafted).await;
    let old_pin = pinned(&f, &registry, &WEEKLY, "1.0").await;
    let (proposed, refused) = propose(&f, &old_pin.skill_id).await;
    assert!(!refused, "{proposed}");
    let old_card = runs::id(&proposed, 0);
    runs::settle(&f, None).await;

    // Edit: an improve draft prefilled from the exact pinned package.
    let auth = crate::test_utils::test_auth_user(&f.owner);
    let agent_id = f.chat.agent_id.clone();
    let (status, Json(improved)) = Box::pin(crate::handlers::agent_skills::improve(
        State(f.state.clone()),
        auth.clone(),
        Path((agent_id.clone(), old_pin.skill_id.clone())),
    ))
    .await
    .unwrap();
    assert_eq!(status, axum::http::StatusCode::CREATED);
    let proposal = f
        .state
        .db
        .collection::<AssistantAgentLearningProposal>(PROPOSALS_COLLECTION_NAME)
        .find_one(doc! {"_id": &improved.proposal_id})
        .await
        .unwrap()
        .unwrap();
    let mut prefill: GeneratedProposal = serde_json::from_slice(
        &crate::services::assistant_learning_record::body(&f.state.encryption_keys, &proposal)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(prefill.skill_md.trim(), body(&WEEKLY).trim());
    assert_eq!(
        prefill.base_skill.as_ref().map(|b| (&b.version, &b.sha256)),
        Some((&old_pin.version, &old_pin.sha256))
    );
    // The owner rewrites it and saves; a fresh review card replaces the first.
    prefill.skill_md = body(&EDITED);
    let request: assistant_agent_learning::EditBody = serde_json::from_value(json!({
        "revision": proposal.revision,
        "draft": serde_json::to_value(&prefill).unwrap(),
    }))
    .unwrap();
    let Json(edited) = Box::pin(assistant_agent_learning::edit(
        State(f.state.clone()),
        auth,
        Path((agent_id.clone(), improved.proposal_id.clone())),
        Json(request),
    ))
    .await
    .unwrap();
    assert_eq!(edited["status"], "updated", "{edited}");
    let review = acknowledgement(&f, &edited["acknowledgement_id"]).await;
    assert_ne!(review.id, improved.acknowledgement_id);
    assert_eq!(
        Box::pin(finish(&f, review, true)).await.unwrap().status,
        "used"
    );
    let new_pin = pinned(&f, &registry, &EDITED, "1.1").await;
    assert_eq!(new_pin.skill_id, old_pin.skill_id);
    assert_eq!(registry.count(), 2);

    // The 1.0 card: shown stale at once, and Start keeps it stale.
    let before = shown(&f, &old_card).await;
    assert_eq!(before["status"], "stale", "{before}");
    assert_eq!(before["outcome"], "pin_changed", "{before}");
    assert!(before["start_mode"].is_null());
    assert_eq!(press_start(&f, &old_card).await["outcome"], "stale");
    let stale = runs::card(&f, &old_card).await;
    assert_eq!(stale.status, CardStatus::Stale);
    assert_eq!(stale.outcome, Some(CardOutcome::PinChanged));
    assert!(runs::runs_of(&f).await.is_empty());

    // The edited version proposes a card with the new outline, and runs.
    card_runs_to_done(&f, &new_pin, &EDITED).await;
    f.state.db.drop().await.unwrap();
}

/// A draft outside the template publishes as before, with template advice,
/// and can never become a card.
#[tokio::test]
async fn a_draft_outside_the_template_publishes_with_warnings_but_never_becomes_a_card() {
    let (f, _server, registry) = ready(
        orchestrator_fixture("own_skill_card_no_outline").await,
        AccessMode::Nyxmode,
    )
    .await;
    let drafted = draft(
        &f,
        "# Weekly review\n1. Check outstanding work.\n2. Write a concise report.",
    )
    .await;
    let codes: Vec<&str> = drafted.0["outline_warnings"]
        .as_array()
        .expect("template advice")
        .iter()
        .map(|warning| warning["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["missing_overview"]);
    publish(&f, AccessMode::Nyxmode, &drafted).await;
    let pin = runs::agent(&f).await.skills[0].clone();
    assert_eq!(pin.sha256, registry.version(&pin.skill_id, "1.0").0);
    let (refused_with, refused) = propose(&f, &pin.skill_id).await;
    assert!(refused, "{refused_with}");
    assert_eq!(
        refused_with["error"], "outline_unavailable",
        "{refused_with}"
    );
    assert!(runs::cards_of(&f).await.is_empty());
    f.state.db.drop().await.unwrap();
}
