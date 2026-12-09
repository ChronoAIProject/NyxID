# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
# Private, disposable fixtures for the REAL Rust -> HTTP -> Rails -> PG lane.
org = Organization.create!(name: "NyxID customer tax Rust HTTP fixture", default_currency: "USD",
  document_locale: "en", timezone: "UTC", hmac_key: SecureRandom.hex(32))
entity = BillingEntity.create!(organization: org, name: "SG fixture", code: SecureRandom.uuid,
  country: "SG", timezone: "UTC", default_currency: "USD", eu_tax_management: false)
customer = Customer.create!(organization: org, billing_entity: entity, external_id: SecureRandom.uuid,
  country: "SG", currency: "USD", timezone: "UTC")
tax = Tax.create!(organization: org, code: "sg_gst_9", name: "SG GST", rate: 9, applied_to_organization: false)
key = ApiKey.create!(organization: org, name: "Rust HTTP fixture")
File.write("/bridge/fixture.json", JSON.generate({api_key_id: key.id, api_key: key.value, secret: SecureRandom.hex(32),
  request: {operation_id: SecureRandom.uuid, customer_external_id: customer.external_id,
    expected_customer_id: customer.id, expected_billing_entity_code: entity.code,
    expected_customer_country: "SG", expected_currency: customer.currency, expected_timezone: customer.timezone,
    tax_code: tax.code, expected_rate_percent: "9"}}), mode: "w", perm: 0o600)
puts "NYXID_CUSTOMER_TAX_BRIDGE_FIXTURE_READY"
