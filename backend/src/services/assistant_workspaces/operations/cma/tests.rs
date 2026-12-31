use super::*;
use crate::{
    mw::auth::AuthMethod,
    services::{
        assistant_workspaces::tests::{WS, fixture},
        identity_service::verified_assertion,
    },
    test_utils::test_auto_connected_catalog_service,
};
use chrono::NaiveDateTime;
use std::sync::{Arc, Mutex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::path};

pub(crate) const RUNTIME: &str = "rtm_00000000000000000000000042";
const SHARE: &str = "gsh_11111111111111111111111111111111";
const MEMBER: &str = "mem_00000000000000000000000000";

// CMA's guild-shares.json and guild-launch-grants.json response bodies.
// Only substitute fixture IDs and volatile dates in a scenario.
fn sample(name: &str) -> Value {
    let cases: Value = serde_json::from_str(include_str!("responses.json")).unwrap();
    assert!(!cases[name].is_null());
    cases[name].clone()
}

#[derive(Default)]
struct Stub {
    share: Option<Value>,
    grant: Option<Value>,
    blocked: Option<&'static str>,
    failure: Option<&'static str>,
    refuse_grant: bool,
    lost: bool,
    lost_mapping: bool,
    compact: bool,
    // One letter for each agent CMA lists: "x" was deleted.
    agents: Option<String>,
    reads: Vec<String>,
    calls: usize,
    puts: Vec<Value>,
    grants: usize,
    cancels: usize,
}

