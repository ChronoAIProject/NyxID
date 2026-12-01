# frozen_string_literal: true

module Api
  module V1
    class NyxidWalletExpirationsController < Api::BaseController
      def create
        input = params.require(:wallet_expiration).permit(
          :operation_id, :wallet_id, lots: [:source_transaction_id, :amount_credits]
        ).to_h
        receipt = NyxidWalletExpiryService.new(organization: current_organization, payload: input).call
        if receipt["status"] == "rejected"
          render json: {wallet_expiration: receipt, code: "immutable_operation_rejected"}, status: :unprocessable_entity
        else
          render json: {wallet_expiration: receipt}
        end
      rescue NyxidWalletTransferService::Ineligible
        render json: {code: "expiration_ineligible"}, status: :unprocessable_entity
      rescue NyxidWalletTransferService::PayloadConflict
        render json: {code: "expiration_payload_conflict"}, status: :conflict
      end

      def show
        return head :not_found unless NyxidWalletTransferService::UUID.match?(params[:id].to_s)
        row = NyxidWalletTransfer.find_by(organization: current_organization, operation_id: params[:id].downcase)
        return head :not_found unless row && row.request_payload["kind"] == "purchased_expiry"
        render json: {wallet_expiration: row.receipt}
      end

      private

      def resource_name
        "wallet_transaction"
      end
    end
  end
end
