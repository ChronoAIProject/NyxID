# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
Rails.application.config.to_prepare do
  NyxidCustomerTaxGuard.install!
end
