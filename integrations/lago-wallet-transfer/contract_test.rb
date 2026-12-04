# frozen_string_literal: true

# Run on the isolated migrated provider database. Uses actual Active Record
# models and the provider service, including transactional row/advisory locks.
def assert(condition, message)
  raise message unless condition
end

now = Time.current
org = Organization.create!(name: "NyxID transfer contract", default_currency: "USD",
  document_locale: "en", timezone: "UTC", hmac_key: SecureRandom.hex(32))
entity = BillingEntity.create!(organization: org, name: "Fixture", code: SecureRandom.uuid, default_currency: "USD")
source_customer = Customer.create!(organization: org, billing_entity: entity, external_id: SecureRandom.uuid, currency: "USD")
dest_customer = Customer.create!(organization: org, billing_entity: entity, external_id: SecureRandom.uuid, currency: "USD")
source = Wallet.create!(organization: org, customer: source_customer, currency: "USD",
  status: :active, rate_amount: 1, balance_cents: 10_000, credits_balance: 100, ongoing_balance_cents: 8_000, credits_ongoing_balance: 80, traceable: true)
dest = Wallet.create!(organization: org, customer: dest_customer, currency: "USD",
  status: :active, rate_amount: 1, balance_cents: 0, credits_balance: 0, traceable: true)
purchases = [now - 364.days, now - 1.day].map do |settled|
  source.wallet_transactions.create!(organization: org, amount: 50, credit_amount: 50,
    transaction_type: :inbound, transaction_status: :purchased, status: :settled,
    source: :manual, settled_at: settled, created_at: settled, remaining_amount_cents: 5_000)
end
payload = {
  "operation_id" => SecureRandom.uuid, "source_wallet_id" => source.id, "destination_wallet_id" => dest.id,
  "currency" => "USD", "rate_amount" => "1", "amount_credits" => "60",
  "source_lot_allocations" => [
    {"source_transaction_id" => purchases[0].id, "amount_credits" => "30"},
    {"source_transaction_id" => purchases[1].id, "amount_credits" => "30"}
  ]
}
before_invoices = org.invoices.count
# Concurrent retries enter via independent PostgreSQL sessions.
threads = 2.times.map do
  Thread.new do
    ActiveRecord::Base.connection_pool.with_connection do
      NyxidWalletTransferService.new(organization: Organization.find(org.id), payload: payload).call
    end
  end
end
receipts = threads.map(&:value)
receipt = receipts.first
assert(receipts.uniq.size == 1, "concurrent exact retry did not return one receipt")
assert(source.reload.credits_balance == 40 && dest.reload.credits_balance == 60, "transfer did not conserve wallet funds")
# Run the real provider's ongoing recomputation as its scheduled refresh
# would, preserving accrued usage and depletion transitions.
def refresh_ongoing(wallet, usage_cents)
  fee=Struct.new(:amount_cents,:taxes_amount_cents).new(usage_cents,0)
  Wallets::Balance::RefreshOngoingUsageService.call!(wallet:wallet,usage_amount_cents:usage_cents,
    current_usage_fees:[fee],draft_invoices_fees:[],progressive_billing_fees:[],pay_in_advance_fees:[])
  wallet.reload
end
refresh_ongoing(source,2000)
refresh_ongoing(dest,0)
assert(source.credits_ongoing_balance == 20 && source.ongoing_balance_cents == 2_000 &&
  dest.credits_ongoing_balance == 60 && dest.ongoing_balance_cents == 6_000, "transfer did not preserve ongoing balance offset")
assert(purchases.all? { |lot| lot.reload.remaining_amount_cents == 2_000 }, "purchase provenance debit was wrong")
assert(source.consumed_credits.zero? && dest.consumed_credits.zero?, "transfer inflated usage consumption")
assert(org.invoices.count == before_invoices, "transfer generated a second invoice")
receipt.fetch("allocated_lots").each_with_index do |lot, index|
  destination_lot = dest.wallet_transactions.find(lot.fetch("destination_transaction_id"))
  assert(destination_lot.purchased? && destination_lot.settled? &&
    destination_lot.remaining_amount_cents == 3_000, "destination lot did not preserve purchased class")
  assert(destination_lot.settled_at == purchases[index].settled_at, "purchase expiry date changed")
