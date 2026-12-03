# frozen_string_literal: true
# SPDX-License-Identifier: AGPL-3.0-only
require "digest"
root = ARGV.fetch(0, "/app")
path = File.join(root, "app/services/customers/apply_taxes_service.rb")
expected = "5def073825c30685a434e545ca9d1666379261ad52a9911d55e2a691a8f1ecc9"
raise "Unsupported Lago customer-tax source" unless Digest::SHA256.file(path).hexdigest == expected
source = File.read(path)
old = "customer.invoices.draft.update_all(ready_to_be_refreshed: true) # rubocop:disable Rails/SkipsModelValidations"
raise "Unsupported Lago draft-refresh source" unless source.scan(old).length == 1
File.write(path, source.sub(old, "NyxidCustomerTaxRefresh.mark_in_transaction!(customer)"))
raise "Unexpected patched Lago tax source" unless Digest::SHA256.file(path).hexdigest == "002b5fb2b6010d5414ae25eadfafbdbd5f4a0c421bd93d424d8ab8180decd0ac"
clock = File.join(root, "app/jobs/clock/refresh_draft_invoices_job.rb")
raise "Unsupported Lago draft-refresh clock" unless Digest::SHA256.file(clock).hexdigest == "29c301e39f075be4ad13b1c82966bd59f9d51669a5566764d83a060ac0ebba49"
routes = File.join(root, "config/routes.rb")
text = File.read(routes)
anchor = "      resources :taxes, param: :code, code: /.*/"
raise "Unsupported Lago route source" unless text.scan(anchor).length == 1
addition = <<~RUBY
      namespace :nyxid do
        get "customer_tax_assignment/capabilities", to: "/api/v1/nyxid_customer_tax_assignments#capabilities"
        post "customer_tax_assignments", to: "/api/v1/nyxid_customer_tax_assignments#create"
        get "customer_tax_assignments/:operation_id", to: "/api/v1/nyxid_customer_tax_assignments#show"
      end
RUBY
raise "Customer-tax routes already installed" if text.include?("customer_tax_assignment/capabilities")
File.write(routes, text.sub(anchor, addition + anchor))
