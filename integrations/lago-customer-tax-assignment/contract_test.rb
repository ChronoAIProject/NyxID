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
    # Rails runner's executor enables query cache. Each observation must reach
    # PostgreSQL; cached initial non-lock state cannot prove a physical wait.
    row = ActiveRecord::Base.uncached do
      ActiveRecord::Base.connection.select_one("SELECT wait_event_type FROM pg_stat_activity WHERE pid = #{Integer(pid)}")
    end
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

check("context_precedes_existing_override") do
  c = fixture_customer(org, entity)
  Customers::ApplyTaxesService.call(customer: c, tax_codes: [exempt.code]).raise_if_error!
  r = apply(org, payload_for(c, tax, "expected_customer_id" => SecureRandom.uuid))
  assert(r["outcome"] == "conflict_context" && r["observed_tax_codes"] == [exempt.code] && codes(c) == [exempt.code],
    "existing tax hid the identity/context mismatch")
end
check("archived_missing_foreign_entity_and_defaults_refused") do
  [:archived, :missing, :foreign, :taxed].each do |kind|
    e = BillingEntity.create!(organization: org, name: "Entity context", code: SecureRandom.uuid,
      country: "SG", default_currency: "USD", eu_tax_management: false)
    c = fixture_customer(org, e)
    p = payload_for(c, tax)
    case kind
    when :archived then e.update_columns(archived_at: Time.current)
    when :missing then e.update_columns(deleted_at: Time.current)
    when :foreign
      foreign_org = Organization.create!(name: "Foreign entity", default_currency: "USD", document_locale: "en", timezone: "UTC", hmac_key: SecureRandom.hex(32))
      foreign = BillingEntity.create!(organization: foreign_org, name: "Foreign", code: SecureRandom.uuid, country: "SG", default_currency: "USD")
      c.update_columns(billing_entity_id: foreign.id)
    when :taxed then e.applied_taxes.create!(organization_id: org.id, tax: exempt)
    end
    assert(apply(org, p)["outcome"] == "conflict_context" && codes(c).empty?, "invalid entity context was assigned: #{kind}")
  end
end
check("retry_commits_first_operator_override_delayed_original_replays") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  entered, release = Queue.new, Queue.new
  original = actor do
    entered << true
    await(release) # original has not acquired any operation/customer lock
    apply(org, p)
  end
  await(entered)
  session.get("#{endpoint}/#{p.fetch('operation_id')}", headers: headers)
  assert(session.response.status == 404, "interim receipt should be absent")
  retry_receipt = apply(org, p)
  Customers::ApplyTaxesService.call(customer: Customer.find(c.id), tax_codes: [exempt.code]).raise_if_error!
  release << true
  assert(join(original) == retry_receipt && codes(c) == [exempt.code], "delayed original reapplied after retry/override")
end

# Scope a barrier to an individual actor/thread AFTER the real shared row lock.
# No production path or SQL operation is replaced; stock services execute fully.
NyxidCustomerTaxGuard.singleton_class.prepend(Module.new do
  def with_customer(customer, &block)
    super(customer) do |live|
      if (gate = Thread.current[:nyxid_tax_contract_gate])
        Thread.current[:nyxid_tax_contract_gate] = nil
        gate[0] << true
        await(gate[1])
      end
      block.call(live)
    end
  end
end)
check("real_update_rest_and_standalone_races_both_orderings") do
  [:ui_tax_only, :ui_column_and_tax, :rest_tax_only, :rest_column_and_tax, :standalone].each do |writer|
    [true, false].each do |stock_first|
      c = fixture_customer(org, entity)
      p = payload_for(c, tax)
      stock_call = lambda do
        live = Customer.find(c.id)
        case writer
        when :ui_tax_only, :ui_column_and_tax
          args = {tax_codes: [exempt.code]}
          args[:legal_name] = "Operator edited name" if writer == :ui_column_and_tax
          Customers::UpdateService.call(customer: live, args:).raise_if_error!
        when :rest_tax_only, :rest_column_and_tax
          params = {external_id: c.external_id, tax_codes: [exempt.code]}
          params[:legal_name] = "REST operator edited name" if writer == :rest_column_and_tax
          Customers::UpsertFromApiService.call(organization: org, params:).raise_if_error!
        else
          # No caller transaction: models the standalone Sidekiq entrypoint.
          Customers::ApplyTaxesService.call(customer: live, tax_codes: [exempt.code]).raise_if_error!
        end
      end
      entered, release, pid = Queue.new, Queue.new, Queue.new
      first = actor do
        Thread.current[:nyxid_tax_contract_gate] = [entered, release]
        stock_first ? stock_call.call : apply(org, p)
      end
      await(entered)
      second = actor do
        pid << ActiveRecord::Base.connection.select_value("SELECT pg_backend_pid()")
        stock_first ? apply(org, p) : stock_call.call
      end
      waiting_for_lock(await(pid))
      release << true
      a, b = join(first), join(second)
      r = stock_first ? b : a
      assert(r["outcome"] == (stock_first ? "conflict_existing" : "applied") && codes(c) == [exempt.code],
        "real #{writer}/conditional order=#{stock_first} lost override or deadlocked")
    end
  end
