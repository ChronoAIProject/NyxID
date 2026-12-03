//! Opt-in admission estimates for ordinary text generation, independent of usage capture.
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};

pub(super) const DEFAULT_LLM_OUTPUT_RESERVE: i64 = 4_096;
const PER_IMAGE_INPUT_TOKENS: i64 = 1_600;

#[derive(Clone, Copy, Debug)]
pub(super) struct LlmTokenBound {
    pub input: i64,
    pub output: i64,
}

pub(super) fn text_generation(method: &str, path: &str) -> bool {
    if !method.eq_ignore_ascii_case("POST") {
        return false;
    }
    let path = path.split('?').next().unwrap_or(path).trim_matches('/');
    [
        "chat/completions",
        "completions",
        "responses",
        "responses/compact",
        "messages",
    ]
    .iter()
    .any(|suffix| path == *suffix || path.ends_with(&format!("/{suffix}")))
        || path.ends_with(":generateContent")
        || path.ends_with(":streamGenerateContent")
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
        if value.len() >= 1_024
            && (value.starts_with("data:")
                || value.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_')
                }))
        {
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
                (Scope::Root, "max_output_tokens") => self.caps.output = n,
                (Scope::Root, "max_completion_tokens") => self.caps.completion = n,
                (Scope::Root, "max_tokens") => self.caps.tokens = n,
                (Scope::Root, "n") => self.caps.n = n,
                (Scope::Generation, "maxOutputTokens") => self.caps.gemini_output = n,
                (Scope::Generation, "candidateCount") => self.caps.candidates = n,
                (Scope::Thinking, "thinkingBudget") => self.caps.thinking = n,
                _ => {}
            }
        }
        Ok(None)
    }
}

pub(super) fn estimate(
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
    let candidates = caps.n.or(caps.candidates).unwrap_or(1).clamp(1, 16);
    let output = caps
        .output
        .or(caps.completion)
        .or(caps.tokens)
        .or(caps.gemini_output)
        .unwrap_or(DEFAULT_LLM_OUTPUT_RESERVE)
        .clamp(1, 131_072)
        .saturating_add(caps.thinking.unwrap_or(0).clamp(0, 131_072))
        .saturating_mul(candidates);
    (LlmTokenBound { input, output }, caps.n.unwrap_or(1).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    const LIMIT: usize = 10 * 1024 * 1024;

    #[test]
    fn llm_bound_protocol_caps_candidates_and_defaults() {
        for (body, output) in [
            (
                r#"{"max_output_tokens":17,"max_completion_tokens":9,"max_tokens":4}"#,
                17,
            ),
            (r#"{"max_completion_tokens":9,"max_tokens":4,"n":3}"#, 27),
            (r#"{"max_tokens":256}"#, 256),
            (
                r#"{"generationConfig":{"maxOutputTokens":128,"candidateCount":2,"thinkingConfig":{"thinkingBudget":32}}}"#,
                320,
            ),
            (r#"{"n":999,"max_tokens":999999}"#, 16 * 131_072),
            (r#"{"n":0,"max_tokens":0}"#, 1),
            (r#"{"max_tokens":"invalid"}"#, 4_096),
            (r#"{"messages":[{"content":"hello"}]}"#, 4_096),
            ("not json", 4_096),
        ] {
            let (bound, _) = estimate(Some(body.as_bytes()), None, LIMIT);
            assert_eq!(bound.output, output, "{body}");
            assert_eq!(bound.input, ((body.len() as i64 + 3) / 4).max(1), "{body}");
        }
        let (bound, _) = estimate(None, Some(400), LIMIT);
        assert_eq!((bound.input, bound.output), (100, 4_096));
        assert_eq!(estimate(None, None, LIMIT).0.input, 0);
        assert_eq!(
            estimate(None, Some(u64::MAX), LIMIT).0.input,
            LIMIT as i64 / 4
        );
    }

    #[test]
    fn llm_bound_media_is_estimated_once_without_payload_inflation() {
        for payload in [
            "A".repeat(2 * 1024 * 1024),
            format!("data:image/png;base64,{}", "A".repeat(2048)),
        ] {
            let body = serde_json::to_vec(&serde_json::json!({"messages":[{"content":[{"source":{"data":payload}}]}],"max_tokens":256})).unwrap();
            let (bound, _) = estimate(Some(&body), None, LIMIT);
            assert_eq!(bound.output, 256);
            assert!((1_600..1_700).contains(&bound.input), "{bound:?}");
        }
    }

    #[test]
    fn llm_bound_only_matches_text_post_routes() {
        for path in [
            "v1/chat/completions",
            "/proxy/foo/v1/responses",
            "responses/compact",
            "v1/messages",
            "v1beta/models/x:streamGenerateContent",
        ] {
            assert!(text_generation("POST", path), "{path}");
            assert!(!text_generation("GET", path));
        }
        for path in [
            "v1/embeddings",
            "v1/images/generations",
            "v1/audio/transcriptions",
            "models/x:predict",
            "responses/id",
        ] {
            assert!(!text_generation("POST", path), "{path}");
        }
    }
}
