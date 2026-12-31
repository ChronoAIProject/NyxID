//! The pinned client predates invitation links. Keep every verb, path,
//! response and repeat rule closed here until its contract includes them.
use super::{
    Action, AppState, Call, Error, PAGE_SIZE, Person, Result, Role, Timestamp, Uuid, Value,
    WorkspaceId, json, page, parse, value,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize)]
#[serde(try_from = "String")]
pub(super) struct Id(String);

impl TryFrom<String> for Id {
    type Error = &'static str;
    fn try_from(id: String) -> std::result::Result<Self, Self::Error> {
        let bad = "Invalid invitation";
        let suffix = id.strip_prefix("inv_").ok_or(bad)?;
        WorkspaceId::try_from(format!("wsp_{suffix}")).map_err(|_| bad)?;
        Ok(Self(id))
    }
}

#[derive(Deserialize, Serialize)]
struct Invitation {
    id: Id,
    role: Role,
    expires_at: Timestamp,
}

#[derive(Deserialize)]
struct Created {
    invitation: Invitation,
    token: Zeroizing<String>,
}

#[derive(Deserialize, Serialize)]
struct Preview {
    workspace_name: String,
    role: Role,
    expires_at: Timestamp,
    current_role: Option<Role>,
}

fn token_valid(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn root<'a>(state: &'a AppState, ws: &WorkspaceId) -> Result<(&'a reqwest::Client, String)> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    Ok((
        &config.http,
        format!("{}/v1/workspaces/{}/invitations", config.base, ws.as_str()),
    ))
}

pub(super) async fn list(
    state: &AppState,
    person: Person,
    ws: WorkspaceId,
    cursor: Option<String>,
) -> Result<Value> {
    let (http, url) = root(state, &ws)?;
    let mut request = http.get(url).query(&[("limit", PAGE_SIZE)]);
    if let Some(cursor) = cursor {
        request = request.query(&[("cursor", cursor)]);
    }
    let bytes = Call {
        name: "listInvitations",
        request,
        success: 200,
    }
    .send(state, person)
    .await?;
    page::<Invitation>(&bytes)
}

pub(super) async fn change(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    key: Uuid,
    action: Action,
) -> Result<Value> {
    let (http, url) = root(state, ws)?;
    let accept = matches!(action, Action::AcceptInvitation { .. });
    match action {
        Action::CreateInvitation { role } => {
            if role == Role::Owner {
                return Err(Error::Invalid);
            }
            let request = http
                .post(url)
                .header("Idempotency-Key", key.to_string())
                .json(&json!({"role":role}));
            let bytes = Zeroizing::new(
                Call {
                    name: "createInvitation",
                    request,
                    success: 201,
                }
                .send(state, person)
                .await?,
            );
            let created: Created = parse(&bytes)?;
            if !token_valid(&created.token) || created.invitation.role != role {
                return Err(Error::Unavailable);
            }
            Ok(json!({"invitation":created.invitation, "token":created.token.as_str()}))
        }
        Action::RevokeInvitation { invitation } => {
            let request = http.delete(format!("{url}/{}", invitation.0));
            Call {
                name: "revokeInvitation",
                request,
                success: 204,
            }
            .send(state, person)
            .await?;
            Ok(json!({"ok":true}))
        }
        Action::PreviewInvitation { invitation, token }
        | Action::AcceptInvitation { invitation, token } => {
            if !token_valid(&token) {
                return Err(Error::Invalid);
            }
            let verb = if accept { "accept" } else { "preview" };
            let mut request = http
                .post(format!("{url}/{}/{verb}", invitation.0))
                .json(&serde_json::json!({"token":token.as_str()}));
            if accept {
                request = request.header("Idempotency-Key", key.to_string());
            }
            let bytes = Zeroizing::new(
                Call {
                    name: if accept {
                        "acceptInvitation"
                    } else {
                        "previewInvitation"
                    },
                    request,
                    success: 200,
                }
                .send(state, person)
                .await?,
            );
            if accept {
                return Ok(json!({"ok":true}));
            }
            let preview: Preview = parse(&bytes)?;
            if preview.workspace_name.contains(token.as_str()) {
                return Err(Error::Unavailable);
            }
            value(preview)
        }
        _ => Err(Error::Invalid),
    }
}