end
check("http_conflict_context_and_existing_receipts_commit") do
  c = fixture_customer(org, entity)
  Customers::ApplyTaxesService.call(customer: c, tax_codes: [exempt.code]).raise_if_error!
  [payload_for(c, tax), payload_for(c, tax, "expected_customer_id" => SecureRandom.uuid)].zip(%w[conflict_existing conflict_context]).each do |p, outcome|
    session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
    r = JSON.parse(session.response.body)["customer_tax_assignment"]
    assert(session.response.status == 409 && r["outcome"] == outcome && r["observed_tax_codes"] == [exempt.code], "HTTP conflict wrong")
    session.get("#{endpoint}/#{p.fetch('operation_id')}", headers: headers)
    assert(session.response.status == 200 && JSON.parse(session.response.body)["customer_tax_assignment"] == r,
      "409 receipt was rolled back")
  end
end
check("http_missing_resources_and_invalid_receipt_identity") do
  [payload_for(customer, tax, "customer_external_id" => SecureRandom.uuid), payload_for(customer, tax, "tax_code" => "missing")].each do |p|
    session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
    assert(session.response.status == 404, "missing resource did not return404")
    session.get("#{endpoint}/#{p.fetch('operation_id')}", headers: headers)
    assert(session.response.status == 404, "missing resource persisted a receipt")
  end
  session.get("#{endpoint}/not-a-uuid", headers: headers)
  assert(session.response.status == 404, "invalid receipt ID accepted")
  session.get("#{endpoint}/#{payload.fetch('operation_id')}", params: {customer_external_id: "wrong"}, headers: headers)
  assert(session.response.status == 404, "receipt read ignored customer identity")
end
check("http_unset_short_secret_or_key_id_refused") do
  [[:secret, nil], [:secret, "short"], [:key, nil]].each do |field, value|
    env = field == :secret ? "NYXID_CUSTOMER_TAX_ASSIGNMENT_SECRET" : "NYXID_CUSTOMER_TAX_ASSIGNMENT_API_KEY_ID"
    prior = ENV[env]
    value.nil? ? ENV.delete(env) : ENV[env] = value
    session.get(capability, headers: headers)
    assert(session.response.status == 403, "unconfigured dedicated auth accepted")
    ENV[env] = prior
  end
end
check("nullable_currency_timezone_and_stock_http_readback") do
  c = fixture_customer(org, entity)
  c.update_columns(currency: nil, timezone: nil)
  p = payload_for(c.reload, tax)
  session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
  assert(session.response.status == 200 && codes(c) == [tax.code], "matching nullable context refused")
  session.get("/api/v1/customers/#{c.external_id}", headers: headers)
  r = JSON.parse(session.response.body)["customer"]
  assert(session.response.status == 200 && r["external_id"] == c.external_id && r["taxes"].map { |t| t["code"] } == [tax.code] &&
    r["currency"].nil? && r["timezone"].nil?, "stock independent customer readback mismatch")
