//! Parse JSON evidence without silently discarding duplicate object keys.
use serde::de::{DeserializeSeed, Error};
use serde_json::Value;

pub(crate) fn from_slice(bytes: &[u8]) -> serde_json::Result<Value> {
    from_slice_with_max_depth(bytes, usize::MAX)
}

/// Count nested JSON containers, including the root container.
pub(crate) fn from_slice_with_max_depth(
    bytes: &[u8],
    max_depth: usize,
) -> serde_json::Result<Value> {
    struct Unique(usize);
    impl<'de> DeserializeSeed<'de> for Unique {
        type Value = Value;

        fn deserialize<D: serde::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Value, D::Error> {
            deserializer.deserialize_any(self)
        }
    }
    impl<'de> serde::de::Visitor<'de> for Unique {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unambiguous JSON")
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Value, E> {
            Ok(Value::Bool(v))
        }
        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Value, E> {
            Ok(Value::Number(v.into()))
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Value, E> {
            Ok(Value::Number(v.into()))
        }
        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Value, E> {
            serde_json::Number::from_f64(v)
                .map(Value::Number)
                .ok_or_else(|| E::custom("invalid JSON number"))
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Value, E> {
            Ok(Value::String(v.into()))
        }
        fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Value, E> {
            Ok(Value::String(v))
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
            let remaining = self
                .0
                .checked_sub(1)
                .ok_or_else(|| A::Error::custom("JSON nesting limit exceeded"))?;
            let mut values = Vec::new();
            while let Some(value) = seq.next_element_seed(Unique(remaining))? {
                values.push(value);
            }
            Ok(Value::Array(values))
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let remaining = self
                .0
                .checked_sub(1)
                .ok_or_else(|| A::Error::custom("JSON nesting limit exceeded"))?;
            let mut values = serde_json::Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if values.contains_key(&key) {
                    return Err(serde::de::Error::custom("duplicate JSON key"));
                }
                let value = map.next_value_seed(Unique(remaining))?;
                values.insert(key, value);
            }
            Ok(Value::Object(values))
        }
    }
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    let value = Unique(max_depth).deserialize(&mut decoder)?;
    decoder.end()?;
    Ok(value)
}
