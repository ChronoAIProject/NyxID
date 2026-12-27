use super::{LlmTranslator, get_translator};
use crate::errors::{AppError, AppResult};
use crate::services::{
    assistant_service_execution::HttpProjection, chatgpt_translator,
    delegation_service::DelegatedCredential, llm_usage_service, proxy_service::ProxyTarget,
};
use axum::http::HeaderMap;
use bytes::Bytes;
use serde_json::Value;

pub(crate) struct Protocol<'a> {
    slug: &'a str,
    translator: Box<dyn LlmTranslator>,
}

pub(crate) struct Prepared {
    pub path: String,
    pub body: Bytes,
    pub projection: HttpProjection,
    pub subscription: Option<Subscription>,
}

pub(crate) struct Subscription {
    pub body: Value,
    pub stream: bool,
    pub chat: bool,
    pub model: Option<String>,
}

pub(crate) enum ResponseFormat {
    Passthrough,
    Json(Box<dyn LlmTranslator>),
    Stream(Box<dyn LlmTranslator>),
}

pub(crate) fn force_stream_usage_bytes_for_provider(slug: &str, path: &str, body: Bytes) -> Bytes {
    if !body.is_empty() && normalizes_usage(slug, path) {
        llm_usage_service::force_stream_usage_bytes(body)
    } else {
        body
    }
}

fn normalizes_usage(slug: &str, path: &str) -> bool {
    matches!(slug, "openai" | "deepseek" | "xai") && path.contains("chat/completions")
}

impl<'a> Protocol<'a> {
    pub fn new(slug: &'a str) -> Self {
        Self {
            slug,
            translator: get_translator(slug),
        }
    }

    // Only scoped subscription requests translate before the denial preflight.
    pub fn scoped_provider(&self, path: &str, raw: &Bytes) -> AppResult<Option<Prepared>> {
        if self.translator.uses_subscription_transport() && !raw.is_empty() {
            return self
                .translate_provider(path, raw, "Invalid request JSON")
                .map(Some);
        }
        Ok(None)
    }

    fn translate_provider(&self, path: &str, raw: &Bytes, error: &str) -> AppResult<Prepared> {
        let json = serde_json::from_slice(raw).map_err(|_| AppError::BadRequest(error.into()))?;
        self.translated(path, &json, true)
    }

    pub fn provider(&self, path: &str, raw: &Bytes) -> AppResult<Prepared> {
        let subscription = self.translator.uses_subscription_transport();
        if subscription && !raw.is_empty() {
            return self.translate_provider(path, raw, "Invalid model request");
        }
        // Empty subscription requests still replace caller headers but use the proxy.
        Ok(Prepared {
            path: path.into(),
            body: force_stream_usage_bytes_for_provider(self.slug, path, raw.clone()),
            projection: HttpProjection {
                apply_agent_override: false,
                replace_headers: subscription,
                ..Default::default()
            },
            subscription: None,
        })
    }

    pub fn gateway(&self, path: &str, json: &Value, raw: &Bytes) -> AppResult<Prepared> {
        if self.translator.needs_translation() {
            return self.translated(path, json, false);
        }
        // Model-routed passthrough forwards the original bytes, including stream_options.
        Ok(Prepared {
            path: path.into(),
            body: raw.clone(),
            projection: HttpProjection {
                apply_agent_override: false,
                base_url: self.translator.gateway_base_url().map(str::to_owned),
                ..Default::default()
            },
            subscription: None,
        })
    }

    fn translated(&self, path: &str, json: &Value, provider_entry: bool) -> AppResult<Prepared> {
        let translated = self.translator.translate_request(path, json)?;
        let body = serde_json::to_vec(&translated.body).map_err(|error| {
            if provider_entry {
                AppError::BadRequest("Invalid model request".into())
            } else {
                AppError::Internal(format!("Failed to serialize translated request: {error}"))
            }
        })?;
        let subscription = self.translator.uses_subscription_transport();
        Ok(Prepared {
            path: translated.path,
            body: body.into(),
            projection: HttpProjection {
                apply_agent_override: false,
                replace_headers: subscription,
                base_url: self.translator.gateway_base_url().map(str::to_owned),
                extra_headers: if subscription {
                    chatgpt_translator::execution_headers()
                } else {
                    translated.extra_headers
                },
                ..Default::default()
            },
            subscription: subscription.then(|| Subscription {
                body: translated.body,
                stream: json.get("stream").and_then(Value::as_bool) == Some(true),
                chat: path.contains("chat/completions"),
                model: json.get("model").and_then(Value::as_str).map(str::to_owned),
            }),
        })
    }

