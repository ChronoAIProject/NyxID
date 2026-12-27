//! Anonymous catalog transport and an explicit deserialization boundary.
//! Provider bodies, including error bodies, never enter diagnostics or storage.
use super::*;
use crate::{
    errors::{AppError, AppResult},
    services::{
        agent_skill_service::{
            self as skills, OrnnCode, OrnnLocalRefusal, OrnnOutcome, OrnnReader,
        },
        proxy_destination,
    },
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::time::Duration;

pub struct PublicCatalogOrnnReader {
    pub(crate) catalog_id: Option<String>,
    origin: String,
    base: String,
    approved: Option<String>,
}

#[derive(Deserialize)]
struct OriginRecord {
    _id: mongodb::bson::Bson,
    base_url: String,
    approved_private_base_url: Option<String>,
}
async fn active_service(
    db: &Database,
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<PublicCatalogOrnnReader> {
    let collection =
        db.collection::<OriginRecord>(crate::models::downstream_service::COLLECTION_NAME);
    let read = collection
        .find_one(doc! {"slug":"ornn-api","is_active":true})
        .projection(doc! {"base_url":1,"approved_private_base_url":1});
    let service = if let Some(session) = session {
        read.session(session).await?
    } else {
        read.await?
    }
    .ok_or(AppError::ServicePoolInfrastructureUnavailable)?;
    let url = url::Url::parse(&service.base_url).map_err(|_| unavailable())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(unavailable());
    }
    Ok(PublicCatalogOrnnReader {
        catalog_id: service._id.as_str().map(str::to_owned),
        origin: url.origin().ascii_serialization(),
        base: service.base_url,
        approved: service.approved_private_base_url,
    })
}
pub(super) async fn origin_in_session(
    db: &Database,
    session: &mut mongodb::ClientSession,
) -> AppResult<String> {
    active_service(db, Some(session))
        .await
        .map(|reader| reader.origin)
}

impl PublicCatalogOrnnReader {
    pub async fn load(db: &Database) -> AppResult<Self> {
        active_service(db, None).await
    }
    pub fn origin(&self) -> &str {
        &self.origin
    }

    async fn fetch(&self, method: http::Method, path: &str, body: Vec<u8>) -> OrnnOutcome {
        if method != http::Method::GET || !body.is_empty() {
            return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::OperationNotAllowed);
        }
        if !allowed_path(path) {
            return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::InvalidPath);
        }
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let url = url::Url::parse(&format!("{}{path}", self.origin)).map_err(|_| ())?;
            let client =
                proxy_destination::http::for_url(self.approved.as_deref(), &self.base, &url, false)
                    .map_err(|_| ())?
                    .ordinary()
                    .map_err(|_| ())?;
            // This dedicated client has no cookie jar, default credentials or identity headers.
            let mut response = client
                .get(url)
                .header("User-Agent", "NyxID-PublicCatalog/1")
                .header("Accept", "application/json, application/zip")
                .send()
                .await
                .map_err(|_| ())?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                // Do not read, parse, retain or echo an error body.
                return Ok(OrnnOutcome::Response {
                    status,
                    code: OrnnCode::Unknown,
                    rules: vec![],
                });
            }
            if response
                .content_length()
                .is_some_and(|size| size > skills::MAX_ARCHIVE as u64)
            {
                return Ok(OrnnOutcome::Interrupted);
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
                if bytes.len() + chunk.len() > skills::MAX_ARCHIVE {
                    return Ok(OrnnOutcome::Interrupted);
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok::<_, ()>(OrnnOutcome::Ok(bytes))
        })
        .await;
        match result {
            Ok(Ok(outcome)) => outcome,
            _ => OrnnOutcome::Uncertain,
        }
    }
}

fn unavailable() -> AppError {
    AppError::ServicePoolInfrastructureUnavailable
}

