use super::*;
use crate::handlers::llm_gateway::{gateway_request, llm_proxy_request};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any as any_request};

const STREAM: &str = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5}}\n\ndata: [DONE]\n\n";

async fn serve(f: &Fixture) -> (String, tokio::task::JoinHandle<()>) {
    let state = f.state.clone();
    let mut auth = test_auth_user(&f.owner);
    auth.scope = "proxy:*".into();
    let app = Router::new().route(
        "/api/v1/llm/{slug}/v1/{*path}",
        axum::routing::post(move |Path((slug,path)): Path<(String,String)>, mut request: Request<Body>| async move {
            if slug == "gateway" {
                request.extensions_mut().insert(BillingRoutePolicy::Metered(BillingIngress::LlmGateway));
                gateway_request(State(state), auth, Path(path), request).await
            } else {
                request.extensions_mut().insert(BillingRoutePolicy::Metered(BillingIngress::LlmProvider));
                Box::pin(llm_proxy_request(State(state), auth, Path((slug,path)), request)).await
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1/llm", listener.local_addr().unwrap());
    (
        url,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}

#[tokio::test]
async fn both_entries_preserve_their_own_stream_bytes_and_meter_once() {
    let upstream = MockServer::start().await;
    Mock::given(any_request())
        .respond_with(ResponseTemplate::new(200).set_body_raw(STREAM, "text/event-stream"))
        .mount(&upstream)
        .await;
    let f = provider_fixture("openai", Some(upstream.uri())).await;
    let (base, server) = serve(&f).await;
    let client = reqwest::Client::new();
    let mut sent = 0;
    for flag in [None, Some(false), Some(true)] {
        let options = flag
            .map(|v| format!(r#", "stream_options":{{"include_usage":{v}}}"#))
            .unwrap_or_default();
        let input = format!(
            r#"{{ "stream":true, "model":"gpt-4o", "messages":[{{"role":"user","content":"probe"}}]{options} }}"#
        );
        for entry in ["gateway", "openai"] {
            let response = client
                .post(format!("{base}/{entry}/v1/chat/completions?trace=1"))
                .header("content-type", "application/json")
                .body(input.clone())
                .send()
                .await
                .unwrap();
            let status = response.status();
            let output = response.text().await.unwrap();
            assert_eq!(status, StatusCode::OK, "{output}");
            assert_eq!(output, STREAM);
            sent += 1;
            let requests = upstream.received_requests().await.unwrap();
            assert_eq!(requests.len(), sent);
            let request = requests.last().unwrap();
            assert_eq!(request.url.path(), "/chat/completions");
            assert_eq!(request.url.query(), Some("trace=1"));
            assert_eq!(request.headers["accept-encoding"], "identity");
            let expected = if entry == "openai" && flag != Some(true) {
                let mut json: serde_json::Value = serde_json::from_str(&input).unwrap();
                json["stream_options"]["include_usage"] = true.into();
                serde_json::to_vec(&json).unwrap()
            } else {
                input.as_bytes().to_vec()
            };
            assert_eq!(request.body, expected);
        }
    }
    let audits = f
        .state
        .db
        .collection::<mongodb::bson::Document>(crate::models::audit_log::COLLECTION_NAME);
    let filter =
        doc! {"event_type":"llm_usage_reported","user_id":&f.owner,"event_data.total_tokens":5};
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while audits.count_documents(filter.clone()).await.unwrap() < 6 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(audits.count_documents(filter).await.unwrap(), 6);
    server.abort();
}

#[tokio::test]
async fn anthropic_gateway_translates_once_and_preserves_rejection() {
    let upstream = MockServer::start().await;
    let f = provider_fixture("anthropic", Some(upstream.uri())).await;
    let (base, server) = serve(&f).await;
    let client = reqwest::Client::new();
    for status in [200, 429] {
        upstream.reset().await;
        let reply = if status == 200 {
            serde_json::json!({"id":"fixture","model":"claude-3-opus","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":2,"output_tokens":3}})
        } else {
            serde_json::json!({"error":{"message":"busy"}})
        };
        Mock::given(any_request())
            .respond_with(ResponseTemplate::new(status).set_body_json(reply))
            .mount(&upstream)
            .await;
        let response = client.post(format!("{base}/gateway/v1/chat/completions"))
            .header("anthropic-version","caller")
            .json(&serde_json::json!({"model":"claude-3-opus","messages":[{"role":"system","content":"rule"},{"role":"user","content":"probe"}]}))
            .send().await.unwrap();
        let actual = response.status();
        let result: serde_json::Value = response.json().await.unwrap();
        assert_eq!(actual.as_u16(), status, "{result}");
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.url.path(), "/messages");
        assert_eq!(
            request.headers.get_all("anthropic-version").iter().count(),
            1
        );
        assert_eq!(request.headers["anthropic-version"], "2023-06-01");
        assert_eq!(
            request.body,
            serde_json::to_vec(&serde_json::json!({
                "model":"claude-3-opus","messages":[{"role":"user","content":"probe"}],
                "system":"rule","max_tokens":4096
            }))
            .unwrap()
        );
        if status == 200 {
            assert_eq!(result["choices"][0]["message"]["content"], "ok");
            assert_eq!(result["usage"]["total_tokens"], 5);
        } else {
            assert_eq!(result["error"]["code"], 429);
            assert_eq!(result["error"]["message"], "busy");
        }
    }
    server.abort();
}
