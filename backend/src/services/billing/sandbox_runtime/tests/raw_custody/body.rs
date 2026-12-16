use super::*;

pub(super) async fn assert_bodyless_requests_refuse_payloads(
    router: &Router,
    bearer: &str,
    receipt_path: &str,
    stream: &str,
) {
    for (method, path) in [
        ("OPTIONS", "/usage-events".to_owned()),
        ("GET", receipt_path.to_owned()),
        ("GET", format!("/usage-cursors/{stream}")),
        ("GET", format!("/usage-completeness/{stream}")),
    ] {
        for body in [
            Body::from("x"),
            Body::from_stream(futures::stream::iter([Ok::<_, std::convert::Infallible>(
                axum::body::Bytes::from_static(b"x"),
            )])),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(format!("/api/v1/billing/sandboxes{path}"))
                .header(http_header::AUTHORIZATION, format!("Bearer {}", bearer))
                .body(body)
                .unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "{method} {path}"
            );
            assert_eq!(
                response.headers()[http_header::CACHE_CONTROL],
                "private, no-store"
            );
            let bytes = to_bytes(response.into_body(), 128).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"error":"invalid_request"})
            );
        }
    }
}