end
check("capability_and_receipt_fail_closed_without_valid_unique_index") do
  connection = ActiveRecord::Base.connection
  connection.execute("DROP INDEX nyxid_customer_tax_assignment_operation")
  begin
    session.get(capability, headers: headers)
    assert(session.response.status == 503 && !JSON.parse(session.response.body)["receipt_table_ready"], "missing index reported ready")
    session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: headers)
    assert(session.response.status == 503, "receipt query ignored missing index")
  ensure
    connection.execute("CREATE UNIQUE INDEX nyxid_customer_tax_assignment_operation ON nyxid_customer_tax_assignments (organization_id, operation_id)")
  end
end


check("customer_row_mode_avoids_fk_upgrade_deadlock") do
  c = fixture_customer(org, entity)
  entered, release, fk_inserted, pid = Queue.new, Queue.new, Queue.new, Queue.new
  writer = actor do
    Thread.current[:nyxid_tax_contract_gate] = [entered, release]
    Customers::UpdateService.call(customer: Customer.find(c.id), args: {legal_name: "Column update", tax_codes: [exempt.code]}).raise_if_error!
  end
  await(entered)
  child_writer = actor do
    Customer.transaction do
      Wallet.create!(organization: org, customer: Customer.find(c.id), currency: "USD", status: :active,
        rate_amount: 1, balance_cents: 0, credits_balance: 0, traceable: true)
      fk_inserted << true # actual FK lock is compatible with NO KEY UPDATE
      pid << ActiveRecord::Base.connection.select_value("SELECT pg_backend_pid()")
      Customer.find(c.id).flag_wallets_for_refresh
    end
  end
  await(fk_inserted)
  waiting_for_lock(await(pid))
  release << true
  join(writer)
  join(child_writer)
  assert(codes(c) == [exempt.code], "FK-compatible stock writer did not commit")
end

Invoice.prepend(Module.new do
  def update!(*args, **kwargs)
    value = super
    if (gate = Thread.current[:nyxid_invoice_refresh_gate]) && id == gate[0]
      Thread.current[:nyxid_invoice_refresh_gate] = nil
      gate[1] << true
      await(gate[2])
    end
    value
  end
end)
check("actual_draft_refresh_race_with_both_tax_writers") do
  [false, true].each do |stock|
    c = fixture_customer(org, entity)
    Wallet.create!(organization: org, customer: c, currency: "USD", status: :active,
      rate_amount: 1, balance_cents: 0, credits_balance: 0, traceable: true)
    invoice = Invoice.create!(organization: org, billing_entity: entity, customer: c, currency: "USD",
      issuing_date: Date.current, payment_due_date: Date.current, status: :draft, invoice_type: :subscription,
      total_amount_cents: 100, ready_to_be_refreshed: true)
    invoice_entered, invoice_release, tax_entered, tax_release, invoice_pid = 5.times.map { Queue.new }
    refresher = actor do
      Thread.current[:nyxid_invoice_refresh_gate] = [invoice.id, invoice_entered, invoice_release]
      invoice_pid << ActiveRecord::Base.connection.select_value("SELECT pg_backend_pid()")
      Invoices::RefreshDraftService.call(invoice: Invoice.find(invoice.id)).raise_if_error!
    end
    await(invoice_entered)
    tax_writer = actor do
      Thread.current[:nyxid_tax_contract_gate] = [tax_entered, tax_release]
      if stock
        Customers::ApplyTaxesService.call(customer: Customer.find(c.id), tax_codes: [tax.code]).raise_if_error!
      else
        apply(org, payload_for(c, tax))
      end
    end
    await(tax_entered)
    invoice_release << true
    waiting_for_lock(await(invoice_pid))
    tax_release << true
    join(refresher)
    join(tax_writer)
    assert(invoice.reload.total_amount_cents == 0 && c.reload.awaiting_wallet_refresh,
      "actual draft refresher did not exercise customer refresh edge")
    assert(invoice.ready_to_be_refreshed && !NyxidCustomerTaxRefresh.pending?(c.id, organization_id: org.id),
      "postcommit tax mark was lost after actual draft refresh")
  end
end

