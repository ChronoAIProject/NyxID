//! Shared direct HTTP response streaming and exact usage settlement.
//! Authentication, target selection and dispatch admission remain with callers.

use crate::downstream_disconnect::{CancelOnDropStream, until_client_disconnect};
use crate::models::service_billing::{BillingMetric, PlatformUsage, ResaleUsage};
use crate::mw::request_trace::ProxyTimings;
use crate::services::billing::MeteredProxyContext;
use crate::services::{llm_usage_service, proxy_service};
use crate::{
    AppState,
    errors::{AppError, AppResult},
};
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::Response,
};
use futures::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

pub(crate) struct HttpResponseContext {
    pub service_id: String,
    pub path: String,
    pub admission_origin: Option<crate::models::assistant_conversation::TurnOrigin>,
    pub model_request: Option<super::assistant_model_observer::ModelRequest>,
    pub response_builder: http::response::Builder,
    pub status: StatusCode,
    pub is_sse: bool,
    pub should_stream: bool,
    pub usage_context: Option<llm_usage_service::UsageAuditContext>,
    pub metered: MeteredProxyContext,
    pub request_body_len: i64,
    pub resale_metric: Option<BillingMetric>,
    pub downstream_cancellation: CancellationToken,
    pub exchange_diagnostics: ProxyExchangeDiagnostics,
}

/// Construct the response relay behind a heap boundary so dispatch callers do
/// not embed its streaming and settlement state in their own poll frames.
pub(crate) fn relay_response<'a>(
    state: &'a AppState,
    context: HttpResponseContext,
    downstream_response: reqwest::Response,
) -> futures::future::BoxFuture<'a, AppResult<Response>> {
    if context
        .model_request
        .as_ref()
        .is_some_and(|request| request.is_setup())
    {
        // Publishing acceptance lets hidden setup stop its engine request. Give
        // this relay an owner first so that stop cannot drop settlement work.
        // Its own client token still cancels response IO, followed by settlement.
        let state = state.clone();
        let mut context = context;
        // Setup requests have a server-enforced 16-token output bound. Buffer
        // non-SSE bodies with an explicit cap/deadline, including chunked JSON.
        context.should_stream = context.is_sse;
        Box::pin(async move {
            crate::turn_trace::spawn_cleanup(async move {
                Box::pin(relay_response_inner(&state, context, downstream_response)).await
            })
            .await
            .map_err(|_| AppError::Internal("Assistant setup response task failed".into()))?
        })
    } else {
        Box::pin(relay_response_inner(state, context, downstream_response))
    }
}

