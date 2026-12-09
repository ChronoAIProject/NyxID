//! Secure-browser hit testing is extension-owned; actual input is OS-owned.
use super::{MachineError, Runtime, cancellation};
use anyhow::{Context, Result, bail};
use nyxid_machine::desktop::Display;
use serde_json::{Value, json};
use std::{future::Future, time::Duration};
use tokio::sync::watch;

const FOCUS_VERIFY_ATTEMPTS: usize = 6;
const FOCUS_VERIFY_DELAY: Duration = Duration::from_millis(35);
const INPUT_SETTLE_DELAY: Duration = Duration::from_millis(35);

impl Runtime {
    pub(super) async fn secure_browser_action(&self, parameters: &Value) -> Result<Value> {
        let browser = self.browser.lock().await;
        let browser = browser.as_ref().context(MachineError::Browser)?;
        let action = parameters["action"]
            .as_str()
            .context("browser action required")?;
        if !matches!(action, "click" | "type" | "select" | "press")
            || parameters["input_mode"] == "dom_fallback"
        {
            return browser.action(parameters.clone()).await;
        }
        let scope: cancellation::Scope = serde_json::from_value(parameters.clone())?;
        let stopped = self.turns.subscribe(&scope);
        let control = self.control_for(Display::Secure).subscribe();
        let revision = *control.borrow();
        if revision & 1 != 0 || *stopped.borrow() {
            bail!("browser input cancelled");
        }
        execute_secure_action(
            parameters,
            |request| browser.action(request),
            |steps| {
                self.send_browser_steps(
                    steps,
                    Display::Secure,
                    stopped.clone(),
                    control.clone(),
                    revision,
                )
            },
            || *control.borrow() != revision || *stopped.borrow(),
            FOCUS_VERIFY_DELAY,
            INPUT_SETTLE_DELAY,
        )
        .await
    }

    pub(super) async fn browser_native_input(
        &self,
        parameters: &Value,
        prepared: &Value,
        display: Display,
    ) -> Result<()> {
        let action = parameters["action"]
            .as_str()
            .context("browser action required")?;
        let steps = input_steps(action, parameters, prepared, true)?;
        let scope: cancellation::Scope = serde_json::from_value(parameters.clone())?;
        let stopped = self.turns.subscribe(&scope);
        let control = self.control_for(display).subscribe();
        let revision = *control.borrow();
        if revision & 1 != 0 || *stopped.borrow() {
            bail!("browser input cancelled");
        }
        self.send_browser_steps(steps, display, stopped, control, revision)
            .await
    }

