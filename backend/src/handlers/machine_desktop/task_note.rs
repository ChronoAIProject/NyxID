use super::{DesktopAuthority, MachineDesktop, Note, Outcome, engine, handoff};
use crate::{AppState, errors::AppError, mw::auth::AuthUser};
use handoff::Continuation;
use std::time::Duration;

pub(super) async fn recorded(state: &AppState, desktop: &MachineDesktop, note: Note) -> Outcome {
    let lookup = Continuation {
        desktop: desktop.clone(),
        note,
    };
    lookup
        .recorded(&state.db)
        .await
        .ok()
        .flatten()
        .unwrap_or(Outcome::Unconfirmed)
}

pub(super) fn start(
    state: &AppState,
    auth: &AuthUser,
    desktop: &MachineDesktop,
    note: Note,
    valid: bool,
    replies: tokio::sync::mpsc::Sender<(Note, Outcome)>,
) {
    let state = state.clone();
    let auth = auth.clone();
    let desktop = desktop.clone();
    state.shutdown.clone().spawn(async move {
        let outcome = if valid {
            let owner = auth.user_id.to_string();
            let authority = DesktopAuthority::new(&state, &owner, auth.session_id, &desktop);
            let continuation = Continuation {
                desktop: desktop.clone(),
                note: note.clone(),
            };
            tokio::time::timeout(
                Duration::from_secs(35),
                Box::pin(deliver(&state, &authority, &auth, continuation)),
            )
            .await
            .unwrap_or(Outcome::Unconfirmed)
        } else {
            Outcome::Unavailable
        };
        let (_, _) = tokio::join!(
            Box::pin(wake_if_note_window_cleared(&state, &desktop)),
            replies.send((note, outcome)),
        );
    });
}

async fn wake_if_note_window_cleared(state: &AppState, desktop: &MachineDesktop) {
    // Admission clears this window and consumes its watch in one transaction.
    // A receipt or timeout can describe another revision or an uncertain commit.
    // Only the stored release can authorize an ordinary wake for this attempt.
    let result = async {
        if super::desktop::clear_note_window(&state.db, desktop).await? {
            super::super::nyxbot::wake_returned_desktop(state, desktop).await?;
        }
        Ok::<_, AppError>(())
    }
    .await;
    if let Err(error) = result {
        tracing::debug!(%error, "Desktop hand-back wake deferred");
    }
}

