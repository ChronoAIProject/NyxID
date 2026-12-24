use std::{
    convert::Infallible,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Instant,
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

use super::request_trace::{MAX_SERVICE_BYTES, route_label, service_label};
use crate::services::job_health::requests::{CURRENT, InFlight, Requests};

pub(crate) fn with_request_trace(router: Router, metrics: Option<Arc<Requests>>) -> Router {
    let trace = tower_http::trace::TraceLayer::new_for_http()
        .make_span_with(super::request_trace::span::<Body>);
    match metrics {
        Some(metrics) => router.layer(
            tower::ServiceBuilder::new()
                .layer(trace)
                .layer_fn(move |route| service(route, metrics.clone())),
        ),
        None => router.layer(trace),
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
