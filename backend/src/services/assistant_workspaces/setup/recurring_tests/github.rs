use super::*;
use crate::services::{
    assistant_authority_tests::{Fixture, connected},
    credential_record_service::fixtures,
    mcp_service::github::job_log::MOCK_ORIGINS,
};

fn issues() -> Value {
    json!({"action":"create","title":"Check website","goal":"Fix the issue.",
        "assignee":DEPT,"expected_lead":LEAD,"github":{"repository":"octo/site","label":"agent",
        "authors":["owner","member","collaborator"],"others":"list"}})
}

async fn connection(f: &Fixture, server: &MockServer) -> String {
    let db = &f.state.db;
    let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
    catalog.id = Uuid::new_v4().to_string();
    catalog.created_by = "system".into();
    catalog.slug = "api-github-pat".into();
    catalog.base_url = server.uri();
    db.collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    let id = connected(db, &f.owner, "personal", &server.uri()).await;
    let key = Uuid::new_v4().to_string();
    let bytes = fixtures::key(&key, &f.owner, "credential_encrypted", b"personal-token").await;
    let encrypted = bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes,
    };
    let record = doc! {
        "_id": &key, "user_id": &f.owner, "label": "personal", "credential_type": "api_key",
        "status": "active", "credential_encrypted": encrypted,
        "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now()
    };
    db.collection::<Document>("user_api_keys")
        .insert_one(record)
        .await
        .unwrap();
    let linked = doc! {
        "catalog_service_id": catalog.id, "auth_method": "bearer",
        "auth_key_name": "Authorization", "api_key_id": &key
    };
    db.collection::<Document>("user_services")
        .update_one(doc! {"_id": &id}, doc! {"$set": linked})
        .await
        .unwrap();
    key
}

async fn read(f: &Fixture, p: Person, view: &str) -> Value {
    operations::read(
        &f.state,
        p,
        serde_json::from_value(json!({"workspace":WS,"view":view})).unwrap(),
    )
    .await
    .unwrap()
}

async fn choice(f: &Fixture, p: Person) -> Value {
    let rows = read(f, p, "github_connections").await;
    assert_eq!(rows["items"][0]["name"], "personal");
    rows["items"][0]["connection"].clone()
}

#[derive(Default)]
struct Repo {
    hooks: Vec<Value>,
    posts: usize,
    deletes: usize,
    lose: bool,
    deny: bool,
    deny_list: bool,
    gone: bool,
}

impl Repo {
    fn answer(&mut self, r: &Request, url: &str) -> ResponseTemplate {
        assert!(r.headers["authorization"] == "Bearer personal-token");
        let path = r.url.path().strip_prefix("/repos/octo/site/hooks").unwrap();
        match r.method.as_str() {
            "GET" => {
                assert!(path.is_empty());
                if self.deny_list {
                    return ResponseTemplate::new(403);
                }
                ok(json!(self.hooks))
            }
            "POST" => {
                assert!(path.is_empty());
                let mut hook: Value = r.body_json().unwrap();
                assert_eq!(hook["events"], json!(["issues"]));
                assert_eq!(hook["active"], true);
                assert_eq!(hook["config"]["content_type"], "json");
                assert_eq!(hook["config"]["insecure_ssl"], "0");
                assert_eq!(hook["config"]["url"], url);
                assert!(
                    hook["config"]["secret"]
                        .as_str()
                        .unwrap()
                        .starts_with("whsec_")
                );
                hook["config"].as_object_mut().unwrap().remove("secret");
                self.posts += 1;
                if self.deny {
                    return ResponseTemplate::new(403)
                        .set_body_string("do not forward provider detail");
                }
                hook["id"] = json!(31);
                self.hooks.push(hook);
                ResponseTemplate::new(if self.lose { 502 } else { 201 })
            }
            "DELETE" => {
                assert!(matches!(path, "/31" | "/19"));
                self.deletes += 1;
                self.hooks.retain(|h| format!("/{}", h["id"]) != path);
                ResponseTemplate::new(if self.gone { 404 } else { 204 })
            }
            _ => panic!("Unexpected provider method"),
        }
    }
}