NyxidCustomerTaxRefresh.singleton_class.prepend(Module.new do
  def flush!(customer_id, **kwargs)
    raise "isolated postcommit failure" if Thread.current[:nyxid_fail_draft_flush]
    return if Thread.current[:nyxid_skip_draft_flush] # crash after durable commit
    super
  end
end)
check("postcommit_failure_get_readonly_exact_post_replay_repairs") do
  c = fixture_customer(org, entity)
  invoice = Invoice.create!(organization: org, billing_entity: entity, customer: c, currency: "USD",
    issuing_date: Date.current, payment_due_date: Date.current, status: :draft, invoice_type: :subscription,
    ready_to_be_refreshed: false)
  p = payload_for(c, tax)
  Thread.current[:nyxid_fail_draft_flush] = true
  begin
    session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
    assert(session.response.status == 503 && JSON.parse(session.response.body)["receipt_committed"] == true,
      "postcommit failure did not report committed receipt503")
  ensure
    Thread.current[:nyxid_fail_draft_flush] = nil
  end
  assert(codes(c) == [tax.code] && NyxidCustomerTaxRefresh.pending?(c.id, organization_id: org.id) && !invoice.reload.ready_to_be_refreshed,
    "postcommit failure lost durable intent or tax")
  session.get("#{endpoint}/#{p.fetch('operation_id')}", headers: headers)
  assert(session.response.status == 200 && JSON.parse(session.response.body)["draft_refresh_pending"] == true &&
    NyxidCustomerTaxRefresh.pending?(c.id, organization_id: org.id) && !invoice.reload.ready_to_be_refreshed, "receipt GET wrote draft state")
  Thread.current[:nyxid_skip_draft_flush] = true
  begin
    Customers::ApplyTaxesService.call(customer: Customer.find(c.id), tax_codes: []).raise_if_error!
  ensure
    Thread.current[:nyxid_skip_draft_flush] = nil
  end
  assert(codes(c).empty? && NyxidCustomerTaxRefresh.pending?(c.id, organization_id: org.id), "operator removal did not leave pending stock intent")
  session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
  assert(session.response.status == 200 && invoice.reload.ready_to_be_refreshed && !NyxidCustomerTaxRefresh.pending?(c.id, organization_id: org.id) &&
    codes(c).empty?, "exact POST replay did not repair without resurrecting operator-removed tax")
end
check("stock_crash_intent_recovers_through_existing_clock") do
  c = fixture_customer(org, entity)
  invoice = Invoice.create!(organization: org, billing_entity: entity, customer: c, currency: "USD",
    issuing_date: Date.current, payment_due_date: Date.current, status: :draft, invoice_type: :subscription,
    ready_to_be_refreshed: false)
  Thread.current[:nyxid_skip_draft_flush] = true
  begin
    Customers::UpdateService.call(customer: c, args: {legal_name: "Stock update", tax_codes: [exempt.code]}).raise_if_error!
  ensure
    Thread.current[:nyxid_skip_draft_flush] = nil
  end
  before = c.applied_taxes.order(:id).pluck(:id, :tax_id)
  assert(NyxidCustomerTaxRefresh.pending?(c.id, organization_id: org.id) && !invoice.reload.ready_to_be_refreshed, "simulated crash did not retain intent")
  Clock::RefreshDraftInvoicesJob.new.perform
  assert(!NyxidCustomerTaxRefresh.pending?(c.id, organization_id: org.id) && invoice.reload.ready_to_be_refreshed &&
    c.applied_taxes.order(:id).pluck(:id, :tax_id) == before, "Clock recovery lost flag or mutated stock taxes")
end
check("aborted_first_post_absent_receipt_same_operation_retry") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  Customer.transaction do
    apply(org, p)
    raise ActiveRecord::Rollback
  end
  session.get("#{endpoint}/#{p.fetch('operation_id')}", headers: headers)
  assert(session.response.status == 404 && codes(c).empty?, "aborted first attempt leaked receipt/tax")
  session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
  assert(session.response.status == 200 && codes(c) == [tax.code], "same immutable operation did not recover rollback")