end
assert(NyxidWalletTransfer.find_by!(organization: org, operation_id: payload.fetch("operation_id")).receipt == receipt,
  "receipt did not persist")
begin
  NyxidWalletTransferService.new(organization: org, payload: payload.merge("amount_credits" => "61",
    "source_lot_allocations" => [
      {"source_transaction_id" => purchases[0].id, "amount_credits" => "31"},
      {"source_transaction_id" => purchases[1].id, "amount_credits" => "30"}
    ])).call
  raise "changed replay succeeded"
rescue NyxidWalletTransferService::PayloadConflict
end
rejected_payload = payload.merge("operation_id" => SecureRandom.uuid)
rejection = NyxidWalletTransferService.new(organization: org, payload: rejected_payload).call
assert(rejection["status"] == "rejected", "insufficient lot operation succeeded")
assert(NyxidWalletTransferService.new(organization: org, payload: rejected_payload).call == rejection,
  "definitive provider rejection was not immutable")
assert(source.reload.credits_balance == 40 && dest.reload.credits_balance == 60, "refusal changed balances")
puts "Atomic provider contract passed"

# Real Rack/Rails requests through the shipped provider controller and bearer
# authentication. All keys, wallets and organizations are isolated fixtures.
session = ActionDispatch::Integration::Session.new(Rails.application)
session.host! "localhost"
full_key = ApiKey.create!(organization: org, name: "fixture transfer")
headers = {"Authorization" => "Bearer #{full_key.value}"}
endpoint = "/api/v1/wallet_transfers"
session.post(endpoint, params: {wallet_transfer: payload}, as: :json)
assert(session.response.status == 401, "unauthenticated provider transfer was accepted")
session.get("#{endpoint}/#{payload.fetch('operation_id')}")
assert(session.response.status == 401, "unauthenticated receipt was exposed")
session.post(endpoint, params: {wallet_transfer: payload}, headers: headers, as: :json)
assert(session.response.status == 200 && JSON.parse(session.response.body).fetch("wallet_transfer") == receipt,
  "HTTP exact replay failed")
session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: headers)
assert(session.response.status == 200 && JSON.parse(session.response.body).fetch("wallet_transfer") == receipt,
  "HTTP receipt readback failed")
changed = payload.merge("amount_credits" => "1", "source_lot_allocations" => [
  {"source_transaction_id" => purchases.first.id, "amount_credits" => "1"}
])
session.post(endpoint, params: {wallet_transfer: changed}, headers: headers, as: :json)
assert(session.response.status == 409, "HTTP changed replay did not conflict")

# Organization-specific receipt and wallet scoping.
other_org = Organization.create!(name: "Other fixture organization", default_currency: "USD", document_locale: "en",
  timezone: "UTC", hmac_key: SecureRandom.hex(32))
other_entity = BillingEntity.create!(organization: other_org, name: "Other fixture", code: SecureRandom.uuid,
  default_currency: "USD")
other_customer = Customer.create!(organization: other_org, billing_entity: other_entity, external_id: SecureRandom.uuid, currency: "USD")
other_wallet = Wallet.create!(organization: other_org, customer: other_customer, currency: "USD", status: :active,
  rate_amount: 1, balance_cents: 0, credits_balance: 0, traceable: true)
other_key = ApiKey.create!(organization: other_org, name: "fixture other")
other_headers = {"Authorization" => "Bearer #{other_key.value}"}
session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: other_headers)
assert(session.response.status == 404, "cross-organization receipt was exposed")
[
  {"destination_wallet_id" => other_wallet.id},
  {"source_wallet_id" => other_wallet.id},
  {"destination_wallet_id" => source.id},
  {"source_wallet_id" => "invalid"},
  {"amount_credits" => "1.001"},
  {"currency" => "EUR"},
  {"rate_amount" => "2"},
  {"source_lot_allocations" => [{"source_transaction_id" => SecureRandom.uuid, "amount_credits" => "60"}]}
].each do |change|
  session.post(endpoint, params: {wallet_transfer: payload.merge("operation_id" => SecureRandom.uuid).merge(change)},
    headers: headers, as: :json)
  assert(session.response.status == 422, "invalid or foreign wallet request was accepted")