    async fn send_browser_steps(
        &self,
        steps: Vec<(&'static str, Value)>,
        display: Display,
        stopped: watch::Receiver<bool>,
        control: watch::Receiver<u64>,
        revision: u64,
    ) -> Result<()> {
        if revision & 1 != 0 || *control.borrow() != revision || *stopped.borrow() {
            bail!("browser input cancelled");
        }
        #[cfg(target_os = "linux")]
        let endpoint = self.display_endpoint(display);
        #[cfg(target_os = "linux")]
        tokio::task::spawn_blocking(move || -> Result<()> {
            // Dedicated input connection; owner input never queues behind it.
            let mut input = super::native_desktop::Input::for_display(display, endpoint)?;
            input.stop_when(Some(stopped));
            for (tool, args) in steps {
                input.send(tool, &args, control.clone(), revision)?;
                // XTest acknowledgement means the X server queued the event;
                // give Chromium time to focus/open native popups before the next
                // key step. Never hold the controller lock across this wait.
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(())
        })
        .await??;
        #[cfg(target_os = "macos")]
        {
            let _ = display;
            for (tool, mut args) in steps {
                if *control.borrow() != revision || *stopped.borrow() {
                    bail!("browser input cancelled");
                }
                args["target"] = json!({"kind":"desktop","display_id":"primary"});
                args["session"] = json!("nyxid-agent");
                let result = self
                    .driver
                    .as_ref()
                    .context(MachineError::Browser)?
                    .call(tool, args)
                    .await?;
                if result["isError"] == true {
                    bail!("trusted browser input refused; observe before retrying");
                }
            }
        }
        Ok(())
    }
}

async fn execute_secure_action<Ext, ExtFut, Inp, InpFut, Cancelled>(
    parameters: &Value,
    mut send_extension: Ext,
    mut send_input: Inp,
    cancelled: Cancelled,
    focus_poll_delay: Duration,
    settle_delay: Duration,
) -> Result<Value>
where
    Ext: FnMut(Value) -> ExtFut,
    ExtFut: Future<Output = Result<Value>>,
    Inp: FnMut(Vec<(&'static str, Value)>) -> InpFut,
    InpFut: Future<Output = Result<()>>,
    Cancelled: Fn() -> bool,
{
    let action = parameters["action"]
        .as_str()
        .context("browser action required")?;
    if !matches!(action, "click" | "type" | "select" | "press")
        || parameters["input_mode"] == "dom_fallback"
    {
        return send_extension(parameters.clone()).await;
    }
    let mut probe = parameters.clone();
    probe["action"] = json!("_prepare");
    probe["input_action"] = json!(action);
    let mut prepared = send_extension(probe.clone()).await?;
    if prepared["status"] != "ready" {
        return Ok(prepared);
    }
    let tab_id = prepared["tab_id"].clone();
    if action == "type" || (action == "press" && prepared["text_entry"] == true) {
        // Always click the hit-tested target once before typing (or pressing on
        // a text-entry field), even if an older setup-time extension reports
        // `focused: true` while the omnibox holds OS focus. Then re-verify focus
        // on the referenced element before sending any keystrokes.
        let (x, y) = browser_point(&prepared)?;
        send_input(vec![("click", json!({"x": x, "y": y}))]).await?;
        probe["tab_id"] = tab_id.clone();
        for attempt in 0..FOCUS_VERIFY_ATTEMPTS {
            if cancelled() {
                bail!("browser input cancelled");
            }
            tokio::time::sleep(focus_poll_delay).await;
            if cancelled() {
                bail!("browser input cancelled");
            }
            prepared = send_extension(probe.clone()).await?;
            if prepared["status"] != "ready" {
                return Ok(prepared);
            }
            if prepared["focused"] == true {
                break;
            }
            if attempt + 1 == FOCUS_VERIFY_ATTEMPTS {
                return Ok(json!({
                    "status": "refused",
                    "reason": "input_not_focused: target did not receive browser keyboard focus; observe before retrying",
                }));
            }
        }
        let steps = input_steps(action, parameters, &prepared, false)?;
        send_input(steps).await?;
    } else if action == "press" {
        // Never click a button, link, or unconfirmed non-text element just to
        // press a key on it. Require verified focus before sending the key.
        if prepared["focused"] != true {
            return Ok(json!({
                "status": "refused",
                "reason": "input_not_focused: target did not receive browser keyboard focus; observe before retrying",
            }));
        }
        let steps = input_steps(action, parameters, &prepared, false)?;
        send_input(steps).await?;
    } else {
        let steps = input_steps(action, parameters, &prepared, true)?;
        send_input(steps).await?;
    }
    tokio::time::sleep(settle_delay).await;
    let mut observation = parameters.clone();
    if let Some(object) = observation.as_object_mut() {
        object.remove("text");
        object.remove("key");
        object.remove("value");
    }
    observation["action"] = json!("snapshot");
    observation["tab_id"] = tab_id;
    let mut result = send_extension(observation).await?;
    result["input_mode"] = json!("trusted");
    Ok(result)
}

fn browser_point(prepared: &Value) -> Result<(f64, f64)> {
    let point = &prepared["point"];
    let n = |key: &str| {
        point[key]
            .as_f64()
            .filter(|n| n.is_finite())
            .context("invalid browser coordinates")
    };
    let scale = if cfg!(target_os = "linux") {
        n("dpr")?
    } else {
        1.0
    };
    let x = (n("screen_x")? + n("ui_x")? + n("x")?) * scale;
    let y = (n("screen_y")? + n("ui_y")? + n("y")?) * scale;
    if !(0.0..7680.0).contains(&x) || !(0.0..4320.0).contains(&y) {
        bail!("browser outside display");
    }
    Ok((x, y))
}

fn input_steps(
    action: &str,
    parameters: &Value,
    prepared: &Value,
    include_focus_click: bool,
) -> Result<Vec<(&'static str, Value)>> {
    let (x, y) = browser_point(prepared)?;
    let mut steps = Vec::new();
    // Typing/pressing use the confirmed focused element. An extra click can
    // race a newly navigated iframe compositor or activate a button twice.
    if include_focus_click && (!matches!(action, "press" | "type") || prepared["focused"] != true) {
        steps.push(("click", json!({"x": x, "y": y})));
    }
    match action {
        "type" => {
            steps.push((
                "hotkey",
                json!({"keys":[if cfg!(target_os="macos"){"CMD"}else{"CTRL"},"A"]}),
            ));
            if parameters["text"].as_str().unwrap_or_default().is_empty() {
                steps.push(("press_key", json!({"key":"BACKSPACE"})));
            } else {
                steps.push(("type_text", json!({"text":parameters["text"]})));
            }
        }
        "press" => steps.push((
            "press_key",
            json!({"key":key(parameters["key"].as_str().unwrap_or_default())}),
        )),
        "select" => {
            let option = prepared["option"]
                .as_u64()
                .filter(|n| *n <= 10000)
                .context("invalid option")?;
            steps.push(("press_key", json!({"key":"HOME"})));
            for _ in 0..option {
                steps.push(("press_key", json!({"key":"DOWN"})));
            }
            steps.push(("press_key", json!({"key":"ENTER"})));
        }
        _ => {}
    }
    Ok(steps)
}

fn key(value: &str) -> String {
    value
        .strip_prefix("Arrow")
        .unwrap_or(value)
        .to_ascii_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    fn ready(focused: bool, text_entry: Option<bool>) -> Value {
        let mut response = json!({
            "status": "ready",
            "tab_id": "42",
            "focused": focused,
            "point": {
                "x": 100.5,
                "y": 18.5,
                "screen_x": 1.0,
                "screen_y": 1.0,
                "ui_x": 4.0,
                "ui_y": 87.0,
                "dpr": 1.0
            }
        });
        if let Some(text_entry) = text_entry {
            response["text_entry"] = json!(text_entry);
        }
        response
    }

    #[tokio::test]
    async fn secure_type_clicks_and_verifies_focus_before_typing_when_page_lacks_focus() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let batches = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(VecDeque::from([
            ready(false, Some(true)),
            ready(true, Some(true)),
            json!({"status": "ok", "snapshot": {"url": "http://127.0.0.1:4100/form", "tab_id": "42"}}),
        ])));
        let params = json!({"action": "type", "ref": "f0:note", "text": "approved 42"});
        let result = execute_secure_action(
            &params,
            |req| {
                let requests = requests.clone();
                let replies = replies.clone();
                async move {
                    requests.lock().unwrap().push(req);
                    Ok(replies.lock().unwrap().pop_front().unwrap())
                }
            },
            |steps| {
                let batches = batches.clone();
                async move {
                    batches.lock().unwrap().push(steps);
                    Ok(())
                }
            },
            || false,
            Duration::from_millis(1),
            Duration::from_millis(1),
        )
        .await
        .unwrap();

        assert_eq!(result["status"], "ok");
        assert_eq!(result["input_mode"], "trusted");
        let sent_batches = batches.lock().unwrap();
        assert_eq!(sent_batches.len(), 2);
        assert_eq!(
            sent_batches[0],
            vec![("click", json!({"x": 105.5, "y": 106.5}))]
        );
        assert_eq!(sent_batches[1][0].0, "hotkey");
        assert_eq!(
            sent_batches[1][1],
            ("type_text", json!({"text": "approved 42"}))
        );
        let sent_requests = requests.lock().unwrap();
        assert_eq!(sent_requests.len(), 3);
        assert_eq!(sent_requests[0]["action"], "_prepare");
        assert_eq!(sent_requests[1]["action"], "_prepare");
        assert_eq!(sent_requests[1]["tab_id"], "42");
        assert_eq!(sent_requests[2]["action"], "snapshot");
        assert!(sent_requests[2].get("text").is_none());
    }

    #[tokio::test]
    async fn secure_type_clicks_before_typing_even_with_old_extension_focused_true() {
        // Older setup-time extensions (1.0.1) omit `text_entry` and return
        // `focused: true` even when the omnibox holds OS focus. `type` must
        // still click the hit-tested target and re-prepare before any keystroke.
        let requests = Arc::new(Mutex::new(Vec::new()));
        let batches = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(VecDeque::from([
            ready(true, None),
            ready(true, None),
            json!({"status": "ok", "snapshot": {"url": "http://127.0.0.1:4100/form", "tab_id": "42"}}),
        ])));
        let params = json!({"action": "type", "ref": "f0:note", "text": "approved 42"});
        let result = execute_secure_action(
            &params,
            |req| {
                let requests = requests.clone();
                let replies = replies.clone();
                async move {
                    requests.lock().unwrap().push(req);
                    Ok(replies.lock().unwrap().pop_front().unwrap())
                }
            },
            |steps| {
                let batches = batches.clone();
                async move {
                    batches.lock().unwrap().push(steps);
                    Ok(())
                }
            },
            || false,
            Duration::from_millis(1),
            Duration::from_millis(1),
        )
        .await
        .unwrap();

        assert_eq!(result["status"], "ok");
        assert_eq!(result["input_mode"], "trusted");
        let sent_batches = batches.lock().unwrap();
        assert_eq!(sent_batches.len(), 2);
        assert_eq!(
            sent_batches[0],
            vec![("click", json!({"x": 105.5, "y": 106.5}))]
        );
        assert_eq!(sent_batches[1][0].0, "hotkey");
        assert_eq!(
            sent_batches[1][1],
            ("type_text", json!({"text": "approved 42"}))
        );
        let sent_requests = requests.lock().unwrap();
        assert_eq!(sent_requests.len(), 3);
        assert_eq!(sent_requests[0]["action"], "_prepare");
        assert_eq!(sent_requests[1]["action"], "_prepare");
        assert_eq!(sent_requests[1]["tab_id"], "42");
        assert_eq!(sent_requests[2]["action"], "snapshot");
    }

    #[tokio::test]
    async fn secure_type_refuses_without_typing_if_focus_never_reaches_referenced_element() {
        let batches = Arc::new(Mutex::new(Vec::new()));
        let params = json!({"action": "type", "ref": "f0:note", "text": "approved 42"});
        let result = execute_secure_action(
            &params,
            |_req| async move { Ok(ready(false, Some(true))) },
            |steps| {
                let batches = batches.clone();
                async move {
                    batches.lock().unwrap().push(steps);
                    Ok(())
                }
            },
            || false,
            Duration::from_millis(1),
            Duration::from_millis(1),
        )
        .await
        .unwrap();

        assert_eq!(result["status"], "refused");
        assert!(
            result["reason"]
                .as_str()
                .unwrap()
                .starts_with("input_not_focused:")
        );
        let sent_batches = batches.lock().unwrap();
        assert_eq!(
            sent_batches.len(),
            1,
            "must never send keyboard events or a second click when focus stays outside the target"
        );
        assert_eq!(sent_batches[0].len(), 1);
        assert_eq!(sent_batches[0][0].0, "click");
    }

    #[tokio::test]
    async fn secure_type_refuses_without_typing_if_focus_click_invalidates_target() {
        let batches = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(VecDeque::from([
            ready(false, Some(true)),
            json!({"status": "refused", "reason": "stale_ref: take a new snapshot"}),
        ])));
        let params = json!({"action": "type", "ref": "f0:note", "text": "approved 42"});
        let result = execute_secure_action(
            &params,
            |_req| {
                let replies = replies.clone();
                async move { Ok(replies.lock().unwrap().pop_front().unwrap()) }
            },
            |steps| {
                let batches = batches.clone();
                async move {
                    batches.lock().unwrap().push(steps);
                    Ok(())
                }
            },
            || false,
            Duration::from_millis(1),
            Duration::from_millis(1),
        )
        .await
        .unwrap();

        assert_eq!(result["status"], "refused");
        assert_eq!(result["reason"], "stale_ref: take a new snapshot");
        let sent_batches = batches.lock().unwrap();
        assert_eq!(sent_batches.len(), 1);
        assert_eq!(sent_batches[0][0].0, "click");
    }

