//! Opt-in admission estimates for ordinary text generation, independent of usage capture.
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};

pub(super) const DEFAULT_LLM_OUTPUT_RESERVE: i64 = 4_096;
const PER_IMAGE_INPUT_TOKENS: i64 = 1_600;

#[derive(Clone, Copy, Debug)]
pub(super) struct LlmTokenBound {
    pub input: i64,
    pub output: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextProtocol {
    ChatCompletions,
    Responses,
    Messages,
    GeminiGenerate,
}

pub(super) fn protocol(method: &str, path: &str) -> Option<TextProtocol> {
    if !method.eq_ignore_ascii_case("POST") {
        return None;
    }
    let path = path.split('?').next().unwrap_or(path).trim_matches('/');
    for (suffix, protocol) in [
        ("chat/completions", TextProtocol::ChatCompletions),
        ("completions", TextProtocol::ChatCompletions),
        ("responses", TextProtocol::Responses),
        ("responses/compact", TextProtocol::Responses),
        ("messages", TextProtocol::Messages),
    ] {
        if path == suffix || path.ends_with(&format!("/{suffix}")) {
            return Some(protocol);
        }
    }
    (path.ends_with(":generateContent") || path.ends_with(":streamGenerateContent"))
        .then_some(TextProtocol::GeminiGenerate)
}

fn merge_positive(slot: &mut Option<i64>, value: Option<i64>) {
    if let Some(value) = value.filter(|&n| n > 0) {
        *slot = Some(slot.unwrap_or(0).max(value));
    }
}

fn base64_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b'_')
}

fn base64_data_uri(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("data:") else {
        return false;
    };
    let Some((header, payload)) = rest.split_once(',') else {
        return false;
    };
    header.len() <= 128
        && header.ends_with(";base64")
        && !header.bytes().any(|b| b.is_ascii_whitespace())
        && !payload.is_empty()
        && payload.bytes().all(base64_byte)
}

#[derive(Default)]
struct Caps {
    output: Option<i64>,
    completion: Option<i64>,
    tokens: Option<i64>,
    gemini_output: Option<i64>,
    n: Option<i64>,
    candidates: Option<i64>,
    thinking: Option<i64>,
    media_bytes: i64,
    images: i64,
}

#[derive(Clone, Copy)]
enum Scope {
    Root,
    Generation,
    Thinking,
    Other,
}
struct Scan<'a> {
    caps: &'a mut Caps,
    scope: Scope,
}

impl<'de> DeserializeSeed<'de> for Scan<'_> {
    type Value = Option<i64>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Scan<'_> {
    type Value = Option<i64>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON request")
    }
    fn visit_i64<E: serde::de::Error>(self, n: i64) -> Result<Self::Value, E> {
        Ok(Some(n))
    }
    fn visit_u64<E: serde::de::Error>(self, n: u64) -> Result<Self::Value, E> {
        Ok(Some(i64::try_from(n).unwrap_or(i64::MAX)))
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        if value.len() >= 1_024 && (base64_data_uri(value) || value.bytes().all(base64_byte)) {
            self.caps.media_bytes = self.caps.media_bytes.saturating_add(value.len() as i64);
            self.caps.images = self.caps.images.saturating_add(1);
        }
        Ok(None)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq
            .next_element_seed(Scan {
                caps: self.caps,
                scope: Scope::Other,
            })?
            .is_some()
        {}
        Ok(None)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            let scope = match (self.scope, key.as_ref()) {
                (Scope::Root, "generationConfig") => Scope::Generation,
                (Scope::Generation, "thinkingConfig") => Scope::Thinking,
                _ => Scope::Other,
            };
            let n = map.next_value_seed(Scan {
                caps: self.caps,
                scope,
            })?;
            match (self.scope, key.as_ref()) {
                (Scope::Root, "max_output_tokens") => merge_positive(&mut self.caps.output, n),
                (Scope::Root, "max_completion_tokens") => {
                    merge_positive(&mut self.caps.completion, n)
                }
                (Scope::Root, "max_tokens") => merge_positive(&mut self.caps.tokens, n),
                (Scope::Root, "n") => merge_positive(&mut self.caps.n, n),
                (Scope::Generation, "maxOutputTokens") => {
                    merge_positive(&mut self.caps.gemini_output, n)
                }
                (Scope::Generation, "candidateCount") => {
                    merge_positive(&mut self.caps.candidates, n)
                }
                (Scope::Thinking, "thinkingBudget") => merge_positive(&mut self.caps.thinking, n),
                _ => {}
            }
        }
        Ok(None)
    }
}