end
check("non_sg_context_and_conflict_receipt_remain_terminal") do
  ["US", nil].each do |value|
    c = fixture_customer(org, entity)
    p = payload_for(c, tax)
    c.update_columns(country: value)
    assert(apply(org, p)["outcome"] == "conflict_context" && codes(c).empty?, "nonSG customer was assigned")
  end
  c = fixture_customer(org, entity)
  Customers::ApplyTaxesService.call(customer: c, tax_codes: [exempt.code]).raise_if_error!
  p = payload_for(c, tax)
  r = apply(org, p)
  Customers::ApplyTaxesService.call(customer: c, tax_codes: []).raise_if_error!
  assert(apply(org, p) == r && r["outcome"] == "conflict_existing" && codes(c).empty?, "conflict receipt became new assignment")
end
check("concurrent_non_tax_ui_change_refuses_stale_context") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  entered, release, pid = Queue.new, Queue.new, Queue.new
  updater = actor do
    Customer.transaction do
      Customers::UpdateService.call(customer: Customer.find(c.id), args: {country: "US"}).raise_if_error!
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
  join(updater)
  assert(join(conditional)["outcome"] == "conflict_context" && codes(c).empty?, "concurrent country change was ignored")
end
check("organization_default_tax_refused") do
  tax.update_columns(applied_to_organization: true)
  begin
    c = fixture_customer(org, entity)
    assert(apply(org, payload_for(c, tax))["outcome"] == "conflict_context" && codes(c).empty?, "organization-default tax was assigned")
  ensure
    tax.update_columns(applied_to_organization: false)
  end
end
check("partial_invalid_or_missing_schema_refuses_all_entrypoints") do
  connection = ActiveRecord::Base.connection
  ["partial", "invalid"].each do |kind|
    if kind == "partial"
      connection.execute("DROP INDEX nyxid_customer_tax_assignment_operation")
      connection.execute("CREATE UNIQUE INDEX nyxid_customer_tax_assignment_operation ON nyxid_customer_tax_assignments (organization_id, operation_id) WHERE outcome = 'applied'")
    else
      connection.execute("DROP INDEX nyxid_customer_tax_assignment_operation")
      duplicate = NyxidCustomerTaxAssignment.find_by!(operation_id: payload.fetch("operation_id")).dup
      duplicate.id = SecureRandom.uuid
      duplicate.save!
      begin
        begin
          connection.execute("CREATE UNIQUE INDEX CONCURRENTLY nyxid_customer_tax_assignment_operation ON nyxid_customer_tax_assignments (organization_id, operation_id)")
          raise "duplicate rows unexpectedly created a unique index"
        rescue ActiveRecord::RecordNotUnique
        end
      ensure
        duplicate.destroy!
      end
      assert(connection.select_value("SELECT NOT indisvalid FROM pg_index WHERE indexrelid = 'nyxid_customer_tax_assignment_operation'::regclass"), "genuine failed concurrent index was not invalid")
    end
    begin
      session.get(capability, headers: headers)
      assert(session.response.status == 503, "#{kind} index reported capability")
      session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: headers)
      assert(session.response.status == 503, "#{kind} index allowed receipt read")
      session.post(endpoint, params: {customer_tax_assignment: payload}, headers: headers, as: :json)
      assert(session.response.status == 503, "#{kind} index allowed replay")
      begin
        apply(org, payload)
        raise "direct service accepted invalid schema"
      rescue NyxidCustomerTaxAssignmentService::Unsupported
      end
    ensure
      connection.execute("DROP INDEX nyxid_customer_tax_assignment_operation")
      connection.execute("CREATE UNIQUE INDEX nyxid_customer_tax_assignment_operation ON nyxid_customer_tax_assignments (organization_id, operation_id)")
    end
  end
end
check("write_permission_required_for_capability_receipt_and_mutation") do
  class << License
    alias_method :nyxid_tax_fixture_original_premium?, :premium?
    def premium? = true
  end
  begin
    org.update!(premium_integrations: ["api_permissions"])
    Rails.cache.clear
    read = ApiKey.create!(organization: org, permissions: {"customer" => ["read"]})
    write = ApiKey.create!(organization: org, permissions: {"customer" => ["write"]})
    [read, write].each do |selected|
      ENV["NYXID_CUSTOMER_TAX_ASSIGNMENT_API_KEY_ID"] = selected.id
      chosen = headers.merge("Authorization" => "Bearer #{selected.value}")
      session.get(capability, headers: chosen)
      assert(session.response.status == (selected == read ? 403 : 200), "capability RBAC mismatch")
      session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: chosen)
      assert(session.response.status == (selected == read ? 403 : 200), "receipt RBAC mismatch")
      session.post(endpoint, params: {customer_tax_assignment: payload}, headers: chosen, as: :json)
      assert(session.response.status == (selected == read ? 403 : 200), "mutation RBAC mismatch")
    end
  ensure
    ENV["NYXID_CUSTOMER_TAX_ASSIGNMENT_API_KEY_ID"] = key.id
    org.update!(premium_integrations: [])
    Rails.cache.clear
    class << License
      alias_method :premium?, :nyxid_tax_fixture_original_premium?
      remove_method :nyxid_tax_fixture_original_premium?
    end
  end