    pub fn provider_paths(
        &self,
        path: String,
        forwarding: Option<&str>,
        dispatch: &mut String,
    ) -> String {
        if self.translator.uses_subscription_transport() {
            return path;
        }
        let path = forwarding.map(str::to_owned).unwrap_or(path);
        dispatch.clone_from(&path);
        path
    }

    // Forwarding can change whether a provider path calls for stream normalization.
    // The admission projection remains tied to the path used during resolution.
    pub fn provider_wire_body(
        &self,
        original: &str,
        path: &str,
        raw: &Bytes,
        projected: &Bytes,
    ) -> Bytes {
        if normalizes_usage(self.slug, original) != normalizes_usage(self.slug, path) {
            force_stream_usage_bytes_for_provider(self.slug, path, raw.clone())
        } else {
            projected.clone()
        }
    }

    pub fn permission_headers(&self, headers: &HeaderMap) -> HeaderMap {
        if self.translator.uses_subscription_transport() {
            chatgpt_translator::execution_header_map()
        } else {
            headers.clone()
        }
    }

    pub fn selected_bearer(&self, target: &ProxyTarget) -> Option<DelegatedCredential> {
        (self.translator.uses_subscription_transport() && target.auth_method == "bearer").then(
            || DelegatedCredential {
                provider_slug: self.slug.into(),
                injection_method: "bearer".into(),
                injection_key: "Authorization".into(),
                credential: target.credential.clone(),
            },
        )
    }

    pub fn apply_gateway_headers(
        &self,
        projection: &HttpProjection,
        headers: &mut HeaderMap,
        delegated: &mut Vec<DelegatedCredential>,
    ) {
        if projection.replace_headers {
            return;
        }
        for (key, value) in &projection.extra_headers {
            headers.remove(key.as_str());
            delegated.push(DelegatedCredential {
                provider_slug: self.slug.into(),
                injection_method: "header".into(),
                injection_key: key.clone(),
                credential: value.clone().into(),
            });
        }
    }

    pub fn response(self, redirect: bool, streaming: bool) -> ResponseFormat {
        if redirect || !self.translator.needs_translation() {
            ResponseFormat::Passthrough
        } else if streaming {
            ResponseFormat::Stream(self.translator)
        } else {
            ResponseFormat::Json(self.translator)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_projection_matches_the_request_for_both_entries() {
        let protocol = Protocol::new("openai-codex");
        let path = "chat/completions";
        let raw = Bytes::from_static(
            br#"{ "model":"gpt-5", "messages":[{"role":"user","content":"hello"}] }"#,
        );
        let json = serde_json::from_slice(&raw).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-private", "caller".parse().unwrap());
        for request in [
            protocol.gateway(path, &json, &raw).unwrap(),
            protocol.provider(path, &raw).unwrap(),
            protocol.scoped_provider(path, &raw).unwrap().unwrap(),
        ] {
            let transport = request.subscription.unwrap();
            assert_eq!(request.path, "responses");
            assert!(transport.chat);
            assert!(!transport.stream);
            assert_eq!(transport.body["stream"], true);
            assert_eq!(request.body, serde_json::to_vec(&transport.body).unwrap());
            assert!(request.projection.replace_headers);
            assert_eq!(
                request.projection.extra_headers,
                chatgpt_translator::execution_headers()
            );
            assert_eq!(
                protocol.permission_headers(&headers),
                chatgpt_translator::execution_header_map()
            );
        }
        let empty = protocol.provider(path, &Bytes::new()).unwrap();
        assert!(empty.subscription.is_none());
        assert!(empty.projection.replace_headers);
        assert!(empty.projection.base_url.is_none());
    }

    #[test]
    fn provider_rewrite_uses_final_path_for_wire_bytes_only() {
        let protocol = Protocol::new("openai");
        let raw = Bytes::from_static(br#"{ "stream":true }"#);
        let request = protocol.provider("chat/completions", &raw).unwrap();
        assert_ne!(request.body, raw);
        assert_eq!(
            protocol.provider_wire_body("chat/completions", "responses", &raw, &request.body),
            raw
        );
        assert_eq!(
            protocol.provider_wire_body("responses", "chat/completions", &raw, &raw),
            request.body
        );
    }
}
