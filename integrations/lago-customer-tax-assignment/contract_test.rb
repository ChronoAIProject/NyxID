# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
require "timeout"

# Executed only in an isolated, migrated, pinned Rails/PostgreSQL fixture.
# Every concurrent actor uses its own real PostgreSQL connection.
Thread.report_on_exception = true
CASES = []
def assert(condition, message)
  raise message unless condition
end
def check(name)
  yield
  CASES << name
  puts "CASE #{name} PASS"
end
def fixture_customer(org, entity)
  Customer.create!(organization: org, billing_entity: entity, external_id: SecureRandom.uuid,
    currency: "USD", country: "SG", timezone: "UTC")
end
def payload_for(customer, tax, change = {})
  {"operation_id" => SecureRandom.uuid, "customer_external_id" => customer.external_id,
    "expected_customer_id" => customer.id, "expected_billing_entity_code" => customer.billing_entity.code,
    "expected_customer_country" => "SG", "expected_currency" => customer.currency,
    "expected_timezone" => customer.timezone, "tax_code" => tax.code,
    "expected_rate_percent" => "9"}.merge(change)
end
def apply(org, payload)
  NyxidCustomerTaxAssignmentService.new(organization: org, payload:).call
end
def codes(customer)
  Customer.uncached { Customer.find(customer.id).taxes.reorder(:code).pluck(:code) }
end
def actor(&block)
  Thread.new { ActiveRecord::Base.connection_pool.with_connection { block.call } }
end
def await(queue)
  Timeout.timeout(15) { queue.pop }
end
def join(thread)
  Timeout.timeout(20) { thread.value }
end
def waiting_for_lock(pid)
  deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + 10
  loop do
    row = ActiveRecord::Base.connection.select_one("SELECT wait_event_type FROM pg_stat_activity WHERE pid = #{Integer(pid)}")
    return if row && row["wait_event_type"] == "Lock"
    raise "contending PostgreSQL session never waited on a real lock" if Process.clock_gettime(Process::CLOCK_MONOTONIC) >= deadline
    Thread.pass
  end
end

org = Organization.create!(name: "NyxID tax contract", default_currency: "USD", document_locale: "en",
  timezone: "UTC", hmac_key: SecureRandom.hex(32))
entity = BillingEntity.create!(organization: org, name: "Singapore fixture", code: SecureRandom.uuid,
  country: "SG", timezone: "UTC", default_currency: "USD", eu_tax_management: false)
tax = Tax.create!(organization: org, code: "sg_gst_9", name: "SG GST", rate: 9, applied_to_organization: false)
exempt = Tax.create!(organization: org, code: "operator_exempt_0", name: "Operator exemption", rate: 0, applied_to_organization: false)

key = ApiKey.create!(organization: org, name: "isolated customer-tax contract")
secret = SecureRandom.hex(32)
ENV["NYXID_CUSTOMER_TAX_ASSIGNMENT_API_KEY_ID"] = key.id
ENV["NYXID_CUSTOMER_TAX_ASSIGNMENT_SECRET"] = secret
headers = {"Authorization" => "Bearer #{key.value}", "X-NyxID-Customer-Tax-Assignment-Key" => secret}
session = ActionDispatch::Integration::Session.new(Rails.application)
session.host! "localhost"
endpoint = "/api/v1/nyxid/customer_tax_assignments"
capability = "/api/v1/nyxid/customer_tax_assignment/capabilities"

check("upstream_shared_guard") do
  assert(NyxidCustomerTaxGuard.upstream_matches?, "upstream ApplyTaxesService bytes differ")
  assert(NyxidCustomerTaxGuard.installed?, "shared stock writer fence is absent")
end
customer = fixture_customer(org, entity)
payload = payload_for(customer, tax)
receipt = nil
check("atomic_apply_and_receipt") do
  receipt = apply(org, payload)
  assert(receipt["outcome"] == "applied" && codes(customer) == [tax.code], "conditional assignment did not apply one tax")
  assert(NyxidCustomerTaxAssignment.find_by!(organization: org, operation_id: payload["operation_id"]).receipt == receipt,
    "receipt was not committed with assignment")
end
check("same_operation_replay") do
  assert(apply(org, payload) == receipt && codes(customer) == [tax.code], "same operation reapplied or changed its receipt")
end
check("replay_after_operator_removal") do
  Customers::ApplyTaxesService.call(customer: Customer.find(customer.id), tax_codes: []).raise_if_error!
  assert(apply(org, payload) == receipt && codes(customer).empty?, "receipt replay resurrected operator-removed tax")
end
check("same_operation_payload_conflict") do
  begin
    apply(org, payload.merge("expected_rate_percent" => "8"))
    raise "changed immutable operation accepted"
  rescue NyxidCustomerTaxAssignmentService::PayloadConflict
  end
  assert(codes(customer).empty?, "payload conflict changed taxes")
