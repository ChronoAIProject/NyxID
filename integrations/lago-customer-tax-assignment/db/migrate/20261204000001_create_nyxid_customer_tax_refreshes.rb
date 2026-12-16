# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
class CreateNyxidCustomerTaxRefreshes < ActiveRecord::Migration[8.0]
  def change
    create_table :nyxid_customer_tax_refreshes, id: false do |t|
      t.references :organization, type: :uuid, null: false, foreign_key: true
      t.uuid :customer_id, null: false, primary_key: true
      t.bigint :generation, null: false, default: 0
      t.bigint :completed_generation, null: false, default: 0
      t.timestamps
    end
    add_index :nyxid_customer_tax_refreshes, [:updated_at, :customer_id],
      where: "completed_generation < generation", name: "nyxid_customer_tax_refresh_due"
  end
end
