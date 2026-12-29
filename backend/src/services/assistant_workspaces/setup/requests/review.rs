use super::*;
use guild_client::contract::common::ExternalIdQuery;
use operations::Resource;

#[derive(Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Decision {
    Approve { digest: String },
    Decline,
}

fn label(name: String) -> Result<String> {
    if !schema::valid_department_text(&name, 100)
        || name.contains("whsec_")
        || guild_client::contract::common::name_problem(&name).is_some()
    {
        return Err(Error::Unavailable);
    }
    Ok(name)
}

async fn resolve(state: &AppState, person: Person, entry: &mut Entry) -> Result<()> {
    match &entry.target {
        Target::PutConnection {
            runtime_id: RuntimeRef::External { external_id },
            ..
        } if entry.review["runtime"]["source"] != "new" => {
            let mut call = operations::call(state, "listRuntimes", None, None)?;
            call.request = call.request.query(&ExternalIdQuery {
                external_id: Some(external_id.clone()),
                ..Default::default()
            });
            let bytes = call.send_with(person.bearer(state).await?).await?;
            #[derive(Deserialize)]
            struct Runtime {
                id: RuntimeId,
                name: String,
                external_id: Option<String>,
                owner_subject: Option<String>,
            }
            #[derive(Deserialize)]
            struct Page {
                items: Vec<Runtime>,
            }
            let page: Page = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
            let owner = person.user.to_string();
            let owned = page.items.into_iter().find(|r| {
                r.owner_subject.as_ref() == Some(&owner)
                    && r.external_id.as_ref() == Some(external_id)
            });
            entry.review["runtime"] = match owned {
                Some(r) => json!({"source":"owned","name":label(r.name)?,"id":r.id}),
                None => json!({"source":"missing"}),
            };
        }
        Target::UpdateDepartment {
            workspace_id,
            department_id,
            ..
        } => {
            let call = operations::call(
                state,
                "getDepartment",
                Some(workspace_id),
                Some(Resource::Department(department_id)),
            )?;
            let bytes = match call.send_with(person.bearer(state).await?).await {
                Err(Error::Missing) => return Ok(()),
                other => other?,
            };
            #[derive(Deserialize)]
            struct Department {
                id: DepartmentId,
                name: String,
                revision: Revision,
            }
            let current: Department =
                serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
            if &current.id != department_id {
                return Err(Error::Unavailable);
            }
            entry.review["current_revision"] = json!(current.revision);
            entry.review["department_name"] = json!(label(current.name)?);
        }
        _ => {}
    }
    Ok(())
}

fn view(row: &Approval, data: &Payload, link: Option<&str>) -> Result<Value> {
    let mut requests = Vec::new();
    for entry in &data.entries {
        let mut item = json!(entry.target);
        item["body"] = serde_json::from_str(&entry.body).map_err(|_| Error::Unavailable)?;
        item["status"] = json!(entry.outcome.status());
        for field in ["runtime", "current_revision", "department_name"] {
            if let Some(value) = entry.review.get(field) {
                item[field] = value.clone();
            }
        }
        requests.push(item);
    }
    let mut view = json!({"id":row.id,"status":row.state,"requester":data.requester,
        "requests":requests,"expires_at":row.expires_at});
    if let Some(reason) = &data.reason_code {
        view["reason_code"] = json!(reason);
    }
    if let Some(link) = link {
        view["return_to"] = json!(link);
    }
    if row.state == State::Waiting
        && !data
            .entries
            .iter()
            .any(|e| e.review["runtime"]["source"] == "missing")
    {
        view["digest"] = json!(canonical_digest(&view));
    }
    Ok(view)
}

pub(crate) async fn page(
    state: &AppState,
    person: Person,
    id: &str,
    decision: Option<Decision>,
) -> Result<Value> {
    let owner = person.user.to_string();
    active(state, &owner).await?;
    person.admit(state).await?;
    person.revalidate(state).await?;
    let mut row = load(state, &owner, id, None).await?;
    let mut data = open(state, &row).await?;
    let link = if let Some(uri) = &data.return_to
        && plans::registered(&state.db, &data.requester.id, uri)
            .await
            .is_ok()
    {
        Some(uri.as_str())
    } else {
        None
    };
    if row.state != State::Waiting {
        return view(&row, &data, link);
    }
    let event = if matches!(decision, Some(Decision::Decline)) {
        row.state = State::Declined;
        "workspace_request_declined"
    } else {
        let mut changed = false;
        for entry in &mut data.entries {
            resolve(state, person, entry).await?;
            if let Target::UpdateDepartment { revision, .. } = &entry.target
                && entry.review["current_revision"].as_u64() != Some(revision.0)
            {
                changed = true;
            }
        }
        if changed {
            row.state = State::Failed;
            data.reason_code = Some("revision_changed".into());
            "workspace_request_revision_changed"
        } else {
            let review = view(&row, &data, link)?;
            let Some(Decision::Approve { digest }) = decision else {
                return Ok(review);
            };
            if review["digest"].as_str() != Some(digest.as_str()) {
                return Err(Error::Changed);
            }
            row.state = State::Sending;
            "workspace_request_approved"
        }
    };
    active(state, &owner).await?;
    let now = Utc::now();
    if row.state == State::Sending {
        data.start_until = Some((now + RETENTION).timestamp_millis());
        row.due_at = Some(bson::DateTime::from_chrono(now));
        set_deadline(&mut row, now + RETENTION);
    } else {
        let state = row.state;
        finish(&mut row, state, now);
    }
    save(state, &mut row, &data, Some((person, event))).await?;
    view(&row, &data, link)
}