async fn setup() -> (
    Fixture,
    Person,
    MockServer,
    Arc<Mutex<Service>>,
    MockServer,
    Arc<Mutex<Repo>>,
    String,
) {
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = service(&server, p).await;
    remote.lock().unwrap().item = Value::Null;
    let api = MockServer::start().await;
    let key = connection(&f, &api).await;
    let repo = Arc::new(Mutex::new(Repo::default()));
    let shared = repo.clone();
    let url = format!("{}/v1/hooks/{ID}", server.uri());
    Mock::given(any())
        .respond_with(move |r: &Request| shared.lock().unwrap().answer(r, &url))
        .mount(&api)
        .await;
    (f, p, server, remote, api, repo, key)
}

#[tokio::test]
async fn workspace_github_review_is_private_editable_once_and_reports_waiting_work() {
    let (f, p, _server, remote, api, repo, _) = Box::pin(setup()).await;
    let run = async {
        let mut cmd = issues();
        cmd.as_object_mut().unwrap().remove("expected_lead");
        cmd["workspace_id"] = json!(WS);
        let name = "workspace_recurring";
        let proposal = Box::pin(propose(&f.state, &f.chat, name, &cmd))
            .await
            .unwrap();
        assert!(!proposal.to_string().contains("whsec_"));
        let id = proposal["review_url"]
            .as_str()
            .unwrap()
            .split_once("recurring=")
            .unwrap()
            .1;
        let card = page(&f.state, p, WS, Some(id)).await.unwrap();
        assert_eq!(card["change"]["github"]["repository"], "octo/site");
        assert_eq!(card["change"]["target_name"], "Robin");
        assert_eq!(card["change"]["goal"], "Fix the issue.");
        let mut changed = issues();
        changed["github"]["authors"] = json!([]);
        changed["goal"] = json!("Fix the issue and open a pull request.\nDo not merge.");
        let action = json!({"proposal":id,"review":card["review"],"command":changed,"connection":choice(&f,p).await});
        assert_eq!(remote.lock().unwrap().writes, 0);
        assert!(api.received_requests().await.unwrap().is_empty());
        let result = write(&f.state, p, action.clone(), Uuid::new_v4())
            .await
            .unwrap();
        assert!(result["enabled"] == true && !result.to_string().contains("whsec_"));
        assert!(write(&f.state, p, action, Uuid::new_v4()).await.is_err());
        assert_eq!(remote.lock().unwrap().writes, 1);
        assert_eq!(repo.lock().unwrap().posts, 1);
        assert_eq!(remote.lock().unwrap().item["source"]["authors"], json!([]));
        assert_eq!(
            remote.lock().unwrap().item["template"]["goal"],
            "Fix the issue and open a pull request.\nDo not merge."
        );
        let page = read(&f, p, "github_issues").await;
        assert_eq!(page["items"][0]["last"]["issue"], 23);
        let list = Box::pin(propose(
            &f.state,
            &f.chat,
            name,
            &json!({"action":"list","workspace_id":WS}),
        ))
        .await
        .unwrap();
        assert_eq!(list["items"][0]["last"]["outcome"], "waiting");
        for data in [list, page, card] {
            let text = data.to_string();
            assert!(
                !text.contains("whsec_")
                    && !text.contains("personal-token")
                    && !text.contains("issue text stays out")
            );
        }
    };
    MOCK_ORIGINS
        .scope((api.uri(), api.uri()), Box::pin(run))
        .await;
}

#[tokio::test]
async fn workspace_github_lost_answer_second_click_repair_pause_resume_and_gone() {
    let (f, p, _server, remote, api, repo, _) = Box::pin(setup()).await;
    let run = async {
        let selected = choice(&f, p).await;
        let create = json!({"command":issues(),"connection":selected});
        repo.lock().unwrap().lose = true;
        let key = Uuid::new_v4();
        let (one, two) = tokio::join!(
            Box::pin(write(&f.state, p, create.clone(), key)),
            Box::pin(write(&f.state, p, create.clone(), key))
        );
        assert!(one.is_ok() || two.is_ok());
        for error in [one, two].into_iter().filter_map(|r| r.err()) {
            assert_eq!(error, Error::Busy);
        }
        for attempt in [key, Uuid::new_v4()] {
            let answer = write(&f.state, p, create.clone(), attempt).await.unwrap();
            assert_eq!(answer["id"], ID);
        }
        assert_eq!(remote.lock().unwrap().writes, 1);
        assert_eq!(repo.lock().unwrap().posts, 1);
        repo.lock().unwrap().hooks.clear();
        let change = |action: &str, revision: i32| json!({"command":{"action":action,"id":ID,"revision":revision},"connection":selected});
        write(&f.state, p, change("repair", 3), Uuid::new_v4())
            .await
            .unwrap();
        assert_eq!(repo.lock().unwrap().posts, 2);
        repo.lock().unwrap().gone = true;
        let paused = write(&f.state, p, change("pause", 3), Uuid::new_v4())
            .await
            .unwrap();
        assert_eq!(paused["enabled"], false);
        assert!(repo.lock().unwrap().hooks.is_empty());
        let resumed = write(&f.state, p, change("resume", 4), Uuid::new_v4())
            .await
            .unwrap();
        assert_eq!(resumed["enabled"], true);
        assert_eq!(repo.lock().unwrap().posts, 3);
        write(&f.state, p, change("delete", 5), Uuid::new_v4())
            .await
            .unwrap();
        assert!(remote.lock().unwrap().item.is_null());
        assert_eq!(repo.lock().unwrap().deletes, 2);
    };
    MOCK_ORIGINS
        .scope((api.uri(), api.uri()), Box::pin(run))
        .await;
}

