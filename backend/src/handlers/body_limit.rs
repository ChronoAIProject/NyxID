use axum::body::{Body, Bytes};
use axum::http::{Request, header};

use http_body_util::{BodyExt, Limited};

use crate::errors::{AppError, AppResult};
use crate::services::job_health::requests::{CURRENT, LARGE_BODY_BYTES};

/// Bodies of at least this size are logged when they are declared and again
/// once they are read, so a request that exhausts memory can be identified even
/// when the process dies before the request completes and logs its outcome.
pub(crate) const LARGE_BODY_LOG_BYTES: u64 = 1024 * 1024;

/// Authenticated caller recorded on large-body log lines (identifiers only).
#[derive(Clone, Copy)]
pub(crate) struct BodyCaller<'a> {
    pub user_id: uuid::Uuid,
    pub api_key_id: Option<&'a str>,
}

pub(crate) async fn read_request_body(
    request: Request<Body>,
    max_bytes: usize,
    context: &'static str,
) -> AppResult<Bytes> {
    read_request_body_for(request, max_bytes, context, None).await
}

pub(crate) async fn read_request_body_for(
    request: Request<Body>,
    max_bytes: usize,
    context: &'static str,
    caller: Option<BodyCaller<'_>>,
) -> AppResult<Bytes> {
    let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let declared_bytes = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if declared_bytes.is_some_and(|declared_bytes| declared_bytes > max_bytes_u64) {
        return Err(AppError::RequestBodyTooLarge {
            max_bytes,
            context: context.to_string(),
        });
    }
    if let Some(declared_bytes) = declared_bytes.filter(|bytes| *bytes >= LARGE_BODY_LOG_BYTES) {
        tracing::info!(
            target: "nyxid::large_request",
            declared_bytes,
            context,
            rss_mib = resident_mib(),
            user_id = caller.map(|caller| tracing::field::display(caller.user_id)),
            api_key_id = caller.and_then(|caller| caller.api_key_id),
            "Large request body started"
        );
    }

    read_body_for(request.into_body(), max_bytes, context, caller).await
}

/// Read a body after its request parts have already been split. Callers using
/// this form cannot preflight Content-Length but remain bounded by `max_bytes`.
pub(crate) async fn read_body(
    body: Body,
    max_bytes: usize,
    context: &'static str,
) -> AppResult<Bytes> {
    read_body_for(body, max_bytes, context, None).await
}

async fn read_body_for(
    body: Body,
    max_bytes: usize,
    context: &'static str,
    caller: Option<BodyCaller<'_>>,
) -> AppResult<Bytes> {
    let mut bytes_read = 0;
    let body = body.map_frame(|frame| {
        if let Some(data) = frame.data_ref() {
            let _ = CURRENT.try_with(|guard| {
                let bytes = data.len() as u64;
                let previous = bytes_read;
                bytes_read += bytes;
                guard.read(
                    bytes,
                    previous < LARGE_BODY_BYTES && bytes_read >= LARGE_BODY_BYTES,
                );
            });
        }
        frame
    });
    let bytes = Limited::new(body, max_bytes)
        .collect()
        .await
        .map(|body| body.to_bytes())
        .map_err(|error| {
            if caused_by_length_limit(error.as_ref()) {
                AppError::RequestBodyTooLarge {
                    max_bytes,
                    context: context.to_string(),
                }
            } else {
                AppError::BadRequest(format!("Failed to read {context} request body"))
            }
        })?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) >= LARGE_BODY_LOG_BYTES {
        tracing::info!(
            target: "nyxid::large_request",
            body_bytes = bytes.len(),
            context,
            rss_mib = resident_mib(),
            user_id = caller.map(|caller| tracing::field::display(caller.user_id)),
            api_key_id = caller.and_then(|caller| caller.api_key_id),
            "Large request body read"
        );
    }
    Ok(bytes)
}

/// Resident memory of this process, read only for large-body log lines.
#[cfg(target_os = "linux")]
fn resident_mib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    Some(kib / 1024)
}

#[cfg(not(target_os = "linux"))]
fn resident_mib() -> Option<u64> {
    None
}

fn caused_by_length_limit(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(source) = current {
        if source.is::<http_body_util::LengthLimitError>() {
            return true;
        }
        current = source.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::task::Poll;

    use super::*;
    #[tokio::test]
    async fn declared_oversize_is_rejected_without_polling_body() {
        let polled = Arc::new(AtomicBool::new(false));
        let stream_polled = polled.clone();
        let stream = futures::stream::poll_fn(move |_| {
            stream_polled.store(true, Ordering::SeqCst);
            Poll::Ready(None::<Result<Bytes, Infallible>>)
        });
        let request = Request::builder()
            .header(header::CONTENT_LENGTH, "5")
            .body(Body::from_stream(stream))
            .unwrap();

        let error = read_request_body(request, 4, "Proxy")
            .await
            .expect_err("declared oversize body must fail");

        assert!(matches!(
            error,
            AppError::RequestBodyTooLarge { max_bytes: 4, .. }
        ));
        assert!(!polled.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn unparseable_content_length_falls_through_to_bounded_read() {
        let request = Request::builder()
            .header(header::CONTENT_LENGTH, "not-a-number")
            .body(Body::from("ok"))
            .unwrap();

        let body = read_request_body(request, 4, "Proxy").await.unwrap();

        assert_eq!(body, "ok");
    }

    #[tokio::test]
    async fn large_bodies_log_size_and_caller_before_and_after_reading() {
        use tracing::instrument::WithSubscriber;

        let captured = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(captured.reopen().unwrap())
            .finish();
        let size = usize::try_from(LARGE_BODY_LOG_BYTES).unwrap();
        let user_id = uuid::Uuid::new_v4();
        let request = Request::builder()
            .header(header::CONTENT_LENGTH, size.to_string())
            .body(Body::from(vec![b'x'; size]))
            .unwrap();

        let body = read_request_body_for(
            request,
            size,
            "Proxy",
            Some(BodyCaller {
                user_id,
                api_key_id: Some("key-1"),
            }),
        )
        .with_subscriber(subscriber)
        .await
        .unwrap();

        assert_eq!(body.len(), size);
        let logs = std::fs::read_to_string(captured.path()).unwrap();
        let started = logs
            .lines()
            .find(|line| line.contains("Large request body started"))
            .expect(&logs);
        assert!(
            started.contains(&format!("declared_bytes={size}")),
            "{logs}"
        );
        assert!(started.contains(&format!("user_id={user_id}")), "{logs}");
        assert!(started.contains("api_key_id=\"key-1\""), "{logs}");
        let read = logs
            .lines()
            .find(|line| line.contains("Large request body read"))
            .expect(&logs);
        assert!(read.contains(&format!("body_bytes={size}")), "{logs}");
        assert!(read.contains(&format!("user_id={user_id}")), "{logs}");
        assert!(!logs.contains("xxxx"), "body content must not be logged");
    }

    #[tokio::test]
    async fn small_bodies_are_not_logged() {
        use tracing::instrument::WithSubscriber;

        let captured = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.reopen().unwrap())
            .finish();
        let request = Request::builder()
            .header(header::CONTENT_LENGTH, "2")
            .body(Body::from("ok"))
            .unwrap();

        read_request_body(request, 4, "Proxy")
            .with_subscriber(subscriber)
            .await
            .unwrap();

        assert!(std::fs::read_to_string(captured.path()).unwrap().is_empty());
    }
}
