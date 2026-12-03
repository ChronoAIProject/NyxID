# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
class NyxidCustomerTaxRefresh < ApplicationRecord
  self.primary_key = "customer_id"
  # Called only under the shared customer lock and in the tax mutation tx.
  # No invoice row is touched while that customer lock is held.
  def self.mark_in_transaction!(customer)
    row = find_or_initialize_by(customer_id: customer.id)
    row.organization_id = customer.organization_id
    row.generation = (row.generation || 0) + 1
    row.completed_generation ||= 0
    row.save!
    repair_after_commit(customer.id)
  end

  def self.repair_after_commit(customer_id)
    AfterCommitEverywhere.after_commit do
      begin
        flush!(customer_id)
      rescue StandardError => error
        # The committed marker is recovered by the existing draft-refresh clock
        # and exact POST replay. Never turn a committed tax receipt into a retry
        # that may assign taxes under a new operation identity.
        Rails.logger.warn("[NyxID customer tax] draft refresh pending (#{error.class.name})")
      end
    end
  end

  def self.flush!(customer_id)
    uncached do
      row = find_by(customer_id:)
      return unless row && row.completed_generation < row.generation
      generation = row.generation
      # Deliberately no customer lock or enclosing tax-write transaction.
      # A competing draft refresher can finish; this then marks its draft using
      # the already committed tax configuration. A later generation stays due.
      raise "Draft tax refresh requires an outer commit" if connection.transaction_open?
      transaction do
        connection.execute("SET LOCAL lock_timeout = '5000ms'")
        Invoice.where(customer_id:).draft.update_all(ready_to_be_refreshed: true)
        where(customer_id:, generation:).update_all(completed_generation: generation, updated_at: Time.current)
      end
    end
  end

  def self.pending?(customer_id)
    where(customer_id:).where("completed_generation < generation").exists?
  end

  def self.flush_pending!
    where("completed_generation < generation").order(:updated_at, :customer_id).limit(100).pluck(:customer_id).each do |id|
      begin
        flush!(id)
      rescue StandardError => error
        Rails.logger.warn("[NyxID customer tax] clock refresh pending (#{error.class.name})")
      end
    end
  end
end
