use super::*;
use nyxid_machine::desktop::{DesktopControlWait, DesktopDeliveryState, DesktopInputRecoveryV1};
use std::borrow::Cow;
use uuid::Uuid;

fn validate_snapshot(
    value: Value,
    runtime_id: &str,
    session_id: Uuid,
) -> Option<DesktopInputRecoveryV1> {
    let snapshot = serde_json::from_value::<DesktopInputRecoveryV1>(value).ok()?;
    (!runtime_id.is_empty()
        && runtime_id.len() <= 128
        && runtime_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        && snapshot.runtime_id == runtime_id
        && snapshot.session_id == session_id)
        .then_some(snapshot)
}

pub(super) fn command_result(
    operation: Operation,
    mut result: Value,
    runtime_id: &str,
    session_id: &str,
) -> AppResult<Option<DesktopInputRecoveryV1>> {
    let session_id = Uuid::parse_str(session_id).map_err(|_| AppError::MachineNotAllowed)?;
    if let Some(error) = result.get_mut("error") {
        if operation == Operation::DesktopControl
            && error["reason"] == "input_delivery_uncertain"
            && error["input_paused"] == true
        {
            let snapshot =
                validate_snapshot(error["input_recovery"].take(), runtime_id, session_id)
                    .filter(|snapshot| snapshot.delivery_state != DesktopDeliveryState::Confirmed);
            return Err(AppError::MachineDesktopInputUncertain(
                snapshot.map(Box::new),
            ));
        }
        return Err(AppError::MachineBrowserUnavailable);
    }
    Ok(result
        .as_object_mut()
        .filter(|_| operation == Operation::DesktopOpen)
        .and_then(|fields| fields.remove("input_recovery"))
        .and_then(|value| validate_snapshot(value, runtime_id, session_id)))
}

pub(super) fn viewer_frame<'a>(data: &'a [u8], runtime_id: &str) -> Option<Cow<'a, [u8]>> {
    let Ok(frame) = Frame::decode(data) else {
        return Some(Cow::Borrowed(data));
    };
    if frame.kind != Kind::DesktopActivity {
        return Some(Cow::Borrowed(data));
    }
    let Ok(mut activity) = serde_json::from_slice::<serde_json::Map<String, Value>>(frame.bytes)
    else {
        return Some(Cow::Borrowed(data));
    };
    let Some(snapshot) = activity.remove("input_recovery") else {
        return Some(Cow::Borrowed(data));
    };
    if activity
        .get("event")
        .is_some_and(|event| event == "input_error")
        && let Some(snapshot) = validate_snapshot(snapshot, runtime_id, frame.id)
    {
        activity.insert("input_recovery".into(), json!(snapshot));
    }
    let bytes = serde_json::to_vec(&activity).ok()?;
    Frame {
        bytes: &bytes,
        ..frame
    }
    .encode()
    .ok()
    .map(Cow::Owned)
}

pub(super) fn attach_snapshot(
    mut message: Value,
    snapshot: Option<DesktopInputRecoveryV1>,
) -> Value {
    if let Some(snapshot) = snapshot {
        message["input_recovery"] = json!(snapshot);
    }
    message
}