pub(super) fn estimate(
    protocol: TextProtocol,
    body: Option<&[u8]>,
    content_length: Option<u64>,
    body_limit: usize,
) -> (LlmTokenBound, i64) {
    let mut caps = Caps::default();
    if let Some(body) = body {
        let mut deserializer = serde_json::Deserializer::from_slice(body);
        if (Scan {
            caps: &mut caps,
            scope: Scope::Root,
        })
        .deserialize(&mut deserializer)
        .is_err()
            || deserializer.end().is_err()
        {
            caps = Caps::default();
        }
    }
    let bytes = body
        .map(|b| b.len() as u64)
        .or(content_length)
        .unwrap_or(0)
        .min(i64::MAX as u64) as i64;
    let text = bytes.saturating_sub(caps.media_bytes).max(0);
    let input = if bytes == 0 {
        0
    } else {
        crate::services::llm_usage_service::estimate_tokens_from_bytes(text)
            .saturating_add(caps.images.saturating_mul(PER_IMAGE_INPUT_TOKENS))
            .min(i64::try_from(body_limit / 4).unwrap_or(i64::MAX))
    };
    let (cap, candidates, thinking) = match protocol {
        TextProtocol::ChatCompletions => (caps.completion.max(caps.tokens), caps.n.unwrap_or(1), 0),
        TextProtocol::Responses => (caps.output, 1, 0),
        TextProtocol::Messages => (caps.tokens, 1, 0),
        TextProtocol::GeminiGenerate => (
            caps.gemini_output,
            caps.candidates.unwrap_or(1),
            caps.thinking.unwrap_or(0).clamp(0, 131_072),
        ),
    };
    let output = cap
        .unwrap_or(DEFAULT_LLM_OUTPUT_RESERVE)
        .clamp(1, 131_072)
        .saturating_add(thinking)
        .saturating_mul(candidates.clamp(1, 16));
    (LlmTokenBound { input, output }, caps.n.unwrap_or(1).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    const LIMIT: usize = 10 * 1024 * 1024;

    fn bound(path: &str, body: &str) -> (LlmTokenBound, i64) {
        estimate(
            protocol("POST", path).unwrap(),
            Some(body.as_bytes()),
            None,
            LIMIT,
        )
    }

    #[test]
    fn llm_bound_protocol_caps_candidates_and_defaults() {
        for (path, body, output) in [
            (
                "v1/chat/completions",
                r#"{"max_output_tokens":1,"max_tokens":16384}"#,
                16_384,
            ),
            ("v1/chat/completions", r#"{"max_output_tokens":1}"#, 4_096),
            ("v1/responses", r#"{"max_tokens":1}"#, 4_096),
            ("v1/messages", r#"{"max_output_tokens":1,"n":8}"#, 4_096),
            (
                "v1/chat/completions",
                r#"{"max_completion_tokens":1,"max_tokens":16384}"#,
                16_384,
            ),
            (
                "v1/completions",
                r#"{"max_completion_tokens":9,"max_tokens":4,"n":3}"#,
                27,
            ),
            ("v1/messages", r#"{"max_tokens":256,"n":8}"#, 256),
            (
                "v1/responses/compact",
                r#"{"max_output_tokens":17,"max_tokens":400,"n":8}"#,
                17,
            ),
            (
                "models/x:generateContent",
                r#"{"n":8,"max_tokens":99999,"generationConfig":{"maxOutputTokens":128,"candidateCount":2,"thinkingConfig":{"thinkingBudget":32}}}"#,
                320,
            ),
            (
                "v1/chat/completions",
                r#"{"n":999,"max_tokens":999999}"#,
                16 * 131_072,
            ),
            ("v1/chat/completions", r#"{"max_tokens":"invalid"}"#, 4_096),
            (
                "v1/chat/completions",
                r#"{"messages":[{"content":"hello"}]}"#,
                4_096,
            ),
            ("v1/chat/completions", "not json", 4_096),
            (
                "v1/chat/completions",
                r#"{"max_tokens":256,"generationConfig":{"candidateCount":8,"thinkingConfig":{"thinkingBudget":1000}}}"#,
                256,
            ),
        ] {
            let (bound, _) = bound(path, body);
            assert_eq!(bound.output, output, "{path}: {body}");
            assert_eq!(bound.input, ((body.len() as i64 + 3) / 4).max(1), "{body}");
        }
        let protocol = TextProtocol::ChatCompletions;
        let (bound, _) = estimate(protocol, None, Some(400), LIMIT);
        assert_eq!((bound.input, bound.output), (100, 4_096));
        assert_eq!(estimate(protocol, None, None, LIMIT).0.input, 0);
        assert_eq!(
            estimate(protocol, None, Some(u64::MAX), LIMIT).0.input,
            LIMIT as i64 / 4
        );
    }

    #[test]
    fn llm_bound_nonpositive_and_duplicate_caps_cannot_downgrade() {
        for invalid in ["0", "-1", "null", r#""bad""#] {
            for (path, body) in [
                (
                    "chat/completions",
                    format!(r#"{{"max_tokens":{invalid},"n":{invalid}}}"#),
                ),
                ("responses", format!(r#"{{"max_output_tokens":{invalid}}}"#)),
                ("messages", format!(r#"{{"max_tokens":{invalid}}}"#)),
                (
                    "x:generateContent",
                    format!(
                        r#"{{"generationConfig":{{"maxOutputTokens":{invalid},"candidateCount":{invalid},"thinkingConfig":{{"thinkingBudget":{invalid}}}}}}}"#
                    ),
                ),
            ] {
                let (bound, images) = bound(path, &body);
                assert_eq!((bound.output, images), (4_096, 1), "{path}: {body}");
            }
        }
        for later in ["0", "-1", "1", "null", r#""bad""#] {
            for (path, body) in [
                (
                    "chat/completions",
                    format!(r#"{{"max_tokens":16384,"max_tokens":{later}}}"#),
                ),
                (
                    "chat/completions",
                    format!(r#"{{"max_completion_tokens":16384,"max_completion_tokens":{later}}}"#),
                ),
                (
                    "responses",
                    format!(r#"{{"max_output_tokens":16384,"max_output_tokens":{later}}}"#),
                ),
                (
                    "x:generateContent",
                    format!(
                        r#"{{"generationConfig":{{"maxOutputTokens":16384,"maxOutputTokens":{later}}}}}"#
                    ),
                ),
            ] {
                assert_eq!(bound(path, &body).0.output, 16_384, "{path}: {body}");
            }
        }
        assert_eq!(
            bound("completions", r#"{"max_tokens":8,"n":3,"n":1,"n":"bad"}"#)
                .0
                .output,
            24
        );
        assert_eq!(bound("x:generateContent", r#"{"generationConfig":{"maxOutputTokens":8,"candidateCount":3,"candidateCount":0,"thinkingConfig":{"thinkingBudget":32,"thinkingBudget":1}}}"#).0.output, 120);
        // Images retain the separately requested n even on protocols with one text candidate.
        assert_eq!(bound("messages", r#"{"max_tokens":8,"n":99}"#).1, 99);
    }

    #[test]
    fn llm_bound_media_is_estimated_once_without_payload_inflation() {
        for payload in [
            "A".repeat(2 * 1024 * 1024),
            format!("data:image/png;base64,{}", "A".repeat(2048)),
        ] {
            let body = serde_json::to_string(&serde_json::json!({"messages":[{"content":[{"source":{"data":payload}}]}],"max_tokens":256})).unwrap();
            let (bound, _) = bound("messages", &body);
            assert_eq!(bound.output, 256);
            let text_bytes = body.len() - payload.len();
            assert_eq!(bound.input, ((text_bytes as i64 + 3) / 4).max(1) + 1_600);
        }
    }

    #[test]
    fn llm_bound_data_prefix_plain_text_and_sse_are_not_media() {
        for payload in [
            format!("data: {}", "hello world ".repeat(500)),
            "data: {\"id\":\"1\"}\n\n".repeat(120),
            format!("data:image/png,{}", "A".repeat(2048)),
            format!("data:image/ png;base64,{}", "A".repeat(2048)),
            format!("data:{};base64,{}", "x".repeat(129), "A".repeat(2048)),
            format!("data:image/png;base64,{}!", "A".repeat(2048)),
        ] {
            let body = serde_json::to_string(
                &serde_json::json!({"messages":[{"content":payload}],"max_tokens":8}),
            )
            .unwrap();
            assert_eq!(
                bound("messages", &body).0.input,
                (body.len() as i64 + 3) / 4,
                "{payload}"
            );
        }
        assert!(!base64_data_uri("data:image/png;base64,"));
    }

    #[test]
    fn llm_bound_only_matches_text_post_routes() {
        for (path, expected) in [
            ("v1/chat/completions", TextProtocol::ChatCompletions),
            ("v1/completions", TextProtocol::ChatCompletions),
            ("/proxy/foo/v1/responses?x=1", TextProtocol::Responses),
            ("responses/compact", TextProtocol::Responses),
            ("v1/messages", TextProtocol::Messages),
            (
                "v1beta/models/x:streamGenerateContent",
                TextProtocol::GeminiGenerate,
            ),
            (
                "v1beta/models/x:generateContent",
                TextProtocol::GeminiGenerate,
            ),
        ] {
            assert_eq!(protocol("POST", path), Some(expected), "{path}");
            assert_eq!(protocol("GET", path), None);
        }
        for path in [
            "v1/embeddings",
            "v1/images/generations",
            "v1/audio/transcriptions",
            "models/x:predict",
            "responses/id",
        ] {
            assert_eq!(protocol("POST", path), None, "{path}");
        }
    }
}
