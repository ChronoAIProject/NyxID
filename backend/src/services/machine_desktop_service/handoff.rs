//! Task-scoped desktop notes enter only the transaction that admits their
//! continuation. The ordinary conversation event queue never holds the note.
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::{AgentEvent, AssistantConversation, TurnOrigin},
        assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES},
        machine_desktop::{COLLECTION_NAME as DESKTOPS, MachineDesktop},
        nyxbot_channel::{NyxbotWatch, WATCHES_COLLECTION_NAME as WATCHES},
    },
    services::{assistant_nyxagent as engine, nyxbot_watch_service},
};
use chrono::Utc;
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
};
use serde::Deserialize;
use uuid::Uuid;

pub(crate) const EVENT_KIND: &str = "machine_control_note";

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Note {
    pub request_id: Uuid,
    pub turn_id: Uuid,
    pub desktop_session_id: Uuid,
    pub text: String,
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied,
    Accepted,
    Unavailable,
    Failed,
    Unconfirmed,
    Conflict,
}

impl Note {
    pub fn valid(&self) -> bool {
        !self.text.trim().is_empty() && self.text.len() <= 1000
    }
}

#[derive(Clone)]
pub(crate) struct Continuation {
    pub desktop: MachineDesktop,
    pub note: Note,
}

pub(crate) fn supported(row: &AssistantConversation) -> bool {
    !row.guest_turn
        && !row.shared_agent_thread
        && row.collaboration.is_none()
        && !row.invocation_controlled
        && super::super::assistant_invocation_service::require_owner_conversation(row).is_ok()
}

pub(crate) fn source_turn(row: &AssistantConversation, desktop: &MachineDesktop) -> Option<String> {
    let turn = engine::live_turn(row, Utc::now())?;
    if !supported(row)
        || !matches!(turn.origin, TurnOrigin::User | TurnOrigin::Event)
        || turn.stop_requested
        || turn.voice_request_id.is_some()
        || turn.automation_work.is_some()
        || turn.invocation_id.is_some()
        || turn.execution_task.is_some()
        || !turn.activities.iter().any(|activity| {
            activity
                .machine
                .as_ref()
                .is_some_and(|machine| machine.node_id == desktop.node_id)
        })
    {
        return None;
    }
    Some(turn.turn_id.clone())
}

impl Continuation {
    fn watch_filter(&self) -> bson::Document {
        doc! {
            "user_id": &self.desktop.user_id,
            "conversation_id": &self.desktop.conversation_id,
            "kind": "machine_control", "status": "pending",
            "connect_link_id": &self.desktop.id,
            "source_turn_id": self.note.turn_id.to_string(),
            "desktop_session_id": &self.desktop.session_id,
            "desktop_control_revision": self.desktop.revision - 1,
            "invocation_id": bson::Bson::Null,
            "expires_at": {"$gt": bson::DateTime::now()},
        }
    }

    fn release_filter(&self) -> bson::Document {
        let mut filter = super::returned_control_filter(&self.desktop);
        filter.insert("task_note_until", doc! {"$gt": bson::DateTime::now()});
        filter
    }

    pub async fn waiting(&self, db: &Database) -> AppResult<bool> {
        let unchanged = db
            .collection::<bson::Document>(DESKTOPS)
            .find_one(self.release_filter())
            .projection(doc! {"_id": 1})
            .await?
            .is_some();
        Ok(unchanged
            && db
                .collection::<bson::Document>(WATCHES)
                .find_one(self.watch_filter())
                .projection(doc! {"_id": 1})
                .await?
                .is_some())
    }

    pub fn receipt_id(&self) -> String {
        Uuid::new_v5(
            &Uuid::NAMESPACE_OID,
            format!(
                "nyxid:desktop-handoff:{}:{}:{}",
                self.desktop.user_id, self.desktop.session_id, self.note.request_id,
            )
            .as_bytes(),
        )
        .to_string()
    }