impl Stub {
    fn answer(&mut self, req: &Request, owner: &str) -> ResponseTemplate {
        self.calls += 1;
        let agent = json!({"id":"agt_one","owner_id":owner,"title":"Writer","status":"ready","profile":{"permission_level":"guarded"}});
        let body: Value = if req.body.is_empty() {
            Value::Null
        } else {
            req.body_json().unwrap()
        };
        let ok = |v| ResponseTemplate::new(200).set_body_json(v);
        let fail = |id| {
            let v = sample(id);
            ResponseTemplate::new(v["status"].as_u64().unwrap() as u16).set_body_json(v)
        };
        let path = req.url.path();
        let route = path.strip_prefix("/api/v1/").unwrap();
        let method = req.method.as_str();
        match (method, route) {
            ("GET", "agents") => {
                let query: HashMap<_, _> = req.url.query_pairs().into_owned().collect();
                self.reads.push(req.url.query().unwrap().to_owned());
                if let Some(agents) = &self.agents {
                    let from: usize = query.get("cursor").map_or(0, |c| c.parse().unwrap());
                    let to = agents
                        .len()
                        .min(from + query["limit"].parse::<usize>().unwrap());
                    let items: Vec<Value> = agents[from..to]
                        .bytes()
                        .enumerate()
                        .map(|(i, kind)| {
                            let mut entry = agent.clone();
                            entry["id"] = json!(format!("agt_{}", from + i));
                            if kind == b'x' {
                                entry["status"] = json!("deleted");
                            }
                            entry
                        })
                        .collect();
                    let next = (to < agents.len()).then(|| to.to_string());
                    return ok(json!({"items":items,"next":next}));
                }
                assert_eq!(req.url.query(), Some("limit=8"));
                let mut entry = agent;
                if self.compact {
                    entry["profile"] = json!({"model":"unknown"});
                }
                ok(json!({"items":[entry]}))
            }
            ("GET", "agents/agt_one") => ok(agent),
            ("GET", "guild-shares") => {
                if let Some(id) = self.blocked {
                    return fail(id);
                }
                assert_eq!(req.url.query(), Some("limit=100"));
                let mut page = sample("guild-share-list-foreign");
                if let Some(s) = self.share.as_ref() {
                    page["items"] = json!([s]);
                }
                ok(page)
            }
            ("POST", "guild-shares") => {
                assert_eq!(body, json!({"guild_workspace_id":WS,"agent_id":"agt_one"}));
                let created = self.share.is_none();
                let s = self
                    .share
                    .get_or_insert_with(|| mapping("guild-share-create"));
                if self.lost_mapping && created {
                    return ResponseTemplate::new(201).set_body_string("{");
                }
                ResponseTemplate::new(if created { 201 } else { 200 }).set_body_json(s.clone())
            }
            _ => {
                let suffix = route
                    .strip_prefix(&format!("guild-shares/{SHARE}"))
                    .unwrap();
                match (method, suffix) {
                    ("GET", "") => ok(self.share.clone().unwrap()),
                    ("POST", "/cancel" | "/restore") => {
                        let s = self.share.as_ref().unwrap();
                        assert_eq!(body, json!({"expected_version":s["mapping_version"]}));
                        let next = s["mapping_version"].as_u64().unwrap() + 1;
                        if suffix == "/cancel" {
                            self.cancels += 1;
                            self.share = Some(mapping("guild-share-cancel"));
                            if let Some(g) = &mut self.grant
                                && g["state"] == "active"
                            {
                                g["state"] = json!("ended");
                                g["end"] =
                                    sample("guild-launch-grant-list-after-share-change")["items"]
                                        [0]["end"]
                                        .clone();
                            }
                        } else {
                            self.share = Some(mapping("guild-share-restore"));
                        }
                        self.share.as_mut().unwrap()["mapping_version"] = json!(next);
                        ok(self.share.clone().unwrap())
                    }
                    ("GET", "/launch-grants") => {
                        assert_eq!(req.url.query(), Some("limit=1"));
                        let mut page = sample("guild-launch-grant-list-empty");
                        if let Some(g) = self.grant.as_ref() {
                            page["items"] = json!([g]);
                        }
                        ok(page)
                    }
                    ("POST", "/launch-grants") => {
                        let s = self.share.as_ref().unwrap();
                        assert_eq!(
                            body,
                            json!({"expected_version":s["mapping_version"],"access":"owner","expires_at":body["expires_at"]})
                        );
                        assert_eq!(req.headers["idempotency-key"].to_str().unwrap().len(), 64);
                        // CMA takes UTC in whole seconds only.
                        let expiry = body["expires_at"].as_str().unwrap();
                        if NaiveDateTime::parse_from_str(expiry, "%Y-%m-%dT%H:%M:%SZ").is_err() {
                            return ResponseTemplate::new(422);
                        }
                        if self.refuse_grant {
                            return ResponseTemplate::new(422);
                        }
                        if let Some(id) = self.failure {
                            return fail(id);
                        }
                        if self.grant.as_ref().is_some_and(|g| g["state"] == "active") {
                            return fail("guild-launch-grant-give-second");
                        }
                        self.grants += 1;
                        let mut g = sample("guild-launch-grant-give");
                        g["expires_at"] = body["expires_at"].clone();
                        if self.grants > 1 {
                            g["grant_id"] = json!("ggr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
                            g["granted_at"] = json!("2026-12-11T08:00:00Z");
                        }
                        g["guild_workspace_id"] = json!(WS);
                        g["mapping_version"] = s["mapping_version"].clone();
                        self.grant = Some(g.clone());
                        if self.lost {
                            return ResponseTemplate::new(201).set_body_string("{");
                        }
                        ResponseTemplate::new(201).set_body_json(g)
                    }
                    ("POST", s) if s.ends_with("/revoke") => {
                        assert!(req.body.is_empty());
                        let grant = self.grant.as_mut().unwrap();
                        assert_eq!(
                            s,
                            format!(
                                "/launch-grants/{}/revoke",
                                grant["grant_id"].as_str().unwrap()
                            )
                        );
                        grant["state"] = json!("ended");
                        grant["end"] = sample("guild-launch-grant-revoke")["end"].clone();
                        ok(grant.clone())
                    }
                    _ => panic!("unrecognized share operation"),
                }
            }
        }
    }
}

fn mapping(case: &str) -> Value {
    let mut share = sample(case);
    share["guild_workspace_id"] = json!(WS);
    share["share_id"] = json!(SHARE);
    share
}

pub(crate) struct Test {
    state: AppState,
    auth: AuthUser,
    pub(crate) _ws: MockServer,
    _cma: MockServer,
    stub: Arc<Mutex<Stub>>,
}

impl Test {
    async fn new(claim: bool, member: bool) -> Self {
        let ws = MockServer::start().await;
        let (mut state, auth) = fixture(&ws.uri()).await;
        state.workspaces.as_mut().unwrap().cma_runtime =
            Some(RuntimeId::try_from(RUNTIME.to_owned()).unwrap());
        Self::with_session(state, auth, ws, claim, member).await
    }
    pub(crate) async fn with_session(
        state: AppState,
        auth: AuthUser,
        ws: MockServer,
        claim: bool,
        member: bool,
    ) -> Self {
        let cma = MockServer::start().await;
        let user = auth.user_id.to_string();
        let mut catalog = test_auto_connected_catalog_service();
        catalog.slug = "cma".into();
        catalog.base_url = cma.uri();
        catalog.identity_propagation_mode = "jwt".into();
        catalog.identity_include_principal = claim;
        let audience = catalog.identity_jwt_audience.clone().unwrap();
        state
            .db
            .collection("downstream_services")
            .insert_one(catalog)
            .await
            .unwrap();
        let memberships = if member {
            json!([{"workspace_id":WS,"member_id":MEMBER,"role":"member"}])
        } else {
            json!([])
        };
        for (endpoint, body) in [
            (
                "/v1/people/workspaces".into(),
                json!({"workspaces":[{"id":WS,"state":"active","name":"Team","owner":{"type":"person","id":user},"role":"member","entered":true}],"can_create_for":[]}),
            ),
            (
                "/v1/me".into(),
                json!({"subject":user,"person_present":true,"memberships":memberships}),
            ),
            (
                format!("/v1/workspaces/{WS}"),
                json!({"id":WS,"name":"Team","state":"active","revision":1,"owner":{"type":"person","id":user}}),
            ),
            (
                format!("/v1/workspaces/{WS}/runtimes"),
                json!({"items":[{"runtime_id":RUNTIME,"delivery_state":"healthy","scopes":["agents_manage","work_perform"]}]}),
            ),
            (
                format!("/v1/workspaces/{WS}/agents"),
                json!({"items":[{"external_id":SHARE,"owner":{"type":"member","id":MEMBER},"access":"owner",
                    "state":"paused","enabled":false,"name":"CMA Agent 111111",
                    "may_start":{"allowed":true,"obstacles":["paused"]}}]}),
            ),
        ] {
            Mock::given(path(endpoint))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&ws)
                .await;
        }
        let stub = Arc::new(Mutex::new(Stub::default()));
        let db = state.clone();
        let replies = stub.clone();
        Mock::given(wiremock::matchers::any())
            .respond_with(move |req: &Request| {
                let claims = verified_assertion(&db, &req.headers, &audience);
                assert_eq!(claims["sub"], user);
                if claims["principal_kind"]=="agent" {
                    assert_eq!(req.method.as_str(),"GET");
                    assert!(matches!(req.url.path(),"/api/v1/agents"|"/api/v1/agents/agt_one"));
                    let a=json!({"id":"agt_one","owner_id":user,"title":"Writer","status":"ready","profile":{"permission_level":"guarded"}});
                    return ResponseTemplate::new(200).set_body_json(if req.url.path().ends_with("/agents"){json!({"items":[a]})}else{a});
                }
                assert_eq!(claims["principal_kind"], "person");
                assert!(!req.headers.contains_key("authorization"));
                replies.lock().unwrap().answer(req, &user)
            })
            .mount(&cma)
            .await;
        let test = Self {
            state,
            auth,
            _ws: ws,
            _cma: cma,
            stub,
        };
        test.enable(true).await;
        test
    }
    pub(crate) async fn connection(&self, role: &'static str, items: Value, status: u16) {
        let user = self.auth.user_id.to_string();
        Mock::given(path("/v1/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "subject":user,"person_present":true,
                "memberships":[{"workspace_id":WS,"member_id":MEMBER,"role":role}]
            })))
            .with_priority(1)
            .mount(&self._ws)
            .await;
        let listing = self.stub.clone();
        Mock::given(path(format!("/v1/workspaces/{WS}/runtimes")))
            .respond_with(move |r: &Request| {
                let page = if r
                    .url
                    .query_pairs()
                    .any(|(k, v)| k == "cursor" && v == "next")
                {
                    let stub = listing.lock().unwrap();
                    if status == 200 && let Some(put) = stub.puts.last() {
                        json!({"items":[{"runtime_id":RUNTIME,"delivery_state":"healthy","scopes":put["scopes"]}]})
                    } else {
                        json!({"items":items})
                    }
                } else {
                    json!({"items":[],"next_cursor":"next"})
                };
                ResponseTemplate::new(200).set_body_json(page)
            })
            .with_priority(2)
            .mount(&self._ws)
            .await;
        let stub = self.stub.clone();
        Mock::given(path(format!("/v1/workspaces/{WS}/runtimes/{RUNTIME}")))
            .and(wiremock::matchers::method("PUT"))
            .respond_with(move |r: &Request| {
                let body: Value = r.body_json().unwrap();
                let mut stub = stub.lock().unwrap();
                stub.puts.push(body.clone());
                ResponseTemplate::new(status).set_body_json(json!({
                    "runtime_id":RUNTIME,"delivery_state":"healthy","scopes":body["scopes"]
                }))
            })
            .mount(&self._ws)
            .await;
    }
    pub(crate) fn puts(&self) -> Vec<Value> {
        self.stub.lock().unwrap().puts.clone()
    }

    pub(crate) fn future_mapping(&self, present: bool) {
        let mut share = mapping("guild-share-create");
        share["state"] = json!("future");
        self.stub.lock().unwrap().share = present.then_some(share);
    }

    pub(crate) fn unfamiliar_access(&self, present: bool) {
        let mut stub = self.stub.lock().unwrap();
        let mut grant = sample("guild-launch-grant-give");
        grant["guild_workspace_id"] = json!(WS);
        grant["access"] = json!("future");
        stub.share = present.then(|| mapping("guild-share-create"));
        stub.grant = present.then_some(grant);
    }

    pub(crate) fn grant_field(&self, field: &str, value: &str) {
        self.stub.lock().unwrap().grant.as_mut().unwrap()[field] = json!(value);
    }

    pub(crate) fn stopped(&self) {
        self.stub.lock().unwrap().grant.as_mut().unwrap()["end"]["phase"] = json!("done");
    }
    pub(crate) fn grants(&self) -> usize {
        self.stub.lock().unwrap().grants
    }
    pub(crate) fn owner_calls(&self) -> usize {
        self.stub.lock().unwrap().calls
    }
    async fn enable(&self, on: bool) {
        let user = self.auth.user_id.to_string();
        flags::set_platform_override(
            &self.state.db,
            flags::WORKSPACE_CMA_FLAG_KEY,
            &flags::FlagTarget::User(user.clone()),
            on,
            &user,
        )
        .await
        .unwrap();
    }
    async fn read(&self) -> Result<Value> {
        list(&self.state, &self.auth, query())
            .await
            .map(|v| v["items"][0].clone())
    }
    async fn send(&self, body: Value) -> Result<Value> {
        change(
            &self.state,
            &self.auth,
            serde_json::from_value(body).unwrap(),
        )
        .await
    }
    async fn request(&self, action: &str) -> Value {
        let mut body = json!({"workspace":WS,"agent":"agt_one","action":action,"review":self.read().await.unwrap()["review"]});
        if matches!(action, "link" | "renew") {
            body["preset"] = json!("guarded");
            body["expires_at"] = json!(Utc::now() + chrono::Duration::days(30));
        }
        body
    }
}

