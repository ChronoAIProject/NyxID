//! Verify that raw Sandbox settlement uses an active USD wallet at one credit per dollar.
use super::*;

fn invalid() -> AppError {
    AppError::BillingProviderUnavailable("Sandbox provider wallet proof is invalid".into())
}

impl LagoClient {
    pub(super) async fn verify_sandbox_wallet_impl(
        &self,
        customer_id: &str,
        wallet_id: &str,
    ) -> AppResult<()> {
        let value = self
            .json_request(
                reqwest::Method::GET,
                &format!(
                    "wallets?external_customer_id={}",
                    urlencoding::encode(customer_id)
                ),
                None,
            )
            .await
            .map_err(lago_error_to_app)?;
        verify_wallet(&value, customer_id, wallet_id)
    }
}

fn verify_wallet(value: &Value, customer_id: &str, wallet_id: &str) -> AppResult<()> {
    let wallet = active_wallet_value(value).ok_or_else(invalid)?;
    let rate = wallet.get("rate_amount").ok_or_else(invalid)?;
    let rate: Credits = match rate.as_str() {
        Some(amount) => amount.parse(),
        None => rate.to_string().parse(),
    }
    .map_err(|_| invalid())?;
    if wallet.get("lago_id").and_then(Value::as_str) != Some(wallet_id)
        || wallet.get("external_customer_id").and_then(Value::as_str) != Some(customer_id)
        || wallet.get("status").and_then(Value::as_str) != Some("active")
        || wallet.get("currency").and_then(Value::as_str) != Some("USD")
        || rate != Credits::from_whole(1)
    {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_wallet_proof_checks_identity_currency_and_conversion() {
        let original = json!({"wallets":[{
            "lago_id":"wallet-fixture","external_customer_id":"customer-fixture",
            "status":"active","currency":"USD","rate_amount":"1.000"
        }]});
        assert!(verify_wallet(&original, "customer-fixture", "wallet-fixture").is_ok());
        for (field, value) in [
            ("lago_id", json!("other-wallet")),
            ("external_customer_id", json!("other-customer")),
            ("currency", json!("EUR")),
            ("rate_amount", json!("0.99")),
            ("status", json!("terminated")),
        ] {
            let mut changed = original.clone();
            changed["wallets"][0][field] = value;
            assert!(verify_wallet(&changed, "customer-fixture", "wallet-fixture").is_err());
        }
    }
}