    pub async fn recorded(&self, db: &Database) -> AppResult<Option<Outcome>> {
        let messages = db.collection::<AssistantMessage>(MESSAGES);
        let turn_id = self.note.turn_id.to_string();
        let request_id = self.receipt_id();
        let message = messages
            .find_one(doc! {
                "_id": self.receipt_id(),
                "user_id": &self.desktop.user_id,
                "conversation_id": &self.desktop.conversation_id,
                "role": "event",
            })
            .await?;
        if let Some(message) = message {
            return Ok(Some(
                if message.text == self.note.text
                    && message
                        .turn_metadata
                        .as_ref()
                        .and_then(|m| m.desktop_handoff_turn_id.as_deref())
                        == Some(turn_id.as_str())
                {
                    Outcome::Accepted
                } else {
                    Outcome::Conflict
                },
            ));
        }
        Ok(messages
            .find_one(doc! {
                "user_id": &self.desktop.user_id,
                "conversation_id": &self.desktop.conversation_id,
                "steering.client_request_id": request_id,
            })
            .await?
            .map(|message| {
                if message.turn_id != turn_id || message.text != self.note.text {
                    return Outcome::Conflict;
                }
                match message
                    .steering
                    .as_ref()
                    .map(|receipt| receipt.outcome.as_str())
                {
                    Some("applied") => Outcome::Applied,
                    Some("refused") => Outcome::Failed,
                    _ => Outcome::Unconfirmed,
                }
            }))
    }

    pub(crate) async fn claim_watch(
        &self,
        db: &Database,
        session: &mut ClientSession,
    ) -> AppResult<NyxbotWatch> {
        let release = db
            .collection::<MachineDesktop>(DESKTOPS)
            .update_one(
                self.release_filter(),
                doc! {"$unset": {"task_note_until": ""}},
            )
            .session(&mut *session)
            .await?;
        if release.matched_count != 1 {
            return Err(AppError::AssistantTurnRequired);
        }
        db.collection::<NyxbotWatch>(WATCHES)
            .find_one_and_update(self.watch_filter(), doc! {"$set": {"status": "done"}})
            .session(&mut *session)
            .await?
            .ok_or(AppError::AssistantTurnRequired)
    }

