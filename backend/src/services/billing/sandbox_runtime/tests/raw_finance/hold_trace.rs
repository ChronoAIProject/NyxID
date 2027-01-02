use std::{
    io::Write,
    sync::{Arc, Mutex},
};

use serde_json::Value;

#[derive(Clone, Default)]
pub(in crate::services::billing::sandbox_runtime::tests) struct HoldTrace(Arc<Mutex<Vec<u8>>>);

impl Write for HoldTrace {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl HoldTrace {
    pub(in crate::services::billing::sandbox_runtime::tests) fn assert_debit_transitions(
        &self,
        reason: &str,
    ) {
        let bytes = self.0.lock().unwrap();
        let transitions: Vec<_> = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| {
                matches!(
                    line["fields"]["message"].as_str(),
                    Some("Sandbox debit paused" | "Sandbox debit resumed")
                )
            })
            .map(|line| (line["level"].clone(), line["fields"].clone()))
            .collect();
        assert_eq!(
            transitions,
            [
                (
                    serde_json::json!("ERROR"),
                    serde_json::json!({"message":"Sandbox debit paused","reason":reason})
                ),
                (
                    serde_json::json!("INFO"),
                    serde_json::json!({"message":"Sandbox debit resumed"})
                ),
            ]
        );
    }

    pub(in crate::services::billing::sandbox_runtime::tests) fn subscriber(
        &self,
    ) -> impl tracing::Subscriber + Send + Sync + 'static {
        let writer = self.clone();
        tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish()
    }

    pub(in crate::services::billing::sandbox_runtime::tests) fn assert_attempts(
        &self,
        expected: &[(Option<u64>, &str)],
    ) {
        let bytes = self.0.lock().unwrap();
        let observed: Vec<_> = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["fields"]["message"] == "Raw Sandbox settlement held")
            .map(|line| {
                let fields = &line["fields"];
                (
                    fields["fact_index"].as_u64(),
                    fields["hold_reason"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let expected: Vec<_> = expected
            .iter()
            .map(|(index, reason)| (*index, (*reason).to_owned()))
            .collect();
        assert_eq!(
            observed, expected,
            "warning must identify the selected fact, when present"
        );
    }
}
