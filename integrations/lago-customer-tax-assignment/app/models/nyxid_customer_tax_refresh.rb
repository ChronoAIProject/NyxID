# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
class NyxidCustomerTaxRefresh < ApplicationRecord
  self.primary_key = "customer_id"
  belongs_to :organization
  # Called only under the shared customer lock and in the tax mutation tx.
  # No invoice row is touched while that customer lock is held.
  def self.mark_in_transaction!(customer)
    row = find_or_initialize_by(customer_id: customer.id, organization_id: customer.organization_id)
    row.generation = (row.generation || 0) + 1
    row.completed_generation ||= 0
    row.save!
    generation = row.generation
    repair_after_commit(customer.id, organization_id: customer.organization_id)
    generation
  end

  def self.repair_after_commit(customer_id, organization_id:)
    AfterCommitEverywhere.after_commit do
      begin
        flush!(customer_id, organization_id:)
      rescue StandardError => error
        # The committed marker is recovered by Clock and exact POST replay.
        Rails.logger.warn("[NyxID customer tax] draft refresh pending (#{error.class.name})")
      end
    end
  end

  def self.flush!(customer_id, organization_id:)
    uncached do
      row = find_by(customer_id:, organization_id:)
      return unless row && row.completed_generation < row.generation
      generation = row.generation
      # No customer lock or enclosing tax-write transaction. Completion records
      # this generation even if a newer mark arrived, without completing it.
      raise "Draft tax refresh requires an outer commit" if connection.transaction_open?
      transaction do
        connection.execute("SET LOCAL lock_timeout = '5000ms'")
        Invoice.where(customer_id:, organization_id:).draft.update_all(ready_to_be_refreshed: true)
        where(customer_id:, organization_id:).where("generation >= ? AND completed_generation < ?", generation, generation)
          .update_all(completed_generation: generation, updated_at: Time.current)
      end
    end
  end

  def self.pending?(customer_id, organization_id:)
    where(customer_id:, organization_id:).where("completed_generation < generation").exists?
  end

  def self.pending_generation?(customer_id, generation, organization_id:)
    where(customer_id:, organization_id:).where("generation >= ? AND completed_generation < ?", generation, generation).exists?
  end

  def self.flush_pending!
    where("completed_generation < generation").order(:updated_at, :customer_id).limit(100)
      .pluck(:customer_id, :organization_id, :generation).each do |id, organization_id, generation|
      begin
        flush!(id, organization_id:)
      rescue StandardError => error
        Rails.logger.warn("[NyxID customer tax] clock refresh pending (#{error.class.name})")
        begin
          where(customer_id: id, organization_id:, generation:).update_all(updated_at: Time.current)
        rescue StandardError => rotation_error
          Rails.logger.warn("[NyxID customer tax] clock rotation pending (#{rotation_error.class.name})")
        end
      end
    end
  end
end
