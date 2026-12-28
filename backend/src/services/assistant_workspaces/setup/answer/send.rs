use super::*;
pub(super) const SENT: &str = "Your answer was sent to the workspace.";
pub(super) const SETTLED: &str = "This question was already answered or canceled.";
pub(super) const CHANGED: &str =
    "The question changed. Read the current question and confirm a new answer.";
use reqwest::header;

pub(crate) use guild_client::contract::confirmation::ConfirmedAnswer as Details;
use guild_client::contract::confirmation::ConfirmedBy;

impl Offer {
    fn details(&self, row: &Proposal) -> Result<Details> {
        let decision = self.decision.as_ref().ok_or(Error::Refused)?;
        if decision.by != "user" || decision.id != row.id || row.approved_at.is_none() {
            return Err(Error::Refused);
        }
        let answer = AnswerToConfirm {
            workspace_id: self.workspace.clone(),
            ask_id: self.ask.clone(),
            ask_revision: self.revision,
            body: self.body.clone().ok_or(Error::Refused)?,
        };
        Ok(answer.confirmed(ConfirmedBy::PrivateChat, &row.id))
    }
}

pub(crate) async fn confirmed(state: &AppState, claims: &workspaces::Claims) -> AppResult<bool> {
    let Some([detail]) = claims.authorization_details.as_ref() else {
        return Ok(false);
    };
    if !detail.confirmation_id.starts_with(PREFIX) || detail.confirmation_id.len() > 128 {
        return Ok(false);
    }
    let Some(row) = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(doc! {
         "_id":&detail.confirmation_id,"user_id":&claims.sub,"phase":"proposal","generation":1_i64,
         "approved_at":{"$ne":null},"expires_at":{"$gt":bson::DateTime::now()}
        })
        .await?
    else {
        return Ok(false);
    };
    let check = async {
        let offer = Offer::open(state, &row).await?;
        if offer.details(&row)? != *detail {
            return Ok(false);
        }
        offer.live(state, &row).await?;
        Ok(row.expires_at > Utc::now())
    }
    .await;
    match check {
        Ok(v) => Ok(v),
        Err(Error::Unavailable) => Err(AppError::OAuthAuthorityUnavailable),
        Err(_) => Ok(false),
    }
}

async fn attempt(state: &AppState, row: &Proposal, offer: &Offer) -> Result<()> {
    if state.shutdown.is_draining() {
        return Err(Error::Unavailable);
    }
    let id = &row.id;
    let client = state
        .workspaces
        .as_ref()
        .and_then(|cfg| cfg.answer_client.clone())
        .ok_or(Error::Refused)?;
    let iat = Utc::now().timestamp();
    let claims = workspaces::Claims {
        iss: state.config.jwt_issuer.clone(),
        aud: state.config.jwt_audience().to_owned(),
        sub: row.user_id.clone(),
        name: None,
        sid: None,
        delegated: Some(true),
        client_id: client,
        iat,
        exp: iat + 60,
        jti: Uuid::new_v4(),
        token_type: "access".into(),
        purpose: PURPOSE.into(),
        roles: None,
        authorization_details: Some([offer.details(row)?]),
    };
    if !Box::pin(confirmed(state, &claims)).await? {
        return Err(Error::Refused);
    }
    let token = workspaces::secret_header(workspaces::sign(state, &claims)?)?;
    // Same wire request as Client::send_confirmed, through the page's
    // bounded reader. The kit buffers an unlimited response before parsing.
    let mut call = operations::call(
        state,
        "answerAsk",
        Some(&offer.workspace),
        Some(operations::Resource::Ask(&offer.ask)),
    )?;
    call.request = call
        .request
        .header("Idempotency-Key", id)
        .header(header::CONTENT_TYPE, "application/json")
        .body(offer.body.clone().ok_or(Error::Refused)?);
    let receipt: Ask =
        serde_json::from_slice(&call.send_with(token).await?).map_err(|_| Error::Unavailable)?;
    let expected: AnswerAsk = serde_json::from_str(offer.body.as_deref().ok_or(Error::Refused)?)
        .map_err(|_| Error::Refused)?;
    if receipt.id != offer.ask
        || receipt.answer != Some(expected.answer)
        || receipt.state != AskState::Answered
        || receipt.answered_by != Some(Party::Member(offer.member.clone()))
    {
        return Err(Error::Unavailable);
    }
    Ok(())
}

pub(super) async fn submit(
    state: &AppState,
    row: &Proposal,
    offer: &Offer,
) -> Result<&'static str> {
    for turn in 0..2 {
        let result = Box::pin(attempt(state, row, offer)).await;
        match result {
            Err(
                Error::Unavailable
                | Error::Busy
                | Error::RetryAfter(..)
                | Error::Reason(_, "idempotency_in_flight"),
            ) => {
                if turn == 0 {
                    if let Err(Error::RetryAfter(_, _, delay)) = result {
                        if delay > std::time::Duration::from_secs(2) {
                            return Err(Error::Unavailable);
                        }
                        tokio::time::sleep(delay).await;
                    }
                    continue;
                }
                return Err(Error::Unavailable);
            }
            definite => {
                let message = match definite {
                    Ok(()) => SENT,
                    Err(Error::Reason(_, "already_answered")) => SETTLED,
                    Err(Error::Changed) => CHANGED,
                    Err(_) => {
                        "The workspace did not accept this answer. Check the current question in Workspaces."
                    }
                };
                // Remove the short-lived credentials' authority on a definite result.
                state
                    .db
                    .collection::<Proposal>(COLLECTION_NAME)
                    .delete_one(doc! {"_id":&row.id,"user_id":&row.user_id,"digest":&row.digest})
                    .await?;
                return Ok(message);
            }
        }
    }
    Err(Error::Unavailable)
}
