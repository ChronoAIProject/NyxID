//! Measure the escaped MCP result, preserving the interpreter's compact value.
use crate::{Answer, Failure, Limits, Reply, rules};
use program_engine::{Data, Entry, Fault, Outcome, Replay};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Write};

/// Keep the Code profile's compact numeric spelling when serializing Data
/// inside a record. The engine visits scalar values through serde, where a
/// JSON formatter would otherwise emit e.g. -0.0 for -0 or 1e-6 for 0.000001.
pub fn record_json(record: &impl Serialize) -> serde_json::Result<Vec<u8>> {
    struct CodeFormat;
    impl serde_json::ser::Formatter for CodeFormat {
        fn write_f64<W: Write + ?Sized>(&mut self, writer: &mut W, n: f64) -> io::Result<()> {
            if n == 0.0 && n.is_sign_negative() {
                return writer.write_all(b"-0");
            }
            writer.write_all(ryu_js::Buffer::new().format_finite(n).as_bytes())
        }
    }
    let mut bytes = Vec::new();
    record.serialize(&mut serde_json::Serializer::with_formatter(
        &mut bytes, CodeFormat,
    ))?;
    Ok(bytes)
}

#[derive(Clone, Copy, Default)]
pub struct Counts {
    pub calls: u32,
    pub changes: u32,
    pub fuel: u64,
}

#[derive(Clone, Copy)]
pub enum Audience {
    Chat,
    External,
}
impl Audience {
    pub fn budget(self, limits: &Limits) -> usize {
        match self {
            Self::Chat => limits.chat,
            Self::External => limits.external,
        }
    }
}

pub struct Output {
    pub text: String,
    pub error: bool,
}

// The value may itself contain any property name or 64 nested containers.
// Decode metadata independently so user data cannot change delivery checks.
#[derive(serde::Deserialize)]
struct Metadata {
    changes: Option<u32>,
    run: Option<String>,
    status: String,
    error: Option<String>,
}

impl Output {
    pub fn run_id(&self) -> serde_json::Result<Option<String>> {
        serde_json::from_str::<Metadata>(&self.text).map(|meta| meta.run)
    }
    pub fn unknown(&self) -> bool {
        serde_json::from_str::<Metadata>(&self.text)
            .is_ok_and(|meta| meta.error.as_deref() == Some("outcome_unknown"))
    }
    pub fn changes(&self) -> Option<u32> {
        serde_json::from_str::<Metadata>(&self.text).ok()?.changes
    }
    pub fn waiting(&self) -> bool {
        serde_json::from_str::<Metadata>(&self.text).is_ok_and(|meta| meta.status == "waiting")
    }
    pub fn result(&self) -> Value {
        json!({"content":[{"type":"text","text":self.text}],"isError":self.error})
    }
    pub fn from_stored(text: String, audience: Audience, limits: &Limits) -> Self {
        let Ok(meta) = serde_json::from_str::<Metadata>(&text) else {
            return Self::error("storage_unavailable");
        };
        let error = meta.status == "error";
        let out = Self { text, error };
        if rules::fits(
            out.result().to_string().len() as u64,
            audience.budget(limits) as u64,
            0,
            0,
            false,
        ) {
            out
        } else {
            Self::error("storage_unavailable")
        }
    }
    pub fn error(code: &str) -> Self {
        let mut body = json!({"status":"error"});
        set_failure(&mut body, code);
        Self {
            text: body.to_string(),
            error: true,
        }
    }
    pub fn invalid_program() -> Self {
        Self {
            text: json!({
                "status": "error",
                "error": "invalid_input",
                "message": "Saved programs are not available yet. Supply inline code."
            })
            .to_string(),
            error: true,
        }
    }
}

fn data(value: &Value) -> Data {
    Data::new(value).expect("valid public rejection")
}

pub fn failed(message: Option<&str>) -> Data {
    let mut v = json!({"code":"call_failed"});
    if let Some(s) = message {
        v["message"] = json!(s);
    }
    data(&v)
}

/// A complete receipt settles the operation even if an older writer
/// retained only the card text. Never give a partial value to JavaScript.
pub fn unavailable(limits: &Limits, success: bool) -> Reply {
    let message = if success {
        "The operation completed. Any requested change was made. Its full answer is unavailable. Do not repeat the change."
    } else {
        "The operation failed. Its full answer is unavailable."
    };
    Reply::Known(Err(data(&json!({
        "code":"answer_too_large", "max_bytes":limits.answer, "message":message
    }))))
}