async fn relay_response_inner(
    state: &AppState,
    context: HttpResponseContext,
    downstream_response: reqwest::Response,
) -> AppResult<Response> {
    let HttpResponseContext {
        service_id,
        path,
        admission_origin,
        model_request,
        response_builder,
        status,
        is_sse,
        should_stream,
        usage_context,
        metered,
        request_body_len,
        resale_metric,
        downstream_cancellation,
        exchange_diagnostics,
    } = context;
    let service_id = service_id.as_str();
    if usage_context.is_some() {
        llm_usage_service::warn_http_usage_encoding(service_id, &downstream_response);
    }
    let path = path.as_str();
    let setup_model = model_request
        .as_ref()
        .is_some_and(|request| request.is_setup());
    let bounded_admission_body = admission_origin.is_some() && matches!(status.as_u16(), 409 | 503);
    let accept = (status.is_success() && model_request.is_some() && !setup_model && is_sse)
        .then(|| super::job_health::assistant::interval!(state.jobs, model_accept));
    if status.is_success()
        && let Some(request) = &model_request
        && request.accepted().await.is_err()
    {
        tracing::warn!("Assistant model success attribution deferred");
    }
    drop(accept);
    let response = if should_stream {
        // Stream responses without buffering, but use a forwarding task when
        // we need to observe SSE usage so client disconnects are visible.
        if let Some(stream_usage_context) = if is_sse { usage_context.clone() } else { None } {
            let service_id_owned = service_id.to_string();
            let idle_timeout =
                std::time::Duration::from_secs(state.config.proxy_stream_idle_timeout_secs);
            let idle_timeout_secs = state.config.proxy_stream_idle_timeout_secs;
            let mut upstream_stream = downstream_response.bytes_stream();
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(32);
            let stream_billing = state.billing.clone();
            let stream_metered = metered.clone();
            let request_len = request_body_len;
            let task_cancellation = downstream_cancellation.clone();
            let model_protocol = crate::services::assistant_model_observer::protocol(path);
            let checkpoint_eligible = status.is_success()
                && crate::services::billing::usage_checkpoint::supports_path(path);
            let model_request = model_request.clone().filter(|_| status.is_success());
            let model_metrics = model_request
                .as_ref()
                .filter(|_| !setup_model)
                .map(|_| state.jobs.assistant.clone());
            let headers_at = exchange_diagnostics.headers_at;
            let mut waiting_for_text = model_metrics.is_some();

            let jobs = model_metrics.as_ref().map(|_| state.jobs.clone());
            crate::turn_trace::spawn_cleanup(super::job_health::mongo::scope(async move {
                let _relay = jobs
                    .as_ref()
                    .map(|jobs| super::job_health::assistant::interval!(jobs, model_relay));
                let mut exchange_diagnostics = ProxyStreamDiagnostics::new(exchange_diagnostics);
                let mut usage_accumulator =
                    llm_usage_service::ReportedLlmUsageAccumulator::default();
                let mut response_len: i64 = 0;
                let mut checkpoints =
                    stream_billing.stream_checkpoints(&stream_metered, checkpoint_eligible);
                // Billing keeps the full SSE event; the bounded model observer is diagnostic only.
                let mut sse_buffer = String::new();
                let mut model_observer = model_request.as_ref().map(|_| {
                    crate::services::assistant_model_observer::StreamObserver::new(model_protocol)
                });
                let mut provider_fault_recorded = false;
                let mut framing_fault_recorded = false;

                loop {
                    let shutdown = crate::services::shutdown::process();
                    let next = tokio::select! {
                        biased;
                        () = shutdown.stopped() => Err(crate::downstream_disconnect::ClientDisconnected),
                        result = until_client_disconnect(&task_cancellation, tokio::time::timeout(idle_timeout, upstream_stream.next())) => result,
                    };
                    match next {
                        Err(_) => {
                            if let Some(model_request) = &model_request {
                                let _ = model_request.fault("consumer_cancelled", false).await;
                                let _ = model_request.complete().await;
                            }
                            exchange_diagnostics.finish("client_disconnect");
                            drop(upstream_stream);
                            let usage = usage_accumulator.finalize();
                            if let Some(usage) = usage.clone() {
                                llm_usage_service::log_reported_usage_async(
                                    stream_usage_context.clone(),
                                    usage,
                                );
                            }
                            let resale = resale_metric.and_then(|metric| {
                                resale_usage_from_optional_reported(
                                    metric,
                                    usage.as_ref(),
                                    request_len + response_len,
                                )
                            });
                            let _settle = jobs
                                .as_ref()
                                .filter(|_| stream_metered.is_enabled())
                                .map(|jobs| {
                                    super::job_health::assistant::interval!(jobs, model_settle)
                                });
                            settle_meter_async(
                                stream_billing,
                                stream_metered,
                                llm_platform_usage(usage.as_ref(), request_len + response_len),
                                resale,
                                stream_usage_context.model.clone(),
                            )
                            .await;
                            return;
                        }
                        Ok(Ok(Some(Ok(bytes)))) => {
                            // Timestamp receipt before usage checkpoints or the first-output write.
                            let received = waiting_for_text.then(std::time::Instant::now);
                            let mut first_text = None;
                            response_len += bytes.len() as i64;
                            observe_sse_chunk(
                                &mut sse_buffer,
                                &mut usage_accumulator,
                                &mut checkpoints,
                                &bytes,
                                status.is_success(),
                            )
                            .await;

                            if let (Some(observer), Some(request)) =
                                (&mut model_observer, &model_request)
                            {
                                for &byte in &bytes {
                                    let _ = observer.push_byte(byte);
                                }
                                if let (Some(metrics), Some(at)) = (&model_metrics, received)
                                    && observer.has_text()
                                {
                                    metrics.model_text.observe(at.duration_since(headers_at));
                                    waiting_for_text = false;
                                    first_text = Some((metrics, at));
                                }
                                if observer.take_first_output() {
                                    if let (Some(metrics), Some(at)) = (&model_metrics, received) {
                                        metrics.model_output.observe(at.duration_since(headers_at));
                                    }
                                    let write = std::time::Instant::now();
                                    let _ = request.first_output().await;
                                    if let Some(metrics) = &model_metrics {
                                        metrics.model_output_write.observe(write.elapsed());
                                    }
                                }
                                if observer.framing_invalid() && !framing_fault_recorded {
                                    let _ = request.fault("unknown", false).await;
                                    framing_fault_recorded = true;
                                }
                                if observer.provider_failed() && !provider_fault_recorded {
                                    request.provider_fault(observer).await;
                                    provider_fault_recorded = true;
                                }
                            }
                            if tx.send(Ok(bytes)).await.is_err() {
                                if let Some(model_request) = &model_request {
                                    let _ = model_request.fault("consumer_cancelled", false).await;
                                    let _ = model_request.complete().await;
                                }
                                exchange_diagnostics.finish("client_disconnect");
                                drop(upstream_stream);
                                let usage = usage_accumulator.finalize();
                                if let Some(usage) = usage.clone() {
                                    llm_usage_service::log_reported_usage_async(
                                        stream_usage_context.clone(),
                                        usage,
                                    );
                                }
                                let resale = resale_metric.and_then(|metric| {
                                    resale_usage_from_optional_reported(
                                        metric,
                                        usage.as_ref(),
                                        request_len + response_len,
                                    )
                                });
                                let _settle = jobs
                                    .as_ref()
                                    .filter(|_| stream_metered.is_enabled())
                                    .map(|jobs| {
                                        super::job_health::assistant::interval!(jobs, model_settle)
                                    });
                                settle_meter_async(
                                    stream_billing,
                                    stream_metered,
                                    llm_platform_usage(usage.as_ref(), request_len + response_len),
                                    resale,
                                    stream_usage_context.model.clone(),
                                )
                                .await;
                                return;
                            }
                            if let Some((metrics, at)) = first_text {
                                metrics.model_text_relay.observe(at.elapsed());
                            }
                        }
                        Ok(Ok(Some(Err(e)))) => {
                            if let (Some(model_request), Some(observer)) =
                                (&model_request, &model_observer)
                            {
                                let (kind, attributable) = observer.transport_fault();
                                let _ = model_request.fault(kind, attributable).await;
                                let _ = model_request.complete().await;
                            }
                            exchange_diagnostics.finish("body_error");
                            tracing::error!(
                                service_id = %service_id_owned,
                                error = %e,
                                error_debug = ?e,
                                "Proxy stream error from upstream — connection dropped"
                            );
                            let usage = usage_accumulator.finalize();
                            if let Some(usage) = usage.clone() {
                                llm_usage_service::log_reported_usage_async(
                                    stream_usage_context.clone(),
                                    usage,
                                );
                            }
                            let resale = resale_metric.and_then(|metric| {
                                resale_usage_from_optional_reported(
                                    metric,
                                    usage.as_ref(),
                                    request_len + response_len,
                                )
                            });
                            let _settle = jobs
                                .as_ref()
                                .filter(|_| stream_metered.is_enabled())
                                .map(|jobs| {
                                    super::job_health::assistant::interval!(jobs, model_settle)
                                });
                            settle_meter_async(
                                stream_billing,
                                stream_metered,
                                llm_platform_usage(usage.as_ref(), request_len + response_len),
                                resale,
                                stream_usage_context.model.clone(),
                            )
                            .await;
                            let _ = tx
                                .send(Err(std::io::Error::other(format!(
                                    "upstream stream error: {e}"
                                ))))
                                .await;
                            return;
                        }
                        Ok(Ok(None)) => {
                            if let Some(kind) =
                                model_observer.as_mut().and_then(|observer| observer.eof())
                                && !(kind == "provider_error" && provider_fault_recorded)
                                && !(kind == "unknown" && framing_fault_recorded)
                                && let Some(model_request) = &model_request
                            {
                                let _ = model_request.fault(kind, kind != "unknown").await;
                            }
                            if let Some(model_request) = &model_request {
                                let _ = model_request.complete().await;
                            }
                            exchange_diagnostics.finish("completed");
                            let usage = usage_accumulator.finalize();
                            if let Some(usage) = usage.clone() {
                                llm_usage_service::log_reported_usage_async(
                                    stream_usage_context.clone(),
                                    usage,
                                );
                            }
                            let resale = resale_metric.and_then(|metric| {
                                resale_usage_from_optional_reported(
                                    metric,
                                    usage.as_ref(),
                                    request_len + response_len,
                                )
                            });
                            let _settle = jobs
                                .as_ref()
                                .filter(|_| stream_metered.is_enabled())
                                .map(|jobs| {
                                    super::job_health::assistant::interval!(jobs, model_settle)
                                });
                            settle_meter_async(
                                stream_billing,
                                stream_metered,
                                llm_platform_usage(usage.as_ref(), request_len + response_len),
                                resale,
                                stream_usage_context.model.clone(),
                            )
                            .await;
                            return;
                        }
                        Ok(Err(_)) => {
                            if let (Some(model_request), Some(observer)) =
                                (&model_request, &model_observer)
                            {
                                let (kind, attributable) = observer.transport_fault();
                                let _ = model_request.fault(kind, attributable).await;
                                let _ = model_request.complete().await;
                            }
                            exchange_diagnostics.finish("upstream_error");
                            tracing::warn!(
                                service_id = %service_id_owned,
                                idle_timeout_secs,
                                "Proxy stream idle timeout reached"
                            );
                            let usage = usage_accumulator.finalize();
                            if let Some(usage) = usage.clone() {
                                llm_usage_service::log_reported_usage_async(
                                    stream_usage_context.clone(),
                                    usage,
                                );
                            }
                            let resale = resale_metric.and_then(|metric| {
                                resale_usage_from_optional_reported(
                                    metric,
                                    usage.as_ref(),
                                    request_len + response_len,
                                )
                            });
                            let _settle = jobs
                                .as_ref()
                                .filter(|_| stream_metered.is_enabled())
                                .map(|jobs| {
                                    super::job_health::assistant::interval!(jobs, model_settle)
                                });
                            settle_meter_async(
                                stream_billing,
                                stream_metered,
                                llm_platform_usage(usage.as_ref(), request_len + response_len),
                                resale,
                                stream_usage_context.model.clone(),
                            )
                            .await;
                            return;
                        }
                    }
                }
            }));

            let body = Body::from_stream(CancelOnDropStream::new(
                ReceiverStream::new(rx),
                downstream_cancellation.clone(),
            ));
            response_builder
                .body(body)
                .map_err(|e| AppError::Internal(format!("Failed to build response: {e}")))?
        } else {
            let service_id_owned = service_id.to_string();
            let idle_timeout =
                std::time::Duration::from_secs(state.config.proxy_stream_idle_timeout_secs);
            let idle_timeout_secs = state.config.proxy_stream_idle_timeout_secs;
            let is_json_body = downstream_response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("application/json"));
            let mut upstream_stream = downstream_response.bytes_stream();
            let stream_billing = state.billing.clone();
            let stream_metered = metered.clone();
            let request_len = request_body_len;
            // Chunked JSON bodies (no Content-Length) stream through this
            // branch; capture a bounded copy so LLM services settle with the
            // provider-reported token count instead of the byte estimate.
            let stream_usage_context = if is_json_body {
                usage_context.clone()
            } else {
                None
            };
            let stream_resale_metric = resale_metric;
            let mut exchange_diagnostics = ProxyStreamDiagnostics::new(exchange_diagnostics);
            let stream = async_stream::stream! {
                let mut response_len: i64 = 0;
                let mut captured: Option<Vec<u8>> =
                    stream_usage_context.as_ref().map(|_| Vec::new());
                let mut timed_out = false;
                loop {
                    match tokio::time::timeout(idle_timeout, upstream_stream.next()).await {
                        Ok(Some(Ok(bytes))) => {
                            response_len += bytes.len() as i64;
                            if let Some(buf) = captured.as_mut() {
                                if buf.len() + bytes.len() <= USAGE_CAPTURE_MAX_BYTES {
                                    buf.extend_from_slice(&bytes);
                                } else {
                                    captured = None;
                                }
                            }
                            yield Ok::<_, std::io::Error>(bytes);
                        }
                        Ok(Some(Err(e))) => {
                            exchange_diagnostics.finish("body_error");
                            tracing::error!(
                                service_id = %service_id_owned,
                                error = %e,
                                error_debug = ?e,
                                "Proxy stream error from upstream — connection dropped"
                            );
                            yield Err(std::io::Error::other(format!(
                                "upstream stream error: {e}"
                            )));
                            break;
                        }
                        Ok(None) => {
                            exchange_diagnostics.finish("completed");
                            break;
                        }
                        Err(_) => {
                            exchange_diagnostics.finish("upstream_error");
                            tracing::warn!(
                                service_id = %service_id_owned,
                                idle_timeout_secs,
                                "Proxy stream idle timeout reached"
                            );
                            timed_out = true;
                            break;
                        }
                    }
                }
                let mut reported_usage = None;
                let mut model = None;
                if let Some(ctx) = stream_usage_context
                    && let Some(buf) = captured
                    && let Ok(json) = serde_json::from_slice::<serde_json::Value>(&buf)
                    && let Some(usage) = llm_usage_service::extract_reported_usage_for_path(&json, &ctx.path, status.is_success())
                {
                    model = ctx.model.clone();
                    llm_usage_service::log_reported_usage_async(ctx, usage.clone());
                    reported_usage = Some(usage);
                }
                let resale = stream_resale_metric.and_then(|metric| {
                    resale_usage_from_optional_reported(
                        metric,
                        reported_usage.as_ref(),
                        request_len + response_len,
                    )
                });
                settle_meter_async(
                    stream_billing,
                    stream_metered,
                    llm_platform_usage(reported_usage.as_ref(), request_len + response_len),
                    resale,
                    model,
                )
                .await;
                // Consumers can drop the body immediately on error. Settle
                // first, then signal truncation even without Content-Length.
                if timed_out {
                    yield Err(std::io::Error::from(std::io::ErrorKind::TimedOut));
                }
            };
            let body = Body::from_stream(CancelOnDropStream::new(
                stream,
                downstream_cancellation.clone(),
            ));
            response_builder
                .body(body)
                .map_err(|e| AppError::Internal(format!("Failed to build response: {e}")))?
        }
    } else {
        // Buffer small / error responses so we can log diagnostics.
        let upstream_request_id = downstream_response
            .headers()
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("unknown")
            .to_string();
        let mut observed_response_len = 0_i64;
        let response_body = match until_client_disconnect(&downstream_cancellation, async {
            let read_body = async {
                if bounded_admission_body || setup_model {
                    let limit = if bounded_admission_body {
                        crate::services::assistant_engine_policy::ADMISSION_ERROR_BODY_MAX_BYTES
                    } else {
                        USAGE_CAPTURE_MAX_BYTES
                    };
                    let mut stream = downstream_response.bytes_stream();
                    let mut captured = bytes::BytesMut::new();
                    while let Some(chunk) = stream.next().await {
                        let chunk = chunk.map_err(|_| {
                            AppError::Internal("Invalid assistant response body".into())
                        })?;
                        observed_response_len =
                            observed_response_len.saturating_add(chunk.len() as i64);
                        if captured.len().saturating_add(chunk.len()) > limit {
                            return Err(AppError::Internal(
                                "Assistant response body too large".into(),
                            ));
                        }
                        captured.extend_from_slice(&chunk);
                    }
                    Ok(captured.freeze())
                } else {
                    downstream_response.bytes().await.map_err(|e| {
                        AppError::Internal(format!("Failed to read downstream response: {e}"))
                    })
                }
            };
            if setup_model {
                // Bound only IO: settlement and cleanup run after timeout or
                // disconnect, outside the cancellable/deadline-bound future.
                tokio::time::timeout(
                    std::time::Duration::from_secs(state.config.proxy_stream_idle_timeout_secs),
                    read_body,
                )
                .await
                .map_err(|_| AppError::Internal("Assistant setup response timed out".into()))?
            } else {
                read_body.await
            }
        })
        .await
        {
            Err(_) => {
                exchange_diagnostics.emit("client_disconnect");
                if bounded_admission_body || setup_model {
                    settle_meter_async(
                        state.billing.clone(),
                        metered,
                        llm_platform_usage(None, request_body_len + observed_response_len),
                        resale_metric.and_then(|metric| {
                            resale_usage_from_optional_reported(
                                metric,
                                None,
                                request_body_len + observed_response_len,
                            )
                        }),
                        None,
                    )
                    .await;
                }
                return Err(proxy_client_disconnected(service_id));
            }
            Ok(Err(e)) => {
                exchange_diagnostics.emit("body_error");
                if bounded_admission_body || setup_model {
                    settle_meter_async(
                        state.billing.clone(),
                        metered,
                        llm_platform_usage(None, request_body_len + observed_response_len),
                        resale_metric.and_then(|metric| {
                            resale_usage_from_optional_reported(
                                metric,
                                None,
                                request_body_len + observed_response_len,
                            )
                        }),
                        None,
                    )
                    .await;
                }
                return Err(AppError::Internal(format!(
                    "Failed to read downstream response: {e}"
                )));
            }
            Ok(Ok(body)) => body,
        };
        exchange_diagnostics.emit("completed");

        if !status.is_success() {
            log_upstream_error(
                service_id,
                status,
                response_body.len(),
                &upstream_request_id,
            );
        }

        let mut reported_usage = None;
        let mut model = None;
        if let Some(nonstream_usage_context) = usage_context
            && let Ok(json) = serde_json::from_slice::<serde_json::Value>(&response_body)
            && let Some(usage) = llm_usage_service::extract_reported_usage_for_path(
                &json,
                &nonstream_usage_context.path,
                status.is_success(),
            )
        {
            model = nonstream_usage_context.model.clone();
            llm_usage_service::log_reported_usage_async(nonstream_usage_context, usage.clone());
            reported_usage = Some(usage);
        }

        let request_len = request_body_len;
        let response_len = response_body.len() as i64;
        let resale = resale_metric.and_then(|metric| {
            resale_usage_from_optional_reported(
                metric,
                reported_usage.as_ref(),
                request_len + response_len,
            )
        });
        let refusal = admission_origin.and_then(|origin| {
            nyxagent_refusal(status.as_u16(), &response_body).map(|code| (origin, code))
        });
        if let Some((origin, code)) = refusal {
            if code == "capacity_exceeded" {
                state.jobs.capacity.for_turn(origin).refused();
            }
            // Returning the refusal admits a retry. Its funding must be free first.
            // Poll funding separately from the deep proxy stack, and await its
            // durable release before allowing the provider retry.
            let billing = state.billing.clone();
            let settlement = crate::turn_trace::spawn_cleanup(async move {
                Box::pin(billing.settle(
                    &metered,
                    PlatformUsage::default(),
                    resale.map(|mut usage| {
                        usage.quantity = 0;
                        usage
                    }),
                    model,
                ))
                .await
            })
            .await;
            let settlement = match settlement {
                Ok(result) => result,
                Err(_) => Err(AppError::Internal(
                    "Assistant admission funding release failed".into(),
                )),
            };
            if let Err(error) = settlement {
                tracing::error!(
                    code = error.error_code(),
                    "Assistant admission funding release failed"
                );
                return Err(AppError::Internal(
                    "Assistant admission funding release failed".into(),
                ));
            }
        } else {
            settle_meter_async(
                state.billing.clone(),
                metered,
                llm_platform_usage(reported_usage.as_ref(), request_len + response_len),
                resale,
                model,
            )
            .await;
        }

        response_builder
            .body(Body::from(response_body))
            .map_err(|e| AppError::Internal(format!("Failed to build response: {e}")))?
    };

    if !(should_stream && is_sse)
        && let Some(request) = &model_request
    {
        let _ = request.complete().await;
    }
    Ok(response)
}

