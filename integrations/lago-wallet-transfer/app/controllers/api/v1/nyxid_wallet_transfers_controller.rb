# frozen_string_literal: true

module Api
  module V1
    class NyxidWalletTransfersController < Api::BaseController
      def create
        input = params.require(:wallet_transfer).permit(
          :operation_id, :source_wallet_id, :destination_wallet_id, :amount_credits,
          :currency, :rate_amount, source_lot_allocations: [:source_transaction_id, :amount_credits]
        ).to_h
        receipt = NyxidWalletTransferService.new(organization: current_organization, payload: input).call
        if receipt["status"] == "rejected"
          render json: {wallet_transfer: receipt, code: "immutable_operation_rejected"}, status: :unprocessable_entity
        else
          render json: {wallet_transfer: receipt}
        end
      rescue NyxidWalletTransferService::Ineligible
        render json: {code: "transfer_ineligible"}, status: :unprocessable_entity
      rescue NyxidWalletTransferService::PayloadConflict
        render json: {code: "transfer_payload_conflict"}, status: :conflict
      end

      def show
        return head :not_found unless NyxidWalletTransferService::UUID.match?(params[:id].to_s)
        row = NyxidWalletTransfer.find_by(organization: current_organization, operation_id: params[:id].downcase)
        return head :not_found unless row && row.request_payload["kind"].nil?
        render json: {wallet_transfer: row.receipt}
      end

      private

      def resource_name
        "wallet_transaction"
      end
    end
  end
end
