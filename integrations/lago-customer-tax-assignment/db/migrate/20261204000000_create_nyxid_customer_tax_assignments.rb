# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
class CreateNyxidCustomerTaxAssignments < ActiveRecord::Migration[8.0]
  def change
    create_table :nyxid_customer_tax_assignments, id: :uuid do |t|
      t.references :organization, type: :uuid, null: false, foreign_key: true
      t.uuid :operation_id, null: false
      t.string :customer_external_id, null: false
      t.string :billing_entity_code, null: false
      t.string :tax_code, null: false
      t.string :expected_rate_percent, null: false
      t.string :outcome, null: false
      t.jsonb :observed_tax_codes, null: false
      t.jsonb :request_payload, null: false
      t.jsonb :receipt, null: false
      t.timestamps
    end
    add_index :nyxid_customer_tax_assignments, [:organization_id, :operation_id],
      unique: true, name: "nyxid_customer_tax_assignment_operation"
  end
end
