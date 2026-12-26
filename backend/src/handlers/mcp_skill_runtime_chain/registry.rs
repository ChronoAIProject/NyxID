use super::*;
use std::{
    io::{Cursor, Read},
    sync::atomic::{AtomicU8, AtomicUsize},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{any, method, path, query_param},
};

pub(super) struct Published {
    pub(super) pin: SkillReference,
    pub(super) revision: i64,
    pub(super) markdown: String,
    pub(super) reference: String,
}

impl Published {
    pub(super) fn download_path(&self) -> String {
        format!(
            "/api/v1/skills/{}/versions/{}/download",
            self.pin.skill_id, self.pin.version
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum Download {
    Valid = 0,
    Denied = 1,
    Corrupt = 2,
}

pub(super) struct Registry {
    pub(super) server: MockServer,
    mode: Arc<AtomicU8>,
    unexpected: Arc<AtomicUsize>,
    org_acl: Arc<std::sync::Mutex<Option<OrgAcl>>>,
}

impl Registry {
    pub(super) async fn new() -> Self {
        let server = MockServer::start().await;
        let unexpected = Arc::new(AtomicUsize::new(0));
        Mock::given(method("POST"))
            .and(path("/api/v1/skill-format/validate"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data":{"valid":true,"violations":[]}})),
            )
            .mount(&server)
            .await;
        // A matching fallback avoids Wiremock's raw-request failure formatter.
        let unexpected_requests = unexpected.clone();
        Mock::given(any())
            .respond_with(move |_: &wiremock::Request| {
                unexpected_requests.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(404)
            })
            .with_priority(255)
            .mount(&server)
            .await;
        Self {
            server,
            mode: Arc::new(AtomicU8::new(0)),
            unexpected,
            org_acl: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    pub(super) fn configure_org(
        &self,
        published: &Published,
        state: &crate::AppState,
        org: &str,
        actor: &str,
        marker: &str,
        decoy: &str,
    ) {
        *self.org_acl.lock().unwrap() = Some(OrgAcl {
            pin: published.pin.clone(),
            callback: axum::Router::new()
                .route(
                    "/api/v1/orgs",
                    axum::routing::get(crate::handlers::agent_skills::org_membership_lookup),
                )
                .with_state(state.clone()),
            runtime: tokio::runtime::Handle::current(),
            org: org.to_owned(),
            actor: actor.to_owned(),
            marker: marker.to_owned(),
            decoy: decoy.to_owned(),
            decoding: state.jwt_keys.decoding.clone(),
            validation: {
                let mut value = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
                value.set_audience(&[self.server.uri()]);
                value.set_issuer(&state.config.accepted_jwt_issuers());
                value
            },
        });
    }

    pub(super) fn set_download(&self, mode: Download) {
        self.mode.store(mode as u8, Ordering::SeqCst);
    }

    pub(super) async fn count(&self) -> usize {
        self.server.received_requests().await.unwrap().len()
    }

    pub(super) async fn writes(&self) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| {
                request.url.path().starts_with("/api/v1/skills")
                    && matches!(request.method.as_str(), "POST" | "PUT")
            })
            .count()
    }

    pub(super) async fn assert_publication_count(&self, verb: &str, id: &str, expected: usize) {
        let mutation_path = publication_path(verb, id);
        let count = self
            .server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| {
                request.method.as_str() == verb && request.url.path() == mutation_path
            })
            .count();
        assert_eq!(count, expected, "unexpected publication request count");
    }

    pub(super) fn assert_no_unexpected_requests(&self) {
        assert_eq!(
            self.unexpected.load(Ordering::SeqCst),
            0,
            "unexpected registry request count"
        );
    }

    pub(super) async fn assert_download(
        &self,
        before: usize,
        published: &Published,
        f: &Fixture,
        marker: &str,
    ) {
        let requests = self.server.received_requests().await.unwrap();
        assert_eq!(requests.len(), before + 1, "expected one runtime request");
        let request = &requests[before];
        assert_eq!(request.method.as_str(), "GET");
        assert_eq!(request.url.path(), published.download_path());
        assert!(request.url.query().is_none());
        self.assert_identity(request, f, marker);
    }

    fn assert_identity(&self, request: &wiremock::Request, f: &Fixture, marker: &str) {
        let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
        validation.set_audience(&[self.server.uri()]);
        validation.set_issuer(&f.state.config.accepted_jwt_issuers());
        let claims = request
            .headers
            .get("x-nyxid-identity-token")
            .and_then(|header| header.to_str().ok())
            .and_then(|value| {
                jsonwebtoken::decode::<Value>(value, &f.state.jwt_keys.decoding, &validation).ok()
            })
            .expect("signed Ornn acting-person identity")
            .claims;
        assert!(claims["sub"] == f.owner, "wrong acting person");
        assert!(
            request
                .headers
                .get("x-ornn-credential")
                .is_some_and(|value| value == marker),
            "wrong concrete connection"
        );
    }

    pub(super) async fn publication(
        &self,
        f: &Fixture,
        proposal: &Proposal,
        id: &str,
        verb: &str,
    ) -> Published {
        let p = proposal.publication.as_ref().unwrap();
        let bytes = authored::runtime_chain::archive(&f.state, proposal).await;
        assert_eq!(hex::encode(Sha256::digest(&bytes)), p.sha256);
        let mut zip = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let mut read = |name| {
            let mut value = String::new();
            zip.by_name(&format!("{}/{}", p.name, name))
                .unwrap()
                .read_to_string(&mut value)
                .unwrap();
            value
        };
        let markdown = read("SKILL.md");
        let reference = read("references/checklist.md");
        assert!(markdown.contains(&p.version));
        assert_eq!(reference, "Verify dates before publishing.");
        let pin = SkillReference {
            source: "ornn".into(),
            skill_id: id.into(),
            name: p.name.clone(),
            version: p.version.clone(),
            sha256: p.sha256.clone(),
            dependencies: vec![],
            disabled: false,
        };
        let published = Published {
            pin,
            revision: proposal.agent_skills_revision + 1,
            markdown,
            reference,
        };
        Mock::given(method(verb))
            .and(path(publication_path(verb, id)))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"guid":id}})))
            .mount(&self.server)
            .await;
        let metadata = json!({"data":{"guid":id,"name":p.name,"version":p.version,"skillHash":p.sha256,"description":"Weekly review","isPrivate":true,"createdBy":f.owner,"sharedWithUsers":[],"sharedWithOrgs":[],"grants":[],"metadata":{"category":"plain"}}});
        let metadata_acl = self.org_acl.clone();
        let metadata_pin = published.pin.clone();
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/skills/{id}")))
            .and(query_param("version", &p.version))
            .respond_with(move |request: &wiremock::Request| {
                let mut metadata = metadata.clone();
                let access = metadata_acl.lock().unwrap().clone();
                if let Some(access) = access.filter(|access| access.pin == metadata_pin) {
                    if !access.permits(request) {
                        return ResponseTemplate::new(403);
                    }
                    // The publisher grants the exact package to the chosen org
                    // and its maintainer, after private publication is verified.
                    metadata["data"]["sharedWithOrgs"] = json!([access.org]);
                    metadata["data"]["sharedWithUsers"] = json!([access.actor]);
                    metadata["data"]["grants"] = json!([
                        {"type":"org","id":access.org,"level":"read"},
                        {"type":"user","id":access.actor,"level":"read"}
                    ]);
                }
                ResponseTemplate::new(200).set_body_json(metadata)
            })
            .mount(&self.server)
            .await;
        let closure_acl = self.org_acl.clone();
        let closure_pin = published.pin.clone();
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/skills/{id}/closure")))
            .and(query_param("version", &p.version))
            .respond_with(move |request: &wiremock::Request| {
                let access = closure_acl.lock().unwrap().clone();
                if access
                    .is_some_and(|access| access.pin == closure_pin && !access.permits(request))
                {
                    return ResponseTemplate::new(403);
                }
                ResponseTemplate::new(200).set_body_json(json!({"data":{"items":[]}}))
            })
            .mount(&self.server)
            .await;
        let mode = self.mode.clone();
        let acl = self.org_acl.clone();
        let download_pin = published.pin.clone();
        Mock::given(method("GET"))
            .and(path(published.download_path()))
            .respond_with(move |request: &wiremock::Request| {
                let access = acl.lock().unwrap().clone();
                if let Some(access) = access.filter(|access| access.pin == download_pin)
                    && !access.permits(request)
                {
                    return ResponseTemplate::new(403);
                }
                match mode.load(Ordering::SeqCst) {
                    0 => ResponseTemplate::new(200).set_body_bytes(bytes.clone()),
                    1 => ResponseTemplate::new(403),
                    _ => ResponseTemplate::new(200)
                        .set_body_bytes(b"invalid synthetic archive".to_vec()),
                }
            })
            .mount(&self.server)
            .await;
        published
    }

    pub(super) async fn assert_published_requests(&self, before: usize, f: &Fixture, marker: &str) {
        let requests = self.server.received_requests().await.unwrap();
        let phase = &requests[before..];
        assert!(
            phase
                .iter()
                .any(|r| r.url.path() == "/api/v1/skill-format/validate")
        );
        assert!(phase.iter().any(|r| r.url.path().ends_with("/download")));
        for request in phase {
            self.assert_identity(request, f, marker);
        }
    }
}

