use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    AppState,
    errors::AppResult,
    models::assistant_model_policy::{Policy, Routes},
    mw::auth::{AuthUser, require_first_party_human},
    services::{
        assistant_model_policy::{self as policies, Scope, Update},
        audit_service::AuditActor,
    },
};

#[derive(Serialize)]
pub struct Response {
    revision: Option<String>,
    allowed_models: Option<Vec<String>>,
    routes: Routes,
    updated_at: Option<DateTime<Utc>>,
    updated_by: Option<String>,
    unconfirmed_entitlements: Vec<String>,
}

fn response(row: Option<Policy>, unconfirmed_entitlements: Vec<String>) -> Json<Response> {
    Json(Response {
        revision: row.as_ref().map(|r| r.revision.clone()),
        updated_at: row.as_ref().map(|r| r.updated_at),
        updated_by: row.as_ref().map(|r| r.updated_by.clone()),
        allowed_models: row.as_ref().and_then(|r| r.allowed_models.clone()),
        routes: row.map(|r| r.routes).unwrap_or_default(),
        unconfirmed_entitlements,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delete {
    expected_revision: Uuid,
}

async fn authorize(state: &AppState, auth: &AuthUser, scope: &Scope) -> AppResult<()> {
    require_first_party_human(auth)?;
    let actor = auth.user_id.to_string();
    let enabled = match scope {
        Scope::Org(id) => {
            super::orgs::require_org_admin(&state.db, &actor, id).await?;
            crate::services::feature_flag_service::resolve_enabled_features(
                &state.db,
                id,
                &actor,
                crate::models::org_membership::OrgRole::Admin,
            )
            .await?
            .iter()
            .any(|key| key == policies::FLAG)
        }
        _ => {
            super::admin_helpers::require_admin(state, auth).await?;
            crate::services::feature_flag_service::personal_flag_enabled(
                &state.db,
                &actor,
                policies::FLAG,
            )
            .await?
        }
    };
    if enabled {
        Ok(())
    } else {
        Err(crate::errors::AppError::Forbidden(
            "Model policy is disabled".into(),
        ))
    }
}

async fn get(state: AppState, auth: AuthUser, scope: Scope) -> AppResult<Json<Response>> {
    authorize(&state, &auth, &scope).await?;
    Ok(response(
        policies::get(&state.db, &scope).await?,
        Vec::new(),
    ))
}

async fn write(
    state: AppState,
    auth: AuthUser,
    scope: Scope,
    expected: Option<Uuid>,
    update: Option<Update>,
) -> AppResult<Json<Response>> {
    authorize(&state, &auth, &scope).await?;
    let (row, warnings) = policies::write(
        &state.db,
        scope,
        AuditActor::from_auth_user(&auth),
        expected,
        update,
    )
    .await?;
    Ok(response(row, warnings))
}

pub async fn get_global(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<Response>> {
    get(state, auth, Scope::Global).await
}

pub async fn put_global(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<Update>,
) -> AppResult<Json<Response>> {
    write(
        state,
        auth,
        Scope::Global,
        body.expected_revision,
        Some(body),
    )
    .await
}

pub async fn get_person(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Response>> {
    get(state, auth, Scope::Person(id.to_string())).await
}

pub async fn put_person(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<Update>,
) -> AppResult<Json<Response>> {
    write(
        state,
        auth,
        Scope::Person(id.to_string()),
        body.expected_revision,
        Some(body),
    )
    .await
}

pub async fn delete_person(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<Delete>,
) -> AppResult<Json<Response>> {
    write(
        state,
        auth,
        Scope::Person(id.to_string()),
        Some(body.expected_revision),
        None,
    )
    .await
}

pub async fn get_org(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Response>> {
    get(state, auth, Scope::Org(id.to_string())).await
}

pub async fn put_org(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<Update>,
) -> AppResult<Json<Response>> {
    write(
        state,
        auth,
        Scope::Org(id.to_string()),
        body.expected_revision,
        Some(body),
    )
    .await
}

pub async fn delete_org(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<Delete>,
) -> AppResult<Json<Response>> {
    write(
        state,
        auth,
        Scope::Org(id.to_string()),
        Some(body.expected_revision),
        None,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        models::org_membership::{OrgMembership, OrgRole},
        mw::auth::AuthMethod,
        test_utils,
    };
    #[tokio::test]
    async fn org_admin_can_write_while_member_and_derived_credentials_are_refused() {
        let db = test_utils::connect_transaction_test_database("org_model_policy_authoring").await;
        let state = test_utils::test_app_state(db.clone());
        let org = crate::services::org_service::create_org_user(&db, "Policy org", None, None)
            .await
            .unwrap();
        let id = Uuid::parse_str(&org.id).unwrap();
        let person = Uuid::new_v4().to_string();
        let auth = test_utils::test_auth_user(&person);
        let members = db.collection::<OrgMembership>("org_memberships");
        members
            .insert_one(test_utils::test_membership(
                &org.id,
                &person,
                OrgRole::Member,
                None,
            ))
            .await
            .unwrap();
        crate::services::security_readiness_service::ready_test_replica(&db).await;
        crate::services::feature_flag_service::set_platform_override(
            &db,
            policies::FLAG,
            &crate::services::feature_flag_service::FlagTarget::Global,
            true,
            &person,
        )
        .await
        .unwrap();
        let update = Update {
            expected_revision: None,
            allowed_models: Some(vec![]),
            routes: Default::default(),
        };
        assert!(
            put_org(
                State(state.clone()),
                auth.clone(),
                Path(id),
                Json(update.clone())
            )
            .await
            .is_err()
        );
        members
            .update_one(
                bson::doc! {"org_user_id":&org.id},
                bson::doc! {"$set":{"role":"admin"}},
            )
            .await
            .unwrap();
        for method in [
            AuthMethod::ApiKey,
            AuthMethod::Delegated,
            AuthMethod::ServiceAccount,
        ] {
            let mut derived = auth.clone();
            derived.auth_method = method;
            assert!(
                get_org(State(state.clone()), derived.clone(), Path(id))
                    .await
                    .is_err()
            );
            assert!(
                put_org(
                    State(state.clone()),
                    derived,
                    Path(id),
                    Json(update.clone())
                )
                .await
                .is_err()
            );
        }
        let saved = put_org(
            State(state.clone()),
            auth.clone(),
            Path(id),
            Json(update.clone()),
        )
        .await
        .unwrap();
        assert!(
            put_org(State(state.clone()), auth.clone(), Path(id), Json(update))
                .await
                .is_err()
        );
        let revision = Uuid::parse_str(saved.revision.as_deref().unwrap()).unwrap();
        let cleared = delete_org(
            State(state),
            auth,
            Path(id),
            Json(Delete {
                expected_revision: revision,
            }),
        )
        .await
        .unwrap();
        assert!(cleared.revision.is_none());
        crate::services::security_readiness_service::stop_test_replica(&db).await;
        test_utils::drop_test_database(&db).await;
    }
}