mod connection;

fn query() -> List {
    serde_json::from_value(json!({"workspace":WS})).unwrap()
}

#[tokio::test]
async fn only_first_party_people_reach_cma_with_the_flag_claim_and_live_membership() {
    let t = Test::new(true, true).await;
    for kind in [
        AuthMethod::ApiKey,
        AuthMethod::Delegated,
        AuthMethod::Relay,
        AuthMethod::ServiceAccount,
        AuthMethod::AccessToken,
    ] {
        let mut a = t.auth.clone();
        a.auth_method = kind;
        if !matches!(a.auth_method, AuthMethod::AccessToken) {
            assert_eq!(list(&t.state, &a, query()).await, Err(Error::Refused));
        }
        a.api_key_id = Some("chat".into());
        assert_eq!(list(&t.state, &a, query()).await, Err(Error::Refused));
        a.api_key_purpose = crate::models::api_key::ApiKeyPurpose::ScheduledInvocation;
        assert_eq!(list(&t.state, &a, query()).await, Err(Error::Refused));
        a.api_key_id = None;
        a.session_id = None;
        assert_eq!(list(&t.state, &a, query()).await, Err(Error::Refused));
    }
    t.enable(false).await;
    assert_eq!(t.read().await, Err(Error::Missing));
    assert_eq!(t.stub.lock().unwrap().calls, 0);
    let unavailable = Test::new(false, true).await;
    assert!(matches!(
        unavailable.read().await,
        Err(Error::Reason(_, "cma_not_available"))
    ));
    assert_eq!(unavailable.stub.lock().unwrap().calls, 0);
    let left = Test::new(true, false).await;
    assert_eq!(left.read().await, Err(Error::Refused));
    assert_eq!(left.stub.lock().unwrap().calls, 0);
}

