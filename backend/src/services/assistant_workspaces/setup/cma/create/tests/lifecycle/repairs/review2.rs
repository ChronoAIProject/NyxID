use super::*;

impl Case {
    async fn submit_existing(&self) -> String {
        let mut body = form();
        body["review"] = self.place().await["choices"][0]["review"].clone();
        self.confirm_and_wait(body).await
    }

    fn assert_no_permission(&self) {
        let remote = self.remote.lock().unwrap();
        assert!(remote.share.is_none());
        assert_eq!(remote.grant_calls, 0);
    }
}

#[tokio::test]
async fn failed_operations_keep_only_a_display_id() {
    for status in [409, 429, 200] {
        for outcome in ["failed", "cancelled"] {
            let t = Box::pin(Case::new()).await;
            let mut body = json!({"id":"job","status":outcome,"agent_id":"writer"});
            if status == 429 {
                body["failure"] = json!({"code":LIMIT});
            }
            let route = if status == 200 {
                "/api/v1/agent-lifecycle/job"
            } else {
                "/api/v1/agents"
            };
            Mock::given(path(route))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .with_priority(1)
                .mount(&t.server)
                .await;
            let id = if status == 200 {
                let id = Box::pin(t.start()).await;
                t.tick(&id).await;
                id
            } else {
                Box::pin(t.submit_existing()).await
            };
            let h = t.rows().find_one(doc! {"_id":&id}).await.unwrap().unwrap();
            let v = progress(&t.state, &h).await.unwrap();
            assert_eq!(v["status"], "failed");
            assert_eq!(v["agent_id"], "writer");
            assert_eq!(v["check_first"], true);
            assert_eq!(v["permission"], "none");
            let (run, c) = parts(&h).unwrap();
            assert!(run.steps[1].result.is_none());
            assert!(c.agent.is_none());
            assert!(c.spent.is_none());
            t.assert_no_permission();
        }
    }
}
