# frozen_string_literal: true

module Api
  module V1
    class NyxidWalletTransferCapabilitiesController < Api::BaseController
      def show
        return head :not_found unless NyxidWalletTransferService::UUID.match?(params[:id].to_s)
        wallet = current_organization.wallets.find_by(id: params[:id].downcase)
        return head :not_found unless wallet
        eligible = wallet.active? && wallet.traceable? && wallet.currency == "USD" && wallet.rate_amount == 1 &&
          wallet.expiration_at.nil?
        render json: {wallet_transfer_capability: {wallet_id: wallet.id, version: "v1",
          eligible: eligible, targeted_expiry: true}}
      end

      private

      def resource_name
        "wallet_transaction"
      end
    end
  end
end