pub(crate) fn nyxagent_refusal(status: u16, body: &[u8]) -> Option<String> {
    let envelope: serde_json::Value = serde_json::from_slice(body).ok()?;
    let code = envelope["error"]["code"].as_str()?;
    super::assistant_nyxagent::admission_refusal(status, code).then(|| code.to_owned())
}

pub(crate) async fn observe_model_response(
    request: Option<crate::services::assistant_model_observer::ModelRequest>,
    path: &str,
    response: Response,
) -> AppResult<Response> {
    let Some(request) = request else {
        return Ok(response);
    };
    if !response.status().is_success() {
        let _ = request.complete().await;
        return Ok(response);
    }
    if request.accepted().await.is_err() {
        tracing::warn!("Assistant model success attribution deferred");
    }
    if !response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(crate::mw::security_headers::is_sse_media_type)
    {
        let _ = request.complete().await;
        return Ok(response);
    }
    let protocol = crate::services::assistant_model_observer::protocol(path);
    let (parts, body) = response.into_parts();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    crate::turn_trace::spawn_cleanup(async move {
        let mut body = body.into_data_stream();
        let mut observer = crate::services::assistant_model_observer::StreamObserver::new(protocol);
        let mut provider_fault_recorded = false;
        let mut framing_fault_recorded = false;
        let shutdown = crate::services::shutdown::process();
        loop {
            let chunk = tokio::select! {
                biased;
                () = shutdown.stopped() => { let _ = request.fault("consumer_cancelled", false).await; let _ = request.complete().await; return; }
                _ = tx.closed() => { let _ = request.fault("consumer_cancelled", false).await; let _ = request.complete().await; return; }
                chunk = body.next() => chunk,
            };
            match chunk {
                Some(Ok(bytes)) => {
                    for &byte in &bytes {
                        let _ = observer.push_byte(byte);
                    }
                    if observer.take_first_output() {
                        let _ = request.first_output().await;
                    }
                    if observer.framing_invalid() && !framing_fault_recorded {
                        let _ = request.fault("unknown", false).await;
                        framing_fault_recorded = true;
                    }
                    if observer.provider_failed() && !provider_fault_recorded {
                        request.provider_fault(&observer).await;
                        provider_fault_recorded = true;
                    }
                    if tx.send(Ok::<_, std::io::Error>(bytes)).await.is_err() {
                        let _ = request.fault("consumer_cancelled", false).await;
                        let _ = request.complete().await;
                        return;
                    }
                }
                Some(Err(_)) => {
                    let (kind, attributable) = observer.transport_fault();
                    let _ = request.fault(kind, attributable).await;
                    let _ = request.complete().await;
                    let _ = tx
                        .send(Err(std::io::Error::other("Model stream interrupted")))
                        .await;
                    return;
                }
                None => {
                    if let Some(kind) = observer.eof()
                        && !(kind == "provider_error" && provider_fault_recorded)
                        && !(kind == "unknown" && framing_fault_recorded)
                    {
                        let _ = request.fault(kind, kind != "unknown").await;
                    }
                    let _ = request.complete().await;
                    return;
                }
            }
        }
    });
    Ok(Response::from_parts(
        parts,
        Body::from_stream(ReceiverStream::new(rx)),
    ))
}

