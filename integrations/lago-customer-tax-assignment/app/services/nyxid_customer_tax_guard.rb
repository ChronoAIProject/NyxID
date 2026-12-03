# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
require "digest"

# Both the stock replacement writer and the conditional writer take this exact
# customer-row lock before reading applied taxes. A tax-only save! need not take
# any row lock, so locking only the new endpoint is insufficient.
class NyxidCustomerTaxGuard
  UPSTREAM_COMMIT = "32efd35931cca340050c2623d811b14e75d78de9"
  UPSTREAM_SHA256 = "5def073825c30685a434e545ca9d1666379261ad52a9911d55e2a691a8f1ecc9"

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
  end

  def self.upstream_matches?
    path = Rails.root.join("app/services/customers/apply_taxes_service.rb")
    path.file? && Digest::SHA256.file(path).hexdigest == UPSTREAM_SHA256
  end

  def self.installed?
    upstream_matches? && Customers::ApplyTaxesService.ancestors.include?(StockWriter) &&
      Customers::ApplyTaxesService.instance_method(:call).owner == StockWriter
  end

  def self.with_customer(customer)
    Customer.transaction do
      Customer.uncached do
        # A physical shared write boundary, including direct REST/GraphQL calls.
        # The lock remains held until the enclosing provider transaction commits.
        live = Customer.lock.find(customer.id)
        customer.association(:taxes).reset
        customer.association(:applied_taxes).reset
        yield live
      end
    end
  end
end
