# frozen_string_literal: true
class CreateNyxidWalletTransfers < ActiveRecord::Migration[8.0]
  def change
    create_table :nyxid_wallet_transfers, id: :uuid do |t|
      t.references :organization, type: :uuid, null: false, foreign_key: true
      t.uuid :operation_id, null: false
      t.jsonb :request_payload, null: false
      t.jsonb :receipt, null: false
      t.timestamps
    end
    add_index :nyxid_wallet_transfers, [:organization_id, :operation_id], unique: true,
      name: "nyxid_wallet_transfer_operation"
  end
end