pub(crate) fn proxy_client_disconnected(service_id: &str) -> AppError {
    tracing::debug!(
        service_id,
        "Cancelled upstream proxy work after downstream client disconnected"
    );
    // Deliberately not `Internal`: the client hanging up is not a server fault,
    // and this response is never written anywhere. Reporting it as a 500 turns
    // ordinary client cancellation into false error-rate signal.
    AppError::ClientDisconnected
}

pub(crate) fn log_upstream_error(
    service_id: &str,
    status: StatusCode,
    response_size: usize,
    upstream_request_id: &str,
) {
    tracing::error!(
        service_id = %service_id,
        status = %status,
        response_size,
        upstream_request_id,
        "Upstream returned error response"
    );
}

pub(crate) const ALLOWED_RESPONSE_HEADERS: &[&str] = &[
    "content-type",
    "content-length",
    "content-encoding",
    "content-language",
    "content-disposition",
    "cache-control",
    "etag",
    "last-modified",
    "expires",
    "vary",
    "x-request-id",
    "x-correlation-id",
    "accept-ranges",
    "content-range",
    "content-profile",
    "range-unit",
    "retry-after",
    "preference-applied",
    "location",
    "operation-location",
    "content-location",
    // Names an event stream, so that its reader can acknowledge what it got.
    "stream-id",
];