#[tokio::test]
async fn owner_session_required_and_missing_routes_are_not_a_link() {
    let t = Test::new(true, true).await;
    for case in ["guild-share-list-binding-key", "guild-share-read-absent"] {
        t.stub.lock().unwrap().blocked = Some(case);
        assert!(matches!(
            t.read().await,
            Err(Error::Reason(_, "cma_not_available"))
        ));
    }
    t.stub.lock().unwrap().blocked = Some("guild-share-list-unavailable");
    assert_eq!(t.read().await, Err(Error::Unavailable));
}

#[tokio::test]
async fn compact_inventory_and_lost_create_read_the_exact_agent_and_mapping() {
    let t = Test::new(true, true).await;
    {
        let mut stub = t.stub.lock().unwrap();
        stub.compact = true;
        stub.lost_mapping = true;
    }
    assert_eq!(t.read().await.unwrap()["preset"], "guarded");
    let result = t.send(t.request("link").await).await.unwrap();
    assert_eq!(result["share"]["share_id"], SHARE);
    assert_eq!(result["grant"]["state"], "active");
    let stub = t.stub.lock().unwrap();
    assert_eq!(stub.grants, 1);
    assert_eq!(stub.cancels, 0);
}

#[tokio::test]
async fn two_confirmations_and_a_lost_reply_create_one_grant() {
    let t = Test::new(true, true).await;
    let request = t.request("link").await;
    t.stub.lock().unwrap().lost = true;
    let (a, b) = tokio::join!(t.send(request.clone()), t.send(request));
    assert!(a.is_ok() || b.is_ok());
    assert_eq!(t.stub.lock().unwrap().grants, 1);
    assert_eq!(t.stub.lock().unwrap().cancels, 0);
    let row = t.read().await.unwrap();
    assert_eq!(row["grant"]["state"], "active");
    assert_eq!(row["registration"]["may_start"]["obstacles"][0], "paused");
    assert_eq!(row["registration"]["name"], "CMA Agent 111111");
    assert_eq!(row["name"], "Writer");
    assert_eq!(row["renewable"], false);
}

