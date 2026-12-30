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
            "subject":owner,"person_present":false,"memberships":rows
        })))
        .mount(server)
        .await;
}

async fn panel_turn(
    state: &AppState,
    calls: &Captures,
    id: &mut Option<String>,
    hint: &str,
) -> String {
    let mut req = turn_request(id.as_deref());
    req.headers_mut().insert(
        "x-nyxid-chat-capabilities",
        format!("nyxbot-handoff-v1, timezone=UTC{hint}")
            .parse()
            .unwrap(),
    );
    let count = calls.lock().await.len();
    let response = turns(State(state.clone()), test_auth_user(OWNER), req)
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