#[async_trait::async_trait]
impl OrnnReader for PublicCatalogOrnnReader {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        self.fetch(http::Method::GET, path, vec![])
            .await
            .into_skill_read_result()
    }
    async fn classified(&self, method: http::Method, path: &str, body: Vec<u8>) -> OrnnOutcome {
        self.fetch(method, path, body).await
    }
}

/// Queries are canonical and closed: duplicate/extra/encoded keys are refused.
pub(super) fn allowed_path(path: &str) -> bool {
    if path.contains(['#', '%', '\\']) {
        return false;
    }
    let (route, query) = path
        .split_once('?')
        .map_or((path, None), |(p, q)| (p, Some(q)));
    let segments = route.split('/').collect::<Vec<_>>();
    if segments == ["", "api", "v1", "skill-search"] {
        let Some(query) = query else {
            return false;
        };
        let fields = query.split('&').collect::<Vec<_>>();
        return fields.len() == 3
            && fields[0].strip_prefix("q=").is_some_and(|q| {
                q.len() <= 200
                    && q.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+'))
            })
            && fields[1] == "scope=public"
            && fields[2].strip_prefix("page=").is_some_and(page);
    }
    if segments.len() < 5
        || segments[..3] != ["", "api", "v1"]
        || !matches!(segments[3], "skills" | "skillsets")
        || uuid::Uuid::parse_str(segments[4]).is_err()
    {
        return false;
    }
    match &segments[5..] {
        [] | ["closure"] => query
            .and_then(|q| q.strip_prefix("version="))
            .is_some_and(|version| skills::literal(segments[4], version).is_ok()),
        ["versions"] => query.is_none_or(|q| q.strip_prefix("page=").is_some_and(page)),
        ["versions", version, "download"] if segments[3] == "skills" => {
            query.is_none() && skills::literal(segments[4], version).is_ok()
        }
        _ => false,
    }
}
fn page(value: &str) -> bool {
    !value.starts_with('0')
        && value
            .parse::<u32>()
            .is_ok_and(|page| (1..=1000).contains(&page))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadFailure {
    Unavailable(&'static str),
    Failed(&'static str),
    Transient(&'static str),
}
pub(super) type ReadResult<T> = Result<T, ReadFailure>;

pub(super) async fn bytes(reader: &impl OrnnReader, path: &str) -> ReadResult<Vec<u8>> {
    if !allowed_path(path) {
        return Err(ReadFailure::Failed("invalid_path"));
    }
    match reader.classified(http::Method::GET, path, vec![]).await {
        OrnnOutcome::Ok(bytes) if bytes.len() <= skills::MAX_ARCHIVE => Ok(bytes),
        OrnnOutcome::Ok(_) | OrnnOutcome::Interrupted => Err(ReadFailure::Failed("too_large")),
        OrnnOutcome::Response {
            status: 401 | 403 | 404 | 410,
            ..
        } => Err(ReadFailure::Unavailable("source_unavailable")),
        OrnnOutcome::Response { status: 408, .. } => Err(ReadFailure::Transient("ornn_timeout")),
        OrnnOutcome::Response { status: 429, .. } => {
            Err(ReadFailure::Transient("ornn_rate_limited"))
        }
        OrnnOutcome::Response {
            status: 400..=499, ..
        } => Err(ReadFailure::Failed("source_refused")),
        _ => Err(ReadFailure::Transient("ornn_unavailable")),
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}
pub(super) async fn data<T: DeserializeOwned>(
    reader: &impl OrnnReader,
    path: &str,
) -> ReadResult<T> {
    serde_json::from_slice::<Envelope<T>>(&bytes(reader, path).await?)
        .map(|envelope| envelope.data)
        .map_err(|_| ReadFailure::Failed("metadata_unreadable"))
}

// No DTO below contains an email, sharing grant or audit field. Author identity
// exists only during the NyxID kind lookup and has no Serialize or Debug impl.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SkillDetail {
    pub guid: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub skill_hash: String,
    pub is_private: Option<bool>,
    #[serde(default)]
    pub is_deprecated: bool,
    pub metadata: Option<Metadata>,
    #[serde(flatten)]
    pub publisher: PublisherInput,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PublisherInput {
    pub created_by: Option<String>,
    pub created_by_display_name: Option<String>,
    #[serde(default)]
    pub is_system_skill: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetDetail {
    pub guid: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub instructions: String,
    pub member_visibility_state: Option<String>,
    pub members: Vec<String>,
    #[serde(default)]
    pub is_deprecated: bool,
    #[serde(flatten)]
    pub publisher: PublisherInput,
}
#[derive(Default, Deserialize)]
pub(super) struct Metadata {
    pub runtimes: Option<Value>,
    pub tools: Option<Value>,
    #[serde(rename = "runtime")]
    pub zip_runtime: Option<Value>,
    #[serde(rename = "tool-list")]
    pub zip_tools: Option<Value>,
}
#[derive(Deserialize)]
pub(super) struct Closure {
    pub items: Vec<ClosureItem>,
    pub instructions: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ClosureItem {
    pub guid: String,
    pub name: String,
    pub version: String,
    pub skill_hash: String,
    pub depth: Option<u32>,
}
#[derive(Deserialize)]
pub(super) struct Versions {
    pub items: Vec<Version>,
}
#[derive(Deserialize)]
pub(super) struct Version {
    pub version: String,
}
#[derive(Deserialize)]
pub(super) struct Search {
    pub items: Vec<SearchItem>,
}
#[derive(Deserialize)]
pub(super) struct SearchItem {
    pub guid: String,
    pub name: String,
}

pub(super) async fn publisher(
    db: &Database,
    author: PublisherInput,
) -> AppResult<crate::models::skill_template_catalog::CatalogPublisher> {
    use crate::models::skill_template_catalog::{CatalogPublisher, PublisherKind};
    // System/organization labels are allowed only after an authoritative kind lookup.
    let Some(id) = author
        .created_by
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
    else {
        return Ok(CatalogPublisher {
            kind: PublisherKind::Unknown,
            label: None,
        });
    };
    let user = db
        .collection::<mongodb::bson::Document>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id":&id})
        .projection(doc! {"user_type":1})
        .await?;
    let kind = if let Some(user) = user {
        if user.get_str("user_type") == Ok("org") {
            PublisherKind::Organization
        } else {
            PublisherKind::Person
        }
    } else if db
        .collection::<mongodb::bson::Document>(crate::models::service_account::COLLECTION_NAME)
        .find_one(doc! {"_id":id})
        .projection(doc! {"_id":1})
        .await?
        .is_some()
    {
        if author.is_system_skill {
            PublisherKind::Platform
        } else {
            PublisherKind::ServiceAccount
        }
    } else {
        PublisherKind::Unknown
    };
    let label = if matches!(kind, PublisherKind::Person | PublisherKind::Unknown) {
        None
    } else {
        author.created_by_display_name.filter(|label| {
            !label.trim().is_empty() && label.chars().count() <= 80 && !label.contains('@')
        })
    };
    Ok(CatalogPublisher { kind, label })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const ID: &str = "30000000-0000-4000-8000-000000000001";

    #[test]
    fn public_catalog_reader_closed_routes_include_both_versions_and_literal_closures() {
        for kind in ["skills", "skillsets"] {
            for tail in [
                "?version=1.2",
                "/closure?version=1.2",
                "/versions",
                "/versions?page=2",
            ] {
                assert!(allowed_path(&format!("/api/v1/{kind}/{ID}{tail}")));
            }
            for tail in [
                "",
                "?version=latest",
                "?version=1.2&admin=true",
                "?version=1.2&version=1.2",
                "/closure",
                "/closure?version=1.2&x=y",
                "/versions?version=1.2",
                "/versions?page=0",
                "/versions?page=1&scope=all",
                "/versions/1.2",
                "/json?version=1.2",
                "?version=1.2#x",
                "?version=%31.2",
            ] {
                assert!(
                    !allowed_path(&format!("/api/v1/{kind}/{ID}{tail}")),
                    "{kind}{tail}"
                );
            }
        }
        assert!(allowed_path(&format!(
            "/api/v1/skills/{ID}/versions/1.2/download"
        )));
        assert!(!allowed_path(&format!(
            "/api/v1/skillsets/{ID}/versions/1.2/download"
        )));
        assert!(allowed_path(
            "/api/v1/skill-search?q=skill-name&scope=public&page=1"
        ));
        assert!(!allowed_path(
            "/api/v1/skill-search?q=skill-name&scope=all&page=1"
        ));
        assert!(!allowed_path(
            "https://example.com/api/v1/skill-search?q=&scope=public&page=1"
        ));
    }

    #[test]
    fn detail_versions_search_deserialize_allowlisted_fields_and_missing_visibility_is_unknown() {
        let identity = json!({"guid":ID,"name":"public-guidance","version":"1.2","skillHash":"a".repeat(64),"instructions":"master","members":[],
            "createdByEmail":"private@example.invalid","createdBy":"opaque-person","createdByDisplayName":"Private Person",
            "sharedWithUsers":["private-grantee"],"grants":["private-grant"]});
        let skill: SkillDetail = serde_json::from_value(identity.clone()).unwrap();
        assert!(skill.is_private.is_none());
        let set: SetDetail = serde_json::from_value(identity.clone()).unwrap();
        assert!(set.member_visibility_state.is_none());
        let versions: Versions =
            serde_json::from_value(json!({"items":[identity.clone()]})).unwrap();
        assert_eq!(versions.items[0].version, "1.2");
        let search: Search = serde_json::from_value(json!({"items":[{
            "guid":ID,"name":"public-guidance",
            "createdByEmail":"private@example.invalid","createdByDisplayName":"Private Person"
        }]}))
        .unwrap();
        assert_eq!(
            (&search.items[0].guid, &search.items[0].name),
            (&ID.to_string(), &"public-guidance".to_string())
        );
    }

    #[tokio::test]
    async fn anonymous_transport_sends_no_identity_and_drops_error_bodies() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let capture = tempfile::NamedTempFile::new().unwrap();
        let writer = capture.reopen().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.try_clone().unwrap())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let server = MockServer::start().await;
        let route = format!("/api/v1/skills/{ID}");
        Mock::given(method("GET")).and(path(&route)).respond_with(ResponseTemplate::new(503).set_body_json(json!({"createdByEmail":"never-read@example.invalid","message":"sensitive upstream body"}))).mount(&server).await;
        let reader = PublicCatalogOrnnReader {
            catalog_id: None,
            origin: server.uri(),
            base: server.uri(),
            approved: None,
        };
        let outcome = reader
            .classified(http::Method::GET, &format!("{route}?version=1.2"), vec![])
            .await;
        assert!(matches!(
            outcome,
            OrnnOutcome::Response {
                status: 503,
                code: OrnnCode::Unknown,
                ..
            }
        ));
        assert!(matches!(
            reader.classified(http::Method::POST, &route, vec![]).await,
            OrnnOutcome::LocalRefusal(_)
        ));
        assert!(matches!(
            reader
                .classified(http::Method::GET, "/api/v1/me", vec![])
                .await,
            OrnnOutcome::LocalRefusal(_)
        ));
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        for header in [
            "authorization",
            "x-api-key",
            "cookie",
            "x-nyxid-identity-token",
            "x-nyxid-user-id",
        ] {
            assert!(!requests[0].headers.contains_key(header));
        }
        assert!(matches!(
            bytes(&reader, &format!("{route}?version=1.2")).await,
            Err(ReadFailure::Transient(_))
        ));
        let logs = std::fs::read_to_string(capture.path()).unwrap();
        for forbidden in [
            "never-read@example.invalid",
            "sensitive upstream body",
            "createdByEmail",
        ] {
            assert!(!logs.contains(forbidden));
        }
    }
}
