# frozen_string_literal: true

# Explicit purchase-lot expiry shares the operation identity table and the
# same customer prepaid-credit lock used by the native provider writers.
class NyxidWalletExpiryService
  Ineligible = NyxidWalletTransferService::Ineligible
  PayloadConflict = NyxidWalletTransferService::PayloadConflict

  def initialize(organization:, payload:)
    @organization = organization
    @raw_payload = payload
    operation_id = payload["operation_id"]
    raise Ineligible unless operation_id.is_a?(String) && NyxidWalletTransferService::UUID.match?(operation_id)
    @operation_id = operation_id.downcase
  end

  def call
    ActiveRecord::Base.transaction do
      NyxidWalletTransfer.with_advisory_lock!(
        "nyxid-wallet-transfer-#{@organization.id}-#{@operation_id}",
        transaction: true, timeout_seconds: 5
      ) do
        existing = NyxidWalletTransfer.find_by(organization: @organization, operation_id: @operation_id)
        begin
          @payload = canonical(@raw_payload)
          valid_payload = true
        rescue Ineligible
          @payload = {"kind" => "purchased_expiry", "operation_id" => @operation_id, "invalid_payload" => @raw_payload}
          valid_payload = false
        end
        if existing
          raise PayloadConflict unless existing.request_payload == @payload
          next existing.receipt
        end
        begin
          raise Ineligible unless valid_payload
          ActiveRecord::Base.transaction(requires_new: true) do
            wallet = @organization.wallets.find_by(id: @payload.fetch("wallet_id"))
            raise Ineligible unless wallet
            customer = wallet.customer
            Customers::LockService.call(customer: customer, scope: :prepaid_credit, transaction: true) do
              wallet.lock!
              raise Ineligible unless wallet.customer_id == customer.id
              expire(wallet)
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

  def canonical(payload)
    uuid = NyxidWalletTransferService::UUID
    raise Ineligible unless payload["operation_id"].is_a?(String) && uuid.match?(payload["operation_id"]) &&
      payload["wallet_id"].is_a?(String) && uuid.match?(payload["wallet_id"])
    raise Ineligible unless payload.keys.sort == %w[lots operation_id wallet_id]
    rows = payload.fetch("lots")
    raise Ineligible unless rows.is_a?(Array) && rows.size.between?(1, 100)
    lots = rows.map do |row|
      raise Ineligible unless row.keys.sort == %w[amount_credits source_transaction_id]
      id = row.fetch("source_transaction_id")
      raw = row.fetch("amount_credits")
      raise Ineligible unless id.is_a?(String) && uuid.match?(id) && raw.is_a?(String) && /\A\d+(?:\.\d{1,2})?\z/.match?(raw)
      amount = BigDecimal(raw)
      raise Ineligible unless amount.positive?
      {"source_transaction_id" => id.downcase, "amount_credits" => amount.to_s("F")}
    end
    raise Ineligible unless lots.map { |lot| lot.fetch("source_transaction_id") }.uniq.size == lots.size
    {"kind" => "purchased_expiry", "operation_id" => payload["operation_id"].downcase,
      "wallet_id" => payload["wallet_id"].downcase, "lots" => lots}
  rescue ArgumentError, NoMethodError, KeyError, TypeError
    raise Ineligible
  end

  def expire(wallet)
    now = Time.current
    raise Ineligible unless wallet.active? && wallet.traceable? && wallet.currency == "USD" && wallet.rate_amount == 1 && wallet.expiration_at.nil?
    wallet.wallet_transactions.where(id: @payload.fetch("lots").map { |lot| lot.fetch("source_transaction_id") }).order(:id).lock.load
    allocations = @payload.fetch("lots").map do |lot|
      purchase = wallet.wallet_transactions.lock.find_by(id: lot.fetch("source_transaction_id"))
      cents = (BigDecimal(lot.fetch("amount_credits")) * 100).to_i
      raise Ineligible unless purchase&.inbound? && purchase.purchased? && purchase.settled? &&
        purchase.settled_at && purchase.settled_at + 365.days <= now &&
        purchase.remaining_amount_cents && purchase.remaining_amount_cents >= cents
      [purchase, cents]
    end
    cents = allocations.sum(&:last)
    total = BigDecimal(cents) / 100
    raise Ineligible unless wallet.balance_cents >= cents && wallet.credits_balance >= total
    operation_id = @payload.fetch("operation_id")
    outbound = wallet.wallet_transactions.create!(
      organization: @organization, billing_entity: wallet.billing_entity, amount: total,
      credit_amount: total, transaction_type: :outbound, transaction_status: :voided,
      status: :settled, settled_at: now, source: :manual, name: "NyxID purchase expiry #{operation_id}"
    )
    allocations.each do |purchase, amount_cents|
      WalletTransactionConsumption.create!(organization: @organization, inbound_wallet_transaction: purchase,
        outbound_wallet_transaction: outbound, consumed_amount_cents: amount_cents)
      purchase.update!(remaining_amount_cents: purchase.remaining_amount_cents - amount_cents, updated_at: now)
    end
    wallet.update!(balance_cents: wallet.balance_cents - cents, credits_balance: wallet.credits_balance - total,
      last_balance_sync_at: now)
    receipt = {
      "operation_id" => operation_id, "wallet_id" => wallet.id, "status" => "committed",
      "transaction_id" => outbound.id, "amount_credits" => total.to_s("F"), "lots" => @payload.fetch("lots")
    }
    NyxidWalletTransfer.create!(organization: @organization, operation_id: operation_id,
      request_payload: @payload, receipt: receipt)
    wallet.customer.flag_wallets_for_refresh
    Customers::RefreshWalletJob.perform_after_commit(wallet.customer)
    SendWebhookJob.perform_after_commit("wallet.updated", wallet)
    UsageMonitoring::ProcessWalletAlertsJob.perform_after_commit(wallet)
    receipt
  end
end
