//! Dedicated authenticated conditional endpoint; never stock tax replacement.
use super::*;
use crate::{
    models::billing_country_tax_state::{CountryTaxOperation, CountryTaxReceipt},
    services::billing::country_tax::{CountryTaxPolicy, TaxAssignmentError as Error},
};
impl LagoClient {
    async fn assignment_request(
        &self,
        method: reqwest::Method,
        path: &str,
        input: Option<Value>,
        policy: &CountryTaxPolicy,
    ) -> Result<Option<Value>, Error> {
        if !policy.auth_configured() {
            return Err(Error::Unsupported);
        }
        let mutating = method == reqwest::Method::POST;
        // Build with only the dedicated credential; the ordinary profile
        // request builder already carries a different Authorization header.
        let mut req = self
            .http
            .request(method, self.url(path))
            .header(reqwest::header::ACCEPT, "application/json")
            .bearer_auth(policy.api_key.as_str())
            .header(
                "X-NyxID-Customer-Tax-Assignment-Key",
                policy.secret.as_str(),
            );
        if let Some(value) = input {
            req = req.json(&value);
        }
        let response = req.send().await.map_err(|e| {
            if mutating && !e.is_connect() {
                Error::Uncertain
            } else {
                Error::Definite
            }
        })?;
        let status = response.status();
        if !mutating && status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if matches!(
            status,
            StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_IMPLEMENTED
                | StatusCode::METHOD_NOT_ALLOWED
        ) {
            return Err(Error::Unsupported);
        }
        // Only the capability endpoint defines a structured503 "unsupported"
        // response. Other transport/5xx failures remain transient failures.
        if !mutating
            && path == "nyxid/customer_tax_assignment/capabilities"
            && status == StatusCode::SERVICE_UNAVAILABLE
        {
            let value: Value = response.json().await.map_err(|_| Error::Definite)?;
            return if value["supported"] == false {
                Ok(Some(value))
            } else {
                Err(Error::Definite)
            };
        }
        if !status.is_success() && !(mutating && status == StatusCode::CONFLICT) {
            return Err(if mutating && status.is_server_error() {
                Error::Uncertain
            } else {
                Error::Definite
            });
        }
        response.json().await.map(Some).map_err(|_| {
            if mutating {
                Error::Uncertain
            } else {
                Error::Definite
            }
        })
    }
    pub(super) async fn assignment_capability(
        &self,
        policy: &CountryTaxPolicy,
    ) -> Result<bool, Error> {
        let Some(value) = self
            .assignment_request(
                reqwest::Method::GET,
                "nyxid/customer_tax_assignment/capabilities",
                None,
                policy,
            )
            .await?
        else {
            return Ok(false);
        };
        Ok(value["supported"] == true
            && value["protocol_version"] == 1
            && value["apply_taxes_locked"] == true
            && value["receipt_table_ready"] == true
            && value["upstream_commit"] == "32efd35931cca340050c2623d811b14e75d78de9")
    }
    pub(super) async fn assignment_receipt(
        &self,
        id: &str,
        customer_external_id: &str,
        policy: &CountryTaxPolicy,
    ) -> Result<Option<CountryTaxReceipt>, Error> {
        self.assignment_request(
            reqwest::Method::GET,
            &format!(
                "nyxid/customer_tax_assignments/{}?customer_external_id={}",
                urlencoding::encode(id),
                urlencoding::encode(customer_external_id)
            ),
            None,
            policy,
        )
        .await?
        .map(|value| decode_receipt(value).map_err(|_| Error::Definite))
        .transpose()
    }
    pub(super) async fn assignment_apply(
        &self,
        input: &CountryTaxOperation,
        policy: &CountryTaxPolicy,
    ) -> Result<CountryTaxReceipt, Error> {
        let value = self
            .assignment_request(
                reqwest::Method::POST,
                "nyxid/customer_tax_assignments",
                Some(json!({"customer_tax_assignment":input})),
                policy,
            )
            .await?
            .ok_or(Error::Uncertain)?;
        decode_receipt(value).map_err(|_| Error::Uncertain)
    }
}

// Read-only receipt GET exposes the durable draft-refresh state separately from
// the immutable receipt. A pending refresh cannot certify country readiness.
fn decode_receipt(value: Value) -> Result<CountryTaxReceipt, serde_json::Error> {
    #[derive(serde::Deserialize)]
    struct Envelope {
        customer_tax_assignment: CountryTaxReceipt,
        #[serde(default)]
        draft_refresh_pending: bool,
    }
    let envelope: Envelope = serde_json::from_value(value)?;
    let mut receipt = envelope.customer_tax_assignment;
    receipt.draft_refresh_pending = envelope.draft_refresh_pending;
    Ok(receipt)
}

#[cfg(test)]
mod tests;
