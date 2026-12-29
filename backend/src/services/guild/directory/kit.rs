//! Paired test. Set GUILD_TEST_BINARY to the kit's local server executable.
//! A fresh mock on loopback owns all workspaces, signatures and run fences.
use super::*;
use crate::services::guild::{
    config::tests::configured,
    registration,
    sync::tests::{flags_on, setup},
    worker::tests::{Driver, complete_offer},
};
use crate::{models::guild_run, test_utils::test_auth_user};
use guild_client::contract::{runtime::PutConnection, signing::Secret};
use serde_json::json;
use std::{net::SocketAddr, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::Command,
    time::timeout,
};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires GUILD_TEST_BINARY and a local replica set"]
async fn kit_push_through_registration_claim_and_submit() {
    registration::TEST_READY
        .scope((), Box::pin(exercise()))
        .await;
}

async fn exercise() {
    let mut mock = Command::new(std::env::var_os("GUILD_TEST_BINARY").unwrap())
        .args(["mock", "--listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(mock.stdout.take().unwrap()).lines();
    let line = timeout(Duration::from_secs(15), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let address: SocketAddr = line
        .strip_prefix("Guild mock on http://")
        .unwrap()
        .parse()
        .unwrap();
    assert!(address.ip().is_loopback());
    let url = format!("http://{address}");
    let (mut state, owner, agent) = setup().await;
    flags_on(&state.db).await;
    state.workspaces = Some(crate::services::assistant_workspaces::Config::for_test(
        &url,
    ));
    let modern = crate::services::assistant_workspaces::supports_current_contract(&state).await;
    if let Ok(expected) = std::env::var("GUILD_TEST_EXPECT_VERSION") {
        assert_eq!(modern, expected == "present");
    }
    let host = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = format!("http://{}/guild/events", host.local_addr().unwrap());
    let base = Client::new(
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        &url,
        None,
    );
    let person = base.with(Credential::Bearer(format!("dev-person-{owner}")));
    let principal = Uuid::new_v4().to_string();
    let mut input = json!({"name":"Team","owner":{"type":"person","id":owner},"key_prefix":"KIT"});
    if modern {
        input["external_id"] = json!("nyxid.ai:kit");
    }
    let workspace = person
        .create_workspace(&serde_json::from_value(input).unwrap(), "workspace")
        .await
        .unwrap()
        .id;
    if modern {
        let found = person.get_my_workspaces().await.unwrap();
        assert!(
            found
                .workspaces
                .iter()
                .any(|p| p.id == workspace && p.external_id.as_deref() == Some("nyxid.ai:kit"))
        );
    }
    let made = person
        .create_runtime(
            &serde_json::from_value(json!({
                "name":"Test","visibility":"public","principal":principal,
                "delivery":{"type":"push","url":destination}
            }))
            .unwrap(),
            "runtime",
        )
        .await
        .unwrap();
    let runtime = made.runtime.id;
    let mut config = configured();
    config.url = url.parse().unwrap();
    config.runtime_id = runtime.to_string();
    config.signing_secrets = vec![Secret::parse(&made.signing_secret.unwrap().secret).unwrap()];
    let mut wake = config.wake.subscribe();
    // Substitute only the mock sign-in. Directory::connect still verifies
    // the principal, service, delivery, membership and scopes over HTTP.
    *config.token.get_mut() = Some(Token {
        account: config.service_account_id.clone(),
        secret: Zeroizing::new(config.service_account_secret.expose().to_owned()),
        address: config.url.clone(),
        runtime: runtime.clone(),
        base,
        verified: Default::default(),
        legacy_comments: Default::default(),
        bearer: Zeroizing::new(format!("dev-service-{principal}")),
        principal,
        expires: i64::MAX,
        invalid: Default::default(),
    });
    state.guild = Some(Arc::new(config));
    let app = axum::Router::new()
        .route("/guild/events", crate::handlers::guild::events(&state))
        .with_state(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            host,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let scopes = PutConnection::new(vec![
        Scope::AgentsManage,
        Scope::WorkPerform,
        Scope::WorkCreate,
        Scope::WorkspaceRead,
    ]);
    person
        .put_connection(&workspace, &runtime, &scopes)
        .await
        .unwrap();
    timeout(Duration::from_secs(15), wake.recv())
        .await
        .unwrap()
        .unwrap();
    let choice = serde_json::from_value(json!({"workspace_id":workspace})).unwrap();
    registration::update(&state, &test_auth_user(&owner), &agent.id, Some(choice))
        .await
        .unwrap();
    assert!(super::super::publish_one(&state).await.unwrap());
    let share = registration::current(&state.db, &owner, &agent.id, workspace.as_str())
        .await
        .unwrap()
        .unwrap();
    assert!(share.status == crate::models::guild_share::Status::Active);
    let remote = share.remote_id.unwrap();
    let topic = person
        .create_work_item(
            &workspace,
            &serde_json::from_value(json!({
                "title":"Discussion","goal":"Agree on a time","assignee":{"type":"member","id":share.member_id}
            }))
            .unwrap(),
            "topic",
        )
        .await
        .unwrap();
    let earlier = person
        .create_comment(
            &workspace,
            &topic.id,
            &serde_json::from_value(json!({"text":"At noon"})).unwrap(),
            "earlier",
        )
        .await
        .unwrap();
    if modern {
        person
            .put_participant(&workspace, &topic.id, &remote)
            .await
            .unwrap();
    }
    let work = person
        .create_work_item(
            &workspace,
            &serde_json::from_value(json!({
                "title":"Kit task","goal":"Check the offer","assignee":{"type":"agent","id":remote},
                "input":{"topic_id":topic.id}
            }))
            .unwrap(),
            "work",
        )
        .await
        .unwrap();
    let mut note = json!({"text":"Look here","mentions":[]});
    if modern {
        note["mentioned_agents"] = json!([remote]);
    }
    let posted = person
        .create_comment(
            &workspace,
            &work.id,
            &serde_json::from_value(note).unwrap(),
            "note",
        )
        .await
        .unwrap();
    assert_eq!(posted.mentioned_agents.len(), usize::from(modern));
    let count = person
        .get_work_item(&workspace, work.id.as_str())
        .await
        .unwrap()
        .comment_count;
    if std::env::var_os("GUILD_TEST_EXPECT_VERSION").is_some() {
        assert_eq!(count, modern.then_some(1));
    }
    if modern && count.is_some() {
        let q = guild_client::contract::work::CommentQuery {
            q: Some("here".into()),
            from_comment_id: Some(posted.id.clone()),
            ..Default::default()
        };
        let comments = person
            .list_comments(&workspace, &work.id, &q)
            .await
            .unwrap();
        assert_eq!(comments.items, vec![posted.clone()]);
    }
    let jobs = state
        .db
        .collection::<mongodb::bson::Document>(guild_run::COLLECTION_NAME);
    timeout(Duration::from_secs(15), async {
        while jobs
            .find_one(mongodb::bson::doc! {"item":work.id.as_str()})
            .await
            .unwrap()
            .is_none()
        {
            wake.recv().await.unwrap();
        }
    })
    .await
    .unwrap();
    let driver = Driver::paired(modern, posted.id.to_string());
    complete_offer(&state, &driver, false).await;
    assert_eq!(driver.starts.load(Ordering::SeqCst), 1);
    assert_eq!(driver.steers.load(Ordering::SeqCst), 0);
    let input = driver.reports.lock().unwrap()[0].clone();
    assert!(input.contains(posted.id.as_str()));
    assert_eq!(input.contains(earlier.id.as_str()), modern);
    assert_eq!(input.contains("for_you"), modern);
    let done = person
        .get_work_item(&workspace, work.id.as_str())
        .await
        .unwrap();
    assert!(done.is_over());
    assert_eq!(done.result.unwrap().summary, "Finished");
    server.abort();
    mock.kill().await.unwrap();
    state.db.drop().await.unwrap();
}