#[tokio::test]
async fn deleted_agents_are_left_out_and_the_page_is_filled_from_later_reads() {
    let t = Test::new(true, true).await;
    let ids = |page: &Value| -> Vec<String> {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["agent"].as_str().unwrap().to_owned())
            .collect()
    };
    let page = async |agents: &str, cursor: Option<&str>| {
        {
            let mut stub = t.stub.lock().unwrap();
            stub.agents = Some(agents.to_owned());
            stub.reads.clear();
        }
        let query = json!({"workspace":WS,"cursor":cursor});
        let page = list(&t.state, &t.auth, serde_json::from_value(query).unwrap())
            .await
            .unwrap();
        (page, t.stub.lock().unwrap().reads.clone())
    };

    let (first, reads) = page("xxxxoxxxxxxxooxxxoxxoxxooooo", None).await;
    assert_eq!(
        ids(&first),
        [
            "agt_4", "agt_12", "agt_13", "agt_17", "agt_20", "agt_23", "agt_24", "agt_25"
        ]
    );
    assert_eq!(first["next_cursor"], "26");
    assert_eq!(reads[0], "limit=8");
    assert_eq!(reads[1], "cursor=8&limit=7");
    // The next page starts right after the last agent shown.
    let (second, _) = page("xxxxoxxxxxxxooxxxoxxoxxooooo", Some("26")).await;
    assert_eq!(ids(&second), ["agt_26", "agt_27"]);
    assert!(second["next_cursor"].is_null());

    // A long run of deleted agents ends at the bound and can be read on.
    let many = "x".repeat(81) + "o";
    let (empty, reads) = page(&many, None).await;
    assert!(ids(&empty).is_empty());
    assert_eq!(reads.len(), 10);
    assert_eq!(empty["next_cursor"], "80");
    assert_eq!(ids(&page(&many, Some("80")).await.0), ["agt_81"]);
}

