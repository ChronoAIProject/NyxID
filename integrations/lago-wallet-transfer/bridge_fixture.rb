# frozen_string_literal: true

# A private fixture for the NyxID Rust HTTP adapter integration test.
org = Organization.create!(name: "NyxID Rust bridge fixture", default_currency: "USD",
  document_locale: "en", timezone: "UTC", hmac_key: SecureRandom.hex(32))
entity = BillingEntity.create!(organization: org, name: "Fixture", code: SecureRandom.uuid, default_currency: "USD")
wallets = [10, 5].map do |amount|
  customer = Customer.create!(organization: org, billing_entity: entity, external_id: SecureRandom.uuid, currency: "USD")
  Wallet.create!(organization: org, customer: customer, currency: "USD", status: :active,
    rate_amount: 1, balance_cents: amount * 100, credits_balance: amount, traceable: true)
end
lots = wallets.zip([364, 366], [10, 5]).map do |wallet, age, amount|
  settled_at = Time.current - age.days
  wallet.wallet_transactions.create!(organization: org, amount: amount, credit_amount: amount,
    transaction_type: :inbound, transaction_status: :purchased, status: :settled,
    source: :manual, settled_at: settled_at, created_at: settled_at, remaining_amount_cents: amount * 100)
end
key = ApiKey.create!(organization: org, name: "Rust bridge fixture")
File.write("/bridge/fixture.json", JSON.generate({
  api_key: key.value, source_wallet_id: wallets[0].id, destination_wallet_id: wallets[1].id,
  source_lot_id: lots[0].id, expired_lot_id: lots[1].id
}))
