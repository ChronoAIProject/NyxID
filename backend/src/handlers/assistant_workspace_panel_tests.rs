use super::*;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

const FIRST: &str = "wsp_00000000000000000000000001";
const SECOND: &str = "wsp_00000000000000000000000002";
const ITEM: &str = "wrk_00000000000000000000000001";

async fn panel_service(state: &mut AppState, owner: &str) -> MockServer {
    use crate::services::{assistant_workspaces, feature_flag_service as flags};
    let server = MockServer::start().await;
    state.workspaces = Some(assistant_workspaces::Config::for_test(&server.uri()));
    flags::set_platform_override(
        &state.db,
        flags::WORKSPACES_FLAG_KEY,
        &flags::FlagTarget::User(owner.into()),
        true,
        owner,
    )
    .await
    .unwrap();
    server
}

async fn memberships(server: &MockServer, owner: &str, ids: &[&str]) {
    let rows: Vec<_> = ids
        .iter()
        .map(|id| {
            json!({
                "workspace_id":id,"workspace_name":"Orchard Desk","role":"member",
                "member_id":id.replace("wsp_", "mem_")
            })
        })
        .collect();
    Mock::given(path("/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "subject":owner,"person_present":true,"memberships":rows
        })))
        .mount(server)
        .await;
}

async fn browser(state: &AppState, owner: &str) -> AuthUser {
    let mut auth = test_auth_user(owner);
    let session = crate::services::token_service::create_session(&state.db, owner, None, None)
        .await
        .unwrap();
    auth.session_id = Some(session.session_id.parse().unwrap());
    auth
}

async fn panel_turn(
    state: &AppState,
    calls: &Captures,
    id: &mut Option<String>,
    hint: &str,
) -> String {
    let req = browser_turn(id.as_deref(), &format!("UTC{hint}"));
    let count = calls.lock().await.len();
    let response = turns(State(state.clone()), browser(state, OWNER).await, req)
        .await
        .unwrap();
    axum::body::to_bytes(response.into_body(), 100_000)
        .await
        .unwrap();
    *id = Some(settled(state).await.id);
    let calls = calls.lock().await;
    assert_eq!(calls.len(), count + 1);
    let call = &calls[count];
    assert!(!call.headers.contains_key("x-nyxid-chat-capabilities"));
    assert!(
        !call.body["instructions"]
            .to_string()
            .contains("Orchard Desk")
    );
    let input = call.body["input"].as_str().unwrap();
    assert!(input.ends_with("hello"));
    input.to_owned()
}

#[tokio::test]
async fn workspace_panel_resolves_same_name_by_id_and_forgets_it_after_each_turn() {
    let (mut state, calls, upstream) = setup(None, Duration::ZERO).await;
    let server = panel_service(&mut state, OWNER).await;
    memberships(&server, OWNER, &[FIRST, SECOND]).await;
    Mock::given(path(format!("/v1/workspaces/{SECOND}/work-items/{ITEM}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":ITEM,"workspace_id":SECOND,"key":"ST-7","goal":"hidden goal",
            "title":format!("Draft\n\"notes\"\u{2028}{}truncated-suffix", "界".repeat(210))
        })))
        .mount(&server)
        .await;
    let mut id = None;
    let hint = format!(", workspace_id={SECOND}, work_item_id={ITEM}");
    let input = panel_turn(&state, &calls, &mut id, &hint).await;
    let line = input
        .lines()
        .find(|s| s.contains(SECOND))
        .expect("open workspace");
    assert!(line.contains("Orchard Desk") && line.contains("ST-7") && line.contains("Draft"));
    assert!(line.contains(r#"\"notes\""#) && line.contains("untrusted"));
    assert!(input.matches('界').count() <= 200);
    assert!(!input.contains(['\u{2028}', '\u{2029}']));
    assert!(
        !input.contains("truncated-suffix")
            && !input.contains("hidden goal")
            && !input.contains(FIRST)
    );
    let next = panel_turn(&state, &calls, &mut id, &format!(", workspace_id={FIRST}")).await;
    assert!(next.contains(FIRST) && !next.contains(SECOND) && !next.contains("ST-7"));
    let plain = panel_turn(&state, &calls, &mut id, "").await;
    assert!(!plain.contains("Orchard Desk") && !plain.contains(FIRST));
    server.reset().await;
    let unverified = panel_turn(&state, &calls, &mut id, &hint).await;
    assert!(!unverified.contains(SECOND) && !unverified.contains("ST-7"));
    upstream.abort();
}

#[tokio::test]
async fn workspace_panel_ignores_other_workspaces_tasks_and_lost_membership() {
    let (mut state, calls, upstream) = setup(None, Duration::ZERO).await;
    let server = panel_service(&mut state, OWNER).await;
    memberships(&server, OWNER, &[FIRST]).await;
    Mock::given(path(format!("/v1/workspaces/{FIRST}/work-items/{ITEM}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":ITEM,"workspace_id":SECOND,"key":"ST-9","title":"Other task"
        })))
        .mount(&server)
        .await;
    let mut id = None;
    let hint = format!(", workspace_id={FIRST}, work_item_id={ITEM}");
    let input = panel_turn(&state, &calls, &mut id, &hint).await;
    assert!(input.contains(FIRST) && input.contains("Orchard Desk"));
    assert!(!input.contains("Other task") && !input.contains("ST-9"));
    server.reset().await;
    memberships(&server, OWNER, &[SECOND]).await;
    let after_leave = panel_turn(&state, &calls, &mut id, &hint).await;
    assert!(!after_leave.contains(FIRST) && !after_leave.contains("Orchard Desk"));
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.url.path() == "/v1/me")
    );
    upstream.abort();
}

#[tokio::test]
async fn workspace_panel_only_reaches_the_private_first_party_turn() {
    use crate::services::{
        assistant_authority_tests::direct_fixture, assistant_nyxagent_runtime::turn_notes,
    };

    let mut fixture = direct_fixture("workspace_panel").await;
    let server = panel_service(&mut fixture.state, &fixture.owner).await;
    memberships(&server, &fixture.owner, &[FIRST]).await;
    fixture.row.active_turn.as_mut().unwrap().first_party_owner = true;
    let auth = browser(&fixture.state, &fixture.owner).await;
    let selection = panel::Selection::new(&auth, &fixture.row, FIRST, None).unwrap();
    let notes = async |row: &AssistantConversation| {
        panel::CURRENT
            .scope(
                selection.clone(),
                turn_notes(&fixture.state, row, None, None),
            )
            .await
    };
    assert!(notes(&fixture.row).await.contains(FIRST));
    assert!(
        !turn_notes(&fixture.state, &fixture.row, None, None)
            .await
            .contains(FIRST)
    );
    server.reset().await;
    memberships(&server, &fixture.owner, &[FIRST]).await;
    let changes: [fn(&mut AssistantConversation); 8] = [
        |row| row.guest_turn = true,
        |row| row.guild_run_id = Some("run".into()),
        |row| row.shared_agent_thread = true,
        |row| row.automation_thread = true,
        |row| row.group_id = Some("group".into()),
        |row| row.active_turn.as_mut().unwrap().origin = TurnOrigin::Channel,
        |row| row.active_turn.as_mut().unwrap().first_party_owner = false,
        |row| row.active_turn.as_mut().unwrap().turn_id = "later".into(),
    ];
    for change in changes {
        let mut row = fixture.row.clone();
        change(&mut row);
        assert!(!notes(&row).await.contains(FIRST));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}