end
check("existing_override_preserved") do
  c = fixture_customer(org, entity)
  Customers::ApplyTaxesService.call(customer: c, tax_codes: [exempt.code]).raise_if_error!
  # Preload stale associations; the conditional path must read fresh SQL.
  c.taxes.load
  r = apply(org, payload_for(c, tax))
  assert(r["outcome"] == "conflict_existing" && r["observed_tax_codes"] == [exempt.code] && codes(c) == [exempt.code],
    "existing zero-rate override was overwritten or combined")
end
check("concurrent_stock_override_first") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  entered, release, pid = Queue.new, Queue.new, Queue.new
  stock = actor do
    Customer.transaction do
      Customers::ApplyTaxesService.call(customer: Customer.find(c.id), tax_codes: [exempt.code]).raise_if_error!
      entered << true
      await(release)
    end
  end
  await(entered)
  conditional = actor do
    pid << ActiveRecord::Base.connection.select_value("SELECT pg_backend_pid()")
    apply(org, p)
  end
  waiting_for_lock(await(pid))
  release << true
  join(stock)
  r = join(conditional)
  assert(r["outcome"] == "conflict_existing" && codes(c) == [exempt.code], "stock-first race lost the operator override")
end
check("concurrent_conditional_first") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  entered, release, pid = Queue.new, Queue.new, Queue.new
  conditional = actor do
    Customer.transaction do
      r = apply(org, p)
      entered << true
      await(release)
      r
    end
  end
  await(entered)
  stock = actor do
    pid << ActiveRecord::Base.connection.select_value("SELECT pg_backend_pid()")
    Customers::ApplyTaxesService.call(customer: Customer.find(c.id), tax_codes: [exempt.code]).raise_if_error!
  end
  waiting_for_lock(await(pid))
  release << true
  assert(join(conditional)["outcome"] == "applied", "conditional-first operation failed")
  join(stock)
  assert(codes(c) == [exempt.code], "later stock override was not authoritative")
  assert(apply(org, p)["outcome"] == "applied" && codes(c) == [exempt.code], "replay reapplied over later stock override")
end
check("stale_stock_association_refreshed") do
  c = fixture_customer(org, entity)
  stale = Customer.find(c.id)
  stale.taxes.load
  apply(org, payload_for(c, tax))
  Customers::ApplyTaxesService.call(customer: stale, tax_codes: [exempt.code]).raise_if_error!
  assert(codes(c) == [exempt.code], "preloaded stock associations bypassed the fresh locked read")
end
check("delayed_post_receipt_absence_same_operation_retry") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  entered, release, pid = Queue.new, Queue.new, Queue.new
  first = actor do
    Customer.transaction do
      r = apply(org, p)
      entered << true
      await(release)
      r
    end
  end
  await(entered)
  session.get("#{endpoint}/#{p.fetch('operation_id')}", headers: headers)
  assert(session.response.status == 404, "interim GET should observe no COMMITTED receipt")
  retrying = actor do
    pid << ActiveRecord::Base.connection.select_value("SELECT pg_backend_pid()")
    apply(org, p)
  end
  waiting_for_lock(await(pid))
  release << true
  assert(join(first) == join(retrying), "uncertain retry did not return the SAME committed receipt")
  assert(NyxidCustomerTaxAssignment.where(organization: org, operation_id: p["operation_id"]).count == 1 && codes(c) == [tax.code],
    "delayed POST plus absent receipt duplicated operation")
end
check("same_operation_different_customer_serialized") do
  a, b = fixture_customer(org, entity), fixture_customer(org, entity)
  p = payload_for(a, tax)
  changed = payload_for(b, tax, "operation_id" => p["operation_id"])
  results = [p, changed].map do |input|
    actor do
      begin
        apply(org, input)
      rescue NyxidCustomerTaxAssignmentService::PayloadConflict
        :conflict
      end
    end
  end.map { |t| join(t) }
  assert(results.count(:conflict) == 1 && [codes(a), codes(b)].count([tax.code]) == 1,
    "same operation on different customers mutated both")
end
check("rollback_has_no_assignment_or_receipt") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  Customer.transaction do
    apply(org, p)
    raise ActiveRecord::Rollback
  end
  assert(codes(c).empty? && !NyxidCustomerTaxAssignment.exists?(organization: org, operation_id: p["operation_id"]),
    "rollback left a tax or receipt")
end
check("context_conflicts_are_immutable") do
  [{"expected_billing_entity_code" => "wrong"}, {"expected_customer_id" => SecureRandom.uuid},
    {"expected_currency" => "EUR"}, {"expected_timezone" => "Asia/Singapore"},
    {"expected_rate_percent" => "8"}].each do |change|
    c = fixture_customer(org, entity)
    p = payload_for(c, tax, change)
    r = apply(org, p)
    assert(r["outcome"] == "conflict_context" && codes(c).empty?, "context mismatch wrote tax")
    assert(apply(org, p) == r && codes(c).empty?, "context conflict became mutable")
  end