end

check("precommit_real_row_lock503_no_receipt_same_operation_retry") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  entered, release = Queue.new, Queue.new
  holder = actor do
    Customer.transaction do
      Customer.lock("FOR NO KEY UPDATE").find(c.id)
      entered << true
      await(release)
    end
  end
  await(entered)
  begin
    session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
    body = JSON.parse(session.response.body)
    assert(session.response.status == 503 && body["code"] == "customer_tax_assignment_retry" && body["receipt_committed"] == false,
      "real precommit row lock did not return uncommitted503")
    session.get("#{endpoint}/#{p.fetch('operation_id')}", headers: headers)
    assert(session.response.status == 404 && codes(c).empty?, "precommit timeout committed receipt or tax")
  ensure
    release << true
    join(holder)
  end
  session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
  assert(session.response.status == 200 && codes(c) == [tax.code] &&
    NyxidCustomerTaxAssignment.where(organization: org, operation_id: p.fetch("operation_id")).count == 1,
    "same immutable operation failed to recover real lock timeout")
end
check("conflict_receipts_never_flush_or_expose_pending_own_or_foreign_customer") do
  foreign_org = Organization.create!(name: "Foreign pending refresh", default_currency: "USD", document_locale: "en", timezone: "UTC", hmac_key: SecureRandom.hex(32))
  foreign_entity = BillingEntity.create!(organization: foreign_org, name: "Foreign SG", code: SecureRandom.uuid,
    country: "SG", default_currency: "USD", eu_tax_management: false)
  foreign = fixture_customer(foreign_org, foreign_entity)
  foreign_marker = NyxidCustomerTaxRefresh.create!(customer_id: foreign.id, organization: foreign_org, generation: 1, completed_generation: 0)
  c = fixture_customer(org, entity)
  Thread.current[:nyxid_skip_draft_flush] = true
  begin
    Customers::ApplyTaxesService.call(customer: c, tax_codes: [exempt.code]).raise_if_error!
  ensure
    Thread.current[:nyxid_skip_draft_flush] = nil
  end
  before = NyxidCustomerTaxRefresh.find(c.id).attributes
  foreign_before = foreign_marker.attributes
  [payload_for(c, tax), payload_for(c, tax, "expected_customer_id" => foreign.id)].zip(%w[conflict_existing conflict_context]).each do |p, outcome|
    2.times do
      session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
      assert(session.response.status == 409 && JSON.parse(session.response.body).dig("customer_tax_assignment", "outcome") == outcome,
        "conflict receipt became refresh503")
      session.get("#{endpoint}/#{p.fetch('operation_id')}", headers: headers)
      assert(session.response.status == 200 && JSON.parse(session.response.body)["draft_refresh_pending"] == false,
        "non-applied receipt exposed pending refresh metadata")
    end
  end
  assert(NyxidCustomerTaxRefresh.find(c.id).attributes == before && foreign_marker.reload.attributes == foreign_before,
    "conflict POST/replay/GET wrote own or foreign intent")
  assert(!NyxidCustomerTaxRefresh.pending?(foreign.id, organization_id: org.id), "pending lookup ignored organization fence")
  NyxidCustomerTaxRefresh.flush!(c.id, organization_id: org.id)
  NyxidCustomerTaxRefresh.flush!(foreign.id, organization_id: foreign_org.id)