#[tokio::test]
async fn workspace_github_permission_fallback_once_no_stored_secret_or_chat_reveal() {
    let (f, p, _server, remote, api, repo, _) = Box::pin(setup()).await;
    let run = async {
        repo.lock().unwrap().deny = true;
        let create = json!({"command":issues(),"connection":choice(&f,p).await});
        let key = Uuid::new_v4();
        let result = write(&f.state, p, create.clone(), key).await.unwrap();
        assert!(
            result["manual"]["secret"]
                .as_str()
                .unwrap()
                .starts_with("whsec_")
        );
        assert!(!result.to_string().contains("provider detail"));
        for attempt in [key, Uuid::new_v4()] {
            assert!(write(&f.state, p, create.clone(), attempt).await.is_err());
        }
        repo.lock().unwrap().deny_list = true;
        assert!(write(&f.state, p, create, Uuid::new_v4()).await.is_err());
        assert_eq!(remote.lock().unwrap().writes, 1);
        repo.lock().unwrap().deny_list = false;
        let receipt = f
            .state
            .db
            .collection::<Document>(crate::models::workspace_github_hook::COLLECTION_NAME)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        assert!(!receipt.to_string().contains("whsec_"));
        assert!(
            !read(&f, p, "github_issues")
                .await
                .to_string()
                .contains("whsec_")
        );
        repo.lock().unwrap().deny = false;
        let action = json!({"command":{"action":"repair","id":ID,"revision":3},"connection":choice(&f,p).await});
        assert!(write(&f.state, p, action, Uuid::new_v4()).await.unwrap()["manual"].is_null());
        assert_eq!(repo.lock().unwrap().hooks.len(), 1);
    };
    MOCK_ORIGINS
        .scope((api.uri(), api.uri()), Box::pin(run))
        .await;
}

#[tokio::test]
async fn workspace_github_denied_listing_can_pause_then_finish_cleanup_with_a_connection() {
    let (f, p, server, remote, api, repo, _) = Box::pin(setup()).await;
    let run = async {
        let selected = choice(&f, p).await;
        let create = json!({"command":issues(), "connection":selected});
        let manual = json!({"command":issues(), "connection":"manual"});
        assert!(matches!(
            write(&f.state, p, manual, Uuid::new_v4()).await,
            Err(Error::Changed)
        ));
        assert_eq!(remote.lock().unwrap().writes, 0);
        repo.lock().unwrap().deny_list = true;
        let result = write(&f.state, p, create, Uuid::new_v4()).await.unwrap();
        let url = format!("{}/v1/hooks/{ID}", server.uri());
        assert_eq!(result["manual"]["url"], url);
        assert!(result["manual"]["secret"].is_string());
        assert_eq!(repo.lock().unwrap().posts, 0);
        repo.lock()
            .unwrap()
            .hooks
            .push(json!({"id":19,"config":{"url":url}}));
        let pause =
            json!({"command":{"action":"pause","id":ID,"revision":3},"connection":selected});
        assert!(matches!(
            write(&f.state, p, pause, Uuid::new_v4()).await,
            Err(Error::Reason(_, "github_webhooks"))
        ));
        assert_eq!(remote.lock().unwrap().item["enabled"], false);
        assert_eq!(repo.lock().unwrap().deletes, 0);
        repo.lock().unwrap().deny_list = false;
        let repair =
            json!({"command":{"action":"repair","id":ID,"revision":4},"connection":selected});
        let done = write(&f.state, p, repair, Uuid::new_v4()).await.unwrap();
        assert_eq!(done["enabled"], false);
        assert!(repo.lock().unwrap().hooks.is_empty());
        assert_eq!(repo.lock().unwrap().deletes, 1);
    };
    MOCK_ORIGINS
        .scope((api.uri(), api.uri()), Box::pin(run))
        .await;
}