end
[source, dest].each do |wallet|
  wallet.update!(expiration_at: Time.current + 1.day)
  session.get("/api/v1/wallet_transfer_capabilities/#{wallet.id}", headers: headers)
  assert(session.response.status == 200 && !JSON.parse(session.response.body).dig("wallet_transfer_capability", "eligible"),
    "wallet-wide expiry was reported eligible")
  future_expiry = payload.merge("operation_id" => SecureRandom.uuid, "amount_credits" => "1",
    "source_lot_allocations" => [{"source_transaction_id" => purchases.first.id, "amount_credits" => "1"}])
  session.post(endpoint, params: {wallet_transfer: future_expiry}, headers: headers, as: :json)
  assert(session.response.status == 422, "future wallet-wide expiry was transferred")
  wallet.update!(expiration_at: nil)
  session.post(endpoint, params: {wallet_transfer: future_expiry}, headers: headers, as: :json)
  assert(session.response.status == 422, "rejected identity became eligible on retry")
end
same_org_other_entity=BillingEntity.create!(organization:org,name:"Different legal entity",code:SecureRandom.uuid,default_currency:"USD")
cross_customer=Customer.create!(organization:org,billing_entity:same_org_other_entity,external_id:SecureRandom.uuid,currency:"USD")
cross_wallet=Wallet.create!(organization:org,customer:cross_customer,currency:"USD",status: :active,rate_amount:1,
  balance_cents:0,credits_balance:0,traceable:true)
cross_payload=payload.merge("operation_id"=>SecureRandom.uuid,"destination_wallet_id"=>cross_wallet.id,
  "amount_credits"=>"1","source_lot_allocations"=>[{"source_transaction_id"=>purchases.first.id,"amount_credits"=>"1"}])
session.post(endpoint,params:{wallet_transfer:cross_payload},headers:headers,as: :json)
assert(session.response.status==422 && cross_wallet.reload.credits_balance.zero?, "cross billing entity transfer accepted")
malformed=payload.merge("operation_id"=>SecureRandom.uuid,"amount_credits"=>"1.001")
session.post(endpoint,params:{wallet_transfer:malformed},headers:headers,as: :json)
assert(session.response.status==422 && JSON.parse(session.response.body)["code"]=="immutable_operation_rejected","malformed transfer not durable")
session.post(endpoint,params:{wallet_transfer:malformed.merge("amount_credits"=>"60")},headers:headers,as: :json)
assert(session.response.status==409,"changed malformed transfer accepted")
assert(source.reload.credits_balance == 40 && dest.reload.credits_balance == 60 && other_wallet.reload.credits_balance.zero?,
  "unauthorized or invalid request changed balances")

# Exercise provider entitlement-dependent API key scopes using the same
# premium-enabled policy fixture that the upstream request specs simulate.
# This affects only this isolated test process.
class << License
  alias_method :nyxid_fixture_original_premium?, :premium?
  def premium? = true
end
begin
  org.update!(premium_integrations: ["api_permissions"])
  Rails.cache.clear
  read_key = ApiKey.create!(organization: org, permissions: {"wallet_transaction" => ["read"]})
  write_key = ApiKey.create!(organization: org, permissions: {"wallet_transaction" => ["write"]})
  session.post(endpoint, params: {wallet_transfer: payload}, headers: {"Authorization" => "Bearer #{read_key.value}"}, as: :json)
  assert(session.response.status == 403, "provider API read key authorized a transfer")
  session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: {"Authorization" => "Bearer #{write_key.value}"})
  assert(session.response.status == 403, "provider API write-only key authorized receipt read")
  session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: {"Authorization" => "Bearer #{read_key.value}"})
  assert(session.response.status == 200, "receipt read permission failed")
ensure
  class << License
    alias_method :premium?, :nyxid_fixture_original_premium?
    remove_method :nyxid_fixture_original_premium?
  end
end

# Use an expired received purchase fragment with prior usage, a direct newer
# purchased lot, and a provider-granted lot. Explicit expiry must consume
# only the named expired received fragment.
received = dest.wallet_transactions.find(receipt.fetch("allocated_lots").first.fetch("destination_transaction_id"))
received.update!(settled_at: now - 366.days)
received.update!(remaining_amount_cents: 2_000)
direct = dest.wallet_transactions.create!(organization: org, amount: 10, credit_amount: 10,
  transaction_type: :inbound, transaction_status: :purchased, status: :settled, source: :manual,
  settled_at: now, remaining_amount_cents: 1_000)
