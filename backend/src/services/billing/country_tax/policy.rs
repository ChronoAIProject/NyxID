use crate::models::credits::Credits;
use zeroize::Zeroizing;

#[derive(Clone, Default)]
pub struct CountryTaxPolicy {
    pub enabled: bool,
    pub tax_code: Option<String>,
    pub expected_rate_percent: Option<Credits>,
    pub seller_entity_codes: Vec<String>,
    pub api_key: Zeroizing<String>,
    pub secret: Zeroizing<String>,
}
impl std::fmt::Debug for CountryTaxPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CountryTaxPolicy")
            .field("enabled", &self.enabled)
            .field("configured", &self.valid())
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}
impl CountryTaxPolicy {
    pub fn from_env() -> Self {
        let read = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        Self {
            enabled: read("BILLING_AUTO_SG_GST_TAX_ASSIGNMENT")
                .is_some_and(|s| s == "true" || s == "1"),
            tax_code: read("BILLING_AUTO_SG_GST_TAX_CODE"),
            expected_rate_percent: read("BILLING_AUTO_SG_GST_EXPECTED_RATE_PERCENT")
                .and_then(|s| s.parse().ok()),
            seller_entity_codes: read("BILLING_AUTO_SG_GST_SELLER_ENTITY_CODES")
                .map(|s| {
                    s.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            api_key: Zeroizing::new(
                read("LAGO_CUSTOMER_TAX_ASSIGNMENT_API_KEY").unwrap_or_default(),
            ),
            secret: Zeroizing::new(read("LAGO_CUSTOMER_TAX_ASSIGNMENT_SECRET").unwrap_or_default()),
        }
    }
    pub fn valid(&self) -> bool {
        self.tax_code
            .as_ref()
            .is_some_and(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            && self
                .expected_rate_percent
                .is_some_and(|r| r > Credits::ZERO && r.to_string().len() <= 32)
            && !self.seller_entity_codes.is_empty()
            && self
                .seller_entity_codes
                .iter()
                .all(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
    }
    pub fn auth_configured(&self) -> bool {
        !self.api_key.is_empty()
            && (32..=512).contains(&self.secret.len())
            && self.secret.as_str() != self.api_key.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_is_explicit_exact_and_credentials_are_redacted() {
        let mut p = CountryTaxPolicy::default();
        assert!(!p.enabled && !p.valid() && !p.auth_configured());
        p.enabled = true;
        p.tax_code = Some("sg_gst_9".into());
        p.expected_rate_percent = Some("9.000000000001".parse().unwrap());
        p.seller_entity_codes = vec!["seller_sg".into()];
        p.api_key = Zeroizing::new("sensitive-key-marker".into());
        p.secret = Zeroizing::new("sensitive-secret-marker-long-enough".into());
        assert!(p.valid() && p.auth_configured());
        let debug = format!("{p:?}");
        assert!(
            !debug.contains("sensitive-key-marker") && !debug.contains("sensitive-secret-marker")
        );
        p.api_key = p.secret.clone();
        assert!(!p.auth_configured());
        p.expected_rate_percent = Some(Credits::ZERO);
        assert!(!p.valid());
        p.expected_rate_percent = Some("9".parse().unwrap());
        p.seller_entity_codes = vec!["bad\nentity".into()];
        assert!(!p.valid());
    }
}