pub fn business(limits: &Limits, blocks: &[Value], error: bool, message: Option<&str>) -> Reply {
    let text = match blocks {
        [one] if one["type"] == "text" => one["text"].as_str(),
        _ => None,
    };
    let raw = || {
        Value::String(
            text.map(str::to_owned)
                .unwrap_or_else(|| json!(blocks).to_string()),
        )
    };
    let value = match text {
        Some(s) => Data::parse(s.as_bytes()),
        None => Data::new(&json!(blocks)),
    }
    .unwrap_or_else(|_| data(&raw()));
    if !error {
        return if value.len() > limits.answer {
            unavailable(limits, true)
        } else {
            Reply::Known(Ok(value))
        };
    }
    let mut envelope = json!({"code":"tool_error"});
    if let Some(s) = message {
        envelope["message"] = json!(s);
    }
    envelope["value"] = value.to_json();
    let rejection = Data::new(&envelope).unwrap_or_else(|_| {
        envelope["value"] = raw();
        data(&envelope)
    });
    if rejection.len() > limits.answer {
        unavailable(limits, false)
    } else {
        Reply::Known(Err(rejection))
    }
}

pub fn waiting(wait: &crate::Wait) -> Result<Output, Failure> {
    let expiry = i64::try_from(wait.pending.expires_ms)
        .ok()
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
        .ok_or(Failure("storage_unavailable"))?;
    let mut meta = base(&wait.id, wait.counts, "waiting");
    meta["reason"] = json!(wait.pending.reason);
    meta["call"] = json!(wait.position);
    meta["expires_at"] = json!(expiry);
    Ok(encode(&meta, None))
}

pub(crate) fn base(id: &str, counts: Counts, status: &str) -> Value {
    json!({"run":id,"calls":counts.calls,"changes":counts.changes,"fuel":counts.fuel,"repeated":false,"status":status})
}

fn encode(meta: &Value, value: Option<&str>) -> Output {
    let mut text = meta.to_string();
    if let Some(value) = value {
        text.pop();
        text.push_str(",\"value\":");
        text.push_str(value);
        text.push('}');
    }
    Output {
        text,
        error: meta["status"] == "error",
    }
}

fn fits(out: &Output, budget: usize, kept: usize, full: u64, marked: bool) -> bool {
    rules::fits(
        out.result().to_string().len() as u64,
        budget as u64,
        kept as u64,
        full,
        marked,
    )
}

