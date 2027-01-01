//! History, preview and publication of the Sandbox usage policies. The records
//! and every refusal live in the billing service.
use crate::{
    AppState,
    errors::{AppError, AppResult},
    handlers::admin_helpers::{require_admin, require_admin_or_operator},
    models::credits::Credits,
    mw::auth::{AuthUser, require_first_party_human},
    services::{
        audit_service::AuditActor,
        billing::{
            sandbox_settings,
            sandbox_usage::policies::{
                self, PolicyPreview, PublishPolicy, PublishedPolicy, Sizing, StreamFence,
            },
        },
    },
};
use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;

const READ: &str = "admin.billing.sandbox_policies";

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Vec<PublishedPolicy>>> {
    require_first_party_human(&auth)?;
    require_admin_or_operator(&state, &auth, READ).await?;
    if sandbox_settings::resolve_service(&state.db).await?.id != id {
        return Err(AppError::NotFound("CMA catalog service not found".into()));
    }
    Ok(Json(policies::list(&state.db, &id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewRequest {
    account_id: String,
    sizing: Sizing,
}

/// A POST because it carries a body. It writes nothing, so operators may use it.
pub(crate) async fn preview(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(input): Json<PreviewRequest>,
) -> AppResult<Json<PolicyPreview>> {
    require_first_party_human(&auth)?;
    require_admin_or_operator(&state, &auth, READ).await?;
    Ok(Json(
        state
            .billing
            .preview_sandbox_policy(&id, &input.account_id, &input.sizing)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishRequest {
    expected_version: i64,
    account_id: String,
    effective_from: DateTime<Utc>,
    buffer_credits: Credits,
    sizing: Sizing,
    streams: Vec<StreamFence>,
}

pub(crate) async fn publish(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(input): Json<PublishRequest>,
) -> AppResult<Json<PublishedPolicy>> {
    require_first_party_human(&auth)?;
    require_admin(&state, &auth).await?;
    let input = PublishPolicy {
        expected_version: input.expected_version,
        account_id: input.account_id,
        effective_from: input.effective_from,
        buffer_credits: input.buffer_credits,
        sizing: input.sizing,
        streams: input.streams,
    };
    Ok(Json(
        state
            .billing
            .publish_sandbox_policy(
                &id,
                &input,
                &AuditActor::from_auth_user(&auth),
                state.audit_chain_hmac_key.as_slice(),
            )
            .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::super::curation_tests::{fixture, request};
    use axum::{
        Json,
        extract::{Path, State},
        http::StatusCode,
    };
    use mongodb::bson::{Document, doc};
    use serde_json::json;

    #[tokio::test]
    async fn operators_read_and_preview_while_only_admins_publish() {
        let f = fixture("sandbox_policy_routes", false).await;
        let db = &f.state.db;
        db.collection::<Document>("downstream_services")
            .update_one(doc! {"_id":&f.service.id}, doc! {"$set":{"slug":"cma"}})
            .await
            .unwrap();
        let roles = crate::services::role_service::get_platform_role_ids(db)
            .await
            .unwrap();
        let set_roles = async |admin: bool, roles: Vec<String>| {
            db.collection::<Document>("users")
                .update_one(
                    doc! {"_id":&f.owner},
                    doc! {"$set":{"is_admin":admin,"role_ids":roles}},
                )
                .await
                .unwrap();
        };
        let path = format!(
            "/api/v1/admin/billing/services/{}/sandbox/policies",
            f.service.id
        );
        let preview = format!("{path}/preview");
        let sizing = json!({
            "concurrent_sandboxes":1,"cpu_millis":1000,"memory_mib":1024,"disk_gib":10,
            "reporting_lag_ms":60_000,"stop_ms":60_000,
        });
        let asked = json!({"account_id":&f.owner,"sizing":&sizing});
        let publication = json!({
            "expected_version":0,"account_id":&f.owner,"effective_from":"2099-01-01T00:00:00Z",
            "buffer_credits":"1","sizing":&sizing,
            "streams":[{"stream_id":uuid::Uuid::new_v4().to_string(),"sequence":1,"digest":"a".repeat(64)}],
        });
        let call = async |method: &str, path: &str, body: Option<&serde_json::Value>| {
            request(&f.state, method, path, &f.human_token, body.cloned()).await
        };

        // With intake off nothing can be previewed or published, by anyone.
        let (status, history) = call("GET", &path, None).await;
        assert_eq!((status, history), (StatusCode::OK, json!([])));
        for (path, body) in [(&preview, &asked), (&path, &publication)] {
            let (status, body) = call("POST", path, Some(body)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{path}: {body}");
        }
        let mut unknown = publication.clone();
        unknown["owner"] = json!("someone");
        let (status, _) = call("POST", &path, Some(&unknown)).await;
        assert!(status.is_client_error());

        let mut admin = crate::test_utils::test_auth_user(&f.owner);
        admin.auth_method = crate::mw::auth::AuthMethod::AccessToken;
        admin.oauth_client_id = Some(uuid::Uuid::new_v4().to_string());
        let state = || State(f.state.clone());
        let service = || Path(f.service.id.clone());
        for denial in [
            super::list(state(), admin.clone(), service())
                .await
                .unwrap_err(),
            super::preview(
                state(),
                admin.clone(),
                service(),
                Json(serde_json::from_value(asked.clone()).unwrap()),
            )
            .await
            .unwrap_err(),
            super::publish(
                state(),
                admin,
                service(),
                Json(serde_json::from_value(publication.clone()).unwrap()),
            )
            .await
            .unwrap_err(),
        ] {
            assert_eq!(denial.status_code(), StatusCode::FORBIDDEN);
        }

        set_roles(false, vec![roles.operator.clone()]).await;
        assert_eq!(call("GET", &path, None).await.0, StatusCode::OK);
        assert_eq!(
            call("POST", &preview, Some(&asked)).await.0,
            StatusCode::CONFLICT,
            "an operator reaches the preview"
        );
        assert_eq!(
            call("POST", &path, Some(&publication)).await.0,
            StatusCode::FORBIDDEN
        );

        set_roles(false, vec![]).await;
        for (method, path, body) in [
            ("GET", &path, None),
            ("POST", &preview, Some(&asked)),
            ("POST", &path, Some(&publication)),
        ] {
            assert_eq!(
                call(method, path, body).await.0,
                StatusCode::FORBIDDEN,
                "{method} {path}"
            );
        }
        for collection in [
            "sandbox_usage_policy_epochs_v1",
            "sandbox_prepaid_policies_v1",
        ] {
            let rows = db.collection::<Document>(collection);
            assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
        }
    }
}