fn publication_path(verb: &str, id: &str) -> String {
    if verb == "PUT" {
        format!("/api/v1/skills/{id}")
    } else {
        "/api/v1/skills".to_owned()
    }
}

#[derive(Clone)]
struct OrgAcl {
    pin: SkillReference,
    callback: axum::Router,
    runtime: tokio::runtime::Handle,
    org: String,
    actor: String,
    marker: String,
    decoy: String,
    decoding: jsonwebtoken::DecodingKey,
    validation: jsonwebtoken::Validation,
}

impl OrgAcl {
    fn permits(&self, request: &wiremock::Request) -> bool {
        let signed_actor = request
            .headers
            .get("x-nyxid-identity-token")
            .and_then(|header| header.to_str().ok())
            .and_then(|value| {
                jsonwebtoken::decode::<Value>(value, &self.decoding, &self.validation).ok()
            })
            .is_some_and(|value| value.claims["sub"] == self.actor);
        if !signed_actor {
            eprintln!("org registry refused the signed actor");
            return false;
        }
        let Some(header) = request.headers.get("x-ornn-credential") else {
            eprintln!("org registry request lacks its connection header");
            return false;
        };
        // Attachment verification uses the member's human identity. Runtime
        // downloads through the org connection must carry its limited callback.
        if header == &self.decoy {
            return request.headers.get("authorization").is_none();
        }
        if header != &self.marker {
            eprintln!("org registry request used an unexpected connection");
            return false;
        }
        let Some(bearer) = request.headers.get("authorization").cloned() else {
            eprintln!("org registry request lacks its membership capability");
            return false;
        };
        let callback = self.callback.clone();
        let expected = self.org.clone();
        futures::executor::block_on(self.runtime.spawn(async move {
            use tower::ServiceExt;
            let response = callback
                .oneshot(
                    axum::http::Request::builder()
                        .uri("/api/v1/orgs")
                        .header(axum::http::header::AUTHORIZATION, bearer)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            if response.status() != axum::http::StatusCode::OK {
                eprintln!(
                    "org membership callback refused with status {}",
                    response.status()
                );
                return false;
            }
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let data: Value = serde_json::from_slice(&bytes).unwrap();
            let allowed = data["orgs"].as_array().is_some_and(|rows| {
                rows.len() == 1 && rows[0]["id"] == expected && rows[0]["your_role"] == "member"
            });
            if !allowed {
                eprintln!("org membership callback returned an unexpected scope or role");
            }
            allowed
        }))
        .unwrap()
    }
}