#[tokio::test]
async fn a_deleted_agent_stays_listed_only_while_its_link_stands() {
    let t = Test::new(true, true).await;
    t.stub.lock().unwrap().agents = Some("x".into());
    let set = |state: &str| {
        let mut share = mapping("guild-share-create");
        share["current_agent_id"] = json!("agt_0");
        share["agent_lineage"] = json!(["agt_0"]);
        share["state"] = json!(state);
        t.stub.lock().unwrap().share = Some(share);
    };
    for state in ["active", "future"] {
        set(state);
        let row = t.read().await.unwrap();
        assert_eq!(row["agent"], "agt_0");
        assert_eq!(row["deleted"], true);
        assert_eq!(row["renewable"], false);
    }
    for state in ["cancelled", "closed"] {
        set(state);
        assert!(t.read().await.unwrap().is_null());
    }
    t.stub.lock().unwrap().share = None;
    assert!(t.read().await.unwrap().is_null());
}

#[tokio::test]
async fn replaced_agent_is_not_a_fresh_link_or_a_way_to_change_its_successor() {
    let t = Test::new(true, true).await;
    let stale = t.request("link").await;
    let mut other = mapping("guild-share-create");
    other["current_agent_id"] = json!("agt_two");
    other["agent_lineage"] = json!(["agt_one", "agt_two"]);
    t.stub.lock().unwrap().share = Some(other);
    let old = t.read().await.unwrap();
    assert_eq!(old["replaced"], true);
    assert!(old["share"].is_null());
    assert!(matches!(
        t.send(stale).await,
        Err(Error::Reason(_, "cma_replaced"))
    ));
    assert_eq!(t.stub.lock().unwrap().grants, 0);
}

#[tokio::test]
async fn registration_read_failure_is_not_a_pending_cma_link() {
    let t = Test::new(true, true).await;
    t.send(t.request("link").await).await.unwrap();
    let _guard = Mock::given(path(format!("/v1/workspaces/{WS}/agents")))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(1)
        .mount_as_scoped(&t._ws)
        .await;
    assert_eq!(t.read().await, Err(Error::Unavailable));
}

