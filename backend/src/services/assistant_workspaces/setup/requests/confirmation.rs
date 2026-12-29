use super::*;
pub(crate) use guild_client::contract::confirmation::ConfirmedRequest as Details;

pub(crate) const PURPOSE: &str = "guild_request";

pub(crate) fn read_details<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Details, D::Error> {
    Details::read(vec![serde_json::Map::deserialize(d)?]).map_err(serde::de::Error::custom)
}
