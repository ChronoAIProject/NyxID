//! Display types are derived from data. They are never evaluated.
use crate::{Host, signatures::ResultType};
use serde_json::{Value, json};

impl Host {
    pub fn signature(
        &self,
        name: &str,
        schema: &Value,
        result: Option<&ResultType>,
    ) -> Option<String> {
        if name.len() > self.limits().name {
            return None;
        }
        let (root, alias) = self
            .objects
            .iter()
            .find_map(|(root, catalog)| catalog.0.get(name).map(|alias| (root, alias)))?;
        let text = crate::signatures::signature(schema);
        let result = result.map_or("unknown", ResultType::as_str);
        Some(match alias {
            Some((service, operation)) => {
                format!("{root}.{service}.{operation}(args: {text}): Promise<{result}>")
            }
            None => format!("{root}.call({}, {text}): Promise<{result}>", json!(name)),
        })
    }
}
