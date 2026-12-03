# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
require "bigdecimal"
require "digest"

class NyxidCustomerTaxAssignmentService
  class InvalidRequest < StandardError; end
  class PayloadConflict < StandardError; end
  class MissingResource < StandardError; end
  class Unsupported < StandardError; end
  class PostCommitRefreshPending < StandardError; end

  UUID = /\A[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\z/
  FIELDS = %w[operation_id customer_external_id expected_customer_id expected_billing_entity_code
    expected_customer_country expected_currency expected_timezone tax_code expected_rate_percent].freeze

  def initialize(organization:, payload:)
    @organization = organization
    @payload = payload.to_h.stringify_keys
    validate!
  end

  def call
    raise Unsupported unless NyxidCustomerTaxGuard.installed? && NyxidCustomerTaxAssignment.ready?

    target_generation = nil
    saved_receipt = NyxidCustomerTaxAssignment.transaction do
      # Serialize identical operation IDs even when conflicting payloads name
      # different customers. The unique index remains a second atomic guard.
      NyxidCustomerTaxAssignment.connection.execute("SET LOCAL lock_timeout = '5000ms'")
      operation_lock!
      NyxidCustomerTaxAssignment.uncached do
      if (prior = receipts.find_by(operation_id: payload.fetch("operation_id")))
        raise PayloadConflict unless prior.request_payload == payload
        if prior.outcome == "applied"
          customer_id = prior.request_payload.fetch("expected_customer_id")
          target_generation = NyxidCustomerTaxRefresh.where(customer_id:, organization_id: organization.id).pick(:generation)
          NyxidCustomerTaxRefresh.repair_after_commit(customer_id, organization_id: organization.id)
        end
        next prior.receipt
      end

      customer = organization.customers.find_by(external_id: payload.fetch("customer_external_id"))
      raise MissingResource unless customer

      NyxidCustomerTaxGuard.with_customer(customer) do |live|
        raise MissingResource unless live.organization_id == organization.id
        entity = organization.billing_entities.lock("FOR SHARE").find_by(id: live.billing_entity_id)
        tax = organization.taxes.lock("FOR SHARE").find_by(code: payload.fetch("tax_code"))
        raise MissingResource unless tax

        # These are uncached SQL reads made only AFTER the shared customer lock.
        codes = live.taxes.reorder(:code).pluck(:code)
        context = live.kept? && live.id == payload.fetch("expected_customer_id") &&
          live.external_id == payload.fetch("customer_external_id") &&
          live.country == payload.fetch("expected_customer_country") && live.country == "SG" &&
          live.currency == payload.fetch("expected_currency") &&
          live.timezone == payload.fetch("expected_timezone") &&
          entity.present? && entity.archived_at.nil? && entity.code == payload.fetch("expected_billing_entity_code") &&
          entity.country == "SG" && entity.eu_tax_management == false && entity.applied_taxes.none? &&
          tax.kept? && tax.applied_to_organization == false && BigDecimal(tax.rate.to_s) == BigDecimal(payload.fetch("expected_rate_percent"))
        outcome = if !context
          "conflict_context"
        elsif !codes.empty? || live.applied_taxes.exists?
          "conflict_existing"
        else
          # Deliberately no stock whole-set replacement, destroy_all, or upsert.
          # The shared fence prevents a simultaneous zero-rate operator override
          # from being erased or accidentally combined with this positive rate.
          live.applied_taxes.create!(organization_id: organization.id, tax:)
          target_generation = NyxidCustomerTaxRefresh.mark_in_transaction!(live)
          codes = [tax.code]
          "applied"
        end
        receipt = payload.merge("outcome" => outcome, "observed_tax_codes" => codes,
          "created_at" => Time.current.iso8601(6))
        receipts.create!(operation_id: payload.fetch("operation_id"),
          customer_external_id: payload.fetch("customer_external_id"),
          billing_entity_code: payload.fetch("expected_billing_entity_code"),
          tax_code: payload.fetch("tax_code"), expected_rate_percent: payload.fetch("expected_rate_percent"),
          outcome:, observed_tax_codes: codes, request_payload: payload, receipt:)
        receipt
      end
      end
    end
    if saved_receipt["outcome"] == "applied" && target_generation &&
        !NyxidCustomerTaxAssignment.connection.transaction_open? &&
        NyxidCustomerTaxRefresh.pending_generation?(saved_receipt.fetch("expected_customer_id"), target_generation,
          organization_id: organization.id)
      # The receipt ALREADY committed. Same operation ID must survive this503.
      raise PostCommitRefreshPending
    end
    saved_receipt
  end

  private

  attr_reader :organization, :payload

  def receipts
    NyxidCustomerTaxAssignment.where(organization_id: organization.id)
  end

  def operation_lock!
    identity = "nyxid:customer_tax_assignment:#{organization.id}:#{payload.fetch("operation_id")}"
    key = Digest::SHA256.digest(identity).unpack1("q>")
    NyxidCustomerTaxAssignment.connection.select_value("SELECT pg_advisory_xact_lock(CAST('#{key}' AS bigint))")
  end

  def validate!
    raise InvalidRequest unless payload.keys.sort == FIELDS.sort
    raise InvalidRequest unless %w[operation_id expected_customer_id].all? { |key| payload[key].is_a?(String) && UUID.match?(payload[key]) }
    %w[customer_external_id expected_billing_entity_code tax_code].each do |key|
      value = payload[key]
      raise InvalidRequest unless value.is_a?(String) && value.bytesize.between?(1, 256) &&
        value.each_char.none? { |c| c.match?(/[[:cntrl:]]/) }
    end
    raise InvalidRequest unless payload["expected_customer_country"] == "SG"
    raise InvalidRequest unless payload["expected_currency"].nil? || payload["expected_currency"].is_a?(String) && payload["expected_currency"].match?(/\A[A-Z]{3}\z/)
    zone = payload["expected_timezone"]
    raise InvalidRequest unless zone.nil? || zone.is_a?(String) && zone.bytesize.between?(1, 128) && zone.each_char.none? { |c| c.match?(/[[:cntrl:]]/) }
    rate = payload["expected_rate_percent"]
    raise InvalidRequest unless rate.is_a?(String) && rate.bytesize <= 32 &&
      rate.match?(/\A(?:0|[1-9][0-9]*)(?:\.[0-9]{1,12})?\z/) && BigDecimal(rate).positive?
  end
end