#[derive(Clone)]
pub(crate) struct ProxyExchangeDiagnostics {
    admission: ProxyTimings,
    send: Option<crate::mw::request_trace::model::SendTimes>,
    started_at: std::time::Instant,
    headers_at: std::time::Instant,
    downstream_headers_ms: Option<u64>,
    method: String,
    status: u16,
    response_mode: &'static str,
    trace_id: String,
    request_id: String,
    turn_context: Option<crate::turn_trace::TurnContext>,
}

impl ProxyExchangeDiagnostics {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        started_at: std::time::Instant,
        admission: impl Into<ProxyTimings>,
        downstream_headers_ms: Option<u64>,
        method: &Method,
        status: StatusCode,
        response_mode: &'static str,
        headers: &axum::http::HeaderMap,
    ) -> Self {
        Self {
            started_at,
            headers_at: std::time::Instant::now(),
            admission: admission.into(),
            send: crate::mw::request_trace::model::send_times(),
            downstream_headers_ms,
            method: method.as_str().to_string(),
            status: status.as_u16(),
            response_mode,
            trace_id: sanitized_trace_id(headers).unwrap_or_default(),
            request_id: sanitized_request_id(headers).unwrap_or_default(),
            turn_context: crate::turn_trace::TurnContext::current(),
        }
    }

    pub(crate) fn emit(&self, termination: &'static str) {
        let body_ms = elapsed_ms(self.headers_at);
        if let Some(context) = self.turn_context {
            crate::turn_trace::milestone(
                &context.turn_id(),
                crate::turn_trace::Stage::ProxyBody,
                Some(body_ms),
                Some(match termination {
                    "complete" | "completed" | "eof" if self.status < 400 => {
                        crate::turn_trace::Outcome::Completed
                    }
                    "client_disconnect" => crate::turn_trace::Outcome::Cancelled,
                    _ => crate::turn_trace::Outcome::Failed,
                }),
            );
        }
        let downstream_headers_available = self.downstream_headers_ms.is_some();
        let downstream_headers_ms = self.downstream_headers_ms.unwrap_or(0);
        tracing::info!(
            target_resolution_admission_ms = self.admission.total_ms,
            authentication_ms = self.admission.authentication_ms,
            connection_resolution_ms = self.admission.connection_resolution_ms,
            credential_load_ms = self.admission.credential_load_ms,
            execution_permission_ms = self.admission.execution_permission_ms,
            assistant_admission_ms = self.admission.assistant_admission_ms,
            billing_admission_ms = self.admission.billing_admission_ms,
            funding_transaction_ms = self.admission.funding_transaction_ms,
            assistant_revalidation_ms = self.admission.assistant_revalidation_ms,
            admission_other_ms = self.admission.admission_other_ms,
            connect_send_ms = tracing::field::Empty,
            downstream_headers_ms,
            downstream_headers_available,
            model_http_attempts = self.send.map(|s| s.attempts),
            model_http_headers_us = self.send.and_then(|s| s.http).map(|d| d.as_micros() as u64),
            model_final_revalidate_us = self.send.and_then(|s| s.validation).map(|d| d.as_micros() as u64),
            model_dispatch_permit_us = self.send.and_then(|s| s.permit).map(|d| d.as_micros() as u64),
            body_ms,
            total_ms = elapsed_ms(self.started_at),
            method = %self.method,
            upstream_status = self.status,
            response_mode = self.response_mode,
            termination,
            trace_id = %self.trace_id,
            request_id = %self.request_id,
            "Proxy exchange phase diagnostics"
        );
    }
}

