# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
class NyxidCustomerTaxAssignment < ApplicationRecord
  belongs_to :organization

  def self.ready?
    with_connection do |connection|
      connection.data_source_exists?("nyxid_customer_tax_assignments") &&
        connection.data_source_exists?("nyxid_customer_tax_refreshes") && connection.select_value(<<~SQL)
          SELECT EXISTS (
            SELECT 1 FROM pg_index i
            WHERE i.indexrelid = to_regclass('nyxid_customer_tax_assignment_operation')
              AND i.indrelid = to_regclass('nyxid_customer_tax_assignments')
              AND i.indisvalid AND i.indisready AND i.indisunique AND i.indpred IS NULL
              AND i.indnkeyatts = 2
              AND ARRAY(SELECT a.attname::text FROM unnest(i.indkey) WITH ORDINALITY k(attnum, pos)
                        JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                        ORDER BY k.pos) = ARRAY['organization_id','operation_id']::text[]
          ) AND EXISTS (
            SELECT 1 FROM pg_index i
            WHERE i.indrelid = to_regclass('nyxid_customer_tax_refreshes')
              AND i.indisprimary AND i.indisvalid AND i.indisready AND i.indisunique
              AND i.indpred IS NULL AND i.indnkeyatts = 1
              AND ARRAY(SELECT a.attname::text FROM unnest(i.indkey) WITH ORDINALITY k(attnum, pos)
                        JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                        ORDER BY k.pos) = ARRAY['customer_id']::text[]
          )
        SQL
    end
  end
end