pub(super) fn typed_error(error: &AppError) -> Option<Value> {
    let (message, metadata) = match error {
        AppError::MachineDesktopLeaseActive { retry_after_ms } => {
            let seconds = retry_after_ms.div_ceil(1_000);
            let unit = if seconds == 1 { "second" } else { "seconds" };
            (
                format!(
                    "A previous desktop control session is still active. Try Take control again in {seconds} {unit}. If the previous viewer is open, hand back there first."
                ),
                json!({"control_wait": DesktopControlWait::LeaseActive { retry_after_ms: *retry_after_ms }}),
            )
        }
        AppError::MachineDesktopInputUncertain(snapshot) => {
            let message = if snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.delivery_state == DesktopDeliveryState::InFlight)
            {
                "The control change is paused while the node checks text delivery. Do not resend the text."
            } else {
                "Text may already have arrived. Restart the NyxID node on this machine, then reload this page. The agent may then see text typed before the restart."
            };
            let mut metadata = json!({"input_paused": true});
            if let Some(snapshot) = snapshot {
                metadata["input_recovery"] = json!(snapshot);
            }
            (message.into(), metadata)
        }
        _ => return None,
    };
    let mut value = json!({
        "type": "error", "code": error.error_key(), "error_code": error.error_code(), "message": message,
    });
    value.as_object_mut()?.extend(metadata.as_object()?.clone());
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_desktop_recovery_uses_viewer_runtime_id_bounds() {
        let session = Uuid::new_v4();
        for (runtime, accepted) in [
            ("A".into(), true),
            ("Az0_-".repeat(25) + "Ab9", true),
            ("A".repeat(129), false),
            (String::new(), false),
            ("runtime.id".into(), false),
            ("runtime\né".into(), false),
        ] {
            let snapshot = DesktopInputRecoveryV1::new(
                runtime.clone(),
                session,
                DesktopDeliveryState::Uncertain,
            );
            let result = command_result(
                Operation::DesktopOpen,
                json!({"input_recovery": snapshot}),
                &runtime,
                &session.to_string(),
            )
            .unwrap();
            assert_eq!(result, accepted.then_some(snapshot.clone()));

            let notice = json!({"event": "input_error", "input_recovery": snapshot});
            let encoded = Frame {
                kind: Kind::DesktopActivity,
                end: false,
                id: session,
                sequence: 1,
                bytes: &serde_json::to_vec(&notice).unwrap(),
            }
            .encode()
            .unwrap();
            let outgoing = viewer_frame(&encoded, &runtime).unwrap();
            let frame = Frame::decode(&outgoing).unwrap();
            let outgoing_notice: Value = serde_json::from_slice(frame.bytes).unwrap();
            assert_eq!(outgoing_notice["event"], "input_error");
            assert_eq!(outgoing_notice.get("input_recovery").is_some(), accepted);
        }
    }

    #[test]
    fn machine_desktop_recovery_accepts_only_matching_admitted_metadata() {
        let session = Uuid::new_v4();
        let runtime = "admitted-runtime";
        let snapshot =
            DesktopInputRecoveryV1::new(runtime.into(), session, DesktopDeliveryState::Uncertain);
        let valid = json!({"input_recovery":snapshot});
        assert_eq!(
            command_result(
                Operation::DesktopOpen,
                valid.clone(),
                runtime,
                &session.to_string()
            )
            .unwrap(),
            Some(snapshot),
        );
        for (id, expected_runtime, response) in [
            (Uuid::new_v4(), runtime, valid.clone()),
            (session, "replacement", valid.clone()),
            (session, "", valid.clone()),
            (session, runtime, json!({"streaming":true})),
            (session, runtime, json!({"input_recovery":{"version":2}})),
        ] {
            assert_eq!(
                command_result(
                    Operation::DesktopOpen,
                    response,
                    expected_runtime,
                    &id.to_string()
                )
                .unwrap(),
                None
            );
        }
        let mut forged = valid;
        forged["event"] = json!("input_error");
        forged["input_recovery"]["runtime_id"] = json!("replacement");
        let encoded = Frame {
            kind: Kind::DesktopActivity,
            end: false,
            id: session,
            sequence: 9,
            bytes: &serde_json::to_vec(&forged).unwrap(),
        }
        .encode()
        .unwrap();
        let outgoing = viewer_frame(&encoded, runtime).unwrap();
        let frame = Frame::decode(&outgoing).unwrap();
        let notice: Value = serde_json::from_slice(frame.bytes).unwrap();
        assert!(notice.get("input_recovery").is_none());
        assert_eq!(frame.id, session);
        assert_eq!(frame.sequence, 9);
    }

    #[test]
    fn machine_desktop_recovery_strips_extra_node_fields() {
        let session = Uuid::new_v4();
        let runtime = "admitted-runtime";
        let expected = json!({
            "version": 1,
            "runtime_id": runtime,
            "session_id": session,
            "delivery_state": "uncertain",
        });
        let mut snapshot = expected.clone();
        snapshot["extra"] = json!({"fixture_marker": true});
        let parsed = command_result(
            Operation::DesktopOpen,
            json!({"input_recovery": snapshot}),
            runtime,
            &session.to_string(),
        )
        .unwrap();
        let connected = attach_snapshot(json!({"type": "connected"}), parsed);
        assert_eq!(connected["input_recovery"], expected);

        let notice = json!({
            "event": "input_error",
            "reason": "input_delivery_uncertain",
            "input_recovery": snapshot,
        });
        let encoded = Frame {
            kind: Kind::DesktopActivity,
            end: false,
            id: session,
            sequence: 1,
            bytes: &serde_json::to_vec(&notice).unwrap(),
        }
        .encode()
        .unwrap();
        let outgoing = viewer_frame(&encoded, runtime).unwrap();
        let frame = Frame::decode(&outgoing).unwrap();
        let outgoing_notice: Value = serde_json::from_slice(frame.bytes).unwrap();
        assert_eq!(outgoing_notice["input_recovery"], expected);
        assert_eq!(outgoing_notice["reason"], notice["reason"]);
    }

    #[test]
    fn machine_desktop_recovery_preserves_old_and_new_refusals() {
        let session = Uuid::new_v4();
        let runtime = "admitted-runtime";
        let refusal =
            json!({"error":{"code":12407,"reason":"input_delivery_uncertain","input_paused":true}});
        let map = |result| {
            command_result(
                Operation::DesktopControl,
                result,
                runtime,
                &session.to_string(),
            )
            .unwrap_err()
        };
        let result = typed_error(&map(refusal.clone())).unwrap();
        assert_eq!(result["error_code"], 12426);
        assert_eq!(result["code"], "input_delivery_uncertain");
        assert!(result["message"].as_str().unwrap().contains("Restart"));
        assert!(result.get("input_recovery").is_none());
        for (delivery_state, text) in [
            (DesktopDeliveryState::InFlight, "checks text delivery"),
            (DesktopDeliveryState::Uncertain, "Restart the NyxID node"),
        ] {
            let snapshot = DesktopInputRecoveryV1::new(runtime.into(), session, delivery_state);
            let mut typed = refusal.clone();
            typed["error"]["input_recovery"] = json!(snapshot);
            let error = typed_error(&map(typed)).unwrap();
            assert_eq!(error["input_recovery"], json!(snapshot));
            assert!(error["message"].as_str().unwrap().contains(text));
        }
        for error in [
            json!({"code":12407,"message":"input_delivery_uncertain"}),
            json!({"code":12407,"reason":"input_delivery_uncertain"}),
            json!({"code":12407,"reason":"redactor_full","input_paused":true}),
        ] {
            assert!(matches!(
                map(json!({"error":error})),
                AppError::MachineBrowserUnavailable
            ));
        }
        for (retry_after_ms, time) in [(1_000, "1 second"), (1_001, "2 seconds")] {
            let wait =
                typed_error(&AppError::MachineDesktopLeaseActive { retry_after_ms }).unwrap();
            assert_eq!(wait["error_code"], 12425);
            assert_eq!(
                wait["control_wait"],
                json!({"kind":"lease_active","retry_after_ms":retry_after_ms})
            );
            assert!(
                wait["message"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("in {time}."))
            );
        }
    }
}