pub(crate) struct ProxyStreamDiagnostics {
    diagnostics: ProxyExchangeDiagnostics,
    finished: bool,
}

impl ProxyStreamDiagnostics {
    pub(crate) fn new(diagnostics: ProxyExchangeDiagnostics) -> Self {
        Self {
            diagnostics,
            finished: false,
        }
    }

    pub(crate) fn finish(&mut self, termination: &'static str) {
        if !self.finished {
            self.finished = true;
            self.diagnostics.emit(termination);
        }
    }
}

impl Drop for ProxyStreamDiagnostics {
    fn drop(&mut self) {
        if !self.finished {
            self.finished = true;
            self.diagnostics.emit("client_disconnect");
        }
    }
}

pub(crate) fn elapsed_ms(started_at: std::time::Instant) -> u64 {
    started_at.elapsed().as_millis().min(u64::MAX as u128) as u64
}

pub(crate) fn emit_preheader_diagnostics(
    started_at: std::time::Instant,
    admission: impl Into<ProxyTimings>,
    method: &Method,
    headers: &axum::http::HeaderMap,
    termination: &'static str,
) {
    let trace_id = sanitized_trace_id(headers).unwrap_or_default();
    let request_id = sanitized_request_id(headers).unwrap_or_default();
    let admission = admission.into();
    tracing::info!(
        target_resolution_admission_ms = admission.total_ms,
        authentication_ms = admission.authentication_ms,
        connection_resolution_ms = admission.connection_resolution_ms,
        credential_load_ms = admission.credential_load_ms,
        execution_permission_ms = admission.execution_permission_ms,
        assistant_admission_ms = admission.assistant_admission_ms,
        billing_admission_ms = admission.billing_admission_ms,
        funding_transaction_ms = admission.funding_transaction_ms,
        assistant_revalidation_ms = admission.assistant_revalidation_ms,
        admission_other_ms = admission.admission_other_ms,
        connect_send_ms = tracing::field::Empty,
        downstream_headers_ms = 0u64,
        downstream_headers_available = false,
        body_ms = 0u64,
        total_ms = elapsed_ms(started_at),
        method = %method,
        upstream_status = 0u16,
        response_mode = "buffered",
        termination,
        trace_id = %trace_id,
        request_id = %request_id,
        "Proxy exchange phase diagnostics"
    );
}