end
check("conditional_crash_intent_recovers_through_existing_clock") do
  c = fixture_customer(org, entity)
  invoice = Invoice.create!(organization: org, billing_entity: entity, customer: c, currency: "USD",
    issuing_date: Date.current, payment_due_date: Date.current, status: :draft, invoice_type: :subscription,
    ready_to_be_refreshed: false)
  p = payload_for(c, tax)
  Thread.current[:nyxid_skip_draft_flush] = true
  begin
    session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
    assert(session.response.status == 503 && JSON.parse(session.response.body)["receipt_committed"] == true, "crash fixture did not commit receipt")
  ensure
    Thread.current[:nyxid_skip_draft_flush] = nil
  end
  before = c.applied_taxes.order(:id).pluck(:id, :tax_id)
  assert(NyxidCustomerTaxRefresh.pending?(c.id, organization_id: org.id) && !invoice.reload.ready_to_be_refreshed, "conditional crash lost intent")
  Clock::RefreshDraftInvoicesJob.new.perform
  assert(!NyxidCustomerTaxRefresh.pending?(c.id, organization_id: org.id) && invoice.reload.ready_to_be_refreshed &&
    c.applied_taxes.order(:id).pluck(:id, :tax_id) == before, "Clock lost conditional flag or remutated taxes")
end
check("older_flush_completes_only_its_generation_after_new_stock_mark") do
  c = fixture_customer(org, entity)
  invoice = Invoice.create!(organization: org, billing_entity: entity, customer: c, currency: "USD",
    issuing_date: Date.current, payment_due_date: Date.current, status: :draft, invoice_type: :subscription,
    ready_to_be_refreshed: false)
  Thread.current[:nyxid_skip_draft_flush] = true
  begin
    Customers::ApplyTaxesService.call(customer: c, tax_codes: [tax.code]).raise_if_error!
  ensure
    Thread.current[:nyxid_skip_draft_flush] = nil
  end
  first_generation = NyxidCustomerTaxRefresh.find(c.id).generation
  entered, release, pid = Queue.new, Queue.new, Queue.new
  holder = actor do
    Invoice.transaction do
      Invoice.lock.find(invoice.id)
      entered << true
      await(release)
    end
  end
  await(entered)
  flusher = actor do
    pid << ActiveRecord::Base.connection.select_value("SELECT pg_backend_pid()")
    NyxidCustomerTaxRefresh.flush!(c.id, organization_id: org.id)
  end
  waiting_for_lock(await(pid))
  Thread.current[:nyxid_skip_draft_flush] = true
  begin
    Customers::ApplyTaxesService.call(customer: Customer.find(c.id), tax_codes: [exempt.code]).raise_if_error!
  ensure
    Thread.current[:nyxid_skip_draft_flush] = nil
    release << true
  end
  join(holder)
  join(flusher)
  marker = NyxidCustomerTaxRefresh.find(c.id)
  assert(marker.generation == first_generation + 1 && marker.completed_generation == first_generation && invoice.reload.ready_to_be_refreshed,
    "older flush lost completion or completed newer generation")
  assert(!NyxidCustomerTaxRefresh.pending_generation?(c.id, first_generation, organization_id: org.id) &&
    NyxidCustomerTaxRefresh.pending_generation?(c.id, first_generation + 1, organization_id: org.id), "target-generation pending proof wrong")
  NyxidCustomerTaxRefresh.flush!(c.id, organization_id: org.id)
end
NyxidCustomerTaxRefresh.singleton_class.prepend(Module.new do
  def flush!(customer_id, **kwargs)
    raise "isolated persistent clock failure" if Thread.current[:nyxid_clock_poison_ids]&.include?(customer_id)
    super
  end
end)
NyxidCustomerTaxRefresh.singleton_class.prepend(Module.new do
  def flush!(customer_id, **kwargs)
    value = super
    if (next_write = Thread.current[:nyxid_stock_after_flush]) && next_write[0] == customer_id
      Thread.current[:nyxid_stock_after_flush] = nil
      Thread.current[:nyxid_skip_draft_flush] = true
      begin
        Customers::ApplyTaxesService.call(customer: Customer.find(customer_id), tax_codes: [next_write[1]]).raise_if_error!
      ensure
        Thread.current[:nyxid_skip_draft_flush] = nil
      end
    end
    value
  end
end)
check("completed_assignment_does_not_report503_for_later_stock_generation") do
  c = fixture_customer(org, entity)
  p = payload_for(c, tax)
  Thread.current[:nyxid_stock_after_flush] = [c.id, exempt.code]
  begin
    session.post(endpoint, params: {customer_tax_assignment: p}, headers: headers, as: :json)
  ensure
    Thread.current[:nyxid_stock_after_flush] = nil
  end
  marker = NyxidCustomerTaxRefresh.find(c.id)
  assert(session.response.status == 200 && JSON.parse(session.response.body).dig("customer_tax_assignment", "outcome") == "applied" &&
    marker.completed_generation == 1 && marker.generation == 2 && codes(c) == [exempt.code],
    "later stock intent falsely changed completed assignment to503 or lost override")
  NyxidCustomerTaxRefresh.flush!(c.id, organization_id: org.id)
