use super::*;
use guild_client::contract::confirmation::body_digest;

pub(crate) const PURPOSE: &str = "guild_request";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Details {
    #[serde(rename = "type")]
    kind: String,
    operation: String,
    path: String,
    #[serde(
        default,
        deserialize_with = "revision",
        skip_serializing_if = "Option::is_none"
    )]
    revision: Option<Revision>,
    body_sha256: String,
    confirmed_by: String,
    pub(super) confirmation_id: String,
}

fn revision<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Revision>, D::Error> {
    Revision::deserialize(d).map(Some)
}

impl Details {
    pub(super) fn new(id: &str, index: usize, entry: &Entry, path: String) -> Self {
        Self {
            kind: PURPOSE.into(),
            operation: entry.target.operation().into(),
            path,
            revision: match &entry.target {
                Target::UpdateDepartment { revision, .. } => Some(*revision),
                _ => None,
            },
            body_sha256: body_digest(entry.body.as_bytes()),
            confirmed_by: "page".into(),
            confirmation_id: format!("{id}-{}", index + 1),
        }
    }
}