    pub(crate) async fn admit(
        &self,
        db: &Database,
        session: &mut ClientSession,
        row: &AssistantConversation,
    ) -> AppResult<AgentEvent> {
        let refused = || AppError::AssistantTurnRequired;
        let desktop = &self.desktop;
        if !supported(row)
            || desktop.user_id != row.user_id
            || desktop.conversation_id.as_deref() != Some(row.id.as_str())
            || row.active_turn.is_some()
        {
            return Err(refused());
        }
        let turn_id = self.note.turn_id.to_string();
        let last = db
            .collection::<AssistantMessage>(MESSAGES)
            .find_one(doc! {
                "conversation_id": &row.id, "user_id": &row.user_id,
                "steering": bson::Bson::Null,
            })
            .sort(doc! {"seq": -1})
            .session(&mut *session)
            .await?;
        if !last.is_some_and(|message| {
            message.turn_id == turn_id
                && message.role == "assistant"
                && (message.status == "completed"
                    || message.error_code.as_deref() == Some("cancelled"))
                && message.retry_claimed_by.is_none()
                && message.execution_task.is_none()
                && message.automation_work.is_none()
                && row.context_reset_at.is_none_or(|at| {
                    at < message.created_at
                        || (at == message.created_at
                            && (row.context_reset_reason.as_deref() == Some("stopped")
                                || (row.context_reset_reason.as_deref() == Some("session_lost")
                                    && message.status == "completed"
                                    && message.turn_metadata.as_ref().is_some_and(|metadata| {
                                        metadata.machine_handoff.is_some()
                                    }))))
                })
        }) {
            return Err(refused());
        }
        // Write both sources so another takeover, a legacy wake or a new turn
        // racing this transaction wins or loses before the note can be seen.
        let watch = self.claim_watch(db, session).await?;
        Ok(nyxbot_watch_service::watch_event(
            &watch,
            EVENT_KIND,
            format!(
                "The owner returned control of the desktop. Observe its state fresh and continue the original task ({}). Owner note: {}",
                turn_id,
                serde_json::to_string(&self.note.text).expect("string serialization"),
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::assistant_team;
    use crate::services::assistant_authority_tests::orchestrator_fixture;

    #[tokio::test]
    async fn desktop_note_claims_exact_wait_and_replays_receipt_without_queueing() {
        for (handoff, interrupted, replacement) in [
            (false, false, false),
            (true, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let f = orchestrator_fixture("exact_desktop_note").await;
            let db = &f.state.db;
            let turn_id = f.row.active_turn.as_ref().unwrap().turn_id.clone();
            let desktop = super::super::open(db, &f.owner, "machine", Some(&f.row.id))
                .await
                .unwrap();
            let desktop = super::super::take(db, &desktop, "viewer").await.unwrap();
            let desktop = super::super::controlled(db, &desktop, "viewer")
                .await
                .unwrap();
            let watch_id = Uuid::new_v4().to_string();
            db.collection::<bson::Document>(WATCHES).insert_one(doc! {
                "_id": &watch_id, "user_id": &f.owner, "conversation_id": &f.row.id,
                "kind": "machine_control", "status": "pending",
                "connect_link_id": &desktop.id, "source_turn_id": &turn_id,
                "desktop_session_id": &desktop.session_id, "desktop_control_revision": desktop.revision,
                "created_at": bson::DateTime::now(),
                "expires_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(2)),
            }).await.unwrap();
            let desktop = super::super::release_with_note_window(
                db,
                &desktop,
                "viewer",
                "",
                Some(Utc::now() + chrono::Duration::minutes(2)),
            )
            .await
            .unwrap();
            let desktop = super::super::returned(db, &desktop).await.unwrap();
            let continuation = Continuation {
                note: Note {
                    request_id: Uuid::new_v4(),
                    turn_id: Uuid::parse_str(&turn_id).unwrap(),
                    desktop_session_id: Uuid::parse_str(&desktop.session_id).unwrap(),
                    text: "Selected the output folder.".into(),
                },
                desktop,
            };
            assert!(continuation.waiting(db).await.unwrap());
            let mut wrong = continuation.clone();
            wrong.note.turn_id = Uuid::new_v4();
            assert!(!wrong.waiting(db).await.unwrap());
            let watches = db.collection::<bson::Document>(WATCHES);
            watches.update_one(
                doc! {"_id": &watch_id},
                doc! {"$unset": {"desktop_session_id": "", "desktop_control_revision": "", "source_turn_id": ""}},
            ).await.unwrap();
            assert!(
                !continuation.waiting(db).await.unwrap(),
                "legacy waits offer no task authority"
            );
            watches
                .update_one(
                    doc! {"_id": &watch_id},
                    doc! {"$set": {
                        "desktop_session_id": &continuation.desktop.session_id,
                        "desktop_control_revision": continuation.desktop.revision - 1,
                        "source_turn_id": &turn_id,
                    }},
                )
                .await
                .unwrap();
            if handoff {
                engine::machine_handoff(db, &f.row, "Lab", true)
                    .await
                    .unwrap();
                let current = engine::get(db, &f.owner, &f.row.id).await.unwrap();
                assert!(!current.active_turn.as_ref().unwrap().stop_requested);
                if interrupted {
                    db.collection::<bson::Document>(
                        crate::models::assistant_conversation::COLLECTION_NAME,
                    )
                    .update_one(
                        doc! {"_id": &f.row.id},
                        doc! {"$set": {"active_turn.engine_attempts": 1_i64}},
                    )
                    .await
                    .unwrap();
                    engine::finish_turn(
                        db,
                        &current,
                        &current.credential_api_key_id,
                        &Uuid::new_v4().to_string(),
                        &engine::TurnResult {
                            text: String::new(),
                            session_id: None,
                            response_id: None,
                            error: Some(engine::TurnError::internal(
                                "turn_timeout",
                                "machine_handoff",
                            )),
                        },
                    )
                    .await
                    .unwrap();
                    let settled = engine::get(db, &f.owner, &f.row.id).await.unwrap();
                    assert_eq!(
                        settled.context_reset_reason.as_deref(),
                        Some("session_lost")
                    );
                } else {
                    f.finish_turn(&current).await;
                }
                let reply = engine::messages(db, &f.owner, &f.row.id, 10, None)
                    .await
                    .unwrap();
                let reply = reply.last().unwrap();
                assert_eq!(reply.status, "completed");
                assert!(reply.error_code.is_none());
                assert!(
                    reply
                        .turn_metadata
                        .as_ref()
                        .unwrap()
                        .machine_handoff
                        .as_ref()
                        .unwrap()
                        .requested
                );
            } else {
                assert!(
                    engine::force_stop(db, &f.owner, &f.row.id, &turn_id)
                        .await
                        .unwrap()
                );
            }
            if replacement {
                let later = f
                    .begin_turn(TurnOrigin::User, "Work on a different task")
                    .await;
                assert!(
                    !engine::turn_input(&later, &assistant_team::event_turn(&f.row.id))
                        .contains(&continuation.note.text)
                );
                f.finish_turn(&later).await;
            }
            let claim = engine::claim_turn_with_handoff(
                db,
                &f.owner,
                assistant_team::event_turn(&f.row.id),
                &f.state.encryption_keys,
                None,
                None,
                Some(continuation.clone()),
            )
            .await;
            if replacement {
                assert!(matches!(claim, Err(AppError::AssistantTurnRequired)));
                assert!(continuation.recorded(db).await.unwrap().is_none());
            } else {
                let claim = claim.unwrap();
                let input =
                    engine::turn_input(&claim.conversation, &assistant_team::event_turn(&f.row.id));
                assert!(input.contains(&continuation.note.text));
                assert_eq!(input.matches(&continuation.note.text).count(), 1);
                assert!(claim.conversation.pending_events.is_empty());
                assert!(!continuation.waiting(db).await.unwrap());
                assert!(
                    !super::super::clear_note_window(db, &continuation.desktop)
                        .await
                        .unwrap(),
                    "a committed note has consumed the window and its ordinary wake",
                );
                assert!(matches!(
                    continuation.recorded(db).await.unwrap(),
                    Some(Outcome::Accepted)
                ));
                let mut changed = continuation.clone();
                changed.note.text = "Different note".into();
                assert!(matches!(
                    changed.recorded(db).await.unwrap(),
                    Some(Outcome::Conflict)
                ));
                assert!(matches!(
                    continuation.recorded(db).await.unwrap(),
                    Some(Outcome::Accepted)
                ));
                let mut replacement = assistant_team::event_turn(&f.row.id);
                replacement.origin = TurnOrigin::User;
                replacement.text = "Start different work before the note is consumed".into();
                assert!(matches!(
                    engine::claim_turn(
                        db,
                        &f.owner,
                        replacement,
                        &f.state.encryption_keys,
                        None,
                        None
                    )
                    .await,
                    Err(AppError::AssistantTurnActive)
                ));
                f.finish_turn(&claim.conversation).await;
                let next = f
                    .begin_turn(TurnOrigin::User, "Work on the next task")
                    .await;
                assert!(next.active_turn.unwrap().events.is_empty());
            }
            db.drop().await.unwrap();
        }
    }

    #[tokio::test]
    async fn desktop_note_reserves_running_steer_only_for_the_bound_control_revision() {
        use crate::models::assistant_conversation::{COLLECTION_NAME, RunningResponse};
        use crate::services::assistant_steering::{self, Admission};

        let f = orchestrator_fixture("desktop_note_running_steer").await;
        let db = &f.state.db;
        let turn_id = &f.row.active_turn.as_ref().unwrap().turn_id;
        let desktop = super::super::open(db, &f.owner, "machine", Some(&f.row.id))
            .await
            .unwrap();
        let desktop = super::super::take(db, &desktop, "viewer").await.unwrap();
        let desktop = super::super::controlled(db, &desktop, "viewer")
            .await
            .unwrap();
        db.collection::<bson::Document>(COLLECTION_NAME)
            .update_one(doc! {"_id": &f.row.id}, doc! {"$push": {"active_turn.activities": {
                "id": "desktop-operation", "label": "machine_computer", "status": "completed",
                "started_at": bson::DateTime::now(),
                "machine": {"operation_id": "desktop-operation", "node_id": &desktop.node_id,
                    "agent_id": "agent", "action": "get_window_state", "status": "completed", "preview_enabled": false},
            }}})
            .await.unwrap();
        let running = RunningResponse {
            credential_api_key_id: f.row.credential_api_key_id.clone(),
            response_id: "expected-response".into(),
            session_id: "expected-session".into(),
        };
        assert!(
            assistant_steering::set_running_response(db, &f.row, Some(&running))
                .await
                .unwrap()
        );
        db.collection::<bson::Document>(WATCHES).insert_one(doc! {
            "_id": Uuid::new_v4().to_string(), "user_id": &f.owner, "conversation_id": &f.row.id,
            "kind": "machine_control", "status": "pending", "connect_link_id": &desktop.id,
            "source_turn_id": turn_id, "desktop_session_id": &desktop.session_id,
            "desktop_control_revision": desktop.revision, "created_at": bson::DateTime::now(),
            "expires_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(2)),
        }).await.unwrap();
        let desktop = super::super::release_with_note_window(
            db,
            &desktop,
            "viewer",
            "",
            Some(Utc::now() + chrono::Duration::minutes(2)),
        )
        .await
        .unwrap();
        let desktop = super::super::returned(db, &desktop).await.unwrap();
        let note = Note {
            request_id: Uuid::new_v4(),
            turn_id: Uuid::parse_str(turn_id).unwrap(),
            desktop_session_id: Uuid::parse_str(&desktop.session_id).unwrap(),
            text: "The folder is selected.".into(),
        };
        let handoff = Continuation { desktop, note };
        let request_id = handoff.receipt_id();
        let owner = &f.owner;
        let conversation = &f.row.id;
        let reserve = |handoff: Continuation| {
            let request_id = &request_id;
            async move {
                let text = handoff.note.text.clone();
                assistant_steering::reserve_with_desktop(
                    db,
                    owner,
                    conversation,
                    turn_id,
                    request_id,
                    &text,
                    Some(handoff),
                )
                .await
            }
        };
        let mut stale = handoff.clone();
        stale.desktop.revision -= 1;
        assert!(matches!(
            reserve(stale).await,
            Err(AppError::AssistantTurnRequired)
        ));
        assert!(handoff.waiting(db).await.unwrap());
        let Admission::Dispatch(message) = reserve(handoff.clone()).await.unwrap() else {
            panic!("the bound active turn must reserve guidance");
        };
        assert!(
            !super::super::clear_note_window(db, &handoff.desktop)
                .await
                .unwrap()
        );
        assert!(matches!(
            handoff.recorded(db).await.unwrap(),
            Some(Outcome::Unconfirmed)
        ));
        assert_eq!(message.turn_id, *turn_id);
        let steering = message.steering.as_ref().unwrap();
        assert_eq!(steering.response_id, running.response_id);
        assert_eq!(steering.session_id, running.session_id);
        assistant_steering::settle(db, &message, "applied", None, 200)
            .await
            .unwrap();
        assert!(matches!(
            reserve(handoff.clone()).await.unwrap(),
            Admission::Replay(_)
        ));
        assert!(matches!(
            handoff.recorded(db).await.unwrap(),
            Some(Outcome::Applied)
        ));
        db.drop().await.unwrap();
    }
}