fn preview(mut meta: Value, key: &str, text: &str, bytes: u64, budget: usize) -> Output {
    meta["truncated"] = json!(true);
    meta["full_bytes"] = json!(bytes);
    let mut lo = 0;
    let mut hi = text.len().min(budget);
    while lo < hi {
        let mid = (hi + lo).div_ceil(2);
        let prefix = &text[..text.floor_char_boundary(mid)];
        meta[key] = json!(prefix);
        if fits(&encode(&meta, None), budget, prefix.len(), bytes, true) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    meta[key] = json!(&text[..text.floor_char_boundary(lo)]);
    encode(&meta, None)
}

fn set_failure(body: &mut Value, code: &str) {
    let (public, message) = match code {
        "invalid_result" => (
            code,
            "Return only JSON values. Use strings, finite numbers, booleans, null, arrays and plain objects. Remove NaN, Infinity, functions, symbols, big integers, getters and cycles.",
        ),
        "invalid_arguments" => (
            code,
            "Pass one JSON object matching the tool's arguments. Use strings, finite numbers, booleans, null, arrays and plain objects. Remove NaN, Infinity, functions, symbols, big integers, getters and cycles.",
        ),
        "owner_running_limit" => (
            "capacity_limit",
            "This owner has reached the limit of running programs.",
        ),
        "owner_waiting_limit" => (
            "waiting_limit",
            "This owner has reached the limit of waiting programs.",
        ),
        "waiting_limit" => {
            // The host fills this caller-only list at delivery, including
            // on repeat. An owner's aggregate limit never carries IDs.
            body["waiting_runs"] = json!([]);
            (
                "waiting_limit",
                "This caller has reached the limit of waiting programs.",
            )
        }
        "running_limit" => (
            "running_limit",
            "This caller has reached the limit of running programs.",
        ),
        _ => {
            body["error"] = json!(code);
            return;
        }
    };
    body["error"] = json!(public);
    body["message"] = json!(message);
}

pub fn failure(limits: &Limits, id: &str, counts: Counts, f: Failure, call: Option<u32>) -> Output {
    let mut m = base(id, counts, "error");
    set_failure(&mut m, f.0);
    if let Some(n) = call {
        m["call"] = json!(n);
    }
    match f.0 {
        "answer_too_large" => m["max_bytes"] = json!(limits.answer),
        "answers_too_large" => m["max_bytes"] = json!(limits.answers),
        _ => {}
    }
    encode(&m, None)
}

pub(crate) fn terminal(
    limits: &Limits,
    id: &str,
    c: Counts,
    replay: &Replay,
    history: &[Entry],
    audience: Audience,
) -> Output {
    let budget = audience.budget(limits);
    let (s, bytes, cut) = match &replay.outcome {
        Outcome::Done(v) => (v.as_str(), v.len() as u64, false),
        Outcome::Cut { prefix, full_bytes } => (prefix.as_str(), *full_bytes, true),
        Outcome::Failed(f) => return fault(limits, id, c, f, history, budget),
        Outcome::Waiting(_) => unreachable!(),
    };
    let mut m = base(id, c, "done");
    let mut log = replay.log.clone();
    loop {
        m["log"] = json!(log);
        if !cut && s.len() <= budget {
            let out = encode(&m, Some(s));
            if fits(&out, budget, s.len(), bytes, false) {
                return out;
            }
        }
        if log.is_empty() || log == ["[truncated]"] {
            break;
        }
        if log.last().is_some_and(|l| l == "[truncated]") {
            log.pop();
        }
        log.pop();
        log.push("[truncated]".into());
    }
    preview(m, "value", s, bytes, budget)
}

fn fault(
    limits: &Limits,
    id: &str,
    c: Counts,
    f: &Fault,
    history: &[Entry],
    budget: usize,
) -> Output {
    let mut m = base(id, c, "error");
    let code = match f {
        Fault::Syntax {
            message,
            line,
            column,
        }
        | Fault::Uncaught {
            message,
            line,
            column,
            ..
        } => {
            m["message"] = json!(&message[..message.floor_char_boundary(limits.diagnostic)]);
            m["line"] = json!(*line);
            m["column"] = json!(*column);
            if let Fault::Uncaught {
                answer: Some(n), ..
            } = f
                && let Some(Entry::Answer(_, Err(reason))) = history
                    .iter()
                    .find(|e| matches!(e,Entry::Answer(i,_) if i==n))
            {
                let reason = reason.to_json();
                m["call"] = json!(n);
                m["error"] = reason["code"].clone();
                if reason["code"] == "answer_too_large" {
                    m["max_bytes"] = json!(limits.answer);
                }
                m.as_object_mut().unwrap().remove("message");
                if let Some(msg) = reason["message"].as_str() {
                    m["message"] = json!(msg);
                    if !fits(
                        &encode(&m, None),
                        budget,
                        msg.len(),
                        msg.len() as u64,
                        false,
                    ) {
                        return preview(m, "message", msg, msg.len() as u64, budget);
                    }
                }
                return encode(&m, None);
            }
            if matches!(f, Fault::Syntax { .. }) {
                "syntax_error"
            } else {
                "uncaught"
            }
        }
        Fault::RequestLimit => "call_limit",
        Fault::Unsettled => "unsettled",
        Fault::InvalidResult => "invalid_result",
        Fault::InvalidRequest => "invalid_arguments",
        Fault::Steps => "fuel_limit",
        Fault::Memory | Fault::Depth => "memory_limit",
    };
    set_failure(&mut m, code);
    let out = encode(&m, None);
    if !fits(&out, budget, 0, 0, false)
        && let Some(message) = m["message"].as_str().map(str::to_owned)
    {
        return preview(m, "message", &message, message.len() as u64, budget);
    }
    out
}

impl Serialize for Output {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Parse each field as Code data. Raw JSON fragments can interpret
        // a user property as a serializer directive and refuse the record.
        serde_json::from_str::<BTreeMap<String, Data>>(&self.text)
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

pub(crate) fn bytes(answer: &Answer) -> u64 {
    let (Ok(v) | Err(v)) = answer;
    v.len() as u64
}