async fn deliver(
    state: &AppState,
    authority: &DesktopAuthority<'_>,
    auth: &AuthUser,
    continuation: Continuation,
) -> Outcome {
    let desktop = &continuation.desktop;
    let owner = &desktop.user_id;
    let Some(conversation) = desktop.conversation_id.as_deref() else {
        return Outcome::Unavailable;
    };
    if authority.check().await.is_err() {
        return Outcome::Unavailable;
    }
    match continuation.recorded(&state.db).await {
        Ok(Some(outcome)) => return outcome,
        Ok(None) => {}
        Err(_) => return Outcome::Unconfirmed,
    }
    match continuation.waiting(&state.db).await {
        Ok(true) => {}
        Ok(false) => return Outcome::Unavailable,
        Err(_) => return Outcome::Unconfirmed,
    }
    let turn_id = continuation.note.turn_id.to_string();
    let stop_grace = Duration::from_secs(engine::STOP_SETTLEMENT_GRACE_SECS + 1);
    let stop_deadline = tokio::time::Instant::now() + stop_grace;
    let access = loop {
        if authority.check().await.is_err() {
            return Outcome::Unavailable;
        }
        let Ok((row, access)) = engine::get_public_authorized(&state.db, owner, conversation).await
        else {
            return Outcome::Unavailable;
        };
        if !handoff::supported(&row) {
            return Outcome::Unavailable;
        }
        match row.active_turn.as_ref() {
            None => break access,
            Some(turn) if turn.turn_id != turn_id => return Outcome::Unavailable,
            Some(turn) if turn.stop_requested || turn.machine_handoff.is_some() => {
                let settling = if turn.stop_requested {
                    tokio::time::Instant::now() < stop_deadline
                } else if let Some(handoff) = &turn.machine_handoff {
                    let grace = crate::services::assistant_nyxagent_runtime::MACHINE_HANDOFF_GRACE;
                    chrono::Utc::now() - handoff.requested_at
                        < grace + chrono::Duration::seconds(stop_grace.as_secs() as i64)
                } else {
                    false
                };
                if !settling {
                    return Outcome::Unavailable;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Some(_) if handoff::source_turn(&row, desktop).as_deref() == Some(turn_id.as_str()) => {
                use super::super::assistant_nyxagent::steering;
                return match steering::steer_desktop(
                    state,
                    auth,
                    conversation,
                    continuation.clone(),
                )
                .await
                {
                    Ok(response) if response.status().is_success() => Outcome::Applied,
                    Ok(response) if response.status().is_server_error() => Outcome::Unconfirmed,
                    Ok(_) => Outcome::Failed,
                    Err(error)
                        if error.is_forbidden()
                            || matches!(error, AppError::AssistantTurnRequired) =>
                    {
                        Outcome::Unavailable
                    }
                    Err(_) => Outcome::Unconfirmed,
                };
            }
            Some(_) => return Outcome::Unavailable,
        }
    };
    if engine::require_enabled(&state.db, owner).await.is_err() {
        return Outcome::Unavailable;
    }
    use super::super::{assistant_nyxagent as turns, assistant_team as team};
    let mut start = team::event_turn(conversation);
    start.org_access = access;
    let limit = team::team_pool_limit(state, owner).await + 1;
    let Ok(Some(permit)) = team::acquire(state, team::Pool::Team { owner, limit }).await else {
        return Outcome::Failed;
    };
    if authority.check().await.is_err() {
        return Outcome::Unavailable;
    }
    let result = turns::start_turn_with_handoff(
        state,
        auth.clone(),
        &start,
        Some(turns::SERVER_TURN_POLICY),
        permit,
        None,
        Some(continuation.clone()),
    )
    .await;
    if result.is_ok() {
        return Outcome::Accepted;
    }
    // Admission and its visible receipt commit together. A late transport or
    // start failure can still follow that commit.
    match continuation.recorded(&state.db).await {
        Ok(Some(outcome)) => outcome,
        Err(_) => Outcome::Unconfirmed,
        Ok(None) => match result {
            Err(
                AppError::AssistantTurnRequired
                | AppError::AssistantTurnActive
                | AppError::NotFound(_),
            ) => Outcome::Unavailable,
            Err(AppError::RateLimited) => Outcome::Failed,
            _ => Outcome::Unconfirmed,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{
        assistant_authority_tests::orchestrator_fixture, nyxbot_watch_service::ReportProvenance,
    };

    #[tokio::test]
    async fn desktop_note_unclaimed_window_wakes_only_its_return_immediately() {
        let f = orchestrator_fixture("desktop_note_ordinary_wake").await;
        let db = &f.state.db;
        let desktop = super::super::desktop::open(db, &f.owner, "machine", Some(&f.row.id))
            .await
            .unwrap();
        let take = super::super::desktop::take(db, &desktop, "viewer")
            .await
            .unwrap();
        let owned = super::super::desktop::controlled(db, &take, "viewer")
            .await
            .unwrap();
        super::super::watch_source(&f.state, &owned, &ReportProvenance::LEGACY, None)
            .await
            .unwrap();
        let released = super::super::desktop::release_with_note_window(
            db,
            &owned,
            "viewer",
            "",
            Some(chrono::Utc::now() + chrono::Duration::minutes(2)),
        )
        .await
        .unwrap();
        let returned = super::super::desktop::returned(db, &released)
            .await
            .unwrap();
        let mut stale = returned.clone();
        stale.revision -= 1;
        wake_if_note_window_cleared(&f.state, &stale).await;
        assert!(
            engine::get(db, &f.owner, &f.row.id)
                .await
                .unwrap()
                .pending_events
                .is_empty()
        );

        // The mailbox wake comes from the exact release, without running the
        // sweep. Repeated completion or a concurrent caller cannot duplicate it.
        tokio::join!(
            wake_if_note_window_cleared(&f.state, &returned),
            wake_if_note_window_cleared(&f.state, &returned),
        );
        let conversation = engine::get(db, &f.owner, &f.row.id).await.unwrap();
        assert_eq!(conversation.pending_events.len(), 1);
        let event = &conversation.pending_events[0];
        assert_eq!(event.kind, "machine_control_returned");
        assert!(event.text.ends_with("Owner note: "));
        db.drop().await.unwrap();
    }
}
