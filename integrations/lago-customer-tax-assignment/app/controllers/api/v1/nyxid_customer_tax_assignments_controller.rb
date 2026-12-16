# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
module Api
  module V1
    class NyxidCustomerTaxAssignmentsController < Api::BaseController
      before_action :authorize_integration

      def capabilities
        installed = NyxidCustomerTaxGuard.installed?
        schema_ready = NyxidCustomerTaxAssignment.ready?
        ready = installed && schema_ready
        render json: {supported: ready, protocol_version: 1, apply_taxes_locked: installed,
          upstream_commit: NyxidCustomerTaxGuard::UPSTREAM_COMMIT, receipt_table_ready: schema_ready},
          status: ready ? :ok : :service_unavailable
      end

      def create
        raise NyxidCustomerTaxAssignmentService::Unsupported unless receipt_table_ready?
        raw = params.require(:customer_tax_assignment)
        raise NyxidCustomerTaxAssignmentService::InvalidRequest unless raw.respond_to?(:to_unsafe_h)
        receipt = NyxidCustomerTaxAssignmentService.new(organization: current_organization,
          payload: raw.to_unsafe_h).call
        render json: {customer_tax_assignment: receipt}, status: receipt.fetch("outcome") == "applied" ? :ok : :conflict
      rescue NyxidCustomerTaxAssignmentService::InvalidRequest
        render json: {code: "customer_tax_assignment_invalid"}, status: :unprocessable_entity
      rescue NyxidCustomerTaxAssignmentService::PayloadConflict
        render json: {code: "customer_tax_assignment_payload_conflict"}, status: :conflict
      rescue NyxidCustomerTaxAssignmentService::MissingResource, ActiveRecord::RecordNotFound
        head :not_found
      rescue NyxidCustomerTaxAssignmentService::PostCommitRefreshPending
        render json: {code: "customer_tax_assignment_refresh_pending", receipt_committed: true}, status: :service_unavailable
      rescue ActiveRecord::Deadlocked, ActiveRecord::LockWaitTimeout
        render json: {code: "customer_tax_assignment_retry", receipt_committed: false}, status: :service_unavailable
      rescue ActiveRecord::RecordNotUnique
        render json: {code: "customer_tax_assignment_payload_conflict"}, status: :conflict
      rescue NyxidCustomerTaxAssignmentService::Unsupported
        render json: {code: "customer_tax_assignment_unsupported"}, status: :service_unavailable
      end

      def show
        return render json: {code: "customer_tax_assignment_unsupported"}, status: :service_unavailable unless receipt_table_ready?
        return head :not_found unless NyxidCustomerTaxAssignmentService::UUID.match?(params[:operation_id].to_s)
        row = NyxidCustomerTaxAssignment.find_by(organization_id: current_organization.id, operation_id: params[:operation_id])
        return head :not_found unless row
        if params.key?(:customer_external_id)
          expected = params[:customer_external_id]
          return head :not_found unless expected.is_a?(String) && expected.bytesize.between?(1, 256) &&
            expected.each_char.none? { |c| c.match?(/[[:cntrl:]]/) } && expected == row.customer_external_id
        end
        # A GET observes committed state only. 404 cannot rule out an in-flight
        # POST; callers must retain the SAME immutable operation on uncertainty.
        render json: {customer_tax_assignment: row.receipt,
          draft_refresh_pending: row.outcome == "applied" && NyxidCustomerTaxRefresh.pending?(
            row.request_payload.fetch("expected_customer_id"), organization_id: current_organization.id)}
      end

      private

      def receipt_table_ready?
        NyxidCustomerTaxGuard.installed? && NyxidCustomerTaxAssignment.ready?
      end

      def authorize_integration
        id = ENV["NYXID_CUSTOMER_TAX_ASSIGNMENT_API_KEY_ID"]
        secret = ENV["NYXID_CUSTOMER_TAX_ASSIGNMENT_SECRET"]
        provided = request.headers["X-NyxID-Customer-Tax-Assignment-Key"].to_s
        return if id.present? && id == current_api_key.id.to_s && secret.to_s.bytesize >= 32 &&
          provided.bytesize <= 512 && ActiveSupport::SecurityUtils.secure_compare(
            Digest::SHA256.digest(secret), Digest::SHA256.digest(provided))
        render json: {code: "customer_tax_assignment_unauthorized"}, status: :forbidden
      end

      def mode
        "write"
      end

      def resource_name
        "customer"
      end
    end
  end
end