granted = dest.wallet_transactions.create!(organization: org, amount: 5, credit_amount: 5,
  transaction_type: :inbound, transaction_status: :granted, status: :settled, source: :manual,
  settled_at: now, remaining_amount_cents: 500)
dest.update!(credits_balance: 65, balance_cents: 6_500, credits_ongoing_balance: 55, ongoing_balance_cents: 5_500, consumed_credits: 10, consumed_amount_cents: 1_000)
expiry = {"operation_id" => SecureRandom.uuid, "wallet_id" => dest.id,
  "lots" => [{"source_transaction_id" => received.id, "amount_credits" => "20"}]}
expiry_endpoint = "/api/v1/wallet_expirations"
session.post(expiry_endpoint, params: {wallet_expiration: expiry}, headers: headers, as: :json)
assert(session.response.status == 200, "explicit expiry HTTP call failed")
expiry_receipt = JSON.parse(session.response.body).fetch("wallet_expiration")
session.post(expiry_endpoint, params: {wallet_expiration: expiry}, headers: headers, as: :json)
assert(session.response.status == 200 && JSON.parse(session.response.body).fetch("wallet_expiration") == expiry_receipt,
  "explicit expiry retry was not idempotent")
assert(received.reload.remaining_amount_cents.zero? && direct.reload.remaining_amount_cents == 1000 &&
  granted.reload.remaining_amount_cents == 500, "expiry touched a different lot")
assert(dest.reload.credits_balance == 45 && dest.consumed_credits == 10, "expiry changed usage consumption or debited twice")
refresh_ongoing(dest,1000)
assert(dest.credits_ongoing_balance == 35 && dest.ongoing_balance_cents == 3500, "expiry did not preserve ongoing balance offset")
session.get("#{expiry_endpoint}/#{expiry.fetch('operation_id')}", headers: headers)
assert(session.response.status == 200 && JSON.parse(session.response.body).fetch("wallet_expiration") == expiry_receipt,
  "expiry GET receipt failed")
session.get("#{expiry_endpoint}/#{expiry.fetch('operation_id')}", headers: other_headers)
assert(session.response.status == 404, "foreign expiry receipt was exposed")
session.get("#{expiry_endpoint}/#{payload.fetch('operation_id')}", headers: headers)
assert(session.response.status == 404, "transfer receipt exposed through expiry route")
session.get("#{endpoint}/#{expiry.fetch('operation_id')}", headers: headers)
assert(session.response.status == 404, "expiry receipt exposed through transfer route")
session.get("#{expiry_endpoint}/#{SecureRandom.uuid}", headers: headers)
assert(session.response.status == 404, "unknown expiry receipt was exposed")
session.get("#{expiry_endpoint}/invalid", headers: headers)
assert(session.response.status == 404, "invalid receipt ID did not fail closed")
session.post(expiry_endpoint, params: {wallet_expiration: expiry}, as: :json)
assert(session.response.status == 401, "anonymous expiry request accepted")
changed_expiry = expiry.merge("lots" => [{"source_transaction_id" => received.id, "amount_credits" => "1"}])
session.post(expiry_endpoint, params: {wallet_expiration: changed_expiry}, headers: headers, as: :json)
assert(session.response.status == 409, "changed expiry payload did not conflict")
bad_expiry = expiry.merge("operation_id" => SecureRandom.uuid, "lots" => [
  {"source_transaction_id" => direct.id, "amount_credits" => "0.001"}
])
session.post(expiry_endpoint, params: {wallet_expiration: bad_expiry}, headers: headers, as: :json)
assert(session.response.status == 422 && JSON.parse(session.response.body)["code"] == "immutable_operation_rejected",
  "malformed expiry did not produce immutable rejection")
session.get("#{expiry_endpoint}/#{bad_expiry.fetch('operation_id')}", headers: headers)
assert(session.response.status == 200 && JSON.parse(session.response.body).dig("wallet_expiration","status") == "rejected",
  "rejected expiry receipt was not durable")
