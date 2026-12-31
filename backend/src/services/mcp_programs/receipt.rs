//! Status checks under the journal transaction. Only authenticated readback
//! in MCP can return content. A deadline alone never proves non-dispatch.
use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct Receipt {
    id: String,
    key: String,
    child: Option<String>,
    conversation: Option<String>,
}

#[derive(PartialEq, Eq)]
pub(super) enum Verdict {
    Pending,
    Completed,
    Denied,
    Expired,
    Unknown,
}

impl Store<'_> {
    pub(super) async fn receipt(&self, run: &McpProgramRun, i: usize) -> Result<Option<Receipt>> {
        let Some(d) = self
            .payload(run, i)
            .await?
            .decision
            .filter(|d| d.background)
        else {
            return Ok(None);
        };
        let (_, auth, _): (Program, Value, Value) =
            self.open(run, "program", 0, run.program.as_ref()).await?;
        let Some(key) = auth["key"].as_str() else {
            return Ok(None);
        };
        let (pending, _) = adapter::pending(&d)?;
        Ok(Some(Receipt {
            id: pending.reference,
            key: key.to_owned(),
            child: auth["child"].as_str().map(str::to_owned),
            conversation: auth["conversation"].as_str().map(str::to_owned),
        }))
    }

    pub(super) async fn verdict(
        &self,
        owner: &str,
        link: &Receipt,
        tx: &mut ClientSession,
    ) -> Result<Verdict> {
        use crate::models::approval_request::COLLECTION_NAME;
        let Some(row) = self.db.collection::<Document>(COLLECTION_NAME)
            .find_one(doc!{"_id":&link.id,"user_id":owner})
            .projection(doc!{"status":1,"activity_outcome":1,"execution_proposal.version":1,
                "execution_proposal.v1.http_status":1,"execution_proposal.v2.http_status":1,
                "execution_proposal.v3.http_status":1,"execution_proposal.v4.http_status":1,
                "execution_proposal.v1.state":1,"execution_proposal.v2.state":1,
                "execution_proposal.v3.state":1,"execution_proposal.v4.state":1,
                "execution_proposal.v1.key_id":1,"execution_proposal.v2.key_id":1,
                "execution_proposal.v3.key_id":1,"execution_proposal.v4.key_id":1,
                "execution_proposal.v1.conversation_id":1,"execution_proposal.v2.conversation_id":1,
                "execution_proposal.v3.conversation_id":1,"execution_proposal.v4.conversation_id":1,
                "execution_proposal.v1.source_credential_id":1,"execution_proposal.v2.source_credential_id":1,
                "execution_proposal.v3.source_credential_id":1,"execution_proposal.v4.source_credential_id":1})
            .session(tx).await? else {return Ok(Verdict::Unknown)};
        let Ok(e) = row.get_document("execution_proposal") else {
            return Ok(Verdict::Pending);
        };
        let name = match e
            .get("version")
            .and_then(|v| v.as_i64().or_else(|| v.as_i32().map(i64::from)))
        {
            Some(1) => "v1",
            Some(2) => "v2",
            Some(3) => "v3",
            Some(4 | 5) => "v4",
            _ => return Ok(Verdict::Pending),
        };
        let Ok(p) = e.get_document(name) else {
            return Ok(Verdict::Pending);
        };
        if p.get_str("key_id").ok() != Some(&link.key)
            || p.get_str("source_credential_id").ok() != link.child.as_deref()
            || p.get_str("conversation_id").ok() != link.conversation.as_deref()
            || ["v1", "v2", "v3", "v4"]
                .iter()
                .any(|&k| k != name && e.contains_key(k))
        {
            return Ok(Verdict::Pending);
        }
        Ok(
            match (
                p.get_str("state").unwrap_or_default(),
                row.get_str("status").unwrap_or_default(),
            ) {
                ("completed", _) => {
                    let status = match p.get("http_status") {
                        None | Some(bson::Bson::Null) => None,
                        Some(v) => {
                            let Some(s) = v
                                .as_i64()
                                .or_else(|| v.as_i32().map(i64::from))
                                .and_then(|n| u16::try_from(n).ok())
                            else {
                                return Ok(Verdict::Unknown);
                            };
                            Some(s)
                        }
                    };
                    if super::super::service_tool_outcome::program_response_settled(
                        status,
                        row.get_str("activity_outcome").ok(),
                    ) {
                        Verdict::Completed
                    } else {
                        Verdict::Unknown
                    }
                }
                ("unknown", _) => Verdict::Unknown,
                ("dispatched", _) => Verdict::Pending,
                ("denied" | "rejected", _) | (_, "denied" | "rejected") => Verdict::Denied,
                ("expired" | "not_sent" | "cancelled", _) | (_, "expired") => Verdict::Expired,
                _ => Verdict::Pending,
            },
        )
    }

    // Compare the exact run and claim again in the same transaction as
    // the receipt read. A terminal run cannot resume or send another call.
    pub(super) async fn reconcile(
        &self,
        run: &McpProgramRun,
        tx: &mut ClientSession,
    ) -> Result<bool> {
        let Some(digest) = &run.operation_digest else {
            return Ok(false);
        };
        let Some(i) = run
            .journal
            .iter()
            .position(|p| p.state == PositionState::Unknown && p.payload.is_some())
        else {
            return Ok(false);
        };
        let link: Receipt = self
            .open(
                run,
                "journal",
                i as i32 + 1,
                run.journal[i].payload.as_ref(),
            )
            .await?;
        if !matches!(
            self.verdict(&run.owner_id, &link, tx).await?,
            Verdict::Completed | Verdict::Denied | Verdict::Expired
        ) {
            return Ok(false);
        }
        let result = self.db.collection::<Document>(RUNS).update_one(
            doc!{"_id":&run.id,"owner_id":&run.owner_id,"caller":&run.caller,
                "state":"unknown","operation_digest":digest,"generation":run.generation},
            doc!{"$set":{"operation_digest":null,"state":"error",
                "purge_at":DateTime::from_millis(run.finished_at.ok_or(Error::InvalidTransition)?.timestamp_millis()+RETENTION_MS)},
                "$unset":{format!("journal.{i}.payload"):""}}
        ).session(tx).await?;
        Ok(result.matched_count == 1)
    }

    pub(super) async fn expired_receipt(
        &self,
        run: &McpProgramRun,
        tx: &mut ClientSession,
    ) -> Result<Option<Verdict>> {
        if run.state != RunState::Waiting {
            return Ok(None);
        }
        let Some(i) = run
            .journal
            .iter()
            .position(|p| p.state == PositionState::Waiting)
        else {
            return Ok(None);
        };
        let Some(link) = self.receipt(run, i).await? else {
            return Ok(None);
        };
        self.verdict(&run.owner_id, &link, tx).await.map(Some)
    }
}
