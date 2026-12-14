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
        let _ = super::desktop::clear_note_window(&state.db, &desktop).await;
        let _ = replies.send((note, outcome)).await;
    });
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
    let deadline =
        tokio::time::Instant::now() + Duration::from_secs(engine::STOP_SETTLEMENT_GRACE_SECS + 1);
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
            Some(turn) if turn.stop_requested && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Some(turn)
                if !turn.stop_requested
                    && handoff::source_turn(&row, desktop).as_deref() == Some(turn_id.as_str()) =>
            {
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