end
check("clock_rotates100_persistent_failures_and_reaches_newer_intent") do
  NyxidCustomerTaxRefresh.flush_pending!
  old = 2.days.ago
  ids = 100.times.map do
    id = SecureRandom.uuid
    NyxidCustomerTaxRefresh.create!(customer_id: id, organization: org, generation: 1, completed_generation: 0,
      created_at: old, updated_at: old)
    id
  end
  healthy = SecureRandom.uuid
  NyxidCustomerTaxRefresh.create!(customer_id: healthy, organization: org, generation: 1, completed_generation: 0,
    created_at: 1.day.ago, updated_at: 1.day.ago)
  Thread.current[:nyxid_clock_poison_ids] = ids
  begin
    NyxidCustomerTaxRefresh.flush_pending!
    assert(NyxidCustomerTaxRefresh.pending?(healthy, organization_id: org.id), "first bounded page unexpectedly included healthy101st row")
    assert(NyxidCustomerTaxRefresh.where(customer_id: ids).minimum(:updated_at) > old, "poison rows did not rotate")
    NyxidCustomerTaxRefresh.flush_pending!
    assert(!NyxidCustomerTaxRefresh.pending?(healthy, organization_id: org.id), "poison prefix starved newer pending row")
    assert(NyxidCustomerTaxRefresh.where(customer_id: ids).where("completed_generation < generation").count == 100, "failure rotation discarded pending work")
  ensure
    Thread.current[:nyxid_clock_poison_ids] = nil
    NyxidCustomerTaxRefresh.where(customer_id: ids + [healthy]).delete_all
  end
end
check("missing_refresh_table_or_primary_key_refuses_all_entrypoints") do
  connection = ActiveRecord::Base.connection
  ["table", "primary_key"].each do |kind|
    if kind == "table"
      connection.execute("ALTER TABLE nyxid_customer_tax_refreshes RENAME TO nyxid_tax_refresh_fixture_hidden")
    else
      connection.execute("ALTER TABLE nyxid_customer_tax_refreshes DROP CONSTRAINT nyxid_customer_tax_refreshes_pkey")
    end
    begin
      session.get(capability, headers: headers)
      body = JSON.parse(session.response.body)
      assert(session.response.status == 503 && body["apply_taxes_locked"] == true && body["receipt_table_ready"] == false,
        "#{kind} missing schema conflated installation or reported ready")
      session.get("#{endpoint}/#{payload.fetch('operation_id')}", headers: headers)
      assert(session.response.status == 503, "#{kind} allowed receipt read")
      session.post(endpoint, params: {customer_tax_assignment: payload}, headers: headers, as: :json)
      assert(session.response.status == 503, "#{kind} allowed replay")
      begin
        apply(org, payload)
        raise "direct service accepted missing refresh schema"
      rescue NyxidCustomerTaxAssignmentService::Unsupported
      end
    ensure
      if kind == "table"
        connection.execute("ALTER TABLE nyxid_tax_refresh_fixture_hidden RENAME TO nyxid_customer_tax_refreshes")
      else
        connection.execute("ALTER TABLE nyxid_customer_tax_refreshes ADD PRIMARY KEY (customer_id)")
      end
    end
  end
end

puts "NYXID_CUSTOMER_TAX_CONTRACT_PASS cases=#{CASES.length}"