end
check("non_sg_or_eu_entity_refused") do
  [{country: "US"}, {country: nil}, {eu_tax_management: true}].each do |change|
    e = BillingEntity.create!(organization: org, name: "Other", code: SecureRandom.uuid, country: "SG",
      default_currency: "USD", eu_tax_management: false)
    e.update_columns(change)
    c = fixture_customer(org, e)
    assert(apply(org, payload_for(c, tax))["outcome"] == "conflict_context" && codes(c).empty?, "unsafe seller entity was assigned")
  end
end
check("missing_customer_or_tax_never_upserts") do
  count = org.customers.count
  [payload_for(customer, tax, "customer_external_id" => SecureRandom.uuid),
    payload_for(customer, tax, "tax_code" => "missing")].each do |p|
    begin
      apply(org, p)
      raise "missing resource accepted"
    rescue NyxidCustomerTaxAssignmentService::MissingResource
    end
  end
  assert(org.customers.count == count, "missing customer caused a stub upsert")
end

check("http_dedicated_auth_and_capability") do
  session.get(capability)
  assert(session.response.status == 401, "anonymous capability accepted")
  session.get(capability, headers: {"Authorization" => headers["Authorization"]})
  assert(session.response.status == 403, "missing dedicated secret accepted")
  session.get(capability, headers: headers)
  body = JSON.parse(session.response.body)
  assert(session.response.status == 200 && body["supported"] && body["apply_taxes_locked"] && body["receipt_table_ready"] &&
    body["protocol_version"] == 1 && body["upstream_commit"] == NyxidCustomerTaxGuard::UPSTREAM_COMMIT, "capability proof incomplete")
end
check("http_receipt_and_exact_replay") do
  session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: headers)
  assert(session.response.status == 200 && JSON.parse(session.response.body)["customer_tax_assignment"] == receipt,
    "HTTP receipt not returned")
  session.post(endpoint, params: {customer_tax_assignment: payload}, headers: headers, as: :json)
  assert(session.response.status == 200 && JSON.parse(session.response.body)["customer_tax_assignment"] == receipt && codes(customer).empty?,
    "HTTP receipt replay reapplied removed tax")
  session.get("#{endpoint}/#{SecureRandom.uuid}", headers: headers)
  assert(session.response.status == 404, "unknown receipt exposed")
end
check("http_foreign_key_and_organization_refused") do
  other = Organization.create!(name: "Other tax fixture", default_currency: "USD", document_locale: "en", timezone: "UTC",
    hmac_key: SecureRandom.hex(32))
  other_key = ApiKey.create!(organization: other, name: "other")
  session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: headers.merge("Authorization" => "Bearer #{other_key.value}"))
  assert(session.response.status == 403, "different key ID could read dedicated receipt")
  ENV["NYXID_CUSTOMER_TAX_ASSIGNMENT_API_KEY_ID"] = other_key.id
  session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: headers.merge("Authorization" => "Bearer #{other_key.value}"))
  assert(session.response.status == 404, "receipt escaped organization scope")
  ENV["NYXID_CUSTOMER_TAX_ASSIGNMENT_API_KEY_ID"] = key.id
end
check("http_mutation_and_bounded_validation") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
  assert(session.response.status == 200 && codes(c) == [tax.code], "real HTTP conditional write failed")
  session.post(endpoint, params: {customer_tax_assignment: p.merge("expected_rate_percent" => "8")}, headers: headers, as: :json)
  assert(session.response.status == 409, "HTTP immutable payload mismatch accepted")
  session.post(endpoint, params: {customer_tax_assignment: p.merge("extra" => "refused")}, headers: headers, as: :json)
  assert(session.response.status == 422, "unknown request field accepted")
end
check("finalized_documents_and_unrelated_fields_unchanged") do
  c = fixture_customer(org, entity)
  c.update!(legal_name: "Retained fixture name", legal_number: "retained", tax_identification_number: "retained")
  finalized = Invoice.create!(organization: org, billing_entity: entity, customer: c, currency: "USD",
    issuing_date: Date.current - 1, payment_due_date: Date.current - 1, status: :finalized,
    invoice_type: :subscription, ready_to_be_refreshed: false)
  draft = Invoice.create!(organization: org, billing_entity: entity, customer: c, currency: "USD",
    issuing_date: Date.current, payment_due_date: Date.current, status: :draft,
    invoice_type: :subscription, ready_to_be_refreshed: false)
  before = c.reload.attributes
  final_before = finalized.reload.attributes
  invoices = org.invoices.count
  apply(org, payload_for(c, tax))
  assert(c.reload.attributes == before && org.invoices.count == invoices, "assignment changed customer details or created an invoice")
  assert(finalized.reload.attributes == final_before, "finalized document was changed")
  assert(draft.reload.ready_to_be_refreshed, "standard open-draft refresh was not marked")
end
puts "NYXID_CUSTOMER_TAX_CONTRACT_PASS cases=#{CASES.length}"
