//! Decimal credits at the workspace settings boundary. Integer millionths in Guild.
use super::{operations::Error, setup::schema};
use guild_client::contract::common::{HIGHEST, WorkspaceLimits};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const SCALE: u64 = 1_000_000;

fn micros(input: &str) -> Option<u64> {
    let (whole, fraction) = input.split_once('.').unwrap_or((input, ""));
    if input.len() > 17
        || whole.is_empty()
        || whole.len() > 10
        || fraction.len() > 6
        || input.ends_with('.')
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let amount =
        whole.parse::<u64>().ok()? * SCALE + format!("{fraction:0<6}").parse::<u64>().ok()?;
    (amount <= HIGHEST).then_some(amount)
}

pub(super) fn credits(amount: u64) -> String {
    format!("{}.{:06}", amount / SCALE, amount % SCALE)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

// Omission preserves an existing choice. Explicit null must never reset a limit.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Credits(pub Option<u64>);

impl<'de> Deserialize<'de> for Credits {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        micros(&String::deserialize(d)?)
            .map(|n| Self(Some(n)))
            .ok_or_else(|| serde::de::Error::custom("invalid credits"))
    }
}

impl Serialize for Credits {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.map(credits).serialize(s)
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spend {
    pub goal: Credits,
    pub period: Credits,
}

impl Spend {
    pub fn requested(args: &Value) -> Result<Self, Error> {
        let read = |key: &'static str| {
            args.get(key)
                .map(|v| {
                    serde_json::from_value(v.clone())
                        .map_err(|_| schema::issue(key, "invalid_value"))
                })
                .transpose()
                .map(Option::unwrap_or_default)
        };
        Ok(Self {
            goal: read("goal_credits")?,
            period: read("period_credits")?,
        })
    }

    pub fn or(self, old: Self) -> Self {
        Self {
            goal: Credits(self.goal.0.or(old.goal.0)),
            period: Credits(self.period.0.or(old.period.0)),
        }
    }

    pub fn effective(goal: Option<u64>, period: Option<u64>) -> Self {
        let defaults = WorkspaceLimits::DEFAULTS.ceilings;
        Self {
            goal: Credits(goal.or(defaults.max_spend_micros_per_root)),
            period: Credits(period.or(defaults.max_spend_micros_per_period)),
        }
    }

    pub fn amounts(self) -> Value {
        json!({"goal":self.goal.0.map(|n| n.to_string()), "period":self.period.0.map(|n| n.to_string())})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_limits_are_exact_and_bounded() {
        for (text, n) in [
            ("0", 0),
            ("0.000001", 1),
            ("12.340000", 12_340_000),
            ("9007199254.740991", HIGHEST),
        ] {
            assert_eq!(micros(text), Some(n));
            assert_eq!(micros(&credits(n)), Some(n));
        }
        for bad in [
            "",
            " ",
            "1.",
            ".1",
            "+1",
            "-1",
            "unlimited",
            "1e2",
            "0.0000001",
            "9007199254.740992",
            "999999999999999999",
        ] {
            assert_eq!(micros(bad), None);
        }
        for bad in [json!(null), json!(0), json!(1.5)] {
            assert!(serde_json::from_value::<Credits>(bad).is_err());
        }
        assert_eq!(
            Spend::effective(None, None).amounts(),
            json!({"goal":"20000000","period":"100000000"})
        );
    }
}