pub(crate) fn sanitized_trace_id(headers: &axum::http::HeaderMap) -> Option<String> {
    if !proxy_service::valid_traceparent_header(headers) {
        return None;
    }
    let traceparent = headers.get("traceparent")?.to_str().ok()?;
    Some(traceparent[3..35].to_string())
}

pub(crate) fn sanitized_request_id(headers: &axum::http::HeaderMap) -> Option<String> {
    let value = headers.get("x-request-id")?.to_str().ok()?;
    (value.len() <= 128
        && !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-')))
    .then(|| value.to_string())
}

pub(crate) fn should_capture_llm_usage(
    service: &crate::models::downstream_service::DownstreamService,
    platform_metric: BillingMetric,
) -> bool {
    platform_metric.is_token_family()
        || crate::services::billing::metric_resolution::captures_usage(service)
}

pub(crate) fn resale_usage_from_optional_reported(
    metric: BillingMetric,
    usage: Option<&llm_usage_service::ReportedLlmUsage>,
    fallback_bytes: i64,
) -> Option<ResaleUsage> {
    match metric {
        BillingMetric::Tokens => Some(ResaleUsage {
            metric,
            quantity: llm_usage_service::token_quantity_or_estimate(usage, fallback_bytes),
        }),
        BillingMetric::Requests => Some(ResaleUsage {
            metric,
            quantity: 1,
        }),
        BillingMetric::Bytes => Some(ResaleUsage {
            metric,
            quantity: fallback_bytes.max(0),
        }),
        _ => None,
    }
}

pub(crate) fn llm_platform_usage(
    usage: Option<&llm_usage_service::ReportedLlmUsage>,
    fallback_bytes: i64,
) -> PlatformUsage {
    llm_usage_service::platform_usage(usage, fallback_bytes, true)
}

/// The checkpoint reuses the relay's framing and decoded usage value.
pub(crate) async fn observe_sse_chunk(
    buffer: &mut String,
    accumulator: &mut llm_usage_service::ReportedLlmUsageAccumulator,
    checkpoints: &mut crate::services::billing::usage_checkpoint::StreamCheckpoints,
    bytes: &[u8],
    successful: bool,
) {
    buffer.push_str(&String::from_utf8_lossy(bytes));
    while let Some(event) = super::sse_parser::parse_next_event(buffer) {
        if let Ok(value) = serde_json::from_str(&event.data) {
            checkpoints
                .observe_value(event.event_type.as_deref(), &value)
                .await;
            if let Some((mut usage, mode)) = llm_usage_service::extract_reported_usage_from_value(
                event.event_type.as_deref(),
                &value,
            ) {
                if !successful {
                    usage.images = 0;
                }
                accumulator.observe(usage, mode);
            }
        }
    }
}

pub(crate) async fn settle_meter_async(
    billing: std::sync::Arc<crate::services::billing::BillingService>,
    metered: crate::services::billing::MeteredProxyContext,
    platform: PlatformUsage,
    resale: Option<ResaleUsage>,
    model: Option<String>,
) {
    if !metered.is_enabled() {
        return;
    }

    if billing
        .settle_deferred(&metered, platform, resale, model)
        .await
        .is_err()
    {
        let billing_request_id = metered
            .route
            .as_ref()
            .map(|route| route.billing_request_id.as_str())
            .unwrap_or("unknown");
        tracing::warn!(
            billing_request_id,
            "Failed to persist usage settlement intent"
        );
    }
}

/// Threshold below which non-error responses are buffered (so small API
/// responses keep the existing diagnostic-logging path).
const STREAM_SIZE_THRESHOLD: u64 = 256 * 1024;

/// Cap on the bounded response copy kept for LLM usage extraction when a
/// chunked JSON body streams through the passthrough branch. Bodies larger
/// than this fall back to the byte-based token estimate.
///
/// This buffer is a second copy of the body, retained for the lifetime of the
/// response and multiplied by in-flight LLM request concurrency, so the cap is
/// what bounds the handler's worst-case footprint. 512 KiB of JSON is on the
/// order of 100k output tokens in a single non-streaming completion — past what
/// providers will return in one response — so real bodies stay under it. Going
/// over is not a billing regression: the fallback byte estimate is what every
/// one of these responses used before usage capture existed.
pub(crate) const USAGE_CAPTURE_MAX_BYTES: usize = 512 * 1024;

/// Content types that should always be streamed regardless of size.
pub(crate) const STREAMING_CONTENT_TYPES: &[&str] = &[
    "text/event-stream",
    "video/",
    "audio/",
    "application/octet-stream",
    "image/",
    "application/pdf",
];

pub(crate) fn forwardable_response_header(name_lower: &str, is_sse: bool) -> bool {
    if is_sse && name_lower == "content-length" {
        return false;
    }
    ALLOWED_RESPONSE_HEADERS.contains(&name_lower)
}

pub(crate) fn should_stream_response(
    response: &reqwest::Response,
    status: StatusCode,
    is_sse: bool,
) -> bool {
    // SSE always streams (existing behaviour)
    if is_sse {
        return true;
    }

    // 206 Partial Content always streams (range responses)
    if status == StatusCode::PARTIAL_CONTENT {
        return true;
    }

    // Check content type for media / binary types
    if let Some(ct) = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
    {
        let ct_lower = ct.to_lowercase();
        if STREAMING_CONTENT_TYPES
            .iter()
            .any(|prefix| ct_lower.starts_with(prefix))
        {
            return true;
        }
    }

    // Stream when content-length is absent (unknown size) or large
    match response.content_length() {
        None => true,
        Some(len) => len > STREAM_SIZE_THRESHOLD,
    }
}

#[cfg(test)]
#[path = "proxy_http_response_tests.rs"]
mod tests;