#[tokio::test]
async fn registration_requires_one_matching_share_and_person() {
    let t = Test::new(true, true).await;
    t.send(t.request("link").await).await.unwrap();
    let record = json!({"external_id":SHARE, "owner":{"type":"member","id":MEMBER},"access":"owner",
        "state":"active","enabled":true,"name":"Writer",
        "may_start":{"allowed":true,"obstacles":[]}});
    let mut foreign = record.clone();
    foreign["owner"]["id"] = json!("mem_00000000000000000000000001");
    let mut unrelated = record.clone();
    unrelated["external_id"] = json!("different");
    let mut wider = record.clone();
    wider["access"] = json!("workspace");
    let mut organization = record.clone();
    organization["owner"] = json!({"type":"workspace"});
    for rows in [
        json!([foreign, unrelated]),
        json!([record, record]),
        json!([wider]),
        json!([wider, record]),
        json!([organization]),
    ] {
        let _guard = Mock::given(path(format!("/v1/workspaces/{WS}/agents")))
            .and(wiremock::matchers::query_param("may_start_for", "new"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":rows})))
            .with_priority(1)
            .mount_as_scoped(&t._ws)
            .await;
        assert!(t.read().await.unwrap()["registration"].is_null());
    }
}

#[tokio::test]
async fn unavailable_grant_keeps_the_new_link_for_read_back() {
    let t = Test::new(true, true).await;
    t.stub.lock().unwrap().failure = Some("guild-launch-grant-give-limits-unconfigured");
    assert_eq!(
        t.send(t.request("link").await).await,
        Err(Error::Unavailable)
    );
    let row = t.read().await.unwrap();
    assert_eq!(row["share"]["state"], "active");
    assert!(row["grant"].is_null());
    assert_eq!(t.stub.lock().unwrap().cancels, 0);
}

#[tokio::test]
async fn stale_mapping_and_refused_grant_leave_older_links_alone() {
    let t = Test::new(true, true).await;
    t.stub.lock().unwrap().refuse_grant = true;
    assert_eq!(t.send(t.request("link").await).await, Err(REFUSED));
    assert_eq!(t.stub.lock().unwrap().cancels, 1);
    t.stub.lock().unwrap().share = Some(mapping("guild-share-read"));
    assert_eq!(t.send(t.request("link").await).await, Err(REFUSED));
    assert_eq!(t.stub.lock().unwrap().cancels, 1);
    t.stub.lock().unwrap().refuse_grant = false;
    for (case, error) in [
        (
            "guild-launch-grant-give-limits-unconfigured",
            Error::Unavailable,
        ),
        ("guild-launch-grant-give-stale-version", Error::Changed),
    ] {
        t.stub.lock().unwrap().failure = Some(case);
        assert_eq!(t.send(t.request("link").await).await, Err(error));
        assert_eq!(t.stub.lock().unwrap().cancels, 1);
    }
    let stale = t.request("link").await;
    t.stub.lock().unwrap().share = Some(mapping("guild-share-restore"));
    assert_eq!(t.send(stale).await, Err(Error::Changed));
    assert_eq!(t.stub.lock().unwrap().grants, 0);
}

#[tokio::test]
async fn refused_renewal_leaves_a_previously_cancelled_share_cancelled() {
    let t = Test::new(true, true).await;
    t.send(t.request("link").await).await.unwrap();
    t.send(t.request("unlink").await).await.unwrap();
    {
        let mut stub = t.stub.lock().unwrap();
        stub.grant.as_mut().unwrap()["end"]["phase"] = json!("done");
        stub.refuse_grant = true;
    }
    assert_eq!(t.send(t.request("renew").await).await, Err(REFUSED));
    let row = t.read().await.unwrap();
    assert_eq!(row["share"]["state"], "cancelled");
    assert_eq!(row["grant"]["end"]["phase"], "done");
    assert_eq!(t.stub.lock().unwrap().grants, 1);
}

#[tokio::test]
async fn future_cma_values_keep_the_inventory_readable_without_granting_or_renewing() {
    let t = Test::new(true, true).await;
    t.send(t.request("link").await).await.unwrap();
    let share = t.stub.lock().unwrap().share.clone().unwrap();
    let active = t.stub.lock().unwrap().grant.clone().unwrap();
    for field in [
        "share",
        "state",
        "access",
        "ended_access",
        "phase",
        "no_grant",
    ] {
        let mut mapping = share.clone();
        let mut grant = active.clone();
        match field {
            "share" | "no_grant" => mapping["state"] = json!("future"),
            "phase" | "ended_access" => {
                grant["state"] = json!("ended");
                grant["end"] = json!({"reason":"expired","phase":"done"});
                if field == "phase" {
                    grant["end"]["phase"] = json!("future");
                } else {
                    grant["access"] = json!("future");
                }
            }
            _ => grant[field] = json!("future"),
        }
        {
            let mut stub = t.stub.lock().unwrap();
            stub.share = Some(mapping);
            stub.grant = (field != "no_grant").then_some(grant);
        }
        let item = t.read().await.unwrap();
        assert_eq!(item["renewable"], false, "{field}");
        if matches!(field, "share" | "access") {
            assert_eq!(item["grant"]["state"], "active");
        }
        for action in ["link", "renew"] {
            assert_eq!(
                t.send(t.request(action).await).await,
                Err(Error::Changed),
                "{field}"
            );
        }
        if field == "access" || field == "share" {
            let stopped = t.send(t.request("stop").await).await.unwrap();
            assert_eq!(stopped["grant"]["state"], "ended");
        } else if field == "state" {
            assert_eq!(t.send(t.request("stop").await).await, Err(Error::Changed));
        }
        let unlinked = t.send(t.request("unlink").await).await;
        if matches!(field, "share" | "no_grant") {
            assert_eq!(unlinked, Err(Error::Changed));
        } else {
            assert_eq!(unlinked.unwrap()["share"]["state"], "cancelled", "{field}");
        }
    }
    assert_eq!(t.grants(), 1);
}

#[tokio::test]
async fn an_unknown_reason_allows_renewal_only_after_stopping_finishes() {
    let t = Test::new(true, true).await;
    t.send(t.request("link").await).await.unwrap();
    t.send(t.request("stop").await).await.unwrap();
    t.stub.lock().unwrap().grant.as_mut().unwrap()["end"]["reason"] = json!("future");
    assert_eq!(t.send(t.request("renew").await).await, Err(Error::Changed));
    t.stopped();
    let item = t.read().await.unwrap();
    assert_eq!(item["grant"]["end"]["reason"], "unknown");
    assert_eq!(item["renewable"], true);
    assert_eq!(
        t.send(t.request("renew").await).await.unwrap()["grant"]["state"],
        "active"
    );
    assert_eq!(t.grants(), 2);
}

#[tokio::test]
async fn a_grant_ends_on_a_whole_second() {
    let t = Test::new(true, true).await;
    let mut body = t.request("link").await;
    let end = Utc::now().trunc_subsecs(0) + chrono::Duration::days(7);
    // The page sends milliseconds.
    body["expires_at"] = json!(end + chrono::Duration::milliseconds(987));
    let granted = t.send(body).await.unwrap();
    assert_eq!(granted["grant"]["expires_at"], json!(end));
    assert_eq!(t.stub.lock().unwrap().grants, 1);
}

#[tokio::test]
async fn exact_preset_expiry_and_live_ended_reasons() {
    let t = Test::new(true, true).await;
    let mut body = t.request("link").await;
    body["preset"] = json!("autonomous");
    assert_eq!(t.send(body.clone()).await, Err(Error::Changed));
    body["preset"] = json!("guarded");
    body["expires_at"] = json!(Utc::now() + chrono::Duration::days(31));
    assert_eq!(t.send(body).await, Err(Error::Invalid));
    let granted = t.send(t.request("link").await).await.unwrap();
    assert_eq!(granted["grant"]["state"], "active");
    assert_eq!(t.send(t.request("renew").await).await, Err(Error::Changed));
    let stopped = t.send(t.request("stop").await).await.unwrap();
    assert_eq!(stopped["grant"]["end"]["phase"], "stopping");
    assert_eq!(t.send(t.request("renew").await).await, Err(Error::Changed));
    for reason in [
        "expired",
        "exhausted",
        "revoked",
        "share_changed",
        "removed_from_workspace",
    ] {
        t.stub.lock().unwrap().grant.as_mut().unwrap()["end"] =
            json!({"phase":"done","reason":reason});
        let row = t.read().await.unwrap();
        assert_eq!(row["grant"]["end"]["reason"], reason);
        assert_eq!(row["renewable"], true);
    }
    assert!(t.send(t.request("renew").await).await.is_ok());
    assert_eq!(t.stub.lock().unwrap().grants, 2);
}

#[tokio::test]
async fn unlink_in_flight_remains_available_with_the_feature_off() {
    let t = Test::new(true, true).await;
    t.send(t.request("link").await).await.unwrap();
    let unlink = t.request("unlink").await;
    t.enable(false).await;
    let value = t.send(unlink).await.unwrap();
    assert_eq!(value["share"]["state"], "cancelled");
    assert_eq!(value["grant"]["end"]["phase"], "stopping");
    t.enable(true).await;
    t.stopped();
    let restored = t.send(t.request("renew").await).await.unwrap();
    assert_eq!(restored["share"]["mapping_version"], 3);
}

#[tokio::test]
async fn renewal_replaces_the_id_hint_and_end_uses_a_newer_external_grant() {
    use crate::models::workspace_cma_link::{COLLECTION_NAME, Receipt};
    let t = Test::new(true, true).await;
    let rows = t.state.db.collection::<Receipt>(COLLECTION_NAME);
    let first = t.send(t.request("link").await).await.unwrap();
    let hint = rows
        .find_one(mongodb::bson::doc! {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hint.grant_id, first["grant"]["grant_id"]);
    assert_eq!(hint.share_id, SHARE);
    assert!(hint.source_id.is_none());
    t.send(t.request("stop").await).await.unwrap();
    t.stub.lock().unwrap().grant.as_mut().unwrap()["end"]["phase"] = json!("done");
    let renewed = t.send(t.request("renew").await).await.unwrap();
    let newer = rows
        .find_one(mongodb::bson::doc! {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(newer.id, hint.id);
    assert_ne!(newer.grant_id, hint.grant_id);
    assert_eq!(newer.grant_id, renewed["grant"]["grant_id"]);
    assert_eq!(
        rows.count_documents(mongodb::bson::doc! {}).await.unwrap(),
        1
    );
    t.stub.lock().unwrap().grant.as_mut().unwrap()["grant_id"] = json!("ggr_external");
    let stopped = t.send(t.request("stop").await).await.unwrap();
    assert_eq!(stopped["grant"]["grant_id"], "ggr_external");
}
