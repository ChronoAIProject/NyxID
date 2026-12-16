use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const COLLECTION_NAME: &str = "assistant_model_policies";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Routes {
    pub chat: Option<String>,
    pub thinking: Option<String>,
    pub channel: Option<String>,
    pub specialist: Option<String>,
    pub specialist_roles: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Policy {
    #[serde(rename = "_id")]
    pub id: String,
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub routes: Routes,
    pub revision: String,
    pub updated_by: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}
