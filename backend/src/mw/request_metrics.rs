use std::{
    convert::Infallible,
    fmt,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::Request,
    http::Response,
    routing::Route,
};
use hyper::body::{Body as HttpBody, Frame, SizeHint};
use tower::Service;
use tower_http::{
    classify::{
        ClassifiedResponse, ClassifyResponse, NeverClassifyEos, ServerErrorsFailureClass,
        SharedClassifier,
    },
    trace::{DefaultOnFailure, OnFailure, TraceLayer},
};

use super::request_trace::{MAX_SERVICE_BYTES, route_label, service_label};
use crate::services::job_health::requests::{CURRENT, InFlight, Requests};

pub(crate) fn with_request_trace(router: Router, metrics: Option<Arc<Requests>>) -> Router {
    let trace = TraceLayer::new(SharedClassifier::new(Classifier))
        .make_span_with(super::request_trace::span::<Body>)
        .on_failure(LogFailure);
    match metrics {
        Some(metrics) => router.layer(
            tower::ServiceBuilder::new()
                .layer(trace)
                .layer_fn(move |route| service(route, metrics.clone())),
        ),
        None => router.layer(trace),
    }
}

/// Response extension that tells the request log why `/ready` answered 503.
#[derive(Clone, Copy)]
pub(crate) enum NotReady {
    Draining,
    PoolStalled,
}

/// Classifies server errors like tower-http's default and keeps the `/ready` reason.
#[derive(Clone)]
struct Classifier;

struct Failure {
    class: ServerErrorsFailureClass,
    not_ready: Option<NotReady>,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.class.fmt(f)?;
        match self.not_ready {
            Some(NotReady::Draining) => f.write_str(" (server is draining)"),
            Some(NotReady::PoolStalled) => f.write_str(" (database pool is stalled)"),
            None => Ok(()),
        }
    }
}

impl ClassifyResponse for Classifier {
    type FailureClass = Failure;
    type ClassifyEos = NeverClassifyEos<Failure>;

    fn classify_response<B>(
        self,
        response: &Response<B>,
    ) -> ClassifiedResponse<Self::FailureClass, Self::ClassifyEos> {
        let status = response.status();
        ClassifiedResponse::Ready(if status.is_server_error() {
            Err(Failure {
                class: ServerErrorsFailureClass::StatusCode(status),
                not_ready: response.extensions().get().copied(),
            })
        } else {
            Ok(())
        })
    }

    fn classify_error<E: fmt::Display + 'static>(self, error: &E) -> Self::FailureClass {
        Failure {
            class: ServerErrorsFailureClass::Error(error.to_string()),
            not_ready: None,
        }
    }
}

#[derive(Clone)]
struct LogFailure;

impl OnFailure<Failure> for LogFailure {
    fn on_failure(&mut self, failure: Failure, latency: Duration, span: &tracing::Span) {
        let level = match failure.not_ready {
            // Every update drains the old server, so this answer is no error.
            Some(NotReady::Draining) => tracing::Level::INFO,
            Some(NotReady::PoolStalled) | None => tracing::Level::ERROR,
        };
        DefaultOnFailure::new()
            .level(level)
            .on_failure(failure, latency, span);
    }
}

fn service(
    mut route: Route,
    metrics: Arc<Requests>,
) -> impl Service<Request, Response = Response<MeasuredBody>, Error = Infallible, Future: Send> + Clone
{
    tower::service_fn(move |request: Request| {
        let path = route_label(request.extensions());
        let mut decoded = [0; MAX_SERVICE_BYTES];
        let service = service_label(&request, path, &mut decoded);
        let guard = metrics.admit(path, service.unwrap_or_default(), request.method());
        let started = Instant::now();
        // Axum Route is always ready. Scope the same guard around the handler future,
        // then move it into the body without boxing a future or allocating a per-request slot.
        let response = CURRENT.scope(guard, route.call(request));
        async move {
            tokio::pin!(response);
            let result = response.as_mut().await?;
            let guard = response.as_mut().take_value();
            // Record time to response headers once, even for an empty or streaming body.
            if let Some(guard) = &guard {
                guard.response(started.elapsed(), result.status());
            }
            Ok(result.map(|body| MeasuredBody {
                guard: guard.filter(|_| !body.is_end_stream()),
                body,
            }))
        }
    })
}

struct MeasuredBody {
    body: Body,
    guard: Option<InFlight>,
}

impl HttpBody for MeasuredBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        if matches!(frame, Poll::Ready(None | Some(Err(_)))) || self.body.is_end_stream() {
            self.guard.take();
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests;
