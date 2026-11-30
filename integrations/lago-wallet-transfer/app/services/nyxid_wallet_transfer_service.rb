# frozen_string_literal: true

# Contract wallet-transfer-v1 for Lago v1.50.0. Both provider balance
# mutations, purchase provenance and the immutable receipt share one commit.
class NyxidWalletTransferService
  class Ineligible < StandardError; end
  class PayloadConflict < StandardError; end

  UUID = /\A[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\z/i

  def initialize(organization:, payload:)
    @organization = organization
    @raw_payload = payload
    @operation_id = uuid(payload["operation_id"])
  end

  def call
    ActiveRecord::Base.transaction do
      # Serialize request identity even when no receipt row exists yet. A
      # unique constraint independently enforces the operation identity.
      NyxidWalletTransfer.with_advisory_lock!(
        "nyxid-wallet-transfer-#{@organization.id}-#{@operation_id}",
        transaction: true, timeout_seconds: 5
      ) do
        existing = NyxidWalletTransfer.find_by(
          organization: @organization, operation_id: @operation_id
        )
        begin
          @payload = canonical(@raw_payload)
          valid_payload = true
        rescue Ineligible
          @payload = {"operation_id" => @operation_id, "invalid_payload" => @raw_payload}
          valid_payload = false
        end
        if existing
          raise PayloadConflict unless existing.request_payload == @payload
          next existing.receipt
        end
        begin
          raise Ineligible unless valid_payload
          ActiveRecord::Base.transaction(requires_new: true) do
            source = @organization.wallets.find_by(id: @payload.fetch("source_wallet_id"))
            destination = @organization.wallets.find_by(id: @payload.fetch("destination_wallet_id"))
            raise Ineligible unless source && destination && source.customer_id != destination.customer_id
            source_customer_id, destination_customer_id = source.customer_id, destination.customer_id
            customers = [source.customer, destination.customer].sort_by(&:id)
            Customers::LockService.call(customer: customers.first, scope: :prepaid_credit, transaction: true) do
              Customers::LockService.call(customer: customers.last, scope: :prepaid_credit, transaction: true) do
                [source, destination].sort_by(&:id).each(&:lock!)
                raise Ineligible unless source.customer_id == source_customer_id && destination.customer_id == destination_customer_id
                commit_transfer(source, destination)
              end
            end
          end
        rescue Ineligible
          # A rejected operation is terminal under the same unique identity.
          # A stale concurrent retry can never later commit this request.
          receipt = {"operation_id" => @payload.fetch("operation_id"), "status" => "rejected"}
          NyxidWalletTransfer.create!(organization: @organization, operation_id: @payload.fetch("operation_id"),
            request_payload: @payload, receipt: receipt)
          receipt
        end
      end
    end
  end

  private

  def uuid(value)
    raise Ineligible unless value.is_a?(String) && UUID.match?(value)
    value.downcase
  end

  def amount(value)
    raise Ineligible unless value.is_a?(String) && /\A\d+(?:\.\d{1,2})?\z/.match?(value)
    decimal = BigDecimal(value)
    raise Ineligible unless decimal.positive? && decimal <= 1_000_000
    decimal
  end

  def canonical(payload)
    keys = %w[operation_id source_wallet_id destination_wallet_id amount_credits currency rate_amount source_lot_allocations]
    raise Ineligible unless payload.keys.sort == keys.sort
    raise Ineligible unless payload["currency"] == "USD" && payload["rate_amount"].is_a?(String) && BigDecimal(payload["rate_amount"]) == 1
    raw_lots = payload["source_lot_allocations"]
    raise Ineligible unless raw_lots.is_a?(Array) && raw_lots.size.between?(1, 10_000)
    lots = raw_lots.map do |lot|
      raise Ineligible unless lot.keys.sort == %w[amount_credits source_transaction_id]
      {"source_transaction_id" => uuid(lot["source_transaction_id"]), "amount_credits" => amount(lot["amount_credits"]).to_s("F")}
    end
    raise Ineligible unless lots.map { |lot| lot.fetch("source_transaction_id") }.uniq.length == lots.length
    total = amount(payload["amount_credits"])
    raise Ineligible unless lots.sum { |lot| BigDecimal(lot.fetch("amount_credits")) } == total
    {
      "operation_id" => uuid(payload["operation_id"]),
      "source_wallet_id" => uuid(payload["source_wallet_id"]),
      "destination_wallet_id" => uuid(payload["destination_wallet_id"]),
      "amount_credits" => total.to_s("F"),
      "currency" => "USD", "rate_amount" => "1", "source_lot_allocations" => lots
    }
  rescue ArgumentError, NoMethodError, TypeError
    raise Ineligible
  end

  def commit_transfer(source, destination)
    now = Time.current
    [source, destination].each do |wallet|
      raise Ineligible unless wallet.active? && wallet.traceable? && wallet.currency == "USD" && wallet.rate_amount == 1
      raise Ineligible if wallet.expiration_at.present?
    end
    raise Ineligible unless source.billing_entity&.id == destination.billing_entity&.id
    total = BigDecimal(@payload.fetch("amount_credits"))
    cents = (total * 100).to_i
    raise Ineligible unless source.balance_cents >= cents && source.credits_balance >= total
    source.wallet_transactions.where(id: @payload.fetch("source_lot_allocations").map { |lot| lot.fetch("source_transaction_id") }).order(:id).lock.load
    allocations = @payload.fetch("source_lot_allocations").map do |lot|
      purchase = source.wallet_transactions.lock.find_by(id: lot.fetch("source_transaction_id"))
      credits = BigDecimal(lot.fetch("amount_credits"))
      allocated_cents = (credits * 100).to_i
      raise Ineligible unless purchase&.settled? && purchase.inbound? && purchase.purchased? &&
        purchase.settled_at && purchase.settled_at + 365.days > now &&
        purchase.remaining_amount_cents && purchase.remaining_amount_cents >= allocated_cents
      [purchase, credits, allocated_cents]
    end
    operation_id = @payload.fetch("operation_id")
    outbound = source.wallet_transactions.create!(
      organization: @organization, billing_entity: source.billing_entity, amount: total,
      credit_amount: total, transaction_type: :outbound, transaction_status: :voided,
      status: :settled, settled_at: now, source: :manual, name: "NyxID transfer #{operation_id}"
    )
    fragments = allocations.map do |purchase, credits, allocated_cents|
      # The native TrackConsumptionService specific-inbound path stores
      # these same consumption rows and decrements the selected purchase.
      # A transfer has multiple explicit allocations against one outbound.
      WalletTransactionConsumption.create!(
        organization: @organization, inbound_wallet_transaction: purchase,
        outbound_wallet_transaction: outbound, consumed_amount_cents: allocated_cents
      )
      purchase.update!(remaining_amount_cents: purchase.remaining_amount_cents - allocated_cents, updated_at: now)
      fragment = destination.wallet_transactions.create!(
        organization: @organization, billing_entity: destination.billing_entity,
        amount: credits, credit_amount: credits, transaction_type: :inbound,
        transaction_status: :purchased, status: :settled, source: :manual,
        settled_at: purchase.settled_at, created_at: purchase.settled_at,
        priority: purchase.priority, remaining_amount_cents: allocated_cents,
        name: "NyxID transfer #{operation_id}",
        metadata: [
          {"key" => "nyxid_source_transaction_id", "value" => purchase.id},
          {"key" => "nyxid_operation_id", "value" => operation_id},
          {"key" => "nyxid_transferred_at", "value" => now.iso8601(6)}
        ]
      )
      {
        "source_transaction_id" => purchase.id, "destination_transaction_id" => fragment.id,
        "original_settled_at" => purchase.settled_at.iso8601(6), "amount_credits" => credits.to_s("F")
      }
    end
    # Wallets::Balance::DecreaseService increments consumption counters.
    # A transfer preserves them on both sides.
    source.update!(credits_balance: source.credits_balance - total, balance_cents: source.balance_cents - cents,
      last_balance_sync_at: now)
    destination.update!(credits_balance: destination.credits_balance + total, balance_cents: destination.balance_cents + cents,
      last_balance_sync_at: now)
    transfer_id = SecureRandom.uuid
    receipt = {
      "lago_id" => transfer_id, "operation_id" => operation_id, "status" => "committed",
      "currency" => "USD", "rate_amount" => "1", "amount_credits" => total.to_s("F"),
      "source_wallet_id" => source.id, "destination_wallet_id" => destination.id,
      "source_transaction_id" => outbound.id,
      "source_balance_credits" => source.credits_balance.to_s("F"),
      "destination_balance_credits" => destination.credits_balance.to_s("F"),
      "allocated_lots" => fragments, "committed_at" => now.iso8601(6)
    }
    NyxidWalletTransfer.create!(id: transfer_id, organization: @organization, operation_id: operation_id, request_payload: @payload, receipt: receipt)
    [source, destination].each do |wallet|
      wallet.customer.flag_wallets_for_refresh
      Customers::RefreshWalletJob.perform_after_commit(wallet.customer)
      SendWebhookJob.perform_after_commit("wallet.updated", wallet)
      UsageMonitoring::ProcessWalletAlertsJob.perform_after_commit(wallet)
    end
    receipt
  end
end
