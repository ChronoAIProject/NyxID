//! Billing units and exact unit-price validation shared by CLI surfaces.
pub const METRICS: [&str; 9] = [
    "tokens",
    "requests",
    "bytes",
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "images",
    "voice_seconds",
];
pub const PRICE_FRACTIONAL_DIGITS: usize = 12;

pub fn label(metric: &str, singular: bool) -> &str {
    match (metric, singular) {
        ("tokens", true) => "token",
        ("requests", true) => "request",
        ("bytes", true) => "byte",
        ("input_tokens", false) => "input tokens",
        ("input_tokens", true) => "input token",
        ("output_tokens", false) => "output tokens",
        ("output_tokens", true) => "output token",
        ("cache_read_tokens", false) => "cache-read tokens",
        ("cache_read_tokens", true) => "cache-read token",
        ("cache_write_tokens", false) => "cache-write tokens",
        ("cache_write_tokens", true) => "cache-write token",
        ("voice_seconds", true) => "voice second",
        ("voice_seconds", false) => "voice seconds",
        ("reasoning_tokens", false) => "reasoning tokens",
        ("reasoning_tokens", true) => "reasoning token",
        ("image_input_tokens", false) => "image input tokens",
        ("image_input_tokens", true) => "image input token",
        ("image_output_tokens", false) => "image output tokens",
        ("image_output_tokens", true) => "image output token",
        ("audio_input_tokens", false) => "audio input tokens",
        ("audio_input_tokens", true) => "audio input token",
        ("audio_output_tokens", false) => "audio output tokens",
        ("audio_output_tokens", true) => "audio output token",
        ("images", true) => "image",
        ("machine_running_seconds", true) => "machine running second",
        ("sandbox_cpu_millis_seconds", true) => "Sandbox CPU millicore-second",
        ("sandbox_memory_mib_seconds", true) => "Sandbox RAM MiB-second",
        ("sandbox_disk_gib_seconds", true) => "Sandbox disk GiB-second",
        _ => metric,
    }
}

fn price_pico(raw: &str) -> Result<u128, String> {
    let raw = raw.trim();
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    if whole.is_empty()
        || !whole.bytes().all(|c| c.is_ascii_digit())
        || (raw.contains('.') && fraction.is_empty())
        || fraction.len() > PRICE_FRACTIONAL_DIGITS
        || !fraction.bytes().all(|c| c.is_ascii_digit())
    {
        return Err("Use a non-negative price with at most 12 fractional digits".into());
    }
    let amount = whole
        .parse::<u128>()
        .ok()
        .and_then(|whole| whole.checked_mul(1_000_000_000_000))
        .and_then(|whole| {
            fraction
                .parse::<u128>()
                .unwrap_or(0)
                .checked_mul(10_u128.pow((12 - fraction.len()) as u32))
                .and_then(|fraction| whole.checked_add(fraction))
        });
    amount
        .filter(|amount| *amount <= 1_000_000_000_000_000_000)
        .ok_or_else(|| "Price must not exceed 1,000,000 credits per unit".into())
}

pub fn price(raw: &str) -> Result<String, String> {
    price_pico(raw).map(|_| raw.trim().to_owned())
}

pub fn token_quote(metric: &str, raw: &str) -> Option<String> {
    if !matches!(
        metric,
        "tokens"
            | "input_tokens"
            | "output_tokens"
            | "cache_read_tokens"
            | "cache_write_tokens"
            | "reasoning_tokens"
            | "image_input_tokens"
            | "image_output_tokens"
            | "audio_input_tokens"
            | "audio_output_tokens"
    ) {
        return None;
    }
    // One picocredit per token is one millionth of a credit per million.
    let pico = price_pico(raw).ok()?;
    if pico == 0 {
        return Some("Free".into());
    }
    let whole = pico / 1_000_000;
    let digits = whole.to_string();
    let mut amount = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            amount.push(',');
        }
        amount.push(digit);
    }
    let fraction = format!("{:06}", pico % 1_000_000);
    let fraction = fraction.trim_end_matches('0');
    if !fraction.is_empty() {
        amount.push('.');
        amount.push_str(fraction);
        if whole < 100 && fraction.len() == 1 {
            amount.push('0');
        }
    }
    let currency = if amount == "1" { "credit" } else { "credits" };
    Some(format!("{amount} {currency} / 1M tokens"))
}