session.post(expiry_endpoint, params: {wallet_expiration: bad_expiry.merge("lots" => expiry["lots"])}, headers: headers, as: :json)
assert(session.response.status == 409, "changed malformed expiry was accepted")
[direct, granted].each do |ineligible|
  invalid_expiry=expiry.merge("operation_id"=>SecureRandom.uuid, "lots"=>[{"source_transaction_id"=>ineligible.id,"amount_credits"=>"1"}])
  2.times do
    session.post(expiry_endpoint,params:{wallet_expiration:invalid_expiry},headers:headers,as: :json)
    assert(session.response.status==422 && JSON.parse(session.response.body)["code"]=="immutable_operation_rejected","ineligible expiry was not immutable")
  end
end
assert(dest.reload.credits_balance == 45, "invalid expiry changed balances")
class << License
  alias_method :nyxid_fixture_original_premium?, :premium?
  def premium? = true
end
begin
  Rails.cache.clear
  session.post(expiry_endpoint, params: {wallet_expiration: expiry}, headers: {"Authorization"=>"Bearer #{read_key.value}"}, as: :json)
  assert(session.response.status==403,"read-only key authorized expiry")
  session.get("#{expiry_endpoint}/#{expiry.fetch('operation_id')}", headers: {"Authorization"=>"Bearer #{write_key.value}"})
  assert(session.response.status==403,"write-only key authorized expiry readback")
ensure
  class << License
    alias_method :premium?, :nyxid_fixture_original_premium?
    remove_method :nyxid_fixture_original_premium?
  end
end
puts "Provider HTTP authority, immutable receipt and explicit mixed-lot expiry passed"

# This is the production NyxID ensure_wallet HTTP body, including the absence
# of a traceable option. Confirm the upstream default on a fresh customer.
new_customer = Customer.create!(organization: org, billing_entity: entity, external_id: SecureRandom.uuid, currency: "USD")
session.post("/api/v1/wallets", params: {wallet: {
  external_customer_id: new_customer.external_id, currency: "USD", rate_amount: "1"}}, headers: headers, as: :json)
assert(session.response.status == 200 || session.response.status == 201, "NyxID provider wallet provisioning failed")
provisioned = new_customer.wallets.active.sole
assert(provisioned.traceable?, "newly provisioned wallet was not traceable")
capabilities = "/api/v1/wallet_transfer_capabilities/#{provisioned.id}"
session.get(capabilities, headers: headers)
assert(session.response.status == 200 && JSON.parse(session.response.body).dig("wallet_transfer_capability", "eligible"),
  "provider capability did not recognize provisioned wallet")
provisioned.update!(traceable: false)
session.get(capabilities, headers: headers)
assert(session.response.status == 200 && !JSON.parse(session.response.body).dig("wallet_transfer_capability", "eligible"),
  "legacy nontraceable wallet was reported eligible")
puts "NyxID wallet provisioning traceability and legacy eligibility passed"

# Competing independent provider writers must run through the same upstream
# customer prepaid-credit lock. Exercise a native specific-lot void and an
# atomic transfer with distinct operation identities in parallel.
concurrent_source_customer = Customer.create!(organization: org, billing_entity: entity,
  external_id: SecureRandom.uuid, currency: "USD")
concurrent_dest_customer = Customer.create!(organization: org, billing_entity: entity,
  external_id: SecureRandom.uuid, currency: "USD")
concurrent_source = Wallet.create!(organization: org, customer: concurrent_source_customer, currency: "USD",
  status: :active, rate_amount: 1, balance_cents: 2_000, credits_balance: 20, traceable: true)
concurrent_dest = Wallet.create!(organization: org, customer: concurrent_dest_customer, currency: "USD",
  status: :active, rate_amount: 1, balance_cents: 0, credits_balance: 0, traceable: true)
concurrent_lot = concurrent_source.wallet_transactions.create!(organization: org, amount: 20, credit_amount: 20,
  transaction_type: :inbound, transaction_status: :purchased, status: :settled,
  source: :manual, settled_at: now, remaining_amount_cents: 2_000)