    #[tokio::test]
    async fn secure_type_empty_text_clears_field_with_backspace() {
        let batches = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(VecDeque::from([
            ready(true, Some(true)),
            ready(true, Some(true)),
            json!({"status": "ok", "snapshot": {"url": "http://127.0.0.1:4100/form", "tab_id": "42"}}),
        ])));
        let params = json!({"action": "type", "ref": "f0:note", "text": ""});
        let result = execute_secure_action(
            &params,
            |_req| {
                let replies = replies.clone();
                async move { Ok(replies.lock().unwrap().pop_front().unwrap()) }
            },
            |steps| {
                let batches = batches.clone();
                async move {
                    batches.lock().unwrap().push(steps);
                    Ok(())
                }
            },
            || false,
            Duration::from_millis(1),
            Duration::from_millis(1),
        )
        .await
        .unwrap();

        assert_eq!(result["status"], "ok");
        let sent_batches = batches.lock().unwrap();
        assert_eq!(sent_batches.len(), 2);
        assert_eq!(sent_batches[0][0].0, "click");
        assert_eq!(sent_batches[1][0].0, "hotkey");
        assert_eq!(
            sent_batches[1][1],
            ("press_key", json!({"key": "BACKSPACE"}))
        );
    }

    #[tokio::test]
    async fn secure_press_on_text_entry_clicks_and_verifies_focus_before_pressing() {
        for initial_focused in [false, true] {
            let batches = Arc::new(Mutex::new(Vec::new()));
            let replies = Arc::new(Mutex::new(VecDeque::from([
                ready(initial_focused, Some(true)),
                ready(true, Some(true)),
                json!({"status": "ok", "snapshot": {"url": "http://127.0.0.1:4100/form", "tab_id": "42"}}),
            ])));
            let params = json!({"action": "press", "ref": "f0:note", "key": "Enter"});
            let result = execute_secure_action(
                &params,
                |_req| {
                    let replies = replies.clone();
                    async move { Ok(replies.lock().unwrap().pop_front().unwrap()) }
                },
                |steps| {
                    let batches = batches.clone();
                    async move {
                        batches.lock().unwrap().push(steps);
                        Ok(())
                    }
                },
                || false,
                Duration::from_millis(1),
                Duration::from_millis(1),
            )
            .await
            .unwrap();

            assert_eq!(result["status"], "ok");
            let sent_batches = batches.lock().unwrap();
            assert_eq!(sent_batches.len(), 2);
            assert_eq!(sent_batches[0][0].0, "click");
            assert_eq!(
                sent_batches[1],
                vec![("press_key", json!({"key": "ENTER"}))]
            );
        }
    }

    #[tokio::test]
    async fn secure_press_on_button_or_link_never_clicks_when_unfocused() {
        for text_entry in [Some(false), None] {
            let batches = Arc::new(Mutex::new(Vec::new()));
            let params = json!({"action": "press", "ref": "f0:submit", "key": "Enter"});
            let result = execute_secure_action(
                &params,
                |_req| async move { Ok(ready(false, text_entry)) },
                |steps| {
                    let batches = batches.clone();
                    async move {
                        batches.lock().unwrap().push(steps);
                        Ok(())
                    }
                },
                || false,
                Duration::from_millis(1),
                Duration::from_millis(1),
            )
            .await
            .unwrap();

            assert_eq!(result["status"], "refused");
            assert!(
                result["reason"]
                    .as_str()
                    .unwrap()
                    .starts_with("input_not_focused:")
            );
            assert!(
                batches.lock().unwrap().is_empty(),
                "must never click a button/link or send keys when unfocused"
            );
        }
    }

    #[tokio::test]
    async fn secure_press_on_focused_button_sends_key_without_clicking() {
        let batches = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(VecDeque::from([
            ready(true, Some(false)),
            json!({"status": "ok", "snapshot": {"url": "http://127.0.0.1:4100/form", "tab_id": "42"}}),
        ])));
        let params = json!({"action": "press", "ref": "f0:submit", "key": "Enter"});
        let result = execute_secure_action(
            &params,
            |_req| {
                let replies = replies.clone();
                async move { Ok(replies.lock().unwrap().pop_front().unwrap()) }
            },
            |steps| {
                let batches = batches.clone();
                async move {
                    batches.lock().unwrap().push(steps);
                    Ok(())
                }
            },
            || false,
            Duration::from_millis(1),
            Duration::from_millis(1),
        )
        .await
        .unwrap();

        assert_eq!(result["status"], "ok");
        let sent_batches = batches.lock().unwrap();
        assert_eq!(sent_batches.len(), 1);
        assert_eq!(
            sent_batches[0],
            vec![("press_key", json!({"key": "ENTER"}))]
        );
    }

    #[tokio::test]
    async fn loopback_form_type_and_click_delivers_one_post_without_leaving_origin() {
        use axum::{Router, routing::get};

        let posts = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = posts.clone();
        let app = Router::new().route(
            "/ticket-form",
            get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html")],
                    r#"<!doctype html><form method="post" action="/ticket-form"><input name="note" aria-label="Ticket note" value="draft"><button type="submit">Record ticket</button></form>"#,
                )
            })
            .post(move |body: String| {
                let recorded = recorded.clone();
                async move {
                    recorded.lock().unwrap().push(body);
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/html")],
                        "<!doctype html><title>Recorded</title><h1>Recorded</h1>",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let form_url = format!("http://{}/ticket-form", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // Model the exact fresh-browser state: omnibox holds OS focus until the
        // target input receives a click; typing while omnibox-focused leaks into
        // the omnibox and leaves the form value unchanged.
        struct BrowserModel {
            url: String,
            omnibox_focused: bool,
            omnibox_text: String,
            note_value: String,
            active_ref: Option<String>,
        }
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        for old_extension in [false, true] {
            posts.lock().unwrap().clear();
            let state = Arc::new(Mutex::new(BrowserModel {
                url: form_url.clone(),
                omnibox_focused: true,
                omnibox_text: form_url.clone(),
                note_value: "draft".into(),
                active_ref: None,
            }));

            let run_extension = {
                let state = state.clone();
                move |req: Value| {
                    let state = state.clone();
                    async move {
                        let mut s = state.lock().unwrap();
                        match req["action"].as_str().unwrap() {
                            "_prepare" => {
                                let target_ref = req["ref"].as_str().unwrap().to_owned();
                                s.active_ref = Some(target_ref.clone());
                                // Old 1.0.1 extensions checked only DOM activeElement, reporting
                                // `focused: true` while the omnibox still held OS focus.
                                let focused = old_extension
                                    || (!s.omnibox_focused
                                        && s.active_ref.as_deref() == Some(target_ref.as_str()));
                                let y = if target_ref == "f0:note" { 18.5 } else { 42.5 };
                                let mut prepared = json!({
                                    "status": "ready",
                                    "tab_id": "1",
                                    "focused": focused,
                                    "point": {
                                        "x": 100.5, "y": y,
                                        "screen_x": 1.0, "screen_y": 1.0,
                                        "ui_x": 4.0, "ui_y": 87.0, "dpr": 1.0
                                    }
                                });
                                if !old_extension {
                                    prepared["text_entry"] = json!(target_ref == "f0:note");
                                }
                                Ok(prepared)
                            }
                            "snapshot" => Ok(json!({
                                "status": "ok",
                                "snapshot": {
                                    "url": s.url,
                                    "tab_id": "1",
                                    "elements": [
                                        {"ref": "f0:note", "role": "textbox", "label": "Ticket note"},
                                        {"ref": "f0:submit", "role": "button", "label": "Record ticket"}
                                    ]
                                }
                            })),
                            other => panic!("unexpected extension action: {other}"),
                        }
                    }
                }
            };

            let run_input = {
                let state = state.clone();
                let client = client.clone();
                let form_url = form_url.clone();
                move |steps: Vec<(&'static str, Value)>| {
                    let state = state.clone();
                    let client = client.clone();
                    let form_url = form_url.clone();
                    async move {
                        let mut submit_body = None;
                        {
                            let mut s = state.lock().unwrap();
                            for (tool, args) in steps {
                                match tool {
                                    "click" => {
                                        let y = args["y"].as_f64().unwrap();
                                        if (y - 106.5).abs() < 1.0 {
                                            s.omnibox_focused = false;
                                            s.active_ref = Some("f0:note".into());
                                        } else if (y - 130.5).abs() < 1.0 {
                                            if s.omnibox_text != form_url {
                                                // Models clicking an omnibox search dropdown suggestion.
                                                s.url = format!(
                                                    "https://duckduckgo.com/?q={}",
                                                    s.omnibox_text.replace(' ', "+")
                                                );
                                            } else {
                                                s.omnibox_focused = false;
                                                submit_body = Some(format!(
                                                    "note={}",
                                                    url::form_urlencoded::byte_serialize(
                                                        s.note_value.as_bytes()
                                                    )
                                                    .collect::<String>()
                                                ));
                                            }
                                        }
                                    }
                                    "hotkey" => {}
                                    "type_text" => {
                                        let text = args["text"].as_str().unwrap().to_owned();
                                        if s.omnibox_focused {
                                            s.omnibox_text = text;
                                        } else {
                                            s.note_value = text;
                                        }
                                    }
                                    other => panic!("unexpected native input step: {other}"),
                                }
                            }
                        }
                        if let Some(body) = submit_body {
                            let response = client
                                .post(&form_url)
                                .header(
                                    reqwest::header::CONTENT_TYPE,
                                    "application/x-www-form-urlencoded",
                                )
                                .body(body)
                                .send()
                                .await
                                .unwrap();
                            assert!(response.status().is_success());
                        }
                        Ok(())
                    }
                }
            };

            let typed = execute_secure_action(
                &json!({"action": "type", "ref": "f0:note", "text": "approved 42"}),
                run_extension.clone(),
                run_input.clone(),
                || false,
                Duration::from_millis(1),
                Duration::from_millis(1),
            )
            .await
            .unwrap();
            assert_eq!(typed["status"], "ok");
            assert_eq!(typed["input_mode"], "trusted");
            assert_eq!(typed["snapshot"]["url"], form_url);
            {
                let s = state.lock().unwrap();
                assert_eq!(s.note_value, "approved 42");
                assert_eq!(s.omnibox_text, form_url);
                assert!(!s.omnibox_focused);
            }

            let clicked = execute_secure_action(
                &json!({"action": "click", "ref": "f0:submit"}),
                run_extension,
                run_input,
                || false,
                Duration::from_millis(1),
                Duration::from_millis(1),
            )
            .await
            .unwrap();
            assert_eq!(clicked["status"], "ok");
            assert_eq!(clicked["snapshot"]["url"], form_url);

            let received = posts.lock().unwrap();
            assert_eq!(received.len(), 1);
            let pairs: Vec<(String, String)> = url::form_urlencoded::parse(received[0].as_bytes())
                .into_owned()
                .collect();
            assert_eq!(pairs, vec![("note".to_owned(), "approved 42".to_owned())]);
        }
        server.abort();
    }
}
