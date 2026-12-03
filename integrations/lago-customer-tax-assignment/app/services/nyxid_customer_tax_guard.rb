# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
require "digest"

# Both the stock replacement writer and the conditional writer take this exact
# customer-row lock before reading applied taxes. A tax-only save! need not take
# any row lock, so locking only the new endpoint is insufficient.
class NyxidCustomerTaxGuard
  UPSTREAM_COMMIT = "32efd35931cca340050c2623d811b14e75d78de9"
  UPSTREAM_SHA256 = "5def073825c30685a434e545ca9d1666379261ad52a9911d55e2a691a8f1ecc9"
  CLOCK_SHA256 = "29c301e39f075be4ad13b1c82966bd59f9d51669a5566764d83a060ac0ebba49"
  PATCHED_SHA256 = "002b5fb2b6010d5414ae25eadfafbdbd5f4a0c421bd93d424d8ab8180decd0ac"

  module StockWriter
    def call
      return super unless customer&.persisted?

      NyxidCustomerTaxGuard.with_customer(customer) { super }
    end
  end

  def self.install!
    raise "Unsupported Lago customer-tax writer source" unless upstream_matches?
    unless Customers::ApplyTaxesService.ancestors.include?(StockWriter)
      Customers::ApplyTaxesService.prepend(StockWriter)
    end
    unless Clock::RefreshDraftInvoicesJob.ancestors.include?(RefreshClock)
      Clock::RefreshDraftInvoicesJob.prepend(RefreshClock)
    end
  end

  module RefreshClock
    def perform
      NyxidCustomerTaxRefresh.flush_pending!
      super
    end
  end

  def self.upstream_matches?
    path = Rails.root.join("app/services/customers/apply_taxes_service.rb")
    clock = Rails.root.join("app/jobs/clock/refresh_draft_invoices_job.rb")
    path.file? && Digest::SHA256.file(path).hexdigest == PATCHED_SHA256 &&
      clock.file? && Digest::SHA256.file(clock).hexdigest == CLOCK_SHA256
  end

  def self.installed?
    upstream_matches? && Customers::ApplyTaxesService.ancestors.include?(StockWriter) &&
      Customers::ApplyTaxesService.instance_method(:call).owner == StockWriter &&
      Clock::RefreshDraftInvoicesJob.instance_method(:perform).owner == RefreshClock
  end

  def self.with_customer(customer)
    Customer.transaction do
      Customer.connection.execute("SET LOCAL lock_timeout = '5000ms'")
      Customer.uncached do
        # A physical shared write boundary, including direct REST/GraphQL calls.
        # The lock remains held until the enclosing provider transaction commits.
        live = Customer.lock("FOR NO KEY UPDATE").find(customer.id)
        customer.association(:taxes).reset
        customer.association(:applied_taxes).reset
        yield live
      end
    end
  end
end