concurrent_payload = {
  "operation_id" => SecureRandom.uuid, "source_wallet_id" => concurrent_source.id,
  "destination_wallet_id" => concurrent_dest.id, "currency" => "USD", "rate_amount" => "1",
  "amount_credits" => "12", "source_lot_allocations" => [
    {"source_transaction_id" => concurrent_lot.id, "amount_credits" => "12"}
  ]
}
transfer_writer = Thread.new do
  ActiveRecord::Base.connection_pool.with_connection do
    NyxidWalletTransferService.new(organization: Organization.find(org.id), payload: concurrent_payload).call
  end
end
native_writer = Thread.new do
  ActiveRecord::Base.connection_pool.with_connection do
    wallet = Wallet.find(concurrent_source.id)
    WalletTransactions::VoidService.call!(
      wallet: wallet, wallet_credit: WalletCredit.new(wallet: wallet, credit_amount: 5),
      inbound_wallet_transaction: WalletTransaction.find(concurrent_lot.id), source: :manual
    )
  end
end
concurrent_receipt = transfer_writer.value
native_writer.value
assert(concurrent_receipt["status"] == "committed", "transfer competing with native void did not commit")
assert(concurrent_source.reload.credits_balance == 3 && concurrent_dest.reload.credits_balance == 12 &&
  concurrent_lot.reload.remaining_amount_cents == 300, "native void and transfer did not conserve lot value")

# Opposing distinct operations acquire the customer locks in stable order.
dest_fragment = concurrent_receipt.fetch("allocated_lots").first.fetch("destination_transaction_id")
opposite_payload = concurrent_payload.merge("operation_id" => SecureRandom.uuid,
  "source_wallet_id" => concurrent_dest.id, "destination_wallet_id" => concurrent_source.id,
  "amount_credits" => "2", "source_lot_allocations" => [
    {"source_transaction_id" => dest_fragment, "amount_credits" => "2"}
  ])
forward_payload = concurrent_payload.merge("operation_id" => SecureRandom.uuid, "amount_credits" => "1",
  "source_lot_allocations" => [{"source_transaction_id" => concurrent_lot.id, "amount_credits" => "1"}])
opposite_receipts = [opposite_payload, forward_payload].map do |operation|
  Thread.new do
    ActiveRecord::Base.connection_pool.with_connection do
      NyxidWalletTransferService.new(organization: Organization.find(org.id), payload: operation).call
    end
  end
end.map(&:value)
assert(opposite_receipts.all? { |row| row["status"] == "committed" }, "opposing independent transfers did not commit")
assert(concurrent_source.reload.credits_balance == 4 && concurrent_dest.reload.credits_balance == 11,
  "opposing transfers did not preserve total credits")
puts "Native void and opposing independent provider writers passed"

# Verify provider-native purchase creation remains pending until paid and the
# transfer extension refuses it. No invoice worker runs in this fixture.
provisioned.update!(traceable: true)
session.post("/api/v1/wallet_transactions", params: {wallet_transaction: {
  wallet_id: provisioned.id, paid_credits: "1", invoice_requires_successful_payment: true
}}, headers: headers, as: :json)
assert([200,201].include?(session.response.status), "native purchase creation failed")
pending_purchase=provisioned.wallet_transactions.purchased.pending.sole
pending_payload=payload.merge("operation_id"=>SecureRandom.uuid,"source_wallet_id"=>provisioned.id,
  "destination_wallet_id"=>dest.id,"amount_credits"=>"1","source_lot_allocations"=>[
    {"source_transaction_id"=>pending_purchase.id,"amount_credits"=>"1"}])
session.post(endpoint,params:{wallet_transfer:pending_payload},headers:headers,as: :json)
assert(session.response.status==422 && provisioned.reload.credits_balance.zero?, "pending native purchase transferred")

# Read the actual upstream serialized transaction history used by NyxID.
session.get("/api/v1/wallets/#{dest.id}/wallet_transactions", headers: headers)
assert(session.response.status==200,"native wallet history failed")
rows=JSON.parse(session.response.body).fetch("wallet_transactions")
row=rows.find { |transaction| transaction["lago_id"]==received.id }
assert(row && row["transaction_status"]=="purchased" && row["status"]=="settled" &&
  BigDecimal(row.fetch("remaining_credit_amount").to_s).zero? && row["settled_at"].present?,
  "native serializer lost transferred purchase provenance")
puts "Native pending purchase and serialized lot history passed"