#[tokio::test]
async fn workspace_github_recovers_a_lost_trigger_answer_and_cleans_only_the_owned_orphan() {
    let (f, p, server, remote, api, repo, _) = Box::pin(setup()).await;
    let run = async {
        let create = json!({"command":issues(),"connection":choice(&f,p).await});
        let key = Uuid::new_v4();
        remote.lock().unwrap().lose_creation = true;
        assert!(write(&f.state, p, create.clone(), key).await.is_err());
        assert_eq!(repo.lock().unwrap().posts, 0);
        write(&f.state, p, create.clone(), key).await.unwrap();
        assert_eq!(remote.lock().unwrap().writes, 2); // create then recover the lost secret
        assert_eq!(repo.lock().unwrap().posts, 1);
        let receipts = f
            .state
            .db
            .collection::<Document>(crate::models::workspace_github_hook::COLLECTION_NAME);
        let mut receipt = receipts.find_one(doc! {}).await.unwrap().unwrap();
        let missing = "trg_00000000000000000000000002";
        receipt.insert("_id", Uuid::new_v4().to_string());
        receipt.insert("trigger_id", missing);
        receipts.insert_one(receipt).await.unwrap();
        let url = format!("{}/v1/hooks/{missing}", server.uri());
        {
            let mut hooks = repo.lock().unwrap();
            hooks.hooks.push(json!({"id":19,"config":{"url":url}}));
            hooks
                .hooks
                .push(json!({"id":20,"config":{"url":format!("{url}/extra")}}));
        }
        write(&f.state, p, create, Uuid::new_v4()).await.unwrap();
        let repo = repo.lock().unwrap();
        assert_eq!(repo.deletes, 1);
        assert_eq!(repo.posts, 1);
        assert_eq!(repo.hooks.len(), 2);
        assert_eq!(repo.hooks[1]["id"], 20);
    };
    MOCK_ORIGINS
        .scope((api.uri(), api.uri()), Box::pin(run))
        .await;
}

#[tokio::test]
async fn workspace_github_rejects_changed_credential_wrong_owner_flag_and_unsafe_repository() {
    let (f, p, _server, remote, api, _repo, key) = Box::pin(setup()).await;
    MOCK_ORIGINS
        .scope(
            (api.uri(), api.uri()),
            Box::pin(async {
                let mut action = json!({"command":issues(),"connection":choice(&f,p).await});
                for invalid in [
                    "octo/..",
                    "octo/other?",
                    "octo/site/hooks",
                    "https://example.com",
                    "../site",
                    "octo/%2e",
                ] {
                    action["command"]["github"]["repository"] = json!(invalid);
                    assert!(
                        write(&f.state, p, action.clone(), Uuid::new_v4())
                            .await
                            .is_err()
                    );
                }
                action["command"] = issues();
                tests::flag(&f, flags::ASSISTANT_GUILD_FLAG_KEY, false).await;
                assert!(
                    write(&f.state, p, action.clone(), Uuid::new_v4())
                        .await
                        .is_err()
                );
                tests::flag(&f, flags::ASSISTANT_GUILD_FLAG_KEY, true).await;
                let keys = f.state.db.collection::<Document>("user_api_keys");
                keys.update_one(doc! {"_id":&key}, doc! {"$set":{"credential_epoch":2_i64}})
                    .await
                    .unwrap();
                assert!(write(&f.state, p, action, Uuid::new_v4()).await.is_err());
                keys.update_one(doc! {"_id":&key}, doc! {"$set":{"user_id":"someone-else"}})
                    .await
                    .unwrap();
                assert_eq!(read(&f, p, "github_connections").await["items"], json!([]));
                assert_eq!(remote.lock().unwrap().writes, 0);
                assert!(api.received_requests().await.unwrap().is_empty());
            }),
        )
        .await;
}