pub fn display_price(metric: &str, raw: &str) -> String {
    match token_quote(metric, raw) {
        Some(quote) if metric != "tokens" => {
            let class = label(metric, false).trim_end_matches(" tokens");
            format!("{class}: {quote}")
        }
        Some(quote) => quote,
        None => format!("{raw} credits / {}", label(metric, true)),
    }
}

pub fn admin_price(metric: &str, raw: &str) -> String {
    match token_quote(metric, raw) {
        Some(quote) => format!("{raw} ({quote})"),
        None => raw.to_owned(),
    }
}

pub fn component(raw: &str) -> Result<String, String> {
    let (metric, value) = raw.split_once('=').ok_or("Use <metric>=<price>")?;
    if !METRICS.contains(&metric) {
        return Err(format!("Unknown billing metric: {metric}"));
    }
    Ok(format!("{metric}={}", price(value)?))
}

/// `<operation>=<price>`, where the operation is an endpoint name or a
/// declared channel operation; the server validates that it exists.
pub fn operation(raw: &str) -> Result<String, String> {
    let (operation, value) = raw.split_once('=').ok_or("Use <operation>=<price>")?;
    let operation = operation.trim();
    if operation.is_empty() {
        return Err("Operation name must not be empty".into());
    }
    Ok(format!("{operation}={}", price(value)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn token_quotes_preserve_precision_and_units() {
        for (raw, expected) in [
            ("0.0000046", "4.60"),
            ("0.00000023", "0.23"),
            ("0.000023", "23"),
            ("0.00000008625", "0.08625"),
            ("0.000000000001", "0.000001"),
            ("1", "1,000,000"),
            ("999999.999999999999", "999,999,999,999.999999"),
        ] {
            assert_eq!(
                display_price("tokens", raw),
                format!("{expected} credits / 1M tokens")
            );
        }
        assert_eq!(display_price("tokens", "0.00"), "Free");
        assert_eq!(
            display_price("future_tokens", "0.01"),
            "0.01 credits / future_tokens"
        );
        assert_eq!(
            admin_price("audio_input_tokens", "0.0000046"),
            "0.0000046 (4.60 credits / 1M tokens)"
        );
    }
    #[test]
    fn prices_are_exact_and_components_are_validated() {
        assert_eq!(
            component("voice_seconds=0.000000123456").unwrap(),
            "voice_seconds=0.000000123456"
        );
        assert_eq!(label("voice_seconds", true), "voice second");
        assert_eq!(
            component("cache_read_tokens=0.000000250001").unwrap(),
            "cache_read_tokens=0.000000250001"
        );
        for bad in [
            "-1",
            "0.0000000000001",
            "1e-12",
            "1000000.000000000001",
            "1.",
        ] {
            assert!(price(bad).is_err(), "{bad}");
        }
        assert_eq!(label("future_unit", false), "future_unit");
    }
}

#[cfg(test)]
mod model_unit_tests {
    #[test]
    fn tariff_units_have_labels_but_cannot_be_authored_as_legacy_components() {
        for unit in [
            "reasoning_tokens",
            "image_input_tokens",
            "image_output_tokens",
            "audio_input_tokens",
            "audio_output_tokens",
        ] {
            assert_eq!(super::label(unit, false), unit.replace('_', " "));
            assert!(super::label(unit, true).ends_with(" token"));
            assert!(super::component(&format!("{unit}=1")).is_err());
        }
    }
}
